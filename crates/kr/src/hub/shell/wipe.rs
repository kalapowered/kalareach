// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! A clean prompt after a Stop from a phone. The shell may have read the start of a line that the Stop
//! takes back. And between a command and its prompt it may notice the Ctrl-C only at the next key,
//! which that then takes with it. Either would spoil what is typed next. So once the shell reads at
//! its prompt, a key of ours has it throw away what was typed there, and say so. What the phone sends
//! waits for that. Another Ctrl-C would do harm: it ends what the shell runs before its prompt.

use super::Shell;
use super::typing::DRAWS;
use crate::hold::TypedIf;
use crate::hub::Cx;
use std::time::Duration;
use tokio::time::Instant;

/// How often to look whether the shell reads. The Ctrl-C goes in beside this and is said first, so
/// the key also waits this long to come behind it.
const LOOKS: Duration = Duration::from_millis(100);
/// How long the shell has to answer the key.
const ANSWERS: Duration = Duration::from_millis(500);
/// How often it is asked.
const TIMES: u8 = 3;
/// What still runs after this has survived the Ctrl-C, and may read an answer.
const ENDS: Duration = Duration::from_secs(2);

pub(super) struct Wipe {
    /// When to type the key, or to look again. Not while a command runs.
    at: Option<Instant>,
    /// The Ctrl-C, or the prompt after it.
    since: Instant,
    asked: u8,
}

impl Shell {
    /// A phone has pressed Ctrl-C, for a command or at the prompt.
    pub(super) fn wipe_after_stop(&mut self) {
        // A session from before this key goes without. Remove this once none of those is open.
        if self.marked && self.wipes {
            let since = Instant::now();
            let at = self.run.is_none().then_some(since + LOOKS);
            self.wipe = Some(Wipe { at, since, asked: 0 });
        }
    }

    /// The shell draws its prompt.
    pub(super) fn wipes_at_prompt(&mut self) {
        if let Some(wipe) = &mut self.wipe {
            wipe.since = Instant::now();
            wipe.at = Some(wipe.since + LOOKS);
        }
    }

    /// A command runs, which was typed before the Ctrl-C.
    pub(super) fn wipes_later(&mut self) {
        if let Some(wipe) = &mut self.wipe {
            (wipe.at, wipe.asked) = (None, 0);
        }
    }

    /// Nothing that was typed before stands at the prompt.
    pub(super) fn wiped(&mut self) {
        let asked = self.wipe.as_ref().is_some_and(|wipe| wipe.asked > 0);
        if self.run.is_none() && asked {
            self.wipe = None;
            (self.ready, self.between) = (true, false);
        }
    }

    pub(super) fn wipes_at(&self) -> Option<Instant> {
        self.wipe.as_ref()?.at
    }

    /// What the shell gets now it may only read at its prompt.
    pub(super) fn ends(&self) -> bool {
        self.wipe.as_ref().is_some_and(|wipe| wipe.since.elapsed() < ENDS)
    }

    /// Types the key when it is time to.
    pub(super) async fn type_wipe(&mut self, cx: &Cx) {
        let Some(wipe) = &mut self.wipe else { return };
        if wipe.at.is_none_or(|at| at > Instant::now()) {
            return;
        }
        if wipe.asked == TIMES || wipe.since.elapsed() > DRAWS {
            // The next line has its own key, and is refused if the shell doesn't answer that either.
            self.wipe = None;
            return;
        }
        // Windows doesn't tell how the shell reads. There only its mark does.
        let reads = cx.edits().await && (self.ready || !cfg!(windows));
        wipe.at = Some(Instant::now() + if reads { ANSWERS } else { LOOKS });
        if !reads {
            return;
        }
        wipe.asked += 1;
        // Not every shell can drop the start of a line that goes on by a key.
        let keys = if self.goes_on { b"\x03".to_vec() } else { self.reads().wipe_keys() };
        // What somebody has just typed is theirs and stays.
        if let Ok(TypedIf::Done) = cx.type_alone(&cx.desk(), None, &keys).await {
            self.goes_on = false;
        }
    }
}
