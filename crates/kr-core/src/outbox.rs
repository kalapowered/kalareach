// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What the person said that the machine hasn't confirmed. It is written down with its key, so that
//! nothing said is lost when the system ends the app, and nothing is done twice.

use crate::model::now;
use crate::session::{Attachment, Sending};
use kr_wire::{Failure, Session, SessionState, When, Why};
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
    /// It was written at the shell's prompt, which gets a new number with every command.
    #[serde(default)]
    pub prompt: bool,
    /// An agent reads each message for itself. A line for a shell may count on the one before it.
    #[serde(default)]
    pub agent: bool,
    pub text: String,
    pub files: Vec<Attachment>,
    pub when: When,
    #[serde(default)]
    pub failed: Option<Failure>,
    /// The place of the last item above it, once it has failed: what comes later goes below it.
    #[serde(default)]
    pub after: Option<u64>,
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
    /// The text as the machine reads it: each attached file under the name that it has there,
    /// which is another one if the machine already had a file of that name.
    pub(crate) fn as_saved(&self) -> String {
        let mut text = String::new();
        let mut rest = self.text.as_str();
        while let Some(at) = rest.find('[') {
            text.push_str(&rest[..=at]);
            rest = &rest[at + 1..];
            let named = self.files.iter().find(|held| {
                rest.strip_prefix(&held.name).is_some_and(|after| after.starts_with(']'))
            });
            if let Some(held) = named {
                text.push_str(&held.file.name);
                rest = &rest[held.name.len()..];
            }
        }
        text.push_str(rest);
        text
    }

    /// Whether what is in front now is what it was for. The same name is not enough: a psql that
    /// was started again may be on another database.
    pub(crate) fn fits(&self, now: Option<&Session>) -> bool {
        self.text.len() <= LONGEST
            && now.is_some_and(|now| now.front == self.front || self.prompt && at_prompt(now))
    }

    /// Gives up on it: it went out, and nobody knows whether it arrived.
    pub(crate) fn unsure(&mut self) {
        let text = "This may or may not have arrived. Look before you send it again.".into();
        self.failed = Some(Failure { why: Why::Other, text });
        self.shown = false;
    }
}

/// A shell that waits for a command, and doesn't ask anything itself.
pub(crate) fn at_prompt(session: &Session) -> bool {
    let busy =
        matches!(session.state, SessionState::Working { .. } | SessionState::NeedsYou { .. });
    session.app.as_deref() == Some("shell") && !busy
}

/// Something the person said that no computer has confirmed.
#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct Unconfirmed {
    pub id: String,
    pub machine: String,
    pub session: String,
    /// It went out, so it may have arrived.
    pub sent: bool,
    /// Nothing while it can still get there.
    pub failed: Option<Failure>,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(transparent)]
pub(crate) struct Outbox(pub Vec<Outgoing>);

impl Outbox {
    /// As it was written down, at the next start.
    pub(crate) fn restored(mut self) -> Outbox {
        self.0.retain(|out| !out.taken);
        let too_old = now().saturating_sub(AGAIN.as_millis() as u64);
        let late = |out: &&Outgoing| out.sent.is_some_and(|sent| sent < too_old);
        let waiting = self.0.iter().filter(|out| out.failed.is_none());
        let late: Vec<String> = waiting.filter(late).map(|out| out.id.clone()).collect();
        late.iter().for_each(|id| self.doubt(id));
        self
    }

    /// Nobody knows whether this one arrived. What was said to the same shell after it stays here
    /// too, until the person has looked: `rm` may count on the `cd` before it.
    pub(crate) fn doubt(&mut self, id: &str) {
        let Some(at) = self.0.iter().position(|out| out.id == id) else { return };
        let (before, behind) = self.0.split_at_mut(at + 1);
        let first = &mut before[at];
        first.unsure();
        let to = |out: &Outgoing| (out.machine.clone(), out.session.clone(), out.agent);
        let counts = |out: &&mut Outgoing| {
            !first.agent && to(out) == to(first) && out.failed.is_none() && !out.taken
        };
        for out in behind.iter_mut().filter(counts) {
            out.unsure();
            if out.sent.is_none() {
                let text = "Not sent, because the message before it may not have arrived.".into();
                out.failed = Some(Failure { why: Why::NotNow, text });
            }
        }
    }

    pub(crate) fn get(&mut self, id: &str) -> Option<&mut Outgoing> {
        self.0.iter_mut().find(|out| out.id == id)
    }

    pub(crate) fn remove(&mut self, id: &str) -> Option<Outgoing> {
        let at = self.0.iter().position(|out| out.id == id)?;
        Some(self.0.remove(at))
    }

    pub(crate) fn put_last(&mut self, id: &str) {
        self.0.sort_by_key(|out| out.id == id);
    }

    pub(crate) fn unconfirmed(&self) -> Vec<Unconfirmed> {
        self.0
            .iter()
            .filter(|out| !out.taken && !out.shown)
            .map(|out| Unconfirmed {
                id: out.id.clone(),
                machine: out.machine.clone(),
                session: out.session.clone(),
                sent: out.sent.is_some(),
                failed: out.failed.clone(),
            })
            .collect()
    }

    /// What shows as "sending" in a conversation, or as failed, from the top down.
    pub(crate) fn sending(
        &self,
        machine: &str,
        session: &str,
        connected: bool,
        now: Option<&Session>,
    ) -> Vec<Sending> {
        let mut sending: Vec<Sending> = self
            .0
            .iter()
            .filter(|out| out.machine == machine && out.session == session && !out.shown)
            .map(|out| Sending {
                id: out.id.clone(),
                text: out.text.clone(),
                files: out.files.clone(),
                failed: out.failed.clone(),
                waiting: !connected && out.sent.is_none(),
                again: out.fits(now),
                after: out.after,
            })
            .collect();
        sending.sort_by_key(|sending| sending.after.unwrap_or(u64::MAX));
        sending
    }

    /// What has failed keeps its place from now on: below the item at `last`, the newest one. True
    /// if something got another place.
    pub(crate) fn settle(&mut self, machine: &str, session: &str, last: u64) -> bool {
        let mut settled = false;
        for out in self
            .0
            .iter_mut()
            .filter(|out| out.failed.is_some() && out.machine == machine && out.session == session)
        {
            // A conversation that was lost at the computer counts its places from the start again.
            let after = Some(out.after.map_or(last, |after| after.min(last)));
            settled |= out.after != after;
            out.after = after;
        }
        settled
    }

    /// The machine's item for something said has come. True if something here gave way to it.
    pub(crate) fn came(&mut self, machine: &str, session: &str, text: &str) -> bool {
        let found = self.0.iter_mut().find(|out| {
            out.machine == machine
                && out.session == session
                && out.sent.is_some()
                && out.failed.is_none()
                && !out.shown
                && [out.text.trim(), out.as_saved().trim()].contains(&text.trim())
        });
        let Some(out) = found else { return false };
        // It stays until the machine's reply, which may still say no: another phone can have said
        // the same words.
        out.shown = true;
        self.0.retain(|out| !(out.shown && out.taken));
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kr_wire::FileRef;

    #[test]
    fn a_file_is_named_as_the_machine_saved_it() {
        let file = |name: &str, saved: &str| Attachment {
            name: name.into(),
            file: FileRef {
                path: format!("/tmp/{saved}"),
                name: saved.into(),
                size: 1,
                mime: String::new(),
            },
        };
        let out = Outgoing {
            id: "1".into(),
            machine: "m".into(),
            session: "s".into(),
            key: "k".into(),
            front: 1,
            prompt: false,
            agent: false,
            text: "cat [a.txt] [a-2.txt] [b] [".into(),
            files: vec![file("a.txt", "a-2.txt"), file("a-2.txt", "a-2-2.txt")],
            when: When::Queue,
            failed: None,
            after: None,
            sent: None,
            shown: false,
            taken: false,
        };
        assert_eq!(out.as_saved(), "cat [a-2.txt] [a-2-2.txt] [b] [");
    }
}
