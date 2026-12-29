// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The middle of the main process: what runs on this machine and what waits for an answer.
//!
//! One [`Hub`] for everything. It has one lock that is held only for moments and never across an
//! `await`. Every change goes out on a channel, and phones, pushes and `kr status` listen to it.
//! Each session has one task (`session.rs`) that follows its holder and owns the module for the
//! program in front.

mod asks;
mod call;
mod session;
mod talk;

pub use asks::{AskTicket, Reply};
pub use session::{Act, Cx, Hook, Mail};

use kr_wire::{Ask, Call, Event, Got, InstalledApp, Item, Machine, Session};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};
use tokio::sync::{broadcast, mpsc};

/// Who does something: a phone, or somebody at this machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Who {
    Phone { id: String, name: String },
    Here,
}

pub struct Hub {
    state: Mutex<State>,
    changes: broadcast::Sender<Event>,
}

struct State {
    machine: Machine,
    apps: Vec<InstalledApp>,
    sessions: BTreeMap<String, Live>,
    asks: asks::Asks,
}

/// A session that runs now.
struct Live {
    info: Session,
    talk: talk::Talk,
    /// To its task.
    mail: mpsc::Sender<session::Mail>,
}

/// What a phone gets when it connects.
pub struct Now {
    pub machine: Machine,
    pub sessions: Vec<Session>,
    pub asks: Vec<Ask>,
    pub apps: Vec<InstalledApp>,
}

impl Hub {
    pub fn new(machine: Machine) -> Arc<Hub> {
        let (changes, _) = broadcast::channel(1024);
        let state = State {
            machine,
            apps: Vec::new(),
            sessions: BTreeMap::new(),
            asks: asks::Asks::default(),
        };
        Arc::new(Hub { state: Mutex::new(state), changes })
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Everything as it is now, and every change after it, with nothing lost in between.
    ///
    /// A listener that falls more than 1024 changes behind gets an error from the channel. It then
    /// drops what it has and calls this again.
    pub fn watch(&self) -> (Now, broadcast::Receiver<Event>) {
        let state = self.state();
        let now = Now {
            machine: state.machine.clone(),
            sessions: state.sessions.values().map(|live| live.info.clone()).collect(),
            asks: state.asks.open(),
            apps: state.apps.clone(),
        };
        (now, self.changes.subscribe())
    }

    /// The conversation of a session after a revision. New items come through [`Hub::watch`].
    pub fn items(&self, session: &str, epoch: &str, after: u64) -> Option<Event> {
        let state = self.state();
        Some(state.sessions.get(session)?.talk.after(session, epoch, after))
    }

    pub fn session(&self, session: &str) -> Option<Session> {
        Some(self.state().sessions.get(session)?.info.clone())
    }

    /// Does what a phone or `kr` asks for. Streams (terminal, files, ports) don't come through here.
    pub async fn call(self: &Arc<Self>, who: &Who, call: Call) -> Got {
        call::call(self, who, call).await
    }

    fn send(&self, event: Event) {
        // Nobody listening is fine.
        let _ = self.changes.send(event);
    }

    /// Changes what the phones see of a session, and tells them if something really changed.
    fn update(&self, session: &str, change: impl FnOnce(&mut Session)) {
        let mut state = self.state();
        let Some(live) = state.sessions.get_mut(session) else { return };
        let before = live.info.clone();
        change(&mut live.info);
        if live.info != before {
            let session = live.info.clone();
            self.send(Event::Session { session });
        }
    }

    fn ended(&self, session: &str) {
        if self.state().sessions.remove(session).is_some() {
            self.send(Event::Ended { session: session.to_owned() });
        }
    }

    fn put(&self, session: &str, item: Item) {
        let mut state = self.state();
        let Some(live) = state.sessions.get_mut(session) else { return };
        let event = live.talk.put(session, item);
        self.send(event);
    }
}
