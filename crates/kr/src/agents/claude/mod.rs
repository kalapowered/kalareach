// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Claude Code, through its own hooks and transcript.
//!
//! A session's environment names a plugin folder of ours ([`prepare`] writes it), so every Claude
//! Code that is started there runs `kr hook claude`. A task per Claude Code (`follow`) turns those
//! hooks and the transcript into the conversation, the state and the asks. What a phone writes is
//! typed into the terminal.

mod ask;
mod follow;
mod hook;
mod plugin;
mod say;
mod text;
mod tools;
mod transcript;

pub use hook::{Step, before as before_hook};
pub use plugin::prepare;

use crate::agents::no;
use crate::hub::{Cx, Hook};
use crate::system::Program;
use crate::term::{Marked, View};
use follow::{Follow, Kept, Msg};
use kr_wire::{Got, When, Why};
use std::sync::{Arc, Mutex};
use tokio::sync::{mpsc, oneshot};

pub struct Claude {
    mail: mpsc::UnboundedSender<Msg>,
    kept: Arc<Mutex<Kept>>,
}

impl Claude {
    pub fn new(cx: &Cx) -> Claude {
        let (mail, inbox) = mpsc::unbounded_channel();
        let kept = Arc::<Mutex<Kept>>::default();
        let follow = Follow::new(cx.clone(), mail.downgrade(), Arc::clone(&kept));
        tokio::spawn(follow.run(inbox));
        Claude { mail, kept }
    }

    pub fn output(&mut self, _cx: &Cx, _view: &View, _at: u64, _bytes: &[u8], _marks: &[Marked]) {}

    pub async fn say(&mut self, _cx: &Cx, text: &str, files: &[String], when: When) -> Got {
        let (text, files) = (text.to_owned(), files.to_vec());
        self.request(|done| Msg::Say { text, files, when, done }).await
    }

    pub async fn run(&mut self, _cx: &Cx, command: &str, _value: Option<&str>) -> Got {
        let command = command.to_owned();
        self.request(|done| Msg::Run { command, done }).await
    }

    pub async fn full_output(&mut self, _cx: &Cx, item: &str) -> Got {
        let item = item.to_owned();
        self.request(|done| Msg::Output { item, done }).await
    }

    pub async fn hook(&mut self, _cx: &Cx, hook: Hook) {
        let _ = self.mail.send(Msg::Hook(hook));
    }

    pub fn stash(&self) -> Option<Vec<u8>> {
        let kept = self.kept.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        serde_json::to_vec(&*kept).ok()
    }

    pub fn restore(&mut self, blob: &[u8]) {
        let _ = self.mail.send(Msg::Restore(blob.to_vec()));
    }

    pub fn shown(&mut self) {
        let _ = self.mail.send(Msg::Shown);
    }

    async fn request(&self, message: impl FnOnce(oneshot::Sender<Got>) -> Msg) -> Got {
        let (done, got) = oneshot::channel();
        let gone = || no(Why::Gone, "Claude Code isn't there any more.");
        if self.mail.send(message(done)).is_err() {
            return gone();
        }
        got.await.unwrap_or_else(|_| gone())
    }
}

/// A `claude` that prints something and leaves, such as `claude -p` in a script. Nobody talks to
/// it, so it is a command like any other.
pub fn prints_only(program: &Program) -> bool {
    const FLAGS: [&str; 6] = ["-p", "--print", "-v", "--version", "-h", "--help"];
    const COMMANDS: [&str; 7] =
        ["mcp", "update", "doctor", "install", "plugin", "auth", "setup-token"];
    let mut args = program.args.iter().skip(1).take_while(|arg| *arg != "--");
    let command = program.args.get(1).is_some_and(|first| COMMANDS.contains(&first.as_str()));
    command || args.any(|arg| FLAGS.contains(&arg.as_str()))
}
