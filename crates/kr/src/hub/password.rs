// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Whether the program in front asks for a password, and which question it is.

use crate::term::View;
use std::time::Duration;
use tokio::time::Instant;

/// A terminal may stop showing what is typed a moment after the question is printed.
const SOON: Duration = Duration::from_millis(150);
/// Looked at again, the last one first, for one that takes longer.
const LATER: [Duration; 2] = [Duration::from_secs(2), Duration::from_millis(500)];
/// An open question can end without a word, so it is looked at again: often while a phone looks at
/// the session.
const SEEN: Duration = Duration::from_millis(500);
const UNSEEN: Duration = Duration::from_secs(60);

/// A program that reads without showing what is typed, and what it printed that reads as a
/// question for a password.
pub struct Asker {
    /// The group of processes in front.
    pub front: u32,
    pub prompt: Option<String>,
}

struct Open {
    /// When it was asked, which also names it.
    number: u64,
    front: u32,
    prompt: String,
}

#[derive(Default)]
pub struct Question {
    open: Option<Open>,
    /// When to look at the terminal.
    pub look: Option<Instant>,
    /// Looks still to come after the last output.
    later: usize,
    /// A new line was printed since the last look: what waits now may be another question.
    line: bool,
    /// Somebody has answered, at the desk or from a phone, and nothing was printed since.
    answered: bool,
}

impl Question {
    pub fn open(&self) -> Option<u64> {
        self.open.as_ref().map(|open| open.number)
    }

    /// Who asked the open one, if `number` names it.
    pub fn asked_by(&self, number: u64) -> Option<u32> {
        self.open.as_ref().filter(|open| open.number == number).map(|open| open.front)
    }

    pub fn printed(&mut self, bytes: &[u8]) {
        self.line |= bytes.contains(&b'\n');
        self.answered = false;
        self.later = LATER.len();
        self.soon();
    }

    pub fn soon(&mut self) {
        let soon = Instant::now() + SOON;
        self.look = Some(self.look.map_or(soon, |look| look.min(soon)));
    }

    /// Somebody has typed an answer, or part of one. The terminal may take a moment to show what
    /// is typed again, so nothing is asked until the program prints again.
    pub fn answered(&mut self) {
        (self.open, self.look, self.later, self.answered) = (None, None, 0, true);
    }

    /// The command that asked has ended.
    pub fn over(&mut self) {
        (self.open, self.look, self.later, self.answered) = (None, None, 0, false);
    }

    /// Who reads without showing what is typed `now`, if anybody does. True when a question
    /// began, ended or gave way to another.
    pub fn see(&mut self, asker: Option<Asker>, now: u64, watched: bool) -> bool {
        let before = self.open();
        let line = std::mem::take(&mut self.line);
        let answered = self.answered;
        self.open = asker.and_then(|asker| match self.open.take() {
            // The same one, also when something else printed a line meanwhile.
            Some(open)
                if open.front == asker.front
                    && (!line || asker.prompt.as_ref().is_none_or(|p| *p == open.prompt)) =>
            {
                Some(open)
            }
            _ if answered => None,
            _ => asker.prompt.map(|prompt| Open { number: now, front: asker.front, prompt }),
        });
        self.look = match self.open {
            Some(_) => Some(Instant::now() + if watched { SEEN } else { UNSEEN }),
            None => self.later.checked_sub(1).map(|at| {
                self.later = at;
                Instant::now() + LATER[at]
            }),
        };
        self.open() != before
    }
}

/// What the program asked, if what is on the screen reads as a question for a password: the line
/// that it waits behind, or else a line above that names one. A command that runs in a terminal
/// which was left not to show what is typed prints neither.
pub fn prompt(view: &View) -> Option<String> {
    let rows = view.text_rows();
    let (row, column) = view.cursor();
    let at = usize::from(row).min(rows.len().checked_sub(1)?);
    let waits = rows[at].trim();
    if column > 0 && !waits.is_empty() {
        return Some(waits.to_owned());
    }
    let above = rows[..at].iter().rev().map(|row| row.trim()).find(|row| !row.is_empty())?;
    let words = above.to_lowercase();
    words
        .split(|c: char| !c.is_alphanumeric())
        .any(|word| {
            matches!(word, "password" | "passphrase" | "passcode" | "pin" | "token" | "secret")
        })
        .then(|| above.to_owned())
}
