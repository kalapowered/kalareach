// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! One task for each thing that waits for a person. It holds the ask on the phones until somebody
//! answers, here or at the desk, or Codex stops waiting.

use super::asks::{self, Kind};
use super::link::Down;
use super::palette;
use super::sandbox::{self, Missing};
use super::shared::{Shared, UNHEARD};
use crate::change::Files;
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
/// The most of an ask that stays in the conversation.
const KEPT: usize = 2000;

/// What became of a phone's answer.
enum Outcome {
    /// Codex has it. This is what was said.
    Taken(String),
    /// The desk was sooner, and this is what it said.
    Desk(Value),
    /// `kr codex` hasn't taken it yet, so it may still arrive. With it, what the person wants
    /// Codex told as well.
    Late(Option<String>),
    /// It can't be given.
    Lost,
    /// Nobody can say whether Codex has it.
    Unsure,
}

impl Outcome {
    /// What a call to Codex that failed leaves us knowing.
    fn failed(why: &str) -> Self {
        if why == UNHEARD { Outcome::Unsure } else { Outcome::Lost }
    }
}

/// What the request has had.
pub struct Answered {
    /// From the screen at the desk.
    pub here: bool,
    pub result: Value,
}

/// What an answer is for.
pub enum For {
    /// A request of the server's, with its id and the conversation that it is from.
    Request { id: Value, kind: Kind, thread: Option<String> },
    /// A question that Codex asked in passing and went on working: its message, and which of that
    /// message's questions.
    Passing { item: String, number: usize, title: String },
    /// Whether to carry out the plan that Codex made.
    Plan,
    /// Whether to set up Codex's sandbox on Windows.
    Sandbox { missing: Missing },
}

/// The item of an ask about one run: the run's row has that item's id, and the phone shows the two
/// as one line.
pub fn row(method: &str, params: &Value) -> Option<String> {
    let run = params["itemId"].as_str()?;
    match method {
        "item/commandExecution/requestApproval" => Some(format!("{run}/ask")),
        // A change of files has a row for each file.
        "item/fileChange/requestApproval" => Some(format!("{run}/0/ask")),
        _ => None,
    }
}

pub struct Waiting {
    pub cx: Cx,
    pub shared: Arc<Shared>,
    pub ask: String,
    /// The conversation's item for it: the ask's id, or the row of the run that it is about.
    pub item: String,
    pub title: String,
    pub detail: String,
    pub wanted: For,
}

impl Waiting {
    /// What goes into the conversation where the ask happened.
    fn show(&self, reply: Option<String>) {
        let title = self.title.clone();
        let detail = match self.detail.char_indices().nth(KEPT) {
            Some((end, _)) => format!("{}...", &self.detail[..end]),
            None => self.detail.clone(),
        };
        let what = What::Asked { ask: self.ask.clone(), title, detail, reply };
        self.cx.put(self.item.clone(), what);
    }

    /// Ends when somebody has answered, or when `answered` closes because nobody has to any more.
    pub async fn run(self, what: AskWhat, mut answered: mpsc::UnboundedReceiver<Answered>) {
        self.show(None);
        let files = match &self.wanted {
            For::Request {
                kind: Kind::Files(files) | Kind::Command { files, .. } | Kind::Access { files, .. },
                ..
            } => files.clone(),
            _ => Files::default(),
        };
        let mut ticket: AskTicket = self.cx.ask_change(self.ask.clone(), "Codex", what, &files);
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
                Outcome::Late(say) => {
                    // The phones hear now that nobody knows yet. The conversation says what
                    // happens to it.
                    reply.unsure();
                    drop(ticket);
                    let got = answered.recv().await;
                    if let (Some(say), true) = (&say, got.as_ref().is_some_and(|got| !got.here)) {
                        self.tell(say).await;
                    }
                    let words = got.map(|got| self.words(&got.result));
                    self.show(Some(words.unwrap_or_else(|| "No answer needed".into())));
                }
                Outcome::Lost => self.show(Some("Not answered".into())),
                Outcome::Unsure => {
                    reply.unsure();
                    self.show(Some("Sent, but Codex didn't say that it took it".into()));
                }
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
            For::Request { id, kind, .. } => {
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
                        if let Some(say) = say {
                            self.tell(&say).await;
                        }
                        Outcome::Taken(self.words(&result))
                    }
                    // The request is over, and nobody said how.
                    Ok(None) => Outcome::Unsure,
                    Err(_) => Outcome::Late(say),
                }
            }
            For::Passing { item, number, title } => {
                let Answer::Replies { replies } = answer else { return Outcome::Lost };
                let words = replies.iter().flat_map(|r| r.choices.iter().chain(&r.text));
                let words = words.cloned().collect::<Vec<_>>().join(", ");
                let text = asks::passing_reply(item, *number, title, &words);
                match self.steer(&text).await {
                    Ok(()) => Outcome::Taken(words),
                    Err(why) => Outcome::failed(&why),
                }
            }
            For::Plan => match answer {
                Answer::Allow { .. } => {
                    if let Err(outcome) = self.close_the_screens_question(answered).await {
                        return outcome;
                    }
                    if self.leave_plan_mode().await.is_err() {
                        return Outcome::Lost;
                    }
                    match self.steer(IMPLEMENT).await {
                        Ok(()) => Outcome::Taken("Allowed".into()),
                        Err(why) => Outcome::failed(&why),
                    }
                }
                Answer::Deny { say } => {
                    // With words or without: somebody could still say yes at the screen.
                    if let Err(outcome) = self.close_the_screens_question(answered).await {
                        return outcome;
                    }
                    // The no is given, whatever becomes of the words.
                    if let Some(say) = say.as_deref().filter(|say| !say.trim().is_empty()) {
                        self.tell(say).await;
                    }
                    Outcome::Taken("Denied".into())
                }
                _ => Outcome::Lost,
            },
            For::Sandbox { missing } => {
                let picked = |id: &str| {
                    matches!(answer, Answer::Replies { replies }
                        if replies.len() == 1 && replies[0].choices == [id])
                };
                if !picked(sandbox::SET_UP) {
                    // Only that answer is kept: anything else asks again another time.
                    if picked(sandbox::NOT_NOW) {
                        sandbox::decline();
                    }
                    return Outcome::Taken("Not now".into());
                }
                match sandbox::set_up(&self.shared, *missing).await {
                    Ok(()) => Outcome::Taken("Set up".into()),
                    Err(why) => Outcome::failed(&why),
                }
            }
        }
    }

    /// The screen still shows its own question about the plan, and an answer there would start the
    /// work a second time. Starting the screen again is the way to take the question back. Once
    /// the new one has the conversation, whatever was answered at the old one has arrived.
    async fn close_the_screens_question(
        &self,
        answered: &mut mpsc::UnboundedReceiver<Answered>,
    ) -> Result<(), Outcome> {
        let (out, thread, opened) = {
            let state = self.shared.state();
            let thread = state.thread.as_ref().map(|thread| thread.id.clone());
            (state.out.clone(), thread, state.opened)
        };
        let (Some(out), Some(thread)) = (out, thread) else { return Err(Outcome::Lost) };
        let restart = Down::Restart { resume: Some(thread) };
        if out.send(restart).await.is_err() || !self.shared.reopened(opened).await {
            return Err(Outcome::Lost);
        }
        match answered.try_recv() {
            Ok(got) if got.here => Err(Outcome::Desk(got.result)),
            // Another conversation is on the screen now.
            Err(mpsc::error::TryRecvError::Disconnected) => Err(Outcome::Lost),
            _ => Ok(()),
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

    /// What a person wanted Codex told along with their no. It goes to the conversation that
    /// asked, and the conversation shows it if it can't.
    async fn tell(&self, text: &str) {
        let asked = match &self.wanted {
            For::Request { thread, .. } => thread.clone(),
            _ => None,
        };
        let shown = self.shared.state().thread.as_ref().map(|thread| thread.id.clone());
        let told = match asked.filter(|asked| shown.as_ref() != Some(asked)) {
            Some(other) => {
                let input = json!([{ "type": "text", "text": text }]);
                let params = json!({ "threadId": other, "input": input });
                self.shared.call("turn/start", params).await.map(drop)
            }
            None => self.steer(text).await,
        };
        if let Err(why) = told {
            let what = match why.as_str() {
                UNHEARD => "Codex didn't say that it got what you wrote",
                _ => "Codex didn't get what you wrote",
            };
            let text = format!("{what}: {text}");
            self.cx.put(format!("{}-unsaid", self.ask), What::Note { text, bad: true });
        }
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

/// The questions that Codex asked in passing, each as an ask of its own, because the desk may
/// answer one and leave the others. With each, its number and title.
pub fn passing(item: &Value) -> Vec<(usize, String, AskWhat)> {
    let asked = item["questions"].as_array().into_iter().flatten().enumerate();
    asked
        .filter_map(|(number, question)| {
            let title = question["title"].as_str()?.to_owned();
            let choices = question["options"].as_array().into_iter().flatten();
            let choices = choices.filter_map(Value::as_str);
            let question = Question {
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
            };
            Some((number, title, AskWhat::Question { questions: vec![question] }))
        })
        .collect()
}
