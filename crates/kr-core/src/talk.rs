// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! One session's conversation as this phone has it.

use crate::machines::MachineLink;
use crate::mailbox::{Mailbox, News};
use crate::session::Sending;
use kr_wire::{Item, ScreenText, Session, What};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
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
    /// Those of them that changed, by id: a page that was on its way then has their old texts.
    before: HashMap<String, Item>,
    pub screen: Option<ScreenText>,
    /// Everything up to now is here, and what is new comes as it happens.
    current: bool,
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

    /// The newest place, where that is known.
    pub(crate) fn last(&mut self) -> Option<u64> {
        let known = self.current && self.watched();
        known.then(|| self.items.last().map_or(0, |item| item.place))
    }

    /// The connection is a new one, or gone.
    pub(crate) fn behind(&mut self) {
        self.current = false;
    }

    pub(crate) fn watch(&mut self, watcher: Weak<Mailbox<TalkNews>>) {
        self.current &= self.watched();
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

    /// Takes in items from the machine and tells the screens. Gives the texts of the new items
    /// that are things said: a shell shows what was said to it as a command that ran.
    pub(crate) fn take(
        &mut self,
        epoch: String,
        mut fresh: bool,
        older: bool,
        items: Vec<Item>,
    ) -> Vec<String> {
        let had: HashSet<String> = self.items.iter().map(|item| item.id.clone()).collect();
        self.current = true;
        fresh |= epoch != self.epoch;
        if fresh {
            self.items.clear();
            self.before.clear();
            self.rev = 0;
            self.epoch = epoch;
            self.older = older;
        }
        self.rev = items.iter().map(|item| item.rev).fold(self.rev, u64::max);
        // One from before what is here would pass for its start, and what lies between would never be
        // asked for. It comes when the person reads back to it.
        let start = self.items.first().filter(|_| self.older).map_or(0, |first| first.place);
        let (items, before): (Vec<Item>, Vec<Item>) =
            items.into_iter().partition(|item| item.place >= start);
        self.before.extend(before.into_iter().map(|item| (item.id.clone(), item)));
        let items: Vec<Item> = items.into_iter().filter(|item| self.put(item.clone())).collect();
        let mut said = Vec::new();
        for item in &items {
            if let What::Said { text, .. } | What::Ran { title: text, .. } = &item.what
                && !had.contains(&item.id)
            {
                said.push(text.clone());
            }
        }
        let older = self.older;
        if fresh || !items.is_empty() {
            // All of them: in order and each once, which screens rely on.
            let items = if fresh { self.items.clone() } else { items };
            self.tell(|| TalkNews::Items { items: items.clone(), fresh, older });
        }
        said
    }

    /// What was written since, behind the text that is here. Where it doesn't fit it is left out:
    /// the whole text comes when it is finished.
    pub(crate) fn take_more(&mut self, id: &str, rev: u64, after: u64, more: &str) {
        let here = self.items.iter_mut().rfind(|item| item.id == id);
        let shown = here.is_some();
        let Some(item) = here.or_else(|| self.before.get_mut(id)) else { return };
        let What::Wrote { text, .. } = &mut item.what else { return };
        if item.rev >= rev || text.len() as u64 != after {
            return;
        }
        text.push_str(more);
        item.rev = rev;
        self.rev = self.rev.max(rev);
        if !shown {
            return;
        }
        let (items, older) = (vec![item.clone()], self.older);
        self.tell(|| TalkNews::Items { items: items.clone(), fresh: false, older });
    }

    /// Which conversation it is, and where what is here of it starts.
    pub(crate) fn start(&self) -> (String, Option<u64>) {
        (self.epoch.clone(), self.items.first().map(|item| item.place))
    }

    /// Items from before the first one, which the person asked for.
    pub(crate) fn take_older(&mut self, items: Vec<Item>, older: bool) {
        let newest = |item: Item| match self.before.remove(&item.id) {
            Some(newer) if newer.rev > item.rev => newer,
            _ => item,
        };
        let items: Vec<Item> = items.into_iter().map(newest).collect();
        let items: Vec<Item> = items.into_iter().filter(|item| self.put(item.clone())).collect();
        self.older = older;
        self.tell(|| TalkNews::Items { items: items.clone(), fresh: false, older });
    }

    /// False for one that is here newer already: what was on its way can come after what replaced it.
    fn put(&mut self, item: Item) -> bool {
        if let Some(at) = self.items.iter().rposition(|held| held.id == item.id) {
            if self.items[at].rev > item.rev {
                return false;
            }
            self.items.remove(at);
        }
        let at = self.items.partition_point(|held| held.place < item.place);
        self.items.insert(at, item);
        true
    }
}
