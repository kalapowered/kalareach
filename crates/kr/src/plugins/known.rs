// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What kind of program runs, asked of every process in front at every look. The plugin files say
//! all of it, so nothing here knows a program by name.

use super::args::{Args, hold, holds};
use super::{Plugin, all, for_command};
use crate::system::{Program, own_args, plain_name, program_name};
use kr_plugin_api::manifest::{Role, When};
use std::path::Path;
use std::sync::Arc;

/// What may be asked of a program that runs with these arguments.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Does {
    /// While it runs, the session is this program.
    Stay,
    /// It reads by itself what a person types, so its screen shows.
    Show,
    /// It is there for the person alone, and never at work.
    Wait,
}

/// The program that lives in one of the folders of this path and nowhere else.
pub fn in_package(path: &str) -> Option<Arc<Plugin>> {
    let path = path.replace('\\', "/");
    let has = |one: &&Arc<Plugin>| one.program.packages.iter().any(|part| path.contains(part));
    all().iter().find(has).cloned()
}

/// The command of the program that calls itself this.
pub fn called(name: &str) -> Option<String> {
    let all = all();
    let one = all.iter().find(|one| one.program.called.iter().any(|called| called == name))?;
    one.program.commands.first().cloned()
}

/// A shell, by the name of what runs. A program that took a shell's place with `exec` is none.
pub fn is_shell(name: &str) -> bool {
    let kinds = |one: &Arc<Plugin>| {
        one.shell.as_ref().is_some_and(|shell| shell.kinds.iter().any(|kind| kind.name == name))
    };
    all().iter().any(kinds)
}

/// Shows a page of something and waits for the person to leaf on or leave.
pub fn is_pager(name: &str) -> bool {
    for_command(name).is_some_and(|one| one.program.role == Some(Role::Pager))
}

/// Has the person pick a line from a list, and doesn't filter one by itself.
pub fn is_picker(program: &Program) -> bool {
    for_command(&program.name).is_some_and(|one| one.program.role == Some(Role::Picker))
        && does(Does::Show, program)
}

pub fn does(what: Does, program: &Program) -> bool {
    with_args(what, &program.name, own_args(&program.path, &program.args))
}

/// The same for a program whose arguments the system keeps to itself: `line` started it.
pub fn does_by_line(what: Does, name: &str, line: &str) -> bool {
    let words: Vec<String> = line.split_whitespace().map(str::to_owned).collect();
    words.split_first().is_some_and(|(first, rest)| first == name && with_args(what, name, rest))
}

/// `args` are its own, without its name.
fn with_args(what: Does, name: &str, args: &[String]) -> bool {
    let Some(plugin) = for_command(name) else { return false };
    let program = &plugin.program;
    let args = Args::read(args, program);
    if what != Does::Stay
        && let Some(command) = args.command()
    {
        return led(what, command);
    }
    let stays = || program.stays && !program.leaves.iter().any(|rule| holds(rule, &args));
    let or = |when: &Option<When>, other: bool| when.as_ref().map_or(other, |it| hold(it, &args));
    match what {
        Does::Stay => stays(),
        Does::Show => or(&program.shows, stays()),
        Does::Wait => or(&program.waits, or(&program.shows, stays())),
    }
}

/// The same for a command that another program runs.
fn led(what: Does, command: &[String]) -> bool {
    let path = Path::new(&command[0]);
    let name = program_name(path, command);
    // A shell of the session's own person has our lines, or says nothing. This one is somebody
    // else's, and with nothing to run it is the person that it waits for.
    if what == Does::Wait && is_shell(plain_name(&name)) {
        return command[1..].iter().all(|arg| arg.starts_with('-'));
    }
    with_args(what, &name, own_args(path, command))
}
