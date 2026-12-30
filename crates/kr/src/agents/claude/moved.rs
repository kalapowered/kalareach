// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! One left arrow moves a conversation into Claude Code's background service. The Claude Code in
//! front only shows it from then on, or a list of all of them, and a process that isn't below it
//! runs it on. Its hooks are ours, and what the phone sends must not reach another conversation.

use super::follow::Follow;
use super::{screen, sessions};
use crate::hub::now;
use crate::system;
use kr_wire::What;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// A process that turned out not to be ours is asked about again after this.
const AGAIN: Duration = Duration::from_secs(2);
/// How long something else has to be on the screen before Conversation says so.
const PASSING: Duration = Duration::from_millis(1500);

const LIST: &str = "Claude Code shows its list of conversations. Open this one in Terminal first.";
const OTHER: &str = "Claude Code shows another conversation. Open this one in Terminal first.";

#[derive(Default)]
pub struct Moved {
    /// The process in front whose conversation went into the background.
    pub viewer: Option<u32>,
    /// Where Claude Code keeps its files.
    pub config: PathBuf,
    strangers: BTreeMap<u32, Instant>,
    /// What the list and the line above the prompt call this conversation.
    name: String,
    /// What is on the screen instead of it, since when, and whether Conversation has said so.
    away: Option<(&'static str, Instant, bool)>,
}

impl Follow {
    /// Whether a hook of this process belongs to our conversation. One that runs below ours
    /// doesn't, and neither does another conversation from the list.
    pub(super) fn takes(&mut self, pid: u32, config: PathBuf) -> bool {
        if self.owner == Some(pid) {
            self.moved.config = config;
            return true;
        }
        if self.moved.strangers.get(&pid).is_some_and(|since| since.elapsed() < AGAIN) {
            return false;
        }
        let before = std::mem::replace(&mut self.moved.config, config);
        let of = |pid| sessions::of(&self.moved.config, pid).unwrap_or_default();
        let viewer = self.moved.viewer.or(self.owner);
        let ours = match viewer.and_then(|viewer| of(viewer).parked_job_id) {
            Some(job) => {
                let theirs = of(pid);
                let same = theirs.job_id == Some(job);
                if same {
                    self.moved.viewer = viewer;
                    self.moved.name = theirs.name.unwrap_or_default();
                    // The same conversation in another file: nothing to say about that.
                    self.path = None;
                    self.calls.clear();
                }
                same
            }
            None => {
                let free = !self.owner.is_some_and(system::alive) || pid == self.program.pid;
                if free {
                    self.moved.viewer = None;
                }
                free
            }
        };
        if ours {
            self.owner = Some(pid);
            self.moved.strangers.clear();
        } else {
            self.moved.config = before;
            self.moved.strangers.insert(pid, Instant::now());
        }
        ours
    }

    /// Whether this Claude Code runs in a pane, away from ours. A conversation in the background
    /// has another terminal too.
    pub(super) fn in_a_pane(&self, pid: u32, config: &Path) -> bool {
        !system::same_terminal(pid, self.program.pid)
            && sessions::of(config, pid).unwrap_or_default().job_id.is_none()
    }

    /// Why what is typed wouldn't reach our conversation, as far as the screen says. While it
    /// shows neither a list nor a prompt, what it showed last still holds.
    pub(super) fn elsewhere(&mut self) -> Option<&'static str> {
        let rows = self.screen.rows();
        let found = if screen::list(&rows) {
            Some(Some(LIST))
        } else if screen::prompt(&rows).is_some() {
            let ours = match screen::named(&rows).filter(|_| self.moved.viewer.is_some()) {
                Some(shown) => self.is_called(shown.trim_end_matches('…')),
                None => true,
            };
            Some((!ours).then_some(OTHER))
        } else {
            None
        };
        if let Some(found) = found {
            match (found, self.moved.away) {
                (Some(why), Some((old, ..))) if old == why => {}
                (Some(why), _) => self.moved.away = Some((why, Instant::now(), false)),
                (None, _) => self.moved.away = None,
            }
        }
        self.moved.away.map(|(why, ..)| why)
    }

    /// Something else is on the screen, as it was seen last.
    pub(super) fn is_away(&self) -> bool {
        self.moved.away.is_some()
    }

    fn is_called(&mut self, shown: &str) -> bool {
        if !self.moved.name.starts_with(shown) {
            // Claude Code names a conversation when it has read enough of it.
            let process = self.owner.and_then(|owner| sessions::of(&self.moved.config, owner));
            self.moved.name = process.and_then(|process| process.name).unwrap_or_default();
        }
        self.moved.name.starts_with(shown)
    }

    /// Says in Conversation that the terminal shows something else, once it stays.
    pub(super) fn watch_shown(&mut self) {
        self.elsewhere();
        if let Some((why, since, said)) = &mut self.moved.away
            && !*said
            && since.elapsed() >= PASSING
        {
            *said = true;
            let text = if *why == LIST {
                "Claude Code shows its list of conversations in Terminal."
            } else {
                "Claude Code shows another conversation in Terminal."
            };
            let what = What::Note { text: text.to_owned(), bad: false };
            self.cx.put(format!("shown:{}", now()), what);
        }
    }

    /// The process in front has ended and the conversation hasn't.
    pub(super) fn left_behind(&self) {
        if self.moved.viewer.is_some() && self.owner.is_some_and(system::alive) {
            let text = "The conversation goes on in the background. `claude agents` shows it.";
            let what = What::Note { text: text.to_owned(), bad: false };
            self.cx.put("claude:left", what);
        }
    }
}
