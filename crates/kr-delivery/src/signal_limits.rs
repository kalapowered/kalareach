//! How many pushes one session may cost one phone for an agent's signals.
//!
//! A hook that signals is a program of the session, and one that loops would page a phone as often
//! as it runs. The limits are the host's own and stand for one session and one phone, not for the
//! item: a wait that ends and begins again is the same session using the same allowance, so a cycle
//! of clears and sets never starts a count over. Repeats of an item count like any other push. A
//! session whose owner has two phones has the limits for each of them, and within these limits each
//! phone is sent the push of every wait.
//!
//! The limits count notifications, and a notification's own attempts do not count against it. Each
//! notification that a pair of a session and a phone has been sent holds one slot: its identifier
//! and the time of its latest admitted claim. A push is claimed where it leaves the host, at the
//! dispatch of the delivery pass, at every attempt of a push that has not left yet
//! ([`SignalLimits::admit`]). The windows are tested against the other notifications' slots alone,
//! and a push that may leave moves its own slot to now, so a push whose provider or relay fails
//! costs one slot for each wait, the same as a push that arrived, and a refused claim changes
//! nothing. No closed span of five minutes holds more than [`SHORT_LIMIT`] distinct notifications
//! that were presented.
//!
//! A push is counted where it leaves the host and not where it is decided: pushes that waited in the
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
//!   every push a signal causes, for one session and one phone;
//! * a finished turn has caps of its own inside those: [`DONE_SHORT_LIMIT`] in any
//!   [`SHORT_WINDOW_MS`] and [`DONE_HOUR_LIMIT`] an hour.
//!
//! The short cap of a finished turn is one place less than the window holds, so finished turns
//! alone cannot fill the window, and they do not hold a wait's first push back by five minutes. A
//! wait whose first push finds the window full is tried again by its repeats, five minutes apart,
//! and it has two. Each repeat is a push under the same limits, so where the window is full again
//! at both, no push of that wait leaves.
//!
//! Two limits remain. The place that the cap keeps is one place for all of a session's waits: where
//! other waits' pushes or repeats fill the window, a new wait reaches the phone, if at all, with a
//! repeat, five or ten minutes late. And a finished turn has no repeat, so the third finished turn
//! inside five minutes sends no push; its item stands in the inbox.
//!
//! A window is a closed span: a slot counts until it is more than the window old, so one that was
//! made exactly five minutes ago still counts, and so does one made exactly an hour ago.
//!
//! Every time here is a reading of the process's own steady clock, which cannot go back: a person
//! or a time service who moves the wall clock neither empties a window nor stretches one.
//!
//! The counts are kept in memory. A restart of the host forgets them, which costs at most one more
//! allowance of pushes for each session and phone after a restart: the phone's own burst and hourly
//! allowance, from which signals may take only half ([`crate::budget::Budget::admit_signal`]),
//! still bounds what a phone is sent, and an approval or a question keeps the other half.

use std::collections::BTreeMap;

use kr_protocol::ids::{NotificationId, SessionId};

use crate::destination::DestinationId;

/// The short window, in milliseconds.
pub const SHORT_WINDOW_MS: u64 = 5 * 60 * 1000;

/// How many pushes fit in the short window.
pub const SHORT_LIMIT: usize = 3;

/// The long window, in milliseconds.
pub const HOUR_MS: u64 = 60 * 60 * 1000;

/// How many pushes fit in an hour.
pub const HOUR_LIMIT: usize = 20;

/// How many finished-turn pushes fit in the short window: one place less than the window holds, so
/// that finished turns alone cannot fill it and a wait's first push is not held back by them.
pub const DONE_SHORT_LIMIT: usize = SHORT_LIMIT - 1;

// The cap keeps a place, and a change of the window's limit cannot take it away.
const _: () = assert!(DONE_SHORT_LIMIT >= 1 && DONE_SHORT_LIMIT < SHORT_LIMIT);

/// How many finished-turn pushes fit in an hour.
pub const DONE_HOUR_LIMIT: usize = 6;

/// How many pairs of a session and a phone are counted at once. A host with more pairs than this
/// that all signal sends no push for a pair it has no room to count.
pub const MAX_SESSIONS: usize = 256;

/// What a signal's push is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Class {
    /// A waiting agent, its first push or a repeat.
    Waiting,
    /// A finished turn.
    Done,
}

/// The place one notification holds in the counts of one session and one phone: where its latest
/// admitted claim was.
#[derive(Clone, Copy, Debug)]
struct Slot {
    notification: NotificationId,
    class: Class,
    at_ms: u64,
}

/// What one session has cost one phone: a slot for each notification that has left it in the last
/// hour. A slot is replaced where its notification is claimed again and never added beside its own,
/// and a claim is admitted only where the other slots leave room, so no more than [`HOUR_LIMIT`]
/// are held.
#[derive(Debug, Default)]
struct Counted {
    slots: Vec<Slot>,
}

impl Counted {
    fn forget_before(&mut self, steady_ms: u64) {
        self.slots
            .retain(|slot| steady_ms.saturating_sub(slot.at_ms) <= HOUR_MS);
    }

    /// The latest time at which any slot was claimed.
    fn newest(&self) -> Option<u64> {
        self.slots.iter().map(|slot| slot.at_ms).max()
    }

    /// How many slots, other than the one of `own`, are within `window` of `steady_ms`, of `class`
    /// alone when one is given.
    fn within(
        &self,
        own: Option<NotificationId>,
        window: u64,
        class: Option<Class>,
        steady_ms: u64,
    ) -> usize {
        self.slots
            .iter()
            .filter(|slot| Some(slot.notification) != own)
            .filter(|slot| class.is_none_or(|only| slot.class == only))
            .filter(|slot| steady_ms.saturating_sub(slot.at_ms) <= window)
            .count()
    }

    /// Whether one more push of `class` fits beside the slots of the notifications other than
    /// `own`, with `waiting` pushes produced and not yet left counted beside them.
    fn fits(
        &self,
        own: Option<NotificationId>,
        class: Class,
        steady_ms: u64,
        waiting: Waiting,
    ) -> bool {
        self.within(own, SHORT_WINDOW_MS, None, steady_ms)
            .saturating_add(waiting.pushes)
            < SHORT_LIMIT
            && self
                .within(own, HOUR_MS, None, steady_ms)
                .saturating_add(waiting.pushes)
                < HOUR_LIMIT
            && (class != Class::Done
                || (self
                    .within(own, SHORT_WINDOW_MS, Some(Class::Done), steady_ms)
                    .saturating_add(waiting.done)
                    < DONE_SHORT_LIMIT
                    && self
                        .within(own, HOUR_MS, Some(Class::Done), steady_ms)
                        .saturating_add(waiting.done)
                        < DONE_HOUR_LIMIT))
    }
}

/// The counts of the pushes that agents' signals have caused, for each pair of a session and a
/// phone.
#[derive(Debug, Default)]
pub struct SignalLimits {
    pairs: BTreeMap<(SessionId, DestinationId), Counted>,
}

/// Pushes that a pass has produced for one session and one phone and that have not left, which the
/// pass counts beside the pushes that have.
#[derive(Clone, Copy, Debug, Default)]
pub struct Waiting {
    /// All of them.
    pub pushes: usize,
    /// Those that tell of a finished turn.
    pub done: usize,
}

impl SignalLimits {
    /// Whether one more push for `session` to `destination` at `steady_ms` would be allowed, with
    /// `waiting` pushes produced and not yet left counted beside the slots of those that have left.
    /// Counts nothing.
    #[must_use]
    pub fn allows(
        &self,
        session: SessionId,
        destination: &DestinationId,
        class: Class,
        steady_ms: u64,
        waiting: Waiting,
    ) -> bool {
        let Some(counted) = self.pairs.get(&(session, destination.clone())) else {
            let room = self.pairs.len() < MAX_SESSIONS
                || self.pairs.values().any(|counted| {
                    counted
                        .newest()
                        .is_none_or(|at| steady_ms.saturating_sub(at) > HOUR_MS)
                });
            return room && Counted::default().fits(None, class, steady_ms, waiting);
        };
        counted.fits(None, class, steady_ms, waiting)
    }

    /// Decides one claim of the push `notification` for `session` to `destination` at `steady_ms`,
    /// a reading of the process's steady clock.
    ///
    /// The windows are tested against the slots of the other notifications of the pair alone. A
    /// claim that is allowed moves the notification's own slot to `steady_ms`, or makes it its
    /// first slot, and never adds a second; one that is refused changes nothing.
    pub fn admit(
        &mut self,
        session: SessionId,
        destination: &DestinationId,
        notification: NotificationId,
        class: Class,
        steady_ms: u64,
    ) -> bool {
        let pair = (session, destination.clone());
        if !self.pairs.contains_key(&pair) && self.pairs.len() >= MAX_SESSIONS {
            self.pairs.retain(|_, counted| {
                counted.forget_before(steady_ms);
                !counted.slots.is_empty()
            });
            if self.pairs.len() >= MAX_SESSIONS {
                return false;
            }
        }
        let counted = self.pairs.entry(pair).or_default();
        counted.forget_before(steady_ms);
        if !counted.fits(Some(notification), class, steady_ms, Waiting::default()) {
            return false;
        }
        let slot = Slot {
            notification,
            class,
            at_ms: steady_ms,
        };
        match counted
            .slots
            .iter_mut()
            .find(|held| held.notification == notification)
        {
            Some(held) => *held = slot,
            None => counted.slots.push(slot),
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

    fn phone(name: &str) -> DestinationId {
        DestinationId::new(name).expect("an identifier")
    }

    fn notification(number: u8) -> NotificationId {
        NotificationId::new(kr_protocol::scalars::Uuid::from_bytes([number; 16]))
    }

    /// One claim of the notification `number` of the session `byte` to `phone`, as a waiting
    /// agent's push.
    fn claim(
        limits: &mut SignalLimits,
        byte: u8,
        phone: &DestinationId,
        number: u8,
        at_ms: u64,
    ) -> bool {
        limits.admit(
            session(byte),
            phone,
            notification(number),
            Class::Waiting,
            at_ms,
        )
    }

    /// One claim of the notification `number` of the session `byte` to `phone`, as a finished
    /// turn's push.
    fn finished(
        limits: &mut SignalLimits,
        byte: u8,
        phone: &DestinationId,
        number: u8,
        at_ms: u64,
    ) -> bool {
        limits.admit(
            session(byte),
            phone,
            notification(number),
            Class::Done,
            at_ms,
        )
    }

    const START: u64 = 10_000_000;

    /// Claims as many finished turns as the short cap holds, the notifications numbered from 1 and
    /// a second apart from `START`, and says that each of them was admitted.
    fn hold_the_short_cap_of_finished_turns(
        limits: &mut SignalLimits,
        byte: u8,
        phone: &DestinationId,
    ) {
        for index in 0..DONE_SHORT_LIMIT {
            let number = u8::try_from(index).expect("a small number") + 1;
            assert!(
                finished(limits, byte, phone, number, START + index as u64 * 1_000),
                "finished turn {number} is within the short cap"
            );
        }
    }

    #[test]
    fn a_session_is_pushed_three_times_in_five_minutes_and_no_more() {
        let mut limits = SignalLimits::default();
        let main = phone("phone");
        for index in 0..SHORT_LIMIT {
            let number = u8::try_from(index).expect("a small number");
            assert!(
                claim(&mut limits, 1, &main, number, START + index as u64),
                "push {index}"
            );
        }
        assert!(
            !claim(&mut limits, 1, &main, 3, START + 10),
            "a fourth distinct push in five minutes"
        );
        assert!(
            claim(&mut limits, 2, &main, 3, START + 10),
            "another session has its own count"
        );
        assert!(
            claim(&mut limits, 1, &main, 3, START + SHORT_WINDOW_MS + 3),
            "the window moves on"
        );
    }

    /// A notification holds one slot for its session and its phone, and the slot moves to the latest
    /// claim that was admitted. Each group has a session of its own, and every claim says which it is.
    #[test]
    fn a_notification_holds_one_slot_that_moves_at_each_admitted_claim() {
        let mut limits = SignalLimits::default();
        let main = phone("phone");
        let t = START;

        // (1) Four attempts of one notification hold one slot, so two more notifications are
        // admitted beside it and a fourth is refused.
        for (when, claim_of_n1) in [
            (t, "N1 at T"),
            (t + 1_000, "N1 at T+1000"),
            (t + 3_000, "N1 at T+3000"),
            (t + 7_000, "N1 at T+7000"),
        ] {
            assert!(claim(&mut limits, 1, &main, 1, when), "{claim_of_n1}");
        }
        assert!(
            claim(&mut limits, 1, &main, 2, t + 8_000),
            "N2 at T+8000: four attempts of N1 hold one slot"
        );
        assert!(
            claim(&mut limits, 1, &main, 3, t + 8_000),
            "N3 at T+8000: still one slot for N1"
        );
        assert!(
            !claim(&mut limits, 1, &main, 4, t + 8_000),
            "N4 at T+8000: three other notifications hold the window"
        );

        // (2) A claim that is admitted moves the slot: three notifications that are claimed again
        // at T+250000 hold the window until five minutes after that.
        for number in 1..=3 {
            assert!(claim(&mut limits, 2, &main, number, t), "N{number} at T");
        }
        for number in 1..=3 {
            assert!(
                claim(&mut limits, 2, &main, number, t + 250_000),
                "N{number} again at T+250000"
            );
        }
        assert!(
            !claim(&mut limits, 2, &main, 4, t + SHORT_WINDOW_MS + 1),
            "N4 at T+300001: the three slots moved to T+250000 and are fifty seconds old"
        );
        assert!(
            claim(&mut limits, 2, &main, 4, t + 250_000 + SHORT_WINDOW_MS + 1),
            "N4 five minutes and a millisecond after the slots' latest claim"
        );

        // (3) A claim of a notification that is known is tested like any other: three that fell
        // out of the window come back beside one that is new, and the third is refused.
        assert!(claim(&mut limits, 3, &main, 1, t), "N1 at T");
        assert!(
            claim(&mut limits, 3, &main, 2, t + 400_000),
            "N2 at T+400000"
        );
        assert!(
            claim(&mut limits, 3, &main, 3, t + 800_000),
            "N3 at T+800000"
        );
        assert!(
            claim(&mut limits, 3, &main, 5, t + 1_500_000),
            "N5 at T+1500000, a new notification"
        );
        assert!(
            claim(&mut limits, 3, &main, 1, t + 1_500_000),
            "N1 again at T+1500000: with N5 in the window there is room for it"
        );
        assert!(
            claim(&mut limits, 3, &main, 2, t + 1_500_000),
            "N2 again at T+1500000: N5 and N1 hold the window and there is room for one more"
        );
        assert!(
            !claim(&mut limits, 3, &main, 3, t + 1_500_000),
            "N3 again at T+1500000: N5, N1 and N2 hold the window, and N3 is a known notification"
        );

        // (4) The phone is part of the key: the window of one phone does not use the other's.
        let other = phone("tablet");
        for number in 1..=3 {
            assert!(
                claim(&mut limits, 4, &main, number, t),
                "N{number} to the first phone at T"
            );
        }
        assert!(
            !claim(&mut limits, 4, &main, 4, t),
            "N4 to the first phone at T: its window is full"
        );
        assert!(
            claim(&mut limits, 4, &other, 5, t),
            "the same wait for the second phone of the session at T: a window of its own"
        );
        for number in 6..=7 {
            assert!(
                claim(&mut limits, 4, &other, number, t),
                "N{number} to the second phone at T"
            );
        }
        assert!(
            !claim(&mut limits, 4, &other, 8, t),
            "a fourth to the second phone at T: its window is full too"
        );
    }

    /// "In any five minutes" is every closed span of five minutes: a push made exactly five minutes
    /// ago still counts, so a fourth push at that moment is refused, and one a millisecond later is
    /// not.
    #[test]
    fn a_push_of_exactly_five_minutes_ago_still_counts_and_one_of_a_millisecond_more_does_not() {
        let mut limits = SignalLimits::default();
        let main = phone("phone");
        for index in 0..SHORT_LIMIT {
            let number = u8::try_from(index).expect("a small number");
            assert!(
                claim(&mut limits, 1, &main, number, START + index as u64),
                "push {index}"
            );
        }
        assert!(
            !claim(&mut limits, 1, &main, 3, START + SHORT_WINDOW_MS),
            "the first push is exactly five minutes old: the span from it to now holds four"
        );
        assert!(
            claim(&mut limits, 1, &main, 3, START + SHORT_WINDOW_MS + 1),
            "the first push is more than five minutes old, and the refused push was never counted"
        );
    }

    /// The same for the hour: a push of exactly an hour ago still counts.
    #[test]
    fn a_push_of_exactly_an_hour_ago_still_counts_and_one_of_a_millisecond_more_does_not() {
        let mut limits = SignalLimits::default();
        let main = phone("phone");
        let mut sent = 0;
        // One push every three minutes keeps inside the short window and fills the hour's twenty.
        for index in 0..HOUR_LIMIT as u64 {
            let number = u8::try_from(index).expect("a small number");
            if claim(&mut limits, 1, &main, number, START + index * 180_000) {
                sent += 1;
            }
        }
        assert_eq!(sent, HOUR_LIMIT);
        assert!(
            !claim(&mut limits, 1, &main, 100, START + HOUR_MS),
            "the first push is exactly an hour old: the span from it to now holds twenty-one"
        );
        assert!(
            claim(&mut limits, 1, &main, 100, START + HOUR_MS + 1),
            "the first push has aged out of the hour"
        );
    }

    #[test]
    fn a_session_is_pushed_twenty_times_an_hour_however_the_pushes_are_spread() {
        let mut limits = SignalLimits::default();
        let main = phone("phone");
        let mut sent = 0;
        // One push every two and a half minutes keeps inside the short window and reaches the
        // hourly limit.
        for index in 0..24_u64 {
            let number = u8::try_from(index).expect("a small number");
            if claim(&mut limits, 1, &main, number, START + index * 150_000) {
                sent += 1;
            }
        }
        assert_eq!(sent, HOUR_LIMIT, "twenty in the first hour, not one more");
        assert!(
            !claim(&mut limits, 1, &main, 100, START + HOUR_MS - 1),
            "a twenty-first notification in the hour"
        );
        assert!(
            claim(
                &mut limits,
                1,
                &main,
                100,
                START + HOUR_MS + SHORT_WINDOW_MS
            ),
            "the hour has moved on"
        );
    }

    /// The hour's twenty are slots too: one notification that is claimed again and again for an
    /// hour holds one of them, however often it is claimed.
    #[test]
    fn a_notification_that_is_claimed_again_holds_one_of_the_hours_twenty() {
        let mut limits = SignalLimits::default();
        let main = phone("phone");
        // Nineteen others, one every three minutes, and one that is claimed at each of them.
        for index in 0..19_u64 {
            let number = u8::try_from(index).expect("a small number") + 1;
            let at = START + index * 180_000;
            assert!(claim(&mut limits, 1, &main, number, at), "other {number}");
            assert!(
                claim(&mut limits, 1, &main, 0, at),
                "the repeated push at {at}"
            );
        }
        assert!(
            claim(&mut limits, 1, &main, 0, START + 19 * 180_000),
            "the repeated push once more: it holds one of the twenty, and the others are nineteen"
        );
        assert!(
            !claim(&mut limits, 1, &main, 100, START + 19 * 180_000),
            "a twenty-first notification in the hour: twenty slots are held"
        );
    }

    #[test]
    fn a_finished_turn_has_a_cap_of_its_own_that_waiting_pushes_do_not_use() {
        let mut limits = SignalLimits::default();
        let main = phone("phone");
        let mut done = 0;
        for index in 0..20_u64 {
            let number = u8::try_from(index).expect("a small number");
            if limits.admit(
                session(1),
                &main,
                notification(number),
                Class::Done,
                START + index * 180_000,
            ) {
                done += 1;
            }
        }
        assert_eq!(done, DONE_HOUR_LIMIT);
        // The same hour still has room for a waiting agent, up to the limits every push shares.
        assert!(
            claim(&mut limits, 1, &main, 100, START + 5 * 60_000 + HOUR_MS / 2),
            "a waiting agent beside the finished turns"
        );
    }

    /// Finished turns alone cannot fill the short window: the turns up to the short cap are pushed,
    /// the next one inside five minutes is neither allowed nor admitted, and a wait finds the place
    /// that the cap keeps, in the test of the decision and in the claim. The window is then full
    /// for everything.
    #[test]
    fn finished_turns_alone_cannot_fill_the_short_window_so_a_wait_still_finds_a_place() {
        let mut limits = SignalLimits::default();
        let main = phone("phone");
        let none = Waiting::default();
        hold_the_short_cap_of_finished_turns(&mut limits, 1, &main);
        let next = START + DONE_SHORT_LIMIT as u64 * 1_000;
        assert!(
            !limits.allows(session(1), &main, Class::Done, next, none),
            "a finished turn past the short cap is not allowed"
        );
        assert!(
            !finished(&mut limits, 1, &main, 100, next),
            "a finished turn past the short cap is refused"
        );
        assert!(
            limits.allows(session(1), &main, Class::Waiting, next, none),
            "a wait is allowed beside the finished turns"
        );
        assert!(
            claim(&mut limits, 1, &main, 101, next),
            "a wait takes the place that the cap keeps"
        );
        assert!(
            !claim(&mut limits, 1, &main, 102, next + 1_000),
            "the window is full now: a second wait finds no place"
        );
        assert!(
            !finished(&mut limits, 1, &main, 103, next + 1_000),
            "and so is a finished turn"
        );
    }

    /// The pushes that a pass has produced and that have not left count against the short cap of
    /// finished turns as they count against the hour's: where the pass has made as many finished
    /// turns as the cap holds, the next one is not allowed and a wait is. The pair is counted
    /// already, by a wait that left too long ago to be in the short window.
    #[test]
    fn the_pushes_a_pass_has_produced_count_against_the_short_cap_of_finished_turns() {
        let mut limits = SignalLimits::default();
        let main = phone("phone");
        assert!(claim(&mut limits, 1, &main, 1, START), "a wait that left");
        let now = START + SHORT_WINDOW_MS + 1_000;
        let made = Waiting {
            pushes: DONE_SHORT_LIMIT,
            done: DONE_SHORT_LIMIT,
        };
        assert!(
            !limits.allows(session(1), &main, Class::Done, now, made),
            "a finished turn past the cap that the pass has made"
        );
        assert!(
            limits.allows(session(1), &main, Class::Waiting, now, made),
            "a wait finds the place that the cap keeps"
        );
        let one_short = Waiting {
            pushes: DONE_SHORT_LIMIT - 1,
            done: DONE_SHORT_LIMIT - 1,
        };
        assert!(
            limits.allows(session(1), &main, Class::Done, now, one_short),
            "one finished turn short of the cap, one more is allowed"
        );
        // The count is of finished turns: waits that the pass has made are no finished turns.
        let waits_only = Waiting {
            pushes: DONE_SHORT_LIMIT,
            done: 0,
        };
        assert!(
            limits.allows(session(1), &main, Class::Done, now, waits_only),
            "waits that the pass has made do not count against the cap of finished turns"
        );
    }

    /// A notification's own slot does not count against it: where finished turns hold the short
    /// cap, the push of the last of them that is tried again is admitted, and a new turn is still
    /// refused.
    #[test]
    fn a_finished_turns_own_slot_does_not_count_against_the_short_cap_at_its_retry() {
        let mut limits = SignalLimits::default();
        let main = phone("phone");
        hold_the_short_cap_of_finished_turns(&mut limits, 1, &main);
        let last = u8::try_from(DONE_SHORT_LIMIT).expect("a small number");
        let retry = START + DONE_SHORT_LIMIT as u64 * 1_000;
        assert!(
            finished(&mut limits, 1, &main, last, retry),
            "the last finished turn's push, tried again: its own slot is not counted against it"
        );
        assert!(
            !finished(&mut limits, 1, &main, 100, retry),
            "a new finished turn is still refused beside the cap"
        );
    }

    /// The window moves: a finished turn's slot that is exactly five minutes old still counts, and
    /// one that is older no longer holds the cap, so the next turn is admitted.
    #[test]
    fn the_short_cap_of_finished_turns_moves_with_the_window() {
        let mut limits = SignalLimits::default();
        let main = phone("phone");
        hold_the_short_cap_of_finished_turns(&mut limits, 1, &main);
        assert!(
            !finished(&mut limits, 1, &main, 100, START + SHORT_WINDOW_MS),
            "the first finished turn is exactly five minutes old and still counts"
        );
        assert!(
            finished(&mut limits, 1, &main, 100, START + SHORT_WINDOW_MS + 1),
            "the first finished turn is more than five minutes old: the cap has room again"
        );
    }

    /// A pair that has no slot yet has the short cap of finished turns too: where the pass has made
    /// as many finished turns as the cap holds, the next one is not allowed, a wait is, and one
    /// finished turn short of the cap another is.
    #[test]
    fn a_pair_that_is_not_counted_yet_has_the_short_cap_of_finished_turns_too() {
        let limits = SignalLimits::default();
        let main = phone("phone");
        let made = Waiting {
            pushes: DONE_SHORT_LIMIT,
            done: DONE_SHORT_LIMIT,
        };
        assert!(
            !limits.allows(session(1), &main, Class::Done, START, made),
            "a finished turn past the cap that the pass has made"
        );
        assert!(
            limits.allows(session(1), &main, Class::Waiting, START, made),
            "a wait finds the place that the cap keeps"
        );
        let one_short = Waiting {
            pushes: DONE_SHORT_LIMIT - 1,
            done: DONE_SHORT_LIMIT - 1,
        };
        assert!(
            limits.allows(session(1), &main, Class::Done, START, one_short),
            "one finished turn short of the cap, one more is allowed"
        );
    }

    /// A wait that holds a place does not count against the caps of finished turns, which count
    /// finished turns alone. With a wait claimed first, as many finished turns as the short cap holds
    /// are all admitted and the next is refused. In the hour, as many waits as the hour's cap holds
    /// for finished turns, each more than five minutes after the one before, leave the finished
    /// turns that cap whole: one is admitted.
    #[test]
    fn a_wait_that_holds_a_place_does_not_count_against_the_caps_of_finished_turns() {
        let mut limits = SignalLimits::default();
        let main = phone("phone");
        assert!(
            claim(&mut limits, 1, &main, 1, START),
            "a wait takes a place first"
        );
        for index in 0..DONE_SHORT_LIMIT {
            let number = u8::try_from(index).expect("a small number") + 2;
            assert!(
                finished(
                    &mut limits,
                    1,
                    &main,
                    number,
                    START + 1_000 + index as u64 * 1_000
                ),
                "finished turn {index} is admitted beside the wait: the short cap counts finished \
                 turns alone"
            );
        }
        assert!(
            !finished(
                &mut limits,
                1,
                &main,
                100,
                START + 1_000 + DONE_SHORT_LIMIT as u64 * 1_000
            ),
            "the next finished turn is refused"
        );

        // The hour: waits more than five minutes apart fill no short window.
        let apart = SHORT_WINDOW_MS + 60_000;
        for index in 0..DONE_HOUR_LIMIT {
            let number = u8::try_from(index).expect("a small number");
            assert!(
                claim(&mut limits, 2, &main, number, START + index as u64 * apart),
                "wait {index}"
            );
        }
        assert!(
            finished(
                &mut limits,
                2,
                &main,
                100,
                START + DONE_HOUR_LIMIT as u64 * apart
            ),
            "a finished turn is admitted beside as many waits as the hour's cap holds"
        );
    }

    #[test]
    fn a_host_counts_a_bounded_number_of_pairs_of_a_session_and_a_phone() {
        let mut limits = SignalLimits::default();
        let main = phone("phone");
        for index in 0..MAX_SESSIONS {
            let byte = u8::try_from(index % 250).expect("a byte");
            let id = SessionId::new(kr_protocol::scalars::Uuid::from_bytes({
                let mut bytes = [byte; 16];
                bytes[0] = u8::try_from(index / 250).expect("a byte");
                bytes
            }));
            assert!(
                limits.admit(id, &main, notification(1), Class::Waiting, START),
                "pair {index}"
            );
        }
        assert!(
            !claim(&mut limits, 255, &main, 1, START + 1),
            "no room to count one more, so no push"
        );
        assert!(
            claim(&mut limits, 255, &main, 1, START + HOUR_MS + 1),
            "room again once the earlier counts have aged out"
        );
    }
}
