// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! OpenCode, through a private server of its own.
//!
//! `opencode` in a session runs `kr opencode` (`run`), the process that the terminal runs. It
//! starts `opencode serve` (`server`) and the OpenCode screen, and stands between them (`proxy`).
//! The main process joins it over a local socket (`link`), may come and go, talks to the same
//! server and turns what it says into the session's conversation (`follow`). What a person does on
//! a phone goes to the server's API (`act`), and the screen at the desk follows.

mod act;
mod api;
#[cfg(unix)]
mod args;
mod asks;
mod follow;
#[cfg(unix)]
mod host;
mod items;
mod link;
mod palette;
#[cfg(unix)]
mod prepare;
#[cfg(unix)]
mod proxy;
#[cfg(unix)]
mod run;
mod screen;
#[cfg(unix)]
mod server;
mod shared;
mod turns;
mod waiting;

use crate::hub::Cx;
use crate::system::Program;
use crate::term::{Marked, View};
use kr_wire::{Got, When, Why};
use shared::Shared;
use std::ffi::OsString;
use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

/// The words after `opencode`, if that is what this process was started as: through our shim, or
/// as `kr opencode`.
pub fn asked() -> Option<Vec<OsString>> {
    let mut args = std::env::args_os();
    let first = args.next()?;
    if Path::new(&first).file_stem().is_some_and(|name| name == "opencode") {
        return Some(args.collect());
    }
    (args.next()? == "opencode").then(|| args.collect())
}

/// Runs OpenCode in this terminal, with us in between where that works.
pub fn launch(args: Vec<OsString>) -> ExitCode {
    #[cfg(unix)]
    {
        run::launch(args)
    }
    #[cfg(windows)]
    {
        let status = crate::agents::which::real_program("opencode")
            .and_then(|opencode| std::process::Command::new(opencode).args(args).status().ok());
        status
            .and_then(|status| status.code())
            .map_or(ExitCode::FAILURE, |code| ExitCode::from(u8::try_from(code).unwrap_or(1)))
    }
}

/// The process group of the `kr opencode` that this program in front belongs to, if it is one.
pub fn ours(program: &Program) -> Option<u32> {
    #[cfg(unix)]
    {
        if program.name != "opencode" {
            return None;
        }
        // SAFETY: takes no pointer.
        let group = unsafe { libc::getpgid(program.pid as libc::pid_t) };
        let group = u32::try_from(group).ok()?;
        // `kr opencode` may not have made its socket yet when it is seen first.
        let is_kr = program.path.file_stem().is_some_and(|name| name == "kr");
        (is_kr || link::socket(group).exists()).then_some(group)
    }
    #[cfg(windows)]
    {
        let _ = program;
        None
    }
}

/// The module while OpenCode is in front.
pub struct OpenCode {
    shared: Arc<Shared>,
    follow: JoinHandle<()>,
}

impl Drop for OpenCode {
    fn drop(&mut self) {
        self.follow.abort();
    }
}

impl OpenCode {
    pub fn new(cx: &Cx, group: u32) -> OpenCode {
        let shared = Arc::new(Shared::default());
        let (show, shown) = mpsc::unbounded_channel();
        {
            let mut state = shared.state();
            state.show = Some(show);
            state.came = crate::hub::now();
        }
        let follow = tokio::spawn(follow::follow(cx.clone(), group, shared.clone(), shown));
        OpenCode { shared, follow }
    }

    pub fn output(&mut self, _cx: &Cx, view: &View, _at: u64, _bytes: &[u8], _marks: &[Marked]) {
        self.shown(view);
    }

    /// Its palette goes out when the conversation on the screen is found.
    pub fn shown(&mut self, view: &View) {
        self.shared.state().seen = screen::Seen::of(view);
    }

    pub async fn say(&mut self, cx: &Cx, text: &str, files: &[String], when: When) -> Got {
        act::say(cx, &self.shared, text, files, when).await
    }

    pub async fn run(&mut self, cx: &Cx, command: &str, value: Option<&str>) -> Got {
        act::run(cx, &self.shared, command, value).await
    }

    pub async fn full_output(&mut self, _cx: &Cx, item: &str) -> Got {
        match self.shared.output(item) {
            Some(text) => Got::Text { text },
            None => crate::agents::no(Why::NothingThere, "That output isn't kept any more."),
        }
    }

    pub fn stash(&self) -> Option<Vec<u8>> {
        // The server has the whole conversation and everything that waits.
        None
    }
}
