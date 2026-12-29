// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The programs that KalaReach has a button for. A button needs nothing but the program being
//! installed.

mod find;

pub use find::{command, follow, look_again, program, seen, usual_folders};

use crate::paths;
use crate::shell::{self, SHIMS};
use crate::system::Program;

/// A program that we know.
pub struct Known {
    pub id: &'static str,
    pub name: &'static str,
    /// The commands it can be installed as.
    pub commands: &'static [&'static str],
    /// A coding agent, so it comes first.
    pub agent: bool,
    /// While it runs, the session is this program. `docker` only runs commands.
    pub stays: bool,
}

const fn agent(id: &'static str, name: &'static str, commands: &'static [&'static str]) -> Known {
    Known { id, name, commands, agent: true, stays: true }
}

const fn tool(id: &'static str, name: &'static str, commands: &'static [&'static str]) -> Known {
    Known { id, name, commands, agent: false, stays: true }
}

/// In the order of the buttons.
pub const KNOWN: &[Known] = &[
    agent("claude", "Claude Code", &["claude"]),
    agent("codex", "Codex", &["codex"]),
    agent("opencode", "OpenCode", &["opencode"]),
    agent("amp", "Amp", &["amp"]),
    agent("qwen", "Qwen Code", &["qwen"]),
    agent("kimi", "Kimi", &["kimi"]),
    agent("gemini", "Gemini CLI", &["gemini"]),
    agent("copilot", "Copilot CLI", &["copilot"]),
    agent("cursor", "Cursor Agent", &["cursor-agent"]),
    agent("aider", "Aider", &["aider"]),
    agent("goose", "Goose", &["goose"]),
    tool("nano", "nano", &["nano"]),
    tool("vim", "Vim", &["vim"]),
    tool("neovim", "Neovim", &["nvim"]),
    tool("micro", "micro", &["micro"]),
    tool("helix", "Helix", &["hx", "helix"]),
    tool("emacs", "Emacs", &["emacs"]),
    Known { id: "docker", name: "Docker", commands: &["docker"], agent: false, stays: false },
    tool("lazygit", "lazygit", &["lazygit"]),
    tool("lazydocker", "lazydocker", &["lazydocker"]),
    tool("htop", "htop", &["htop"]),
    tool("btop", "btop", &["btop"]),
    tool("k9s", "k9s", &["k9s"]),
    tool("tig", "tig", &["tig"]),
    tool("ncdu", "ncdu", &["ncdu"]),
    tool("mc", "Midnight Commander", &["mc"]),
    tool("python", "Python", &["python3", "python"]),
    tool("node", "Node.js", &["node"]),
    tool("psql", "psql", &["psql"]),
    tool("sqlite", "SQLite", &["sqlite3"]),
];

/// The program to type to start one, by id: a name, or a path that the shell still needs quoted.
pub fn to_start(id: &str) -> Option<String> {
    let app = KNOWN.iter().find(|app| app.id == id)?;
    // An agent that our shim stands in front of goes through it: by its name where the shell has
    // our lines, and else by the shim's own path.
    if let Some(name) = app.commands.iter().find(|name| SHIMS.contains(name)) {
        // Windows puts them first in every session, whatever its shell.
        if cfg!(windows) || shell::login_joins() {
            return Some((*name).to_owned());
        }
        let shim = paths::root().join("shims").join(name);
        if shim.exists() {
            return Some(shim.to_string_lossy().into_owned());
        }
    }
    Some(command(id).unwrap_or_else(|| app.commands[0].to_owned()))
}

/// Which of them this is. A runtime that runs a script is named after the script, so `python3`
/// is only Python when it waits for what the person types.
pub fn known(program: &Program) -> Option<&'static Known> {
    let app =
        KNOWN.iter().find(|app| app.stays && app.commands.contains(&program.name.as_str()))?;
    // `claude -p`, `codex exec`, `node -e` and the like print and leave. Nobody talks to them.
    let has = |wanted: &[&str]| program.args.iter().any(|arg| wanted.contains(&arg.as_str()));
    let leaves = match app.id {
        "claude" => super::claude::prints_only(program),
        "codex" => has(&["exec"]),
        "python" => has(&["-c"]),
        "node" => has(&["-e", "--eval", "-p", "--print"]),
        _ => false,
    };
    (!leaves).then_some(app)
}
