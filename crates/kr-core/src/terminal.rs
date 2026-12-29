// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! A session's terminal on this phone: output to draw one way, typed bytes the other. Nothing is
//! typed twice, in part, long after the person typed it, or into a program that came to the front
//! since, and after a reconnect the output goes on where it stopped.

use crate::machines::MachineLink;
use crate::model::now;
use crate::quiet::Quiet;
use crate::remote::Remote;
use crate::shared::Shared;
use crate::store::random_name;
use kr_net::iroh::endpoint::{Connection, SendStream};
use kr_net::{Frames, send, send_term};
use kr_wire::term::Term;
use kr_wire::{Open, Opened, TermSize, Why};
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, watch};
use tokio::time::{sleep, timeout};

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
const STEP: Duration = Duration::from_secs(8);
const LAPSED: &str = "Some of what you typed may not have arrived. Look before you type it again.";

/// A terminal's size that a phone can hold, whatever a machine says.
pub(crate) fn drawable(size: TermSize) -> TermSize {
    TermSize { cols: size.cols.clamp(1, 1000), rows: size.rows.clamp(1, 500) }
}

/// Pasted text as a terminal may get it. Without its control characters it can't end the bracketed
/// paste it arrives in (a Ctrl+C does that in bash, as an escape sequence does) and so can't run what
/// follows. Tabs and line ends stay.
#[uniffi::export]
pub fn safe_paste(text: String) -> String {
    text.chars().filter(|&c| !c.is_control() || matches!(c, '\t' | '\n' | '\r')).collect()
}

/// The app's terminal view.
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
    /// Forget everything and draw this, which goes on at the offset. As one, so that a connection
    /// that breaks in between can't leave an empty screen.
    Fresh(Vec<u8>, u64),
    /// Output, and the offset of the byte after it.
    Draw(Vec<u8>, u64),
    Size(TermSize),
    Link(MachineLink),
    Problem(&'static str),
    Ended,
}

enum Ask {
    /// Bytes, and when they were typed by the clock on the wall.
    Type(Vec<u8>, u64),
    Fits(TermSize),
    Stop,
}

/// A session's terminal on this phone. Input waits here while the phone is offline, and nothing is
/// typed twice.
#[derive(uniffi::Object)]
pub struct RemoteTerminal {
    ask: mpsc::UnboundedSender<Ask>,
    stopped: Arc<AtomicBool>,
}

#[uniffi::export]
impl RemoteTerminal {
    pub fn type_in(&self, bytes: Vec<u8>) {
        let _ = self.ask.send(Ask::Type(bytes, now()));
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
                machine,
                remote,
                session,
                screen: random_name(),
                fits,
                next: None,
                number: 0,
                unsure: VecDeque::new(),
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
    Arc::new(RemoteTerminal { ask, stopped })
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
        if stopped.load(Ordering::Relaxed) {
            return;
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
            Show::Fresh(bytes, offset) => {
                quiet = Quiet::default();
                screen.clear();
                next = Some(Show::Draw(bytes, offset));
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
    /// `Session.front` when they were typed, if the session was known.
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
    /// The next byte of output that this screen needs.
    next: Option<u64>,
    number: u64,
    /// Input that the machine hasn't said it typed.
    unsure: VecDeque<Input>,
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

impl Terminal {
    async fn run(mut self) {
        let mut connections = self.remote.connection.clone();
        let mut links = self.remote.link.clone();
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
                    Over::Again => {}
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
                    Some(Ask::Type(bytes, at)) => { self.keep(bytes, at, true); }
                    Some(Ask::Fits(size)) => self.fits = size,
                    Some(Ask::Stop) | None => return,
                },
            }
        }
    }

    /// The number of the program in front of the session, as this phone knows it.
    fn front(&self) -> Option<u64> {
        let mut model = self.shared.model();
        model.machine(&self.machine)?.session(&self.session).map(|session| session.front)
    }

    /// Numbers typed bytes and holds them until the machine has typed them. `away`: there is no
    /// connection, so what is held waits.
    fn keep(&mut self, bytes: Vec<u8>, at: u64, away: bool) -> Vec<Term> {
        if away && self.lapsed {
            return Vec::new();
        }
        let oldest = match self.unsure.front() {
            Some(first) if away => first.at.min(at),
            _ => at,
        };
        if too_old(oldest) {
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
        let front = self.front();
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
        let front = self.front();
        let changed = |input: &Input| input.front.is_some() && input.front != front;
        if self.unsure.iter().any(|input| too_old(input.at) || changed(input)) {
            self.lapse();
        }
        self.lapsed = false;
    }

    async fn open(&mut self, connection: &Connection) -> Result<(SendStream, Frames), Over> {
        let attempt = async {
            let (mut to, from) = connection.open_bi().await.ok()?;
            let open = Open::Terminal {
                session: self.session.clone(),
                from: self.next,
                size: self.fits,
                screen: self.screen.clone(),
            };
            send(&mut to, &open).await.ok()?;
            let mut from = Frames::new(from);
            let opened = from.next::<Opened>().await.ok()??;
            Some((to, from, opened))
        };
        match timeout(STEP, attempt).await {
            Ok(Some((to, from, Opened::Terminal { size }))) => {
                self.say(Show::Size(drawable(size))).await?;
                Ok((to, from))
            }
            Ok(Some((_, _, Opened::No { failure }))) if failure.why == Why::Gone => {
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
        let (mut to, mut from) = match self.open(&connection).await {
            Ok(open) => open,
            Err(over) => return over,
        };
        // Writing waits for the machine to take it, and reading and stopping must not.
        let (out, mut frames) = mpsc::unbounded_channel::<Term>();
        tokio::spawn(async move {
            while let Some(frame) = frames.recv().await {
                if send_term(&mut to, &frame).await.is_err() {
                    return;
                }
            }
            let _ = to.finish();
        });
        self.check_held();
        for Input { number, bytes, .. } in &self.unsure {
            let _ = out.send(Term::Input { number: *number, bytes: bytes.clone() });
        }
        self.seen.mark_unchanged();
        loop {
            if self.stopped.load(Ordering::Relaxed) {
                return Over::Done;
            }
            let room = self.show.clone();
            tokio::select! {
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
                        self.next = Some(end);
                        self.waiting.push_back(Show::Draw(bytes, end));
                    }
                    Ok(Some(Term::Snapshot { offset, bytes })) => {
                        self.next = Some(offset);
                        self.waiting.push_back(Show::Fresh(bytes, offset));
                    }
                    Ok(Some(Term::Typed { number })) => self.unsure.retain(|i| i.number > number),
                    Ok(Some(Term::Size(size))) => {
                        self.waiting.push_back(Show::Size(drawable(size)));
                    }
                    Ok(Some(Term::Ended)) => self.waiting.push_back(Show::Ended),
                    Ok(Some(_)) => {}
                    Ok(None) | Err(_) => return Over::Again,
                },
                ask = self.asked.recv() => match ask {
                    Some(Ask::Type(bytes, at)) => {
                        for frame in self.keep(bytes, at, false) {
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
