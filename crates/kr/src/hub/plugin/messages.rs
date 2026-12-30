// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Messages of phones that the program hasn't taken yet. They are the host's, so that they outlive
//! the module and the main process, and none is ever sent twice.

use super::wants::yes;
use super::{Follower, lock, talk};
use crate::hub::session::now;
use crate::hub::{Queued, stash};
use kr_engine::Asked;
use kr_plugin_api::{Error, Event, Message, Stands, Waits, Want};
use kr_wire::Item;
use std::sync::Arc;
use tokio::time::Instant;

impl Follower {
    pub(super) fn tell_waits(&self) {
        let _order = lock(&self.messages);
        self.tell(Event::Waits { waits: self.waits() });
    }

    pub(super) fn waits(&self) -> Vec<Waits> {
        let waits = self.cx.hub.live(&self.cx.session, |live| live.talk.waiting());
        let one = |(item, held, queued): (String, bool, Queued)| {
            let stands = match (held, queued.sent) {
                (true, _) => Stands::Held,
                (false, true) => Stands::Sent,
                (false, false) => Stands::Waits,
            };
            Waits { item, stands, message: talk::message(queued) }
        };
        waits.unwrap_or_default().into_iter().map(one).collect()
    }

    pub(super) fn message(self: &Arc<Self>, asked: Asked, want: Want) {
        // Told of nothing in between, so that the instance knows what of it is from before this.
        let _order = lock(&self.messages);
        match want {
            Want::Wait { item, message, at } => {
                self.wait(&item, message, at);
                asked.done();
            }
            Want::Sending { item } => self.sending(item, asked),
            Want::Took { item } => {
                let took = self.cx.took(&item);
                self.state().sending.remove(&item);
                yes(asked, took);
            }
            Want::Hold { item } => {
                self.cx.hold(&item);
                self.state().sending.remove(&item);
                yes(asked, self.cx.is_held(&item));
            }
            Want::Forget { item, text, bad } => {
                self.cx.forget(&item);
                if self.cx.has(&item) {
                    self.cx.put(item.clone(), kr_wire::What::Note { text, bad });
                }
                self.state().sending.remove(&item);
                asked.done();
            }
            _ => asked.failed(Error::NotAllowed, "not about a message"),
        }
    }

    fn wait(&self, item: &str, message: Message, at: Option<u64>) {
        let (hub, session) = (&self.cx.hub, &self.cx.session);
        let message = talk::queued(message);
        let row = message.row(true, false);
        let known = hub.live(session, |live| live.talk.item(item).map(|item| item.at));
        let at = at.or(known.flatten()).unwrap_or_else(now);
        self.cx.queue(item, message);
        let item = Item { id: item.to_owned(), rev: 0, place: 0, at, what: row, from: None };
        hub.put(session, item);
    }

    /// The program may have it from now on, so this is kept where it outlives the main process, and
    /// only then the instance hears that it may send it.
    fn sending(self: &Arc<Self>, item: String, asked: Asked) {
        let (hub, session) = (&self.cx.hub, &self.cx.session);
        let sent =
            hub.live(session, |live| live.talk.sending(&item, true).then(|| live.talk.sent()));
        let Some(sent) = sent.flatten() else {
            return asked.failed(Error::NotFound, "no such message waits");
        };
        self.state().sending.insert(item.clone(), Instant::now());
        let follower = Arc::clone(self);
        self.runtime.spawn(async move {
            if stash::keep_sent(&follower.cx.hold, &sent).await {
                return asked.done();
            }
            follower.state().sending.remove(&item);
            follower.cx.hub.live(&follower.cx.session, |live| live.talk.sending(&item, false));
            asked.failed(Error::Failed, "the session couldn't keep that");
        });
    }

    /// Whether this message still may go to the program: nobody has held or deleted it, and no Stop
    /// came since it began to be sent.
    pub(super) fn may_go(&self, item: &str) -> bool {
        let waits = self.cx.waiting(item).is_some() && !self.cx.is_held(item);
        let since = self.state().sending.get(item).copied();
        waits && since.is_none_or(|since| !self.cx.stopped_since(since))
    }

    /// A Stop: what waits and isn't with the program yet doesn't go out by itself.
    pub(super) fn holds_waiting(&self) {
        // An app from before shows a held message as one that waits, with no way to send it.
        if !self.cx.shows_held() {
            return;
        }
        let order = lock(&self.messages);
        let waits = self.waits();
        let waits: Vec<_> = waits.iter().filter(|waits| waits.stands == Stands::Waits).collect();
        if !waits.is_empty() {
            waits.iter().for_each(|waits| self.cx.hold(&waits.item));
            drop(order);
            self.tell_waits();
        }
    }
}
