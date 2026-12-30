// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What a plugin asks the person. It says what is asked and which files a yes would change; what a
//! phone shows of that, and whether all of it must have been seen first, is decided here.

use super::{Follower, talk};
use crate::change::Files;
use crate::hub::{AskTicket, Reply};
use data_encoding::HEXLOWER;
use kr_plugin_api::{Event, Over, Taken};
use kr_wire::{Ask, AskWhat};
use std::sync::Arc;
use tokio::time::Instant;

/// An ask that is open.
pub struct Asking {
    /// What the phones call it, and what they are shown.
    phones: String,
    shown: Vec<u8>,
    hook: Option<String>,
    ticket: AskTicket,
    /// A phone's answer, on its way to the program since then.
    reply: Option<(Reply, Instant)>,
}

impl Asking {
    pub fn answered_at(&self) -> Option<Instant> {
        self.reply.as_ref().map(|(_, since)| *since)
    }

    /// Whether a person has answered what this hook asks.
    pub fn is_answer_to(&self, hook: &str) -> bool {
        self.reply.is_some() && self.hook.as_deref() == Some(hook)
    }
}

/// The name of an ask for phones: 32 hex digits, so that it goes into a push as it is.
fn name(parts: &[&[u8]]) -> String {
    let mut all = Vec::new();
    for part in parts {
        all.extend((part.len() as u64).to_le_bytes());
        all.extend_from_slice(part);
    }
    let digest = ring::digest::digest(&ring::digest::SHA256, &all);
    HEXLOWER.encode(&digest.as_ref()[..16])
}

impl Follower {
    /// What phones call this ask of the plugin's.
    pub(super) fn phones_ask(&self, ask: &str) -> String {
        if let Some(open) = self.state().asks.get(ask) {
            return open.phones.clone();
        }
        // The id of a hook is one already.
        let ready = ask.len() == 32
            && ask.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte));
        match ready {
            true => ask.to_owned(),
            false => name(&[self.module.id.as_bytes(), ask.as_bytes()]),
        }
    }

    /// Puts it in front of the person, or changes the one that is there.
    pub(super) fn ask(self: &Arc<Self>, ask: kr_plugin_api::talk::Ask) {
        let (what, partly) = talk::asks(ask.what);
        let files = ask.files.map(talk::changes).unwrap_or_default();
        let mut card = self.card_of(ask.name.as_deref(), what, &files);
        card.partly_shown |= partly;
        if let Some(folder) = ask.folder {
            card.folder = folder;
        }
        let refused = ask.hook.as_ref().and_then(|hook| self.state().refused.remove(hook));
        if let Some(why) = refused {
            // Where the size of the change stands, which every view shows.
            card.changed = format!("{why} {}", card.changed).trim().to_owned();
        }
        let mut phones = self.phones_ask(&ask.id);
        let shown = serde_json::to_vec(&(&card.what, &card.changed)).unwrap_or_default();
        if self.state().asks.get(&ask.id).is_some_and(|open| open.shown == shown) {
            return;
        }
        let before = self.state().asks.remove(&ask.id);
        if let Some(before) = before {
            // Nobody allows what they haven't seen: a question that reads differently is another.
            phones = name(&[before.phones.as_bytes(), &shown]);
        }
        card.id.clone_from(&phones);
        let mut ticket = self.cx.put_ask(card);
        let answers = ticket.answers();
        let open = Asking { phones, shown, hook: ask.hook, ticket, reply: None };
        self.state().asks.insert(ask.id.clone(), open);
        let follower = Arc::clone(self);
        self.runtime.spawn(async move {
            let Some(reply) = (match answers {
                Some(answers) => answers.await.ok(),
                None => None,
            }) else {
                return;
            };
            // A key, which nobody offered. Dropping it tells the phone that it didn't work.
            let Some(answer) = talk::answer(&reply.answer) else { return };
            match follower.state().asks.get_mut(&ask.id) {
                Some(open) => open.reply = Some((reply, Instant::now())),
                None => return,
            }
            follower.tell(Event::Answer { ask: ask.id, answer });
        });
    }

    fn card_of(&self, name: Option<&str>, what: AskWhat, files: &Files) -> Ask {
        let mut card = self.cx.change_ask(name.unwrap_or(self.module.name()), what, files);
        self.module.id.clone_into(&mut card.app);
        card
    }

    /// It is over without an answer of a phone.
    pub(super) fn unask(&self, ask: &str, how: Over) {
        let Some(open) = self.state().asks.remove(ask) else { return };
        let Asking { ticket, reply, .. } = open;
        match how {
            Over::Here { reply } => ticket.answered_here(reply),
            Over::Gone => drop(ticket),
        }
        // A phone that was too late hears who was faster, which is written down by now.
        drop(reply);
    }

    /// What became of the answer of a phone.
    pub(super) fn answered(&self, ask: &str, how: Taken) {
        let Some(open) = self.state().asks.remove(ask) else { return };
        let Some((reply, _)) = open.reply else { return };
        match how {
            Taken::Taken => reply.taken(),
            Taken::Unsure => reply.unsure(),
            // Not in words for people, so the phone hears what it hears of any that is over.
            Taken::Refused { text, .. } if text.is_empty() => drop(reply),
            Taken::Refused { text, .. } => {
                if let Some(hook) = open.hook {
                    self.state().refused.insert(hook, text.clone());
                }
                reply.refused(text);
            }
        }
    }

    /// The hook is gone, and so is what it asked.
    pub(super) fn asks_without(&self, hook: &str) {
        let mut state = self.state();
        state.refused.remove(hook);
        let of = |(ask, open): (&String, &Asking)| {
            (open.hook.as_deref() == Some(hook)).then(|| ask.clone())
        };
        let left: Vec<String> = state.asks.iter().filter_map(of).collect();
        drop(state);
        for ask in left {
            self.unask(&ask, Over::Gone);
        }
    }
}
