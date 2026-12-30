// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! A Claude Code in a terminal of its own: in a pane of tmux, screen or zellij, or below anything
//! else that gives it one. The session's terminal belongs to that program, so Conversation can't
//! follow what is said there. What it asks reaches a phone all the same: its hook is enough to show
//! a question and to answer it.

use super::follow::{Follow, Kept, Msg, TAIL, how_it_ended};
use super::{Screen, lines, lock};
use crate::hub::{Cx, Hook};
use crate::system;
use kr_wire::What;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::timeout;

/// How often it is looked whether one that waits for an answer is still there, or has it.
const LOOK: Duration = Duration::from_millis(300);
const REST: Duration = Duration::from_secs(600);
/// Where an event has the folder that tells one Claude Code of a session from the others.
pub const PLACE: &str = "kr_place";

/// The ones that hooks have come from, by session and process.
static BEHIND: Mutex<Vec<(String, u32, mpsc::UnboundedSender<Msg>)>> = Mutex::new(Vec::new());

/// Takes a hook of a Claude Code that isn't the program in front.
pub fn hook(cx: &Cx, pid: u32, hook: Hook) {
    let mut behind = lock(&BEHIND);
    behind.retain(|(.., mail)| !mail.is_closed());
    let same = |(session, of, _): &&(String, u32, _)| session == cx.session() && *of == pid;
    if let Some((.., mail)) = behind.iter().find(same) {
        let _ = mail.send(Msg::Hook(hook));
        return;
    }
    // Started by a wrapper, it doesn't lead its group.
    let Some(program) = system::process(pid) else { return };
    let (mail, inbox) = mpsc::unbounded_channel();
    let kept = std::sync::Arc::<Mutex<Kept>>::default();
    let follow = Follow::new(cx.clone(), mail.downgrade(), kept, Screen::default(), program);
    tokio::spawn(follow.run_behind(inbox));
    let _ = mail.send(Msg::Hook(hook));
    behind.push((cx.session().to_owned(), pid, mail));
}

/// It is in front now, where its whole conversation is followed.
pub fn in_front(session: &str, pid: u32) {
    lock(&BEHIND).retain(|(of, other, _)| of != session || *other != pid);
}

impl Follow {
    async fn run_behind(mut self, mut mail: mpsc::UnboundedReceiver<Msg>) {
        loop {
            let rest = if self.asks.is_empty() { REST } else { LOOK };
            match timeout(rest, mail.recv()).await {
                Ok(Some(Msg::Hook(hook))) => self.hook_behind(hook),
                Ok(Some(message)) => {
                    self.follow_calls();
                    self.message(message);
                }
                Ok(None) => return,
                Err(_) => {}
            }
            // The session may be over while the pane goes on: then the desk asks.
            if !system::alive(self.program.pid) || self.cx.info().is_none() {
                self.close_asks();
                return;
            }
            if !self.asks.is_empty() {
                self.follow_calls();
            }
        }
    }

    fn hook_behind(&mut self, hook: Hook) {
        let Hook { id, mut event, reply } = hook;
        let name = event["hook_event_name"].as_str().unwrap_or_default().to_owned();
        let tool = event["tool_name"].as_str().unwrap_or_default().to_owned();
        let agent = event["agent_id"].as_str().map(str::to_owned);
        // Where it began: a `cd` moves it later.
        let begins = || {
            let folder = Path::new(event["cwd"].as_str().unwrap_or_default());
            let name =
                folder.file_name().filter(|_| Some(folder) != std::env::home_dir().as_deref());
            name.unwrap_or_default().to_string_lossy().into_owned()
        };
        let place = self.behind.get_or_insert_with(begins).clone();
        event[PLACE] = place.as_str().into();
        if agent.is_none() {
            self.settings(&event);
        }
        match name.as_str() {
            "SessionStart" if matches!(event["source"].as_str(), Some("startup" | "resume")) => {
                let place = if place.is_empty() { String::new() } else { format!(" in {place}") };
                let text = format!(
                    "Claude Code runs{place}. What it asks comes here too. The rest is in Terminal."
                );
                let id = format!("claude-behind:{}", self.program.pid);
                self.cx.put(id, What::Note { text, bad: false });
            }
            "PreToolUse" => {
                self.called(agent, &tool, &event);
                // From here on it says when that call runs.
                let path = event["transcript_path"].as_str().map(PathBuf::from);
                if path != self.path {
                    let file = path.as_ref().and_then(|path| path.metadata().ok());
                    self.read = file.map_or(0, |file| file.len());
                    self.path = path;
                }
                self.follow_calls();
            }
            "PostToolUse" | "PostToolUseFailure" => {
                let call = event["tool_use_id"].as_str().unwrap_or_default();
                let how = how_it_ended(&tool, &event);
                self.settle_call(call, &agent, &tool, &event["tool_input"], &how);
            }
            "PermissionRequest" => {
                // Asked again after a restart of the main process: the call was made before, and may
                // run by now.
                if self.path.is_none() {
                    self.path = event["transcript_path"].as_str().map(PathBuf::from);
                    let length = |path: &PathBuf| path.metadata().map_or(0, |file| file.len());
                    self.read = self
                        .path
                        .as_ref()
                        .map_or(0, |path| lines::start_of(path, length(path).saturating_sub(TAIL)));
                }
                self.follow_calls();
                self.ask(id, &event, reply);
            }
            "Stop" | "StopFailure" | "Interrupt" => self.settle_of(&None),
            "SubagentStop" => self.settle_of(&agent),
            "SessionEnd" => self.settle_all(),
            _ => {}
        }
    }
}
