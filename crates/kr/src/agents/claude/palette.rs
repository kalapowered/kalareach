// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The buttons while Claude Code is in front, and what each does.

use super::follow::{Changed, Follow, Msg};
use super::{drive, screen};
use crate::agents::no;
use crate::hub::{Cx, Done, now};
use kr_wire::{Does, Got, PaletteCommand, PickChoice, What, When, Why};
use std::sync::Arc;
use tokio::sync::oneshot;

/// The person's own commands and skills come after ours.
const OWN: u32 = 20;

impl Follow {
    pub(super) fn palette(&self) {
        if self.connected.is_none() {
            return;
        }
        let stop = button("claude/stop", "Stop", "Esc", Does::Run, 0);
        let commands = if self.sign_in.is_some() {
            vec![button_back()]
        } else if !self.asks.is_empty() {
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
        commands.push(button("claude/review", "Review changes", "/review", Does::Run, 6));
        commands.push(button("claude/init", "Set up CLAUDE.md", "/init", Does::Run, 7));
        // What they show is read on the phone: one prints it, the other opens it as a card.
        commands.push(button("claude/context", "Context", "/context", Does::Run, 8));
        commands.push(button("claude/usage", "Usage", "/usage", Does::Run, 9));
        for (number, own) in self.catalog.commands.iter().enumerate() {
            let does = if own.takes.is_empty() {
                Does::Run
            } else {
                Does::Fill { hint: own.takes.clone() }
            };
            // The apps list skills in a group of their own.
            let kind = if own.skill { "skill" } else { "cmd" };
            let id = format!("claude/{kind}/{}", own.name);
            let hint = format!("/{}", own.name);
            commands.push(button(&id, &own.name, &hint, does, OWN + number as u32));
        }
        commands
    }

    fn mode_picker(&self, order: u32) -> PaletteCommand {
        // "Never asks" is only there in a Claude Code that was started with it.
        let modes = screen::MODES.iter().filter(|(id, ..)| {
            *id != "bypassPermissions" || self.mode == "bypassPermissions" || self.bypass
        });
        let choices = modes.map(|(id, _, name, about)| pick(id, name, about)).collect();
        let now = (!self.mode.is_empty()).then(|| self.mode.clone());
        let on = screen::MODES.iter().find(|(id, ..)| *id == self.mode);
        let name = on.map_or("Mode".to_owned(), |(_, _, name, _)| format!("Mode: {name}"));
        button("claude/mode", &name, "", Does::Pick { choices, now }, order)
    }

    pub(super) fn command(&mut self, command: &str, value: Option<&str>, done: Done) {
        let value = value.unwrap_or_default();
        let picker = match command {
            "claude/mode" => Some(Self::change_mode as fn(&mut Self, &str, Done)),
            "claude/model" => Some(Self::change_model as fn(&mut Self, &str, Done)),
            "claude/effort" => Some(Self::change_effort as fn(&mut Self, &str, Done)),
            _ => None,
        };
        match (self.may_run(command), picker) {
            (Some(why), _) => {
                let _ = done.send(no(Why::NotNow, why));
            }
            (None, Some(change)) => change(self, value, done),
            (None, None) => self.press_button(command, value, done),
        }
    }

    /// Why no button can be pressed now, if something stands in its way.
    fn may_run(&mut self, command: &str) -> Option<&'static str> {
        // Also for Stop: its key would reach another conversation, or close the list.
        if let Some(why) = self.elsewhere() {
            Some(why)
        } else if command == "claude/stop" {
            None
        } else if self.card.up() || !screen::input(&self.screen.rows()) {
            // The card comes a moment after what it shows, and no key of a button may answer that.
            Some("Claude Code asks in the terminal. Answer that first.")
        } else if !self.asks.is_empty() {
            Some("Claude Code waits for your answer first.")
        } else if self.working.is_some() && command != "claude/mode" {
            Some("Wait until Claude Code is done.")
        } else {
            None
        }
    }

    /// A button that types a command of Claude Code, or its stop key. The phone hears of it once
    /// the keys are in, or why they are not.
    fn press_button(&mut self, command: &str, value: &str, done: Done) {
        if command == "claude/stop" {
            let (cx, screen) = (self.cx.clone(), self.screen.clone());
            tokio::spawn(async move {
                let got = match screen.type_in(&cx, b"\x1b").await {
                    Ok(true) => Got::Done,
                    Ok(false) => no(Why::Gone, "Claude Code isn't in front now."),
                    Err(_) => no(Why::Gone, "This session has ended."),
                };
                let _ = done.send(got);
            });
            return;
        }
        let own = ["claude/cmd/", "claude/skill/"].iter().find_map(|id| command.strip_prefix(id));
        let typed = match command {
            "claude/new" => "/clear".to_owned(),
            "claude/compact" => "/compact".to_owned(),
            "claude/review" => "/review".to_owned(),
            "claude/init" => "/init".to_owned(),
            "claude/context" => "/context".to_owned(),
            "claude/usage" => "/usage".to_owned(),
            "claude/resume" if self.past.iter().any(|one| one.id == value) => {
                format!("/resume {value}")
            }
            _ => match own {
                Some(name) if self.catalog.commands.iter().any(|own| own.name == name) => {
                    format!("/{name} {value}").trim_end().to_owned()
                }
                _ => {
                    let _ = done.send(no(Why::Unsupported, "That button isn't there any more."));
                    return;
                }
            },
        };
        if let Some(why) = self.held() {
            let _ = done.send(no(Why::NotNow, why));
            return;
        }
        self.presses(&typed);
        // The others leave a note of their own in the conversation.
        let note = match command {
            "claude/review" => Some("Review changes"),
            "claude/init" => Some("Set up CLAUDE.md"),
            _ => own,
        };
        let note = note.map(str::to_owned);
        let (told, sent) = oneshot::channel();
        self.type_message(typed.clone(), Vec::new(), When::Queue, Some(told));
        let me = self.me.clone();
        tokio::spawn(async move {
            let got = sent.await.unwrap_or_else(|_| no(Why::Gone, "This session has ended."));
            if let Some(me) = me.upgrade() {
                let changed = match got {
                    Got::Done => note.map(Changed::Pressed),
                    _ => Some(Changed::NotTyped(typed)),
                };
                if let Some(changed) = changed {
                    let _ = me.send(Msg::Changed(changed));
                }
            }
            let _ = done.send(got);
        });
    }

    fn change_mode(&mut self, mode: &str, done: Done) {
        if !screen::MODES.iter().any(|(id, ..)| *id == mode) {
            let _ = done.send(no(Why::Unsupported, "That mode isn't there."));
            return;
        }
        let (screen, mode) = (self.screen.clone(), mode.to_owned());
        self.pick("mode", done, move |cx, _| async move {
            let from = drive::mode(&cx, &screen, &mode).await?;
            Some(Changed::Mode { from, to: mode })
        })
    }

    fn change_model(&mut self, id: &str, done: Done) {
        let Some(model) = self.catalog.models.iter().find(|model| model.id == id).cloned() else {
            let _ = done.send(no(Why::Unsupported, "That model isn't there."));
            return;
        };
        let screen = self.screen.clone();
        self.presses("/model");
        self.pick("model", done, move |cx, at| async move {
            drive::model(&cx, &screen, &model.name, at).await?;
            Some(Changed::Model { full: model.full, name: model.name })
        })
    }

    fn change_effort(&mut self, level: &str, done: Done) {
        if effort_name(level).is_none() {
            let _ = done.send(no(Why::Unsupported, "That effort isn't there."));
            return;
        }
        let (screen, level) = (self.screen.clone(), level.to_owned());
        self.presses("/effort");
        self.pick("effort", done, move |cx, at| async move {
            drive::effort(&cx, &screen, &level, at).await?;
            Some(Changed::Effort(level))
        })
    }

    /// Works a picker of Claude Code away from this task, and says so if it didn't go.
    fn pick<F>(&mut self, what: &'static str, done: Done, work: impl FnOnce(Cx, (bool, bool)) -> F)
    where
        F: Future<Output = Option<Changed>> + Send + 'static,
    {
        let draft = self.draft();
        // A line that somebody left stays in the prompt, and is still theirs after this.
        if !draft {
            self.submitted = now();
        }
        let work = work(self.cx.clone(), (draft, self.working.is_none()));
        let (me, keyboard) = (self.me.clone(), Arc::clone(&self.keyboard));
        let screen = self.screen.clone();
        tokio::spawn(async move {
            let _turn = keyboard.lock().await;
            let got = match work.await {
                Some(changed) => {
                    if let Some(me) = me.upgrade() {
                        let _ = me.send(Msg::Changed(changed));
                    }
                    Got::Done
                }
                None => {
                    // Shift+Tab may have stopped half way round.
                    let at = screen::mode(&screen.rows()).filter(|_| what == "mode");
                    let now_at = screen::MODES.iter().find(|(id, ..)| Some(*id) == at);
                    let now_at = now_at.map_or(String::new(), |(_, _, name, _)| {
                        format!(" It is \u{201c}{name}\u{201d} now.")
                    });
                    // To the phone that asked, and not into the conversation, where it would stay.
                    no(
                        Why::NotNow,
                        &format!("The {what} didn't change.{now_at} Try it in Terminal."),
                    )
                }
            };
            let _ = done.send(got);
        });
    }

    pub(super) fn changed(&mut self, changed: Changed) {
        match changed {
            Changed::Mode { from, to } => self.picked_mode(from, to),
            Changed::Model { full, name } => {
                self.model = full;
                self.note(format!("Model: {name}"));
            }
            Changed::Effort(level) => {
                self.note(format!("Effort: {}", effort_name(&level).unwrap_or(&level)));
                self.effort = level;
            }
            Changed::Pressed(note) => self.note(note),
            // Should the person type it at the desk now, it is theirs.
            Changed::NotTyped(command) => self.not_pressed(&command),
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

/// The button while a sign-in code is asked: the same key as Stop, which there goes back.
pub(super) fn button_back() -> PaletteCommand {
    button("claude/stop", "Cancel sign-in", "Esc", Does::Run, 0)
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
