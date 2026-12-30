// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What `kr opencode` and the main process say to each other, one JSON object per line.
//!
//! A `kr opencode` keeps running while `kr` is updated under it, so these only ever get
//! additions. It only says where its server is reached and which conversation is on the screen.
//! The main process talks to the server itself, through the proxy.

use serde::{Deserialize, Serialize};

/// Where the main process finds the `kr opencode` that runs in front of a terminal, by its
/// process group. The OpenCode screen is in the same group, so either process leads here.
pub fn socket(group: u32) -> std::path::PathBuf {
    crate::paths::run().join("opencode").join(group.to_string())
}

/// From `kr opencode`.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Up {
    /// First on every connection.
    Hello {
        /// New for each `kr opencode`, so that the ids of its asks are new too.
        instance: String,
        /// The proxy of `kr opencode`, which stays where it is when a server is started again.
        url: String,
        password: String,
        /// Where OpenCode was started.
        folder: String,
        /// It takes `Down::Quit`. One that started before `kr` was updated may not.
        #[serde(default)]
        quits: bool,
    },
    /// Another conversation is on the screen.
    Screen { session: String },
    /// The server is taking its time, so nothing can be done with it yet but to stop.
    Starting,
    /// The server is up.
    Ready,
    /// Our part gave up: plain OpenCode runs here from now on.
    Plain {
        /// What to tell the person, where it is an OpenCode that we can't follow.
        #[serde(default)]
        other: Option<String>,
    },
    /// The person left OpenCode. Without this, it may be the computer that goes down.
    Left,
    #[serde(other)]
    Unknown,
}

/// From the main process.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Down {
    /// Start the screen again on this conversation.
    Show { session: String },
    /// End the screen, and `kr opencode` with it.
    Quit,
    #[serde(other)]
    Unknown,
}
