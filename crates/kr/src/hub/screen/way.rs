// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The way of the cursor to where a person tapped, in an editor such as vim that is told nothing
//! but arrow keys. The line first, then the letter, and each step waits until the one before it
//! shows. How far an arrow goes over a wrapped line or a tab only the editor knows, and near the
//! top and the bottom it moves the text under the cursor.

use crate::term::{View, key_bytes};
use std::time::Duration;

/// How long a step is given to show before the cursor is looked at again.
pub const LOOK: Duration = Duration::from_millis(30);
/// How often it is looked at after one step: 600 ms, then nothing more comes of it.
const LOOKS: u8 = 20;
/// Where every line nearly fills its row, a step goes one row far. These come on top, to go along
/// the line and back.
const MORE_STEPS: u16 = 8;

/// The cursor, and what its row says: where the text moves, that alone may change.
type Seen = ((u16, u16), String);

pub struct Way {
    to: (u16, u16),
    /// What the row says that was tapped.
    says: String,
    /// At the last step, and at the last look.
    from: Option<Seen>,
    seen: Option<Seen>,
    looks: u8,
    steps: u16,
    /// On the way to the line: the last step went one line up, from the start of another.
    one_up: bool,
    /// The last step along the line.
    along: Option<Along>,
}

struct Along {
    right: bool,
    keys: usize,
    /// How often it has turned round.
    turns: u8,
}

pub enum Next {
    Keys(Vec<u8>),
    Look,
    End,
}

impl Way {
    pub fn new(view: &View, to: (u16, u16)) -> Way {
        let says = view.text_rows().get(usize::from(to.0)).map_or("", |row| bare(row)).to_owned();
        let steps = view.dimensions().rows + MORE_STEPS;
        let (from, seen, one_up, along) = (None, None, false, None);
        Way { to, says, from, seen, looks: LOOKS, steps, one_up, along }
    }

    pub fn next(&mut self, view: &View) -> Next {
        let at = view.cursor();
        let rows = view.text_rows();
        let now = (at, rows.get(usize::from(at.0)).cloned().unwrap_or_default());
        let mut on_the_line = self.along.is_some();
        if let Some(from) = &self.from {
            // Drawn, and not only half: it looks the same twice.
            let settled = view.cursor_shown() && *from != now && self.seen.as_ref() == Some(&now);
            if !settled && self.looks > 0 {
                self.looks -= 1;
                self.seen = Some(now);
                return Next::Look;
            }
            // The editor asks something on its last row, or nothing comes of the arrows.
            let last = view.dimensions().rows.saturating_sub(1);
            if at.0 == last || !view.cursor_shown() || !settled && on_the_line {
                return Next::End;
            }
            let to = self.row_now(&rows, from, at.0);
            if !on_the_line && at.0 == from.0.0 && to == self.to.0 {
                // At the edge of its window only the text moves: the place is in another one.
                if now.1 != from.1 {
                    return Next::End;
                }
                // There are no more lines this way.
                (self.to.0, on_the_line) = (at.0, true);
            } else {
                self.to.0 = to;
            }
        }
        if at == self.to || self.steps == 0 {
            return Next::End;
        }
        self.steps -= 1;
        // One line up from below the row, and now above it: the row belongs to this line.
        on_the_line |= at.0 == self.to.0 || self.one_up && at.0 < self.to.0;
        let from = self.from.replace((at, now.1)).map(|from| from.0);
        (self.seen, self.looks) = (None, LOOKS);
        let keys = |key, times| key_bytes(key, view.app_cursor()).unwrap_or_default().repeat(times);
        if on_the_line {
            let step = self.along(view, from, at);
            return step.map_or(Next::End, |(key, times)| Next::Keys(keys(key, times)));
        }
        let down = at.0 < self.to.0;
        let times = self.lines_to(view, at.0).max(1);
        // From the start of its line the cursor comes to the start of each. The first step may
        // begin anywhere in a line, so it doesn't tell which rows belong together.
        self.one_up = !down && times == 1 && from.is_some();
        let home = if from.is_none() { keys("home", 1) } else { Vec::new() };
        Next::Keys([home, keys(if down { "down" } else { "up" }, times)].concat())
    }

    /// How many lines are sure to end on the way to the row. One that fills most of its row may go
    /// on in the next.
    fn lines_to(&self, view: &View, row: u16) -> usize {
        let long = view.dimensions().cols / 4 * 3;
        (row.min(self.to.0)..row.max(self.to.0)).filter(|&row| view.text_end(row) < long).count()
    }

    /// The key that goes on along the line, and how often.
    fn along(
        &mut self,
        view: &View,
        from: Option<(u16, u16)>,
        at: (u16, u16),
    ) -> Option<(&'static str, usize)> {
        let right = at < self.to;
        // Blanks that stand together may be a tab, until a step shows that each key is a column.
        let (turns, tabs) = match (&self.along, from) {
            (Some(last), Some(from)) => {
                let turns = last.turns + u8::from(last.right != right);
                (turns, view.chars_along(from, at, false) > last.keys)
            }
            _ => (0, true),
        };
        // Past it for the second time: the place is inside a tab.
        if turns > 1 {
            return None;
        }
        let keys = view.chars_along(at, self.to, tabs);
        self.along = Some(Along { right, keys, turns });
        Some((if right { "right" } else { "left" }, keys))
    }

    /// The row that was tapped, which is another one by now if the text has moved.
    fn row_now(&self, rows: &[String], from: &Seen, at: u16) -> u16 {
        let says = |row: u16, words: &str| {
            rows.get(usize::from(row)).is_some_and(|row| bare(row) == words)
        };
        if says(self.to.0, &self.says) && says(from.0.0, bare(&from.1)) {
            return self.to.0;
        }
        let same = (0u16..).zip(rows).filter(|(_, row)| bare(row) == self.says);
        same.map(|(row, _)| row).min_by_key(|row| row.abs_diff(at)).unwrap_or(self.to.0)
    }
}

/// A row without the number of its line, which can count from the cursor.
fn bare(row: &str) -> &str {
    row.trim().trim_start_matches(|c: char| c.is_ascii_digit()).trim_start()
}
