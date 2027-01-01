// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What is in front of a session: its shell, a screen, or a program that a plugin's module follows. The
//! session's task owns it, gives it a [`Cx`], and calls it when something happens.

use crate::hub::call::not_now;
use crate::hub::screen::Screen;
use crate::hub::screen::now::Now;
use crate::hub::shell::Shell;
use crate::hub::{Cx, Done, InFront};
use crate::plugins::apps;
use crate::plugins::{self, module};
use crate::shells;
use crate::shells::aliases;
use crate::system::Program;
use crate::term::{Marked, View};
use kr_wire::{Got, Spot, When};
use tokio::time::Instant;

/// The module for the program in front of one session.
///
/// Every function returns quickly. Anything that takes time runs in a task of the module's own,
/// with a clone of the [`Cx`].
pub enum Front {
    /// Boxed, because it keeps far more than the others.
    Shell(Box<Shell>),
    Screen(Box<Screen>),
    /// A program that a plugin's module follows. The others above are to become such ones too.
    Plugin(InFront),
}

macro_rules! each {
    ($front:expr, $module:ident => $do:expr, else $other:expr) => {
        match $front {
            Front::Shell($module) => $do,
            Front::Screen($module) => $do,
            Front::Plugin(_) => $other,
        }
    };
}

impl Front {
    /// No module follows what runs here, though it is an agent: the general look at the screen
    /// says when it waits for the person.
    pub fn unfollowed(&self) -> bool {
        match self {
            Front::Plugin(plugin) => plugin.unfollowed(),
            Front::Screen(screen) => screen.is_agent(),
            Front::Shell(_) => false,
        }
    }

    /// Tells the shell whether an agent is in front of it, before it gets the output.
    pub fn under(&mut self, agent: bool, followed: Option<bool>) {
        if let Front::Shell(shell) = self {
            shell.under(agent, followed);
        }
    }

    /// The aliases that the shell knows.
    pub fn aliases(&mut self, cx: &Cx, from: &str, inner: bool, aliases: Vec<aliases::Alias>) {
        if let Front::Shell(shell) = self {
            shell.aliases(cx, from, inner, aliases);
        }
    }

    /// Which shell is in front: `inner` names one started inside the session's shell. True when
    /// that changed.
    pub fn at_shell(&mut self, inner: Option<shells::Shell>) -> bool {
        match self {
            Front::Shell(shell) => shell.at_shell(inner),
            _ => false,
        }
    }

    /// The program in front of the shell took the keyboard.
    pub fn open(&mut self, cx: &Cx) {
        if let Front::Shell(shell) = self {
            shell.open(cx);
        }
    }

    /// A shell without our marks shows its screen, once it has been quiet for a while.
    pub fn unmarked(&mut self, cx: &Cx, view: &View) {
        if let Front::Shell(shell) = self {
            shell.unmarked(cx, view);
        }
    }

    /// The running command has asked something in the line, or no longer does.
    pub fn unrun(&self) -> Option<(Instant, Option<String>)> {
        match self {
            Front::Shell(shell) => shell.unrun(),
            _ => None,
        }
    }

    pub fn taken_over(&mut self, stops: bool) {
        if let Front::Shell(shell) = self {
            shell.taken_over(stops);
        }
    }

    /// See [`Shell::has_read`].
    pub fn has_read(&self, since: u64) -> bool {
        matches!(self, Front::Shell(shell) if shell.has_read(since))
    }

    pub fn hold_waiting(&mut self, cx: &Cx) {
        if let Front::Shell(shell) = self {
            shell.hold_waiting(cx);
        }
    }

    pub fn waits(&mut self, cx: &Cx, waits: bool, alone: bool) {
        if let Front::Shell(shell) = self {
            shell.waits(cx, waits, alone);
        }
    }

    /// The running command asks for a password, or no longer does. `alone`: nothing is in front of
    /// the shell, so the buttons are the shell's.
    pub fn asks(&mut self, cx: &Cx, asks: bool, alone: bool) {
        if let Front::Shell(shell) = self {
            shell.asks(cx, asks, alone);
        }
    }

    pub fn overdue(&mut self) {
        if let Front::Shell(shell) = self {
            shell.overdue();
        }
    }

    pub fn shows_screen(&self) -> bool {
        matches!(self, Front::Shell(shell) if shell.shows_screen())
    }

    /// New output, with the marks in it. `view` already has it.
    pub fn output(&mut self, cx: &Cx, view: &View, offset: u64, bytes: &[u8], marks: &[Marked]) {
        if let Front::Plugin(plugin) = self {
            return plugin.output(cx, view, offset, bytes, marks);
        }
        each!(self, module => module.output(cx, view, offset, bytes, marks), else {})
    }

    /// The person wrote something in Conversation. `files` are paths on this machine. A module that
    /// has to wait until the program can take it answers `done` later.
    pub async fn say(
        &mut self,
        cx: &Cx,
        text: &str,
        files: &[String],
        when: When,
        now: &mut Now<'_>,
        done: Done,
    ) {
        let got = match self {
            Front::Plugin(plugin) => return plugin.say(cx, text, files, when, done),
            Front::Shell(shell) => return shell.say(cx, text, files, done).await,
            Front::Screen(screen) => screen.say(cx, text, files, when, Some(now)).await,
        };
        // An app that says nothing about a refused message still shows the screen.
        if let Got::No { failure } = &got {
            cx.say_on_screen(&failure.text);
        }
        // Whoever asked may be gone, and that is fine.
        let _ = done.send(got);
    }

    /// A button of the palette. A module that has to work a picker answers `done` once it has.
    pub async fn run(&mut self, cx: &Cx, command: &str, value: Option<&str>, done: Done) {
        match self {
            Front::Plugin(plugin) => plugin.run(cx, command, value, done).await,
            Front::Shell(shell) => shell.run(cx, command, value, done).await,
            Front::Screen(screen) => screen.run(cx, command, value, done).await,
        }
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

    /// The whole output behind an item of the conversation. A plugin's module is asked for it by the
    /// session's task.
    pub async fn full_output(&mut self, cx: &Cx, item: &str) -> Got {
        each!(self, module => module.full_output(cx, item).await, else not_now())
    }

    /// What the module needs to go on after the main process restarts. Kept with the session. What
    /// plugins save is kept by itself, and here for a version from before plugins, in case an update
    /// is taken back.
    // Remove the last once no such version is gone back to any more.
    pub fn stash(&self) -> Option<Vec<u8>> {
        match self {
            Front::Shell(shell) => shell.stash(),
            Front::Screen(_) => None,
            Front::Plugin(plugin) => plugin.stash(),
        }
    }

    /// Gets back what `stash` gave, after the main process restarted.
    pub fn restore(&mut self, cx: &Cx, blob: &[u8]) {
        match self {
            Front::Shell(shell) => shell.restore(cx, blob),
            Front::Screen(_) | Front::Plugin(_) => {}
        }
    }

    /// It is in front now: its palette and its kind of Conversation go out.
    pub fn shown(&mut self, cx: &Cx, view: &View) {
        match self {
            Front::Shell(shell) => shell.shown(cx, view),
            Front::Screen(screen) => screen.shown(cx, view),
            Front::Plugin(plugin) => plugin.shown(cx, view),
        }
    }

    /// The plugins changed, so what offers their buttons says them again.
    pub fn new_buttons(&mut self, cx: &Cx, view: &View) {
        match self {
            Front::Shell(shell) => shell.shown(cx, view),
            Front::Screen(screen) => screen.new_buttons(cx),
            Front::Plugin(plugin) => plugin.new_buttons(cx),
        }
    }
}

/// The module for a program that has just come in front, or nothing for a command that only prints.
pub fn for_program(cx: &Cx, program: &Program, full_screen: bool, shell: u32) -> Option<Front> {
    let app = apps::known(program);
    // An agent has a conversation, whatever its terminal shows.
    let coded = app.as_ref().filter(|app| {
        app.interface.is_some() && (app.program.agent || shows(program, full_screen))
    });
    if let Some(module) = coded.and_then(|app| module::follows(&app.id)) {
        return Some(Front::Plugin(cx.in_front(&module, program, shell, false)));
    }
    from_screen(program, full_screen)
}

/// The module of a program that is read from its screen alone, if a phone can use it.
pub fn from_screen(program: &Program, full_screen: bool) -> Option<Front> {
    shows(program, full_screen).then(|| Front::Screen(Box::new(Screen::of(program))))
}

/// Whether there is something on its screen that a phone can use.
fn shows(program: &Program, full_screen: bool) -> bool {
    full_screen || plugins::shows(program)
}
