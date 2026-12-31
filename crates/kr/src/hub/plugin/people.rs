// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What persons want from a program, and what became of it. Each wish has one answer, whatever the
//! module does.

use super::{Follower, Plugins, lock, talk, typing};
use crate::agents::{self, no};
use crate::hub::session::now;
use crate::hub::{Done, Mail};
use kr_plugin_api::{Did, Event, Stands, Wish};
use kr_wire::{Got, Why};
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::time::Duration;
use tokio::sync::oneshot;
use tokio::time::{Instant, sleep, sleep_until, timeout_at};

/// How long an instance may take over a wish, before nobody knows what became of it: as long as a
/// phone waits, which is shorter for a button.
pub const ANSWER: Duration = Duration::from_secs(40);
const BUTTON: Duration = Duration::from_secs(5);
/// How long an answer to a question may still be typed or printed. The phone gives up a little later
/// and says that nobody knows, so nothing may happen after that.
pub const TO_A_QUESTION: Duration = Duration::from_secs(14);
/// How long words wait for a program that isn't ready for them.
const READY: Duration = Duration::from_secs(20);
/// How long it may take to say that it is at a Stop, before the host presses the key.
const AT_IT: Duration = Duration::from_millis(300);

/// Somebody who waits to hear what became of what they wanted.
pub struct Person {
    done: Done,
    /// When the request came in: a Stop after that forbids it.
    pub read: Instant,
    /// Until then the phone waits.
    pub by: Instant,
    pub wish: Wish,
    /// It is a Stop, and the instance is at it. A second key could mean something else.
    has: bool,
}

impl Plugins {
    /// The instance whose program this button stops, while that is in front.
    pub fn stopped_by(&self, session: &str, front: u64, button: &str) -> Option<Arc<Follower>> {
        let plugin = button.strip_suffix("/stop")?;
        let is_it =
            |one: &Arc<Follower>| one.module().id == plugin && one.state().front == Some(front);
        self.of(session).into_iter().find(is_it)
    }
}

impl Follower {
    /// Tells it what a person wants. The answer is [`kr_plugin_api::Want::Did`].
    pub fn wish(self: &Arc<Self>, wish: Wish, read: Instant, done: Done) {
        let stops = matches!(wish, Wish::Stop);
        let words = matches!(wish, Wish::Say { .. } | Wish::SendHeld { .. });
        let id = self.cx.hub.plugins.wished.fetch_add(1, Relaxed) + 1;
        let limit = if words || matches!(wish, Wish::Output { .. }) { ANSWER } else { BUTTON };
        let by = Instant::now() + limit;
        let mut state = self.state();
        if !state.hears && !stops {
            drop(state);
            return self.plainly(wish, read, done);
        }
        state.wished = id;
        state.people.insert(id, Person { done, read, by, wish: wish.clone(), has: false });
        let ready = state.show.ready.unwrap_or(!self.module().manifest.program.slow);
        if words && !ready {
            state.early.push(id);
        }
        drop(state);
        self.waits_until(id, by);
        let follower = Arc::clone(self);
        if words && !ready {
            self.runtime.spawn(async move {
                sleep(READY).await;
                follower.ready(false);
            });
            return;
        }
        self.tells_of(id, by, wish);
        if stops {
            self.runtime.spawn(async move {
                sleep(AT_IT).await;
                if let Some(person) = follower.nobody_has(id) {
                    let _ = person.done.send(typing::stop(&follower).await);
                }
            });
        }
    }

    fn tells_of(&self, id: u64, by: Instant, wish: Wish) {
        let left = by.saturating_duration_since(Instant::now());
        let event = Event::Person { id, by: now() + left.as_millis() as u64, wish };
        if !self.tell_with(event, &[]) {
            self.answer(
                id,
                no(Why::Other, &format!("This is too long for {}.", self.module().name())),
            );
        }
    }

    /// Words that wait for the program go to the instance, or back to the person after a Stop and
    /// where it isn't `ready` in time.
    pub(super) fn ready(self: &Arc<Self>, ready: bool) {
        let early = {
            let mut state = self.state();
            let all = std::mem::take(&mut state.early);
            let one = |id: u64| {
                let person = state.people.get(&id)?;
                Some((id, person.read, person.by, person.wish.clone()))
            };
            let (now, later): (Vec<_>, Vec<_>) =
                all.into_iter().filter_map(one).partition(|(.., by, _)| {
                    ready || by.saturating_duration_since(Instant::now()) <= ANSWER - READY
                });
            state.early = later.into_iter().map(|(id, ..)| id).collect();
            now
        };
        for (id, read, by, wish) in early {
            let module = self.module();
            let name = module.name();
            let text = match self.cx.stopped_since(read) {
                true => format!("{name} was stopped before it took this."),
                false if ready => {
                    self.tells_of(id, by, wish);
                    continue;
                }
                false => format!("{name} is still starting. Send this again in a moment."),
            };
            self.did(id, Did::No { why: kr_plugin_api::talk::Why::NotNow, text });
        }
    }

    /// Has the holder keep the session as it is by now. True once it does.
    pub(super) async fn keeps(&self) -> bool {
        let (kept, is_kept) = oneshot::channel();
        self.cx.mail(Mail::Saves(kept)).await;
        is_kept.await.unwrap_or(false)
    }

    /// Whoever waits for this isn't left without an answer.
    pub(super) fn waits_until(self: &Arc<Self>, id: u64, by: Instant) {
        let follower = Arc::clone(self);
        self.runtime.spawn(async move {
            sleep_until(by).await;
            let text = format!("{} didn't answer. Look in Terminal.", follower.module().name());
            follower.answer(id, no(Why::Unsure, &text));
        });
    }

    /// A Stop: what was asked for before it isn't typed any more, and what waits is held.
    pub async fn stops(self: &Arc<Self>, read: Instant, done: Done) {
        // First, because the module goes on while the holder is asked.
        self.stops_waiting(read);
        // A holder that is gone types nothing either.
        let _ = self.cx.hold.stop().await;
        self.cx.forget_reopen();
        self.wish(Wish::Stop, read, done);
        let mut state = self.state();
        state.stopped = Some((state.wished, state.desk.keys));
    }

    /// The instance is at this. For a Stop: false if the host has pressed the key.
    pub(super) fn has(&self, id: u64) -> bool {
        self.state().people.get_mut(&id).map(|person| person.has = true).is_some()
    }

    /// Takes over a Stop that nobody is at. From then on the instance hears that it is too late.
    fn nobody_has(&self, id: u64) -> Option<Person> {
        let mut state = self.state();
        state.people.get(&id).is_some_and(|person| !person.has).then(|| state.people.remove(&id))?
    }

    /// What the module says became of a wish.
    pub(super) fn did(self: &Arc<Self>, id: u64, how: Did) {
        let wish = self.state().people.get(&id).map(|person| person.wish.clone());
        // It surely didn't go out, so it is the person's to send again.
        if let (Did::No { .. } | Did::Plain, Some(Wish::SendHeld { item, .. })) = (&how, wish) {
            let _order = lock(&self.messages);
            if self.waits().iter().any(|one| one.item == item && one.stands != Stands::Held) {
                self.cx.hold(&item);
            }
        }
        if matches!(how, Did::Plain) {
            let person = self.state().people.remove(&id);
            if let Some(Person { done, read, wish, .. }) = person {
                self.plainly(wish, read, done);
            }
            return;
        }
        // What a person hears is done outlives the main process.
        let (changes, kept) = {
            let state = self.state();
            (state.changes, state.kept)
        };
        if matches!(how, Did::Done) && changes > kept {
            let (kept, is_kept) = oneshot::channel();
            self.cx.mail_later(&self.runtime, Mail::Saves(kept));
            // The wish is done. A message such as `/exit` ends the program, and the end of its module
            // has no other answer to it.
            let Some(person) = self.state().people.remove(&id) else { return };
            let follower = Arc::clone(self);
            self.runtime.spawn(async move {
                let got = match timeout_at(person.by, is_kept).await {
                    Ok(Ok(true)) => {
                        let mut state = follower.state();
                        state.kept = state.kept.max(changes);
                        talk::got(how)
                    }
                    _ => no(Why::Unsure, "That may not have arrived. Look in Terminal."),
                };
                follower.hears(person, got);
            });
            return;
        }
        self.answer(id, talk::got(how));
    }

    /// What became of what a person wanted. Only the first word counts.
    pub(super) fn answer(&self, id: u64, got: Got) {
        let person = self.state().people.remove(&id);
        if let Some(person) = person {
            self.hears(person, got);
        }
    }

    fn hears(&self, person: Person, got: Got) {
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
        let program = self.program();
        self.cx.mail_later(&self.runtime, Mail::Plainly { program, wish, read, done });
    }

    /// The module has ended, and what people still wait for gets an answer.
    pub(super) fn nobody_answers(&self, over: bool) {
        let mut state = self.state();
        let next = state.leaves;
        // A Stop that nobody was at is pressed by whoever waits for that.
        let left = |id: &u64, person: &mut Person| {
            Some(*id) != next && (over || person.has || !matches!(person.wish, Wish::Stop))
        };
        let people: Vec<Person> = state.people.extract_if(left).map(|(_, one)| one).collect();
        drop(state);
        for person in people {
            let module = self.module();
            let name = module.name();
            let got = match over {
                true => no(Why::Gone, &format!("{name} isn't there any more.")),
                false => no(Why::Unsure, "That may not have arrived. Look in Terminal."),
            };
            let _ = person.done.send(got);
        }
    }

    /// "Send" on a held message is this one's from now on.
    pub fn send_held(self: &Arc<Self>, item: &str, read: Instant, done: Done) {
        let session = &self.cx.session;
        if !self.state().hears {
            let _ = done.send(agents::not_now());
            return;
        }
        let order = lock(&self.messages);
        if self.cx.waiting(item).is_some() && !self.takes_up(item) {
            let module = self.module();
            let name = module.name();
            let text = format!(
                "That message is for the other {name} in this session. Bring that one to the \
                 front, then tap Send."
            );
            let _ = done.send(no(Why::NotNow, &text));
            return;
        }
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
