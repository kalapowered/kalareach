// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What was asked of a machine and hasn't been answered. Each has its own key, so it can be sent
//! again after a reconnect and the machine still does it once.

use crate::store::random_name;
use crate::trouble::Trouble;
use kr_wire::{Call, Got, Request};
use std::collections::BTreeMap;
use tokio::sync::oneshot;
use tokio::time::Instant;

/// Who waits for a reply.
pub(crate) enum Done {
    Reply(oneshot::Sender<Result<Got, Trouble>>),
    /// Something the person said, which shows as "sending".
    Say {
        session: String,
        sending: String,
    },
    /// The push pass that the machine now has.
    Push,
    /// Asks whether the connection still works. Not sent again on the next one.
    Probe(oneshot::Sender<bool>),
    Nothing,
}

pub(crate) struct Waiting {
    pub call: Call,
    /// Give up then. Nothing: when the person takes it back.
    pub until: Option<Instant>,
    pub done: Done,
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
        self.last += 1;
        let pending = Pending { waiting, key: random_name(), sent: None, ever_sent: false };
        self.list.insert(self.last, pending);
        self.last
    }

    /// The frame for a call, which counts as sent from now on.
    pub(crate) fn request(&mut self, id: u64) -> Option<Request> {
        let pending = self.list.get_mut(&id)?;
        pending.sent = Some(Instant::now());
        pending.ever_sent = true;
        Some(Request { id, key: Some(pending.key.clone()), call: pending.waiting.call.clone() })
    }

    pub(crate) fn unsent(&self) -> Vec<u64> {
        self.list.iter().filter(|(_, p)| p.sent.is_none()).map(|(id, _)| *id).collect()
    }

    pub(crate) fn answered(&mut self, id: u64) -> Option<Waiting> {
        self.list.remove(&id).map(|pending| pending.waiting)
    }

    /// The connection is gone. Everything goes again on the next one.
    pub(crate) fn lost(&mut self) {
        self.list.retain(|_, pending| !matches!(pending.waiting.done, Done::Probe(_)));
        for pending in self.list.values_mut() {
            pending.sent = None;
        }
    }

    /// Takes out what has waited too long, and says of each whether it was ever sent.
    pub(crate) fn expired(&mut self) -> Vec<(Waiting, bool)> {
        let now = Instant::now();
        let late: Vec<u64> = self
            .list
            .iter()
            .filter(|(_, p)| p.waiting.until.is_some_and(|until| until <= now))
            .map(|(id, _)| *id)
            .collect();
        late.iter()
            .filter_map(|id| self.list.remove(id))
            .map(|pending| (pending.waiting, pending.ever_sent))
            .collect()
    }

    pub(crate) fn next_deadline(&self) -> Option<Instant> {
        self.list.values().filter_map(|pending| pending.waiting.until).min()
    }

    /// Since when something on this connection has waited for its reply.
    pub(crate) fn waiting_since(&self) -> Option<Instant> {
        self.list.values().filter_map(|pending| pending.sent).min()
    }

    /// Takes back something the person said.
    pub(crate) fn cancel(&mut self, sending: &str) {
        self.list.retain(|_, pending| {
            !matches!(&pending.waiting.done, Done::Say { sending: held, .. } if held == sending)
        });
    }

    pub(crate) fn drain(&mut self) -> Vec<Waiting> {
        std::mem::take(&mut self.list).into_values().map(|pending| pending.waiting).collect()
    }
}
