// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What a plugin asks of its session. Whatever only changes what the hub knows is done, and
//! answered, before this returns, so that a plugin's requests take effect in the order in which it
//! sent them. Files, streams, programs and HTTP are done where the module runs.

use super::typing::Job;
use super::{Asked, Follower, process, talk};
use crate::agents::made;
use crate::hub::session::now;
use crate::system;
use kr_plugin_api::{Did, Error, Made, Reply, Stands, Waits, Want};
use kr_wire::{Item, What};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};
use tokio::time::timeout;

/// The most that a plugin may save.
const SAVED: usize = 1024 * 1024;

impl Follower {
    pub fn want(self: &Arc<Self>, asked: Asked, want: Want, tail: Vec<u8>) {
        // A module calls from a thread of its own.
        let _runtime = self.runtime.enter();
        match want {
            Want::Put { item, what, at, only_new } => {
                let new = !self.cx.has(&item);
                if new || !only_new {
                    self.put(item, talk::what(what), at);
                }
                asked.yes(new);
            }
            Want::Written { start } => {
                let items = self.cx.hub.live(&self.cx.session, |live| live.talk.texts(&start));
                asked.reply(Reply::Written { items: items.unwrap_or_default() });
            }
            Want::Show(show) => {
                if self.note(show.clone()) {
                    self.show(&show);
                }
                asked.done();
            }
            Want::Did { person, how } => {
                self.did(person, how);
                asked.done();
            }
            Want::Has { person } => {
                let known = self.state().people.get_mut(&person).map(|person| person.has = true);
                asked.yes(known.is_some());
            }

            Want::Wait { .. }
            | Want::Sending { .. }
            | Want::Took { .. }
            | Want::Hold { .. }
            | Want::Forget { .. } => {
                // So that `Event::Waits` never tells of a moment before this.
                let _order = super::lock(&self.waiting);
                let done = self.message(want);
                asked.yes(done);
            }

            Want::Ask(ask) => {
                self.ask(ask);
                asked.done();
            }
            Want::Unask { ask, how } => {
                self.unask(&ask, how);
                asked.done();
            }
            Want::Answered { ask, how } => {
                self.answered(&ask, how);
                asked.done();
            }
            Want::Card { card } => {
                let card = card.filter(|_| self.state().front.is_some());
                self.cards.send_modify(|wanted| wanted.card = card);
                asked.done();
            }

            Want::Keyboard { wait } => self.keyboard(wait, asked),
            Want::LetGo => {
                self.state().typing = None;
                asked.done();
            }
            // Dropped once nobody types any more, which answers it.
            Want::Type(what) => {
                let _ = self.jobs.send(Job { what, bytes: tail, asked });
            }

            Want::Print { hook } => self.print(&hook, &tail, asked),
            Want::PassOn { hook } => self.pass_on(&hook, asked),

            Want::Reopens { with } => {
                if self.state().was_front {
                    match with {
                        Some(with) => self.cx.goes_on_in(
                            Some(&with.folder),
                            self.plugin.id,
                            &with.name,
                            &with.words,
                        ),
                        None => self.cx.nothing_to_open(),
                    }
                }
                asked.done();
            }
            Want::Save { .. } if tail.len() > SAVED => {
                asked.failed(Error::TooLarge, "at most 1 MiB is kept");
            }
            Want::Save { format } => {
                self.saves(format, tail);
                asked.done();
            }

            Want::Made(made) => {
                let turn = format!("{}-{}", self.plugin.id, made.since);
                made::show(&self.cx, &turn, turn_of(made));
                asked.done();
            }
            Want::Process { pid } => self.look_up(pid, asked),
            Want::Links { text } => {
                // A bare address names only the port, and changes no card.
                let bare = text.strip_prefix("http://localhost:");
                match bare.and_then(|port| port.parse().ok()) {
                    Some(port) => self.cx.web_app(port, None),
                    None => crate::agents::look_for_web_apps(&self.cx, &text),
                }
                asked.done();
            }
            _ => asked.failed(Error::NotAllowed, "this isn't for a plugin here"),
        }
    }

    fn put(&self, item: String, mut what: What, at: Option<u64>) {
        if let What::Asked { ask, .. } = &mut what {
            *ask = self.phones_ask(ask);
        }
        self.cx.put_at(item, what, at.unwrap_or_else(now));
    }

    /// What became of a message, and whether it was one.
    fn message(&self, want: Want) -> bool {
        let (hub, session) = (&self.cx.hub, &self.cx.session);
        match want {
            Want::Wait { item, message, at } => {
                let message = talk::queued(message);
                let row = message.row(true, false);
                let known = hub.live(session, |live| live.talk.item(&item).map(|item| item.at));
                let at = at.or(known.flatten()).unwrap_or_else(now);
                self.cx.queue(&item, message);
                hub.put(session, Item { id: item, rev: 0, place: 0, at, what: row, from: None });
                true
            }
            Want::Sending { item } => {
                hub.talk(session, |talk| (talk.sending(&item), None)) == Some(true)
            }
            Want::Took { item } => self.cx.took(&item),
            Want::Hold { item } => {
                self.cx.hold(&item);
                self.cx.is_held(&item)
            }
            Want::Forget { item } => {
                self.cx.forget(&item);
                true
            }
            _ => false,
        }
    }

    fn did(self: &Arc<Self>, person: u64, how: Did) {
        let sends = self.state().people.get(&person).and_then(|person| person.sends.clone());
        // It surely didn't go out, so it is the person's to send again.
        if let Some(item) = sends.filter(|_| matches!(how, Did::No { .. })) {
            let still = |waits: &Waits| waits.item == item && waits.stands != Stands::Held;
            if self.waits().iter().any(still) {
                self.cx.hold(&item);
            }
        }
        if matches!(how, Did::Plain) {
            let follower = Arc::clone(self);
            self.runtime.spawn(async move {
                let got = follower.plainly(person).await;
                follower.answer(person, got);
            });
            return;
        }
        self.answer(person, talk::got(how));
    }

    fn keyboard(self: &Arc<Self>, wait: u32, asked: Asked) {
        if self.state().typing.is_some() {
            return asked.yes(true);
        }
        let (follower, keyboard) = (Arc::clone(self), Arc::clone(&self.keyboard));
        self.runtime.spawn(async move {
            let wait = Duration::from_millis(wait.into());
            let guard = timeout(wait, keyboard.lock_owned()).await.ok();
            let ours = guard.is_some();
            if ours {
                follower.state().typing = guard;
            }
            asked.yes(ours);
        });
    }

    /// A process that is this plugin's business: its own, one whose hook came here, and what runs
    /// below those.
    fn look_up(self: &Arc<Self>, pid: u32, asked: Asked) {
        let mut ours = vec![self.process.pid];
        ours.extend(self.state().also.iter());
        self.runtime.spawn_blocking(move || {
            if !ours.iter().any(|of| system::is_below(pid, *of)) {
                return asked.failed(Error::NotAllowed, "not a process of its program");
            }
            let found = system::process(pid).filter(|_| system::alive(pid));
            asked.reply(Reply::Process { process: found.map(|program| process(&program)) });
        });
    }
}

/// What a turn did, with the names of files in it found.
fn turn_of(made: Made) -> made::Turn {
    let time = |at: u64| UNIX_EPOCH + Duration::from_millis(at);
    let mut shown: Vec<PathBuf> = made.shown.iter().map(PathBuf::from).collect();
    let mut named = Vec::new();
    for wrote in &made.wrote {
        let path = PathBuf::from(&wrote.path);
        let folder = PathBuf::from(&made.folder);
        named.extend(made::in_text(&path, &wrote.text, &folder, time(wrote.at)));
        shown.push(path);
    }
    for ran in &made.ran {
        let folder = PathBuf::from(&ran.folder);
        named.extend(made::in_command(&ran.command, &folder, time(ran.at), &shown));
    }
    made::Turn { folder: made.folder.into(), since: time(made.since), reply: made.reply, named, shown }
}
