// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What the person said that the machine hasn't confirmed. It is written down with its key, so that
//! nothing said is lost when the system ends the app, and nothing is done twice.

use crate::model::now;
use crate::session::{Attachment, Sending};
use kr_wire::{Failure, When, Why};
use serde::{Deserialize, Serialize};
use std::time::Duration;

/// How long after it first went out something is sent again by itself. A machine remembers what it
/// has done for a day, so this stays well inside that.
pub(crate) const AGAIN: Duration = Duration::from_secs(60 * 60);
/// No sentence is longer, and a frame has a limit.
pub(crate) const LONGEST: usize = 1024 * 1024;

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Outgoing {
    pub id: String,
    pub machine: String,
    pub session: String,
    /// The same on every try, so that the machine does it once.
    pub key: String,
    /// The program it was said to.
    pub front: u64,
    pub text: String,
    pub files: Vec<Attachment>,
    pub when: When,
    #[serde(default)]
    pub failed: Option<Failure>,
    /// When it first went out, by the clock on the wall.
    #[serde(default)]
    pub sent: Option<u64>,
    /// The machine's item for it is here, so this one doesn't show any more.
    #[serde(default)]
    pub shown: bool,
    /// The machine replied that it has it.
    #[serde(default)]
    pub taken: bool,
}

impl Outgoing {
    /// Gives up on it: it went out, and nobody knows whether it arrived.
    pub(crate) fn unsure(&mut self) {
        let text = "This may or may not have arrived. Look before you send it again.".into();
        self.failed = Some(Failure { why: Why::Other, text });
        self.shown = false;
    }
}

#[derive(Default, Serialize, Deserialize)]
#[serde(transparent)]
pub(crate) struct Outbox(pub Vec<Outgoing>);

impl Outbox {
    /// As it was written down, at the next start.
    pub(crate) fn restored(mut self) -> Outbox {
        self.0.retain(|out| !out.taken);
        let too_old = now().saturating_sub(AGAIN.as_millis() as u64);
        for out in self.0.iter_mut().filter(|out| out.failed.is_none()) {
            if out.sent.is_some_and(|sent| sent < too_old) {
                out.unsure();
            }
        }
        self
    }

    pub(crate) fn get(&mut self, id: &str) -> Option<&mut Outgoing> {
        self.0.iter_mut().find(|out| out.id == id)
    }

    pub(crate) fn remove(&mut self, id: &str) {
        self.0.retain(|out| out.id != id);
    }

    /// What shows as "sending" in a conversation, or as failed.
    pub(crate) fn sending(&self, machine: &str, session: &str) -> Vec<Sending> {
        self.0
            .iter()
            .filter(|out| out.machine == machine && out.session == session && !out.shown)
            .map(|out| Sending {
                id: out.id.clone(),
                text: out.text.clone(),
                files: out.files.clone(),
                failed: out.failed.clone(),
            })
            .collect()
    }

    /// The machine's item for something said has come. True if something here gave way to it.
    pub(crate) fn came(&mut self, machine: &str, session: &str, text: &str) -> bool {
        let found = self.0.iter_mut().find(|out| {
            out.machine == machine
                && out.session == session
                && out.sent.is_some()
                && out.failed.is_none()
                && !out.shown
                && out.text.trim() == text.trim()
        });
        let Some(out) = found else { return false };
        // It stays until the machine's reply, which may still say no: another phone can have said
        // the same words.
        out.shown = true;
        self.0.retain(|out| !(out.shown && out.taken));
        true
    }
}
