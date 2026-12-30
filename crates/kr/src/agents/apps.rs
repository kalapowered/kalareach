// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The programs that KalaReach has a button for: those with a plugin that are installed.

mod find;

pub use find::{command, follow, look_again, program, seen, usual_folders};

use crate::paths;
use crate::plugins::{self, Plugin};
use crate::shells::Shell;
use crate::system::Program;
use std::sync::Arc;

/// The line that starts a program, by id: what its plugin's `start` says, with `value` as what the
/// person chose or wrote, written for the shell that reads the line.
pub fn start_line(id: &str, value: &str, shell: &Shell) -> Option<String> {
    let app = plugins::with_id(id)?;
    let mut value: String = value.chars().filter(|c| !c.is_control()).collect();
    // A choice is part of the line as the plugin wrote it, such as `compose up`.
    if app.start.ask.is_some() && !value.is_empty() {
        value = shell.quote(&value)?;
    }
    let command = shell.to_run(&to_type(&app)?)?;
    let line = app.start.line.replace("{command}", &command).replace("{value}", &value);
    Some(line.trim_end().to_owned())
}

/// The program to type: a name, or a path that the shell still needs quoted.
fn to_type(app: &Plugin) -> Option<String> {
    // An agent that our shim stands in front of goes through it: by its name where the shell has
    // our lines, and else by the shim's own path.
    if let Some(name) =
        plugins::stand_ins().into_iter().find(|it| app.program.commands.contains(it))
    {
        // Windows puts them first in every session, whatever its shell.
        if cfg!(windows) || Shell::login().joins() {
            return Some(name);
        }
        let shim = paths::root().join("shims").join(name);
        if shim.exists() {
            return Some(shim.to_string_lossy().into_owned());
        }
    }
    // A shell's own file names none: nothing starts it.
    command(&app.id).or_else(|| app.program.commands.first().cloned())
}

/// Which of them this is. A runtime that runs a script is named after the script, so `python3`
/// is only Python when it waits for what the person types.
pub fn known(program: &Program) -> Option<Arc<Plugin>> {
    // `claude -p`, `node -e` and the like print and leave. Nobody talks to them.
    plugins::for_command(&program.name).filter(|_| plugins::stays(program))
}
