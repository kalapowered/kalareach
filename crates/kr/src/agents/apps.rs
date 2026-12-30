// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The programs that KalaReach has a button for: those with a plugin that are installed.

mod find;

pub use find::{command, follow, look_again, program, seen, usual_folders};

use crate::paths;
use crate::plugins::{self, Plugin};
use crate::shell::{self, SHIMS};
use crate::system::Program;
use std::sync::Arc;

/// The line that starts a program, by id: what its plugin's `start` says, with `value` as what the
/// person chose or wrote. `word` makes the program one word for the shell that reads the line, and
/// `quote` does the same for what was written, such as a file name.
pub fn start_line(
    id: &str,
    value: &str,
    word: impl FnOnce(String) -> String,
    quote: fn(&str) -> String,
) -> Option<String> {
    let app = plugins::with_id(id)?;
    let mut value: String = value.chars().filter(|c| !c.is_control()).collect();
    // A choice is part of the line as the plugin wrote it, such as `compose up`.
    if app.ask.is_some() && !value.is_empty() {
        value = quote(&value);
    }
    let line = app.start.replace("{command}", &word(to_type(&app))).replace("{value}", &value);
    Some(line.trim_end().to_owned())
}

/// The program to type: a name, or a path that the shell still needs quoted.
fn to_type(app: &Plugin) -> String {
    // An agent that our shim stands in front of goes through it: by its name where the shell has
    // our lines, and else by the shim's own path.
    if let Some(name) = app.commands.iter().find(|name| SHIMS.contains(&name.as_str())) {
        // Windows puts them first in every session, whatever its shell.
        if cfg!(windows) || shell::login_joins() {
            return name.clone();
        }
        let shim = paths::root().join("shims").join(name);
        if shim.exists() {
            return shim.to_string_lossy().into_owned();
        }
    }
    command(&app.id).unwrap_or_else(|| app.commands[0].clone())
}

/// Which of them this is. A runtime that runs a script is named after the script, so `python3`
/// is only Python when it waits for what the person types.
pub fn known(program: &Program) -> Option<Arc<Plugin>> {
    let app = plugins::for_command(&program.name).filter(|app| app.stays)?;
    // `claude -p`, `codex exec`, `node -e` and the like print and leave. Nobody talks to them.
    let has = |wanted: &[&str]| program.args.iter().any(|arg| wanted.contains(&arg.as_str()));
    let leaves = match app.id.as_str() {
        "claude" => super::claude::prints_only(program),
        "codex" => has(&["exec"]),
        "opencode" => super::opencode::args::is_command(&program.args),
        "python" => has(&["-c"]),
        "node" => has(&["-e", "--eval", "-p", "--print"]),
        _ => false,
    };
    (!leaves).then_some(app)
}
