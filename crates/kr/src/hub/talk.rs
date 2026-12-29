// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The conversation of one session: items by id, in order, each with a revision.

use kr_wire::{Event, Item, What};
use serde::{Deserialize, Serialize};

/// Older items are dropped. An agent's transcript still has them.
const KEEP: usize = 2000;
/// What a long output or a long text of an older item comes down to when there is no room for it
/// all. A long diff goes altogether. Long is more than twice this, so that cutting always saves.
const SHORT: usize = 500;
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
}

impl Talk {
    /// `epoch` is new whenever revisions start again, for example after the main process restarted
    /// and couldn't read the old ones back.
    pub fn new(epoch: String) -> Talk {
        Talk { epoch, rev: 0, place: 0, items: Vec::new(), gone: 0 }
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

    /// For when it is `over` bytes too big to keep with the session. Long outputs and diffs go
    /// first, from the oldest item on and only as far as needed, but never of the items that a phone
    /// gets at once: every message stays. When that isn't enough, the oldest half goes. Nothing when
    /// there is nothing left to give up.
    pub fn smaller(mut self, over: usize) -> Option<Talk> {
        let old = self.items.len().saturating_sub(FIRST);
        let mut saved = 0;
        for item in &mut self.items[..old] {
            if saved >= over {
                break;
            }
            saved += shorten(&mut item.what);
        }
        if saved == 0 {
            if self.items.is_empty() {
                return None;
            }
            let half = self.items.len().div_ceil(2);
            let dropped = self.items.drain(..half);
            self.gone = dropped.map(|item| item.rev).fold(self.gone, u64::max);
        }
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
                    self.gone = self.gone.max(self.items.remove(0).rev);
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
        let text = "Older messages are only in the terminal.".to_owned();
        items.insert(
            0,
            Item {
                // Not "older", which an app's row for loading more may be.
                id: "gone".to_owned(),
                place: first.place.min(held).saturating_sub(1),
                rev: first.rev,
                at: first.at,
                what: What::Note { text, bad: false },
            },
        );
    }
}

/// Cuts what is long in an item that is old, and says by how many bytes that made it smaller.
fn shorten(what: &mut What) -> usize {
    match what {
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
    fn a_waiting_message_moves_to_where_it_was_taken() {
        let mut talk = Talk::new("e".to_owned());
        let item = |id: &str, what| Item { id: id.to_owned(), place: 0, rev: 0, at: 0, what };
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

    #[test]
    fn what_is_gone_is_said_where_it_was() {
        let mut talk = Talk::new("e".to_owned());
        for number in 0..KEEP + 2 {
            let what = What::Note { text: "note".into(), bad: false };
            talk.put("s", Item { id: number.to_string(), place: 0, rev: 0, at: 0, what });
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
            talk.put("s", Item { id, place: 0, rev: 0, at: 0, what: note("note") });
        }
        let talk = talk.smaller(1).unwrap();
        let Event::Items { fresh, .. } = talk.after("s", "e", 300) else { panic!() };
        assert!(!fresh);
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
