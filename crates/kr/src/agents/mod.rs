// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! One module per program that KalaReach knows. A session's task ([`crate::hub`]) owns the module
//! for the program in front, gives it a [`Cx`], and calls it when something happens.
//!
//! - `shell`: commands and output, from the marks that our shell lines print.
//! - `screen`: any full-screen program, and nano with its own palette.
//! - `claude`, `codex`: agents, through their own hooks or API.
//! - `apps`: the programs that can be started, and which of them are installed.
//!
//! There is no plugin format yet. All modules have the functions of [`Front`], and that is the
//! whole framework.

pub mod apps;
pub mod claude;
mod screen;
mod shell;

pub use claude::Claude;
pub use screen::Screen;
pub use shell::Shell;

use crate::hub::{Cx, Hook};
use crate::system::Program;
use crate::term::{Marked, View};
use kr_wire::{Failure, Got, Spot, When, Why};

/// The module for the program in front of one session.
///
/// Every function returns quickly. Anything that takes time runs in a task of the module's own,
/// with a clone of the [`Cx`].
pub enum Front {
    Shell(Shell),
    Screen(Screen),
    Claude(Claude),
}

macro_rules! each {
    ($front:expr, $module:ident => $do:expr) => {
        match $front {
            Front::Shell($module) => $do,
            Front::Screen($module) => $do,
            Front::Claude($module) => $do,
        }
    };
}

impl Front {
    /// New output, with the marks in it. `view` already has it.
    pub fn output(&mut self, cx: &Cx, view: &View, offset: u64, bytes: &[u8], marks: &[Marked]) {
        each!(self, module => module.output(cx, view, offset, bytes, marks))
    }

    /// The person wrote something in Conversation. `files` are paths on this machine.
    pub async fn say(&mut self, cx: &Cx, text: &str, files: &[String], when: When) -> Got {
        each!(self, module => module.say(cx, text, files, when).await)
    }

    /// A button of the palette.
    pub async fn run(&mut self, cx: &Cx, command: &str, value: Option<&str>) -> Got {
        each!(self, module => module.run(cx, command, value).await)
    }

    /// Drags the cursor there.
    pub async fn move_cursor(&mut self, cx: &Cx, view: &View, to: Spot) -> Got {
        match self {
            Front::Screen(screen) => screen.move_cursor(cx, view, to).await,
            _ => not_now(),
        }
    }

    pub async fn scroll(&mut self, cx: &Cx, view: &View, rows: i32) -> Got {
        match self {
            Front::Screen(screen) => screen.scroll(cx, view, rows).await,
            _ => not_now(),
        }
    }

    /// The whole output behind an item of the conversation.
    pub async fn full_output(&mut self, cx: &Cx, item: &str) -> Got {
        each!(self, module => module.full_output(cx, item).await)
    }

    /// The agent's hook command passed this on and waits.
    pub async fn hook(&mut self, cx: &Cx, hook: Hook) {
        // Any other module drops the hook, so the agent carries on as if we weren't here.
        if let Front::Claude(claude) = self {
            claude.hook(cx, hook).await;
        }
    }

    /// What the module needs to go on after the main process restarts. Kept with the session.
    pub fn stash(&self) -> Option<Vec<u8>> {
        each!(self, module => module.stash())
    }

    /// Gets back what `stash` gave, after the main process restarted.
    pub fn restore(&mut self, _cx: &Cx, blob: &[u8]) {
        if let Front::Claude(claude) = self {
            claude.restore(blob);
        }
    }

    /// It is in front now: its palette and its kind of Conversation go out.
    pub fn shown(&mut self, _cx: &Cx, _view: &View) {
        if let Front::Claude(claude) = self {
            claude.shown();
        }
    }
}

/// The module for a program that has just come in front, or nothing for a command that only prints.
pub fn for_program(cx: &Cx, program: &Program, _full_screen: bool) -> Option<Front> {
    let claude = apps::known(program).is_some_and(|app| app.id == "claude");
    claude.then(|| Front::Claude(Claude::new(cx)))
}

pub fn no(why: Why, text: &str) -> Got {
    Got::No { failure: Failure { why, text: text.to_owned() } }
}

fn not_now() -> Got {
    no(Why::NotNow, "That doesn't work in this program.")
}
