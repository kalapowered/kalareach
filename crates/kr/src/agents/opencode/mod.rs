// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! OpenCode, through a private server of its own.
//!
//! `opencode` in a session runs `kr opencode` (`run`), which stands in ([`crate::stand_in`]). It
//! starts `opencode serve` (`server`) and the OpenCode screen, and stands between them (`requests`).
//! The main process joins it over a local socket (`link`), may come and go, talks to the same
//! server and turns what it says into the session's conversation (`follow`). What a person does on
//! a phone goes to the server's API (`act`), and the screen at the desk follows.

mod act;
mod api;
pub(super) mod args;
mod asks;
mod follow;
mod held;
mod host;
mod items;
mod link;
mod palette;
mod prepare;
mod requests;
mod run;
mod runs;
pub mod screen;
mod server;
mod shared;
mod turns;
mod version;
mod waiting;

pub use link::NAME;

/// The card of a permission, for a test of what reaches a phone.
#[cfg(all(test, unix))]
pub(crate) use asks::{Wanted, permission};

use crate::hub::Cx;
use crate::stand_in;
use crate::system::Program;
use crate::term::{Marked, View};
use kr_wire::{Got, When, Why};
use shared::Shared;
use std::ffi::OsString;
use std::process::ExitCode;
use std::sync::Arc;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

/// Runs OpenCode in this terminal, with us in between where that works.
pub fn launch(args: Vec<OsString>) -> ExitCode {
    run::launch(args)
}

/// What the main process finds the `kr opencode` of the program in front by, if it is one.
pub fn ours(program: &Program) -> Option<u32> {
    (!args::is_command(&program.args)).then(|| stand_in::of(link::NAME, program)).flatten()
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
        let seen = screen::Seen::of(view);
        let mut state = self.shared.state();
        if state.seen != seen {
            state.seen = seen;
            self.shared.stirred.notify_one();
        }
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
