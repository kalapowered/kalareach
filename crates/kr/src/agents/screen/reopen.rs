// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! pico, which macOS calls nano, can't open a second file. It is left, one question at a time, and
//! the shell starts it again with the file once it is back at its prompt. The words that came with
//! the file wait for the new pico. Nothing is typed ahead: what pico hadn't read, the shell would.

use super::nano::Prompt;
use std::time::{Duration, Instant};

/// How long pico and the shell have to get there.
const LEAVES: Duration = Duration::from_secs(10);

/// What the shell is to start at its next prompt.
pub struct Reopen {
    /// `nano` or `pico`, as the person wrote it.
    pub command: String,
    pub file: String,
    pub words: String,
    since: Instant,
}

impl Reopen {
    pub fn new(command: &str, file: &str, words: &str) -> Reopen {
        let (command, file, words) = (command.to_owned(), file.to_owned(), words.to_owned());
        Reopen { command, file, words, since: Instant::now() }
    }

    /// The prompt that comes now is another one than the one that was waited for.
    pub fn late(&self) -> bool {
        self.since.elapsed() > LEAVES
    }
}

/// A pico that is on its way out.
pub struct Leaving {
    pub file: String,
    pub words: String,
    /// The person chose to save what is open.
    save: bool,
    since: Instant,
    /// The question that was answered last.
    answered: Prompt,
}

pub enum Step {
    Type(&'static [u8]),
    /// It has changes that nobody knew of, so it stays open.
    Stay,
}

impl Leaving {
    pub fn new(file: String, words: String, save: bool) -> Leaving {
        Leaving { file, words, save, since: Instant::now(), answered: Prompt::Text }
    }

    /// A question that comes now is the person's own.
    pub fn late(&self) -> bool {
        self.since.elapsed() > LEAVES
    }

    /// What to do about what pico asks now.
    pub fn asked(&mut self, prompt: Prompt) -> Option<Step> {
        if prompt == self.answered {
            return None;
        }
        self.answered = prompt;
        match prompt {
            Prompt::YesNo if self.save => Some(Step::Type(b"y")),
            Prompt::Name if self.save => Some(Step::Type(b"\r")),
            Prompt::YesNo => Some(Step::Stay),
            _ => None,
        }
    }
}
