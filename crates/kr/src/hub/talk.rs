// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The conversation of one session: items by id, in order, each with a revision.

use kr_wire::{Event, Item, What};
use serde::{Deserialize, Serialize};

/// Older items are dropped. An agent's transcript still has them.
const KEEP: usize = 2000;
/// How many a phone gets at once when it opens a session.
const FIRST: usize = 120;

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

    /// Adds an item, or replaces the one with the same id in its old place.
    pub fn put(&mut self, session: &str, mut item: Item) -> Event {
        self.rev += 1;
        item.rev = self.rev;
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
        let fresh = epoch != self.epoch || after > self.rev;
        let items: Vec<Item> = if fresh {
            self.items.iter().rev().take(FIRST).rev().cloned().collect()
        } else {
            self.items.iter().filter(|item| item.rev > after).cloned().collect()
        };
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
        let start = end.saturating_sub(limit);
        (self.items[start..end].to_vec(), start > 0)
    }
}
