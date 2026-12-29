// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What the parts of the module share: the way to `kr codex`, and what Codex does right now.

use super::link::{Down, Thread};
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};
use tokio::time::timeout;

const ANSWER: Duration = Duration::from_secs(15);
/// How many long outputs are kept for a phone that asks for the whole of one.
const OUTPUTS: usize = 100;

#[derive(Default)]
pub struct Shared {
    state: Mutex<State>,
}

#[derive(Default)]
pub struct State {
    /// To the `kr codex` that we are connected to.
    pub out: Option<mpsc::Sender<Down>>,
    /// The conversation on the screen.
    pub thread: Option<Thread>,
    /// The person's skills, for their buttons.
    pub skills: Vec<Value>,
    /// Requests of ours that the server hasn't replied to.
    waiting: HashMap<String, oneshot::Sender<Value>>,
    next: u64,
    /// Whole outputs, oldest first.
    outputs: VecDeque<(String, String)>,
}

impl Shared {
    pub fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// A request to the app server, through `kr codex`. The error is what Codex said, or that it
    /// didn't say anything.
    pub async fn call(&self, method: &str, params: Value) -> Result<Value, String> {
        let gone = || "Codex isn't reachable right now.".to_owned();
        let (send, receive) = oneshot::channel();
        let (out, id) = {
            let mut state = self.state();
            let out = state.out.clone().ok_or_else(gone)?;
            state.next += 1;
            let id = format!("main-{}", state.next);
            state.waiting.insert(id.clone(), send);
            (out, id)
        };
        let message = json!({ "id": id, "method": method, "params": params });
        out.send(Down::Call { message }).await.map_err(|_| gone())?;
        let reply = timeout(ANSWER, receive).await.ok().and_then(Result::ok);
        self.state().waiting.remove(&id);
        let mut reply = reply.ok_or_else(gone)?;
        match reply["error"]["message"].as_str() {
            Some(error) => Err(format!("Codex said no: {error}")),
            None => Ok(reply["result"].take()),
        }
    }

    /// An id for a message of ours that was never used before. It starts with "kr-".
    pub fn message_id(&self) -> String {
        let mut state = self.state();
        state.next += 1;
        format!("kr-{:x}-{}", crate::hub::now(), state.next)
    }

    pub fn replied(&self, mut message: Value) {
        let id = message["id"].take();
        if let Some(waiting) = id.as_str().and_then(|id| self.state().waiting.remove(id)) {
            let _ = waiting.send(message);
        }
    }

    /// The connection to `kr codex` is gone: nobody will reply now.
    pub fn disconnected(&self) {
        let mut state = self.state();
        state.out = None;
        state.waiting.clear();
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
