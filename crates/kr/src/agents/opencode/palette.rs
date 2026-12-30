// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The buttons while OpenCode is in front.

use crate::agents::{button, fill, numbered, pick};
use kr_wire::{Does, PaletteCommand, PickChoice};
use serde_json::Value;

/// More than this is no list to pick from on a phone.
const MODELS: usize = 100;

/// What there is to pick from, as the server listed it.
#[derive(Default)]
pub struct Catalog {
    pub models: Vec<Value>,
    pub agents: Vec<Value>,
    pub commands: Vec<Value>,
    pub skills: Vec<Value>,
    pub sessions: Vec<Value>,
}

/// What the palette shows depends on.
pub struct Now<'a> {
    /// The conversation on the screen, once there is one.
    pub session: Option<&'a str>,
    pub agent: &'a str,
    /// Provider and model.
    pub model: Option<&'a (String, String)>,
    pub working: bool,
    /// Milliseconds since 1970.
    pub time: u64,
    /// The `kr opencode` takes a quit.
    pub quits: bool,
}

fn choice(id: &str, name: &str, detail: &str) -> PickChoice {
    PickChoice { id: id.into(), name: name.into(), detail: detail.into() }
}

fn chosen(mut command: PaletteCommand, value: &str) -> PaletteCommand {
    if let Does::Pick { now, .. } = &mut command.does {
        *now = Some(value.to_owned());
    }
    command
}

/// The people's models, with the provider of the one in use first.
fn models(catalog: &Catalog, model: Option<&(String, String)>) -> Vec<PickChoice> {
    let mut models: Vec<&Value> =
        catalog.models.iter().filter(|listed| listed["enabled"] != false).collect();
    let provider = model.map(|(provider, _)| provider.as_str());
    models.sort_by_key(|listed| listed["providerID"].as_str() != provider);
    let choices = models.into_iter().filter_map(|listed| {
        let (provider, id) = (listed["providerID"].as_str()?, listed["id"].as_str()?);
        let name = listed["name"].as_str().unwrap_or(id);
        Some(choice(&format!("{provider}/{id}"), name, provider))
    });
    choices.take(MODELS).collect()
}

/// Build, plan and the person's own agents.
fn agents(catalog: &Catalog) -> Vec<PickChoice> {
    let mine = catalog.agents.iter().filter(|a| a["hidden"] != true && a["mode"] != "subagent");
    mine.filter_map(|listed| {
        let id = listed["id"].as_str()?;
        let mut name = id.to_owned();
        if let Some(first) = name.get_mut(..1) {
            first.make_ascii_uppercase();
        }
        Some(choice(id, &name, ""))
    })
    .collect()
}

/// An earlier conversation as a choice: its title and how long ago.
fn conversation(listed: &Value, time: u64) -> Option<PickChoice> {
    let id = listed["id"].as_str()?;
    let title: String = listed["title"].as_str()?.chars().take(80).collect();
    let ago = time.saturating_sub(listed["time"]["updated"].as_u64()?) / 1000;
    let ago = match ago {
        0..60 => "just now".to_owned(),
        60..3600 => format!("{} min ago", ago / 60),
        3600..86400 => format!("{} h ago", ago / 3600),
        _ => format!("{} days ago", ago / 86400),
    };
    Some(choice(id, &title, &ago))
}

/// While the server is not up yet.
pub fn starting() -> Vec<PaletteCommand> {
    // A button of its own: a tap that arrives just after the start must stop nothing that runs.
    numbered(vec![button("opencode/cancel", "Stop", "Ctrl+C", "stop")])
}

pub fn commands(catalog: &Catalog, now: &Now) -> Vec<PaletteCommand> {
    let mut all = fitting(catalog, now);
    if now.quits {
        all.push(button("opencode/quit", "Quit", "/quit", "exit"));
    }
    numbered(all)
}

/// What there is to do now, but for leaving.
fn fitting(catalog: &Catalog, now: &Now) -> Vec<PaletteCommand> {
    let mut all = Vec::new();
    if now.working {
        all.push(button("opencode/stop", "Stop", "Esc", "stop"));
    } else {
        if now.session.is_some() {
            all.push(button("opencode/new", "New conversation", "/new", "new"));
        }
        let earlier: Vec<PickChoice> = catalog
            .sessions
            .iter()
            .filter(|listed| listed["id"].as_str() != now.session)
            .filter_map(|listed| conversation(listed, now.time))
            .collect();
        if !earlier.is_empty() {
            all.push(pick("opencode/resume", "Resume", "/sessions", "resume", earlier));
        }
    }
    if now.session.is_some() {
        let choices = models(catalog, now.model);
        if !choices.is_empty() {
            let using = now.model.map(|(provider, id)| format!("{provider}/{id}"));
            let command = pick("opencode/model", "Model", "/models", "model", choices);
            all.push(chosen(command, using.as_deref().unwrap_or_default()));
        }
        let choices = agents(catalog);
        if choices.len() > 1 {
            let command = pick("opencode/agent", "Plan or build", "/agents", "plan", choices);
            all.push(chosen(command, now.agent));
        }
    }
    if now.working {
        return all;
    }
    if now.session.is_some() {
        all.push(button("opencode/compact", "Summarise", "/compact", "compact"));
    }
    for command in &catalog.commands {
        let Some(name) = command["name"].as_str() else { continue };
        let id = format!("opencode/command/{name}");
        let hint = format!("/{name}");
        all.push(match name {
            "review" => button(&id, "Review changes", &hint, "review"),
            "init" => button(&id, "Set up AGENTS.md", &hint, "file"),
            "goal" => fill(&id, "Set a goal", &hint, "run", "The goal, or pause, resume or clear"),
            name => fill(&id, &hint, "", "run", command["description"].as_str().unwrap_or(name)),
        });
    }
    for skill in &catalog.skills {
        // OpenCode's own are for the model to reach for, not for a person.
        let built_in = skill["path"].as_str().is_some_and(|path| path.starts_with("/builtin/"));
        if let (false, Some(id), Some(name)) =
            (built_in, skill["id"].as_str(), skill["name"].as_str())
        {
            let id = format!("opencode/skill/{id}");
            all.push(fill(&id, name, "", "run", "What should it do?"));
        }
    }
    all
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn offers_what_fits_the_moment() {
        let catalog = Catalog {
            models: vec![json!({ "providerID": "a", "id": "m", "name": "M", "enabled": true })],
            agents: vec![
                json!({ "id": "build", "mode": "primary" }),
                json!({ "id": "plan", "mode": "primary" }),
                json!({ "id": "title", "mode": "primary", "hidden": true }),
            ],
            commands: ["review", "goal", "ship"].map(|name| json!({ "name": name })).into(),
            skills: vec![json!({ "id": "opencode", "name": "OpenCode", "path": "/builtin/x.md" })],
            sessions: vec![json!({ "id": "ses_2", "title": "Old", "time": { "updated": 0 } })],
        };
        let model = ("a".to_owned(), "m".to_owned());
        let mut now = Now {
            session: Some("ses_1"),
            agent: "plan",
            model: Some(&model),
            working: false,
            time: 1,
            quits: true,
        };
        let ids = |now: &Now| -> Vec<String> {
            commands(&catalog, now).into_iter().map(|command| command.id).collect()
        };
        assert_eq!(
            ids(&now),
            [
                "new",
                "resume",
                "model",
                "agent",
                "compact",
                "command/review",
                "command/goal",
                "command/ship",
                "quit"
            ]
            .map(|id| format!("opencode/{id}"))
        );
        // What OpenCode comes with has a name in words; a person's own command has theirs.
        let all = commands(&catalog, &now);
        let called: Vec<&str> = all.iter().map(|command| command.name.as_str()).collect();
        for name in ["Review changes", "Set a goal", "/ship"] {
            assert!(called.contains(&name), "{name}");
        }
        now.working = true;
        assert_eq!(
            ids(&now),
            ["stop", "model", "agent", "quit"].map(|id| format!("opencode/{id}"))
        );
    }
}
