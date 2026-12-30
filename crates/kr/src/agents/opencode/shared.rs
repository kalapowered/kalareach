// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What the parts of the module share: the way to OpenCode, and what it does right now.

use super::api::Api;
use super::link::Down;
use serde_json::Value;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;
use tokio::sync::{Notify, mpsc};
use tokio::time::{Instant, sleep};

/// How many long outputs are kept for a phone that asks for the whole of one.
const OUTPUTS: usize = 100;
/// How long a turn that was stopped may take to be over.
const STOPS: Duration = Duration::from_secs(5);

#[derive(Default)]
pub struct Shared {
    state: Mutex<State>,
    /// The screen changed.
    pub stirred: Notify,
}

#[derive(Default)]
pub struct State {
    /// When OpenCode came in front, in milliseconds since 1970.
    pub came: u64,
    /// The server, once `kr opencode` has said where it is.
    pub api: Option<Api>,
    /// It is not up yet: all there is to do is to stop.
    pub starting: bool,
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
    /// What a stop takes out of OpenCode's queue, by item id, and whether it is held already.
    pub taking: HashMap<String, bool>,
    /// The conversations that "Interrupt and send" stops: what waits there stays for after the
    /// new message.
    pub replacing: HashSet<String>,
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

    /// OpenCode answers a stop at once and says a moment later that the turn is over. Waits for
    /// that, though not for ever.
    pub async fn stopped(&self, session: &str) {
        let until = Instant::now() + STOPS;
        while self.state().busy.contains(session) && Instant::now() < until {
            sleep(Duration::from_millis(20)).await;
        }
    }

    /// "Interrupt and send" is about to stop this conversation.
    pub fn replaces(&self, session: &str) {
        let mut state = self.state();
        if state.busy.contains(session) {
            state.replacing.insert(session.to_owned());
        }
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
