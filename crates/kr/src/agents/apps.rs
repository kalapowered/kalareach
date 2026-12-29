// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The programs that KalaReach has a button for. A button needs nothing but the program being
//! installed.

use crate::hub::Hub;
use crate::system::Program;
use std::sync::Arc;

/// A program that we know.
pub struct Known {
    pub id: &'static str,
    pub name: &'static str,
    /// The commands it can be installed as.
    pub commands: &'static [&'static str],
    /// A coding agent, so it comes first.
    pub agent: bool,
}

pub const KNOWN: &[Known] = &[
    Known { id: "claude", name: "Claude Code", commands: &["claude"], agent: true },
    Known { id: "codex", name: "Codex", commands: &["codex"], agent: true },
    Known { id: "opencode", name: "OpenCode", commands: &["opencode"], agent: true },
    Known { id: "nano", name: "nano", commands: &["nano"], agent: false },
];

/// Which of them this is.
pub fn known(program: &Program) -> Option<&'static Known> {
    let app = KNOWN.iter().find(|app| app.commands.contains(&program.name.as_str()))?;
    // `claude -p` and the like print and leave. Nobody talks to them.
    (app.id != "claude" || !super::claude::prints_only(program)).then_some(app)
}

/// Looks which of them are installed, and again when that may have changed.
pub async fn follow(_hub: Arc<Hub>) {}

/// A phone has seen that this program is new.
pub fn seen(_hub: &Hub, _app: &str) {}
