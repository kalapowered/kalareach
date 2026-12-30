// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What each Claude Code process writes down about itself, in `sessions/<pid>.json` of its settings
//! folder. It is how the two halves of a conversation that moved into the background are told to
//! belong together. A version that writes it otherwise is left alone.

use serde::Deserialize;
use std::path::Path;

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Process {
    /// The background job that it runs.
    pub job_id: Option<String>,
    /// The background job that its conversation moved into. It stays to show it.
    pub parked_job_id: Option<String>,
    /// What the conversation is called, in the list and on the line above the prompt.
    pub name: Option<String>,
    /// "busy", "waiting", "shell" for a command in the background, or "idle". It is "busy" at rest
    /// too while a subagent works in the background.
    pub status: Option<String>,
    /// The conversation that it is in.
    pub session_id: Option<String>,
}

pub fn of(config: &Path, pid: u32) -> Option<Process> {
    let text = std::fs::read(config.join("sessions").join(format!("{pid}.json"))).ok()?;
    serde_json::from_slice(&text).ok()
}
