// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Typing a line at the shell's prompt, where something half-typed may stand: a key first has the
//! shell put that aside, and only once the shell says that it has, the line follows. Otherwise the
//! two could run as one.

use super::waiting::{SHELL_LINES, keep};
use super::{Shell, Unrun, asks_for_more, run};
use crate::agents::{self, quoter};
use crate::hub::{Cx, Done};
use crate::shell::set_aside;
use crate::system;
use crate::term::View;
use kr_wire::{Got, Why};
use std::time::Duration;
use tokio::time::Instant;

/// A shell that hasn't answered the key by now gets it once more: the first one may have ended what
/// waited for a key, such as Ctrl+V.
const AGAIN: Duration = Duration::from_millis(700);
/// By now it doesn't answer.
const ANSWERS: Duration = Duration::from_secs(2);

const IN_THE_WAY: &str = "Nothing was sent, because something half-typed stands at the prompt. Open \
                          Terminal to see it.";
pub(super) const TYPED: &str =
    "Nothing was sent, because something else was typed just now. Look, then send it again.";
pub(super) const STARTED: &str = "Nothing was sent, because a command started just before.";
const RESTARTS: &str = "Nothing was sent, because KalaReach restarts right now. Send it again.";

/// Who waits for the line.
pub(super) enum Of {
    /// The person who has just sent it, or tapped a button.
    Phone(Done),
    /// A row in the conversation.
    Row(String),
}

pub(super) struct Typing {
    pub text: String,
    pub files: Vec<String>,
    pub of: Of,
}

/// Lines that wait for the shell's word that nothing else stands at its prompt.
pub(super) struct Asking {
    cx: Cx,
    lines: Vec<Typing>,
    since: Instant,
    twice: bool,
    /// The shell's word, or why the lines don't go to it any more.
    said: Option<Got>,
}

impl Shell {
    /// Types a line at the prompt, or behind the lines that are about to be typed there.
    pub(super) async fn type_at_prompt(&mut self, cx: &Cx, line: Typing) {
        if let Some(asking) = &mut self.asking {
            asking.lines.push(line);
            return;
        }
        // What is said after a line that waits for more is the rest of it.
        if self.unrun.is_some() {
            return self.type_lines(cx, vec![line], b"").await;
        }
        let key = set_aside(&self.reads());
        // A program that the shell runs to pick something has no such key. And a shell that an
        // earlier version set up doesn't answer it: remove `asides` once none of those is open.
        let shell = |pid| system::program(pid).is_some_and(|it| system::is_shell(&it.name));
        if !self.asides || !cx.program().is_none_or(shell) {
            return self.type_lines(cx, vec![line], &key).await;
        }
        let since = Instant::now();
        let refused = Some(agents::type_in(cx, &key).await).filter(|got| *got != Got::Done);
        let (cx, lines) = (cx.clone(), vec![line]);
        self.asking = Some(Asking { cx, lines, since, twice: false, said: refused });
    }

    /// The shell says that nothing stands at its prompt.
    pub(super) fn aside(&mut self) {
        if let Some(asking) = &mut self.asking {
            asking.said.get_or_insert(Got::Done);
        }
    }

    /// Something came in between, so what is about to be typed isn't.
    pub(super) fn not_typed(&mut self, why: &'static str) {
        if let Some(asking) = &mut self.asking {
            asking.said = Some(agents::no(Why::NotNow, why));
        }
    }

    /// The main process ends, and the next one knows nothing of these lines.
    pub fn restarts(&mut self) {
        self.not_typed(RESTARTS);
    }

    /// When to look again at what the shell says to the key.
    pub fn answers_by(&self) -> Option<Instant> {
        let asking = self.asking.as_ref()?;
        Some(asking.since + if asking.twice { ANSWERS } else { AGAIN })
    }

    /// Types what waits for the shell's word once that has come, and gives it back if it doesn't.
    pub async fn go_on(&mut self, view: &View) {
        let key = set_aside(&self.reads());
        let Some(asking) = &mut self.asking else { return };
        let said = match asking.said.take() {
            Some(said) => said,
            None if asking.since.elapsed() < if asking.twice { ANSWERS } else { AGAIN } => return,
            // Its keys are somebody else's now. That nothing stands there is what counts.
            None if view.at_prompt() => Got::Done,
            None if !asking.twice => {
                asking.twice = true;
                let _ = asking.cx.type_in(&key).await;
                return;
            }
            None => agents::no(Why::NotNow, IN_THE_WAY),
        };
        let Some(Asking { cx, lines, .. }) = self.asking.take() else { return };
        if said == Got::Done {
            return self.type_lines(&cx, lines, b"").await;
        }
        for line in lines {
            match line.of {
                Of::Phone(done) => answer(&cx, done, said.clone()),
                Of::Row(id) => keep(&cx, &id),
            }
        }
    }

    /// Types the lines behind `keys`, each with the Enter that submits it.
    pub(super) async fn type_lines(&mut self, cx: &Cx, mut lines: Vec<Typing>, keys: &[u8]) {
        // Somebody may have deleted or held one that waited.
        let queued = cx.queued(SHELL_LINES);
        lines.retain(|line| !matches!(&line.of, Of::Row(id) if !queued.contains(id)));
        let Some(last) = lines.last() else { return };
        if self.run.is_none() && self.marked {
            // Wide enough that nothing the shell says about a line is broken in two.
            let said = || run::Output::new(200);
            let since = Instant::now();
            let unrun =
                self.unrun.get_or_insert_with(|| Unrun { since, more: false, said: said() });
            (unrun.since, unrun.more) = (since, asks_for_more(&last.text));
            (self.ready, self.waiting.prompted) = (false, None);
        }
        let write = quoter(&self.reads());
        let mut bytes = keys.to_vec();
        let mut waited = Vec::new();
        for line in &lines {
            let text = agents::with_files(&line.text, &line.files, write);
            bytes.extend(agents::typed(&text, self.paste));
            bytes.push(b'\r');
            if let Of::Row(id) = &line.of
                && let Some(message) = cx.waiting(id)
            {
                // Sent from here on, so it is never typed twice.
                cx.put(id.clone(), message.row(false, false));
                self.waiting.typed = Some((id.clone(), text.trim().to_owned()));
                waited.push((id.clone(), message));
            }
        }
        let got = agents::type_in(cx, &bytes).await;
        if !matches!(got, Got::Done) {
            for (id, message) in waited {
                cx.queue(&id, message);
                keep(cx, &id);
            }
        }
        for line in lines {
            if let Of::Phone(done) = line.of {
                answer(cx, done, got.clone());
            }
        }
    }
}

pub(super) fn answer(cx: &Cx, done: Done, got: Got) {
    // An app that says nothing about a refused message still shows the screen.
    if let Got::No { failure } = &got {
        cx.say_on_screen(&failure.text);
    }
    // Whoever asked may be gone, and that is fine.
    let _ = done.send(got);
}
