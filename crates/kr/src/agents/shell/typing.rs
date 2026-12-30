// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Typing a line at the shell's prompt, where something half-typed may stand: a key first has the
//! shell put that aside, and only once the shell says that it has, the line follows. Otherwise the
//! two could run as one.

use super::waiting::{SHELL_LINES, keep, keep_from, keep_rest};
use super::{Shell, Unrun, run};
use crate::agents;
use crate::hold::{Closed, Desk, TypedIf};
use crate::hub::{Cx, Done};
use crate::term::View;
use crate::{plugins, shells};
use kr_wire::{Got, Why};
use std::time::Duration;
use tokio::time::Instant;

/// A shell that hasn't answered the key by now gets it once more: the first one may have ended what
/// waited for a key, such as Ctrl+V.
const AGAIN: Duration = Duration::from_millis(700);
/// By now it doesn't answer.
const ANSWERS: Duration = Duration::from_secs(2);
/// A shell reads the key only once its prompt is there, and some prompts look at a large repository
/// first. Both times above begin then.
pub(super) const DRAWS: Duration = Duration::from_secs(30);

pub(super) const IN_THE_WAY: &str = "Something is typed at the prompt already. Send or clear it \
    in Terminal, then send this again.";
pub(super) const TYPED: &str =
    "Nothing was sent, because something else was typed just now. Look, then send it again.";
pub(super) const STARTED: &str = "Nothing was sent, because a command started just before.";
const LATE: &str = "Nothing was sent, because the shell took too long. Send it again.";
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
    /// Until their paths are in the text.
    pub files: Vec<String>,
    pub of: Of,
    /// A button's line, which is no rest of one that goes on.
    pub own: bool,
}

/// A line that waits for the shell's word that nothing else stands at its prompt.
pub(super) struct Asking {
    cx: Cx,
    line: Typing,
    /// What the person has sent since.
    behind: Vec<Typing>,
    since: Instant,
    twice: bool,
    /// What had been typed before the shell got the key: that makes way.
    before: Desk,
    /// The shell took a paste as one before it got the key. fish doesn't while it works on that.
    paste: bool,
    /// The shell's word, or why the line doesn't go to it any more.
    said: Option<Got>,
}

impl Shell {
    /// Types a line at the prompt, or behind the one that is about to be typed there.
    pub(super) async fn type_at_prompt(&mut self, cx: &Cx, line: Typing) {
        // Asked for first, so that nothing half-typed is put aside for a line that can't be typed.
        let reads = self.reads();
        if written_out(&line, &reads).and_then(|text| reads.open(&text)).is_none() {
            return give_back(cx, line, agents::no(Why::Other, agents::NOT_WRITTEN));
        }
        if let Some(asking) = &mut self.asking {
            asking.behind.push(line);
            return;
        }
        // What is said after a line that waits for more is the rest of it.
        if self.unrun.is_some() && !line.own {
            return self.type_line(cx, line, b"", None).await;
        }
        if self.goes_on {
            return give_back(cx, line, agents::no(Why::NotNow, IN_THE_WAY));
        }
        let key = reads.aside_keys();
        // A program that the shell runs to pick something has no such key. And a shell that an
        // earlier version set up doesn't answer it: remove `asides` once none of those is open.
        if self.asides == Some(false) || !cx.program().is_none_or(plugins::runs_shell) {
            return self.type_line(cx, line, &key, None).await;
        }
        let (since, before) = (Instant::now(), cx.desk());
        let refused = Some(agents::type_in(cx, &key).await).filter(|got| *got != Got::Done);
        let (cx, behind) = (cx.clone(), Vec::new());
        let (twice, paste) = (false, self.paste);
        self.asking = Some(Asking { cx, line, behind, since, twice, before, paste, said: refused });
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

    /// Somebody types in a phone's Terminal. What came before the key makes way with the rest, but
    /// what comes from there on would stand in front of the line, or go with a Ctrl-C of ours.
    pub fn typed_beside(&mut self) {
        (self.wipe, self.theirs) = (None, true);
        self.not_typed(TYPED);
    }

    /// The main process ends, and the next one knows nothing of this line.
    pub fn restarts(&mut self) {
        self.not_typed(RESTARTS);
    }

    /// When to look again at what the shell says to one of our keys.
    pub fn answers_by(&self) -> Option<Instant> {
        let asked = self.asking.as_ref().map(|asking| {
            let answers = asking.since + self.patience();
            asking.cx.by().map_or(answers, |by| answers.min(by))
        });
        asked.into_iter().chain(self.wipes_at()).min()
    }

    /// How long the shell has for its answer from `since` on.
    fn patience(&self) -> Duration {
        let twice = self.asking.as_ref().is_some_and(|asking| asking.twice);
        match self.asides != Some(false) && !self.ready {
            true => DRAWS,
            false if twice => ANSWERS,
            false => AGAIN,
        }
    }

    /// The prompt is there, so the shell reads the key now.
    pub(super) fn reads_key(&mut self) {
        if let Some(asking) = self.asking.as_mut().filter(|_| !self.ready) {
            asking.since = Instant::now();
        }
    }

    /// Types what waits for the shell's word once that has come, and gives it back if it doesn't.
    pub async fn go_on(&mut self, cx: &Cx, view: &View) {
        self.type_wipe(cx).await;
        let (key, patience) = (self.reads().aside_keys(), self.patience());
        let Some(asking) = &mut self.asking else { return };
        let said = match asking.said.take() {
            _ if asking.cx.is_late() => agents::no(Why::NotNow, LATE),
            Some(said) => said,
            None if asking.since.elapsed() < patience => return,
            // Its keys are somebody else's now. That nothing stands there is what counts.
            None if view.at_prompt() => Got::Done,
            None if !asking.twice => {
                asking.twice = true;
                let _ = asking.cx.type_in(&key).await;
                return;
            }
            None => agents::no(Why::NotNow, IN_THE_WAY),
        };
        let Some(Asking { cx, line, behind, before, paste, .. }) = self.asking.take() else {
            return;
        };
        if said == Got::Done {
            self.paste |= paste;
            if line.own {
                // The line that waited for more has made way.
                self.unrun = None;
            }
            self.type_line(&cx, line, b"", Some(before)).await;
            for line in behind {
                self.say_line(&cx, line).await;
            }
            return;
        }
        for line in [line].into_iter().chain(behind) {
            give_back(&cx, line, said.clone());
        }
    }

    /// Types the line behind `keys`, with the Enter that submits it. `alone`: only if nobody has
    /// typed or pressed Ctrl-C since.
    pub(super) async fn type_line(
        &mut self,
        cx: &Cx,
        mut line: Typing,
        keys: &[u8],
        alone: Option<Desk>,
    ) {
        let message = match &line.of {
            Of::Phone(_) => None,
            // Somebody may have deleted or held it, or stopped what waits a moment ago.
            Of::Row(id) if !cx.queued(SHELL_LINES).contains(id) || cx.stops_now() => return,
            Of::Row(id) => cx.waiting(id),
        };
        let reads = self.reads();
        let at_prompt = self.run.is_none() && self.marked;
        let before = self.unrun.as_ref().map_or("", |unrun| &unrun.typed);
        let written = written_out(&line, &reads);
        let can_be = written.is_some();
        line.text = written.unwrap_or(line.text);
        let typed = format!("{before}{}\n", line.text);
        let more = if at_prompt { reads.open(&typed) } else { Some(false) };
        let Some(more) = more.filter(|_| can_be) else {
            return give_back(cx, line, agents::no(Why::Other, agents::NOT_WRITTEN));
        };
        if self.run.is_some() {
            // A program reads by itself since the Stop, and this mustn't be thrown away.
            self.wipe = None;
        }
        let was_ready = self.ready;
        let starts = at_prompt && self.unrun.is_none();
        if at_prompt {
            // Wide enough that nothing the shell says about a line is broken in two.
            let said = || run::Output::new(200);
            let since = Instant::now();
            let said = self.unrun.take().map_or_else(said, |unrun| unrun.said);
            self.unrun = Some(Unrun { since, more, typed, said, reads });
            (self.ready, self.waiting.prompted) = (false, None);
        }
        let mut bytes = keys.to_vec();
        bytes.extend(agents::typed(&line.text, self.paste));
        bytes.push(b'\r');
        if let (Of::Row(id), Some(message)) = (&line.of, &message) {
            // Sent from here on, so it is never typed twice.
            cx.put(id.clone(), message.row(false, false));
            self.waiting.typed = Some((id.clone(), line.text.trim().to_owned()));
            self.must_save();
        }
        let got = match alone {
            None => agents::type_in(cx, &bytes).await,
            Some(since) => match cx.type_alone(&since, None, &bytes).await {
                Ok(TypedIf::Done) => Got::Done,
                Ok(TypedIf::Refused { failed }) if failed == "late" => {
                    agents::no(Why::NotNow, LATE)
                }
                Ok(TypedIf::Refused { .. }) => agents::no(Why::NotNow, TYPED),
                Ok(_) => agents::unread(),
                Err(Closed) => agents::no(Why::Gone, "This session has ended."),
            },
        };
        if starts && got != Got::Done {
            // Nothing stands at the prompt then, so the next line needn't wait for another one.
            (self.unrun, self.ready) = (None, was_ready);
        }
        match line.of {
            Of::Phone(done) => answer(cx, done, got),
            Of::Row(id) => {
                if !matches!(got, Got::Done)
                    && let Some(message) = message
                {
                    cx.queue(&id, message);
                    // By itself, as its row says that it was sent and not that it waits.
                    keep(cx, &id);
                    keep_rest(cx, &id);
                }
            }
        }
    }
}

/// A line with the paths of its files in it. None if this shell's plugin can't write one.
fn written_out(line: &Typing, reads: &shells::Shell) -> Option<String> {
    agents::with_files(&line.text, &line.files, |file| reads.quote(file))
}

/// Says why a line wasn't typed.
pub(super) fn give_back(cx: &Cx, line: Typing, why: Got) {
    match line.of {
        Of::Phone(done) => answer(cx, done, why),
        // The second line of a message before it, in a shell that takes no paste as one: so this one
        // goes on waiting for the prompt after that. What the desk starts holds it by itself.
        Of::Row(_) if why == agents::no(Why::NotNow, STARTED) => {}
        Of::Row(id) => match why {
            Got::No { failure } => keep_from(cx, &id, &failure.text),
            _ => keep_rest(cx, &id),
        },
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
