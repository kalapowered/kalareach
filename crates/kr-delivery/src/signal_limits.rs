//! How many pushes one session may cost a phone for an agent's signals.
//!
//! A hook that signals is a program of the session, and one that loops would page a phone as often
//! as it runs. The limits are the host's own and stand for the session, not for the item: a wait
//! that ends and begins again is the same session using the same allowance, so a cycle of clears
//! and sets never starts a count over. Repeats of an item count like any other push.
//!
//! A push is counted where it leaves the host, at the dispatch of the delivery pass, at every
//! attempt of a push that has not left yet, and not where it is decided: pushes that waited in the
//! outbox for a transport go out together, and counting them when they were decided would let them
//! past the limits. Where a push is decided the limit is only tested ([`SignalLimits::allows`]),
//! with the pushes that the pass has made and that have not left yet counted beside those that
//! have, so a session that raises more waits than its limit allows spends none of the phone's
//! allowance on the extra ones.
//!
//! What a signal caused a delivery to be about is recorded on the delivery's own row when the
//! delivery is made, in privacy mode too, and holds nothing of any content ([`SignalPush`]). The
//! dispatch reads that record and not the notice: a delivery that a signal caused meets both tests,
//! an ordinary delivery meets neither, and a record that cannot be read is a push that does not
//! leave ([`SignalCause`]).
//!
//! * at most [`SHORT_LIMIT`] pushes in any [`SHORT_WINDOW_MS`] and [`HOUR_LIMIT`] in an hour, for
//!   every push a signal causes;
//! * a finished turn has a cap of its own, [`DONE_HOUR_LIMIT`] an hour, inside those.
//!
//! A window is a closed span: a push counts until it is more than the window old, so one that was
//! made exactly five minutes ago still counts, and so does one made exactly an hour ago.
//!
//! Every time here is a reading of the process's own steady clock, which cannot go back: a person
//! or a time service who moves the wall clock neither empties a window nor stretches one.
//!
//! The counts are kept in memory. A restart of the host forgets them, which costs at most one more
//! allowance of pushes for each session after a restart: the phone's own burst and hourly
//! allowance, from which signals may take only half ([`crate::budget::Budget::admit_signal`]),
//! still bounds what a phone is sent, and an approval or a question keeps the other half.

use std::collections::{BTreeMap, VecDeque};

use kr_protocol::ids::SessionId;

/// The short window, in milliseconds.
pub const SHORT_WINDOW_MS: u64 = 5 * 60 * 1000;

/// How many pushes fit in the short window.
pub const SHORT_LIMIT: usize = 3;

/// The long window, in milliseconds.
pub const HOUR_MS: u64 = 60 * 60 * 1000;

/// How many pushes fit in an hour.
pub const HOUR_LIMIT: usize = 20;

/// How many finished-turn pushes fit in an hour.
pub const DONE_HOUR_LIMIT: usize = 6;

/// How many sessions are counted at once. A host with more sessions than this that all signal
/// sends no push for a session it has no room to count.
pub const MAX_SESSIONS: usize = 256;

/// What a signal's push is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Class {
    /// A waiting agent, its first push or a repeat.
    Waiting,
    /// A finished turn.
    Done,
}

/// The pushes one session has cost, newest last. Neither list holds more than its own limit.
#[derive(Debug, Default)]
struct Counted {
    pushes: VecDeque<u64>,
    done: VecDeque<u64>,
}

impl Counted {
    fn forget_before(&mut self, steady_ms: u64) {
        for list in [&mut self.pushes, &mut self.done] {
            while list
                .front()
                .is_some_and(|at| steady_ms.saturating_sub(*at) > HOUR_MS)
            {
                list.pop_front();
            }
        }
    }
}

/// The per-session counts of the pushes that agents' signals have caused.
#[derive(Debug, Default)]
pub struct SignalLimits {
    sessions: BTreeMap<SessionId, Counted>,
}

/// Pushes that a pass has produced for one session and that have not left, which the pass counts
/// beside the pushes that have.
#[derive(Clone, Copy, Debug, Default)]
pub struct Waiting {
    /// All of them.
    pub pushes: usize,
    /// Those that tell of a finished turn.
    pub done: usize,
}

impl SignalLimits {
    /// Whether one more push for `session` at `steady_ms` would be allowed, with `waiting` pushes
    /// produced and not yet left counted beside those that have left. Counts nothing.
    #[must_use]
    pub fn allows(
        &self,
        session: SessionId,
        class: Class,
        steady_ms: u64,
        waiting: Waiting,
    ) -> bool {
        let Some(counted) = self.sessions.get(&session) else {
            let room = self.sessions.len() < MAX_SESSIONS
                || self.sessions.values().any(|counted| {
                    counted
                        .pushes
                        .back()
                        .is_none_or(|at| steady_ms.saturating_sub(*at) > HOUR_MS)
                });
            return room
                && waiting.pushes < SHORT_LIMIT
                && waiting.pushes < HOUR_LIMIT
                && (class != Class::Done || waiting.done < DONE_HOUR_LIMIT);
        };
        let within = |list: &VecDeque<u64>, window: u64| {
            list.iter()
                .filter(|at| steady_ms.saturating_sub(**at) <= window)
                .count()
        };
        within(&counted.pushes, SHORT_WINDOW_MS).saturating_add(waiting.pushes) < SHORT_LIMIT
            && within(&counted.pushes, HOUR_MS).saturating_add(waiting.pushes) < HOUR_LIMIT
            && (class != Class::Done
                || within(&counted.done, HOUR_MS).saturating_add(waiting.done) < DONE_HOUR_LIMIT)
    }

    /// Decides one push for `session` at `steady_ms`, a reading of the process's steady clock, and
    /// counts it when it is allowed.
    pub fn admit(&mut self, session: SessionId, class: Class, steady_ms: u64) -> bool {
        if !self.sessions.contains_key(&session) && self.sessions.len() >= MAX_SESSIONS {
            self.sessions.retain(|_, counted| {
                counted.forget_before(steady_ms);
                !counted.pushes.is_empty()
            });
            if self.sessions.len() >= MAX_SESSIONS {
                return false;
            }
        }
        let counted = self.sessions.entry(session).or_default();
        counted.forget_before(steady_ms);
        let recent = counted
            .pushes
            .iter()
            .filter(|at| steady_ms.saturating_sub(**at) <= SHORT_WINDOW_MS)
            .count();
        if recent >= SHORT_LIMIT
            || counted.pushes.len() >= HOUR_LIMIT
            || (class == Class::Done && counted.done.len() >= DONE_HOUR_LIMIT)
        {
            return false;
        }
        counted.pushes.push_back(steady_ms);
        if class == Class::Done {
            counted.done.push_back(steady_ms);
        }
        true
    }
}

/// What an agent's signal caused a delivery to be about. The delivery's row keeps it from the
/// moment the delivery is made, in privacy mode as well, and holds nothing of any content: an item's
/// key, a session, a time and a class. The dispatch reads it where the push is to leave.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SignalPush {
    /// The attention item the push is about.
    pub item: String,
    /// The session whose allowance it uses.
    pub session: SessionId,
    /// When the condition the push is about was first seen, in UTC milliseconds: the occurrence
    /// of the item. A wait that ended and began again is another occurrence.
    pub first_seen_ms: u64,
    /// Which cap of the session it counts against besides the common ones.
    pub class: Class,
}

/// What the record of one delivery says caused it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SignalCause {
    /// No signal caused it: it is an ordinary delivery.
    None,
    /// A signal caused it, and the record says which.
    Signal(SignalPush),
    /// The record is there and cannot be read, or is of a form this build does not know: the push
    /// must not leave.
    Unreadable,
}

/// What the attention store says about the item of a signal's push at the moment the push is to
/// leave.
///
/// A push is decided when its announcement is taken and may wait in the outbox for a transport, so
/// what is true when it was decided may not be true when it goes: the wait may have been cleared,
/// ended with the agent's turn, answered at the terminal or closed with its session.
pub trait SignalStanding: std::fmt::Debug + Send + Sync {
    /// Whether the item named `item` still stands as the occurrence first seen at
    /// `first_seen_ms`, with its pushes still going to the owner's phones.
    fn still_waits(&self, item: &str, first_seen_ms: u64) -> bool;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(byte: u8) -> SessionId {
        SessionId::new(kr_protocol::scalars::Uuid::from_bytes([byte; 16]))
    }

    const START: u64 = 10_000_000;

    #[test]
    fn a_session_is_pushed_three_times_in_five_minutes_and_no_more() {
        let mut limits = SignalLimits::default();
        for index in 0..SHORT_LIMIT {
            assert!(
                limits.admit(session(1), Class::Waiting, START + index as u64),
                "push {index}"
            );
        }
        assert!(!limits.admit(session(1), Class::Waiting, START + 10));
        assert!(
            limits.admit(session(2), Class::Waiting, START + 10),
            "another session has its own count"
        );
        assert!(
            limits.admit(session(1), Class::Waiting, START + SHORT_WINDOW_MS + 3),
            "the window moves on"
        );
    }

    /// "In any five minutes" is every closed span of five minutes: a push made exactly five minutes
    /// ago still counts, so a fourth push at that moment is refused, and one a millisecond later is
    /// not.
    #[test]
    fn a_push_of_exactly_five_minutes_ago_still_counts_and_one_of_a_millisecond_more_does_not() {
        let mut limits = SignalLimits::default();
        for index in 0..SHORT_LIMIT {
            assert!(
                limits.admit(session(1), Class::Waiting, START + index as u64),
                "push {index}"
            );
        }
        assert!(
            !limits.admit(session(1), Class::Waiting, START + SHORT_WINDOW_MS),
            "the first push is exactly five minutes old: the span from it to now holds four"
        );
        assert!(
            limits.admit(session(1), Class::Waiting, START + SHORT_WINDOW_MS + 1),
            "the first push is more than five minutes old, and the refused push was never counted"
        );
    }

    /// The same for the hour: a push of exactly an hour ago still counts.
    #[test]
    fn a_push_of_exactly_an_hour_ago_still_counts_and_one_of_a_millisecond_more_does_not() {
        let mut limits = SignalLimits::default();
        let mut sent = 0;
        // One push every three minutes keeps inside the short window and fills the hour's twenty.
        for index in 0..HOUR_LIMIT as u64 {
            if limits.admit(session(1), Class::Waiting, START + index * 180_000) {
                sent += 1;
            }
        }
        assert_eq!(sent, HOUR_LIMIT);
        assert!(
            !limits.admit(session(1), Class::Waiting, START + HOUR_MS),
            "the first push is exactly an hour old: the span from it to now holds twenty-one"
        );
        assert!(
            limits.admit(session(1), Class::Waiting, START + HOUR_MS + 1),
            "the first push has aged out of the hour"
        );
    }

    #[test]
    fn a_session_is_pushed_twenty_times_an_hour_however_the_pushes_are_spread() {
        let mut limits = SignalLimits::default();
        let mut sent = 0;
        // One push every two and a half minutes keeps inside the short window and reaches the
        // hourly limit.
        for index in 0..24_u64 {
            if limits.admit(session(1), Class::Waiting, START + index * 150_000) {
                sent += 1;
            }
        }
        assert_eq!(sent, HOUR_LIMIT, "twenty in the first hour, not one more");
        assert!(!limits.admit(session(1), Class::Waiting, START + HOUR_MS - 1));
        assert!(limits.admit(
            session(1),
            Class::Waiting,
            START + HOUR_MS + SHORT_WINDOW_MS
        ));
    }

    #[test]
    fn a_finished_turn_has_a_cap_of_its_own_that_waiting_pushes_do_not_use() {
        let mut limits = SignalLimits::default();
        let mut done = 0;
        for index in 0..20_u64 {
            if limits.admit(session(1), Class::Done, START + index * 180_000) {
                done += 1;
            }
        }
        assert_eq!(done, DONE_HOUR_LIMIT);
        // The same hour still has room for a waiting agent, up to the limits every push shares.
        assert!(limits.admit(session(1), Class::Waiting, START + 5 * 60_000 + HOUR_MS / 2));
    }

    #[test]
    fn a_host_counts_a_bounded_number_of_sessions() {
        let mut limits = SignalLimits::default();
        for index in 0..MAX_SESSIONS {
            let byte = u8::try_from(index % 250).expect("a byte");
            let id = SessionId::new(kr_protocol::scalars::Uuid::from_bytes({
                let mut bytes = [byte; 16];
                bytes[0] = u8::try_from(index / 250).expect("a byte");
                bytes
            }));
            assert!(limits.admit(id, Class::Waiting, START));
        }
        assert!(
            !limits.admit(session(255), Class::Waiting, START + 1),
            "no room to count one more, so no push"
        );
        assert!(
            limits.admit(session(255), Class::Waiting, START + HOUR_MS + 1),
            "room again once the earlier counts have aged out"
        );
    }
}
