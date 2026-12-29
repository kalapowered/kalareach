// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! One task for each thing that waits for a person. It holds the ask on the phones until somebody
//! answers, here or at the desk, or Codex stops waiting.

use super::asks::{self, Kind};
use super::link::Down;
use super::palette;
use super::shared::Shared;
use crate::hub::{AskTicket, Cx};
use kr_wire::{Answer, AskWhat, Question, What};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::timeout;

/// What the screen says to Codex when the person wants a plan carried out.
pub const IMPLEMENT: &str = "Implement the plan.";
/// How long `kr codex` and the server have to take an answer.
const TAKE: Duration = Duration::from_secs(5);
/// How long a yes at the desk may take to arrive, once the screen that asked is gone.
const DESK: Duration = Duration::from_millis(500);
/// The most of an ask that stays in the conversation.
const KEPT: usize = 2000;

/// What became of a phone's answer.
enum Outcome {
    /// Codex has it. This is what was said.
    Taken(String),
    /// The desk was sooner, and this is what it said.
    Desk(Value),
    /// `kr codex` hasn't taken it yet, so it may still arrive.
    Late,
    /// It can't be given.
    Lost,
}

/// What the request has had.
pub struct Answered {
    /// From the screen at the desk.
    pub here: bool,
    pub result: Value,
}

/// What an answer is for.
pub enum For {
    /// A request of the server's, with its id.
    Request { id: Value, kind: Kind },
    /// A question that Codex asked in passing and went on working.
    Passing { item: String, titles: Vec<String> },
    /// Whether to carry out the plan that Codex made.
    Plan,
    /// Something in the terminal. There is nothing to answer from here.
    Terminal,
}

pub struct Waiting {
    pub cx: Cx,
    pub shared: Arc<Shared>,
    pub ask: String,
    pub title: String,
    pub detail: String,
    pub wanted: For,
}

impl Waiting {
    /// What goes into the conversation where the ask happened.
    fn show(&self, reply: Option<String>) {
        if !matches!(self.wanted, For::Terminal) {
            let title = self.title.clone();
            let detail = match self.detail.char_indices().nth(KEPT) {
                Some((end, _)) => format!("{}...", &self.detail[..end]),
                None => self.detail.clone(),
            };
            let what = What::Asked { ask: self.ask.clone(), title, detail, reply };
            self.cx.put(self.ask.clone(), what);
        }
    }

    /// Ends when somebody has answered, or when `answered` closes because nobody has to any more.
    pub async fn run(self, what: AskWhat, mut answered: mpsc::UnboundedReceiver<Answered>) {
        self.show(None);
        let mut ticket: AskTicket = self.cx.ask(self.ask.clone(), "Codex", what);
        let first = tokio::select! {
            reply = ticket.reply() => Ok(reply),
            answered = answered.recv() => Err(answered),
        };
        match first {
            Ok(Some(reply)) => match self.answer(&reply.answer, &mut answered).await {
                Outcome::Taken(words) => {
                    reply.taken();
                    self.show(Some(words));
                    // Letting go of the ticket now could overtake the answer on its way to the
                    // phones.
                    let _ = timeout(TAKE, async { while answered.recv().await.is_some() {} }).await;
                }
                Outcome::Desk(result) => {
                    let words = self.words(&result);
                    self.show(Some(words.clone()));
                    ticket.answered_here(words);
                }
                Outcome::Late => {
                    // The phones hear now that it wasn't taken. The conversation says what
                    // happens to it.
                    drop((reply, ticket));
                    let got = answered.recv().await;
                    let words = got.map(|got| self.words(&got.result));
                    self.show(Some(words.unwrap_or_else(|| "No answer needed".into())));
                }
                Outcome::Lost => self.show(Some("Not answered".into())),
            },
            Ok(None) => {}
            Err(Some(answered)) if answered.here => {
                let words = self.words(&answered.result);
                self.show(Some(words.clone()));
                ticket.answered_here(words);
            }
            Err(_) => self.show(Some("No answer needed".into())),
        }
    }

    /// A reply to the request, in words for the conversation.
    fn words(&self, result: &Value) -> String {
        match &self.wanted {
            For::Request { kind: Kind::Questions { secret }, .. } => asks::words(result, secret),
            _ => asks::words(result, &[]),
        }
    }

    /// Gives Codex a phone's answer.
    async fn answer(
        &self,
        answer: &Answer,
        answered: &mut mpsc::UnboundedReceiver<Answered>,
    ) -> Outcome {
        match &self.wanted {
            For::Request { id, kind } => {
                let Some((result, say)) = asks::reply(kind, answer) else { return Outcome::Lost };
                let Some(out) = self.shared.state().out.clone() else { return Outcome::Lost };
                let reply = Down::Answer { id: id.clone(), result: result.clone() };
                if out.send(reply).await.is_err() {
                    return Outcome::Lost;
                }
                // The desk may have been a moment sooner.
                match timeout(TAKE, answered.recv()).await {
                    Ok(Some(got)) if got.here => Outcome::Desk(got.result),
                    Ok(Some(_)) => {
                        if let Some(say) = say
                            && self.steer(&say).await.is_err()
                        {
                            let text = format!("Codex didn't get what you wrote: {say}");
                            let what = What::Note { text, bad: true };
                            self.cx.put(format!("{}-unsaid", self.ask), what);
                        }
                        Outcome::Taken(self.words(&result))
                    }
                    Ok(None) => Outcome::Lost,
                    Err(_) => Outcome::Late,
                }
            }
            For::Passing { item, titles } => {
                let Answer::Replies { replies } = answer else { return Outcome::Lost };
                let text = asks::passing_reply(item, titles, replies);
                if self.steer(&text).await.is_err() {
                    return Outcome::Lost;
                }
                let words = replies.iter().flat_map(|r| r.choices.iter().chain(&r.text));
                Outcome::Taken(words.cloned().collect::<Vec<_>>().join(", "))
            }
            For::Plan => match answer {
                Answer::Allow { .. } => {
                    self.close_the_screens_question().await;
                    match timeout(DESK, answered.recv()).await {
                        Ok(Some(got)) if got.here => return Outcome::Desk(got.result),
                        // Another conversation is on the screen now.
                        Ok(None) => return Outcome::Lost,
                        _ => {}
                    }
                    if self.leave_plan_mode().await.is_err() || self.steer(IMPLEMENT).await.is_err()
                    {
                        return Outcome::Lost;
                    }
                    Outcome::Taken("Allowed".into())
                }
                Answer::Deny { say } => {
                    if let Some(say) = say.as_deref().filter(|say| !say.trim().is_empty()) {
                        self.close_the_screens_question().await;
                        if self.steer(say).await.is_err() {
                            return Outcome::Lost;
                        }
                    }
                    Outcome::Taken("Denied".into())
                }
                _ => Outcome::Lost,
            },
            For::Terminal => Outcome::Lost,
        }
    }

    /// The screen still shows its own question about the plan, and an answer there would start the
    /// work a second time. Starting the screen again is the way to take the question back.
    async fn close_the_screens_question(&self) {
        let (out, thread) = {
            let state = self.shared.state();
            (state.out.clone(), state.thread.as_ref().map(|thread| thread.id.clone()))
        };
        if let (Some(out), Some(thread)) = (out, thread) {
            let _ = out.send(Down::Restart { resume: Some(thread) }).await;
        }
    }

    async fn leave_plan_mode(&self) -> Result<(), String> {
        let (thread, change) = {
            let state = self.shared.state();
            let thread = state.thread.as_ref().ok_or("There is no conversation.")?;
            let change = palette::change("plan", "default", &thread.settings);
            (thread.id.clone(), change.ok_or("The model isn't known.")?)
        };
        let mut params = change;
        params["threadId"] = thread.into();
        self.shared.call("thread/settings/update", params).await.map(drop)
    }

    /// Says something to Codex, into the turn that runs or as a new one.
    async fn steer(&self, text: &str) -> Result<(), String> {
        let (thread, turn) = {
            let state = self.shared.state();
            let thread = state.thread.as_ref().ok_or("There is no conversation.")?;
            (thread.id.clone(), thread.turn.clone())
        };
        let input = json!([{ "type": "text", "text": text }]);
        if let Some(turn) = turn {
            let params = json!({ "threadId": thread, "expectedTurnId": turn, "input": input });
            match self.shared.call("turn/steer", params).await {
                Ok(_) => return Ok(()),
                // The turn ended on the way, so the words start the next one.
                Err(why)
                    if why.contains("no active turn") || why.contains("expected active turn") => {}
                Err(why) => return Err(why),
            }
        }
        let params = json!({ "threadId": thread, "input": input });
        self.shared.call("turn/start", params).await.map(drop)
    }
}

/// The questions that Codex asked in passing, as an ask.
pub fn passing(item: &Value) -> Option<(AskWhat, Vec<String>)> {
    let asked = item["questions"].as_array()?;
    let mut titles = Vec::new();
    let mut questions = Vec::new();
    for (number, question) in asked.iter().enumerate() {
        let title = question["title"].as_str()?.to_owned();
        let choices = question["options"].as_array().into_iter().flatten();
        let choices = choices.filter_map(Value::as_str);
        questions.push(Question {
            id: number.to_string(),
            text: title.clone(),
            choices: choices
                .map(|label| kr_wire::Choice {
                    id: label.into(),
                    name: label.into(),
                    detail: String::new(),
                })
                .collect(),
            many: false,
            free: true,
            secret: false,
        });
        titles.push(title);
    }
    (!questions.is_empty()).then_some((AskWhat::Question { questions }, titles))
}
