// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! One module per program that KalaReach knows. A session's task ([`crate::hub`]) owns the module
//! for the program in front, gives it a [`Cx`], and calls it when something happens.
//!
//! - `shell`: commands and output, from the marks that our shell lines print.
//! - `screen`: any full-screen program, and nano with its own palette.
//! - `claude`, `codex`: agents, through their own hooks or API.
//! - `apps`: the programs that can be started, and which of them are installed.
//! - `aliases`: the shortcuts that the person's own shell knows.
//!
//! Agents are built in, with no plugin format: all modules have the functions of [`Front`], and
//! that is the whole framework.

pub mod aliases;
pub mod apps;
pub mod claude;
pub mod codex;
mod looks;
pub mod made;
pub mod opencode;
mod runs;
pub mod screen;
mod shell;
pub(crate) mod terminal_card;
mod typing;
pub mod which;

pub use claude::Claude;
pub use codex::Codex;
pub use opencode::OpenCode;
pub use screen::Screen;
pub use shell::links::look as look_for_web_apps;
pub use shell::{Reader, SHELL_LINES, STUCK, Shell, Told, UNRUN};
pub use typing::{
    NAME_THE_FILE, mention, plain, quoter, to_run, type_in, type_to, typed, unnamed, unread,
    with_files,
};

use crate::hub::{Cx, Done, Hook, InFront};
use crate::plugins::module;
use crate::system::{self, Program};
use crate::term::{Marked, View};
use kr_wire::{Does, Failure, Got, PaletteCommand, PickChoice, Spot, When, Why};
use tokio::time::Instant;

/// The module for the program in front of one session.
///
/// Every function returns quickly. Anything that takes time runs in a task of the module's own,
/// with a clone of the [`Cx`].
pub enum Front {
    /// Boxed, because it keeps far more than the others.
    Shell(Box<Shell>),
    Screen(Box<Screen>),
    Claude(Claude),
    Codex(Codex),
    OpenCode(OpenCode),
    /// A program that a plugin's module follows. The others above are to become such ones too.
    Plugin(InFront),
}

/// An agent that draws the whole screen scrolls its own text by the wheel, and only where the text
/// is: its first and last rows stand still. One without the mouse gets nothing, as an arrow key would
/// bring an old message back into its box.
pub async fn wheel(cx: &Cx, view: &View, rows: i32) -> Got {
    if !view.full_screen() || !view.mouse() {
        return not_now();
    }
    let size = view.dimensions();
    let button = if rows < 0 { 64 } else { 65 };
    let step = format!("\x1b[<{button};{};{}M", size.cols / 2 + 1, size.rows / 2 + 1);
    // One is about three rows.
    let count = rows.unsigned_abs().min(200).div_ceil(3) as usize;
    typing::type_in(cx, step.repeat(count).as_bytes()).await
}

macro_rules! each {
    ($front:expr, $module:ident => $do:expr, else $other:expr) => {
        match $front {
            Front::Shell($module) => $do,
            Front::Screen($module) => $do,
            Front::Claude($module) => $do,
            Front::Codex($module) => $do,
            Front::OpenCode($module) => $do,
            Front::Plugin(_) => $other,
        }
    };
}

impl Front {
    /// No module follows what runs here, though it is an agent: the general look at the screen
    /// says when it waits for the person.
    pub fn unfollowed(&self) -> bool {
        matches!(self, Front::Screen(screen) if screen.is_codex() || screen.is_opencode())
    }

    /// Tells the shell whether an agent is in front of it, and whether something is that shows its
    /// own screen, before the output that says.
    pub fn under(&mut self, agent: bool, covered: bool) {
        if let Front::Shell(shell) = self {
            shell.under(agent, covered);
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
    pub fn at_shell(&mut self, inner: Option<&str>) -> bool {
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
    pub async fn say(&mut self, cx: &Cx, text: &str, files: &[String], when: When, done: Done) {
        let got = match self {
            Front::Plugin(plugin) => return plugin.say(cx, text, files, when, done),
            Front::Claude(claude) => return claude.say(text, files, when, done),
            Front::Codex(codex) => return codex.say(text, files, when, done),
            Front::Shell(shell) => return shell.say(cx, text, files, done).await,
            // A Codex that runs without us: its Enter waits for another look at its screen.
            Front::Screen(screen) if screen.is_codex() => {
                return screen.say_to_codex(cx, text, files, done).await;
            }
            Front::Screen(screen) => screen.say(cx, text, files, when).await,
            Front::OpenCode(opencode) => opencode.say(cx, text, files, when).await,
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
        let got = match self {
            Front::Plugin(plugin) => return plugin.run(cx, command, value, done).await,
            Front::Claude(claude) => return claude.run(command, value, done),
            Front::Shell(shell) => return shell.run(cx, command, value, done).await,
            Front::Screen(screen) => return screen.run(cx, command, value, done).await,
            Front::Codex(codex) => return codex.run(cx, command, value, done).await,
            Front::OpenCode(opencode) => opencode.run(cx, command, value).await,
        };
        // Whoever asked may be gone, and that is fine.
        let _ = done.send(got);
    }

    /// Drags the cursor there.
    pub async fn move_cursor(&mut self, cx: &Cx, view: &View, to: Spot) -> Got {
        match self {
            Front::Screen(screen) => screen.move_cursor(cx, view, to).await,
            _ => not_now(),
        }
    }

    /// Not for an agent, which gets [`wheel`].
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

    /// The agent's hook command passed this on and waits.
    pub async fn hook(&mut self, cx: &Cx, hook: Hook) {
        match self {
            Front::Claude(claude) => claude.hook(cx, hook).await,
            _ => claude::hook_behind(cx, hook),
        }
    }

    /// What the module needs to go on after the main process restarts. Kept with the session. What
    /// plugins save is kept by itself.
    pub fn stash(&self) -> Option<Vec<u8>> {
        each!(self, module => module.stash(), else None)
    }

    /// Gets back what `stash` gave, after the main process restarted.
    pub fn restore(&mut self, cx: &Cx, blob: &[u8]) {
        match self {
            Front::Shell(shell) => shell.restore(cx, blob),
            Front::Screen(screen) => screen.restore(cx, blob),
            Front::Claude(claude) => claude.restore(blob),
            Front::Codex(_) => {}
            // It has nothing to get back: the server has it all.
            Front::OpenCode(_) => {}
            Front::Plugin(_) => {}
        }
    }

    /// It is in front now: its palette and its kind of Conversation go out.
    pub fn shown(&mut self, cx: &Cx, view: &View) {
        match self {
            Front::Shell(shell) => shell.shown(cx, view),
            Front::Screen(screen) => screen.shown(cx, view),
            Front::Claude(claude) => claude.shown(view),
            Front::Codex(codex) => codex.shown(view),
            Front::OpenCode(opencode) => opencode.shown(view),
            Front::Plugin(plugin) => plugin.shown(cx, view),
        }
    }

    /// The plugins changed, so what offers their buttons says them again.
    pub fn new_buttons(&mut self, cx: &Cx, view: &View) {
        match self {
            Front::Shell(shell) => shell.shown(cx, view),
            Front::Screen(screen) => screen.new_buttons(cx),
            Front::Plugin(plugin) => plugin.new_buttons(cx),
            Front::Claude(_) | Front::Codex(_) | Front::OpenCode(_) => {}
        }
    }
}

/// The module for a program that has just come in front, or nothing for a command that only prints.
pub fn for_program(cx: &Cx, program: &Program, full_screen: bool, shell: u32) -> Option<Front> {
    let app = apps::known(program);
    if let Some(module) = app.as_ref().and_then(|app| module::with_id(&app.id)) {
        return Some(Front::Plugin(cx.in_front(&module, program, shell)));
    }
    if app.as_ref().is_some_and(|app| app.id == "claude") {
        return Some(Front::Claude(Claude::new(cx, program)));
    }
    if let Some(group) = codex::ours(program) {
        return Some(Front::Codex(Codex::new(cx, group)));
    }
    if let Some(group) = opencode::ours(program) {
        return Some(Front::OpenCode(OpenCode::new(cx, group)));
    }
    from_screen(program, full_screen)
}

/// The module of a program that is read from its screen alone, if a phone can use it.
pub fn from_screen(program: &Program, full_screen: bool) -> Option<Front> {
    let shows = full_screen || plugins::does(Does::Show, program);
    shows.then(|| Front::Screen(Box::new(Screen::new(program.pid, &program.name))))
}

/// There for the person alone, such as a shell on another computer, a plain one as somebody else or
/// in a container, or a list to pick from. Whatever goes on there, it is the person that it listens
/// to, also in a shell that turns nothing on that would say so.
///
/// macOS keeps the arguments of another person's program, such as `sudo`, to itself. Then the
/// `line` that started it says them.
pub fn waits_on_the_person(program: &Program, line: Option<&str>) -> bool {
    if program.args.is_empty() {
        return plugins::does_by_line(Does::Wait, &program.name, line.unwrap_or_default());
    }
    plugins::does(Does::Wait, program)
}

/// A button that runs when it is tapped.
pub fn button(id: &str, name: &str, hint: &str, icon: &str) -> PaletteCommand {
    PaletteCommand {
        id: id.to_owned(),
        name: name.to_owned(),
        hint: hint.to_owned(),
        icon: icon.to_owned(),
        does: Does::Run,
        order: 0,
        used: 0,
        start: false,
    }
}

/// A button that asks for a line of text first.
pub fn fill(id: &str, name: &str, hint: &str, icon: &str, ask: &str) -> PaletteCommand {
    PaletteCommand { does: Does::Fill { hint: ask.to_owned() }, ..button(id, name, hint, icon) }
}

/// One of the choices of such a button.
pub fn choice(value: &str) -> PickChoice {
    PickChoice { id: value.to_owned(), name: value.to_owned(), detail: String::new() }
}

/// A button that shows choices first.
pub fn pick(
    id: &str,
    name: &str,
    hint: &str,
    icon: &str,
    choices: Vec<PickChoice>,
) -> PaletteCommand {
    PaletteCommand { does: Does::Pick { choices, now: None }, ..button(id, name, hint, icon) }
}

/// The buttons in the order they are given.
pub fn numbered(mut all: Vec<PaletteCommand>) -> Vec<PaletteCommand> {
    for (order, command) in (0..).zip(&mut all) {
        command.order = order;
    }
    all
}

pub fn no(why: Why, text: &str) -> Got {
    Got::No { failure: Failure { why, text: text.to_owned() } }
}

pub fn not_now() -> Got {
    no(Why::NotNow, "That doesn't work in this program.")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shell_as_somebody_else_or_somewhere_else_waits_for_the_person() {
        let waits = |line: &str| {
            let args: Vec<String> = line.split(' ').map(str::to_owned).collect();
            let program = Program { pid: 1, name: args[0].clone(), path: "".into(), args };
            waits_on_the_person(&program, None)
        };
        let shells = [
            "sudo -s",
            "sudo -iu root",
            "sudo -u root bash",
            "sudo su -",
            "su bob",
            "docker exec -it web sh",
            "docker run -ti bash",
            "kubectl exec -it web -- bash",
        ];
        for line in shells {
            assert!(waits(line), "{line}");
        }
        let commands = [
            "sudo make",
            "sudo -u root sh deploy.sh",
            "su --command=sleep",
            "su -c id bob",
            "docker exec web find /data -name sh",
            "docker build .",
        ];
        for line in commands {
            assert!(!waits(line), "{line}");
        }
    }
}
