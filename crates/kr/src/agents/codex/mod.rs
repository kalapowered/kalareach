// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Codex, through a private app server.
//!
//! `codex` in a session runs `kr codex` (`run`), the process that the terminal runs. It starts an
//! app server of its own and the Codex screen, and stands between them (`relay`). The main process
//! joins it over a local socket (`link`), may come and go, and turns what the server says into the
//! session's conversation (`follow`). What a person does on a phone goes the same way back (`act`).

mod act;
#[cfg(unix)]
mod args;
mod asks;
mod follow;
mod items;
mod link;
mod menus;
mod palette;
#[cfg(unix)]
mod relay;
#[cfg(unix)]
mod run;
mod shared;
mod waiting;
#[cfg(unix)]
pub(super) mod watch;

use crate::hub::{Cx, Done};
use crate::system::Program;
use crate::term::{Marked, View};
use kr_wire::{Got, When, Why};
use shared::{Seen, Shared};
use std::ffi::OsString;
use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::timeout;

/// How long a button may keep the session waiting.
const PATIENCE: Duration = Duration::from_secs(5);

/// The words after `codex`, if that is what this process was started as: through our shim, or as
/// `kr codex`.
pub fn asked() -> Option<Vec<OsString>> {
    let mut args = std::env::args_os();
    let first = args.next()?;
    if Path::new(&first).file_stem().is_some_and(|name| name == "codex") {
        return Some(args.collect());
    }
    // `kr codex`, but not `opencode codex`, where it is a folder.
    let shim = Path::new(&first)
        .file_stem()
        .is_some_and(|name| crate::shell::SHIMS.iter().any(|shim| name == *shim));
    (!shim && args.next()? == "codex").then(|| args.collect())
}

/// Runs Codex in this terminal, with us in between where that works.
pub fn launch(args: Vec<OsString>) -> ExitCode {
    #[cfg(unix)]
    {
        run::launch(args)
    }
    #[cfg(windows)]
    {
        let status = crate::agents::which::real_program("codex")
            .and_then(|codex| std::process::Command::new(codex).args(args).status().ok());
        status
            .and_then(|status| status.code())
            .map_or(ExitCode::FAILURE, |code| ExitCode::from(u8::try_from(code).unwrap_or(1)))
    }
}

/// The process group of the `kr codex` that this program in front belongs to, if it is one.
pub fn ours(program: &Program) -> Option<u32> {
    #[cfg(unix)]
    {
        if program.name != "codex" {
            return None;
        }
        // SAFETY: takes no pointer.
        let group = unsafe { libc::getpgid(program.pid as libc::pid_t) };
        let group = u32::try_from(group).ok()?;
        // `kr codex` may not have made its socket yet when it is seen first.
        let is_kr = program.path.file_stem().is_some_and(|name| name == "kr");
        (is_kr || link::socket(group).exists()).then_some(group)
    }
    #[cfg(windows)]
    {
        let _ = program;
        None
    }
}

#[cfg(unix)]
async fn open(
    socket: &Path,
) -> Option<(tokio::net::unix::OwnedReadHalf, tokio::net::unix::OwnedWriteHalf)> {
    tokio::net::UnixStream::connect(socket).await.ok().map(tokio::net::UnixStream::into_split)
}

#[cfg(windows)]
async fn open(_socket: &Path) -> Option<(tokio::io::Empty, tokio::io::Sink)> {
    None
}

/// What a person wrote, on its way to Codex.
struct Say {
    text: String,
    files: Vec<String>,
    when: When,
    done: Done,
}

/// The module while Codex is in front.
pub struct Codex {
    shared: Arc<Shared>,
    /// One task sends what is said, in order, so that the session never waits for Codex.
    say: mpsc::UnboundedSender<Say>,
    tasks: [JoinHandle<()>; 2],
}

impl Drop for Codex {
    fn drop(&mut self) {
        self.tasks.iter().for_each(JoinHandle::abort);
    }
}

impl Codex {
    pub fn new(cx: &Cx, group: u32) -> Codex {
        let shared = Arc::new(Shared::default());
        let follow = tokio::spawn(follow::follow(cx.clone(), group, shared.clone()));
        let (say, mut said) = mpsc::unbounded_channel::<Say>();
        let (cx, with) = (cx.clone(), shared.clone());
        let talk = tokio::spawn(async move {
            while let Some(Say { text, files, when, done }) = said.recv().await {
                let got = if with.settled().await {
                    act::say(&cx, &with, &text, &files, when).await
                } else {
                    let why = "Codex didn't open the conversation. Look at the terminal.";
                    crate::agents::no(Why::NotNow, why)
                };
                // Whoever asked may be gone, and that is fine.
                let _ = done.send(got);
            }
        });
        Codex { shared, say, tasks: [follow, talk] }
    }

    pub fn output(&mut self, _cx: &Cx, view: &View, _at: u64, _bytes: &[u8], _marks: &[Marked]) {
        self.shown(view);
    }

    pub fn shown(&mut self, view: &View) {
        self.shared.state().seen = Seen {
            rows: view.text_rows(),
            app_cursor: view.app_cursor(),
            cursor_shown: view.cursor_shown(),
        };
    }

    pub fn say(&self, text: &str, files: &[String], when: When, done: Done) {
        let (text, files) = (text.to_owned(), files.to_vec());
        let _ = self.say.send(Say { text, files, when, done });
    }

    pub async fn run(&mut self, cx: &Cx, command: &str, value: Option<&str>) -> Got {
        let done = timeout(PATIENCE, act::run(cx, &self.shared, command, value)).await;
        done.unwrap_or_else(|_| {
            crate::agents::no(Why::Other, "Codex is slow to answer. Look at the terminal.")
        })
    }

    pub async fn full_output(&mut self, _cx: &Cx, item: &str) -> Got {
        match self.shared.output(item) {
            Some(text) => Got::Text { text },
            None => crate::agents::no(Why::NothingThere, "That output isn't kept any more."),
        }
    }

    pub fn stash(&self) -> Option<Vec<u8>> {
        // The server has the whole conversation, and `kr codex` what still waits.
        None
    }
}
