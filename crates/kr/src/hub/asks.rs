// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What waits for a person. The first answer wins, and an answer always names its ask.
//!
//! The process that asks owns the ask: an agent's hook, or the module that talks to its API. It
//! makes the random id and keeps it when it has to connect again. This is only the list.

use super::{Hub, Who};
use crate::agents::no;
use kr_wire::{Answer, Ask, AskOver, Event, Got, Why};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::oneshot;
use tokio::time::timeout;

/// How long the agent has to take an answer before the phone hears that it didn't work.
const TAKE: Duration = Duration::from_secs(8);

/// An answer and who gave it. Call [`Reply::taken`] when the agent really has it.
pub struct Reply {
    pub answer: Answer,
    pub who: Who,
    taken: oneshot::Sender<()>,
}

impl Reply {
    /// Tells the phone that it worked. Dropping the reply tells it that it didn't.
    pub fn taken(self) {
        let _ = self.taken.send(());
    }
}

#[derive(Default)]
pub struct Asks {
    /// The sender is gone while an answer is on its way to the agent.
    open: BTreeMap<String, (Ask, Option<oneshot::Sender<Reply>>)>,
    /// How the last ones ended, for an answer that comes too late.
    over: Vec<(String, AskOver)>,
}

impl Asks {
    /// The one that has waited longest in this session.
    pub fn waiting(&self, session: &str) -> Option<&Ask> {
        self.open
            .values()
            .map(|(ask, _)| ask)
            .filter(|ask| ask.session == session)
            .min_by_key(|ask| ask.since)
    }

    pub fn open(&self) -> Vec<Ask> {
        let mut asks: Vec<Ask> = self.open.values().map(|(ask, _)| ask.clone()).collect();
        asks.sort_by_key(|ask| ask.since);
        asks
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
        self.hub.ask_dropped(&self.id);
    }
}

/// Ends an ask that is being answered, also when whoever answers stops waiting.
struct Ending<'a> {
    hub: &'a Hub,
    id: &'a str,
    over: AskOver,
}

impl Drop for Ending<'_> {
    fn drop(&mut self) {
        self.hub.ask_over(self.id, std::mem::replace(&mut self.over, AskOver::Gone));
    }
}

impl Hub {
    /// Puts something in front of the person on all their phones.
    pub fn ask(self: &Arc<Self>, ask: Ask) -> AskTicket {
        let (send, receive) = oneshot::channel();
        let id = ask.id.clone();
        let session = ask.session.clone();
        self.state().asks.open.insert(id.clone(), (ask.clone(), Some(send)));
        self.send(Event::Ask { ask });
        self.update(&session, |_| {});
        AskTicket { hub: self.clone(), id, reply: Some(receive) }
    }

    /// Whoever asked is done with it. If an answer is on its way to them, `answer` says how it
    /// ended: they have taken it, and may have dropped the ticket before it knows.
    fn ask_dropped(&self, id: &str) {
        if self.state().asks.open.get(id).is_some_and(|(_, asker)| asker.is_some()) {
            self.ask_over(id, AskOver::Gone);
        }
    }

    /// Only the first call for an ask counts.
    fn ask_over(&self, id: &str, over: AskOver) {
        let mut state = self.state();
        let Some((ask, _)) = state.asks.open.remove(id) else { return };
        state.asks.over.push((id.to_owned(), over.clone()));
        if state.asks.over.len() > 200 {
            state.asks.over.remove(0);
        }
        self.send(Event::AskOver { ask: id.to_owned(), over });
        drop(state);
        self.update(&ask.session, |_| {});
    }

    pub(super) async fn answer(&self, who: &Who, id: &str, answer: Answer) -> Got {
        let by = match who {
            Who::Phone { name, .. } => Some(name.clone()),
            Who::Here => None,
        };
        let over = AskOver::Answered { by, reply: in_words(&answer) };
        let Some(asker) = self.state().asks.open.get_mut(id).and_then(|(_, asker)| asker.take())
        else {
            return self.too_late(id);
        };
        let mut ending = Ending { hub: self, id, over: AskOver::Gone };
        let (taken, wait) = oneshot::channel();
        if asker.send(Reply { answer, who: who.clone(), taken }).is_ok()
            && matches!(timeout(TAKE, wait).await, Ok(Ok(())))
        {
            ending.over = over;
            return Got::Done;
        }
        no(Why::Gone, "It doesn't wait for an answer any more.")
    }

    fn too_late(&self, id: &str) -> Got {
        let state = self.state();
        if state.asks.open.contains_key(id) {
            return no(Why::AlreadyAnswered, "Somebody else is answering this right now.");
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

#[cfg(test)]
mod tests {
    use super::*;
    use kr_wire::{AskWhat, Machine, MachineSettings, Os};

    /// The asker is done with its ticket as soon as it has passed the answer on, before `answer`
    /// runs again. The other phones must still hear who answered.
    #[tokio::test(flavor = "current_thread")]
    async fn a_ticket_dropped_at_once_keeps_the_answer() {
        let machine = Machine {
            id: String::new(),
            name: "test".into(),
            os: Os::Linux,
            system: String::new(),
            version: String::new(),
            home: String::new(),
            can_show_windows: false,
            updating: false,
            settings: MachineSettings::default(),
        };
        let hub = Hub::new(machine);
        let (_, mut events) = hub.watch();
        let mut ticket = hub.ask(Ask {
            id: "a".into(),
            session: "s".into(),
            app: String::new(),
            app_name: String::new(),
            folder: String::new(),
            since: 0,
            what: AskWhat::Unknown,
        });
        let asker = tokio::spawn(async move {
            ticket.reply().await.expect("an answer").taken();
        });
        let got = hub.answer(&Who::Here, "a", Answer::Allow { always: None }).await;
        asker.await.unwrap();
        assert_eq!(got, Got::Done);
        let over = std::iter::from_fn(|| events.try_recv().ok()).find_map(|event| match event {
            Event::AskOver { over, .. } => Some(over),
            _ => None,
        });
        assert_eq!(over, Some(AskOver::Answered { by: None, reply: "Allowed".into() }));
    }
}
