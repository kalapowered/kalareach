// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! One task for each permission or question that waits. It holds the ask on the phones until
//! somebody answers, here or at the desk, or OpenCode stops waiting. OpenCode takes the first
//! answer only, and says so to whoever comes second.

use super::api::Api;
use super::asks::{self, Wanted};
use super::shared::Shared;
use crate::change::Files;
use crate::hub::{AskTicket, Cx};
use kr_wire::{AskWhat, What};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::oneshot;
use tokio::time::{sleep, timeout};

/// What there is to ask.
pub enum Shown {
    Form((AskWhat, Wanted)),
    /// A permission, as OpenCode tells of it.
    Permission(Value),
}

/// OpenCode's own "approve everything" answers within a moment. Nobody needs to hear of that.
const MOMENT: Duration = Duration::from_millis(300);
/// OpenCode has this long to take a phone's answer. The hub waits a little longer.
const REPLY: Duration = Duration::from_secs(14);

pub struct Waiting {
    pub cx: Cx,
    pub api: Api,
    pub shared: Arc<Shared>,
    /// The conversation that asked, and OpenCode's id of the request.
    pub session: String,
    pub request: String,
    /// The ask's own id.
    pub ask: String,
    /// The line of the conversation that says what was asked and answered.
    pub item: String,
    pub wanted: Wanted,
}

impl Waiting {
    /// Ends when somebody has answered. `elsewhere` says in words what the desk answered, and
    /// closes when nobody has to answer any more.
    pub async fn run(mut self, shown: Shown, mut elsewhere: oneshot::Receiver<String>) {
        if !matches!(shown, Shown::Form((_, Wanted::Terminal))) {
            tokio::select! {
                () = sleep(MOMENT) => {}
                _ = &mut elsewhere => return,
            }
        }
        let (what, wanted) = match shown {
            Shown::Form(form) => form,
            // Answered at the desk while the call was read: there is no card to show.
            Shown::Permission(asked) => tokio::select! {
                biased;
                _ = &mut elsewhere => return,
                card = self.permission(&asked) => card,
            },
        };
        self.wanted = wanted;
        let (title, detail) = match &what {
            AskWhat::Permission { title, detail, .. } => (title.clone(), detail.clone()),
            // A question's line in the conversation is the question, with the answer under it.
            AskWhat::Question { questions } => (
                questions.first().map(|question| question.text.clone()).unwrap_or_default(),
                String::new(),
            ),
            AskWhat::InTerminal { text, .. } => (text.clone(), String::new()),
            AskWhat::Unknown => return,
        };
        let files = match &self.wanted {
            Wanted::Permission(files) => files.clone(),
            _ => Files::default(),
        };
        // As often as a phone's answer doesn't arrive, while OpenCode still waits for one.
        for time in 1.. {
            // An ask that was answered is over, so each time has its own id on the same card.
            let ask = match time {
                1 => self.ask.clone(),
                _ => format!("{}-{time}", self.ask),
            };
            let show = |reply: Option<String>| {
                let (ask, title, detail) = (ask.clone(), title.clone(), detail.clone());
                self.cx.put(self.item.clone(), What::Asked { ask, title, detail, reply });
            };
            show(None);
            let mut ticket: AskTicket =
                self.cx.ask_change(ask.clone(), "OpenCode", what.clone(), &files);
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
            let Some(reply) = reply else { break };
            match timeout(REPLY, self.send(&reply.answer)).await {
                Ok(Ok((words, say))) => {
                    show(Some(words));
                    reply.taken();
                    self.say(say).await;
                    return;
                }
                // OpenCode said no, maybe because the desk was first. The phone hears that it
                // didn't work.
                Ok(Err(false)) => drop(reply),
                // No clear answer: OpenCode may have taken it, and the phone hears that.
                Ok(Err(true)) | Err(_) => reply.unsure(),
            }
            if let Ok(said) = timeout(MOMENT, &mut elsewhere).await {
                show(Some(said.unwrap_or_else(|_| "No answer needed".into())));
                return;
            }
            if !self.still_waits().await {
                break;
            }
        }
        // The desk's answer is still to come.
        if let Ok(words) = elsewhere.await {
            let (ask, reply) = (self.ask.clone(), Some(words));
            self.cx.put(self.item.clone(), What::Asked { ask, title, detail, reply });
        }
    }

    /// What a permission's card says. The request names a part of what runs at most, so the call
    /// that asks is read from the conversation, with where that works.
    async fn permission(&self, asked: &Value) -> (AskWhat, Wanted) {
        let source = &asked["source"];
        let path = format!("/api/session/{}", self.session);
        let call = async {
            let message = source["messageID"].as_str().filter(|_| source["type"] == "tool")?;
            let message = self.api.get(&format!("{path}/message/{message}")).await.ok()?;
            let parts = message["content"].as_array()?;
            parts.iter().find(|part| part["type"] == "tool" && part["id"] == source["id"]).cloned()
        };
        let (call, session) = tokio::join!(call, self.api.get(&path));
        let works = session.ok();
        let works = works.as_ref().and_then(|session| session["location"]["directory"].as_str());
        let folder = self.cx.info().map(|info| info.folder).unwrap_or_default();
        asks::permission(asked, works.unwrap_or_default(), &folder, call.as_ref())
    }

    /// Whether OpenCode still has this request. Not knowing, we take it that it has.
    async fn still_waits(&self) -> bool {
        let kind = match self.wanted {
            Wanted::Permission(_) => "permission",
            _ => "form",
        };
        let path = format!("/api/session/{}/{kind}", self.session);
        let open = self.api.get(&path).await;
        let open = open.ok().and_then(|open| open.as_array().cloned());
        open.is_none_or(|open| open.iter().any(|one| one["id"] == self.request.as_str()))
    }

    /// Gives OpenCode a phone's answer. Once it has taken it, the words for it and what the person
    /// said with it. The error says whether it may have taken it all the same.
    async fn send(&self, answer: &kr_wire::Answer) -> Result<(String, Option<String>), bool> {
        let (session, request) = (&self.session, &self.request);
        match asks::reply(&self.wanted, answer).ok_or(false)? {
            asks::Send::Permission(body, say) => {
                let path = format!("/api/session/{session}/permission/{request}/reply");
                self.api.post(&path, &body).await.map_err(|no| no.unsure)?;
                Ok((asks::words(&body["decision"]), say))
            }
            asks::Send::Form(body) => {
                let path = format!("/api/session/{session}/form/{request}/reply");
                self.api.post(&path, &body).await.map_err(|no| no.unsure)?;
                Ok((asks::words(&body["answer"]), None))
            }
            asks::Send::Dismiss(say) => {
                let path = format!("/api/session/{session}/form/{request}");
                self.api.delete(&path).await.map_err(|no| no.unsure)?;
                Ok(("Dismissed".into(), say))
            }
        }
    }

    /// Passes on what the person said with their answer.
    async fn say(&self, words: Option<String>) {
        let Some(words) = words else { return };
        // OpenCode stops the turn after a refusal, and what reaches it before the stop stays in
        // its queue unanswered.
        self.shared.stopped(&self.session).await;
        let body: Value = json!({ "text": words, "delivery": "steer" });
        let path = format!("/api/session/{}/prompt", self.session);
        if self.api.post(&path, &body).await.is_err() {
            let text = format!("This didn't reach OpenCode: {words}");
            self.cx.put(format!("{}-words", self.ask), What::Note { text, bad: true });
        }
    }
}
