// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! A terminal on a phone: its own attachment to the session's holder, under an id that stays when
//! the phone reconnects, so that input that is sent twice is typed once.
//!
//! A phone that can't take output as fast as it comes gets the screen as it is now, not megabytes
//! of what happened on the way there. A phone says how far it has drawn ([`Term::Seen`]), which
//! shows it early. Without that, the connection's own buffers have to fill first.
//!
//! A program that goes on printing doesn't take all the link gives either: after a burst, a phone
//! gets screens, at no more than a video call would take. A screen comes without its history, to be
//! there at once, and the history follows when nothing else is on the way, also after the connection
//! broke in between.

use super::Link;
use super::control::OnScreen;
use super::phones::Caller;
use super::stream::failure;
use crate::hold::{Client, From, News, Screen};
use crate::hub::Hub;
use kr_net::iroh::endpoint::{Connection, SendStream};
use kr_net::{Frames, send, send_term};
use kr_wire::term::{self, Term};
use kr_wire::{Opened, TermSize, Why};
use std::collections::{HashSet, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::{broadcast, mpsc, watch};
use tokio::time::{Instant, sleep_until};

/// More output than this waiting for the phone, and it gets a fresh screen instead.
const BEHIND: usize = 256 * 1024;
/// How far ahead of what a phone has drawn the machine sends.
const AHEAD: u64 = 256 * 1024;
/// The most output in one frame.
const CHUNK: usize = 64 * 1024;
/// Fresh screens come no faster than this.
const SCREENS: Duration = Duration::from_millis(100);
/// What a phone gets as fast as it comes: a long listing, a page of a diff, an editor redrawn.
const BURST: f64 = 1024.0 * 1024.0;
/// What a second brings it after that, while a program goes on printing.
const RATE: f64 = 100.0 * 1024.0;
/// A screen that brings its history, for the phone to scroll back in, is at most this.
const HISTORY: usize = 256 * 1024;
/// How long after a screen that came without its history the history follows.
const SETTLE: Duration = Duration::from_secs(1);
/// Histories come no closer together than this, however often a session floods and rests.
const HISTORIES: Duration = Duration::from_secs(10);
/// A phone's name for one of its screens is a random id.
const MAX_SCREEN: usize = 128;

/// Drops what a removed phone typed and no program has taken yet, whether it is connected or not.
/// That is what its terminals typed: what it sent from Conversation goes in under the main
/// process's name.
pub async fn forget_removed(mut gone: broadcast::Receiver<String>, hub: Arc<Hub>) {
    loop {
        match gone.recv().await {
            Ok(phone) => hub.forget_typed(&phone),
            // More at once than the channel holds, which no list of one person's phones has.
            Err(RecvError::Lagged(_)) => {}
            Err(RecvError::Closed) => break,
        }
    }
}

/// The screens of phones that have no history yet. A phone that comes back goes on from where it
/// was, so only this says that it still lacks it.
#[derive(Default)]
pub struct Unfilled(Mutex<HashSet<String>>);

impl Unfilled {
    fn screens(&self) -> MutexGuard<'_, HashSet<String>> {
        self.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn note(&self, screen: &str, lacks: bool) {
        if lacks {
            self.screens().insert(screen.to_owned());
        } else {
            self.screens().remove(screen);
        }
    }
}

pub struct Request {
    pub session: String,
    /// The next byte that the phone needs, if it has drawn this session before.
    pub at: Option<u64>,
    pub size: TermSize,
    pub screen: String,
}

pub async fn run(
    link: Link,
    caller: Caller,
    connection: Connection,
    request: Request,
    mut to: SendStream,
    from: Frames,
) {
    let hub = link.inner.hub.clone();
    let Request { session, at, size, screen } = request;
    let attached = attach(&link, &session, &caller, at, size, screen).await;
    let Some((client, news, pump, screen)) = attached else {
        let failure = match hub.is_over(&session).await {
            true => failure(Why::Gone, "This session has ended."),
            false => failure(Why::NotNow, "This session doesn't answer."),
        };
        let _ = send(&mut to, &Opened::No { failure }).await;
        let _ = to.finish();
        return;
    };
    // A phone that was removed while the holder took this screen in types nothing: the holder was
    // told before it knew the screen. One that is removed from here on, the holder is told of.
    if !link.inner.phones.allows(&caller) {
        return;
    }
    let _looking = OnScreen::new(&hub, &session, &caller.pairing, &connection);
    let _ = to.set_priority(1);
    if send(&mut to, &Opened::Terminal { size: pump.size }).await.is_err() {
        return;
    }
    let (frames, writing) = mpsc::channel(1);
    tokio::spawn(write(to, writing));
    let (seen, drawn) = watch::channel(None);
    let typed = {
        let (hub, session, phone) = (hub.clone(), session.clone(), caller.pairing.clone());
        move |bytes: &[u8]| {
            hub.typed_in_terminal(&session, &phone, bytes);
        }
    };
    let typing = tokio::spawn(type_in(from, client, seen, typed));
    // A phone that goes away is noticed even while its input waits for a program to read it.
    let unfilled = (&link.inner.unfilled, screen.as_str());
    tokio::select! {
        () = show(&hub, &session, unfilled, pump, news, frames, drawn) => {}
        _ = connection.closed() => {}
    }
    typing.abort();
}

/// Attaches to the holder from where the phone is, or from a fresh screen.
async fn attach(
    link: &Link,
    session: &str,
    caller: &Caller,
    at: Option<u64>,
    size: TermSize,
    screen: String,
) -> Option<(Client, mpsc::Receiver<News>, Pump, String)> {
    let hub = &link.inner.hub;
    if screen.len() > MAX_SCREEN || hub.session(session).is_none() {
        return None;
    }
    let screen = Screen { id: format!("{}/{screen}", caller.key), size: Some(size) };
    if let Some(at) = at {
        let from = From::Offset(at);
        let (client, mut news) = Client::attach(session, screen.clone(), from).await.ok()?;
        let info = client.info().await.ok()?;
        // Unless the holder doesn't have it any more, or so much came meanwhile that the screen
        // as it is now is what is wanted.
        if (info.first..=info.next).contains(&at) && info.next - at <= BEHIND as u64 {
            let mut pump = Pump::new(at, size_there(&mut news).await?);
            pump.history = link.inner.unfilled.screens().contains(&screen.id);
            return Some((client, news, pump, screen.id));
        }
    }
    // The screen alone, to be there at once.
    let (offset, drawn_at, bytes) = hub.snapshot(session, 0).await?;
    let from = From::Offset(offset);
    let (client, mut news) = Client::attach(session, screen.clone(), from).await.ok()?;
    let mut pump = Pump::new(offset, drawn_at);
    pump.draw(offset, drawn_at, bytes, false);
    // A change of size right at the offset, which the screen doesn't show yet.
    pump.resize(size_there(&mut news).await?);
    Some((client, news, pump, screen.id))
}

/// The size at the offset that was attached from. The holder says it before any output from there,
/// and every later change in its place.
async fn size_there(news: &mut mpsc::Receiver<News>) -> Option<TermSize> {
    loop {
        if let News::Size(size) = news.recv().await? {
            return Some(size);
        }
    }
}

async fn type_in(
    mut from: Frames,
    client: Client,
    seen: watch::Sender<Option<u64>>,
    typed: impl Fn(&[u8]),
) {
    while let Ok(Some(frame)) = from.term().await {
        // A session that has ended takes no more input. Its end comes with the output.
        let _ = match frame {
            Term::Input { number, bytes } => {
                typed(&bytes);
                client.input(number, &bytes).await
            }
            Term::Fits(size) => client.fits(size).await,
            Term::Seen { offset } => {
                seen.send_modify(|seen| *seen = (*seen).max(Some(offset)));
                Ok(())
            }
            _ => Ok(()),
        };
    }
}

async fn write(mut to: SendStream, mut frames: mpsc::Receiver<Term>) {
    while let Some(frame) = frames.recv().await {
        if send_term(&mut to, &frame).await.is_err() {
            return;
        }
    }
    let _ = to.finish();
}

async fn show(
    hub: &Arc<Hub>,
    session: &str,
    (unfilled, screen): (&Unfilled, &str),
    mut pump: Pump,
    mut news: mpsc::Receiver<News>,
    frames: mpsc::Sender<Term>,
    mut drawn: watch::Receiver<Option<u64>>,
) {
    // What it printed before the phone opened it isn't known, so not the whole burst: a session
    // that is flooding then gets screens soon.
    let mut flood = Flood { over: BURST - HISTORY as f64, at: Instant::now() };
    let mut next_screen = Instant::now();
    let mut settled = Instant::now() + SETTLE;
    let mut next_history = Instant::now();
    // Where the last screen without history was taken.
    let mut shown = None;
    let mut noted = None;
    let mut meant = false;
    loop {
        let lacks = pump.history || pump.unseen;
        if noted.replace(lacks) != Some(lacks) {
            unfilled.note(screen, lacks);
        }
        let open = drawn.borrow().is_none_or(|drawn| pump.sent.saturating_sub(drawn) < AHEAD);
        // A screen waits for its turn, and keeps nothing else waiting.
        let early = pump.wants_screen(open) && Instant::now() < next_screen;
        let work = pump.has_more(open);
        let history =
            (pump.history && open && !work).then(|| settled.max(next_history).max(flood.under()));
        tokio::select! {
            item = news.recv() => match item {
                Some(News::Output { offset, bytes }) => {
                    flood.add(bytes.len());
                    pump.output(offset, bytes, flood.under() > Instant::now());
                }
                Some(News::Size(size)) => pump.resize(size),
                Some(News::Typed(number)) => pump.typed = Some(number),
                Some(News::Desk(_)) => {}
                // The connection to the holder broke. The phone opens the stream again.
                None if hub.session(session).is_some() => return,
                Some(News::Ended { meant: by_itself }) => {
                    meant = by_itself;
                    break;
                }
                None => break,
            },
            // The phone closed its side or the connection.
            changed = drawn.changed() => {
                if changed.is_err() {
                    return;
                }
                // What it says now, after the history went out, is about that or something later.
                if pump.first.is_empty() {
                    pump.unseen = false;
                }
            }
            () = sleep_until(next_screen), if early => {}
            permit = frames.reserve(), if work && !early => {
                let Ok(permit) = permit else { return };
                if pump.wants_screen(open) {
                    let Some((offset, size, bytes)) = hub.snapshot(session, 0).await else {
                        // The session is ending: what the holder still has follows as it is.
                        pump.skip();
                        pump.behind = false;
                        continue;
                    };
                    // Slowly while it can't get any further: in the middle of a sequence, the
                    // view stays where that began.
                    let stuck = shown.replace(offset) == Some(offset);
                    let least = if stuck { SETTLE } else { SCREENS };
                    if offset < pump.sent {
                        // Behind what went out, so it would take the phone back. The output goes
                        // on as it is once the flood is over, if none of it was dropped.
                        if flood.under() <= Instant::now() {
                            pump.resume();
                        }
                        next_screen = Instant::now() + least;
                        continue;
                    }
                    // By its size. The longest a big one waits still lets the phone see it move.
                    let pause = Duration::from_secs_f64(bytes.len() as f64 / RATE);
                    next_screen = Instant::now() + pause.min(10 * SETTLE).max(least);
                    settled = Instant::now() + SETTLE;
                    pump.draw(offset, size, bytes, false);
                    // While the flood goes on, what this screen doesn't show waits for the next.
                    pump.behind |= pump.held > 0 && flood.under() > Instant::now();
                }
                if let Some(frame) = pump.frame(open) {
                    permit.send(frame);
                }
            }
            () = until(history) => {
                let Some((offset, size, bytes)) = hub.snapshot(session, HISTORY).await else {
                    pump.history = false;
                    continue;
                };
                if pump.draw_history(offset, size, bytes) {
                    next_history = Instant::now() + HISTORIES;
                } else {
                    settled = Instant::now() + SETTLE;
                }
            }
        }
    }
    // What is left, whatever the phone has drawn, and then the end.
    if (pump.behind || pump.history)
        && let Some((offset, size, bytes)) = hub.snapshot(session, HISTORY).await
        && offset >= pump.sent
        && (pump.behind || bytes.len() <= HISTORY)
    {
        pump.draw(offset, size, bytes, true);
    }
    // No fresh screen to be had: the session is gone.
    pump.skip();
    while let Some(frame) = pump.frame(true) {
        if frames.send(frame).await.is_err() {
            return;
        }
    }
    if meant || hub.is_over(session).await {
        let _ = frames.send(Term::Ended).await;
    }
}

async fn until(at: Option<Instant>) {
    match at {
        Some(at) => sleep_until(at).await,
        None => std::future::pending().await,
    }
}

/// What a session printed lately beyond [`RATE`]. It drains as time passes. While it is above
/// [`BURST`], the phone gets screens in place of the output.
struct Flood {
    over: f64,
    at: Instant,
}

impl Flood {
    fn add(&mut self, len: usize) {
        let now = Instant::now();
        let left = (self.over - (now - self.at).as_secs_f64() * RATE).max(0.0);
        // No more than a second's worth above, so that it is soon over once the flood is.
        self.over = (left + len as f64).min(BURST + RATE);
        self.at = now;
    }

    /// When it is down to [`BURST`] again, which may have passed.
    fn under(&self) -> Instant {
        self.at + Duration::from_secs_f64((self.over - BURST).max(0.0) / RATE)
    }
}

enum Piece {
    Bytes {
        offset: u64,
        bytes: Vec<u8>,
    },
    /// The size from the byte at this offset on.
    Size(u64, TermSize),
}

/// What is on its way from the holder to the phone.
struct Pump {
    /// A fresh screen, which goes before everything else.
    first: VecDeque<Term>,
    pieces: VecDeque<Piece>,
    /// Bytes of output in `pieces`.
    held: usize,
    /// The offset of the next byte from the holder.
    next: u64,
    /// The offset after the last byte that went to the phone.
    sent: u64,
    /// The phone needs a fresh screen. The newest output is kept to go on from it.
    behind: bool,
    /// The phone's screen came without its history.
    history: bool,
    /// The history went out and the phone hasn't said since how far it drew.
    unseen: bool,
    typed: Option<u64>,
    size: TermSize,
}

impl Pump {
    fn new(from: u64, size: TermSize) -> Pump {
        Pump {
            first: VecDeque::new(),
            pieces: VecDeque::new(),
            held: 0,
            next: from,
            sent: from,
            behind: false,
            history: false,
            unseen: false,
            typed: None,
            size,
        }
    }

    /// `flooded`: the phone gets screens in place of the output.
    fn output(&mut self, mut offset: u64, mut bytes: Vec<u8>, flooded: bool) {
        let end = offset + bytes.len() as u64;
        if end <= self.next {
            return;
        }
        if offset < self.next {
            bytes.drain(..(self.next - offset) as usize);
            offset = self.next;
        } else if offset > self.next {
            // The holder no longer had what came between.
            self.clear();
            self.behind = true;
        }
        self.next = end;
        self.held += bytes.len();
        match self.pieces.back_mut() {
            Some(Piece::Bytes { bytes: last, .. }) if last.len() + bytes.len() <= CHUNK => {
                last.extend(bytes);
            }
            _ => {
                let mut rest = bytes;
                while rest.len() > CHUNK {
                    let tail = rest.split_off(CHUNK);
                    let piece = Piece::Bytes { offset, bytes: rest };
                    self.pieces.push_back(piece);
                    (offset, rest) = (offset + CHUNK as u64, tail);
                }
                self.pieces.push_back(Piece::Bytes { offset, bytes: rest });
            }
        }
        self.behind |= self.held > BEHIND || flooded;
        while self.behind && self.held > BEHIND {
            if let Some(Piece::Bytes { bytes, .. }) = self.pieces.pop_front() {
                self.held -= bytes.len();
            }
        }
    }

    fn resize(&mut self, size: TermSize) {
        if size != self.size {
            self.size = size;
            self.pieces.push_back(Piece::Size(self.next, size));
        }
    }

    fn clear(&mut self) {
        self.pieces.clear();
        self.held = 0;
    }

    /// Goes on without a screen to draw. After a gap, from an empty one that says what happened,
    /// so that the newest output is seen and none of it is taken to follow what came before.
    fn skip(&mut self) {
        if let Some(offset) = self.kept().filter(|&at| at > self.sent) {
            let note = b"\x1bc[Some output was skipped here.]\r\n".to_vec();
            self.draw(offset, self.size, note, true);
        }
    }

    /// Takes the screen with its history, unless it is older than what the phone has: the view
    /// that draws it goes back to the start of a sequence that isn't complete, and can lag.
    fn draw_history(&mut self, offset: u64, size: TermSize, bytes: Vec<u8>) -> bool {
        // A screen that takes all that history may take by itself comes without: the phone has it.
        if bytes.len() > HISTORY {
            self.history = false;
            return true;
        }
        let older = offset < self.next || offset == self.next && size != self.size;
        if !older {
            self.draw(offset, size, bytes, true);
        }
        !older
    }

    /// The offset of the oldest output that is kept.
    fn kept(&self) -> Option<u64> {
        self.pieces.iter().find_map(|piece| match piece {
            Piece::Bytes { offset, .. } => Some(*offset),
            Piece::Size(..) => None,
        })
    }

    /// Goes on with the output as it is, if none of it was dropped since what the phone has.
    fn resume(&mut self) {
        self.behind = self.kept().is_some_and(|at| at > self.sent);
    }

    /// Takes a fresh screen that shows the output up to `offset`, and goes on from there.
    /// `whole`: with as much history as a phone gets.
    fn draw(&mut self, offset: u64, size: TermSize, mut bytes: Vec<u8>, whole: bool) {
        (self.history, self.unseen) = (!whole, whole);
        while let Some(piece) = self.pieces.front_mut() {
            match piece {
                Piece::Bytes { offset: at, bytes } if *at + bytes.len() as u64 > offset => {
                    if *at < offset {
                        bytes.drain(..(offset - *at) as usize);
                        self.held -= (offset - *at) as usize;
                        *at = offset;
                    }
                    break;
                }
                Piece::Bytes { bytes, .. } => self.held -= bytes.len(),
                // A change that the screen doesn't show yet.
                Piece::Size(at, _) if *at >= offset => break,
                Piece::Size(..) => {}
            }
            self.pieces.pop_front();
        }
        // What was kept may start after the screen ends. Then another screen is needed.
        self.behind = self.kept().is_some_and(|at| at > offset);
        self.next = self.next.max(offset);
        self.sent = offset;
        // A screen that is too big for a frame would end the stream. An empty one doesn't.
        if bytes.len() > term::MAX - 8 {
            tracing::warn!("a snapshot of {} bytes is too big for a phone", bytes.len());
            bytes = b"\x1bc".to_vec();
        }
        self.first.clear();
        self.first.push_back(Term::Size(size));
        self.first.push_back(Term::Snapshot { offset, bytes });
    }

    fn has_more(&self, open: bool) -> bool {
        !self.first.is_empty()
            || self.typed.is_some()
            || (open && (self.behind || !self.pieces.is_empty()))
    }

    fn wants_screen(&self, open: bool) -> bool {
        open && self.behind && self.first.is_empty() && self.typed.is_none()
    }

    /// The next frame for the phone. Output waits while the phone is too far behind.
    fn frame(&mut self, open: bool) -> Option<Term> {
        if let Some(frame) = self.first.pop_front() {
            return Some(frame);
        }
        if let Some(number) = self.typed.take() {
            return Some(Term::Typed { number });
        }
        if !open {
            return None;
        }
        Some(match self.pieces.pop_front()? {
            Piece::Bytes { offset, bytes } => {
                self.held -= bytes.len();
                self.sent = offset + bytes.len() as u64;
                Term::Output { offset, bytes }
            }
            Piece::Size(_, size) => Term::Size(size),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIZE: TermSize = TermSize { cols: 80, rows: 24 };

    /// What the phone draws: the frames' bytes at their offsets, each byte once and in order.
    fn drawn(pump: &mut Pump, at: &mut u64, screen: &mut Vec<u8>) {
        while let Some(frame) = pump.frame(true) {
            match frame {
                Term::Snapshot { offset, .. } => *at = offset,
                Term::Output { offset, bytes } => {
                    assert_eq!(offset, *at, "a gap or a repeat");
                    *at += bytes.len() as u64;
                    screen.extend(bytes);
                }
                _ => {}
            }
        }
    }

    fn output(offset: u64, len: usize) -> Vec<u8> {
        (offset..offset + len as u64).map(|at| at as u8).collect()
    }

    #[test]
    fn output_that_comes_twice_is_drawn_once() {
        let mut pump = Pump::new(10, SIZE);
        pump.output(0, output(0, 30), false);
        pump.output(20, output(20, 20), false);
        let (mut at, mut screen) = (10, Vec::new());
        drawn(&mut pump, &mut at, &mut screen);
        assert_eq!(screen, output(10, 30));
    }

    #[test]
    fn a_history_that_is_older_than_what_the_phone_has_is_not_drawn() {
        let mut pump = Pump::new(0, SIZE);
        pump.output(0, output(0, 10), false);
        let (mut at, mut screen) = (0, Vec::new());
        drawn(&mut pump, &mut at, &mut screen);
        assert!(!pump.draw_history(5, SIZE, Vec::new()));
        assert!(!pump.draw_history(10, TermSize { cols: 1, rows: 1 }, Vec::new()));
        assert!(pump.draw_history(10, SIZE, Vec::new()));
    }

    #[test]
    fn a_change_of_size_that_the_screen_does_not_show_follows_it() {
        let wide = TermSize { cols: 120, rows: 40 };
        let mut pump = Pump::new(0, SIZE);
        pump.output(0, output(0, 10), false);
        pump.resize(wide);
        pump.output(10, output(10, 10), false);
        // A screen with the output up to the change, still in the old size.
        pump.draw(10, SIZE, Vec::new(), true);
        let frames: Vec<Term> = std::iter::from_fn(|| pump.frame(true)).collect();
        assert!(matches!(
            frames[..],
            [
                Term::Size(SIZE),
                Term::Snapshot { offset: 10, .. },
                Term::Size(size),
                Term::Output { offset: 10, .. },
            ] if size == wide
        ));
    }

    #[test]
    fn a_phone_that_falls_behind_goes_on_from_a_fresh_screen() {
        let mut pump = Pump::new(0, SIZE);
        let mut offset = 0;
        for _ in 0..20 {
            pump.output(offset, output(offset, CHUNK), false);
            offset += CHUNK as u64;
        }
        assert!(pump.wants_screen(true));
        assert!(pump.held <= BEHIND);
        // The screen shows everything up to a little before the end.
        let shown = offset - 100;
        pump.draw(shown, SIZE, Vec::new(), true);
        let (mut at, mut screen) = (0, Vec::new());
        drawn(&mut pump, &mut at, &mut screen);
        assert_eq!(screen, output(shown, 100));
        assert!(!pump.behind);

        // A screen older than what is kept doesn't count: another one follows.
        for _ in 0..20 {
            pump.output(offset, output(offset, CHUNK), false);
            offset += CHUNK as u64;
        }
        pump.draw(offset - 2 * BEHIND as u64, SIZE, Vec::new(), true);
        assert!(pump.behind);

        // Without a screen, the newest output still arrives, after a note.
        pump.skip();
        let (mut at, mut screen) = (0, Vec::new());
        drawn(&mut pump, &mut at, &mut screen);
        assert_eq!(at, offset);
        assert!(!screen.is_empty() && !pump.behind);
    }
}
