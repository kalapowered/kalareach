// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What persons want from a program, and what became of it. Each wish has one answer, whatever the
//! module does.

use super::{Follower, lock, talk, typing};
use crate::agents::{self, no};
use crate::hub::{Done, Mail};
use kr_plugin_api::{Did, Event, Stands, Wish};
use kr_wire::{Got, Why};
use std::sync::Arc;
use std::time::Duration;
use tokio::time::{Instant, sleep};

/// How long an instance may take over a wish, before nobody knows what became of it.
pub const ANSWER: Duration = Duration::from_secs(40);
/// How long it may take to say that it is at a Stop, before the host presses the key.
const AT_IT: Duration = Duration::from_millis(300);

/// Somebody who waits to hear what became of what they wanted.
pub struct Person {
    done: Done,
    /// When the request came in: a Stop after that forbids it.
    pub read: Instant,
    wish: Wish,
    /// It is a Stop, and the instance is at it. A second key could mean something else.
    pub has: bool,
}

impl Follower {
    /// Tells it what a person wants. The answer is [`kr_plugin_api::Want::Did`].
    pub fn wish(self: &Arc<Self>, wish: Wish, read: Instant, done: Done) {
        let stops = matches!(wish, Wish::Stop);
        let mut state = self.state();
        if !state.runs && !stops {
            drop(state);
            return self.plainly(wish, read, done);
        }
        state.wished += 1;
        let id = state.wished;
        state.people.insert(id, Person { done, read, wish: wish.clone(), has: false });
        drop(state);
        self.tell(Event::Person { id, wish });
        let follower = Arc::clone(self);
        self.runtime.spawn(async move {
            if stops {
                sleep(AT_IT).await;
                let has = follower.state().people.get(&id).is_none_or(|person| person.has);
                if !has {
                    let got = typing::stop(&follower).await;
                    follower.answer(id, got);
                }
            }
            sleep(ANSWER).await;
            let text = format!("{} didn't answer. Look at the terminal.", follower.module.name());
            follower.answer(id, no(Why::Other, &text));
        });
    }

    /// A Stop: what was asked for before it isn't typed any more, and what waits is held.
    pub async fn stops(self: &Arc<Self>, read: Instant, done: Done) {
        self.cx.hub.live(&self.cx.session, |live| live.stopped = live.stopped.max(Some(read)));
        // A holder that is gone types nothing either.
        let _ = self.cx.hold.stop().await;
        self.holds_waiting();
        self.wish(Wish::Stop, read, done);
        let mut state = self.state();
        state.stopped = Some((state.wished, state.desk.keys));
    }

    /// What the module says became of a wish.
    pub(super) fn did(self: &Arc<Self>, id: u64, how: Did) {
        if matches!(how, Did::Plain) {
            let person = self.state().people.remove(&id);
            if let Some(Person { done, read, wish, .. }) = person {
                self.plainly(wish, read, done);
            }
            return;
        }
        let wish = self.state().people.get(&id).map(|person| person.wish.clone());
        // It surely didn't go out, so it is the person's to send again.
        if let (Did::No { .. }, Some(Wish::SendHeld { item, .. })) = (&how, wish) {
            let _order = lock(&self.messages);
            if self.waits().iter().any(|one| one.item == item && one.stands != Stands::Held) {
                self.cx.hold(&item);
            }
        }
        self.answer(id, talk::got(how));
    }

    /// What became of what a person wanted. Only the first word counts.
    fn answer(&self, id: u64, got: Got) {
        let Some(person) = self.state().people.remove(&id) else { return };
        if let Got::No { failure } = &got
            && matches!(person.wish, Wish::Say { .. })
        {
            // An app that says nothing about a refused message still shows the screen.
            self.cx.say_on_screen(&failure.text);
        }
        // Whoever asked may be gone, and that is fine.
        let _ = person.done.send(got);
    }

    /// Does it without the module, with the keys of its program and nothing else. The session's
    /// task has the screen for that.
    pub(super) fn plainly(&self, wish: Wish, read: Instant, done: Done) {
        let program = self.process.pid;
        self.cx.mail_later(&self.runtime, Mail::Plainly { program, wish, read, done });
    }

    /// The module has ended, and what people still wait for gets an answer.
    pub(super) fn nobody_answers(&self, over: bool) {
        let mut state = self.state();
        // A Stop that nobody was at is pressed by whoever waits for that.
        let left =
            |_: &u64, person: &mut Person| over || person.has || !matches!(person.wish, Wish::Stop);
        let people: Vec<Person> = state.people.extract_if(left).map(|(_, one)| one).collect();
        drop(state);
        for person in people {
            let name = self.module.name();
            let got = match over {
                true => no(Why::Gone, &format!("{name} isn't there any more.")),
                false => {
                    no(Why::NotNow, "Nobody knows whether that arrived. Look at the terminal.")
                }
            };
            let _ = person.done.send(got);
        }
    }

    /// "Send" on a held message is this one's from now on.
    pub fn send_held(self: &Arc<Self>, item: &str, read: Instant, done: Done) {
        let session = &self.cx.session;
        if !self.state().runs {
            let _ = done.send(agents::not_now());
            return;
        }
        let order = lock(&self.messages);
        let claimed = self.cx.hub.talk(session, |talk| match talk.claim_any(session, item) {
            Ok((message, event)) => (Ok(message), Some(event)),
            Err(why) => (Err(why), None),
        });
        drop(order);
        match claimed {
            Some(Ok(queued)) => {
                let (item, message) = (item.to_owned(), talk::message(queued));
                self.wish(Wish::SendHeld { item, message }, read, done);
            }
            _ => {
                let text = "That message isn't waiting any more.";
                let _ = done.send(no(Why::NothingThere, text));
            }
        }
    }
}
