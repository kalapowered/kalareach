// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Claude Code, through its own hooks and transcript.
//!
//! A session's environment names a plugin folder of ours ([`prepare`] writes it), so every Claude
//! Code that is started there runs `kr hook claude`. A task per Claude Code process (`follow`)
//! turns those hooks and the transcript into the conversation, the state and the asks. What a
//! phone writes is typed into the terminal.

pub(super) mod args;
mod ask;
mod asking;
mod behind;
mod catalog;
mod drive;
mod first_start;
mod follow;
mod held;
mod hook;
mod lines;
pub(crate) mod links;
mod live;
mod moved;
mod palette;
mod past;
mod plugin;
mod say;
mod screen;
mod sessions;
mod shim;
mod signin;
mod text;
mod tools;
/// How a change that isn't made yet reads, for the other agents' cards too.
pub(crate) use tools::change as changed_lines;
mod transcript;
mod watch;
mod yes_no;

pub use hook::{Step, before as before_hook};
pub use plugin::prepare;
pub use shim::{asked, launch};

use crate::agents::no;
use crate::hold;
use crate::hub::{Cx, Done, Hook};
use crate::system::Program;
use crate::term::{Marked, View};
use follow::{Follow, Kept, Msg};
use kr_wire::{Got, When, Why};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use tokio::sync::{Notify, mpsc, oneshot};

/// The screen of one Claude Code as it is now, for the follower to look at, and its keyboard.
#[derive(Clone, Default)]
pub struct Screen {
    seen: Arc<Mutex<Seen>>,
    program: u32,
    /// Told of each output, for the follower when it is at rest.
    stirred: Arc<Notify>,
    /// What the prompt held around the last message.
    /// The last message, as `screen::prompt` read it when Enter was pressed on it.
    last: Arc<Mutex<Option<String>>>,
}

#[derive(Default)]
struct Seen {
    rows: Vec<String>,
    /// How the program wants its keys: the arrows, and pastes.
    app_cursor: bool,
    paste: bool,
    /// Where the link to a sign-in page leads, if one is on the screen.
    link: Option<String>,
}

impl Screen {
    /// Types for this Claude Code and nothing else. False once it reads no more: what it hadn't
    /// read is gone then, and no shell behind it gets it.
    async fn type_in(&self, cx: &Cx, bytes: &[u8]) -> Result<bool, hold::Closed> {
        cx.type_to(self.program, bytes).await
    }

    fn rows(&self) -> Vec<String> {
        lock(&self.seen).rows.clone()
    }

    fn app_cursor(&self) -> bool {
        lock(&self.seen).app_cursor
    }

    fn paste(&self) -> bool {
        lock(&self.seen).paste
    }

    fn link(&self) -> Option<String> {
        lock(&self.seen).link.clone()
    }

    fn set(&self, view: &View) {
        let (mut rows, app_cursor) = (view.text_rows(), view.app_cursor());
        if cfg!(windows) {
            screen::usual_signs(&mut rows);
        }
        let (paste, link) = (view.bracketed_paste(), view.link("/oauth/"));
        *lock(&self.seen) = Seen { rows, app_cursor, paste, link };
        self.stirred.notify_one();
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

struct Follower {
    mail: mpsc::UnboundedSender<Msg>,
    kept: Arc<Mutex<Kept>>,
    screen: Screen,
}

/// The followers by session and process. One goes on while its Claude Code is suspended or behind
/// another program, so that `fg` finds everything as it was.
static RUNNING: Mutex<Vec<(String, u32, Arc<Follower>)>> = Mutex::new(Vec::new());

pub struct Claude {
    follower: Arc<Follower>,
}

impl Claude {
    pub fn new(cx: &Cx, program: &Program) -> Claude {
        let mut running = lock(&RUNNING);
        running.retain(|(.., follower)| !follower.mail.is_closed());
        let same = |(session, pid, _): &&(String, u32, Arc<Follower>)| {
            session == cx.session() && *pid == program.pid
        };
        if let Some((.., follower)) = running.iter().find(same) {
            return Claude { follower: Arc::clone(follower) };
        }
        behind::in_front(cx.session(), program.pid);
        let (mail, inbox) = mpsc::unbounded_channel();
        let kept = Arc::<Mutex<Kept>>::default();
        let screen = Screen { program: program.pid, ..Screen::default() };
        let follow = Follow::new(
            cx.clone(),
            mail.downgrade(),
            Arc::clone(&kept),
            screen.clone(),
            program.clone(),
        );
        tokio::spawn(follow.run(inbox));
        let follower = Arc::new(Follower { mail, kept, screen });
        running.push((cx.session().to_owned(), program.pid, Arc::clone(&follower)));
        Claude { follower }
    }

    pub fn output(&mut self, _cx: &Cx, view: &View, _at: u64, _bytes: &[u8], _marks: &[Marked]) {
        self.follower.screen.set(view);
    }

    /// The follower answers once the message is typed, or says why it wasn't.
    pub fn say(&mut self, text: &str, files: &[String], when: When, done: Done) {
        let (text, files) = (text.to_owned(), files.to_vec());
        let sent = self.follower.mail.send(Msg::Say { text, files, when, done });
        if let Err(mpsc::error::SendError(Msg::Say { done, .. })) = sent {
            let _ = done.send(gone());
        }
    }

    /// The follower answers once the button has worked, or says why it didn't.
    pub fn run(&mut self, command: &str, value: Option<&str>, done: Done) {
        let (command, value) = (command.to_owned(), value.map(str::to_owned));
        let sent = self.follower.mail.send(Msg::Run { command, value, done });
        if let Err(mpsc::error::SendError(Msg::Run { done, .. })) = sent {
            let _ = done.send(gone());
        }
    }

    /// A bare Esc from a phone does what Stop does. Unlike that button it is also a key, such as
    /// the one that leaves a list, so nothing refuses it.
    pub fn escape(&mut self, done: Done) {
        let sent = self.follower.mail.send(Msg::Escape { done });
        if let Err(mpsc::error::SendError(Msg::Escape { done })) = sent {
            let _ = done.send(gone());
        }
    }

    pub async fn full_output(&mut self, _cx: &Cx, item: &str) -> Got {
        let item = item.to_owned();
        self.request(|done| Msg::Output { item, done }).await
    }

    pub async fn hook(&mut self, _cx: &Cx, hook: Hook) {
        let _ = self.follower.mail.send(Msg::Hook(hook));
    }

    pub fn stash(&self) -> Option<Vec<u8>> {
        serde_json::to_vec(&*lock(&self.follower.kept)).ok()
    }

    pub fn restore(&mut self, blob: &[u8]) {
        let _ = self.follower.mail.send(Msg::Restore(blob.to_vec()));
    }

    pub fn shown(&mut self, view: &View) {
        self.follower.screen.set(view);
        let _ = self.follower.mail.send(Msg::Shown);
    }

    async fn request(&self, message: impl FnOnce(oneshot::Sender<Got>) -> Msg) -> Got {
        let (done, got) = oneshot::channel();
        if self.follower.mail.send(message(done)).is_err() {
            return gone();
        }
        got.await.unwrap_or_else(|_| gone())
    }
}

/// A hook of a Claude Code while something else is in front.
pub fn hook_behind(cx: &Cx, hook: Hook) {
    let pid = hook.event["kr_pid"].as_str().and_then(|pid| pid.parse().ok());
    // An older one doesn't say who it is.
    let Some(pid) = pid else { return };
    let running = lock(&RUNNING);
    // One that is suspended is followed all the time.
    match running.iter().find(|(session, of, _)| session == cx.session() && *of == pid) {
        Some((.., follower)) if !follower.mail.is_closed() => {
            let _ = follower.mail.send(Msg::Hook(hook));
        }
        _ => behind::hook(cx, pid, hook),
    }
}

fn gone() -> Got {
    no(Why::Gone, "Claude Code isn't there any more.")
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
