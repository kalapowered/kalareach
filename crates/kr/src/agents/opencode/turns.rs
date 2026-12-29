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

/// What the server says it waits for, read after we were away.
struct Reload {
    /// The asks that were open when it was read.
    known: Vec<String>,
    permissions: Vec<Value>,
    forms: Vec<Value>,
    active: Vec<String>,
}

pub struct Turns {
    cx: Cx,
    shared: Arc<Shared>,
    /// Of `kr opencode`, for the ids of its asks.
    pub instance: String,
    since: Option<u64>,
    ended: SessionState,
    state: Option<SessionState>,
    /// The open asks by OpenCode's id: where the desk's answer goes.
    asks: HashMap<String, oneshot::Sender<String>>,
    waiting: JoinSet<()>,
    reloads: JoinSet<Reload>,
}

impl Turns {
    pub fn new(cx: Cx, shared: Arc<Shared>) -> Turns {
        Turns {
            cx,
            shared,
            instance: String::new(),
            since: None,
            ended: SessionState::Idle,
            state: None,
            asks: HashMap::new(),
            waiting: JoinSet::new(),
            reloads: JoinSet::new(),
        }
    }

    pub fn working(&self) -> bool {
        self.since.is_some()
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
                if shown {
                    let failed = kind.ends_with("failed");
                    self.ended = match kind.ends_with("interrupted") {
                        true => SessionState::Idle,
                        false => SessionState::Finished { at: now(), failed },
                    };
                }
            }
            "permission.asked" => self.ask(&data["id"], session, asks::permission(data)),
            "form.created" => {
                let form = &data["form"];
                let session = form["sessionID"].as_str().unwrap_or_default();
                self.ask(&form["id"], session, asks::form(form));
            }
            "permission.replied" => {
                self.answered(&data["requestID"], asks::words(&data["reply"]));
            }
            "form.replied" => self.answered(&data["id"], asks::words(&data["answer"])),
            "form.cancelled" => self.answered(&data["id"], "Dismissed".into()),
            _ => return false,
        }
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

    fn ask(&mut self, request: &Value, session: &str, asked: (AskWhat, Wanted)) {
        let (Some(request), Some(api)) = (request.as_str(), self.shared.state().api.clone()) else {
            return;
        };
        if self.asks.contains_key(request) {
            return;
        }
        let (what, wanted) = asked;
        let (desk, elsewhere) = oneshot::channel();
        let waiting = Waiting {
            cx: self.cx.clone(),
            api,
            session: session.to_owned(),
            request: request.to_owned(),
            ask: format!("opencode-{}-{request}", self.instance),
            wanted,
        };
        self.asks.insert(request.to_owned(), desk);
        self.waiting.spawn(waiting.run(what, elsewhere));
    }

    /// OpenCode has an answer, ours or the desk's.
    fn answered(&mut self, request: &Value, words: String) {
        if let Some(desk) = request.as_str().and_then(|request| self.asks.remove(request)) {
            let _ = desk.send(words);
        }
    }

    /// Reads what waits now, for what the events didn't tell us.
    pub fn reload(&mut self, api: Api) {
        let known = self.asks.keys().cloned().collect();
        self.reloads.spawn(async move {
            let (permissions, forms, active) = tokio::join!(
                api.list("/api/permission/request"),
                api.list("/api/form"),
                api.get("/api/session/active"),
            );
            let active =
                active.ok().and_then(|active| Some(active.as_object()?.keys().cloned().collect()));
            Reload {
                permissions: permissions.unwrap_or_default(),
                forms: forms.unwrap_or_default(),
                active: active.unwrap_or_default(),
                known,
            }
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
                self.asks.retain(|_, desk| !desk.is_closed());
            }
            else => std::future::pending().await,
        }
    }

    fn reloaded(&mut self, reload: Reload) {
        let waits: HashSet<&str> = reload
            .permissions
            .iter()
            .chain(&reload.forms)
            .filter_map(|request| request["id"].as_str())
            .collect();
        // Gone while we weren't looking. Dropping the sender says so.
        for old in &reload.known {
            if !waits.contains(old.as_str()) {
                self.asks.remove(old);
            }
        }
        self.shared.state().busy = reload.active.iter().cloned().collect();
        self.since = (!reload.active.is_empty()).then(|| self.since.unwrap_or_else(now));
        for permission in &reload.permissions {
            let session = permission["sessionID"].as_str().unwrap_or_default();
            self.ask(&permission["id"], session, asks::permission(permission));
        }
        for form in &reload.forms {
            let session = form["sessionID"].as_str().unwrap_or_default();
            self.ask(&form["id"], session, asks::form(form));
        }
        self.publish();
    }
}
