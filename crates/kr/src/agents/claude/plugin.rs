// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The plugin that brings our hooks into Claude Code. `CLAUDE_CODE_PLUGIN_DIRS` in a session's
//! environment names its folder, so the person's settings stay as they are.

use crate::paths;
use serde_json::{Value, json};
use std::fs;
use std::io;
use std::path::Path;

const EVENTS: [&str; 13] = [
    "SessionStart",
    "SessionEnd",
    "UserPromptSubmit",
    "PreToolUse",
    "PostToolUse",
    "PostToolUseFailure",
    "PermissionRequest",
    "Stop",
    "StopFailure",
    "SubagentStop",
    "Interrupt",
    "MessageDisplay",
    "PostModelSwitch",
];
/// Seconds that Claude Code waits for a hook. A permission waits for a person.
const QUICK: u32 = 5;
pub(super) const PERSON: u32 = 86_400;

/// Writes the plugin, if it isn't there as it should be.
pub fn prepare() -> io::Result<()> {
    let folder = paths::root().join("claude-plugin");
    let manifest = json!({
        "name": "kalareach",
        "version": env!("CARGO_PKG_VERSION"),
        "description": "Shows Claude Code on your phone.",
    });
    let kr = paths::this_kr();
    let hooks: serde_json::Map<String, Value> = EVENTS
        .iter()
        .map(|&event| {
            let timeout = if event == "PermissionRequest" { PERSON } else { QUICK };
            let hook = json!({
                "type": "command",
                "command": kr,
                "args": ["hook", "claude"],
                "timeout": timeout,
            });
            (event.to_owned(), json!([{ "hooks": [hook] }]))
        })
        .collect();
    write(&folder.join(".claude-plugin").join("plugin.json"), &manifest)?;
    write(&folder.join("hooks").join("hooks.json"), &json!({ "hooks": hooks }))
}

/// All of the file or none of it, also when two write it at once.
fn write(path: &Path, value: &Value) -> io::Result<()> {
    let new = serde_json::to_vec_pretty(value)?;
    if fs::read(path).is_ok_and(|old| old == new) {
        return Ok(());
    }
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder)?;
    }
    let beside = path.with_extension(format!("{}.new", std::process::id()));
    fs::write(&beside, new)?;
    fs::rename(&beside, path)
}
