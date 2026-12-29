// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The buttons while Claude Code is in front, and what each does.

use super::follow::{Changed, Follow, Msg};
use super::{drive, screen};
use crate::agents::no;
use crate::hub::{Cx, now};
use kr_wire::{Does, Got, PaletteCommand, PickChoice, What, When, Why};
use std::sync::Arc;

/// The person's own commands and skills come after ours.
const OWN: u32 = 20;

impl Follow {
    pub(super) fn palette(&self) {
        if self.connected.is_none() {
            return;
        }
        let stop = button("claude/stop", "Stop", "Esc", Does::Run, 0);
        let commands = if !self.asks.is_empty() {
            vec![stop]
        } else if self.working.is_some() {
            vec![stop, self.mode_picker(1)]
        } else {
            self.resting()
        };
        self.cx.commands(commands);
    }

    fn resting(&self) -> Vec<PaletteCommand> {
        let mut commands = vec![button("claude/new", "New conversation", "/clear", Does::Run, 0)];
        if !self.past.is_empty() {
            let does = Does::Pick { choices: self.past.clone(), now: None };
            commands.push(button("claude/resume", "Resume", "/resume", does, 1));
        }
        let now = self.catalog.models.iter().find(|model| model.full == self.model);
        if !self.catalog.models.is_empty() {
            let choices = self.catalog.models.iter();
            let choices = choices.map(|model| pick(&model.id, &model.name, &model.about)).collect();
            let does = Does::Pick { choices, now: now.map(|model| model.id.clone()) };
            commands.push(button("claude/model", "Model", "/model", does, 2));
        }
        if let Some(model) = now.filter(|model| !model.efforts.is_empty()) {
            let choices = model.efforts.iter().filter_map(|level| {
                let name = effort_name(level)?;
                Some(pick(level, name, ""))
            });
            let known = (!self.effort.is_empty()).then(|| self.effort.clone());
            let does = Does::Pick { choices: choices.collect(), now: known };
            commands.push(button("claude/effort", "Effort", "/effort", does, 3));
        }
        commands.push(self.mode_picker(4));
        commands.push(button("claude/compact", "Summarise", "/compact", Does::Run, 5));
        for (number, own) in self.catalog.commands.iter().enumerate() {
            let does = if own.takes.is_empty() {
                Does::Run
            } else {
                Does::Fill { hint: own.takes.clone() }
            };
            let id = format!("claude/cmd/{}", own.name);
            let hint = format!("/{}", own.name);
            commands.push(button(&id, &own.name, &hint, does, OWN + number as u32));
        }
        commands
    }

    fn mode_picker(&self, order: u32) -> PaletteCommand {
        // "No permissions" is only there in a Claude Code that was started with it.
        let modes = screen::MODES.iter().filter(|(id, ..)| {
            *id != "bypassPermissions" || self.mode == "bypassPermissions" || self.bypass
        });
        let choices = modes.map(|(id, _, name)| pick(id, name, "")).collect();
        let now = (!self.mode.is_empty()).then(|| self.mode.clone());
        button("claude/mode", "Mode", "Shift+Tab", Does::Pick { choices, now }, order)
    }

    pub(super) fn command(&mut self, command: &str, value: Option<&str>) -> Got {
        let value = value.unwrap_or_default();
        // Also for Stop: its key would reach another conversation, or close the list.
        if let Some(why) = self.elsewhere() {
            return no(Why::NotNow, why);
        }
        if command == "claude/stop" {
            let cx = self.cx.clone();
            tokio::spawn(async move { cx.type_in(b"\x1b").await });
            return Got::Done;
        }
        if !self.asks.is_empty() {
            return no(Why::NotNow, "Claude Code waits for your answer first.");
        }
        if command == "claude/mode" {
            return self.change_mode(value);
        }
        if self.working.is_some() {
            return no(Why::NotNow, "Wait until Claude Code is done.");
        }
        let typed = match command {
            "claude/new" => "/clear".to_owned(),
            "claude/compact" => "/compact".to_owned(),
            "claude/resume" if self.past.iter().any(|one| one.id == value) => {
                format!("/resume {value}")
            }
            "claude/model" => return self.change_model(value),
            "claude/effort" => return self.change_effort(value),
            _ => match command.strip_prefix("claude/cmd/") {
                Some(name) if self.catalog.commands.iter().any(|own| own.name == name) => {
                    format!("/{name} {value}").trim_end().to_owned()
                }
                _ => return no(Why::Unsupported, "That button isn't there any more."),
            },
        };
        if let Some(why) = self.held() {
            return no(Why::NotNow, why);
        }
        self.type_message(typed, Vec::new(), When::Queue, None);
        Got::Done
    }

    fn change_mode(&mut self, mode: &str) -> Got {
        if !screen::MODES.iter().any(|(id, ..)| *id == mode) {
            return no(Why::Unsupported, "That mode isn't there.");
        }
        let (screen, mode) = (self.screen.clone(), mode.to_owned());
        self.pick("mode", move |cx, _| async move {
            drive::mode(&cx, &screen, &mode).await?;
            Some(Changed::Mode(mode))
        })
    }

    fn change_model(&mut self, id: &str) -> Got {
        let Some(model) = self.catalog.models.iter().find(|model| model.id == id).cloned() else {
            return no(Why::Unsupported, "That model isn't there.");
        };
        let screen = self.screen.clone();
        self.pick("model", move |cx, draft| async move {
            drive::model(&cx, &screen, &model.name, draft).await?;
            Some(Changed::Model { full: model.full, name: model.name })
        })
    }

    fn change_effort(&mut self, level: &str) -> Got {
        if effort_name(level).is_none() {
            return no(Why::Unsupported, "That effort isn't there.");
        }
        let (screen, level) = (self.screen.clone(), level.to_owned());
        self.pick("effort", move |cx, draft| async move {
            drive::effort(&cx, &screen, &level, draft).await?;
            Some(Changed::Effort(level))
        })
    }

    /// Works a picker of Claude Code away from this task, and says so if it didn't go.
    fn pick<F>(&mut self, what: &'static str, work: impl FnOnce(Cx, bool) -> F) -> Got
    where
        F: Future<Output = Option<Changed>> + Send + 'static,
    {
        let draft = self.draft();
        self.submitted = now();
        let work = work(self.cx.clone(), draft);
        let (cx, me, keyboard) = (self.cx.clone(), self.me.clone(), Arc::clone(&self.keyboard));
        tokio::spawn(async move {
            let _turn = keyboard.lock().await;
            match work.await {
                Some(changed) => {
                    if let Some(me) = me.upgrade() {
                        let _ = me.send(Msg::Changed(changed));
                    }
                }
                None => {
                    let text = format!("The {what} didn't change. Try it in Terminal.");
                    cx.put(format!("set:{}", now()), What::Note { text, bad: true });
                }
            }
        });
        Got::Done
    }

    pub(super) fn changed(&mut self, changed: Changed) {
        match changed {
            Changed::Mode(mode) => self.mode = mode,
            Changed::Model { full, name } => {
                self.model = full;
                self.note(format!("Model: {name}"));
            }
            Changed::Effort(level) => {
                self.note(format!("Effort: {}", effort_name(&level).unwrap_or(&level)));
                self.effort = level;
            }
        }
        self.palette();
    }

    fn note(&self, text: String) {
        self.cx.put(format!("set:{}", now()), What::Note { text, bad: false });
    }
}

fn effort_name(level: &str) -> Option<&'static str> {
    match level {
        "low" => Some("Low"),
        "medium" => Some("Medium"),
        "high" => Some("High"),
        "xhigh" => Some("Very high"),
        "max" => Some("Maximum"),
        _ => None,
    }
}

fn pick(id: &str, name: &str, detail: &str) -> PickChoice {
    PickChoice { id: id.to_owned(), name: name.to_owned(), detail: detail.to_owned() }
}

fn button(id: &str, name: &str, hint: &str, does: Does, order: u32) -> PaletteCommand {
    PaletteCommand {
        id: id.to_owned(),
        name: name.to_owned(),
        hint: hint.to_owned(),
        icon: String::new(),
        does,
        order,
        used: 0,
        start: false,
    }
}
