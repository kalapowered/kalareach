// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Whether OpenCode works, and what waits for the person. This goes for every conversation of the
//! server, also a helper's or one in another tab, because each of them can stop to ask.

use super::api::Api;
use super::asks::{self, Wanted};
use super::shared::Shared;
use super::waiting::Waiting;
use crate::hub::{Cx, now};
use kr_wire::{AskWhat, SessionState};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use tokio::sync::oneshot;
use tokio::task::JoinSet;

/// What the server says it waits for, read after we were away. A part that couldn't be read says
/// nothing, rather than that there is nothing.
struct Reload {
    /// The asks that were open when it was read.
    known: Vec<String>,
    /// How many events we had taken then.
    at: u64,
    permissions: Option<Vec<Value>>,
    forms: Option<Vec<Value>>,
    active: Option<Vec<String>>,
}

pub struct Turns {
    cx: Cx,
    shared: Arc<Shared>,
    /// Of `kr opencode`, for the ids of its asks.
    pub instance: String,
    /// Where the conversation on the screen works.
    pub folder: String,
    since: Option<u64>,
    ended: SessionState,
    state: Option<SessionState>,
    /// The open asks by OpenCode's id: the conversation, and where the desk's answer goes.
    asks: HashMap<String, (String, oneshot::Sender<String>)>,
    /// Counts the events taken here.
    events: u64,
    waiting: JoinSet<()>,
    reloads: JoinSet<Reload>,
}

impl Turns {
    pub fn new(cx: Cx, shared: Arc<Shared>) -> Turns {
        Turns {
            cx,
            shared,
            instance: String::new(),
            folder: String::new(),
            since: None,
            ended: SessionState::Idle,
            state: None,
            asks: HashMap::new(),
            events: 0,
            waiting: JoinSet::new(),
            reloads: JoinSet::new(),
        }
    }

    /// Whether something waits for the person that a phone is asked about.
    pub fn asking(&self) -> bool {
        !self.asks.is_empty()
    }

    /// Another conversation is on the screen.
    pub fn shown(&mut self) {
        self.ended = SessionState::Idle;
        self.publish();
    }

    /// Takes the events that are about working and asking. False for any other.
    pub fn event(&mut self, kind: &str, data: &Value) -> bool {
        let session = data["sessionID"].as_str().unwrap_or_default();
        let shown = self.shared.state().session.as_deref() == Some(session);
        match kind {
            "session.execution.started" => {
                self.shared.state().busy.insert(session.to_owned());
                self.since.get_or_insert_with(now);
                if shown {
                    self.cx.line("Thinking");
                }
            }
            "session.execution.succeeded"
            | "session.execution.failed"
            | "session.execution.interrupted" => {
                let idle = {
                    let mut state = self.shared.state();
                    state.busy.remove(session);
                    state.busy.is_empty()
                };
                if idle {
                    self.since = None;
                }
                // OpenCode drops what a turn waited for when the turn is stopped, without a word.
                if !kind.ends_with("succeeded") {
                    self.asks.retain(|_, (of, _)| of != session);
                }
                if shown {
                    let failed = kind.ends_with("failed");
                    self.ended = match kind.ends_with("interrupted") {
                        true => SessionState::Idle,
                        false => SessionState::Finished { at: now(), failed },
                    };
                }
            }
            "permission.asked" => self.permission(data, session),
            "form.created" => {
                let form = &data["form"];
                let session = form["sessionID"].as_str().unwrap_or_default();
                self.ask(&form["id"], session, asks::form(form), None);
            }
            "permission.replied" => {
                self.answered(&data["requestID"], asks::words(&data["reply"]));
            }
            "form.replied" => self.answered(&data["id"], asks::words(&data["answer"])),
            "form.cancelled" => self.answered(&data["id"], "Dismissed".into()),
            _ => return false,
        }
        self.events += 1;
        self.publish();
        true
    }

    /// The line for a turn that has started or ended. `words` is what the agent said last.
    pub fn line(&self, kind: &str, words: &str) {
        match kind {
            "session.execution.interrupted" => self.cx.line("Stopped"),
            "session.execution.succeeded" | "session.execution.failed" => self.cx.line(words),
            _ => {}
        }
    }

    fn publish(&mut self) {
        // The hub lays "needs you" over this while an ask of ours is open.
        let state = self.since.map_or(self.ended, |since| SessionState::Working { since });
        // Only changes, so that "seen" on a phone is not taken back.
        if self.state != Some(state) {
            self.state = Some(state);
            self.cx.state(state);
        }
    }

    /// A permission for a tool call. Allowing it is about that call's row, and a phone shows the
    /// two as one.
    fn permission(&mut self, asked: &Value, session: &str) {
        let source = &asked["source"];
        let call = source["id"].as_str().filter(|_| source["type"] == "tool");
        let item = call.map(|call| format!("{call}/ask"));
        // We know where the conversation on the screen works, and no other. Elsewhere a name that
        // isn't in full has to be seen.
        let shown = self.shared.state().session.as_deref() == Some(session);
        let folder = if shown { self.folder.as_str() } else { "" };
        self.ask(&asked["id"], session, asks::permission(asked, folder), item);
    }

    /// `item` is the line in the conversation, for one that has a place of its own there.
    fn ask(
        &mut self,
        request: &Value,
        session: &str,
        asked: (AskWhat, Wanted),
        item: Option<String>,
    ) {
        let (Some(request), Some(api)) = (request.as_str(), self.shared.state().api.clone()) else {
            return;
        };
        if self.asks.contains_key(request) {
            return;
        }
        let (what, wanted) = asked;
        let (desk, elsewhere) = oneshot::channel();
        let ask = format!("opencode-{}-{request}", self.instance);
        let waiting = Waiting {
            cx: self.cx.clone(),
            api,
            shared: self.shared.clone(),
            session: session.to_owned(),
            request: request.to_owned(),
            item: item.unwrap_or_else(|| ask.clone()),
            ask,
            wanted,
        };
        self.asks.insert(request.to_owned(), (session.to_owned(), desk));
        self.waiting.spawn(waiting.run(what, elsewhere));
    }

    /// OpenCode has an answer, ours or the desk's.
    fn answered(&mut self, request: &Value, words: String) {
        if let Some((_, desk)) = request.as_str().and_then(|request| self.asks.remove(request)) {
            let _ = desk.send(words);
        }
    }

    /// Reads what waits now, for what the events didn't tell us.
    pub fn reload(&mut self, api: Api) {
        // The lists are for one folder. A conversation from another one is asked by itself.
        let shown = self.shared.state().session.clone();
        let known = self.asks.keys().cloned().collect();
        let at = self.events;
        self.reloads.spawn(async move {
            let (permissions, forms, active) = tokio::join!(
                api.list("/api/permission/request"),
                api.list("/api/form"),
                api.get("/api/session/active"),
            );
            let active: Option<Vec<String>> =
                active.ok().and_then(|active| Some(active.as_object()?.keys().cloned().collect()));
            let (mut permissions, mut forms) = (permissions.ok(), forms.ok());
            let sessions: HashSet<String> =
                shown.into_iter().chain(active.iter().flatten().cloned()).collect();
            for session in sessions {
                for (kind, found) in [("permission", &mut permissions), ("form", &mut forms)] {
                    let own = api.get(&format!("/api/session/{session}/{kind}")).await;
                    let (Some(found), Ok(Value::Array(own))) = (found.as_mut(), own) else {
                        continue;
                    };
                    let new: Vec<Value> = own
                        .into_iter()
                        .filter(|one| found.iter().all(|other| other["id"] != one["id"]))
                        .collect();
                    found.extend(new);
                }
            }
            Reload { permissions, forms, active, known, at }
        });
    }

    /// Handles the next thing that happens here. Never ends while there is nothing to wait for.
    pub async fn next(&mut self) {
        tokio::select! {
            Some(reload) = self.reloads.join_next() => {
                if let Ok(reload) = reload {
                    self.reloaded(reload);
                }
            }
            Some(_) = self.waiting.join_next() => {
                self.asks.retain(|_, (_, desk)| !desk.is_closed());
            }
            else => std::future::pending().await,
        }
    }

    fn reloaded(&mut self, reload: Reload) {
        // Something happened while it was read, which it may or may not have seen. Read again.
        if reload.at != self.events {
            let api = self.shared.state().api.clone();
            if let Some(api) = api {
                self.reload(api);
            }
            return;
        }
        if let (Some(permissions), Some(forms)) = (&reload.permissions, &reload.forms) {
            let waits: HashSet<&str> = permissions
                .iter()
                .chain(forms)
                .filter_map(|request| request["id"].as_str())
                .collect();
            // Gone while we weren't looking. Dropping the sender says so.
            for old in &reload.known {
                if !waits.contains(old.as_str()) {
                    self.asks.remove(old);
                }
            }
        }
        if let Some(active) = reload.active {
            self.since = (!active.is_empty()).then(|| self.since.unwrap_or_else(now));
            self.shared.state().busy = active.into_iter().collect();
        }
        for permission in reload.permissions.iter().flatten() {
            let session = permission["sessionID"].as_str().unwrap_or_default();
            self.permission(permission, session);
        }
        for form in reload.forms.iter().flatten() {
            let session = form["sessionID"].as_str().unwrap_or_default();
            self.ask(&form["id"], session, asks::form(form), None);
        }
        self.publish();
    }
}
