// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What a plugin asks the person. It says what is asked and which files a yes would change; what a
//! phone shows of that, and whether all of it must have been seen first, is decided here.

use super::{Follower, talk};
use crate::change::{self, Files};
use crate::hub::{AskTicket, Reply};
use data_encoding::HEXLOWER;
use kr_plugin_api::talk as api;
use kr_plugin_api::{Event, Over, Taken};
use kr_wire::{Ask, AskWhat};
use std::sync::Arc;
use std::time::Duration;
use tokio::time::{Instant, sleep};

/// How long a new instance may take to ask again what the last one had asked.
const AGAIN: Duration = Duration::from_secs(10);

const CHANGED: &str = "The file changed. Look again.";

/// An ask that is open.
pub struct Asking {
    /// In the plugin's words, as its files are looked at once more when a yes comes.
    ask: api::Ask,
    /// The request of its instance that asked it last.
    pub of: u64,
    /// What the phones call it, and what they are shown.
    phones: String,
    shown: Vec<u8>,
    ticket: AskTicket,
    /// A phone's answer, on its way to the program since then.
    reply: Option<(Reply, Instant)>,
    /// The instance that asked it has ended, and the next one hasn't asked it again.
    left: bool,
    /// It reads differently by now, and a card for that is on its way in its place.
    changing: bool,
    /// How it ended meanwhile.
    ended: Option<Over>,
}

impl Asking {
    pub fn answered_at(&self) -> Option<Instant> {
        self.reply.as_ref().map(|(_, since)| *since)
    }

    /// Whether a person has answered what this hook asks.
    pub fn is_answer_to(&self, hook: &str) -> bool {
        self.reply.is_some() && self.ask.hook.as_deref() == Some(hook)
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

/// The whole lines that these edits change, as they are and as they will be.
fn edited(edits: &[api::Edit], folder: &str, files: &mut Files) -> String {
    let mut all = String::new();
    let several = edits.iter().any(|edit| edit.path != edits[0].path);
    for edit in edits {
        let path = change::resolved(&edit.path, folder);
        let (old, new) = (&edit.old, &edit.new);
        let diff = match change::whole_lines(&path, old, new, edit.every_place) {
            Some((old, new, same)) => {
                files.unshown |= !same;
                change::diff(&old, &new)
            }
            // A new file has nothing around it.
            None => {
                files.unshown |= !old.is_empty();
                change::diff(old, new)
            }
        };
        if several {
            let has = |other: char| diff.lines().filter(|line| !line.starts_with(other)).count();
            let (before, after) = (has('+'), has('-'));
            all += &format!("--- {path}\n+++ {path}\n@@ -1,{before} +1,{after} @@\n");
        }
        all += &diff;
        if !files.paths.contains(&path) {
            files.paths.push(path);
        }
    }
    all
}

impl Follower {
    /// What phones call this ask of the plugin's. Before it is asked, a name that only its row in the
    /// conversation has until then.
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

    /// Whether this request asked what is open now.
    pub(super) fn asked_as(&self, ask: &str, of: u64) -> bool {
        self.state().asks.get(ask).is_some_and(|open| open.of == of)
    }

    /// Puts it in front of the person, or changes the one that is there.
    pub(super) fn ask(self: &Arc<Self>, ask: api::Ask, of: u64) {
        let (card, shown) = self.card_of(&ask);
        let answer = {
            let mut state = self.state();
            match state.asks.get_mut(&ask.id).filter(|open| open.shown == shown) {
                None => None,
                // The last instance asked the same, and perhaps somebody has answered since.
                Some(open) => {
                    open.of = of;
                    let left = std::mem::take(&mut open.left);
                    open.ask.hook.clone_from(&ask.hook);
                    let reply = open.reply.as_ref().filter(|_| left);
                    Some(reply.and_then(|(reply, _)| talk::answer(&reply.answer)))
                }
            }
        };
        match answer {
            None => self.puts((ask, of), card, shown, None),
            Some(None) => {}
            Some(Some(answer)) => self.tell(Event::Answer { ask: ask.id, of, answer }),
        }
    }

    /// `say`: why the person is asked once more.
    fn puts(
        self: &Arc<Self>,
        (ask, of): (api::Ask, u64),
        mut card: Ask,
        shown: Vec<u8>,
        say: Option<&str>,
    ) {
        let refused = ask.hook.as_ref().and_then(|hook| self.state().refused.remove(hook));
        if let Some(why) = say.or(refused.as_deref()) {
            // Where the size of the change stands, which every view shows.
            card.changed = format!("{why} {}", card.changed).trim().to_owned();
        }
        // Nobody allows what they haven't seen: a question that reads differently is another, also
        // when a file changed while no `kr` was there to see it. One that reads the same has the
        // same name after a restart, so that a notification from before that still answers it.
        let mut phones = name(&[self.module.id.as_bytes(), ask.id.as_bytes(), &shown]);
        let row = self.phones_ask(&ask.id);
        // It is asked once more because its answer didn't arrive, and that answer is over.
        if self.state().asks.get(&ask.id).is_some_and(|before| before.shown == shown) {
            phones = name(&[row.as_bytes(), &shown]);
        }
        card.id.clone_from(&phones);
        let mut ticket = self.cx.put_ask(card);
        let answers = ticket.answers();
        let id = ask.id.clone();
        let (reply, left, changing, ended) = (None, false, false, None);
        let new = phones.clone();
        let open = Asking { ask, phones, shown, ticket, reply, left, changing, ended };
        let before = {
            let mut state = self.state();
            // The module has asked something else in its place meanwhile.
            if say.is_some() && state.asks.get(&id).is_none_or(|before| !before.changing) {
                return;
            }
            state.asks.insert(id.clone(), open)
        };
        self.cx.names_ask(&row, &new);
        // The desk was faster than the new card.
        if let Some(how) = before.and_then(|before| before.ended) {
            return self.unask(&id, how);
        }
        let follower = Arc::clone(self);
        self.runtime.spawn(async move {
            let Some(answers) = answers else { return };
            if let Ok(reply) = answers.await {
                follower.comes(id, reply).await;
            }
        });
    }

    /// A phone has answered.
    async fn comes(self: Arc<Self>, id: String, reply: Reply) {
        // A key, which nobody offered. Dropping it tells the phone that it didn't work.
        let Some(answer) = talk::answer(&reply.answer) else { return };
        // A yes is for what was on the screen: a file may have changed under it since.
        if !matches!(answer, api::Answer::Deny { .. }) {
            let open = |open: &Asking| ((open.ask.clone(), open.of), open.shown.clone());
            let Some((ask, shown)) = self.state().asks.get(&id).map(open) else { return };
            let follower = Arc::clone(&self);
            let look = move || {
                let (card, now) = follower.card_of(&ask.0);
                (ask, card, now)
            };
            // Reading files takes a moment.
            let Ok((ask, card, now)) = self.runtime.spawn_blocking(look).await else { return };
            {
                // The module may have changed or ended it meanwhile, and then this was for the last
                // one.
                let mut state = self.state();
                let open = state.asks.get_mut(&id).filter(|open| open.shown == shown);
                let Some(open) = open else { return };
                open.changing = now != shown;
            }
            if now != shown {
                reply.refused(CHANGED.to_owned());
                return self.puts(ask, card, now, Some(CHANGED));
            }
        }
        let (left, of) = match self.state().asks.get_mut(&id) {
            Some(open) => {
                open.reply = Some((reply, Instant::now()));
                (open.left, open.of)
            }
            None => return,
        };
        // The next instance gets it once it has asked the same.
        if !left {
            self.tell(Event::Answer { ask: id, of, answer });
        }
    }

    /// The ask as phones show it now, and all that a yes would be for.
    fn card_of(&self, ask: &api::Ask) -> (Ask, Vec<u8>) {
        let (mut what, partly) = talk::asks(ask.what.clone());
        let given = ask.files.clone().unwrap_or_default();
        let edits = given.edits.clone();
        let folder = ask.folder.clone().or_else(|| self.cx.info().map(|info| info.folder));
        let mut files = talk::changes(given);
        if let (AskWhat::Permission { diff, .. }, false) = (&mut what, edits.is_empty()) {
            *diff = Some(edited(&edits, folder.as_deref().unwrap_or_default(), &mut files));
        }
        let name = ask.name.as_deref().unwrap_or(self.module.name());
        let mut card = self.cx.change_ask(name, what, &files);
        self.module.id.clone_into(&mut card.app);
        card.partly_shown |= partly;
        if let Some(folder) = &ask.folder {
            card.folder.clone_from(folder);
        }
        // A file that is written whole may be another one by now, or one that wasn't there when the
        // card came. The card can't show it, so its number does.
        let whole = files.whole.as_deref() == Some("file");
        let stands: Vec<_> =
            files.paths.iter().filter(|_| whole).map(|path| change::stands(path)).collect();
        let all = (&card.what, card.partly_shown, card.see_first, &card.changed);
        let mut shown = serde_json::to_vec(&all).unwrap_or_default();
        shown.extend(format!("{stands:?}").as_bytes());
        (card, shown)
    }

    /// The instance has ended. What it asked stays on the phones for the next one, which gets the
    /// same hooks again.
    pub(super) fn leaves_asks(&self) {
        self.state().asks.values_mut().for_each(|ask| ask.left = true);
    }

    /// A new instance is there. What it hasn't asked again after a while is over.
    pub(super) fn expects_asks(self: &Arc<Self>) {
        if !self.state().asks.values().any(|ask| ask.left) {
            return;
        }
        let follower = Arc::clone(self);
        self.runtime.spawn(async move {
            sleep(AGAIN).await;
            let mut state = follower.state();
            let left: Vec<Asking> =
                state.asks.extract_if(|_, ask| ask.left).map(|(_, ask)| ask).collect();
            drop(state);
            drop(left);
        });
    }

    /// It is over without an answer of a phone.
    pub(super) fn unask(&self, ask: &str, how: Over) {
        let open = {
            let mut state = self.state();
            if let Some(open) = state.asks.get_mut(ask).filter(|open| open.changing) {
                open.ended.get_or_insert(how);
                return;
            }
            state.asks.remove(ask)
        };
        let Some(Asking { ticket, reply, .. }) = open else { return };
        match how {
            Over::Here { reply } => ticket.answered_here(reply),
            Over::Gone => drop(ticket),
        }
        // A phone that was too late hears who was faster, which is written down by now.
        drop(reply);
    }

    /// What became of the answer of a phone.
    pub(super) fn answered(self: &Arc<Self>, ask: &str, how: Taken) {
        let mut open = {
            // One that reads differently by now is another ask, which nobody has answered.
            let mut state = self.state();
            if state.asks.get(ask).is_none_or(|open| open.reply.is_none()) {
                return;
            }
            let Some(open) = state.asks.remove(ask) else { return };
            open
        };
        let Some((reply, _)) = open.reply.take() else { return };
        match how {
            // It can be answered once more, and whoever looks at it reads why.
            Taken::Refused { text, over: false } => {
                reply.refused(text.clone());
                let (card, shown) = self.card_of(&open.ask);
                let again = open.ask.clone();
                open.changing = true;
                self.state().asks.insert(ask.to_owned(), open);
                self.puts(again, card, shown, Some(&text));
            }
            Taken::Taken => reply.taken(),
            Taken::Unsure => reply.unsure(),
            // Not in words for people, so the phone hears what it hears of any that is over.
            Taken::Refused { text, .. } if text.is_empty() => drop(reply),
            Taken::Refused { text, .. } => {
                if let Some(hook) = open.ask.hook {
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
            (open.ask.hook.as_deref() == Some(hook)).then(|| ask.clone())
        };
        let left: Vec<String> = state.asks.iter().filter_map(of).collect();
        drop(state);
        for ask in left {
            self.unask(&ask, Over::Gone);
        }
    }
}
