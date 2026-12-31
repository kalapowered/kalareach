// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What was asked of a machine and hasn't been answered. Each has its own key, so it can be sent
//! again after a reconnect and the machine still does it once.
//!
//! What the person asks for has two limits. The machine begins it by the first or never, and the
//! phone waits until the second, which leaves time for the work and the reply. So the phone says that
//! nothing came only of what is not done, or of what it could not hear about.

use crate::model::now;
use crate::palette::does;
use crate::store::random_name;
use crate::trouble::Trouble;
use kr_wire::{Call, Got, Request};
use std::collections::{BTreeMap, HashSet};
use std::time::Duration;
use tokio::sync::oneshot;
use tokio::time::Instant;

/// The longest that a machine takes over what it has begun, and for the reply to get back. A start
/// that waits for a window that never shows is the longest.
pub(crate) const TAKES: Duration = Duration::from_secs(30);
/// How long a reply is given to get back, for a call that must be over by a set time.
pub(crate) const BACK: Duration = Duration::from_secs(3);

/// Who waits for a reply.
pub(crate) enum Done {
    Reply(oneshot::Sender<Result<Got, Trouble>>),
    /// Something the person said, by its id in the outbox.
    Say(String),
    /// The push pass that the machine now has, and whether it was told to say nothing of a
    /// finished turn.
    Push {
        quiet: bool,
    },
    Nothing,
}

pub(crate) struct Waiting {
    pub call: Call,
    /// The machine begins it by then or never. By the clock on the wall, which also goes on while
    /// the phone sleeps, so that nothing is done long after the person meant it. Nothing: whenever.
    pub begin: Option<u64>,
    /// Stop waiting for the reply then. Nothing: never.
    pub until: Option<u64>,
    pub done: Done,
    /// The key it has from before. Nothing: it gets a new one.
    pub key: Option<String>,
    /// The session, for a line that may count on the one before it, as `rm` does on a `cd`.
    pub line: Option<String>,
}

impl Waiting {
    /// Waited for until `until`, and begun by then too.
    pub(crate) fn new(call: Call, until: Option<u64>, done: Done) -> Waiting {
        Waiting { call, begin: until, until, done, key: None, line: None }
    }

    /// To be begun within `limit`, and then given the time it takes.
    pub(crate) fn within(call: Call, limit: Duration, done: Done) -> Waiting {
        // Nobody hears what became of it, or it only reads: nothing to wait longer for.
        let learns = !matches!(done, Done::Nothing) && !only_reads(&call);
        let until = limit + if learns { TAKES } else { Duration::ZERO };
        Waiting::by(call, limit, until, done)
    }

    /// To be begun within `begin`, and waited for no longer than `until`.
    pub(crate) fn by(call: Call, begin: Duration, until: Duration, done: Done) -> Waiting {
        let now = now();
        let at = |limit: Duration| Some(now + limit.as_millis() as u64);
        Waiting { call, begin: at(begin), until: at(until), done, key: None, line: None }
    }
}

/// Nothing happens on the machine by it, so nobody need wait to learn what did.
fn only_reads(call: &Call) -> bool {
    matches!(call, Call::Older { .. } | Call::Output { .. } | Call::Folders { .. } | Call::Phones)
}

/// The session whose program this stops, as the machine sees it.
fn stops(call: &Call) -> Option<&str> {
    match call {
        Call::Press { session, keys, .. } if keys == &["ctrl+c"] => Some(session),
        Call::Run { session, command, .. } if does(command) == Some("stop") => Some(session),
        _ => None,
    }
}

struct Pending {
    waiting: Waiting,
    key: String,
    /// On the connection that there is now.
    sent: Option<Instant>,
    ever_sent: bool,
    /// It went out on an earlier connection, so nobody knows whether it arrived.
    doubted: bool,
    /// A line that still waited here when a Stop from after it went out. From then on it is only
    /// asked about: whoever stops doesn't mean what was to run next.
    stopped: bool,
}

impl Pending {
    /// When it is given up: what never left has only to be begun, and what did is waited for.
    fn by(&self) -> Option<u64> {
        if self.ever_sent { self.waiting.until } else { self.waiting.begin }
    }

    fn late(&self) -> bool {
        self.by().is_some_and(|by| by <= now())
    }
}

#[derive(Default)]
pub(crate) struct Calls {
    last: u64,
    list: BTreeMap<u64, Pending>,
    /// What the machine on the other end speaks.
    wire: u32,
}

impl Calls {
    pub(crate) fn welcomed(&mut self, wire: u32) {
        self.wire = wire;
    }

    pub(crate) fn add(&mut self, waiting: Waiting) -> u64 {
        // A newer pass takes the place of one that hasn't arrived.
        if matches!(waiting.call, Call::SetPush { .. }) {
            self.list.retain(|_, held| !matches!(held.waiting.call, Call::SetPush { .. }));
        }
        self.last += 1;
        let key = waiting.key.clone().unwrap_or_else(random_name);
        // Something said has a limit from when it first went out, maybe before the app was ended.
        let doubted = matches!(waiting.done, Done::Say(_)) && waiting.until.is_some();
        let pending =
            Pending { waiting, key, sent: None, ever_sent: false, doubted, stopped: false };
        self.list.insert(self.last, pending);
        self.last
    }

    /// The frame for a call, which counts as sent from now on. Nothing if there is no such call or
    /// it is too late for it.
    pub(crate) fn request(&mut self, id: u64) -> Option<Request> {
        let wire = self.wire;
        let pending = self.list.get_mut(&id).filter(|pending| !pending.late())?;
        // Too late to begin: only a machine that knows of that may be asked what became of it. One
        // from before would do it now.
        let over = pending.stopped || pending.waiting.begin.is_some_and(|begin| begin <= now());
        if over && wire < kr_wire::WITHIN {
            return None;
        }
        pending.sent = Some(Instant::now());
        pending.ever_sent = true;
        // What only reads or looks is as good done twice, and needn't be remembered there.
        let harmless = matches!(
            pending.waiting.call,
            Call::Follow { .. } | Call::Unfollow { .. } | Call::Ping
        );
        let key = (!harmless).then(|| pending.key.clone());
        // Nothing left of it: the machine only says what became of a copy that it got before.
        let left = |begin: u64| u32::try_from(begin.saturating_sub(now())).unwrap_or(u32::MAX);
        let within = if over { Some(0) } else { pending.waiting.begin.map(left) };
        let call = pending.waiting.call.clone();
        if let Some(session) = stops(&call).filter(|_| wire >= kr_wire::WITHIN) {
            let waits = |held: &&mut Pending| {
                held.sent.is_none() && held.waiting.line.as_deref() == Some(session)
            };
            let before = self.list.range_mut(..id).map(|(_, held)| held);
            before.filter(waits).for_each(|held| held.stopped = true);
        }
        Some(Request { id, key, within, call })
    }

    /// The outbox id and the key, if this is something the person said.
    pub(crate) fn said(&self, id: u64) -> Option<(String, String)> {
        let pending = self.list.get(&id)?;
        match &pending.waiting.done {
            Done::Say(said) => Some((said.clone(), pending.key.clone())),
            _ => None,
        }
    }

    /// Gives up on a call then.
    pub(crate) fn until(&mut self, id: u64, until: u64) {
        if let Some(pending) = self.list.get_mut(&id) {
            (pending.waiting.begin, pending.waiting.until) = (Some(until), Some(until));
        }
    }

    /// The person left the session's page. That they saw it counts only if it arrives now: later it
    /// would also say so of what came since.
    pub(crate) fn left(&mut self, session: &str) {
        let seen = |call: &Call| matches!(call, Call::Seen { session: of } if of == session);
        self.list.retain(|_, pending| !seen(&pending.waiting.call));
    }

    pub(crate) fn drop_call(&mut self, id: u64) {
        self.list.remove(&id);
    }

    /// What is to go out now. A line waits while one before it is in doubt.
    pub(crate) fn unsent(&self) -> Vec<u64> {
        let mut doubted = HashSet::new();
        let mut goes = |pending: &Pending| {
            let line = pending.waiting.line.as_ref();
            let waits = line.is_some_and(|line| doubted.contains(line));
            doubted.extend(line.filter(|_| pending.doubted).cloned());
            pending.sent.is_none() && !waits
        };
        self.list.iter().filter(|(_, pending)| goes(pending)).map(|(id, _)| *id).collect()
    }

    pub(crate) fn answered(&mut self, id: u64) -> Option<Waiting> {
        self.list.remove(&id).map(|pending| pending.waiting)
    }

    /// The connection is gone. What was asked goes again on the next one. What only looked after
    /// this one is dropped: the next connection asks for what is on screen then.
    pub(crate) fn lost(&mut self) {
        self.list.retain(|_, pending| {
            !matches!(
                pending.waiting.call,
                Call::Follow { .. } | Call::Unfollow { .. } | Call::Ping
            )
        });
        for pending in self.list.values_mut() {
            pending.sent = None;
            pending.doubted |= pending.ever_sent;
        }
    }

    /// Takes out what has waited too long, and says of each whether it was ever sent.
    pub(crate) fn expired(&mut self) -> Vec<(Waiting, bool)> {
        let late: Vec<u64> =
            self.list.iter().filter(|(_, p)| p.late()).map(|(id, _)| *id).collect();
        late.iter()
            .filter_map(|id| self.list.remove(id))
            .map(|pending| (pending.waiting, pending.ever_sent))
            .collect()
    }

    pub(crate) fn next_deadline(&self) -> Option<Instant> {
        let until = self.list.values().filter_map(Pending::by).min()?;
        Some(Instant::now() + Duration::from_millis(until.saturating_sub(now())))
    }

    /// Since when something on this connection has waited for its reply.
    pub(crate) fn waiting_since(&self) -> Option<Instant> {
        self.list.values().filter_map(|pending| pending.sent).min()
    }

    /// Takes back something the person said.
    pub(crate) fn cancel(&mut self, said: &str) {
        self.list
            .retain(|_, pending| !matches!(&pending.waiting.done, Done::Say(held) if held == said));
    }

    pub(crate) fn drain(&mut self) -> Vec<Waiting> {
        std::mem::take(&mut self.list).into_values().map(|pending| pending.waiting).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close() -> Call {
        Call::Close { session: "one".into() }
    }

    #[test]
    fn what_may_no_longer_be_begun_is_asked_about_only_where_that_is_known() {
        for (wire, asked) in [(kr_wire::WITHIN - 1, false), (kr_wire::WITHIN, true)] {
            let mut calls = Calls::default();
            calls.welcomed(wire);
            let (answer, _heard) = oneshot::channel();
            let limit = Duration::from_millis(500);
            let id = calls.add(Waiting::by(close(), limit, TAKES, Done::Reply(answer)));
            assert!(calls.request(id).is_some());
            calls.lost();
            std::thread::sleep(limit);
            let again = calls.request(id).map(|request| request.within);
            assert_eq!(again, asked.then_some(Some(0)), "wire {wire}");
        }
    }

    #[test]
    fn no_line_runs_after_the_stop_that_was_pressed_behind_it() {
        let run = |command: &str| Call::Run {
            session: "one".into(),
            front: 1,
            command: command.into(),
            value: None,
        };
        let press =
            |key: &str| Call::Press { session: "one".into(), front: 1, keys: vec![key.into()] };
        let calls = [run("shell/stop"), press("ctrl+c"), run("shell/enter"), press("enter")];
        for (call, stops) in calls.into_iter().zip([true, true, false, false]) {
            let mut calls = Calls::default();
            calls.welcomed(kr_wire::WITHIN);
            let say = |calls: &mut Calls, session: &str, said: &str| {
                let hour = Some(now() + 3_600_000);
                let line = Some(session.to_owned());
                calls.add(Waiting { line, ..Waiting::new(close(), hour, Done::Say(said.into())) })
            };
            let (first, second) = (say(&mut calls, "one", "1"), say(&mut calls, "one", "2"));
            let (other, elsewhere) = (say(&mut calls, "two", "3"), say(&mut calls, "two", "4"));
            for id in [first, second, other, elsewhere] {
                assert!(calls.request(id).is_some());
            }
            let key = calls.said(second).unwrap().1;
            let call = calls.add(Waiting::within(call, TAKES, Done::Nothing));
            calls.lost();
            // The second line waits, as nobody knows yet whether the first arrived.
            assert_eq!(calls.unsent(), [first, other, call]);
            for id in [first, other, call] {
                assert_ne!(calls.request(id).unwrap().within, Some(0));
            }
            let later = say(&mut calls, "one", "5");
            // Also when this connection is lost too.
            calls.lost();
            calls.answered(first);
            let asked = calls.request(second).unwrap();
            assert_eq!((asked.within == Some(0), asked.key), (stops, Some(key)));
            calls.answered(second);
            assert_ne!(calls.request(later).unwrap().within, Some(0), "said after it");
            calls.answered(other);
            assert_ne!(calls.request(elsewhere).unwrap().within, Some(0), "another session");
        }
    }

    #[test]
    fn what_nobody_hears_of_is_not_waited_for() {
        let limit = Duration::from_secs(10);
        let typed = Waiting::within(close(), limit, Done::Nothing);
        assert_eq!(typed.until, typed.begin);
        let (answer, _heard) = oneshot::channel();
        let asked = Waiting::within(close(), limit, Done::Reply(answer));
        assert_eq!(asked.until, asked.begin.map(|begin| begin + TAKES.as_millis() as u64));
    }
}
