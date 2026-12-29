// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What the parts of the module share: the way to OpenCode, and what it does right now.

use super::api::Api;
use super::link::Down;
use serde_json::Value;
use std::collections::{HashSet, VecDeque};
use std::sync::{Mutex, MutexGuard};
use tokio::sync::mpsc;

/// How many long outputs are kept for a phone that asks for the whole of one.
const OUTPUTS: usize = 100;

#[derive(Default)]
pub struct Shared {
    state: Mutex<State>,
}

#[derive(Default)]
pub struct State {
    /// When OpenCode came in front, in milliseconds since 1970.
    pub came: u64,
    /// The server, once `kr opencode` has said where it is.
    pub api: Option<Api>,
    /// To that `kr opencode`.
    pub out: Option<mpsc::Sender<Down>>,
    /// It takes `Down::Quit`.
    pub quits: bool,
    /// Tells the follower that we put another conversation on the screen.
    pub show: Option<mpsc::UnboundedSender<String>>,
    /// The conversation on the screen, once there is one.
    pub session: Option<String>,
    /// The one that is about to take its place. What a person says goes there already.
    pub next: Option<String>,
    /// What the terminal shows, for what waits there.
    pub seen: super::screen::Seen,
    pub agent: String,
    /// Provider and model.
    pub model: Option<(String, String)>,
    /// The conversations that are working right now.
    pub busy: HashSet<String>,
    /// The commands and skills that the server listed.
    pub commands: Vec<Value>,
    pub skills: Vec<Value>,
    /// Whole outputs, oldest first.
    outputs: VecDeque<(String, String)>,
}

impl Shared {
    pub fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn keep_output(&self, item: &str, output: String) {
        let mut state = self.state();
        state.outputs.retain(|(old, _)| old != item);
        state.outputs.push_back((item.to_owned(), output));
        if state.outputs.len() > OUTPUTS {
            state.outputs.pop_front();
        }
    }

    pub fn output(&self, item: &str) -> Option<String> {
        self.state().outputs.iter().find(|(old, _)| old == item).map(|(_, output)| output.clone())
    }
}
