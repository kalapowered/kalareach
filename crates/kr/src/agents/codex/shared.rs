// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What the parts of the module share: the way to `kr codex`, and what Codex does right now.

use super::link::{Down, Thread};
use super::sandbox::Missing;
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;
use tokio::sync::{Notify, mpsc, oneshot};
use tokio::time::{Instant, sleep, timeout};

const ANSWER: Duration = Duration::from_secs(15);
/// How long the screen may take to open another conversation when it was asked to.
const SWITCH: Duration = Duration::from_secs(10);
/// How many long outputs are kept for a phone that asks for the whole of one.
const OUTPUTS: usize = 100;

#[derive(Default)]
pub struct Shared {
    state: Mutex<State>,
    /// The screen changed.
    pub stirred: Notify,
}

#[derive(Default)]
pub struct State {
    /// To the `kr codex` that we are connected to.
    pub out: Option<mpsc::Sender<Down>>,
    /// The conversation on the screen.
    pub thread: Option<Thread>,
    /// The `kr codex` takes `Down::Quit`.
    pub quits: bool,
    /// Something on Codex's screen waits for a key, and a phone has its card.
    pub asking: bool,
    /// The screen was asked to leave a conversation for another one, when and which, and hasn't
    /// yet.
    pub switching: Option<(Instant, String)>,
    /// How many times a screen has opened a conversation.
    pub opened: u64,
    /// The person's skills, for their buttons.
    pub skills: Vec<Value>,
    /// Requests of ours that the server hasn't replied to.
    waiting: HashMap<String, oneshot::Sender<Value>>,
    next: u64,
    /// The screen as it is now.
    pub seen: Seen,
    /// Whole outputs, oldest first.
    outputs: VecDeque<(String, String)>,
    /// Messages of ours that Codex has taken up, newest last.
    taken: VecDeque<String>,
    /// The turn that "Interrupt and send" stops: what waits stays for after the new one.
    pub replacing: Option<String>,
    /// Set while Codex's sandbox isn't set up, on Windows.
    pub sandbox: Option<Missing>,
    /// Codex was asked to set it up, and hasn't said how that went.
    pub setting_up: bool,
}

#[derive(Clone, Default, PartialEq)]
pub struct Seen {
    pub rows: Vec<String>,
    pub app_cursor: bool,
    /// Codex shows the cursor in its input line, and takes it away for a menu.
    pub cursor_shown: bool,
}

impl State {
    /// Whether nothing should go to the conversation that is still here.
    pub fn switching(&self) -> bool {
        self.switching.as_ref().is_some_and(|(since, _)| since.elapsed() < SWITCH)
    }
}

/// The request left, and no reply came: Codex may still carry it out.
pub const UNHEARD: &str = "Codex didn't answer. Check before you try again.";

impl Shared {
    pub fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// A request to the app server, through `kr codex`. The error is what Codex said, that it
    /// couldn't be asked, or `UNHEARD`.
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
        let mut reply = reply.ok_or_else(|| UNHEARD.to_owned())?;
        match reply["error"]["message"].as_str() {
            Some(error) => Err(format!("Codex said no: {error}")),
            None => Ok(reply["result"].take()),
        }
    }

    /// Waits while the screen is on its way to another conversation. False when it didn't get
    /// there, and then what was meant for that one mustn't go to the one before.
    pub async fn settled(&self) -> bool {
        while self.state().switching() {
            sleep(Duration::from_millis(100)).await;
        }
        self.state().switching.take().is_none()
    }

    /// Waits until a screen has opened a conversation again, after `before` of them.
    pub async fn reopened(&self, before: u64) -> bool {
        let opened = async {
            while self.state().opened == before {
                sleep(Duration::from_millis(100)).await;
            }
        };
        timeout(SWITCH, opened).await.is_ok()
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
        state.setting_up = false;
    }

    /// Codex has started on this message of ours.
    pub fn took(&self, id: &str) {
        let mut state = self.state();
        state.taken.push_back(id.to_owned());
        if state.taken.len() > OUTPUTS {
            state.taken.pop_front();
        }
    }

    pub fn has_taken(&self, id: &str) -> bool {
        self.state().taken.iter().any(|taken| taken == id)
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
