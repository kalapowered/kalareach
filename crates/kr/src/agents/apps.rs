// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The programs that KalaReach has a button for. A button needs nothing but the program being
//! installed.

mod find;

pub use find::{command, follow, look_again, seen};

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

/// Which of them this is. A runtime that runs a script is named after the script, so `python3`
/// is only Python when it waits for what the person types.
pub fn known(program: &Program) -> Option<&'static Known> {
    let app =
        KNOWN.iter().find(|app| app.stays && app.commands.contains(&program.name.as_str()))?;
    // `claude -p` and the like print and leave. Nobody talks to them.
    (app.id != "claude" || !super::claude::prints_only(program)).then_some(app)
}
