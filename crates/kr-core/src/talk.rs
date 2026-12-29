// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! One session's conversation as this phone has it, with what the person said and the machine
//! hasn't confirmed.

use crate::machines::MachineLink;
use crate::mailbox::{Mailbox, News};
use crate::session::{Attachment, Sending};
use kr_wire::{Failure, Item, ScreenText, Session, What, When};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::sync::Weak;

/// How many items are written down, so that opening a session shows something at once.
const KEPT: usize = 40;

pub(crate) enum TalkNews {
    Items { items: Vec<Item>, fresh: bool, older: bool },
    Sending(Vec<Sending>),
    Session(Box<Session>),
    Screen(Option<ScreenText>),
    Link(MachineLink),
    Ended,
}

impl News for TalkNews {
    fn absorb(&mut self, next: TalkNews) -> Option<TalkNews> {
        match (self, next) {
            (TalkNews::Sending(old), TalkNews::Sending(new)) => *old = new,
            (TalkNews::Session(old), TalkNews::Session(new)) => *old = new,
            (TalkNews::Screen(old), TalkNews::Screen(new)) => *old = new,
            (TalkNews::Link(old), TalkNews::Link(new)) => *old = new,
            // An item that grows while a screen is busy is drawn once.
            (
                TalkNews::Items { items: old, older: more, .. },
                TalkNews::Items { items: new, fresh: false, older },
            ) => {
                for item in new {
                    match old.iter_mut().find(|held| held.id == item.id) {
                        Some(held) => *held = item,
                        None => old.push(item),
                    }
                }
                *more = older;
            }
            (_, next) => return Some(next),
        }
        None
    }
}

/// Something the person said.
pub(crate) struct Outgoing {
    pub id: String,
    pub text: String,
    pub files: Vec<Attachment>,
    pub when: When,
    pub failed: Option<Failure>,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Written {
    epoch: String,
    rev: u64,
    older: bool,
    items: Vec<Item>,
}

#[derive(Default)]
pub(crate) struct Talk {
    pub epoch: String,
    /// The highest revision that is here.
    pub rev: u64,
    /// Ordered by `place`.
    pub items: Vec<Item>,
    /// There are items before the first one.
    pub older: bool,
    pub outbox: Vec<Outgoing>,
    pub screen: Option<ScreenText>,
    watchers: Vec<Weak<Mailbox<TalkNews>>>,
}

impl Talk {
    pub(crate) fn from_written(written: Written) -> Talk {
        let Written { epoch, rev, older, items } = written;
        Talk { epoch, rev, older, items, ..Talk::default() }
    }

    pub(crate) fn written(&self) -> Written {
        let skip = self.items.len().saturating_sub(KEPT);
        Written {
            epoch: self.epoch.clone(),
            rev: self.rev,
            older: self.older || skip > 0,
            items: self.items[skip..].to_vec(),
        }
    }

    pub(crate) fn watch(&mut self, watcher: Weak<Mailbox<TalkNews>>) {
        self.watchers.push(watcher);
    }

    pub(crate) fn watched(&mut self) -> bool {
        self.watchers.retain(|watcher| watcher.strong_count() > 0);
        !self.watchers.is_empty()
    }

    pub(crate) fn unwatch(&mut self, watcher: &Weak<Mailbox<TalkNews>>) {
        self.watchers.retain(|held| !held.ptr_eq(watcher));
    }

    pub(crate) fn tell(&self, news: impl Fn() -> TalkNews) {
        for watcher in self.watchers.iter().filter_map(Weak::upgrade) {
            watcher.post(news());
        }
    }

    pub(crate) fn sending(&self) -> Vec<Sending> {
        self.outbox
            .iter()
            .map(|out| Sending {
                id: out.id.clone(),
                text: out.text.clone(),
                files: out.files.clone(),
                failed: out.failed.clone(),
            })
            .collect()
    }

    pub(crate) fn tell_sending(&self) {
        let sending = self.sending();
        self.tell(|| TalkNews::Sending(sending.clone()));
    }

    /// Takes in items from the machine and tells the screens.
    pub(crate) fn take(&mut self, epoch: String, mut fresh: bool, older: bool, items: Vec<Item>) {
        let had: HashSet<String> = self.items.iter().map(|item| item.id.clone()).collect();
        fresh |= epoch != self.epoch;
        if fresh {
            self.items.clear();
            self.rev = 0;
            self.epoch = epoch;
            self.older = older;
        }
        let mut said = false;
        for item in &items {
            self.rev = self.rev.max(item.rev);
            // The machine's own item for something that shows as "sending" takes its place.
            if let What::Said { text, .. } = &item.what
                && !had.contains(&item.id)
                && let Some(at) = self
                    .outbox
                    .iter()
                    .position(|out| out.failed.is_none() && out.text.trim() == text.trim())
            {
                self.outbox.remove(at);
                said = true;
            }
            self.put(item.clone());
        }
        let older = self.older;
        if fresh || !items.is_empty() {
            self.tell(|| TalkNews::Items { items: items.clone(), fresh, older });
        }
        if said {
            self.tell_sending();
        }
    }

    /// Items from before the first one, which the person asked for.
    pub(crate) fn take_older(&mut self, items: Vec<Item>, older: bool) {
        for item in &items {
            self.put(item.clone());
        }
        self.older = older;
        self.tell(|| TalkNews::Items { items: items.clone(), fresh: false, older });
    }

    fn put(&mut self, item: Item) {
        if let Some(at) = self.items.iter().rposition(|held| held.id == item.id) {
            self.items.remove(at);
        }
        let at = self.items.partition_point(|held| held.place < item.place);
        self.items.insert(at, item);
    }
}
