// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! One task for each permission or question that waits. It holds the ask on the phones until
//! somebody answers, here or at the desk, or OpenCode stops waiting. OpenCode takes the first
//! answer only, and says so to whoever comes second.

use super::api::Api;
use super::asks::{self, Wanted};
use crate::hub::{AskTicket, Cx};
use kr_wire::{AskWhat, What};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::sync::oneshot;
use tokio::time::sleep;

/// OpenCode's own "approve everything" answers within a moment. Nobody needs to hear of that.
const MOMENT: Duration = Duration::from_millis(300);

pub struct Waiting {
    pub cx: Cx,
    pub api: Api,
    /// The conversation that asked, and OpenCode's id of the request.
    pub session: String,
    pub request: String,
    /// The ask's own id.
    pub ask: String,
    pub wanted: Wanted,
}

impl Waiting {
    /// Ends when somebody has answered. `elsewhere` says in words what the desk answered, and
    /// closes when nobody has to answer any more.
    pub async fn run(self, what: AskWhat, mut elsewhere: oneshot::Receiver<String>) {
        if !matches!(self.wanted, Wanted::Terminal) {
            tokio::select! {
                () = sleep(MOMENT) => {}
                _ = &mut elsewhere => return,
            }
        }
        let (title, detail) = match &what {
            AskWhat::Permission { title, detail, .. } => (title.clone(), detail.clone()),
            AskWhat::Question { questions } => (
                "OpenCode has a question".to_owned(),
                questions.first().map(|question| question.text.clone()).unwrap_or_default(),
            ),
            AskWhat::InTerminal { text, .. } => (text.clone(), String::new()),
            AskWhat::Unknown => return,
        };
        let show = |reply: Option<String>| {
            let (ask, title, detail) = (self.ask.clone(), title.clone(), detail.clone());
            self.cx.put(self.ask.clone(), What::Asked { ask, title, detail, reply });
        };
        show(None);
        let mut ticket: AskTicket = self.cx.ask(self.ask.clone(), "OpenCode", what);
        let reply = tokio::select! {
            reply = ticket.reply() => reply,
            said = &mut elsewhere => {
                match said {
                    Ok(words) => {
                        show(Some(words.clone()));
                        ticket.answered_here(words);
                    }
                    Err(_) => show(Some("No answer needed".into())),
                }
                return;
            }
        };
        if let Some(reply) = reply
            && let Some(words) = self.send(&reply.answer).await
        {
            show(Some(words));
            reply.taken();
            return;
        }
        // The phone has heard that it didn't work. The desk's answer is still to come.
        if let Ok(words) = elsewhere.await {
            show(Some(words));
        }
    }

    /// Gives OpenCode a phone's answer. The words for it, once OpenCode has taken it.
    async fn send(&self, answer: &kr_wire::Answer) -> Option<String> {
        let (session, request) = (&self.session, &self.request);
        match asks::reply(&self.wanted, answer)? {
            asks::Send::Permission(body, say) => {
                let path = format!("/api/session/{session}/permission/{request}/reply");
                self.api.post(&path, &body).await.ok()?;
                self.say(say).await?;
                Some(asks::words(&body["decision"]))
            }
            asks::Send::Form(body) => {
                let path = format!("/api/session/{session}/form/{request}/reply");
                self.api.post(&path, &body).await.ok()?;
                Some(asks::words(&body["answer"]))
            }
            asks::Send::Dismiss(say) => {
                let path = format!("/api/session/{session}/form/{request}");
                self.api.delete(&path).await.ok()?;
                self.say(say).await?;
                Some("Dismissed".into())
            }
        }
    }

    /// Passes on what the person said with their answer.
    async fn say(&self, words: Option<String>) -> Option<()> {
        let Some(words) = words else { return Some(()) };
        let body: Value = json!({ "text": words, "delivery": "steer" });
        self.api.post(&format!("/api/session/{}/prompt", self.session), &body).await.ok()?;
        Some(())
    }
}
