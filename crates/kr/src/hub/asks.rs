// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What waits for a person. The first answer wins, and an answer always names its ask.

use super::{Hub, Who};
use kr_wire::{Answer, Ask, AskOver, Event, Failure, Got, Why};
use std::collections::BTreeMap;
use std::sync::Arc;
use tokio::sync::oneshot;

/// An answer and who gave it.
pub struct Reply {
    pub answer: Answer,
    pub who: Who,
}

#[derive(Default)]
pub struct Asks {
    open: BTreeMap<String, (Ask, oneshot::Sender<Reply>)>,
    /// How the last ones ended, for an answer that comes too late.
    over: Vec<(String, AskOver)>,
}

impl Asks {
    pub fn open(&self) -> Vec<Ask> {
        let mut asks: Vec<Ask> = self.open.values().map(|(ask, _)| ask.clone()).collect();
        asks.sort_by_key(|ask| ask.since);
        asks
    }

    fn close(&mut self, id: &str, over: AskOver) -> Option<oneshot::Sender<Reply>> {
        let (_, reply) = self.open.remove(id)?;
        self.over.push((id.to_owned(), over));
        if self.over.len() > 200 {
            self.over.remove(0);
        }
        Some(reply)
    }
}

/// An open ask, held by the module that asked. Dropping it takes the ask back from every phone.
pub struct AskTicket {
    hub: Arc<Hub>,
    id: String,
    reply: Option<oneshot::Receiver<Reply>>,
}

impl AskTicket {
    /// Waits for the first answer from a phone or from `kr`.
    pub async fn reply(&mut self) -> Option<Reply> {
        let reply = self.reply.as_mut()?.await.ok();
        self.reply = None;
        reply
    }

    /// The person answered in the program itself.
    pub fn answered_here(self, reply: impl Into<String>) {
        self.hub.ask_over(&self.id, AskOver::Answered { by: None, reply: reply.into() });
    }
}

impl Drop for AskTicket {
    fn drop(&mut self) {
        self.hub.ask_over(&self.id, AskOver::Gone);
    }
}

impl Hub {
    /// Puts something in front of the person on all their phones.
    pub fn ask(self: &Arc<Self>, ask: Ask) -> AskTicket {
        let (send, receive) = oneshot::channel();
        let id = ask.id.clone();
        self.state().asks.open.insert(id.clone(), (ask.clone(), send));
        self.send(Event::Ask { ask });
        AskTicket { hub: self.clone(), id, reply: Some(receive) }
    }

    fn ask_over(&self, id: &str, over: AskOver) {
        if self.state().asks.close(id, over.clone()).is_some() {
            self.send(Event::AskOver { ask: id.to_owned(), over });
        }
    }

    pub(super) fn answer(&self, who: &Who, id: &str, answer: Answer) -> Got {
        let by = match who {
            Who::Phone { name, .. } => Some(name.clone()),
            Who::Here => None,
        };
        let over = AskOver::Answered { by, reply: in_words(&answer) };
        let mut state = self.state();
        if let Some(reply) = state.asks.close(id, over.clone()) {
            drop(state);
            let taken = reply.send(Reply { answer, who: who.clone() }).is_ok();
            self.send(Event::AskOver { ask: id.to_owned(), over });
            if taken {
                return Got::Done;
            }
            return no(Why::Gone, "It doesn't wait for an answer any more.");
        }
        match state.asks.over.iter().rev().find(|(old, _)| old == id) {
            Some((_, AskOver::Answered { by, reply })) => {
                let by = by.as_deref().unwrap_or("somebody at the computer");
                no(Why::AlreadyAnswered, &format!("Already answered by {by}: {reply}."))
            }
            _ => no(Why::Gone, "It doesn't wait for an answer any more."),
        }
    }
}

fn no(why: Why, text: &str) -> Got {
    Got::No { failure: Failure { why, text: text.to_owned() } }
}

fn in_words(answer: &Answer) -> String {
    match answer {
        Answer::Allow { always: None } => "Allowed".into(),
        Answer::Allow { always: Some(_) } => "Always allowed".into(),
        Answer::Deny { .. } => "Denied".into(),
        Answer::Replies { replies } => replies
            .iter()
            .flat_map(|reply| reply.choices.iter().chain(&reply.text))
            .cloned()
            .collect::<Vec<_>>()
            .join(", "),
        Answer::Unknown => String::new(),
    }
}
