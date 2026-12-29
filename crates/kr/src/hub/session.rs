// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! One task per session. It follows the holder's output, knows which program is in front, and owns
//! the module that turns that program into a conversation and a palette.

use super::{AskTicket, Hub, Who};
use crate::hold;
use kr_wire::{
    Ask, AskWhat, Call, Command, Failure, Got, Item, Session, Spot, State, What, When, Why,
};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::sync::oneshot;

/// What reaches a session's task.
pub enum Mail {
    Say {
        text: String,
        files: Vec<String>,
        when: When,
        done: oneshot::Sender<Got>,
    },
    Run {
        command: String,
        value: Option<String>,
        done: oneshot::Sender<Got>,
    },
    Press {
        keys: Vec<String>,
        done: oneshot::Sender<Got>,
    },
    MoveCursor {
        to: Spot,
        done: oneshot::Sender<Got>,
    },
    Scroll {
        rows: i32,
        done: oneshot::Sender<Got>,
    },
    /// The whole output of a run.
    Output {
        item: String,
        done: oneshot::Sender<Got>,
    },
    Hook(Hook),
    Close {
        done: oneshot::Sender<Got>,
    },
}

/// An agent's hook command (`kr hook <agent>`) passed this on and waits.
pub struct Hook {
    /// "claude", "codex".
    pub agent: String,
    /// The JSON that the agent gave the hook.
    pub event: serde_json::Value,
    /// What the hook prints for the agent. Drop it to print nothing, which means "carry on as if I
    /// weren't here".
    pub reply: oneshot::Sender<serde_json::Value>,
}

/// What the module for the program in front can do to its session.
#[derive(Clone)]
pub struct Cx {
    hub: Arc<Hub>,
    session: String,
    hold: hold::Client,
}

impl Cx {
    pub fn session(&self) -> &str {
        &self.session
    }

    pub fn info(&self) -> Option<Session> {
        self.hub.session(&self.session)
    }

    /// Adds an item to the conversation, or replaces the one with this id where it stands.
    pub fn put(&self, id: impl Into<String>, what: What) {
        self.hub.put(&self.session, Item { id: id.into(), rev: 0, place: 0, at: now(), what });
    }

    pub fn state(&self, state: State) {
        self.hub.update(&self.session, |session| session.state = state);
    }

    /// One line about what it is doing now.
    pub fn line(&self, line: impl Into<String>) {
        let line = line.into();
        self.hub.update(&self.session, |session| session.line = line);
    }

    pub fn commands(&self, commands: Vec<Command>) {
        self.hub.update(&self.session, |session| session.commands = commands);
    }

    pub fn can_queue(&self, can_queue: bool) {
        self.hub.update(&self.session, |session| session.can_queue = can_queue);
    }

    /// Asks the person. `id` must never have been used before.
    pub fn ask(&self, id: impl Into<String>, app_name: &str, what: AskWhat) -> AskTicket {
        let info = self.info();
        self.hub.ask(Ask {
            id: id.into(),
            session: self.session.clone(),
            app: info.as_ref().and_then(|info| info.app.clone()).unwrap_or_default(),
            app_name: app_name.to_owned(),
            folder: info.map(|info| info.folder).unwrap_or_default(),
            since: now(),
            what,
        })
    }

    /// Types these bytes into the terminal, once.
    pub async fn type_in(&self, bytes: &[u8]) -> anyhow::Result<()> {
        Ok(self.hold.type_in(bytes).await?)
    }

    /// Pastes text into the terminal, so that line breaks in it don't submit it.
    pub async fn paste(&self, text: &str) -> anyhow::Result<()> {
        self.type_in(format!("\x1b[200~{text}\x1b[201~").as_bytes()).await
    }
}

/// See [`Hub::call`].
pub(super) async fn call(hub: &Arc<Hub>, who: &Who, call: Call) -> Got {
    match call {
        Call::Answer { ask, answer } => hub.answer(who, &ask, answer),
        Call::Ping => Got::Done,
        _ => Got::No {
            failure: Failure {
                why: Why::Unsupported,
                text: "This version of kr can't do that yet.".into(),
            },
        },
    }
}

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_millis() as u64)
}
