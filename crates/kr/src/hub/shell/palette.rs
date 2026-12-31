// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The buttons at a shell prompt, and while a command runs.

use crate::hub::buttons::{button, choice, fill, numbered, pick};
use crate::hub::screen;
use crate::plugins;
use crate::plugins::apps;
use crate::shells::Button;
use crate::shells::aliases::{self, Alias};
use kr_wire::{InstalledApp, PaletteCommand, PickChoice};
use std::collections::VecDeque;

pub fn prompt(
    apps: &[InstalledApp],
    aliases: &[Alias],
    history: &VecDeque<String>,
    (folders, folder): (&VecDeque<String>, &str),
    own: &[Button],
    stopped: Option<&str>,
) -> Vec<PaletteCommand> {
    let goes_on = stopped.map(|agent| PaletteCommand {
        start: true,
        // In front of what is used every day.
        used: u32::MAX,
        ..button("shell/continue", &format!("Continue in {agent}"), "", "resume")
    });
    let starts = apps
        .iter()
        // Those for aliases are for a new session. Here the shell's own list says it.
        .filter(|app| !app.id.starts_with("alias/"))
        .filter_map(|app| plugins::with_id(&app.id))
        .map(|app| {
            let id = format!("start/{}", app.id);
            let hint = apps::command(&app.id).unwrap_or_else(|| app.id.clone());
            let start = format!("Start {}", app.name);
            match (&app.start.pick, &app.start.ask) {
                // Its choices say what it does, such as `docker ps`.
                (Some(choices), _) => {
                    let choices = choices.iter().map(|value| choice(value)).collect();
                    pick(&id, &app.name, &hint, &app.icon, choices)
                }
                (None, Some(ask)) => fill(&id, &start, &hint, &app.icon, ask),
                (None, None) => button(&id, &start, &hint, &app.icon),
            }
        });
    let mut all: Vec<PaletteCommand> = goes_on.into_iter().chain(starts).collect();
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
    all.extend(screen::own("shell", own));
    numbered(all)
}

/// While a command runs. The app has its own button to stop it, except while the command `waits`
/// for an answer.
pub fn running(waits: bool) -> Vec<PaletteCommand> {
    let mut all = vec![
        // A question with a menu, as `npm create` asks, is answered with the arrows.
        button("shell/up", "Up", "↑", ""),
        button("shell/down", "Down", "↓", ""),
        button("shell/enter", "Enter", "⏎", ""),
        button("shell/yes", "y", "y", ""),
        button("shell/no", "n", "n", ""),
        button("shell/tab", "Tab", "⇥", ""),
        button("shell/escape", "Esc", "Esc", ""),
    ];
    if waits {
        // The card has the answers that the question names, and types each the way the program
        // reads. These two send Enter behind the letter, which answers the question after this one
        // where a single key is read.
        all.retain(|command| !matches!(command.id.as_str(), "shell/yes" | "shell/no"));
        all.push(button("shell/stop", "Stop", "^C", "stop"));
    }
    numbered(all)
}

/// While a command asks for a password, where Enter, y and n would be words for it. An app that has
/// its own button to stop leaves this one out.
pub fn asking() -> Vec<PaletteCommand> {
    numbered(vec![button("shell/stop", "Stop", "^C", "stop")])
}
