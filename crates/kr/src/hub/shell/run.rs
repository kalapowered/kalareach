// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! One command and its output, as the item in the conversation that it becomes.

use crate::hub::web_apps::links;
use crate::hub::{Cx, now};
use crate::term::{Place, Settler};
use kr_wire::{RunState, What};
use serde::{Deserialize, Serialize};
use std::pin::pin;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::sync::Notify;
use tokio::time::{Instant, sleep_until, timeout};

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
/// The item changes at most this often while the command runs: nobody reads faster.
const EVERY: Duration = Duration::from_secs(1);
/// The first output after a pause shows this soon, with what is printed along with it.
const SOON: Duration = Duration::from_millis(200);
/// After this long without output, a preview starts from scratch.
const QUIET: Duration = Duration::from_secs(5);

#[derive(Clone, Serialize, Deserialize)]
pub struct Output {
    pub raw: Vec<u8>,
    /// The start was dropped.
    pub trimmed: bool,
    pub cols: u16,
    /// Where on its screen it began, for a console that places by row and column.
    pub place: Option<Place>,
    /// A full-screen program draws. That isn't what the command printed, and it would read as if it
    /// were once the switch to its screen is no longer kept.
    #[serde(skip)]
    pub drawing: bool,
}

impl Output {
    pub fn new(cols: u16) -> Output {
        Output { raw: Vec::new(), trimmed: false, cols, place: None, drawing: false }
    }

    pub fn add(&mut self, bytes: &[u8]) {
        self.raw.extend_from_slice(bytes);
        // Dropped in larger pieces, so that a flood doesn't move it all every time.
        if self.raw.len() > KEEP + KEEP / 4 {
            let drop = self.raw.len() - KEEP;
            self.raw.drain(..drop);
            self.trimmed = true;
        }
    }

    /// Takes out as much of a line's echo as stands right where the output had come to. The first line
    /// of it may be all that was typed. Anywhere further on, the same words may be the program's own.
    fn take_out(&mut self, from: usize, echo: &[u8]) {
        let mut end = from;
        for line in echo.split_inclusive(|&byte| byte == b'\n').filter(|line| line.len() > 2) {
            if !self.raw.get(end..).is_some_and(|rest| rest.starts_with(line)) {
                break;
            }
            end += line.len();
        }
        if end > from {
            self.raw.drain(from..end);
        }
    }

    /// A full-screen program came, or went by the switch back or by a reset. The switch is kept, in
    /// its usual spelling and whole however it arrived, so that what is kept reads as it showed.
    fn draws(&mut self, drawing: bool, reset: bool) {
        self.add(match (drawing, reset) {
            // A switch that came in two pieces has left its first one here.
            (true, _) => b"\x18\x1b[?1049h",
            (false, true) => b"\x1bc",
            (false, false) => b"\x1b[?1049l",
        });
        self.drawing = drawing;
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

    /// Where `end`, the last of it, begins on the screen. Once some is left out, it has long filled
    /// the screen and goes on at the bottom.
    fn place_of(&self, end: &[u8]) -> Option<Place> {
        let cut = self.trimmed || end.len() < self.raw.len();
        let bottom = |place: Place| Place { row: place.rows - 1, ..place };
        if cut { self.place.map(bottom) } else { self.place }
    }

    /// Everything that is kept, as it looked.
    pub fn text(&self) -> String {
        let end = self.end(KEEP);
        let mut settler = Settler::at(self.cols, self.place_of(end));
        settler.feed(end);
        let (text, above) = settler.tail(usize::MAX);
        match above || self.trimmed || end.len() < self.raw.len() {
            true => format!("[Earlier lines aren't kept]\n{text}"),
            false => text,
        }
    }
}

/// What the terminal shows of keys that nothing has read yet.
fn echoed(keys: &[u8]) -> Vec<u8> {
    let mut shown = Vec::with_capacity(keys.len() + 1);
    for &key in keys {
        match key {
            b'\r' | b'\n' => shown.extend(b"\r\n"),
            b'\t' => shown.push(key),
            0..b' ' | 0x7f => shown.extend([b'^', key ^ 0x40]),
            _ => shown.push(key),
        }
    }
    shown
}

/// What the terminal shows of a line that the program is being offered.
struct Echo {
    /// How long the output was before.
    from: usize,
    bytes: Vec<u8>,
    /// The item waits until it is known what came of the line.
    waits: bool,
}

pub struct Command {
    pub id: String,
    pub title: String,
    /// Given when it isn't the folder of the command before.
    pub folder: Option<String>,
    pub since: Instant,
    /// An agent's command.
    pub agent: bool,
    /// Whether the agent's own module has followed it. None until that is known.
    pub followed: Option<bool>,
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
    echo: Option<Echo>,
    /// What still comes is the shell's own.
    over: bool,
    /// Bytes printed since the output was last searched for addresses.
    fresh: usize,
    /// When the newest output came, while the item doesn't have it yet.
    unshown: Option<u64>,
    /// Reads the preview, and serves again the next time: making one is a row of memory for each
    /// line of output, and every time anew that is more than the allocator of the static Linux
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
            followed: None,
            dropped: false,
            interactive: false,
            asks: false,
            waits: false,
            // What a restart kept may have an address that wasn't looked for yet.
            fresh: output.raw.len(),
            unshown: None,
            output,
            echo: None,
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
        self.agent
            && self.followed != Some(false)
            && self.interactive
            && self.state != RunState::Failed
            && !quick
    }

    /// Looks for addresses in what was printed since the last time, shown or not: a server says
    /// where it is once and then goes on. It also reads again about as far back as the preview,
    /// as a server may listen only a while after it has said where.
    fn search(&mut self, cx: &Cx) {
        if self.fresh == 0 || self.hidden() {
            return;
        }
        let most = std::mem::take(&mut self.fresh) + PREVIEW;
        let from = self.output.raw.len().saturating_sub(most);
        links::look(cx, &String::from_utf8_lossy(&self.output.raw[from..]));
    }

    fn put(&mut self, cx: &Cx) {
        self.put_at(cx, now());
    }

    /// `at` is when it came to be as it is now said.
    fn put_at(&mut self, cx: &Cx, at: u64) {
        self.search(cx);
        self.unshown = None;
        let (output, more) = match self.hidden() {
            true => (String::new(), false),
            false => {
                let cols = self.output.cols;
                let end = self.output.last_lines(PREVIEW, PREVIEW_LINES);
                let place = self.output.place_of(end);
                let other = |settler: &Settler| settler.cols() != cols || settler.place() != place;
                if self.preview.as_ref().is_some_and(other) {
                    self.preview = None;
                }
                let settler = self.preview.get_or_insert_with(|| Settler::at(cols, place));
                settler.clear();
                settler.feed(end);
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
        cx.put_at(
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
                icon: String::new(),
                words: false,
            },
            at,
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
    pub fn start(cx: &Cx, mut command: Command) -> Run {
        command.put(cx);
        let shared = Arc::new(Mutex::new(command));
        let changed = Arc::new(Notify::new());
        let (weak, woken) = (Arc::downgrade(&shared), changed.clone());
        let cx = cx.clone();
        tokio::spawn(async move {
            let arrived = cx.arrived();
            let mut comes = pin!(arrived.notified());
            let mut looked: Option<Instant> = None;
            loop {
                let printed = async {
                    // A command that has stopped printing keeps no settler for its preview.
                    if timeout(QUIET, woken.notified()).await.is_err() {
                        lock(&*weak.upgrade()?).preview = None;
                        woken.notified().await;
                    }
                    let soon = Instant::now() + SOON;
                    sleep_until(looked.map_or(soon, |looked| soon.max(looked + EVERY))).await;
                    Some(())
                };
                tokio::select! {
                    // Nothing when the command is gone.
                    said = printed => if said.is_none() { break },
                    // A phone that comes is told what is so now.
                    () = &mut comes => {}
                }
                // Made before the look, so that a phone that comes in between is not missed.
                comes.set(arrived.notified());
                // Gone once the command has ended, and then the last word is said.
                let Some(command) = weak.upgrade() else { break };
                let mut command = lock(&command);
                if command.state != RunState::Running {
                    break;
                }
                if command.echo.as_ref().is_some_and(|echo| echo.waits) {
                    continue;
                }
                // A turn with nothing to do doesn't make the next output wait.
                if command.fresh > 0 || command.unshown.is_some() {
                    looked = Some(Instant::now());
                }
                // The preview is made only for a phone that shows the session: nobody else sees
                // it, and laying it out costs more than everything else about a command.
                let looked_at = cx.looked_at();
                if !looked_at {
                    command.preview = None;
                }
                match command.unshown {
                    Some(at) if looked_at && !command.hidden() => {
                        command.put_at(&cx, at);
                    }
                    _ => command.search(&cx),
                }
            }
        });
        Run { shared, changed }
    }

    pub fn command(&self) -> MutexGuard<'_, Command> {
        lock(&self.shared)
    }

    pub fn asks(&self, cx: &Cx, asks: bool) {
        let mut command = self.command();
        if std::mem::replace(&mut command.asks, asks) != asks {
            command.put(cx);
        }
    }

    /// True if this is news.
    pub fn waits(&self, cx: &Cx, waits: bool) -> bool {
        let mut command = self.command();
        let news = std::mem::replace(&mut command.waits, waits) != waits;
        if news {
            command.put(cx);
        }
        news
    }

    pub fn waiting(&self) -> bool {
        self.command().waits
    }

    pub fn asking(&self) -> bool {
        self.command().asks
    }

    pub fn add(&self, cx: &Cx, bytes: &[u8], cols: u16) {
        let mut command = self.command();
        if command.over {
            return;
        }
        // What a full-screen program draws isn't kept, but an address that it shows still counts.
        if command.output.drawing {
            if !command.hidden() {
                links::look(cx, &String::from_utf8_lossy(bytes));
            }
            return;
        }
        command.output.cols = cols;
        command.output.add(bytes);
        command.fresh += bytes.len();
        command.unshown = Some(now());
        if !command.hidden() {
            self.changed.notify_one();
        }
    }

    /// The program is being offered a line with these keys. The terminal shows them at once, also
    /// when the program never reads them, and then they are no output of the command.
    pub fn offers(&self, keys: &[u8]) {
        let mut command = self.command();
        let from = command.output.raw.len();
        command.echo = Some(Echo { from, bytes: echoed(keys), waits: true });
    }

    /// What came of the line isn't known yet, and the output shows meanwhile.
    pub fn still_offers(&self) {
        if let Some(echo) = &mut self.command().echo {
            echo.waits = false;
        }
        self.changed.notify_one();
    }

    /// `left`: the program didn't read the line, and it was taken back.
    pub fn offered(&self, left: bool) {
        let mut command = self.command();
        let Some(echo) = command.echo.take() else { return };
        if left {
            command.output.take_out(echo.from, &echo.bytes);
            command.unshown.get_or_insert_with(now);
        }
        self.changed.notify_one();
    }

    pub fn draws(&self, drawing: bool, reset: bool) {
        let mut command = self.command();
        if !command.over {
            command.output.draws(drawing, reset);
        }
    }

    /// The output is complete.
    pub fn close(&self) {
        self.command().over = true;
    }

    /// The program in it took the keyboard.
    pub fn open(&self, cx: &Cx) {
        let mut command = self.command();
        if !std::mem::replace(&mut command.interactive, true) {
            command.put(cx);
            // So that the preview that this made goes again if nothing more is printed.
            self.changed.notify_one();
        }
    }

    /// Ends it and gives back what is kept of it.
    pub fn end(self, cx: &Cx, exit: Option<i32>) -> (String, Output) {
        let mut command = self.command();
        command.state = match exit {
            None | Some(0) => RunState::Good,
            // Ctrl+C and a polite kill.
            Some(130 | 143) => RunState::Stopped,
            Some(_) => RunState::Failed,
        };
        command.exit = exit;
        command.took = Some(command.since.elapsed().as_millis() as u64);
        // Searched once more, also when nothing is new: a server that it left behind may listen
        // by now.
        command.fresh = command.fresh.max(1);
        command.put(cx);
        self.changed.notify_one();
        (command.id.clone(), command.output.clone())
    }
}
