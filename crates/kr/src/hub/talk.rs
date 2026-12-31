// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The conversation of one session: items by id, in order, each with a revision.

use crate::hub::question::Question;
use crate::hub::shell::SHELL_LINES;
use kr_wire::{Event, FileRef, Item, What};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

/// Older items are dropped. An agent's transcript still has them.
const KEEP: usize = 2000;
/// What a long output or a long text of an older item comes down to when there is no room for it
/// all. A long diff goes altogether. Long is more than twice this, so that cutting always saves.
const SHORT: usize = 500;
/// A message to be sent that takes more than this, with its files, goes before anything else.
const LARGE: usize = 2 << 20;
/// Where something was cut off.
const MARK: &str = "…";
/// How many a phone gets at once when it opens a session.
const FIRST: usize = 120;
/// What one answer to a phone carries at most, well within a frame.
const PAGE: usize = 4 * 1024 * 1024;

#[derive(Clone, Serialize, Deserialize)]
pub struct Talk {
    epoch: String,
    rev: u64,
    place: u64,
    /// Ordered by `place`.
    items: Vec<Item>,
    /// The highest revision of the items that are gone, or 0 when none is.
    #[serde(default)]
    gone: u64,
    /// What it takes to send each message that waits, by the id of its row.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    queued: BTreeMap<String, Queued>,
    /// The messages that were on their way and wait no more. What the holder has of the session may
    /// still say that they wait, so they count as sent until it has something newer.
    #[serde(skip)]
    taken: Vec<String>,
    /// The last question that a turn ended on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question: Option<Question>,
}

/// A message from a phone that waits its turn, or that a stop held back. It is kept with the
/// conversation, so that it lasts as long as its row, over restarts of the main process too.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Queued {
    /// The conversation that it was written for, in the agent's own terms. It goes to no other.
    pub conversation: String,
    /// What its row shows.
    pub text: String,
    pub files: Vec<FileRef>,
    /// What the agent's module gives the agent to send it.
    #[serde(default)]
    pub send: Value,
    /// The agent may have it already: a stop doesn't hold it by itself, and nobody sends it again.
    #[serde(default)]
    pub sent: bool,
    /// A person sent it from its row, which said that it was held. What the holder has of the
    /// session may still say so.
    #[serde(skip)]
    pub claimed: bool,
    /// It has no row yet, because the agent may take it at once. This is the time that its row says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shows: Option<u64>,
    /// Whose instance put it there. None for a line for the shell.
    #[serde(default)]
    pub of: Option<Owner>,
}

/// The process that a waiting message is for, as two of the same program can have the same
/// conversation: one that is suspended and one that went on with it.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Owner {
    /// Empty where only the program itself can tell whether it knows the conversation: a version
    /// from before plugins held it back, and didn't say for which one.
    // Remove this once no version from before plugins is updated any more.
    pub plugin: String,
    pub pid: u32,
    pub started: u64,
}

impl Owner {
    pub fn is(&self, other: &Owner) -> bool {
        (self.pid, self.started) == (other.pid, other.started)
    }

    /// Whether this process may have what was the other's.
    pub fn may_follow(&self, other: &Owner) -> bool {
        let same = other.plugin.is_empty() || other.plugin == self.plugin;
        self.is(other) || same && !other.is_there()
    }

    /// Whether it still runs, suspended or not.
    pub fn is_there(&self) -> bool {
        kr_hold::started(self.pid).is_some_and(|started| started == self.started)
    }
}

impl Queued {
    pub fn row(&self, queued: bool, held: bool) -> What {
        What::Said { text: self.text.clone(), files: self.files.clone(), queued, held }
    }
}

fn is_held(item: &Item) -> bool {
    matches!(item.what, What::Said { held: true, .. })
}

/// Why "Send" does nothing for a message that was meant for another conversation.
pub const ELSEWHERE: &str = "That message was written in another conversation, so it wasn't sent.";

/// What a row says of a message whose files a save had to give up.
const TOO_LARGE: &str = "A queued message was too large to keep. Send it again.";

/// A row that says something which is nowhere else, or may be: what waits can be with the agent.
fn only_here(item: &Item) -> bool {
    match &item.what {
        What::Said { queued, .. } => *queued,
        What::Note { text, .. } => text == TOO_LARGE,
        _ => false,
    }
}

impl Talk {
    /// `epoch` is new whenever revisions start again, for example after the main process restarted
    /// and couldn't read the old ones back.
    pub fn new(epoch: String) -> Talk {
        let (items, queued) = (Vec::new(), BTreeMap::new());
        Talk { epoch, rev: 0, place: 0, items, gone: 0, queued, taken: Vec::new(), question: None }
    }

    /// Goes on after the main process restarted. A phone may have revisions and places that were not
    /// saved, so the next ones must be higher than any of them.
    pub fn resume(&mut self) {
        self.rev += 1 << 32;
        self.place += 1 << 32;
        // Whoever was to show these is gone.
        let hidden = self.queued.iter().filter(|(_, message)| message.shows.is_some());
        for id in hidden.map(|(id, _)| id.clone()).collect::<Vec<_>>() {
            self.show_waiting("", &id);
        }
    }

    /// The same items as a new conversation, after some that came in between were lost.
    pub fn again(mut self, epoch: String) -> Talk {
        self.epoch = epoch;
        self
    }

    /// For when it is `over` bytes too big to keep with the session. A message that waits with
    /// large files goes first. Then long outputs and diffs, from the oldest item on and only as far
    /// as needed, but never of the items that a phone gets at once: every message stays. When that
    /// isn't enough, the oldest half of all but what waits or is held goes, and last of all that.
    /// Nothing when there is nothing left to give up.
    pub fn smaller(mut self, over: usize) -> Option<Talk> {
        if self.let_go(LARGE, over) {
            return Some(self);
        }
        let old = self.items.len().saturating_sub(FIRST);
        let mut saved = 0;
        for item in &mut self.items[..old] {
            if saved >= over {
                break;
            }
            saved += shorten(&mut item.what);
        }
        if saved > 0 {
            return Some(self);
        }
        // What waits or is held can be sent or deleted only at its row, and may be the only copy: the
        // rest of the conversation goes first, which an agent's transcript still has.
        let rest = self.items.iter().filter(|item| !only_here(item)).count();
        if rest == 0 {
            if self.let_go(0, over) {
                return Some(self);
            }
            if self.items.is_empty() {
                // What waits in the agent's own queue goes last, when there is nothing else.
                let any = !self.queued.is_empty();
                self.queued.clear();
                return any.then_some(self);
            }
        }
        let mut drop = if rest == 0 { self.items.len() } else { rest }.div_ceil(2);
        let mut gone = self.gone;
        self.items.retain(|item| {
            let goes = drop > 0 && (rest == 0 || !only_here(item));
            if goes {
                drop -= 1;
                gone = gone.max(item.rev);
            }
            !goes
        });
        self.gone = gone;
        Some(self)
    }

    /// Gives up what is kept to send of the messages that take more than `over`, until `wanted`
    /// bytes are free: no save is ever to be stopped by them. One that was sent may be in the
    /// agent's queue too, so it goes before one that is only here, and then the largest first.
    fn let_go(&mut self, over: usize, wanted: usize) -> bool {
        let long = |value: &Value| serde_json::to_string(value).map_or(0, |json| json.len());
        let mut freed = 0;
        while freed < wanted {
            let row = |id: &str| self.items.iter().position(|item| item.id == id);
            let kept = self.queued.iter().filter(|(_, message)| !message.send.is_null());
            let sizes = kept.map(|(id, message)| (message.sent, long(&message.send), id));
            let next = sizes.filter(|(_, size, _)| *size > over).max();
            let Some((sent, size, id)) = next else { break };
            let (id, at) = (id.clone(), row(id).filter(|_| !sent));
            freed += size;
            match at {
                // What wasn't sent is nowhere else, so its row says that it is gone. Its number
                // is past all that a phone can have seen before the next start. Its words and
                // those of its row go with it.
                Some(at) => {
                    freed += self.queued.remove(&id).map_or(0, |gone| 2 * gone.text.len());
                    self.resume();
                    let what = What::Note { text: TOO_LARGE.to_owned(), bad: true };
                    (self.items[at].rev, self.items[at].what) = (self.rev, what);
                }
                // It stays known, so that a stop finds it in the agent's queue.
                None => {
                    if let Some(message) = self.queued.get_mut(&id) {
                        message.send = Value::Null;
                    }
                }
            }
        }
        freed > 0
    }

    /// Adds an item, or replaces the one with the same id in its old place. A message that waited
    /// takes its place where the agent took it: after what was being done when it was said.
    pub fn put(&mut self, session: &str, mut item: Item) -> Event {
        self.rev += 1;
        item.rev = self.rev;
        // Taken by the agent, or turned into something else: there is nothing left to send.
        if !matches!(item.what, What::Said { queued: true, .. }) {
            self.forget(&item.id);
        }
        if matches!(item.what, What::Said { queued: false, .. }) {
            self.items.retain(|old| {
                old.id != item.id || !matches!(old.what, What::Said { queued: true, .. })
            });
        }
        match self.items.iter_mut().rev().find(|old| old.id == item.id) {
            Some(old) => {
                item.place = old.place;
                // A question is over before its row says how it ended, and by then only the row
                // still knows the name of its card.
                if let (What::Asked { ask, reply: Some(_), .. }, What::Asked { ask: card, .. }) =
                    (&mut item.what, &old.what)
                {
                    ask.clone_from(card);
                }
                *old = item.clone();
            }
            None => {
                self.place += 1;
                item.place = self.place;
                self.items.push(item.clone());
                if self.items.len() > KEEP {
                    let oldest = self.items.iter().position(|item| !is_held(item));
                    let dropped = self.items.remove(oldest.unwrap_or(0));
                    self.gone = self.gone.max(dropped.rev);
                }
            }
        }
        Event::Items {
            session: session.to_owned(),
            epoch: self.epoch.clone(),
            fresh: false,
            older: false,
            items: vec![item],
        }
    }

    /// What the row of this id holds, waiting or held back.
    pub fn message(&self, id: &str) -> Option<Queued> {
        self.queued.get(id).cloned()
    }

    pub fn queue(&mut self, id: &str, message: Queued) {
        let claimed = self.queued.get(id).is_some_and(|before| before.claimed);
        self.queued.insert(id.to_owned(), Queued { claimed, ..message });
    }

    /// Its row, once it has waited for a moment.
    pub fn show_waiting(&mut self, session: &str, id: &str) -> Option<Event> {
        let message = self.queued.get_mut(id)?;
        let at = message.shows.take()?;
        let what = message.row(true, false);
        Some(self.set_row(session, id, what, Some(at)))
    }

    /// It is on its way to the agent, or isn't after all.
    pub fn sending(&mut self, id: &str, sent: bool) -> bool {
        self.queued.get_mut(id).map(|message| message.sent = sent).is_some()
    }

    /// After another main process, which left the list of those that were on their way. One from before
    /// plugins leaves that list as it was, and marks none of its own as sent. So the list goes first:
    /// it says nothing of those. True if there were any, and then the list has to be made anew.
    // Remove this once no version from before plugins is updated any more.
    pub fn taken_over(&mut self, sent: &[String], front: &Owner) -> bool {
        self.were_sending(sent);
        self.all_owned(front)
    }

    /// These were on their way when the last main process ended, and no others. What was saved with
    /// the session may be older: another one was held since then, or never went out.
    fn were_sending(&mut self, sent: &[String]) {
        let others = self.queued.iter().filter(|(id, message)| message.sent && !sent.contains(id));
        for id in others.map(|(id, _)| id.clone()).collect::<Vec<_>>() {
            self.hold("", &id);
        }
        sent.iter().for_each(|id| self.was_sending(id));
    }

    /// Its row may be older than that and say that it is held, and a person who sends it from there
    /// would send it twice.
    fn was_sending(&mut self, id: &str) {
        let held = self.item(id).is_some_and(is_held);
        // What a version from before plugins says of its own is newer than the list.
        let message = self.queued.get_mut(id).filter(|message| message.of.is_some());
        let Some(message) = message else { return };
        message.sent = true;
        if held {
            let what = message.row(true, false);
            self.set_row("", id, what, None);
        }
    }

    /// This message is this process's from now on. `was`: whose it was at the last look, as two
    /// may want it at the same time.
    pub fn owned(&mut self, id: &str, was: &Owner, by: &Owner) -> bool {
        let of = self.queued.get_mut(id).and_then(|message| message.of.as_mut());
        let of = of.filter(|of| of.is(was));
        of.map(|of| (of.pid, of.started) = (by.pid, by.started)).is_some()
    }

    /// The process that it belongs to begins to send it. False if that has begun before, and where a
    /// stop holds it: only one may send it.
    pub fn begins(&mut self, id: &str, by: &Owner) -> bool {
        let held = self.item(id).is_some_and(is_held);
        let is_by = |message: &Queued| message.of.as_ref().is_some_and(|of| of.is(by));
        let ours = |message: &&mut Queued| is_by(message) && !message.sent;
        let message = self.queued.get_mut(id).filter(|_| !held).filter(ours);
        message.map(|message| message.sent = true).is_some()
    }

    /// Those from before plugins are this process's, which was in front then, and it may have them:
    /// that version didn't say so. One that is held may be of one that had ended. The shell's lines
    /// are its own. True if there were any.
    fn all_owned(&mut self, by: &Owner) -> bool {
        let held: Vec<String> =
            self.items.iter().filter(|item| is_held(item)).map(|item| item.id.clone()).collect();
        let mut any = false;
        for (id, one) in &mut self.queued {
            if one.of.is_none() && one.conversation != SHELL_LINES {
                any = true;
                one.sent = !held.contains(id);
                let plugin = if one.sent { by.plugin.clone() } else { String::new() };
                one.of = Some(Owner { plugin, ..*by });
            }
        }
        any
    }

    /// The messages that are on their way, or were.
    pub fn sent(&self) -> Vec<String> {
        let sent = self.queued.iter().filter(|(_, message)| message.sent);
        sent.map(|(id, _)| id).chain(&self.taken).cloned().collect()
    }

    /// So many have been taken.
    pub fn taken(&self) -> usize {
        self.taken.len()
    }

    /// The holder knows that the first of those don't wait any more.
    pub fn taken_kept(&mut self, so_many: usize) {
        self.taken.drain(..so_many.min(self.taken.len()));
    }

    /// Every message that waits, with whether a stop held it back.
    pub fn waiting(&self) -> Vec<(String, bool, Queued)> {
        let waits =
            self.items.iter().filter(|item| matches!(item.what, What::Said { queued: true, .. }));
        let one = |item: &Item| {
            let message = self.queued.get(&item.id)?.clone();
            Some((item.id.clone(), is_held(item), message))
        };
        let hidden = self.queued.iter().filter(|(_, message)| message.shows.is_some());
        let hidden = hidden.map(|(id, message)| (id.clone(), false, message.clone()));
        waits.filter_map(one).chain(hidden).collect()
    }

    pub fn ids(&self) -> Vec<String> {
        self.items.iter().map(|item| item.id.clone()).collect()
    }

    pub fn forget(&mut self, id: &str) {
        if self.queued.remove(id).is_some_and(|message| message.sent) {
            self.taken.push(id.to_owned());
        }
    }

    pub fn is_held(&self, id: &str) -> bool {
        self.item(id).is_some_and(is_held)
    }

    /// The messages whose rows say that they wait their turn in this conversation.
    pub fn queued(&self, conversation: &str) -> Vec<String> {
        let waits = self.queued.keys().filter(|id| self.waits(conversation, id).is_some());
        waits.cloned().collect()
    }

    /// Those that wait for an agent that has ended, in any conversation. Which one it was isn't always
    /// known after a version from before plugins, and then it may only be suspended.
    pub fn left_behind(&self) -> Vec<String> {
        let has_ended = |of: &Owner| of.pid != 0 && !of.is_there();
        let ended = |one: &Queued| one.of.as_ref().is_some_and(has_ended);
        let agents = self.queued.iter().filter(|(_, one)| one.conversation != SHELL_LINES);
        let agents = agents.filter(|(_, one)| ended(one));
        let waits = agents.filter(|(id, one)| self.waits(&one.conversation, id).is_some());
        waits.map(|(id, _)| id.clone()).collect()
    }

    pub fn waits(&self, conversation: &str, id: &str) -> Option<&Queued> {
        let what = self.item(id).map(|item| &item.what);
        let waits = matches!(what, Some(What::Said { queued: true, held: false, .. }));
        self.queued.get(id).filter(|message| waits && message.conversation == conversation)
    }

    /// `at` is for a row that moves. Any other keeps its time.
    fn set_row(&mut self, session: &str, id: &str, what: What, at: Option<u64>) -> Event {
        let at = at.or_else(|| self.item(id).map(|item| item.at)).unwrap_or_default();
        self.put(session, Item { id: id.to_owned(), rev: 0, place: 0, at, what, from: None })
    }

    /// Phones find the card of a question by its name in the row, and show the two as one.
    pub fn names_ask(&mut self, session: &str, before: &str, now: &str) -> Option<Event> {
        let of = |item: &&Item| matches!(&item.what, What::Asked { ask, reply: None, .. } if ask == before);
        let Item { id, mut what, .. } = self.items.iter().rev().find(of)?.clone();
        if let What::Asked { ask, .. } = &mut what {
            now.clone_into(ask);
        }
        Some(self.set_row(session, &id, what, None))
    }

    /// A stop holds the message back, or the program surely doesn't have it: its row says so.
    pub fn hold(&mut self, session: &str, id: &str) -> Option<Event> {
        let message = self.queued.get_mut(id)?;
        // This is its row, so none is to come.
        let since = message.shows.take();
        message.sent = false;
        let what = match message.send.is_null() {
            // A save gave up its files: what is left of it is not what was said.
            true => What::Note { text: TOO_LARGE.to_owned(), bad: true },
            false => message.row(true, true),
        };
        Some(self.set_row(session, id, what, since))
    }

    /// "Send" on a held message. Its row waits again, so a second tap finds nothing to claim.
    pub fn claim(
        &mut self,
        session: &str,
        id: &str,
        conversation: &str,
    ) -> Result<(Queued, Event), &'static str> {
        let held = self.item(id).is_some_and(is_held);
        let Some(message) = self.queued.get(id).filter(|_| held) else {
            return Err("That message isn't waiting any more.");
        };
        if message.conversation != conversation {
            return Err(ELSEWHERE);
        }
        self.claim_any(session, id)
    }

    /// The same, whichever conversation it was written in.
    pub fn claim_any(&mut self, session: &str, id: &str) -> Result<(Queued, Event), &'static str> {
        let held = self.item(id).is_some_and(is_held);
        let Some(message) = self.queued.get_mut(id).filter(|_| held) else {
            return Err("That message isn't waiting any more.");
        };
        (message.sent, message.claimed) = (false, true);
        let message = message.clone();
        let what = message.row(true, false);
        Ok((message, self.set_row(session, id, what, None)))
    }

    /// The agent has taken this message: its row says what was written, also where the agent gives
    /// it back otherwise. False if nothing is known of it, and then the agent's own words go in.
    pub fn took(&mut self, session: &str, id: &str, at: u64) -> (bool, Option<Event>) {
        match self.queued.get(id) {
            Some(message) => {
                let what = message.row(false, false);
                (true, Some(self.set_row(session, id, what, Some(at))))
            }
            None => {
                let what = self.item(id).map(|item| &item.what);
                (matches!(what, Some(What::Said { queued: false, .. })), None)
            }
        }
    }

    /// "Delete" on a held message, and on a line that waits for the shell, which nobody else holds.
    pub fn delete_held(&mut self, session: &str, id: &str) -> Option<Event> {
        let shells = self.queued.get(id).is_some_and(|message| message.conversation == SHELL_LINES);
        let waits = matches!(self.item(id)?.what, What::Said { queued: true, .. });
        if !(self.item(id).is_some_and(is_held) || shells && waits) {
            return None;
        }
        let text = "A queued message was deleted.".to_owned();
        Some(self.set_row(session, id, What::Note { text, bad: false }, None))
    }

    /// What somebody misses who has everything up to `after`, or a fresh start.
    pub fn after(&self, session: &str, epoch: &str, after: u64) -> Event {
        // Who lacks an item that is gone would keep a hole where it was, and starts again instead.
        // But not who has all that such a start gives: it would start again every time.
        let start = newest(&self.items, FIRST).iter().map(|item| item.rev).max().unwrap_or(0);
        let known = epoch == self.epoch && after <= self.rev && after >= self.gone.min(start);
        let missed = known.then(|| {
            let missed = self.items.iter().filter(|item| item.rev > after);
            missed.cloned().collect::<Vec<_>>()
        });
        // Somebody who missed more than one answer carries starts again with the newest.
        let missed = missed.filter(|missed| newest(missed, KEEP).len() == missed.len());
        let fresh = missed.is_none();
        let mut items = missed.unwrap_or_else(|| newest(&self.items, FIRST).to_vec());
        let older = fresh && self.items.len() > items.len();
        if fresh && !older {
            self.say_what_is_gone(&mut items, u64::MAX);
        }
        Event::Items { session: session.to_owned(), epoch: self.epoch.clone(), fresh, older, items }
    }

    /// The ids and texts of the items whose id starts so.
    pub fn texts(&self, id_start: &str) -> Vec<(String, String)> {
        let items = self.items.iter().filter(|item| item.id.starts_with(id_start));
        let text = |item: &Item| match &item.what {
            What::Wrote { text, .. } | What::Said { text, .. } | What::Note { text, .. } => {
                text.clone()
            }
            _ => String::new(),
        };
        items.map(|item| (item.id.clone(), text(item))).collect()
    }

    /// The cards of web apps, the newest first.
    pub fn web_apps(&self) -> impl Iterator<Item = &Item> {
        self.items.iter().rev().filter(|item| matches!(item.what, What::Link { .. }))
    }

    /// The first words of the last message that was sent. A command such as /usage says nothing of
    /// what the conversation is about.
    pub fn last_said(&self) -> Option<&str> {
        self.items.iter().rev().find_map(|item| match &item.what {
            What::Said { text, queued: false, held: false, .. }
                if !text.starts_with('/') || text.trim().contains(char::is_whitespace) =>
            {
                let line = text.lines().map(str::trim).find(|line| !line.is_empty())?;
                Some(&line[..line.floor_char_boundary(200)])
            }
            _ => None,
        })
    }

    /// What the agent wrote last, until somebody has written to it.
    pub fn last_wrote(&self) -> Option<&str> {
        match &self.last_words()?.what {
            What::Wrote { text, .. } => Some(text),
            _ => None,
        }
    }

    /// The last thing that either of them said.
    pub fn last_words(&self) -> Option<&Item> {
        let words = |item: &&Item| {
            matches!(item.what, What::Wrote { .. } | What::Said { queued: false, held: false, .. })
        };
        self.items.iter().rev().find(words)
    }

    pub fn item(&self, id: &str) -> Option<&Item> {
        self.items.iter().rev().find(|item| item.id == id)
    }

    /// Items before a place, the nearest `limit` of them, and whether there are more.
    pub fn before(&self, place: u64, limit: usize) -> (Vec<Item>, bool) {
        let end = self.items.partition_point(|item| item.place < place);
        let mut items = newest(&self.items[..end], limit).to_vec();
        let older = items.len() < end;
        if !older {
            self.say_what_is_gone(&mut items, place);
        }
        (items, older)
    }

    /// Before the start of what is here, when that isn't the start of the conversation. `held` is
    /// the first place that the phone has, which may be of an item that is gone here since.
    fn say_what_is_gone(&self, items: &mut Vec<Item>, held: u64) {
        let Some(first) = self.items.first().filter(|_| self.gone > 0) else { return };
        items.insert(
            0,
            Item {
                // Not "older", which an app's row for loading more may be.
                id: "gone".to_owned(),
                place: first.place.min(held).saturating_sub(1),
                rev: first.rev,
                at: first.at,
                what: older_elsewhere(),
                from: None,
            },
        );
    }
}

/// Stands where rows are missing that the terminal still has.
fn older_elsewhere() -> What {
    What::Note { text: "Older messages are only in Terminal.".to_owned(), bad: false }
}

/// Cuts what is long in an item that is old, and says by how many bytes that made it smaller.
fn shorten(what: &mut What) -> usize {
    match what {
        What::Ran { output, detail, more, words: true, .. } => {
            let cut = keep_start(output);
            // The plugin has all of them.
            *more |= cut > 0;
            cut + keep_start(detail)
        }
        What::Ran { output, detail, .. } => keep_end(output) + keep_start(detail),
        What::Asked { detail, .. } => keep_start(detail),
        // Half a diff would pass for the whole change.
        What::Edited { diff, .. } if diff.len() > 2 * SHORT => written(&std::mem::take(diff)),
        _ => 0,
    }
}

/// How long a text is in what is kept, where a colour code takes more than its bytes.
fn written(text: &str) -> usize {
    serde_json::to_string(text).map_or(0, |json| json.len())
}

fn keep_start(text: &mut String) -> usize {
    if text.len() <= 2 * SHORT {
        return 0;
    }
    let was = written(text);
    text.truncate(text.floor_char_boundary(SHORT - MARK.len()));
    text.push_str(MARK);
    was.saturating_sub(written(text))
}

/// The end of an output: from the start of a line where there is one, and never from the middle of
/// a colour code.
fn keep_end(text: &mut String) -> usize {
    if text.len() <= 2 * SHORT {
        return 0;
    }
    let was = written(text);
    let mut from = text.ceil_char_boundary(text.len() - (SHORT - MARK.len() - 1));
    let line = text.as_bytes()[from..].iter().position(|&byte| byte == b'\n');
    // Only where something is left to read after it.
    let line = line.map(|end| from + end + 1).filter(|&start| !text[start..].trim().is_empty());
    if let Some(start) = line {
        from = start;
    } else if let Some(code) = text[..from].rfind('\x1b')
        && !text[code..from].contains('m')
    {
        from = text[code..].find('m').map_or(text.len(), |end| code + end + 1);
    }
    text.replace_range(..from, &format!("{MARK}\n"));
    was.saturating_sub(written(text))
}

/// The last of these, at most `most` of them and no more than one answer carries, but at least one.
fn newest(items: &[Item], most: usize) -> &[Item] {
    let mut size = 0;
    let fit = items.iter().rev().take(most).take_while(|item| {
        let first = size == 0;
        size += serde_json::to_vec(item).map_or(0, |json| json.len());
        first || size <= PAGE
    });
    &items[items.len() - fit.count()..]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_question_that_is_over_keeps_the_name_of_its_card() {
        let mut talk = Talk::new("e".to_owned());
        let put = |talk: &mut Talk, id: &str, ask: &str, reply: Option<&str>| {
            let (ask, title) = (ask.to_owned(), "Run a command".to_owned());
            let what =
                What::Asked { ask, title, detail: String::new(), reply: reply.map(str::to_owned) };
            talk.put("s", Item { id: id.to_owned(), place: 0, rev: 0, at: 0, what, from: None });
        };
        let name = |talk: &Talk, id: &str| match &talk.item(id).unwrap().what {
            What::Asked { ask, .. } => ask.clone(),
            other => panic!("{other:?}"),
        };
        put(&mut talk, "first", "before", None);
        talk.names_ask("s", "before", "card 1");
        // It asks the same with other words, and the first row still stands.
        put(&mut talk, "second", "card 1", None);
        talk.names_ask("s", "card 1", "card 2");
        assert_eq!(
            (name(&talk, "first"), name(&talk, "second")),
            ("card 1".into(), "card 2".into())
        );
        put(&mut talk, "first", "before", Some("Stopped"));
        put(&mut talk, "second", "before", Some("Allowed"));
        assert_eq!(
            (name(&talk, "first"), name(&talk, "second")),
            ("card 1".into(), "card 2".into())
        );
        // Asked anew in the same row, it is another card's.
        put(&mut talk, "second", "before", None);
        assert_eq!(name(&talk, "second"), "before");
    }

    #[test]
    fn a_waiting_message_moves_to_where_it_was_taken() {
        let mut talk = Talk::new("e".to_owned());
        let item =
            |id: &str, what| Item { id: id.to_owned(), place: 0, rev: 0, at: 0, what, from: None };
        let said =
            |queued| What::Said { text: "also".into(), files: Vec::new(), queued, held: false };
        let note = |text: &str| What::Note { text: text.into(), bad: false };
        talk.put("s", item("mine", said(true)));
        talk.put("s", item("reply", note("done")));
        talk.put("s", item("mine", said(false)));
        let ids = |talk: &Talk| {
            let (items, _) = talk.before(u64::MAX, 10);
            items.into_iter().map(|item| item.id).collect::<Vec<_>>()
        };
        assert_eq!(ids(&talk), ["reply", "mine"]);
        // Once taken it stays where it is, as when a history is read again.
        talk.put("s", item("later", note("more")));
        talk.put("s", item("mine", said(false)));
        assert_eq!(ids(&talk), ["reply", "mine", "later"]);
    }

    fn message(talk: &mut Talk, id: &str) {
        let conversation = "a".to_owned();
        let send = Value::String(id.to_owned());
        let message = Queued {
            conversation,
            text: id.to_owned(),
            files: Vec::new(),
            send,
            of: Some(Owner::default()),
            ..Queued::default()
        };
        let what = message.row(true, false);
        talk.queue(id, message);
        talk.put("s", Item { id: id.to_owned(), rev: 0, place: 0, at: 0, what, from: None });
    }

    fn row(talk: &Talk, id: &str) -> Option<(bool, bool)> {
        match talk.item(id)?.what {
            What::Said { queued, held, .. } => Some((queued, held)),
            _ => None,
        }
    }

    #[test]
    fn a_held_message_is_sent_or_deleted_once() {
        let mut talk = Talk::new("e".into());
        message(&mut talk, "kr-1");
        message(&mut talk, "kr-2");
        assert_eq!(talk.queued("a"), ["kr-1", "kr-2"]);
        assert_eq!(talk.last_said(), None, "none of them was sent");
        assert!(talk.queued("b").is_empty());
        assert!(talk.claim("s", "kr-1", "a").is_err(), "nothing holds it yet");
        talk.hold("s", "kr-1");
        talk.hold("s", "kr-2");
        assert_eq!(row(&talk, "kr-1"), Some((true, true)));
        // It is kept with the conversation, so a new main process has it too.
        let mut talk: Talk = serde_json::from_slice(&serde_json::to_vec(&talk).unwrap()).unwrap();
        assert!(talk.claim("s", "kr-1", "b").is_err(), "another conversation");
        assert!(talk.claim("s", "kr-1", "a").is_ok());
        assert!(talk.claim("s", "kr-1", "a").is_err(), "a second tap");
        assert!(talk.delete_held("s", "kr-1").is_none(), "Delete after Send");
        assert!(talk.delete_held("s", "kr-2").is_some());
        assert!(talk.claim("s", "kr-2", "a").is_err(), "Send after Delete");
        // The agent takes the first one, and may say so twice: nothing is left to send.
        assert!(talk.took("s", "kr-1", 5).0);
        assert!(talk.took("s", "kr-1", 6).0);
        assert_eq!(talk.last_said(), Some("kr-1"));
        for (text, says) in [("/usage", "kr-1"), ("/review the tests", "/review the tests")] {
            let what = What::Said { text: text.into(), files: vec![], queued: false, held: false };
            talk.put("s", Item { id: text.into(), rev: 0, place: 0, at: 0, what, from: None });
            assert_eq!(talk.last_said(), Some(says));
        }
        assert_eq!(row(&talk, "kr-1"), Some((false, false)));
        assert!(talk.queued("a").is_empty());
        assert!(!talk.took("s", "kr-3", 7).0);
    }

    #[test]
    fn a_large_message_never_stops_a_save() {
        let mut talk = Talk::new("e".into());
        message(&mut talk, "kr-1");
        let large = |talk: &mut Talk, id: &str, size| {
            let conversation = "a".to_owned();
            let send = Value::String("x".repeat(size));
            let large = Queued {
                conversation,
                text: id.into(),
                files: Vec::new(),
                send,
                sent: id == "kr-3",
                ..Queued::default()
            };
            talk.queue(id, large.clone());
            let what = large.row(true, false);
            talk.put("s", Item { id: id.into(), rev: 0, place: 0, at: 0, what, from: None });
        };
        large(&mut talk, "kr-2", 13 << 20);
        large(&mut talk, "kr-3", 3 << 20);
        large(&mut talk, "kr-4", 2 << 20);
        talk.hold("s", "kr-1");
        talk.hold("s", "kr-2");
        // As the save does, which holds 12 MiB.
        let size = |talk: &Talk| serde_json::to_vec(talk).unwrap().len();
        while size(&talk) > 1 << 20 {
            talk = talk.clone().smaller(size(&talk) - (1 << 20)).unwrap();
        }
        // The large ones go: the held one with a word about it, past all that a phone has seen.
        assert_eq!(row(&talk, "kr-1"), Some((true, true)));
        let note = talk.item("kr-2").unwrap();
        assert!(matches!(note.what, What::Note { bad: true, .. }) && note.rev > 1 << 32);
        // One that waits here and nowhere else goes in the same way.
        assert!(matches!(talk.item("kr-4").unwrap().what, What::Note { bad: true, .. }));
        // The one that was sent stays known, for a stop to find, which then says what was lost.
        assert_eq!(talk.queued("a"), ["kr-3"]);
        talk.hold("s", "kr-3");
        assert!(matches!(talk.item("kr-3").unwrap().what, What::Note { bad: true, .. }));
        // Nor does what waits without a row stop a save: it goes down to nothing.
        large(&mut talk, "kr-5", 10);
        talk.items.clear();
        while let Some(less) = talk.clone().smaller(usize::MAX) {
            talk = less;
        }
        assert!(talk.queued.is_empty() && talk.items.is_empty());
    }

    #[test]
    fn halving_keeps_what_waits() {
        let mut talk = Talk::new("e".into());
        message(&mut talk, "kr-1");
        message(&mut talk, "kr-2");
        talk.hold("s", "kr-1");
        for n in 0..10 {
            let what = What::Note { text: n.to_string(), bad: false };
            talk.put("s", Item { id: n.to_string(), rev: 0, place: 0, at: 0, what, from: None });
        }
        let mut talk = talk.smaller(1).unwrap();
        assert_eq!(row(&talk, "kr-1"), Some((true, true)));
        assert_eq!(row(&talk, "kr-2"), Some((true, false)));
        // Every round gets smaller, down to nothing.
        for _ in 0..10 {
            match talk.smaller(1) {
                Some(smaller) => talk = smaller,
                None => return,
            }
        }
        panic!("never empty");
    }

    #[test]
    fn what_is_gone_is_said_where_it_was() {
        let mut talk = Talk::new("e".to_owned());
        for number in 0..KEEP + 2 {
            let what = What::Note { text: "note".into(), bad: false };
            talk.put(
                "s",
                Item { id: number.to_string(), place: 0, rev: 0, at: 0, what, from: None },
            );
        }
        let start = |before: u64| {
            let (items, older) = talk.before(before, 2);
            (items.into_iter().map(|item| (item.id, item.place)).collect::<Vec<_>>(), older)
        };
        // The first two are gone: items 2 and on, at places 3 and on.
        let note = |place| ("gone".to_owned(), place);
        let first = [note(2), ("2".to_owned(), 3), ("3".to_owned(), 4)];
        assert_eq!(start(5), (first.to_vec(), false));
        assert!(start(6).1);
        assert_eq!(start(3), (vec![note(2)], false));
        // Who holds items from before it is told above those, not between.
        assert_eq!(start(2), (vec![note(1)], false));
        // Who was away while some went starts again, and isn't left with a hole.
        let Event::Items { fresh, .. } = talk.after("s", "e", 1) else { panic!() };
        assert!(fresh);
        let Event::Items { fresh, items, .. } = talk.after("s", "e", KEEP as u64) else { panic!() };
        assert_eq!((fresh, items.len()), (false, 2));
        // One that was changed after all the others and went since doesn't start a phone again and
        // again: a fresh start can't bring it that far.
        let mut talk = Talk::new("e".to_owned());
        let note = |text: &str| What::Note { text: text.into(), bad: false };
        for number in (0..300).chain([0]) {
            let id = number.to_string();
            talk.put("s", Item { id, place: 0, rev: 0, at: 0, what: note("note"), from: None });
        }
        let talk = talk.smaller(1).unwrap();
        let Event::Items { fresh, .. } = talk.after("s", "e", 300) else { panic!() };
        assert!(!fresh);
    }

    #[test]
    fn what_comes_after_a_crash_comes_after_all_that_a_phone_has() {
        let mut talk = Talk::new("e".to_owned());
        let put = |talk: &mut Talk, id: u32| {
            let what = What::Note { text: "note".into(), bad: false };
            let item = Item { id: id.to_string(), place: 0, rev: 0, at: 0, what, from: None };
            talk.put("s", item);
            talk.items.last().map(|item| (item.rev, item.place)).unwrap()
        };
        put(&mut talk, 0);
        let mut saved = talk.clone();
        let (rev, place) = (1..400).map(|id| put(&mut talk, id)).last().unwrap();
        saved.resume();
        let next = put(&mut saved, 400);
        assert!(next.0 > rev && next.1 > place, "{next:?}");
    }

    #[test]
    fn an_old_output_is_cut_at_a_line_or_after_a_colour_code() {
        let cut = |text: &str| {
            let mut text = text.to_owned();
            let saved = keep_end(&mut text);
            assert!(text.len() <= SHORT && keep_end(&mut text) == 0, "{text:?}");
            (text, saved)
        };
        let lines = format!("{}\nlast\n", "a\n".repeat(600));
        assert!(cut(&lines).0.starts_with("…\na\na\n") && cut(&lines).0.ends_with("last\n"));
        // One line longer than what is kept: its end.
        assert_eq!(cut(&format!("{}\n", "é".repeat(600))).0, format!("…\n{}\n", "é".repeat(247)));
        // The cut would fall inside the colour code.
        let colour = format!("{}\x1b[38;2;1;2;3m{}", "a".repeat(800), "b".repeat(490));
        assert_eq!(cut(&colour).0, format!("…\n{}", "b".repeat(490)));
        // Only empty lines after it: not the whole of the long one for those.
        let blank = format!("{}\n\n", "x".repeat(1200));
        assert_eq!(cut(&blank).0, format!("…\n{}\n\n", "x".repeat(494)));
    }

    #[test]
    fn old_words_keep_their_start_and_can_be_asked_for() {
        let ran = |output: &str, words| What::Ran {
            title: "Subagent finished: Read the shop".into(),
            detail: String::new(),
            state: kr_wire::RunState::Good,
            output: output.into(),
            more: false,
            exit: None,
            took: None,
            folder: None,
            icon: String::new(),
            words,
        };
        let old = |mut what: What| {
            shorten(&mut what);
            let What::Ran { output, more, .. } = what else { panic!() };
            (output, more)
        };
        let report = format!("All is well.\n\n{}\n\nThe end.", "Read. ".repeat(400));
        let (output, more) = old(ran(&report, true));
        assert!(output.starts_with("All is well.") && output.ends_with(MARK) && more, "{output}");
        assert_eq!(old(ran("All is well.", true)), ("All is well.".to_owned(), false));
        // What a program printed is read from its end.
        assert!(old(ran(&report, false)).0.ends_with("The end."));
    }

    #[test]
    fn an_answer_to_a_phone_fits_a_frame() {
        let mut talk = Talk::new("e".to_owned());
        for number in 0..12 {
            let text = "x".repeat(1024 * 1024);
            let what = What::Note { text, bad: false };
            talk.put(
                "s",
                Item { id: number.to_string(), place: 0, rev: 0, at: 0, what, from: None },
            );
        }
        // It missed everything, which is more than one answer carries.
        let Event::Items { fresh, older, items, .. } = talk.after("s", "e", 0) else { panic!() };
        assert!(fresh && older);
        assert_eq!(items.last().map(|item| item.id.as_str()), Some("11"));
        assert_eq!(items.len(), 3);
        let (before, more) = talk.before(items[0].place, 500);
        assert_eq!((before.len(), more), (3, true));
        // What is new since then comes as it is.
        let Event::Items { fresh, items, .. } = talk.after("s", "e", 11) else { panic!() };
        assert_eq!((fresh, items.len()), (false, 1));
    }

    fn owner(pid: u32) -> Owner {
        Owner { plugin: "small".into(), pid, started: 1 }
    }

    #[test]
    fn a_message_goes_out_once_and_from_its_own_process_only() {
        let mut talk = Talk::new("e".into());
        message(&mut talk, "one");
        assert!(!talk.begins("one", &owner(1)), "it is nobody's yet");
        // Two want it at the same time, and both have seen that it was nobody's.
        assert!(talk.owned("one", &Owner::default(), &owner(1)));
        assert!(!talk.owned("one", &Owner::default(), &owner(2)) && !talk.begins("one", &owner(2)));
        assert!(talk.begins("one", &owner(1)) && !talk.begins("one", &owner(1)));
        assert_eq!(talk.sent(), ["one"]);
        // The program has it. What the holder keeps may still say that it waits.
        talk.took("s", "one", 1);
        assert_eq!((talk.sent(), talk.taken()), (vec!["one".to_owned()], 1));
        talk.taken_kept(1);
        assert!(talk.sent().is_empty());

        message(&mut talk, "two");
        talk.owned("two", &Owner::default(), &owner(1));
        talk.hold("s", "two");
        assert!(!talk.begins("two", &owner(1)), "a stop holds it");
    }

    #[test]
    fn a_held_message_that_was_sent_waits_for_word_of_it_after_a_crash() {
        let mut talk = Talk::new("e".into());
        message(&mut talk, "one");
        talk.owned("one", &Owner::default(), &owner(1));
        talk.hold("s", "one");
        let before = serde_json::to_vec(&talk).unwrap();
        talk.claim_any("s", "one").unwrap();
        assert!(talk.begins("one", &owner(1)));
        // This list is kept each time, and the rest a moment later.
        let sent = talk.sent();
        let mut talk: Talk = serde_json::from_slice(&before).unwrap();
        talk.were_sending(&sent);
        assert!(!talk.is_held("one") && talk.message("one").unwrap().sent);
        assert!(talk.claim_any("s", "one").is_err(), "nobody sends it a second time");
        // Its program doesn't have it after all.
        talk.hold("s", "one");
        assert!(talk.is_held("one") && talk.sent().is_empty());
    }

    #[test]
    fn a_message_that_was_held_at_last_does_not_go_out_after_a_crash() {
        let mut talk = Talk::new("e".into());
        message(&mut talk, "one");
        talk.owned("one", &Owner::default(), &owner(1));
        assert!(talk.begins("one", &owner(1)));
        let before = serde_json::to_vec(&talk).unwrap();
        talk.hold("s", "one");
        let sent = talk.sent();
        let mut talk: Talk = serde_json::from_slice(&before).unwrap();
        talk.were_sending(&sent);
        assert!(talk.is_held("one") && talk.sent().is_empty());
    }

    #[test]
    fn a_stop_before_a_message_has_its_row_holds_it() {
        let mut talk = Talk::new("e".into());
        let conversation = "a".to_owned();
        let send = Value::String("x".to_owned());
        let queued = Queued { conversation, send, shows: Some(7), ..Queued::default() };
        talk.queue("one", queued);
        talk.hold("s", "one");
        assert!(talk.show_waiting("s", "one").is_none());
        let waits: Vec<_> = talk.waiting().into_iter().map(|(id, held, _)| (id, held)).collect();
        assert_eq!(waits, [("one".to_owned(), true)]);
        assert_eq!(talk.item("one").map(|item| item.at), Some(7));
    }

    #[test]
    fn a_message_from_before_plugins_may_be_with_its_program() {
        let mut talk = Talk::new("e".into());
        ["waits", "held", "line"].iter().for_each(|id| message(&mut talk, id));
        talk.queued.values_mut().for_each(|message| message.of = None);
        talk.hold("s", "held");
        let line = Queued { conversation: SHELL_LINES.into(), ..Queued::default() };
        talk.queue("line", line);
        talk.all_owned(&owner(1));
        assert_eq!(talk.sent(), ["waits"]);
        let of = |id: &str| talk.queued[id].of.as_ref().map(|of| of.pid);
        assert_eq!((of("waits"), of("held"), of("line")), (Some(1), Some(1), None));
    }

    /// An update was taken back: the version from before plugins leaves the list as it was, and
    /// queues another message with its agent.
    #[test]
    fn a_list_that_is_older_than_the_session_holds_nothing() {
        let mut talk = Talk::new("e".into());
        ["before", "later"].iter().for_each(|id| message(&mut talk, id));
        talk.queued.values_mut().for_each(|one| (one.of, one.sent) = (None, false));
        assert!(talk.taken_over(&["before".to_owned()], &owner(1)), "the list has to be made anew");
        assert_eq!(talk.sent(), ["before", "later"]);
        assert!(!talk.is_held("before") && !talk.is_held("later"));
        assert!(!talk.taken_over(&talk.sent(), &owner(1)));
        assert!(!talk.is_held("before") && !talk.is_held("later"));
    }

    /// The version from before plugins has taken it out of the agent's queue, or never sent it.
    #[test]
    fn what_an_earlier_version_held_stays_held() {
        let mut talk = Talk::new("e".into());
        message(&mut talk, "one");
        talk.hold("s", "one");
        talk.queued.get_mut("one").unwrap().of = None;
        assert!(talk.taken_over(&["one".to_owned()], &owner(1)));
        assert!(talk.is_held("one") && talk.sent().is_empty());
    }

    #[test]
    fn a_message_of_an_agent_that_nobody_knows_is_not_given_back() {
        let mut talk = Talk::new("e".into());
        ["ended", "unknown"].iter().for_each(|id| message(&mut talk, id));
        talk.queued.get_mut("ended").unwrap().of = Some(owner(u32::MAX));
        talk.queued.get_mut("unknown").unwrap().of = Some(Owner::default());
        assert_eq!(talk.left_behind(), ["ended"]);
    }

    #[test]
    fn a_held_message_from_before_plugins_goes_to_the_program_that_knows_it() {
        let mut talk = Talk::new("e".into());
        ["waits", "held"].iter().for_each(|id| message(&mut talk, id));
        talk.hold("s", "held");
        // Another program was in front, or only the shell.
        for front in [owner(u32::MAX), Owner::default()] {
            talk.queued.values_mut().for_each(|message| message.of = None);
            talk.all_owned(&front);
            // One that doesn't know the conversation refuses, and ends. The next may have it.
            for plugin in ["other", "small"] {
                let me = Owner { plugin: plugin.into(), ..owner(u32::MAX - 1) };
                let was = talk.queued["held"].of.clone().unwrap();
                assert!(me.may_follow(&was));
                assert!(talk.owned("held", &was, &me));
            }
        }
        let other = Owner { plugin: "other".into(), ..owner(1) };
        talk.queued.get_mut("waits").unwrap().of = Some(owner(u32::MAX));
        assert!(!other.may_follow(talk.queued["waits"].of.as_ref().unwrap()));
    }
}
