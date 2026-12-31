// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Messages of phones that the program hasn't taken yet. They are the host's, so that they outlive
//! the module and the main process, and none is ever sent twice.

use super::wants::yes;
use super::{Follower, lock, talk};
use crate::hub::session::now;
use crate::hub::{Owner, Queued, stash};
use kr_engine::Asked;
use kr_plugin_api::{Error, Event, Message, Stands, Waits, Want, Wish};
use std::sync::Arc;
use std::time::Duration;
use tokio::time::{Instant, sleep};

/// How long a message waits before phones see that it does.
const SHOWN: Duration = Duration::from_millis(300);

impl Follower {
    pub(super) fn tell_waits(&self) {
        let _order = lock(&self.messages);
        self.tell(Event::Waits { waits: self.waits() });
    }

    /// Those of this process, and those of processes that have ended.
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
        let me = self.me();
        let may = |one: &Queued| one.of.as_ref().is_some_and(|of| me.may_follow(of));
        let ours = waits.unwrap_or_default().into_iter().filter(|(.., one)| may(one));
        ours.map(one).collect()
    }

    pub(super) fn me(&self) -> Owner {
        let (pid, started) = (self.process.pid, self.process.started);
        Owner { plugin: self.module().id.clone(), pid, started }
    }

    /// Takes this message up, so that no other instance does. False if it is another's.
    pub(super) fn takes_up(&self, item: &str) -> bool {
        let Some(message) = self.cx.waiting(item) else { return true };
        let (cx, me) = (&self.cx, self.me());
        let Some(was) = message.of.as_ref().filter(|of| me.may_follow(of)) else { return false };
        if was.is(&me) {
            return true;
        }
        let owned = cx.hub.live(&cx.session, |live| live.talk.owned(item, was, &me)) == Some(true);
        if owned {
            cx.hub.plugins.waits_but(&cx.session, self);
        }
        owned
    }

    pub(super) fn message(self: &Arc<Self>, asked: Asked, want: Want) {
        // Told of nothing in between, so that the instance knows what of it is from before this.
        let _order = lock(&self.messages);
        let (Want::Wait { item, .. }
        | Want::Sending { item }
        | Want::Took { item }
        | Want::Hold { item }
        | Want::Forget { item, .. }) = &want
        else {
            return asked.failed(Error::NotAllowed, "not about a message");
        };
        if !self.takes_up(item) {
            return asked.failed(Error::NotAllowed, "that message is another process's");
        }
        match want {
            Want::Wait { item, message, at } => {
                let was_sent = self.was_sent(&item);
                let held = self.wait(&item, message, at);
                asked.done();
                if was_sent {
                    self.is_back();
                }
                if held {
                    self.tell(Event::Waits { waits: self.waits() });
                }
            }
            Want::Sending { item } => {
                let follower = Arc::clone(self);
                self.runtime.spawn(async move {
                    yes(asked, follower.sends(&item).await);
                    follower.tell_if_held(&item);
                });
            }
            Want::Took { item } => {
                let took = self.cx.took(&item);
                self.state().sending.remove(&item);
                yes(asked, took);
            }
            Want::Hold { item } => {
                let was_sent = self.was_sent(&item);
                self.cx.hold(&item);
                {
                    let mut state = self.state();
                    state.sending.remove(&item);
                    state.changes += 1;
                }
                yes(asked, self.cx.is_held(&item));
                if was_sent {
                    self.is_back();
                }
            }
            Want::Forget { item, text, bad } => {
                self.cx.forget(&item);
                if self.cx.has(&item) {
                    self.cx.put(item.clone(), kr_wire::What::Note { text, bad });
                }
                self.state().sending.remove(&item);
                asked.done();
            }
            _ => {}
        }
    }

    fn was_sent(&self, item: &str) -> bool {
        self.cx.waiting(item).is_some_and(|message| message.sent)
    }

    /// One that was on its way isn't any more, and the next main process has to know that too.
    fn is_back(&self) {
        let cx = self.cx.clone();
        self.runtime.spawn(async move { stash::keep_sent(&cx).await });
    }

    /// True: a Stop came after the person had said this, so it is held at once.
    fn wait(&self, item: &str, message: Message, at: Option<u64>) -> bool {
        let stopped = self.was_stopped(item, &message.said.text);
        self.waits_its_turn(item, message, at);
        if stopped {
            self.cx.hold(item);
        }
        // After it, because another save may be under way.
        self.state().changes += 1;
        stopped
    }

    /// The wish that a message comes from is open until the module says what became of it.
    fn was_stopped(&self, item: &str, words: &str) -> bool {
        let is_it = |wish: &Wish| match wish {
            Wish::Say { text, .. } => text == words,
            Wish::SendHeld { item: of, .. } => of == item,
            _ => false,
        };
        let state = self.state();
        let people = state.people.values().filter(|person| is_it(&person.wish));
        let since: Vec<Instant> = people.map(|person| person.read).collect();
        drop(state);
        self.cx.shows_held() && since.iter().any(|read| self.cx.stopped_since(*read))
    }

    fn waits_its_turn(&self, item: &str, message: Message, at: Option<u64>) {
        let message = Queued { of: Some(self.me()), ..talk::queued(message) };
        if self.cx.has(item) {
            let known =
                self.cx.hub.live(&self.cx.session, |live| live.talk.item(item).map(|item| item.at));
            let at = at.or(known.flatten()).unwrap_or_else(now);
            let row = message.row(true, false);
            self.cx.queue(item, message);
            return self.cx.put_at(item, row, at);
        }
        // What the program takes at once never says that it waits.
        self.cx.queue(item, Queued { shows: Some(at.unwrap_or_else(now)), ..message });
        let (cx, item) = (self.cx.clone(), item.to_owned());
        self.runtime.spawn(async move {
            sleep(SHOWN).await;
            let session = &cx.session;
            cx.hub.talk(session, |talk| ((), talk.show_waiting(session, &item)));
        });
    }

    /// The program may have it from now on. True once that is kept where it outlives the main
    /// process, which is before anything of it goes out.
    pub(super) async fn sends(&self, item: &str) -> bool {
        {
            // A Stop comes before all of this or after it.
            let _order = lock(&self.messages);
            let (cx, me) = (&self.cx, self.me());
            if !self.takes_up(item)
                || cx.hub.live(&cx.session, |live| live.talk.begins(item, &me)) != Some(true)
            {
                return false;
            }
            self.state().sending.insert(item.to_owned(), Instant::now());
        }
        let claimed = self.cx.waiting(item).is_some_and(|message| message.claimed);
        // The whole session first, for one that was held: a version from before that list may take over
        // again, and would offer it once more. Remove this once no such version is updated any more.
        let goes = (!claimed || self.keeps().await)
            && stash::keep_sent(&self.cx).await
            && self.may_go(item);
        if !goes {
            self.waits_again(item).await;
        }
        goes
    }

    /// It surely didn't go out.
    pub(super) async fn waits_again(&self, item: &str) {
        {
            let _order = lock(&self.messages);
            let since = self.state().sending.remove(item);
            // A Stop in the meantime would have held it.
            let stopped = since.is_some_and(|since| self.cx.stopped_since(since));
            if stopped && self.cx.shows_held() {
                self.cx.hold(item);
                self.state().changes += 1;
            } else {
                self.cx.hub.live(&self.cx.session, |live| live.talk.sending(item, false));
            }
        }
        stash::keep_sent(&self.cx).await;
    }

    /// A Stop has held what the instance was about to send. It hears so after the reply to its
    /// request, by which it takes the message for one that waits.
    pub(super) fn tell_if_held(&self, item: &str) {
        if self.cx.is_held(item) {
            self.tell_waits();
        }
    }

    /// Whether it is on its way to this program, so that a key that sends it may follow.
    pub(super) fn has_begun(&self, item: &str) -> bool {
        self.cx
            .waiting(item)
            .is_some_and(|message| message.sent && message.of.is_some_and(|of| of.is(&self.me())))
    }

    /// Whether this message still may go to the program: nobody has held or deleted it, and no Stop
    /// came since it began to be sent.
    pub(super) fn may_go(&self, item: &str) -> bool {
        let waits = self.cx.waiting(item).is_some() && !self.cx.is_held(item);
        let since = self.state().sending.get(item).copied();
        waits && since.is_none_or(|since| !self.cx.stopped_since(since))
    }

    /// Nobody brings these to the program any more, nor says that it has them.
    pub(super) fn holds_all(&self) {
        let _order = lock(&self.messages);
        for waits in self.waits().iter().filter(|waits| waits.stands != Stands::Held) {
            self.cx.gives_back(&waits.item);
        }
    }

    /// A Stop, pressed at that time: what waits and isn't with the program yet doesn't go out by
    /// itself.
    pub(super) fn stops_waiting(&self, read: Instant) {
        let order = lock(&self.messages);
        self.cx.hub.live(&self.cx.session, |live| live.stopped = live.stopped.max(Some(read)));
        // What has begun to go out since then hasn't heard of it.
        let before = read.checked_sub(Duration::from_nanos(1)).unwrap_or(read);
        self.state().sending.values_mut().for_each(|since| *since = before.min(*since));
        // An app from before shows a held message as one that waits, with no way to send it.
        if !self.cx.shows_held() {
            return;
        }
        let waits = self.waits();
        let waits: Vec<_> = waits.iter().filter(|waits| waits.stands == Stands::Waits).collect();
        if !waits.is_empty() {
            waits.iter().for_each(|waits| self.cx.hold(&waits.item));
            self.state().changes += 1;
            drop(order);
            self.tell_waits();
        }
    }
}
