// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What a plugin asks the person. It says what is asked and which files a yes would change; what a
//! phone shows of that, and whether all of it must have been seen first, is decided here.

use super::hooks::Waiting;
use super::{Follower, State, lock, people, talk};
use crate::change::{self, Files};
use crate::hub::{AskTicket, Reply};
use data_encoding::HEXLOWER;
use kr_plugin_api::talk as api;
use kr_plugin_api::{Event, Over, Taken, diff};
use kr_wire::{Ask, AskWhat};
use std::sync::Arc;
use std::time::Duration;
use tokio::time::{Instant, sleep};

/// How long a new instance may take to ask again what the last one had asked.
const AGAIN: Duration = Duration::from_secs(10);

const CHANGED: &str = "The file changed. Look again.";
const NOT_ARRIVED: &str = "Your answer didn't arrive. Look again.";
const PERHAPS: &str = "Your answer may not have arrived. Look again.";

/// An ask that is open.
pub struct Asking {
    /// In the plugin's words, as its files are looked at once more when a yes comes.
    ask: api::Ask,
    /// The request of its instance that asked it last.
    pub of: u64,
    /// What the phones call it, and all that a yes to it would be for.
    phones: String,
    shown: Vec<u8>,
    ticket: AskTicket,
    /// A phone's answer, on its way to the program since then.
    reply: Option<(Reply, Instant)>,
    /// An instance has that answer, and may have done something with it.
    given: bool,
    /// The instance that asked it ended then, and the next one hasn't asked it again.
    left: Option<Instant>,
    /// It reads differently by now, and a card for that is on its way in its place.
    changing: bool,
    /// How it ended meanwhile.
    ended: Option<Over>,
}

impl Asking {
    pub fn answered_at(&self) -> Option<Instant> {
        self.reply.as_ref().map(|(_, since)| *since)
    }

    /// Whether this hook waits for its answer.
    pub fn is_for(&self, hook: &str) -> bool {
        self.ask.hook.as_deref() == Some(hook)
    }

    /// Whether the instance that there is now asks it.
    pub fn is_asked(&self) -> bool {
        self.left.is_none()
    }
}

/// No instance will say what became of these. An answer that one has had may have done something, so
/// its phone doesn't hear that it came to nothing.
pub fn are_over(asks: impl IntoIterator<Item = Asking>) {
    for ask in asks {
        if let (Some((reply, _)), true) = (ask.reply, ask.given) {
            reply.unsure();
        }
    }
}

/// What becomes of a question that a module asks.
enum Asked {
    New,
    /// It is open already.
    Same,
    /// Somebody has answered it while no instance was there to hear it.
    Answered(api::Answer),
    /// Its answer got lost, so it is asked once more, with this in front.
    Again(&'static str),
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
                diff::change(&old, &new)
            }
            // A new file has nothing around it.
            None => {
                files.unshown |= !old.is_empty();
                diff::change(old, new)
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
            false => name(&[self.module().id.as_bytes(), ask.as_bytes()]),
        }
    }

    /// Whether this request asked what is open now.
    pub(super) fn asked_as(&self, ask: &str, of: u64) -> bool {
        self.state().asks.get(ask).is_some_and(|open| open.of == of)
    }

    /// Puts it in front of the person, or changes the one that is there. `of`: the request.
    pub(super) fn ask(self: &Arc<Self>, ask: api::Ask, of: u64) {
        let (card, shown) = self.card_of(&ask);
        match self.asks_as_before(&ask, of, &shown) {
            Asked::New => self.puts((ask, of), card, shown, None),
            Asked::Same => {}
            Asked::Answered(answer) => self.tell(Event::Answer { ask: ask.id, of, answer }),
            Asked::Again(why) => self.puts((ask, of), card, shown, Some(why)),
        }
    }

    /// The last instance may have asked the same, and somebody may have answered since.
    fn asks_as_before(&self, ask: &api::Ask, of: u64, shown: &[u8]) -> Asked {
        let state = &mut *self.state();
        let Some(open) = state.asks.get_mut(&ask.id).filter(|open| open.shown == shown) else {
            return Asked::New;
        };
        open.of = of;
        if open.left.take().is_none() {
            return Asked::Same;
        }
        let Some((reply, since)) = open.reply.take() else { return Asked::Same };
        // While its hook still waits, nothing has come of the answer.
        let hook = ask.hook.as_ref().and_then(|hook| state.hooks.get(hook));
        if open.given && !hook.is_some_and(Waiting::is_open) {
            open.changing = true;
            reply.unsure();
            return Asked::Again(PERHAPS);
        }
        match talk::answer(&reply.answer).filter(|_| since.elapsed() < people::TO_A_QUESTION) {
            Some(answer) => {
                (open.reply, open.given) = (Some((reply, since)), true);
                Asked::Answered(answer)
            }
            // The phone has given up by now.
            None => {
                open.changing = true;
                reply.refused(NOT_ARRIVED.to_owned());
                Asked::Again(NOT_ARRIVED)
            }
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
        let mut phones = name(&[self.module().id.as_bytes(), ask.id.as_bytes(), &shown]);
        let row = self.phones_ask(&ask.id);
        // It is asked once more because its answer didn't arrive, and that answer is over.
        if self.state().asks.get(&ask.id).is_some_and(|before| before.shown == shown) {
            phones = name(&[row.as_bytes(), &shown]);
        }
        card.id.clone_from(&phones);
        let mut ticket = self.cx.put_ask(card);
        ticket.id().clone_into(&mut phones);
        let answers = ticket.answers();
        let id = ask.id.clone();
        let new = phones.clone();
        let mut open = Asking {
            ask,
            of,
            phones,
            shown,
            ticket,
            reply: None,
            given: false,
            left: None,
            changing: false,
            ended: None,
        };
        let before = {
            let mut state = self.state();
            if say.is_some() {
                // The module has asked something else in its place meanwhile.
                let before = state.asks.get(&id).filter(|before| before.changing);
                let Some(before) = before else { return };
                open.left = before.left;
            }
            state.asks.insert(id.clone(), open)
        };
        self.cx.names_ask(&row, &new);
        if let Some(before) = before {
            // It was given to what was asked before, and the module lets it go too.
            if let Some((reply, _)) = before.reply {
                reply.refused("The question changed. Look again.".to_owned());
            }
            // The desk was faster than the new card.
            if let Some(how) = before.ended {
                return self.unask(&id, how);
            }
        }
        let follower = Arc::clone(self);
        self.runtime.spawn(async move {
            let Some(answers) = answers else { return };
            if let Ok(reply) = answers.await {
                follower.comes(id, new, reply).await;
            }
        });
    }

    /// A phone has answered the card that phones call `phones`. The module may have put another one
    /// in its place meanwhile, under the same id, and nobody has answered that.
    async fn comes(self: Arc<Self>, id: String, phones: String, reply: Reply) {
        let since = Instant::now();
        // A key, which nobody offered. Dropping it tells the phone that it didn't work.
        let Some(answer) = talk::answer(&reply.answer) else { return };
        // A yes is for what was on the screen: a file may have changed under it since.
        if !matches!(answer, api::Answer::Deny { .. }) {
            let open = |open: &Asking| {
                (open.phones == phones).then(|| ((open.ask.clone(), open.of), open.shown.clone()))
            };
            let ask = self.state().asks.get(&id).and_then(open);
            let Some((ask, shown)) = ask else { return self.came_late(reply) };
            let follower = Arc::clone(&self);
            let look = move || {
                let (card, now) = follower.card_of(&ask.0);
                (ask, card, now)
            };
            // Reading files takes a moment.
            let Ok((ask, card, now)) = self.runtime.spawn_blocking(look).await else { return };
            {
                let mut state = self.state();
                let open = state.asks.get_mut(&id).filter(|open| open.phones == phones);
                let Some(open) = open else {
                    drop(state);
                    return self.came_late(reply);
                };
                open.changing = now != shown;
            }
            if now != shown {
                reply.refused(CHANGED.to_owned());
                return self.puts(ask, card, now, Some(CHANGED));
            }
        }
        let (left, of) = {
            let mut state = self.state();
            let open = state.asks.get_mut(&id).filter(|open| open.phones == phones);
            let Some(open) = open else {
                drop(state);
                return self.came_late(reply);
            };
            (open.reply, open.given) = (Some((reply, since)), open.left.is_none());
            (open.left, open.of)
        };
        // The next instance gets it once it has asked the same.
        if left.is_none() {
            self.tell(Event::Answer { ask: id, of, answer });
        }
    }

    /// Its phone hears who was faster, as soon as that is written down.
    fn came_late(&self, reply: Reply) {
        drop(lock(&self.unasking));
        drop(reply);
    }

    /// The ask as phones show it now, and all that a yes would be for.
    fn card_of(&self, ask: &api::Ask) -> (Ask, Vec<u8>) {
        let (mut what, partly) = talk::asks(ask.what.clone());
        let given = ask.files.clone().unwrap_or_default();
        let edits = given.edits.clone();
        let folder = ask.folder.as_ref().unwrap_or(&self.folder);
        let mut files = talk::changes(given);
        if let (AskWhat::Permission { diff, .. }, false) = (&mut what, edits.is_empty()) {
            *diff = Some(edited(&edits, folder, &mut files));
        }
        let module = self.module();
        let name = ask.name.as_deref().unwrap_or(module.name());
        // A program goes to other folders by itself, so what it changes is looked at from where the
        // person started it, and a yes is shown under the one where it does its work.
        let mut card = self.cx.change_ask(name, what, &files, Some(&self.folder));
        module.id.clone_into(&mut card.app);
        card.partly_shown |= partly;
        card.folder.clone_from(folder);
        // A file that is written whole may be another one by now, or one that wasn't there when the
        // card came. The card can't show it, so its number does.
        let whole = files.whole.is_some();
        let stands: Vec<_> =
            files.paths.iter().filter(|_| whole).map(|path| change::stands(path)).collect();
        let all = (&card.what, card.partly_shown, card.see_first, &card.changed);
        let mut shown = serde_json::to_vec(&all).unwrap_or_default();
        // Another hook is another question, even if it reads the same.
        let rest = (&ask.hook, &ask.name, folder, &files, stands);
        shown.extend(format!("{rest:?}").as_bytes());
        (card, shown)
    }

    /// The instance has ended. What it asked stays on the phones for the next one, which gets the
    /// same hooks again.
    pub(super) fn leaves_asks(&self) {
        let now = Some(Instant::now());
        self.state().asks.values_mut().for_each(|ask| ask.left = now);
    }

    /// A new instance is there. What it hasn't asked again after a while is over. What a hook waits
    /// for goes with that hook, which has more time.
    pub(super) fn expects_asks(self: &Arc<Self>) {
        if !self.state().asks.values().any(|ask| ask.left.is_some()) {
            return;
        }
        let (follower, came) = (Arc::clone(self), Instant::now());
        self.runtime.spawn(async move {
            sleep(AGAIN).await;
            let mut state = follower.state();
            let State { asks, hooks, .. } = &mut *state;
            let over = |ask: &Asking| {
                // Those that this one left itself meanwhile wait for the one after it.
                ask.left.is_some_and(|left| left <= came)
                    && !ask.ask.hook.as_ref().is_some_and(|hook| hooks.contains_key(hook))
            };
            let left: Vec<Asking> =
                asks.extract_if(|_, ask| over(ask)).map(|(_, ask)| ask).collect();
            drop(state);
            are_over(left);
        });
    }

    /// It is over without an answer of a phone.
    pub(super) fn unask(&self, ask: &str, how: Over) {
        let unasking = lock(&self.unasking);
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
        drop(unasking);
        // A phone that was too late hears who was faster, which is written down by now.
        drop(reply);
    }

    /// What became of the answer to what this request asked. If that isn't what is asked now, its
    /// phone has heard so.
    pub(super) fn answered_as(self: &Arc<Self>, (ask, of): &(String, u64), how: Taken) {
        if self.asked_as(ask, *of) {
            self.answered(ask, how);
        }
    }

    /// What became of the answer of a phone.
    fn answered(self: &Arc<Self>, ask: &str, how: Taken) {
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
                let again = (open.ask.clone(), open.of);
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
        let of = |(ask, open): (&String, &Asking)| open.is_for(hook).then(|| ask.clone());
        let left: Vec<String> = state.asks.iter().filter_map(of).collect();
        drop(state);
        for ask in left {
            self.unask(&ask, Over::Gone);
        }
    }
}
