// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What was asked of a machine and hasn't been answered. Each has its own key, so it can be sent
//! again after a reconnect and the machine still does it once.

use crate::model::now;
use crate::store::random_name;
use crate::trouble::Trouble;
use kr_wire::{Call, Got, Request};
use std::collections::BTreeMap;
use std::time::Duration;
use tokio::sync::oneshot;
use tokio::time::Instant;

/// Who waits for a reply.
pub(crate) enum Done {
    Reply(oneshot::Sender<Result<Got, Trouble>>),
    /// Something the person said, by its id in the outbox.
    Say(String),
    /// The push pass that the machine now has.
    Push,
    /// Asks whether the connection still works. Not sent again on the next one.
    Probe(oneshot::Sender<bool>),
    Nothing,
}

pub(crate) struct Waiting {
    pub call: Call,
    /// Give up then. By the clock on the wall, which also goes on while the phone sleeps, so that
    /// nothing goes to a machine long after the person meant it. Nothing: never.
    pub until: Option<u64>,
    pub done: Done,
    /// The key it has from before. Nothing: it gets a new one.
    pub key: Option<String>,
}

impl Waiting {
    pub(crate) fn new(call: Call, until: Option<u64>, done: Done) -> Waiting {
        Waiting { call, until, done, key: None }
    }

    /// Given up after `limit`.
    pub(crate) fn within(call: Call, limit: Duration, done: Done) -> Waiting {
        Waiting::new(call, Some(now() + limit.as_millis() as u64), done)
    }

    fn late(&self) -> bool {
        self.until.is_some_and(|until| until <= now())
    }
}

struct Pending {
    waiting: Waiting,
    key: String,
    /// On the connection that there is now.
    sent: Option<Instant>,
    ever_sent: bool,
}

#[derive(Default)]
pub(crate) struct Calls {
    last: u64,
    list: BTreeMap<u64, Pending>,
}

impl Calls {
    pub(crate) fn add(&mut self, waiting: Waiting) -> u64 {
        // A newer pass takes the place of one that hasn't arrived.
        if matches!(waiting.call, Call::SetPush { .. }) {
            self.list.retain(|_, held| !matches!(held.waiting.call, Call::SetPush { .. }));
        }
        self.last += 1;
        let key = waiting.key.clone().unwrap_or_else(random_name);
        let pending = Pending { waiting, key, sent: None, ever_sent: false };
        self.list.insert(self.last, pending);
        self.last
    }

    /// The frame for a call, which counts as sent from now on. Nothing if there is no such call or
    /// it is too late for it.
    pub(crate) fn request(&mut self, id: u64) -> Option<Request> {
        let pending = self.list.get_mut(&id).filter(|pending| !pending.waiting.late())?;
        pending.sent = Some(Instant::now());
        pending.ever_sent = true;
        // What only reads or looks is as good done twice, and needn't be remembered there.
        let harmless = matches!(
            pending.waiting.call,
            Call::Follow { .. } | Call::Unfollow { .. } | Call::Ping
        );
        let key = (!harmless).then(|| pending.key.clone());
        Some(Request { id, key, call: pending.waiting.call.clone() })
    }

    /// The outbox id, if this is something the person said.
    pub(crate) fn said(&self, id: u64) -> Option<String> {
        match &self.list.get(&id)?.waiting.done {
            Done::Say(said) => Some(said.clone()),
            _ => None,
        }
    }

    /// Gives up on a call then.
    pub(crate) fn until(&mut self, id: u64, until: u64) {
        if let Some(pending) = self.list.get_mut(&id) {
            pending.waiting.until = Some(until);
        }
    }

    pub(crate) fn drop_call(&mut self, id: u64) {
        self.list.remove(&id);
    }

    pub(crate) fn unsent(&self) -> Vec<u64> {
        self.list.iter().filter(|(_, p)| p.sent.is_none()).map(|(id, _)| *id).collect()
    }

    pub(crate) fn answered(&mut self, id: u64) -> Option<Waiting> {
        self.list.remove(&id).map(|pending| pending.waiting)
    }

    /// The connection is gone. What was asked goes again on the next one. What only looked after
    /// this one is dropped: the next connection asks for what is on screen then.
    pub(crate) fn lost(&mut self) {
        self.list.retain(|_, pending| {
            !matches!(pending.waiting.done, Done::Probe(_))
                && !matches!(
                    pending.waiting.call,
                    Call::Follow { .. } | Call::Unfollow { .. } | Call::Ping
                )
        });
        for pending in self.list.values_mut() {
            pending.sent = None;
        }
    }

    /// Takes out what has waited too long, and says of each whether it was ever sent.
    pub(crate) fn expired(&mut self) -> Vec<(Waiting, bool)> {
        let late: Vec<u64> =
            self.list.iter().filter(|(_, p)| p.waiting.late()).map(|(id, _)| *id).collect();
        late.iter()
            .filter_map(|id| self.list.remove(id))
            .map(|pending| (pending.waiting, pending.ever_sent))
            .collect()
    }

    pub(crate) fn next_deadline(&self) -> Option<Instant> {
        let until = self.list.values().filter_map(|pending| pending.waiting.until).min()?;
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
