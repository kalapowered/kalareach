// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! pico, which macOS calls nano, can't open a second file. It is left, one question at a time, and
//! the shell starts it again with the file once it is back at its prompt. The words that came with
//! the file wait for the new pico. Nothing is typed ahead: what pico hadn't read, the shell would.

use super::nano::Prompt;
use crate::hub::{Done, Parcel};
use kr_wire::Got;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

/// How long pico and the shell have to get there.
const LEAVES: Duration = Duration::from_secs(10);

/// The answer to "Save and open". The phone keeps the message until it hears that the new pico has
/// the file and the words. The first answer counts.
#[derive(Clone)]
pub struct Opening(Arc<Mutex<Option<Done>>>);

impl Opening {
    pub fn new(done: Done) -> Opening {
        Opening(Arc::new(Mutex::new(Some(done))))
    }

    pub fn answer(&self, got: Got) {
        if let Some(done) = self.0.lock().unwrap_or_else(PoisonError::into_inner).take() {
            // Whoever asked may be gone, and that is fine.
            let _ = done.send(got);
        }
    }
}

/// What the new pico is to get once it shows its text.
#[derive(Default)]
pub struct Arrival {
    pub words: String,
    pub opening: Option<Opening>,
    /// What the last instance of a plugin left for the next one.
    pub parcel: Option<Parcel>,
}

/// What the shell is to start at its next prompt.
pub struct Reopen {
    /// `nano` or `pico`, as the person wrote it.
    pub command: String,
    pub file: Option<String>,
    pub arrival: Arrival,
    since: Instant,
}

impl Reopen {
    pub fn new(command: &str, file: Option<String>, arrival: Arrival) -> Reopen {
        let command = command.to_owned();
        Reopen { command, file, arrival, since: Instant::now() }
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
    /// Set where the person chose to save what is open: whom to tell how that went.
    opening: Option<Opening>,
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
    pub fn new(file: String, words: String, opening: Option<Opening>) -> Leaving {
        Leaving { file, words, opening, since: Instant::now(), answered: Prompt::Text }
    }

    /// pico is back at its text after the name, and says why it couldn't write the file.
    pub fn failed(&self, prompt: Prompt, status: &str) -> Option<&Opening> {
        let says = status.starts_with("Cannot") || status.contains("rror");
        let back = self.answered == Prompt::Name && prompt == Prompt::Text;
        self.opening.as_ref().filter(|_| back && says)
    }

    /// A question that comes now is the person's own.
    pub fn late(&self) -> bool {
        self.since.elapsed() > LEAVES
    }

    /// Questions may still come, or pico may still be there to read what is typed.
    pub fn busy(&self) -> bool {
        !self.late() && self.answered != Prompt::Name
    }

    /// What to do about what pico asks now. Each question is answered once, in its turn: one that
    /// comes again, after a save that failed, is the person's own.
    pub fn asked(&mut self, prompt: Prompt) -> Option<Step> {
        let step = match (self.answered, prompt) {
            (Prompt::Text, Prompt::YesNo) if self.opening.is_some() => Step::Type(b"y"),
            (Prompt::YesNo, Prompt::Name) => Step::Type(b"\r"),
            (Prompt::Text, Prompt::YesNo) => Step::Stay,
            _ => return None,
        };
        self.answered = prompt;
        Some(step)
    }
}
