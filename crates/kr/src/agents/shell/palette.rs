// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The buttons at a shell prompt, and while a command runs.

use crate::agents::aliases::{self, Alias};
use crate::agents::{self, apps, button, pick};
use kr_wire::{InstalledApp, PaletteCommand, PickChoice};
use std::collections::VecDeque;

/// `docker` has no screen of its own, so its button offers what people ask it for most.
const DOCKER: &[&str] =
    &["ps", "ps -a", "images", "compose up", "compose up -d", "compose down", "compose logs -f"];

fn choice(value: &str) -> PickChoice {
    PickChoice { id: value.to_owned(), name: value.to_owned(), detail: String::new() }
}

pub fn prompt(
    apps: &[InstalledApp],
    aliases: &[Alias],
    history: &VecDeque<String>,
    (folders, folder): (&VecDeque<String>, &str),
) -> Vec<PaletteCommand> {
    let mut all: Vec<PaletteCommand> = apps
        .iter()
        // Those for aliases are for a new session. Here the shell's own list says it.
        .filter(|app| !app.id.starts_with("alias/"))
        .map(|app| {
            let id = format!("start/{}", app.id);
            let hint = apps::command(&app.id).unwrap_or_else(|| app.id.clone());
            match app.id.as_str() {
                "docker" => {
                    let choices = DOCKER.iter().map(|command| choice(command)).collect();
                    pick(&id, "Docker", "docker", "", choices)
                }
                _ => button(&id, &format!("Start {}", app.name), &hint, "start"),
            }
        })
        .collect();
    all.extend(aliases::buttons(aliases));
    if !history.is_empty() {
        let choices = history.iter().rev().take(15).map(|line| choice(line)).collect();
        all.push(pick("shell/history", "Past commands", "↑", "resume", choices));
    }
    let others: Vec<PickChoice> =
        folders.iter().rev().filter(|at| *at != folder).take(10).map(|at| choice(at)).collect();
    if !others.is_empty() {
        all.push(pick("shell/folder", "Go to folder", "cd", "folder", others));
    }
    all.push(button("shell/clear", "Clear", "^L", "clear"));
    agents::numbered(all)
}

/// While a command runs: the app has its own button to stop it.
pub fn running() -> Vec<PaletteCommand> {
    agents::numbered(vec![
        button("shell/enter", "Enter", "⏎", ""),
        button("shell/yes", "y", "y", ""),
        button("shell/no", "n", "n", ""),
    ])
}
