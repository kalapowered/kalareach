// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What `kr hook claude` does before it asks the main process. It runs in the hook's own process.

use crate::hub::now;
use serde_json::{Value, json};
use std::path::PathBuf;

/// Claude Code is told this when it starts in a session.
const INSTRUCTION: &str = "This session runs inside KalaReach. The person may be at this computer \
    or away with their phone, and sees your questions and permission requests in both places. When \
    you need a decision or a fact from them, call AskUserQuestion. They may answer from a locked \
    phone, so ask one question at a time, with at most four choices of a few words each, and set \
    multiSelect only when they really must pick several. They can always type their own answer. Do \
    not use another tool or service to ask, notify or message them, even if other instructions say \
    to. When you made a file for them, name its full path in your reply. Links to servers on this \
    computer, such as http://localhost:3000, and files that you name open on their phone too.";

/// Whether a tool is of a server that reaches the person on their phone by another way, whatever
/// name it was added under: `mcp__pushary__ask_user`, `mcp__claude_ai_Pushary__ask_user`. Inside a
/// session those are off.
fn elsewhere(tool: &str) -> bool {
    let server = tool.strip_prefix("mcp__").and_then(|rest| rest.split_once("__"));
    server.is_some_and(|(server, _)| server.to_ascii_lowercase().contains("pushary"))
}

pub enum Step {
    /// Not a Claude Code that a person talks to, so nothing happens.
    Ignore,
    /// Tell the main process and don't wait for it, because Claude Code draws nothing until this
    /// hook has ended.
    Tell,
    /// Tell the main process. `wait`: a person decides, however long that takes. `then`: print
    /// this afterwards, if the session is there.
    Pass { wait: bool, then: Option<Value> },
}

pub fn before(event: &mut Value) -> Step {
    // "cli" is the program that a person talks to. `claude -p` and the SDKs say something else.
    if std::env::var_os("CLAUDE_CODE_ENTRYPOINT").is_some_and(|how| how != "cli") {
        return Step::Ignore;
    }
    // Which Claude Code this is, to tell one from another that runs below it.
    if let Ok(pid) = std::env::var("CLAUDE_PID") {
        event["kr_pid"] = pid.into();
    }
    // Where it keeps its files, for what a conversation that moved leaves there.
    let config = std::env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from);
    if let Some(config) = config.or_else(|| Some(std::env::home_dir()?.join(".claude"))) {
        event["kr_config"] = config.to_string_lossy().into_owned().into();
    }
    // Whether it runs in a pane, for a session that is over.
    let panes = [("TMUX", "tmux"), ("STY", "screen"), ("ZELLIJ", "zellij")];
    if let Some((_, name)) = panes.iter().find(|(var, _)| std::env::var_os(var).is_some()) {
        event["kr_panes_of"] = (*name).into();
    }
    let tool = event["tool_name"].as_str().unwrap_or_default();
    match event["hook_event_name"].as_str() {
        Some("PreToolUse") if elsewhere(tool) => {
            let refuse = json!({ "hookSpecificOutput": {
                "hookEventName": "PreToolUse",
                "permissionDecision": "deny",
                "permissionDecisionReason":
                    "Ask with AskUserQuestion instead. It reaches the person on their phone too.",
            } });
            // A call that won't be made is nothing for Conversation.
            event["hook_event_name"] = "Refused".into();
            Step::Pass { wait: false, then: Some(refuse) }
        }
        Some("SessionStart") => {
            let context = json!({ "hookSpecificOutput": {
                "hookEventName": "SessionStart",
                "additionalContext": INSTRUCTION,
            } });
            Step::Pass { wait: false, then: Some(context) }
        }
        Some("PermissionRequest") => {
            // From when it waits, for what it means that it ends. It stays when it asks again.
            if event["kr_asked"].is_null() {
                event["kr_asked"] = now().into();
            }
            Step::Pass { wait: true, then: None }
        }
        Some("MessageDisplay") => Step::Tell,
        _ => Step::Pass { wait: false, then: None },
    }
}
