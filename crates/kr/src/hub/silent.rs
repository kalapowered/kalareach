// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Sessions whose holders don't answer yet when the phones come in, as on a computer that has just
//! woken up or is short of memory. A phone would take one that isn't named for closed, and drop
//! what somebody has begun to write there.

use super::{Hub, list, now};
use kr_wire::{Event, Session, SessionKind, SessionState, TermSize};

/// What the phones are told of one until its holder answers.
fn shown(id: &str, entry: Option<&list::Entry>) -> Session {
    // One that a restart of the computer ended isn't there any more.
    let agent = entry.and_then(|entry| entry.agent.as_ref()).filter(|agent| !agent.stopped);
    // What is said to a shell meanwhile can be sent again once that is at its prompt.
    let app = agent.map_or("shell", |agent| &agent.app);
    Session {
        id: id.to_owned(),
        title: agent.map_or_else(|| "Terminal".to_owned(), |agent| agent.name.clone()),
        app: Some(app.to_owned()),
        front: 0,
        folder: entry.map(|entry| entry.folder.clone()).unwrap_or_default(),
        state: SessionState::Unknown,
        line: String::new(),
        kind: if agent.is_some() { SessionKind::Agent } else { SessionKind::Shell },
        window: false,
        size: TermSize { cols: 80, rows: 24 },
        started: now(),
        active: now(),
        commands: Vec::new(),
        can_queue: false,
        detail: "Doesn't answer yet".to_owned(),
        password: None,
        takes_files: false,
        dark: None,
    }
}

impl Hub {
    /// The holder of a session is there and doesn't answer. What the list said of it stays there
    /// until it does or is gone, because the computer may restart before that.
    pub(super) fn keep_silent(&self, session: &str) {
        let mut state = self.state();
        if state.sessions.contains_key(session) {
            return;
        }
        let entry = state.before.iter().find(|entry| entry.id == session).cloned();
        state.silent.insert(session.to_owned(), shown(session, entry.as_ref()));
        if let Some(entry) = entry
            && !state.lost.iter().any(|entry| entry.id == session)
        {
            state.lost.push(entry);
        }
    }

    /// Its holder is gone without an answer.
    pub(super) fn is_gone(&self, session: &str) {
        if self.state().silent.remove(session).is_some() {
            self.send(Event::Ended { session: session.to_owned() });
        }
        self.forget_later(session);
    }

    pub fn is_silent(&self, session: &str) -> bool {
        self.state().silent.contains_key(session)
    }
}
