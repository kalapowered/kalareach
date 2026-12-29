// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Whether the program in front asks for a password, and which question it is.

use std::time::Duration;
use tokio::time::Instant;

/// A terminal may stop showing what is typed a moment after the question is printed.
const SOON: Duration = Duration::from_millis(150);
/// An open question can end without a word, so it is looked at again: often while a phone looks at
/// the session.
const SEEN: Duration = Duration::from_millis(500);
const UNSEEN: Duration = Duration::from_secs(60);

#[derive(Default)]
pub struct Question {
    /// The open one: when it was asked, which also names it, and the group of processes in front
    /// that asked it.
    open: Option<(u64, u32)>,
    /// When to look at the terminal.
    pub look: Option<Instant>,
    /// A new line was printed since the last look: what waits now may be another question.
    line: bool,
    /// A phone has answered, and nothing was printed since.
    answered: bool,
}

impl Question {
    pub fn open(&self) -> Option<u64> {
        self.open.map(|(number, _)| number)
    }

    /// Who asked the open one, if `number` names it.
    pub fn asked_by(&self, number: u64) -> Option<u32> {
        self.open.filter(|open| open.0 == number).map(|(_, front)| front)
    }

    pub fn printed(&mut self, bytes: &[u8]) {
        self.line |= bytes.contains(&b'\n');
        self.answered = false;
        self.soon();
    }

    pub fn soon(&mut self) {
        let soon = Instant::now() + SOON;
        self.look = Some(self.look.map_or(soon, |look| look.min(soon)));
    }

    /// A phone's answer has been typed. The terminal may take a moment to show what is typed again.
    pub fn answered(&mut self) {
        (self.open, self.look, self.answered) = (None, None, true);
    }

    /// The command that asked has ended.
    pub fn over(&mut self) {
        (self.open, self.look, self.answered) = (None, None, false);
    }

    /// `front` asks for a password `now`, or nobody does. True when a question began, ended or
    /// gave way to another.
    pub fn see(&mut self, front: Option<u32>, now: u64, watched: bool) -> bool {
        let before = self.open();
        let line = std::mem::take(&mut self.line);
        self.open = front.and_then(|front| match self.open {
            Some((number, asked)) if !line && asked == front => Some((number, asked)),
            _ if self.answered => None,
            _ => Some((now, front)),
        });
        self.look = self.open.map(|_| Instant::now() + if watched { SEEN } else { UNSEEN });
        self.open() != before
    }
}
