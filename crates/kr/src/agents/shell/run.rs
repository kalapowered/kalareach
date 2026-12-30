// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! One command and its output, as the item in the conversation that it becomes.

use super::links::Links;
use crate::hub::Cx;
use crate::term::Settler;
use kr_wire::{RunState, What};
use serde::{Deserialize, Serialize};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::sync::Notify;
use tokio::time::{Instant, sleep, timeout};

/// The raw output kept for one command. The holder keeps the rest of the terminal.
const KEEP: usize = 1 << 20;
/// How much of the end the item is made from.
const PREVIEW: usize = 32 << 10;
const LINES: usize = 40;
/// How many lines of the output the preview is read from. Few, so that the settler keeps every row
/// it has made for the next time, also when lines wrap.
const PREVIEW_LINES: usize = 400;
/// A command that ended sooner than this ran into something, or only printed an answer.
const QUICK: u64 = 5000;
/// The item changes at most this often while the command runs.
const EVERY: Duration = Duration::from_millis(200);
/// After this long without output, a preview starts from scratch.
const QUIET: Duration = Duration::from_secs(5);

#[derive(Clone, Serialize, Deserialize)]
pub struct Output {
    pub raw: Vec<u8>,
    /// The start was dropped.
    pub trimmed: bool,
    pub cols: u16,
}

impl Output {
    pub fn new(cols: u16) -> Output {
        Output { raw: Vec::new(), trimmed: false, cols }
    }

    fn add(&mut self, bytes: &[u8]) {
        self.raw.extend_from_slice(bytes);
        // Dropped in larger pieces, so that a flood doesn't move it all every time.
        if self.raw.len() > KEEP + KEEP / 4 {
            let drop = self.raw.len() - KEEP;
            self.raw.drain(..drop);
            self.trimmed = true;
        }
    }

    /// The last `most` bytes, from the start of a line when some are left out and a line starts
    /// early enough. One line can be very long.
    pub fn end(&self, most: usize) -> &[u8] {
        if self.raw.len() <= most {
            return &self.raw;
        }
        let end = &self.raw[self.raw.len() - most..];
        end[..most / 2].iter().position(|&b| b == b'\n').map_or(end, |at| &end[at + 1..])
    }

    /// [`Self::end`], and no more lines of it than this.
    fn last_lines(&self, most: usize, lines: usize) -> &[u8] {
        let end = self.end(most);
        let ends = end.iter().enumerate().rev().filter(|(_, byte)| **byte == b'\n');
        ends.map(|(at, _)| &end[at + 1..]).nth(lines).unwrap_or(end)
    }

    /// Everything that is kept, as it looked.
    pub fn text(&self) -> String {
        let mut settler = Settler::new(self.cols);
        let end = self.end(KEEP);
        settler.feed(end);
        let (text, above) = settler.tail(usize::MAX);
        match above || self.trimmed || end.len() < self.raw.len() {
            true => format!("[Earlier lines aren't kept]\n{text}"),
            false => text,
        }
    }
}

pub struct Command {
    pub id: String,
    pub title: String,
    /// Given when it isn't the folder of the command before.
    pub folder: Option<String>,
    pub since: Instant,
    /// An agent's command.
    pub agent: bool,
    /// A restart found the conversation too long to keep whole, and this row not in it any more.
    /// Putting it while it runs would show it below all that came since.
    pub dropped: bool,
    /// The program took the terminal to talk with the person itself.
    pub interactive: bool,
    /// A password is asked for now.
    asks: bool,
    /// Something is asked in the line now, and a card shows it.
    waits: bool,
    pub output: Output,
    /// What still comes is the shell's own.
    over: bool,
    /// Reads the preview, and serves again the next time: making one is a row of memory for each
    /// line of output, and five times a second that is more than the allocator of the static Linux
    /// program gives back.
    preview: Option<Settler>,
    state: RunState,
    exit: Option<i32>,
    took: Option<u64>,
}

impl Command {
    pub fn new(id: String, title: String, output: Output) -> Command {
        Command {
            id,
            title,
            folder: None,
            since: Instant::now(),
            agent: false,
            dropped: false,
            interactive: false,
            asks: false,
            waits: false,
            output,
            over: false,
            preview: None,
            state: RunState::Running,
            exit: None,
            took: None,
        }
    }

    /// An agent's own module shows what it does. What it printed shows here only when that says
    /// nothing: it was asked for one answer, or it failed or ended at once.
    fn hidden(&self) -> bool {
        let quick = self.took.is_some_and(|took| took < QUICK);
        self.agent && self.interactive && self.state != RunState::Failed && !quick
    }

    fn put(&mut self, cx: &Cx, links: &Links) {
        let (output, more) = match self.hidden() {
            true => (String::new(), false),
            false => {
                let cols = self.output.cols;
                if self.preview.as_ref().is_some_and(|settler| settler.cols() != cols) {
                    self.preview = None;
                }
                let settler = self.preview.get_or_insert_with(|| Settler::new(cols));
                settler.clear();
                let end = self.output.last_lines(PREVIEW, PREVIEW_LINES);
                settler.feed(end);
                // Addresses are looked for in more than what shows: a server says where it is
                // and then goes on.
                links.look(cx, &settler.tail(usize::MAX).0);
                let (output, above) = settler.tail(LINES);
                (output, above || self.output.trimmed || end.len() < self.output.raw.len())
            }
        };
        if self.dropped && self.state == RunState::Running {
            return;
        }
        // A program that took the keyboard runs, but nobody waits for it: it waits.
        let state = match self.state {
            RunState::Running if self.interactive || self.asks || self.waits => RunState::Open,
            state => state,
        };
        cx.put(
            self.id.clone(),
            What::Ran {
                title: self.title.clone(),
                detail: String::new(),
                state,
                output,
                more,
                exit: self.exit,
                took: self.took,
                folder: self.folder.clone(),
            },
        );
    }
}

/// The command that runs, and the task that keeps its item up to date.
pub struct Run {
    shared: Arc<Mutex<Command>>,
    changed: Arc<Notify>,
}

/// The task wakes once more when a command is given up half way, and ends. It holds the connection
/// to the session's holder.
impl Drop for Run {
    fn drop(&mut self) {
        self.changed.notify_one();
    }
}

fn lock(command: &Mutex<Command>) -> MutexGuard<'_, Command> {
    command.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl Run {
    pub fn start(cx: &Cx, links: &Links, mut command: Command) -> Run {
        command.put(cx, links);
        let shared = Arc::new(Mutex::new(command));
        let changed = Arc::new(Notify::new());
        let (weak, woken) = (Arc::downgrade(&shared), changed.clone());
        let (cx, links) = (cx.clone(), links.clone());
        tokio::spawn(async move {
            loop {
                // A command that has stopped printing keeps no settler for its preview.
                if timeout(QUIET, woken.notified()).await.is_err() {
                    let Some(command) = weak.upgrade() else { break };
                    lock(&command).preview = None;
                    woken.notified().await;
                }
                sleep(EVERY).await;
                // Gone once the command has ended, and then the last word is said.
                let Some(command) = weak.upgrade() else { break };
                let mut command = lock(&command);
                if command.state != RunState::Running {
                    break;
                }
                command.put(&cx, &links);
            }
        });
        Run { shared, changed }
    }

    pub fn command(&self) -> MutexGuard<'_, Command> {
        lock(&self.shared)
    }

    pub fn asks(&self, cx: &Cx, links: &Links, asks: bool) {
        let mut command = self.command();
        if std::mem::replace(&mut command.asks, asks) != asks {
            command.put(cx, links);
        }
    }

    /// True if this is news.
    pub fn waits(&self, cx: &Cx, links: &Links, waits: bool) -> bool {
        let mut command = self.command();
        let news = std::mem::replace(&mut command.waits, waits) != waits;
        if news {
            command.put(cx, links);
        }
        news
    }

    pub fn waiting(&self) -> bool {
        self.command().waits
    }

    pub fn asking(&self) -> bool {
        self.command().asks
    }

    pub fn add(&self, bytes: &[u8], cols: u16) {
        let mut command = self.command();
        if command.over {
            return;
        }
        command.output.cols = cols;
        command.output.add(bytes);
        if !command.hidden() {
            self.changed.notify_one();
        }
    }

    /// The output is complete.
    pub fn close(&self) {
        self.command().over = true;
    }

    /// The program in it took the keyboard.
    pub fn open(&self, cx: &Cx, links: &Links) {
        let mut command = self.command();
        if !std::mem::replace(&mut command.interactive, true) {
            command.put(cx, links);
            // So that the preview that this made goes again if nothing more is printed.
            self.changed.notify_one();
        }
    }

    /// Ends it and gives back what is kept of it.
    pub fn end(self, cx: &Cx, links: &Links, exit: Option<i32>) -> (String, Output) {
        let mut command = self.command();
        command.state = match exit {
            None | Some(0) => RunState::Good,
            // Ctrl+C and a polite kill.
            Some(130 | 143) => RunState::Stopped,
            Some(_) => RunState::Failed,
        };
        command.exit = exit;
        command.took = Some(command.since.elapsed().as_millis() as u64);
        command.put(cx, links);
        self.changed.notify_one();
        (command.id.clone(), command.output.clone())
    }
}
