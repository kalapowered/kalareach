// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! A session's terminal on this phone: output to draw one way, typed bytes the other. Nothing is
//! typed twice, and after a reconnect the output goes on where it stopped.

use crate::machines::MachineLink;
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
/// Input that waits for a connection. More than a person types.
const TYPED_AHEAD: usize = 256 * 1024;
const STEP: Duration = Duration::from_secs(8);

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
    fn ended(&self);
}

enum Show {
    Clear,
    /// Output, and the offset of the byte after it.
    Draw(Vec<u8>, u64),
    Size(TermSize),
    Link(MachineLink),
    Ended,
}

enum Ask {
    Type(Vec<u8>),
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
        let _ = self.ask.send(Ask::Type(bytes));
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
                remote,
                session,
                screen: random_name(),
                fits,
                next: None,
                number: 0,
                unsure: VecDeque::new(),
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
            Show::Clear => {
                quiet = Quiet::default();
                screen.clear();
            }
            Show::Size(size) => screen.size(size),
            Show::Link(link) => screen.link(link),
            Show::Ended => screen.ended(),
        }
    }
}

struct Terminal {
    remote: Remote,
    session: String,
    /// Stays the same over reconnects, so that the machine knows input that it already typed.
    screen: String,
    fits: TermSize,
    /// The next byte of output that this screen needs.
    next: Option<u64>,
    number: u64,
    /// Input that the machine hasn't said it typed.
    unsure: VecDeque<(u64, Vec<u8>)>,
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
            let link = links.borrow_and_update().clone();
            if self.link.as_ref() != Some(&link) {
                self.link = Some(link.clone());
                if self.show.send(Show::Link(link)).await.is_err() {
                    return;
                }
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
                    Some(Ask::Type(bytes)) => { self.keep(bytes); }
                    Some(Ask::Fits(size)) => self.fits = size,
                    Some(Ask::Stop) | None => return,
                },
            }
        }
    }

    /// Numbers typed bytes and holds them until the machine has typed them.
    fn keep(&mut self, bytes: Vec<u8>) -> Option<Term> {
        let held: usize = self.unsure.iter().map(|(_, bytes)| bytes.len()).sum();
        if held >= TYPED_AHEAD {
            return None;
        }
        self.number += 1;
        self.unsure.push_back((self.number, bytes.clone()));
        Some(Term::Input { number: self.number, bytes })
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
                self.say(Show::Size(size)).await?;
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
        for (number, bytes) in &self.unsure {
            let input = Term::Input { number: *number, bytes: bytes.clone() };
            if send_term(&mut to, &input).await.is_err() {
                return Over::Again;
            }
        }
        self.seen.mark_unchanged();
        // What waits for the screen to take it. Nothing more is read until it is empty.
        let mut waiting: VecDeque<Show> = VecDeque::new();
        loop {
            let room = self.show.clone();
            tokio::select! {
                permit = room.reserve(), if !waiting.is_empty() => {
                    let Ok(permit) = permit else { return Over::Done };
                    if let Some(show) = waiting.pop_front() {
                        let ended = matches!(show, Show::Ended);
                        permit.send(show);
                        if ended {
                            return Over::Done;
                        }
                    }
                }
                frame = from.term(), if waiting.is_empty() => match frame {
                    Ok(Some(Term::Output { offset, bytes })) => {
                        let end = offset + bytes.len() as u64;
                        self.next = Some(end);
                        waiting.push_back(Show::Draw(bytes, end));
                    }
                    Ok(Some(Term::Snapshot { offset, bytes })) => {
                        self.next = Some(offset);
                        waiting.push_back(Show::Clear);
                        waiting.push_back(Show::Draw(bytes, offset));
                    }
                    Ok(Some(Term::Typed { number })) => self.unsure.retain(|(n, _)| *n > number),
                    Ok(Some(Term::Size(size))) => waiting.push_back(Show::Size(size)),
                    Ok(Some(Term::Ended)) => waiting.push_back(Show::Ended),
                    Ok(Some(_)) => {}
                    Ok(None) | Err(_) => return Over::Again,
                },
                ask = self.asked.recv() => {
                    let frame = match ask {
                        Some(Ask::Type(bytes)) => self.keep(bytes),
                        Some(Ask::Fits(size)) => {
                            self.fits = size;
                            Some(Term::Fits(size))
                        }
                        Some(Ask::Stop) | None => {
                            let _ = to.finish();
                            return Over::Done;
                        }
                    };
                    if let Some(frame) = frame
                        && send_term(&mut to, &frame).await.is_err()
                    {
                        return Over::Again;
                    }
                }
                changed = self.seen.changed() => {
                    if changed.is_err() {
                        return Over::Done;
                    }
                    let offset = *self.seen.borrow_and_update();
                    if send_term(&mut to, &Term::Seen { offset }).await.is_err() {
                        return Over::Again;
                    }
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
                    waiting.push_back(Show::Link(link));
                },
            }
        }
    }
}
