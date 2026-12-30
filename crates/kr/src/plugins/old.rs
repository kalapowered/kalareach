// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Version 1 of a plugin file. People have written some for themselves, so it stays readable.

use kr_plugin_api::manifest::{Button, Manifest, Program, ScreenRules, StartButton};
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
pub struct Old {
    version: u32,
    name: String,
    commands: Vec<String>,
    icon: Option<String>,
    agent: Option<bool>,
    stays: Option<bool>,
    start: Option<String>,
    ask: Option<String>,
    pick: Option<Vec<String>>,
    submit: Option<Submit>,
    cursor: Option<bool>,
    quit: Option<String>,
    order: Option<u32>,
    #[serde(default, rename = "button")]
    buttons: Vec<Button>,
}

#[derive(PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Submit {
    Line,
    Text,
}

impl From<Old> for Manifest {
    fn from(old: Old) -> Manifest {
        let start = StartButton::default();
        Manifest {
            version: old.version,
            interface: None,
            name: old.name,
            icon: old.icon.unwrap_or_else(|| "start".to_owned()),
            order: old.order.unwrap_or(100),
            program: Program {
                commands: old.commands,
                agent: old.agent.unwrap_or(false),
                stays: old.stays.unwrap_or(true),
                ..Program::default()
            },
            shell: None,
            start: StartButton {
                line: old.start.unwrap_or(start.line),
                ask: old.ask,
                pick: old.pick,
                ..StartButton::default()
            },
            screen: ScreenRules {
                text: old.submit == Some(Submit::Text),
                // Its files say nothing of it, and an editor has a button that saves.
                edits: old.buttons.iter().any(|button| button.id == "save"),
                cursor: old.cursor.unwrap_or(true),
                quit: old.quit,
                ..ScreenRules::default()
            },
            buttons: old.buttons,
            hooks: None,
            session: Default::default(),
            files: Vec::new(),
            stand_in: None,
            allow: Default::default(),
        }
    }
}
