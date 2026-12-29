// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The conversation of one session: items by id, in order, each with a revision.

use kr_wire::{Event, Item, What};
use serde::{Deserialize, Serialize};

/// Older items are dropped. An agent's transcript still has them.
const KEEP: usize = 2000;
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
}

impl Talk {
    /// `epoch` is new whenever revisions start again, for example after the main process restarted
    /// and couldn't read the old ones back.
    pub fn new(epoch: String) -> Talk {
        Talk { epoch, rev: 0, place: 0, items: Vec::new() }
    }

    /// Goes on after the main process restarted. A phone may have revisions that were not saved, so
    /// the next ones must be higher than any of them.
    pub fn resume(&mut self) {
        self.rev += 1 << 32;
    }

    /// The same items as a new conversation, after some that came in between were lost.
    pub fn again(mut self, epoch: String) -> Talk {
        self.epoch = epoch;
        self
    }

    /// The same without the oldest half, for when it is too big to keep with the session. Nothing
    /// when there is nothing left to drop.
    pub fn newest_half(mut self) -> Option<Talk> {
        if self.items.is_empty() {
            return None;
        }
        self.items.drain(..self.items.len().div_ceil(2));
        Some(self)
    }

    /// Adds an item, or replaces the one with the same id in its old place. A message that waited
    /// takes its place where the agent took it: after what was being done when it was said.
    pub fn put(&mut self, session: &str, mut item: Item) -> Event {
        self.rev += 1;
        item.rev = self.rev;
        if matches!(item.what, What::Said { queued: false, .. }) {
            self.items.retain(|old| {
                old.id != item.id || !matches!(old.what, What::Said { queued: true, .. })
            });
        }
        match self.items.iter_mut().rev().find(|old| old.id == item.id) {
            Some(old) => {
                item.place = old.place;
                *old = item.clone();
            }
            None => {
                self.place += 1;
                item.place = self.place;
                self.items.push(item.clone());
                if self.items.len() > KEEP {
                    self.items.remove(0);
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

    /// What somebody misses who has everything up to `after`, or a fresh start.
    pub fn after(&self, session: &str, epoch: &str, after: u64) -> Event {
        let known = epoch == self.epoch && after <= self.rev;
        let missed = known.then(|| {
            let missed = self.items.iter().filter(|item| item.rev > after);
            missed.cloned().collect::<Vec<_>>()
        });
        // Somebody who missed more than one answer carries starts again with the newest.
        let missed = missed.filter(|missed| newest(missed, KEEP).len() == missed.len());
        let fresh = missed.is_none();
        let items = missed.unwrap_or_else(|| newest(&self.items, FIRST).to_vec());
        Event::Items {
            session: session.to_owned(),
            epoch: self.epoch.clone(),
            fresh,
            older: fresh && self.items.len() > items.len(),
            items,
        }
    }

    /// The text and id of each message whose id starts so.
    pub fn written(&self, id_start: &str) -> impl Iterator<Item = (String, String)> {
        self.items.iter().filter_map(move |item| match &item.what {
            What::Wrote { text, .. } if item.id.starts_with(id_start) => {
                Some((text.clone(), item.id.clone()))
            }
            _ => None,
        })
    }

    pub fn item(&self, id: &str) -> Option<&Item> {
        self.items.iter().rev().find(|item| item.id == id)
    }

    /// Items before a place, the nearest `limit` of them, and whether there are more.
    pub fn before(&self, place: u64, limit: usize) -> (Vec<Item>, bool) {
        let end = self.items.partition_point(|item| item.place < place);
        let items = newest(&self.items[..end], limit);
        (items.to_vec(), items.len() < end)
    }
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
    fn a_waiting_message_moves_to_where_it_was_taken() {
        let mut talk = Talk::new("e".to_owned());
        let item = |id: &str, what| Item { id: id.to_owned(), place: 0, rev: 0, at: 0, what };
        let said = |queued| What::Said { text: "also".into(), files: Vec::new(), queued };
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

    #[test]
    fn an_answer_to_a_phone_fits_a_frame() {
        let mut talk = Talk::new("e".to_owned());
        for number in 0..12 {
            let text = "x".repeat(1024 * 1024);
            let what = What::Note { text, bad: false };
            talk.put("s", Item { id: number.to_string(), place: 0, rev: 0, at: 0, what });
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
}
