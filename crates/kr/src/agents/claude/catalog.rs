// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Which models and commands this Claude Code has: what it answers a program that drives it, with
//! no call to a model. The person's own commands and skills are in it.

use crate::really::away;
use crate::system::Program;
use serde_json::{Value, json};
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::time::timeout;

#[derive(Clone, Default, Debug)]
pub struct Model {
    /// What the picker is called in `initialize`: "haiku".
    pub id: String,
    /// What the picker shows: "Haiku 5.5".
    pub name: String,
    /// What the hooks call it: "claude-haiku-5-5".
    pub full: String,
    pub about: String,
    pub efforts: Vec<String>,
}

#[derive(Clone, Default, Debug)]
pub struct Own {
    pub name: String,
    /// What it takes after its name, if anything.
    pub takes: String,
    /// A skill or a plugin's, not a command that the person wrote.
    pub skill: bool,
}

#[derive(Clone, Default, Debug)]
pub struct Catalog {
    pub models: Vec<Model>,
    /// The commands and skills that aren't part of Claude Code itself.
    pub commands: Vec<Own>,
}

/// `config` is Claude Code's own folder, where the person's commands for every project are.
pub async fn fetch(program: Program, folder: &Path, config: &Path) -> Option<Catalog> {
    let mut command = Command::new(&program.path);
    // Installed with npm, it is a script that node runs.
    let runtime = program.path.file_stem().is_some_and(|name| name == "node" || name == "bun");
    if runtime {
        command.arg(program.args.get(1)?);
    }
    command.args(["-p", "--input-format", "stream-json", "--output-format", "stream-json"]);
    command.args(["--verbose", "--strict-mcp-config", "--no-session-persistence"]);
    // Only a list is wanted: nothing of the person's runs for it.
    command.args(["--settings", r#"{"disableAllHooks":true}"#]);
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("CLAUDE_CODE") || name == "CLAUDECODE" {
            command.env_remove(name);
        }
    }
    command.current_dir(folder).stdin(Stdio::piped()).stdout(Stdio::piped());
    command.stderr(Stdio::null()).kill_on_drop(true);
    let ask = async {
        let mut child = command.spawn().ok()?;
        let request = json!({
            "type": "control_request",
            "request_id": "1",
            "request": { "subtype": "initialize" },
        });
        let mut stdin = child.stdin.take()?;
        stdin.write_all(format!("{request}\n").as_bytes()).await.ok()?;
        let mut lines = BufReader::new(child.stdout.take()?).lines();
        while let Some(line) = lines.next_line().await.ok()? {
            let record: Value = serde_json::from_str(&line).unwrap_or_default();
            if record["type"] == "control_response" {
                return Some(read(&record["response"]["response"]));
            }
        }
        None
    };
    let mut catalog: Catalog = timeout(Duration::from_secs(20), ask).await.ok()??;
    for own in &mut catalog.commands {
        own.skill = !written(&own.name, folder, config);
    }
    Some(catalog)
}

/// Whether this is a command that somebody wrote: it is a file in a `commands` folder. Claude
/// Code's list doesn't say which of them are skills. A project names its own, and so may name one
/// as if it were on another computer.
fn written(name: &str, folder: &Path, config: &Path) -> bool {
    let file = format!("{}.md", name.replace(':', "/"));
    let places = folder.ancestors().map(|above| above.join(".claude")).chain([config.into()]);
    places.map(|place| place.join("commands").join(&file)).any(|at| !away(&at) && at.is_file())
}

/// Takes the lists out of the answer. The rest of it is about the account, and stays there.
fn read(reply: &Value) -> Catalog {
    let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
    let list = |value: &Value| value.as_array().cloned().unwrap_or_default();
    let models = list(&reply["models"])
        .iter()
        // The ones under "More models" aren't rows of the picker, and "default" is one of them.
        .filter(|model| model["overflow"] != true && model["value"] != "default")
        .map(|model| Model {
            id: text(&model["value"]),
            name: text(&model["displayName"]),
            full: text(&model["resolvedModel"]),
            about: text(&model["description"]),
            efforts: list(&model["supportedEffortLevels"]).iter().map(text).collect(),
        })
        .collect();
    let commands = list(&reply["commands"])
        .iter()
        .filter(|command| {
            let source = command["source"].as_str();
            let plugin = source.is_none() && command.get("builtin").is_none();
            plugin || matches!(source, Some("user" | "project"))
        })
        .map(|command| Own {
            name: text(&command["name"]),
            takes: text(&command["argumentHint"]),
            skill: false,
        })
        .filter(|command| !command.name.is_empty())
        .collect();
    Catalog { models, commands }
}
