// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Lines that a person sends while a command runs. A program that reads gets such a line at once. One
//! that doesn't never gets it: the line waits in the conversation and is typed at the shell's next
//! prompt, unless the person has taken the terminal back first.

use super::{Shell, Unrun, run};
use crate::agents::{self, NAME_THE_FILE, quoter, unnamed};
use crate::hub::{Cx, Done, Mail, Queued, now};
use crate::link::file_ref;
use crate::shell::SET_ASIDE;
use kr_wire::{Got, Why};
use serde_json::json;
use std::pin::pin;
use std::time::Duration;
use tokio::time::{Instant, timeout};

/// What the conversation knows a waiting line by, as an agent's own conversation for its messages.
pub const SHELL_LINES: &str = "shell";
/// A program that reads has a line by then: one that hasn't gets a row, which says that it waits.
const READS_AT_ONCE: Duration = Duration::from_millis(700);

pub struct Line {
    id: String,
    text: String,
    files: Vec<String>,
}

#[derive(Default)]
pub struct Waiting {
    /// The line that is being typed into the program in front, until that has read it or not, and
    /// whether its row shows.
    trying: Option<(Line, bool)>,
    /// The number of the program that let a line lie: the next one isn't tried on it.
    deaf: u64,
    /// Goes up when the person takes the terminal back: no line from before that is typed later.
    taken_back: u64,
    /// The row and the words of a line that waited and is typed at the prompt now. The command that
    /// it starts takes the row's place.
    pub typed: Option<(String, String)>,
    count: u32,
}

impl Shell {
    /// A line that came while a command runs. `to`: the program that the person saw, if it is still
    /// the one in front. `asked`: it has a question up, which the line may answer.
    #[allow(clippy::too_many_arguments)]
    pub fn say_later(
        &mut self,
        cx: &Cx,
        front: u64,
        to: Option<u32>,
        asked: bool,
        text: &str,
        files: &[String],
        done: Done,
    ) {
        if unnamed(text, files) {
            let _ = done.send(agents::no(Why::Unsupported, NAME_THE_FILE));
            return;
        }
        self.waiting.count += 1;
        let line = Line {
            id: format!("line-{}-{:05}", now(), self.waiting.count % 100_000),
            text: text.to_owned(),
            files: files.to_vec(),
        };
        // Whoever sent it need not wait for the program: Stop must not queue up behind this.
        let _ = done.send(Got::Done);
        let free = self.waiting.trying.is_none() && (asked || self.waiting.deaf != front);
        let Some(program) = to.filter(|_| free) else {
            // One that is still being typed came first, so it shows first.
            self.show_trying(cx);
            show(cx, &line);
            return;
        };
        let bytes = self.bytes(&line);
        self.waiting.trying = Some((line, false));
        let taken_back = self.waiting.taken_back;
        let cx = cx.clone();
        tokio::spawn(async move {
            let tried = |read| Mail::Tried { front, taken_back, read };
            // Nothing is left of it for what comes after a program that doesn't read it.
            let mut typing = pin!(cx.type_to(program, &bytes));
            let read = match timeout(READS_AT_ONCE, &mut typing).await {
                Ok(read) => read,
                Err(_) => {
                    cx.mail(tried(None)).await;
                    typing.await
                }
            };
            // A session that has ended has nobody to tell.
            if let Ok(read) = read {
                cx.mail(tried(Some(read))).await;
            }
        });
    }

    /// The program in front has read the line that was typed for it, or has not, or not yet.
    pub fn tried(&mut self, cx: &Cx, front: u64, taken_back: u64, read: Option<bool>) {
        let Some(read) = read else { return self.show_trying(cx) };
        let Some((line, shown)) = self.waiting.trying.take() else { return };
        if read {
            if shown && let Some(message) = cx.waiting(&line.id) {
                cx.put(line.id, message.row(false, false));
            }
            return;
        }
        self.waiting.deaf = front;
        if !shown {
            show(cx, &line);
            if taken_back != self.waiting.taken_back {
                cx.hold(&line.id);
            }
        }
    }

    /// The person stops the command or types at the desk, or a program takes the keyboard: what waits
    /// was written for the prompt as it was, and now only the person sends it.
    pub fn hold_waiting(&mut self, cx: &Cx) {
        self.waiting.taken_back += 1;
        for id in cx.queued(SHELL_LINES) {
            cx.hold(&id);
        }
    }

    /// Types the first line that waits, if `shell` is at its prompt and reads.
    pub fn type_waiting(&mut self, cx: &Cx, shell: u32) {
        let busy = self.run.is_some() || self.unrun.is_some() || self.waiting.trying.is_some();
        if !self.ready || busy || shell == 0 {
            return;
        }
        let Some(id) = cx.queued(SHELL_LINES).into_iter().next() else { return };
        let Some(message) = cx.waiting(&id) else { return };
        let files: Vec<String> = serde_json::from_value(message.send.clone()).unwrap_or_default();
        let line = Line { id, text: message.text.clone(), files };
        // Sent from here on, so it is never typed twice.
        cx.put(line.id.clone(), message.row(false, false));
        let mut bytes = SET_ASIDE.to_vec();
        bytes.extend(self.bytes(&line));
        let typed = agents::with_files(&line.text, &line.files, quoter(&self.reads()));
        self.waiting.typed = Some((line.id.clone(), typed.trim().to_owned()));
        let said = run::Output::new(200);
        self.unrun = Some(Unrun { since: Instant::now(), early: false, said });
        self.ready = false;
        let cx = cx.clone();
        tokio::spawn(async move {
            if !matches!(cx.type_to(shell, &bytes).await, Ok(true)) {
                cx.queue(&line.id, message);
                cx.hold(&line.id);
            }
        });
    }

    /// Gives the line that is being typed its row, if it has none yet.
    fn show_trying(&mut self, cx: &Cx) {
        if let Some((line, shown @ false)) = &mut self.waiting.trying {
            show(cx, line);
            *shown = true;
        }
    }

    /// The line as keys, with the Enter that submits it.
    fn bytes(&self, line: &Line) -> Vec<u8> {
        let write = quoter(&self.reads());
        let mut bytes =
            agents::typed(&agents::with_files(&line.text, &line.files, write), self.paste);
        bytes.push(b'\r');
        bytes
    }
}

/// Its row in the conversation, which says that it waits.
fn show(cx: &Cx, line: &Line) {
    let files = line.files.iter().map(|path| file_ref(path)).collect();
    let (text, send) = (line.text.clone(), json!(line.files));
    let message = Queued { conversation: SHELL_LINES.to_owned(), text, files, send };
    cx.put(line.id.clone(), message.row(true, false));
    cx.queue(&line.id, message);
}
