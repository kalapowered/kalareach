// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! A session's terminal on this phone: output to draw one way, typed bytes the other. Nothing is
//! typed twice, in part, long after the person typed it, or into a program that came to the front
//! since, and after a reconnect the output goes on where it stopped.

use crate::machines::MachineLink;
use crate::model::now;
use crate::quiet::Quiet;
use crate::remote::{Remote, unless_idle};
use crate::shared::Shared;
use crate::store::random_name;
use kr_net::iroh::endpoint::{Connection, SendStream};
use kr_net::{Frames, send, send_term};
use kr_wire::term::Term;
use kr_wire::{Open, Opened, TermSize, Why};
use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, watch};
use tokio::time::{sleep, sleep_until};

/// Under a flood the view draws this often at most, with everything that came in between.
const DRAW: Duration = Duration::from_millis(8);
/// The most that goes into one draw.
const BATCH: usize = 256 * 1024;
/// Input that the machine hasn't typed yet. A long paste fits.
const TYPED_AHEAD: usize = 1024 * 1024;
/// The most that goes into one frame of input.
const PIECE: usize = 64 * 1024;
/// Input that has waited this long was typed at a screen that has changed since.
const STALE: Duration = Duration::from_secs(10);
/// A new size is settled when no other came for this long, so a window that is being dragged is
/// fetched once.
const SETTLED: Duration = Duration::from_millis(150);
/// A screen that couldn't be fetched is asked for again after this long.
const AGAIN: Duration = Duration::from_secs(1);
const LAPSED: &str = "Some of what you typed may not have arrived. Look before you type it again.";

/// A terminal's size that a phone can hold, whatever a machine says.
pub(crate) fn drawable(size: TermSize) -> TermSize {
    // The machine's emulator has two columns at least.
    TermSize { cols: size.cols.clamp(2, 1000), rows: size.rows.clamp(1, 500) }
}

/// Pasted text as a terminal may get it. Without its control characters it can't end the bracketed
/// paste it arrives in (a Ctrl+C does that in bash, as an escape sequence does) and so can't run what
/// follows. Tabs and line ends stay.
#[uniffi::export]
pub fn safe_paste(text: String) -> String {
    text.chars().filter(|&c| !c.is_control() || matches!(c, '\t' | '\n' | '\r')).collect()
}

/// The app's terminal view. A view may cut its rows short when it gets narrower, and lose some when
/// it gets shorter, so once it shows something a new width or fewer rows come right before `clear`
/// and a fresh screen. `draw` follows every `clear`.
#[uniffi::export(with_foreign)]
pub trait TerminalScreen: Send + Sync {
    /// Forget everything. What comes next draws the screen from the start.
    fn clear(&self);
    /// Give the bytes to the terminal view before returning. Nothing more is read from the machine
    /// until then, so a fast program can't fill the phone's memory. Never called on the main thread.
    fn draw(&self, bytes: Vec<u8>);
    /// The terminal has this size now, because of this phone or another screen.
    fn size(&self, size: TermSize);
    fn link(&self, link: MachineLink);
    /// Something typed didn't get there and won't be sent. `text` says so to the person.
    fn problem(&self, text: String);
    fn ended(&self);
}

enum Show {
    /// Forget everything, take the size if there is a new one, and draw this, which goes on at the
    /// offset. As one, so that a connection that breaks in between can't leave an empty screen.
    Fresh(Option<TermSize>, Vec<u8>, u64),
    /// Output, and the offset of the byte after it.
    Draw(Vec<u8>, u64),
    Size(TermSize),
    Link(MachineLink),
    Problem(&'static str),
    Ended,
}

enum Ask {
    /// Bytes, when they were typed by the clock on the wall, and the program that was in front then,
    /// if the session was known.
    Type(Vec<u8>, u64, Option<u64>),
    Fits(TermSize),
    Stop,
}

/// Whether a line reads as a question for a password or another secret, so that an app takes what is
/// typed next for one also where the computer can't say so: on Windows, and behind ssh.
#[uniffi::export]
pub fn asks_secret(line: String) -> bool {
    kr_vt::asks_secret(&line)
}

/// A session's terminal on this phone. Input waits here while the phone is offline, and nothing is
/// typed twice.
#[derive(uniffi::Object)]
pub struct RemoteTerminal {
    shared: Arc<Shared>,
    machine: String,
    session: String,
    ask: mpsc::UnboundedSender<Ask>,
    stopped: Arc<AtomicBool>,
}

#[uniffi::export]
impl RemoteTerminal {
    pub fn type_in(&self, bytes: Vec<u8>) {
        let front = front(&self.shared, &self.machine, &self.session);
        let _ = self.ask.send(Ask::Type(bytes, now(), front));
    }

    /// The size that would fit this phone's screen now. The terminal takes it with the next input.
    pub fn fits(&self, size: TermSize) {
        let _ = self.ask.send(Ask::Fits(size));
    }

    pub fn stop(&self) {
        self.stopped.store(true, Ordering::Relaxed);
        let _ = self.ask.send(Ask::Stop);
    }
}

impl Drop for RemoteTerminal {
    fn drop(&mut self) {
        self.stop();
    }
}

pub(crate) fn open(
    shared: Arc<Shared>,
    machine: String,
    session: String,
    fits: TermSize,
    screen: Arc<dyn TerminalScreen>,
) -> Arc<RemoteTerminal> {
    let (ask, asked) = mpsc::unbounded_channel();
    let (show, shown) = mpsc::channel(4);
    let (drawn, seen) = watch::channel(0);
    let stopped = Arc::new(AtomicBool::new(false));
    let theirs = stopped.clone();
    std::thread::Builder::new()
        .name("kr-draw".into())
        .spawn(move || draw(screen, shown, drawn, theirs))
        .expect("a thread to draw on");
    match shared.remote(&machine) {
        Ok(remote) => {
            let terminal = Terminal {
                shared: shared.clone(),
                machine: machine.clone(),
                remote,
                session: session.clone(),
                screen: random_name(),
                fits,
                next: None,
                size: None,
                told: fits,
                redraw: None,
                damaged: false,
                newest: 0,
                number: 0,
                unsure: VecDeque::new(),
                streaming: false,
                lapsed: false,
                waiting: VecDeque::new(),
                stopped: stopped.clone(),
                asked,
                show,
                seen,
                link: None,
            };
            shared.handle.spawn(terminal.run());
        }
        Err(_) => {
            let _ = show.try_send(Show::Ended);
        }
    }
    Arc::new(RemoteTerminal { shared, machine, session, ask, stopped })
}

/// The number of the program in front of the session, as this phone knows it.
fn front(shared: &Shared, machine: &str, session: &str) -> Option<u64> {
    let mut model = shared.model();
    model.machine(machine)?.session(session).map(|session| session.front)
}

/// Calls the app, on a thread that may be held up as long as the view needs.
fn draw(
    screen: Arc<dyn TerminalScreen>,
    mut shown: mpsc::Receiver<Show>,
    drawn: watch::Sender<u64>,
    stopped: Arc<AtomicBool>,
) {
    let mut next = None;
    let mut quiet = Quiet::default();
    loop {
        let Some(show) = next.take().or_else(|| shown.blocking_recv()) else { return };
        // Left: nothing more is drawn. A problem is still said, about what was typed and never went.
        if stopped.load(Ordering::Relaxed) && !matches!(show, Show::Problem(_)) {
            continue;
        }
        match show {
            Show::Draw(mut bytes, mut end) => {
                while bytes.len() < BATCH {
                    match shown.try_recv() {
                        Ok(Show::Draw(more, after)) => {
                            bytes.extend(more);
                            end = after;
                        }
                        Ok(other) => {
                            next = Some(other);
                            break;
                        }
                        Err(_) => break,
                    }
                }
                let started = Instant::now();
                let bytes = quiet.pass(&bytes);
                if !bytes.is_empty() {
                    screen.draw(bytes);
                }
                drawn.send_replace(end);
                if !shown.is_empty() {
                    std::thread::sleep(DRAW.saturating_sub(started.elapsed()));
                }
            }
            Show::Fresh(size, bytes, offset) => {
                if let Some(size) = size {
                    screen.size(size);
                }
                screen.clear();
                quiet = Quiet::default();
                // From the corner: a view may leave its cursor where it was when it forgets all.
                let mut shown = b"\x1b[H".to_vec();
                shown.extend(quiet.pass(&bytes));
                screen.draw(shown);
                drawn.send_replace(offset);
            }
            Show::Size(size) => screen.size(size),
            Show::Link(link) => screen.link(link),
            Show::Problem(text) => screen.problem(text.into()),
            Show::Ended => screen.ended(),
        }
    }
}

/// Bytes that were typed and aren't known to have reached the program.
struct Input {
    number: u64,
    at: u64,
    /// The program in front when they were typed.
    front: Option<u64>,
    bytes: Vec<u8>,
}

struct Terminal {
    shared: Arc<Shared>,
    machine: String,
    remote: Remote,
    session: String,
    /// Stays the same over reconnects, so that the machine knows input that it already typed.
    screen: String,
    fits: TermSize,
    /// The next byte of output that this screen needs. Nothing: a screen from the start.
    next: Option<u64>,
    /// The size that the view has.
    size: Option<TermSize>,
    /// The size that the machine said last.
    told: TermSize,
    /// A new screen is wanted since then: the view can't follow the machine's size by itself.
    redraw: Option<tokio::time::Instant>,
    /// Output came while the view didn't have the machine's size, so what it shows may be wrong
    /// even when the size comes back.
    damaged: bool,
    /// The end of the newest output that ever came. A screen's output up to here is a repeat.
    newest: u64,
    number: u64,
    /// Input that the machine hasn't said it typed.
    unsure: VecDeque<Input>,
    /// A stream is up that took all of `unsure`, and takes what is typed next.
    streaming: bool,
    /// Input was given up while the phone was offline, and what follows it goes the same way
    /// until there is a connection.
    lapsed: bool,
    /// What waits for the screen to take it. Nothing more is read until it is empty, and what is
    /// here when a connection breaks is drawn all the same: `next` counts it.
    waiting: VecDeque<Show>,
    stopped: Arc<AtomicBool>,
    asked: mpsc::UnboundedReceiver<Ask>,
    show: mpsc::Sender<Show>,
    /// How far the view has drawn, which the machine wants to know: it sends a slow phone a fresh
    /// screen and not all that it missed.
    seen: watch::Receiver<u64>,
    link: Option<MachineLink>,
}

enum Over {
    /// The person left, or the session is gone.
    Done,
    /// The connection is gone. Wait for the next one.
    Again,
}

/// A second stream, with the session's screen as it is now.
struct Fetched {
    to: SendStream,
    from: Frames,
    size: TermSize,
    offset: u64,
    bytes: Vec<u8>,
}

/// Opens a terminal's stream and reads what the machine answers.
async fn stream(connection: &Connection, open: &Open) -> Option<(SendStream, Frames, Opened)> {
    let (mut to, from) = connection.open_bi().await.ok()?;
    send(&mut to, open).await.ok()?;
    let mut from = Frames::new(from);
    let opened = from.next::<Opened>().await.ok()??;
    Some((to, from, opened))
}

/// Opens a second stream and reads it as far as the screen, while the first one goes on.
async fn fetch(connection: Connection, open: Open) -> Option<Fetched> {
    let (to, mut from, opened) = unless_idle(&connection, stream(&connection, &open)).await?;
    let Opened::Terminal { size } = opened else { return None };
    let mut size = drawable(size);
    loop {
        match from.term().await.ok()?? {
            // The machine says the screen's size right before the screen.
            Term::Size(said) => size = drawable(said),
            Term::Snapshot { offset, bytes } => {
                return Some(Fetched { to, from, size, offset, bytes });
            }
            Term::Ended => return None,
            _ => {}
        }
    }
}

/// Writes frames in a task of its own: writing waits for the machine to take it, and reading and
/// stopping must not. The stream ends once the sender is gone and all is written.
fn writer(mut to: SendStream) -> mpsc::UnboundedSender<Term> {
    let (out, mut frames) = mpsc::unbounded_channel::<Term>();
    tokio::spawn(async move {
        while let Some(frame) = frames.recv().await {
            if send_term(&mut to, &frame).await.is_err() {
                return;
            }
        }
        let _ = to.finish();
    });
    out
}

impl Terminal {
    async fn run(mut self) {
        self.serve_until_left().await;
        // What was typed while there was no stream to the machine goes with this screen, so say so.
        let unread = std::iter::from_fn(|| self.asked.try_recv().ok())
            .any(|ask| matches!(ask, Ask::Type(..)));
        let cut_off = !self.streaming || self.remote.connection.borrow().is_none();
        if cut_off && (unread || !self.unsure.is_empty()) {
            let _ = self.show.send(Show::Problem(LAPSED)).await;
        }
    }

    async fn serve_until_left(&mut self) {
        let mut connections = self.remote.connection.clone();
        let mut links = self.remote.link.subscribe();
        loop {
            while let Some(show) = self.waiting.pop_front() {
                let ended = matches!(show, Show::Ended);
                if self.show.send(show).await.is_err() || ended {
                    return;
                }
            }
            if self.stopped.load(Ordering::Relaxed) {
                return;
            }
            let link = links.borrow_and_update().clone();
            if self.link.as_ref() != Some(&link) {
                self.link = Some(link.clone());
                self.waiting.push_back(Show::Link(link));
                continue;
            }
            let connection = connections.borrow_and_update().clone();
            if let Some(connection) = connection {
                let served = connection.stable_id();
                match self.serve(connection, &mut connections, &mut links).await {
                    Over::Done => return,
                    Over::Again => self.streaming = false,
                }
                // Only the stream broke: don't spin while the connection stands.
                if connections.borrow().as_ref().map(Connection::stable_id) == Some(served) {
                    sleep(Duration::from_secs(1)).await;
                }
                continue;
            }
            tokio::select! {
                changed = connections.changed() => if changed.is_err() { return },
                changed = links.changed() => if changed.is_err() { return },
                ask = self.asked.recv() => match ask {
                    Some(Ask::Type(bytes, at, front)) => { self.keep((bytes, at, front), true); }
                    Some(Ask::Fits(size)) => self.fits = size,
                    Some(Ask::Stop) | None => return,
                },
            }
        }
    }

    /// Numbers typed bytes and holds them until the machine has typed them. `away`: there is no
    /// connection, so what is held waits. Those for program zero are given up at once: the session
    /// doesn't answer the computer yet, so nobody knows what is in front, and the picture is old.
    fn keep(&mut self, (bytes, at, front): (Vec<u8>, u64, Option<u64>), away: bool) -> Vec<Term> {
        if away && self.lapsed {
            return Vec::new();
        }
        let oldest = match self.unsure.front() {
            Some(first) if away => first.at.min(at),
            _ => at,
        };
        if too_old(oldest) || front == Some(0) {
            self.lapsed = away;
            self.lapse();
            return Vec::new();
        }
        let held: usize = self.unsure.iter().map(|input| input.bytes.len()).sum();
        if held + bytes.len() > TYPED_AHEAD {
            self.waiting
                .push_back(Show::Problem("That was too much to send at once, so it wasn't sent."));
            return Vec::new();
        }
        let pieces = bytes.chunks(PIECE).map(|piece| {
            self.number += 1;
            let (number, bytes) = (self.number, piece.to_vec());
            self.unsure.push_back(Input { number, at, front, bytes: bytes.clone() });
            Term::Input { number, bytes }
        });
        pieces.collect()
    }

    /// Gives up on all that was typed and hasn't arrived, also on what was typed after the part
    /// that can't go any more: half a line is another command.
    fn lapse(&mut self) {
        self.unsure.clear();
        while let Ok(ask) = self.asked.try_recv() {
            // A stop also sets `stopped`, which is looked at next.
            if let Ask::Fits(size) = ask {
                self.fits = size;
            }
        }
        self.waiting.push_back(Show::Problem(LAPSED));
    }

    /// Before what waited goes out on a new connection: it must not be old, and the program that
    /// it was typed into must still be in front.
    fn check_held(&mut self) {
        let front = front(&self.shared, &self.machine, &self.session);
        let changed = |input: &Input| input.front.is_some() && input.front != front;
        if self.unsure.iter().any(|input| too_old(input.at) || changed(input)) {
            self.lapse();
        }
        self.lapsed = false;
    }

    /// Brings the view to the size that the machine has now. A view takes more rows as they come.
    /// At another width it would cut its rows short or leave them wrapped, and with fewer rows it
    /// may lose some, so those take a screen from the machine, which wraps and keeps them all.
    fn follow(&mut self) {
        let Some(view) = self.size else { return };
        if view.cols != self.told.cols || self.told.rows < view.rows {
            self.redraw = Some(tokio::time::Instant::now());
        } else if !self.damaged {
            self.redraw = None;
            if view != self.told {
                self.size = Some(self.told);
                self.waiting.push_back(Show::Size(self.told));
            }
        }
    }

    /// Shows a screen from the machine in place of what the view has.
    fn replace(&mut self, offset: u64, bytes: Vec<u8>) {
        self.next = Some(offset);
        self.newest = self.newest.max(offset);
        self.redraw = None;
        self.damaged = false;
        let size = (self.size != Some(self.told)).then_some(self.told);
        self.size = Some(self.told);
        self.waiting.push_back(Show::Fresh(size, bytes, offset));
    }

    fn opening(&self, from: Option<u64>) -> Open {
        let (session, screen) = (self.session.clone(), self.screen.clone());
        Open::Terminal { session, from, size: self.fits, screen }
    }

    async fn open(&mut self, connection: &Connection) -> Result<(SendStream, Frames), Over> {
        if self.redraw.take().is_some() {
            self.next = None;
        }
        match unless_idle(connection, stream(connection, &self.opening(self.next))).await {
            Some((to, from, Opened::Terminal { size })) => {
                self.told = drawable(size);
                if self.size.is_none() {
                    self.size = Some(self.told);
                    self.say(Show::Size(self.told)).await?;
                } else if self.next.is_some_and(|next| next >= self.newest) {
                    self.follow();
                }
                Ok((to, from))
            }
            Some((_, _, Opened::No { failure })) if failure.why == Why::Gone => {
                let _ = self.show.send(Show::Ended).await;
                Err(Over::Done)
            }
            _ => Err(Over::Again),
        }
    }

    async fn say(&self, show: Show) -> Result<(), Over> {
        self.show.send(show).await.map_err(|_| Over::Done)
    }

    async fn serve(
        &mut self,
        connection: Connection,
        connections: &mut watch::Receiver<Option<Connection>>,
        links: &mut watch::Receiver<MachineLink>,
    ) -> Over {
        let (to, mut from) = match self.open(&connection).await {
            Ok(open) => open,
            Err(over) => return over,
        };
        let mut out = writer(to);
        self.streaming = true;
        // What was asked for while the stream opened waited for it as much.
        let fits = self.fits;
        while let Ok(ask) = self.asked.try_recv() {
            match ask {
                Ask::Type(bytes, at, front) => drop(self.keep((bytes, at, front), true)),
                Ask::Fits(size) => self.fits = size,
                // What was typed before that still goes.
                Ask::Stop => break,
            }
        }
        self.check_held();
        if self.fits != fits {
            let _ = out.send(Term::Fits(self.fits));
        }
        for Input { number, bytes, .. } in &self.unsure {
            let _ = out.send(Term::Input { number: *number, bytes: bytes.clone() });
        }
        self.seen.mark_unchanged();
        // The screen for a new width, while it is on its way.
        let mut fetching: Option<Pin<Box<dyn Future<Output = Option<Fetched>> + Send>>> = None;
        loop {
            if self.stopped.load(Ordering::Relaxed) {
                // The last key and the way out can be one gesture.
                while let Ok(ask) = self.asked.try_recv() {
                    if let Ask::Type(bytes, at, front) = ask {
                        for frame in self.keep((bytes, at, front), false) {
                            let _ = out.send(frame);
                        }
                    }
                }
                return Over::Done;
            }
            let room = self.show.clone();
            // Once the sizes are settled.
            let due = self.redraw.filter(|_| fetching.is_none()).map(|since| since + SETTLED);
            tokio::select! {
                () = sleep_until(due.unwrap_or_else(tokio::time::Instant::now)), if due.is_some() => {
                    fetching = Some(Box::pin(fetch(connection.clone(), self.opening(None))));
                }
                fetched = async {
                    match fetching.as_mut() {
                        Some(fetch) => fetch.await,
                        None => std::future::pending().await,
                    }
                }, if self.waiting.is_empty() => {
                    fetching = None;
                    // Not wanted any more: the size came back with nothing said in between, or the
                    // first stream brought a screen of its own.
                    if self.redraw.is_none() {
                        continue;
                    }
                    let Some(new) = fetched else {
                        // The first stream goes on, and says so if the session is over.
                        self.redraw = self.redraw.map(|_| tokio::time::Instant::now() + AGAIN);
                        continue;
                    };
                    from = new.from;
                    out = writer(new.to);
                    // Before the input, which is typed at this size. The machine types an input
                    // once, whichever stream brings it.
                    let _ = out.send(Term::Fits(self.fits));
                    for Input { number, bytes, .. } in &self.unsure {
                        let _ = out.send(Term::Input { number: *number, bytes: bytes.clone() });
                    }
                    self.told = new.size;
                    self.replace(new.offset, new.bytes);
                }
                permit = room.reserve(), if !self.waiting.is_empty() => {
                    let Ok(permit) = permit else { return Over::Done };
                    if let Some(show) = self.waiting.pop_front() {
                        let ended = matches!(show, Show::Ended);
                        permit.send(show);
                        if ended {
                            return Over::Done;
                        }
                    }
                }
                frame = from.term(), if self.waiting.is_empty() => match frame {
                    Ok(Some(Term::Output { offset, bytes })) => {
                        let end = offset.saturating_add(bytes.len() as u64);
                        // What follows a new screen may repeat what came before, sizes and all.
                        // Only the size at its end counts.
                        let repeats = self.next.is_some_and(|next| next < self.newest);
                        self.damaged |= end > self.newest && self.redraw.is_some();
                        self.next = Some(end);
                        self.newest = self.newest.max(end);
                        self.waiting.push_back(Show::Draw(bytes, end));
                        if repeats && end >= self.newest {
                            self.follow();
                        }
                    }
                    Ok(Some(Term::Snapshot { offset, bytes })) => self.replace(offset, bytes),
                    Ok(Some(Term::Typed { number })) => self.unsure.retain(|i| i.number > number),
                    Ok(Some(Term::Size(size))) => {
                        self.told = drawable(size);
                        // A screen from the start brings its size with it.
                        if self.next.is_some_and(|next| next >= self.newest) {
                            self.follow();
                        }
                    }
                    Ok(Some(Term::Ended)) => self.waiting.push_back(Show::Ended),
                    Ok(Some(_)) => {}
                    Ok(None) | Err(_) => return Over::Again,
                },
                ask = self.asked.recv() => match ask {
                    Some(Ask::Type(bytes, at, front)) => {
                        for frame in self.keep((bytes, at, front), false) {
                            let _ = out.send(frame);
                        }
                    }
                    Some(Ask::Fits(size)) => {
                        self.fits = size;
                        let _ = out.send(Term::Fits(size));
                    }
                    Some(Ask::Stop) | None => return Over::Done,
                },
                // The writer gave up.
                () = out.closed() => return Over::Again,
                changed = self.seen.changed() => {
                    if changed.is_err() {
                        return Over::Done;
                    }
                    let offset = *self.seen.borrow_and_update();
                    let _ = out.send(Term::Seen { offset });
                }
                changed = connections.changed() => {
                    if changed.is_err() {
                        return Over::Done;
                    }
                    let now = connections.borrow_and_update().as_ref().map(Connection::stable_id);
                    if now != Some(connection.stable_id()) {
                        return Over::Again;
                    }
                }
                changed = links.changed() => if changed.is_ok() {
                    let link = links.borrow_and_update().clone();
                    self.link = Some(link.clone());
                    self.waiting.push_back(Show::Link(link));
                },
            }
        }
    }
}

fn too_old(at: u64) -> bool {
    at < now().saturating_sub(STALE.as_millis() as u64)
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_pasted_control_character_does_not_reach_the_terminal() {
        let pasted = "echo a\u{3}rm -rf x\u{4}\u{15}\u{1a}\0\u{7f}\u{1b}[201~\u{9b}201~b\r\n\tc";
        assert_eq!(super::safe_paste(pasted.into()), "echo arm -rf x[201~201~b\r\n\tc");
    }
}
