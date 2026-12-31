// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! A program that is left to be started again: by the word that the person typed for it, with a
//! file, as soon as the shell takes a line. The instance of the new one gets a parcel from the last
//! one, and the person who waits.

use super::{Follower, lock};
use crate::hub::call::no;
use crate::shells;
use crate::system;
use kr_engine::Asked;
use kr_plugin_api::{self as api, AtPrompt, Error};
use kr_wire::Why;
use std::sync::Arc;
use std::time::Duration;
use tokio::time::Instant;

/// How long the program and the shell have to get there.
const LEAVES: Duration = Duration::from_secs(10);

/// What the shell is to start at its next prompt.
pub struct Reopen {
    /// As the person typed it.
    pub command: String,
    pub file: Option<String>,
    pub parcel: Parcel,
    since: Instant,
}

impl Reopen {
    /// When whoever waits for it asked, and until when they do. None if the prompt that comes now
    /// isn't the one that was waited for, or nobody waits any more.
    pub fn due(&self) -> Option<(Instant, Instant)> {
        let person = self.parcel.from.waiting(self.parcel.person);
        person.filter(|_| self.since.elapsed() <= LEAVES)
    }
}

/// What an instance leaves for the next one.
pub struct Parcel {
    text: String,
    person: u64,
    from: Arc<Follower>,
}

impl Drop for Parcel {
    /// Nobody took it, so the person hears that, unless the one that left it is still there to say.
    fn drop(&mut self) {
        let mut state = self.from.state();
        let was_left = state.leaves.take_if(|id| *id == self.person).is_some();
        let gone = !state.runs;
        drop(state);
        if was_left && gone {
            let why = format!("{} didn't start again.", self.from.module().name());
            self.from.answer(self.person, no(Why::NotNow, &why));
        }
    }
}

impl super::Plugins {
    /// This is for the program that comes to the front of this session now. None takes it back if
    /// nobody took it.
    pub fn brings(&self, session: &str, parcel: Option<Parcel>) -> Option<Parcel> {
        let mut parcels = lock(&self.parcels);
        match parcel {
            Some(parcel) => parcels.insert(session.to_owned(), parcel),
            None => parcels.remove(session),
        }
    }
}

impl Follower {
    pub(super) fn at_prompt(self: &Arc<Self>, with: Option<AtPrompt>, asked: Asked) {
        let Some(AtPrompt { file, parcel, person }) = with else {
            self.state().leaves = None;
            self.cx.forget_reopen();
            return asked.done();
        };
        let Some(command) = self.alone_as() else {
            return asked.failed(Error::Failed, "it wasn't started by a command of its own");
        };
        if self.waiting(person).is_none() {
            return asked.failed(Error::Failed, "nobody waits for that any more");
        }
        // Asked now, while the program is still there: a file whose name can't be typed stays shut.
        if file.as_ref().is_some_and(|file| self.reads().quote(file).is_none()) {
            return asked.failed(Error::Failed, "its shell can't be given the name of this file");
        }
        let parcel = Parcel { text: parcel, person, from: Arc::clone(self) };
        self.cx.reopen_at_prompt(Reopen { command, file, parcel, since: Instant::now() });
        self.state().leaves = Some(person);
        asked.done();
    }

    /// When this person asked, and until when they wait. None if they don't any more, or if somebody
    /// has pressed Stop since they asked.
    fn waiting(&self, person: u64) -> Option<(Instant, Instant)> {
        let asked = self.state().people.get(&person).map(|person| (person.read, person.by));
        asked.filter(|(read, by)| Instant::now() < *by && !self.cx.stopped_since(*read))
    }

    /// The word that the person typed for this program. None if more was in that line, which would
    /// run on after it, or if the word stands for something else.
    fn alone_as(&self) -> Option<String> {
        self.state().front?;
        let starts = self.cx.hub.live(&self.cx.session, |live| live.starts.clone())?;
        let word = starts.split_once(' ').is_none().then_some(starts)?;
        let commands = &self.module().manifest.program.commands;
        (shells::plain(&word) && commands.iter().any(|name| *name == system::program_meant(&word)))
            .then_some(word)
    }

    /// Takes what the last instance left, with the person who waits for it. If they have given up
    /// meanwhile, it is nobody's.
    pub(super) fn gets_parcel(self: &Arc<Self>) {
        let parcel = lock(&self.cx.hub.plugins.parcels).remove(&self.cx.session);
        let Some(parcel) = parcel.filter(|parcel| parcel.from.module().id == self.module().id)
        else {
            return;
        };
        let id = parcel.person;
        let person = {
            let mut from = parcel.from.state();
            from.leaves = None;
            from.people.remove(&id)
        };
        let Some(person) = person else { return };
        let by = person.by;
        let mut state = self.state();
        state.parcel = Some(api::Parcel { text: parcel.text.clone(), person: id });
        state.people.insert(id, person);
        drop(state);
        self.waits_until(id, by);
    }
}
