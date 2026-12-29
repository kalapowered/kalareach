// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The buttons while Codex is in front.

use super::sandbox::{self, Missing};
use crate::agents::{button, fill, numbered};
use kr_wire::{Does, PaletteCommand, PickChoice};
use serde_json::{Value, json};

/// What there is to pick from, as the server listed it.
#[derive(Default)]
pub struct Catalog {
    pub models: Vec<Value>,
    pub skills: Vec<Value>,
    pub threads: Vec<Value>,
}

/// The permission presets of Codex's own `/permissions`: id, name, approval policy, profile.
/// The choices of Codex's own menu, by its names: id, name, approval policy, profile, and who
/// says yes and no.
const PERMISSIONS: [(&str, &str, &str, &str, &str); 4] = [
    ("read-only", "Read Only", "on-request", ":read-only", "user"),
    ("default", "Ask for approval", "on-request", ":workspace", "user"),
    ("auto-review", "Approve for me", "on-request", ":workspace", "auto_review"),
    ("full", "Full Access", "never", ":danger-full-access", "user"),
];

/// What the buttons go by, apart from the conversation.
#[derive(Clone, Copy, Default)]
pub struct Of {
    pub working: bool,
    /// Commands of a turn that is over still run.
    pub left_running: bool,
    /// Set while Codex's sandbox on Windows isn't set up.
    pub sandbox: Option<Missing>,
    /// `kr codex` can be told to end it.
    pub quits: bool,
}

pub fn commands(
    catalog: &Catalog,
    settings: &Value,
    thread: &str,
    now: u64,
    of: Of,
) -> Vec<PaletteCommand> {
    let Of { working, left_running, sandbox, quits } = of;
    let mut commands = Vec::new();
    if working {
        commands.push(button("codex/stop", "Stop", "Esc", "stop"));
    } else {
        if left_running {
            let stop = button("codex/stop-background", "Stop background commands", "/stop", "stop");
            commands.push(stop);
        }
        if let Some(missing) = sandbox {
            // The choice says what it grants, before it is taken.
            let set_up = PickChoice {
                id: sandbox::SET_UP.into(),
                name: "Set up".into(),
                detail: sandbox::explanation(missing),
            };
            let button = button("codex/sandbox", "Set up sandbox", "", "shield");
            commands.push(picker(button, vec![set_up], None));
        }
        commands.push(button("codex/new", "New conversation", "/new", "new"));
        let threads: Vec<PickChoice> = catalog
            .threads
            .iter()
            .filter(|listed| listed["id"] != thread)
            .filter_map(|listed| conversation(listed, now))
            .collect();
        if !threads.is_empty() {
            let resume = button("codex/resume", "Resume", "/resume", "history");
            commands.push(picker(resume, threads, None));
        }
    }
    let model = settings["model"].as_str();
    let models: Vec<PickChoice> = catalog
        .models
        .iter()
        .filter(|listed| listed["hidden"] != true)
        .filter_map(|listed| {
            let id = listed["model"].as_str()?;
            let name = listed["displayName"].as_str().unwrap_or(id);
            let detail = listed["description"].as_str().unwrap_or_default();
            Some(choice(id, name, detail))
        })
        .collect();
    if !models.is_empty() {
        commands.push(picker(button("codex/model", "Model", "/model", "model"), models, model));
    }
    let efforts: Vec<PickChoice> = catalog
        .models
        .iter()
        .find(|listed| listed["model"].as_str() == model)
        .and_then(|listed| listed["supportedReasoningEfforts"].as_array())
        .into_iter()
        .flatten()
        .filter_map(|effort| {
            let id = effort["reasoningEffort"].as_str()?;
            let detail = effort["description"].as_str().unwrap_or_default();
            Some(choice(id, &capital(id), detail))
        })
        .collect();
    if !efforts.is_empty() {
        let effort = settings["effort"].as_str().or_else(|| settings["reasoningEffort"].as_str());
        let button = button("codex/effort", "Effort", "/model", "effort");
        commands.push(picker(button, efforts, effort));
    }
    let permissions = PERMISSIONS.iter().map(|(id, name, ..)| choice(id, name, "")).collect();
    let allowed = button("codex/permissions", "Permissions", "/permissions", "permissions");
    commands.push(picker(allowed, permissions, permission(settings)));
    let modes = vec![choice("default", "Default", ""), choice("plan", "Plan", "")];
    let mode = settings["collaborationMode"]["mode"].as_str().unwrap_or("default");
    commands.push(picker(button("codex/plan", "Plan mode", "/plan", "plan"), modes, Some(mode)));
    if !working {
        commands.push(button("codex/compact", "Summarise", "/compact", "compact"));
        commands.push(button("codex/review", "Review changes", "/review", "review"));
        commands.push(button("codex/init", "Set up AGENTS.md", "/init", "file"));
        for skill in &catalog.skills {
            if let Some(name) = skill["name"].as_str() {
                let id = format!("codex/skill/{name}");
                let hint = format!("${name}");
                commands.push(fill(&id, name, &hint, "skill", "What should it do?"));
            }
        }
    }
    // Last in the row, also while Codex works, as `/quit` is at the desk.
    if quits {
        commands.push(button("codex/quit", "Quit", "/quit", "exit"));
    }
    numbered(commands)
}

/// A button that shows choices, with the one that holds now.
fn picker(button: PaletteCommand, choices: Vec<PickChoice>, now: Option<&str>) -> PaletteCommand {
    PaletteCommand { does: Does::Pick { choices, now: now.map(str::to_owned) }, ..button }
}

fn choice(id: &str, name: &str, detail: &str) -> PickChoice {
    PickChoice { id: id.into(), name: name.into(), detail: detail.into() }
}

fn capital(word: &str) -> String {
    let mut letters = word.chars();
    letters.next().map_or_else(String::new, |first| first.to_uppercase().chain(letters).collect())
}

/// An earlier conversation as a choice: its name or first words, and how long ago.
fn conversation(listed: &Value, now: u64) -> Option<PickChoice> {
    let id = listed["id"].as_str()?;
    let name = listed["name"].as_str().or_else(|| listed["preview"].as_str())?;
    let name: String = name.lines().next()?.chars().take(80).collect();
    let ago = (now / 1000).saturating_sub(listed["updatedAt"].as_u64()?);
    let ago = match ago {
        0..60 => "just now".to_owned(),
        60..3600 => format!("{} min ago", ago / 60),
        3600..86400 => format!("{} h ago", ago / 3600),
        _ => format!("{} days ago", ago / 86400),
    };
    Some(choice(id, &name, &ago))
}

/// Which preset the settings are, if one of them.
fn permission(settings: &Value) -> Option<&'static str> {
    let policy = settings["approvalPolicy"].as_str()?;
    let sandbox = settings["sandboxPolicy"]["type"]
        .as_str()
        .or_else(|| settings["sandbox"]["type"].as_str())?;
    let profile = match sandbox {
        "readOnly" => ":read-only",
        "workspaceWrite" => ":workspace",
        "dangerFullAccess" => ":danger-full-access",
        _ => return None,
    };
    // As Codex's menu has it, who reviews tells two choices apart only in the workspace.
    let reviewer = match settings["approvalsReviewer"].as_str() {
        Some(by) if by != "user" && profile == ":workspace" => "auto_review",
        _ => "user",
    };
    let found = PERMISSIONS
        .iter()
        .find(|(.., asks, can, by)| *asks == policy && *can == profile && *by == reviewer);
    found.map(|(id, ..)| *id)
}

/// The settings to send for a button that changes one.
pub fn change(command: &str, value: &str, settings: &Value) -> Option<Value> {
    Some(match command {
        "model" => json!({ "model": value }),
        "effort" => json!({ "effort": value }),
        "permissions" => {
            let (.., policy, profile, by) = PERMISSIONS.iter().find(|(id, ..)| *id == value)?;
            json!({ "approvalPolicy": policy, "permissions": profile, "approvalsReviewer": by })
        }
        "plan" => {
            let effort =
                settings["effort"].as_str().or_else(|| settings["reasoningEffort"].as_str());
            let chosen = json!({
                "model": settings["model"].as_str()?,
                "reasoning_effort": effort,
                "developer_instructions": null,
            });
            json!({ "collaborationMode": { "mode": value, "settings": chosen } })
        }
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shows_what_fits_the_moment() {
        let catalog = Catalog {
            models: vec![
                json!({ "model": "m", "supportedReasoningEfforts": [{ "reasoningEffort": "low" }] }),
            ],
            skills: vec![json!({ "name": "release" })],
            threads: vec![json!({ "id": "t", "preview": "Fix it", "updatedAt": 0 })],
        };
        let settings = json!({ "model": "m", "approvalPolicy": "never", "sandbox": { "type": "dangerFullAccess" } });
        let ids = |working| {
            let of = Of { working, quits: true, ..Of::default() };
            let all = commands(&catalog, &settings, "other", 7_200_000, of);
            all.into_iter().map(|command| command.id).collect::<Vec<_>>()
        };
        let waiting = [
            "new",
            "resume",
            "model",
            "effort",
            "permissions",
            "plan",
            "compact",
            "review",
            "init",
            "skill/release",
            "quit",
        ];
        assert_eq!(ids(false), waiting.map(|name| format!("codex/{name}")));
        let of = Of { left_running: true, ..Of::default() };
        let left = commands(&catalog, &settings, "other", 7_200_000, of);
        assert_eq!(left[0].id, "codex/stop-background");
        let working = ["stop", "model", "effort", "permissions", "plan", "quit"];
        assert_eq!(ids(true), working.map(|name| format!("codex/{name}")));
        assert_eq!(permission(&settings), Some("full"));
        let held = |sandbox: &str, by: &str| {
            let sandbox = json!({ "type": sandbox });
            permission(
                &json!({ "approvalPolicy": "on-request", "sandbox": sandbox, "approvalsReviewer": by }),
            )
        };
        assert_eq!(held("workspaceWrite", "user"), Some("default"));
        assert_eq!(held("workspaceWrite", "auto_review"), Some("auto-review"));
        assert_eq!(held("readOnly", "auto_review"), Some("read-only"));
    }
}
