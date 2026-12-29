// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What `kr codex` and the main process say to each other, one JSON object per line.
//!
//! A `kr codex` keeps running while `kr` is updated under it, so these only ever get additions.
//! It passes the server's messages on as they are, and the main process does all the reading.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::PathBuf;

/// Where the main process finds the `kr codex` that runs in front of a terminal, by its process
/// group. The Codex screen is in the same group, so either process leads here.
pub fn socket(group: u32) -> PathBuf {
    crate::paths::run().join("codex").join(group.to_string())
}

/// From `kr codex`.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Up {
    /// First on every connection.
    Hello {
        /// New for each `kr codex`, so that the ids of its asks are new too.
        instance: String,
        /// The conversation on the screen, once there is one.
        #[serde(default)]
        thread: Option<Thread>,
        /// The server's requests that still wait for an answer.
        #[serde(default)]
        pending: Vec<Value>,
        /// It takes `Down::Quit`. One that started before `kr` was updated may not.
        #[serde(default)]
        quits: bool,
    },
    /// Another conversation is on the screen.
    Thread { thread: Option<Thread> },
    /// What the server said: a notification, or a request.
    Server { message: Value },
    /// A request of the server's has its answer. `here` when it came from the screen at the desk.
    Answered {
        id: Value,
        here: bool,
        #[serde(default)]
        result: Value,
    },
    /// The server's reply to a `Call`.
    Reply { message: Value },
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Thread {
    pub id: String,
    /// The turn that runs now.
    #[serde(default)]
    pub turn: Option<String>,
    /// What the server said about model and permissions when the screen opened it, and what has
    /// changed since.
    #[serde(default)]
    pub settings: Value,
}

/// From the main process.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Down {
    /// A request to the server. Its reply comes as `Up::Reply` with the same id.
    Call { message: Value },
    /// The answer to a request of the server's.
    Answer { id: Value, result: Value },
    /// Start the screen again, on a new conversation or on this one.
    Restart {
        #[serde(default)]
        resume: Option<String>,
    },
    /// End the screen, and with it Codex, as `/quit` does at the desk.
    Quit,
    #[serde(other)]
    Unknown,
}
