// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The holder's work, the same on every system: the threads that serve its connections and type into
//! the terminal. The system's part opens the terminal, the socket and the shell, and feeds this.
//!
//! The holder never waits for a reader: output goes into the ring and each connection's writer
//! follows it at its own pace.

mod state;

use crate::proto::{self, Ended, Hello, If, Info, Reads, Reply, Request, Welcome};
use kr_wire::TermSize;
pub use state::State;
use state::{ANYBODY, Conn, Input, Only, QUEUE, Resize, When, phone_of};
use std::cell::Cell;
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// A small stack is plenty for what these threads do, and memory is what a holder has to save.
const STACK: usize = 128 * 1024;
/// How much is written to a connection at a time.
const PIECE: usize = 4 * 1024;
/// How long a session waits for the last output to be taken, once the shell is gone.
const LAST: Duration = Duration::from_secs(2);
/// How long a window that starts a session may take to attach.
pub const WINDOW_DUE: Duration = Duration::from_secs(5);
/// A session that a window started ends after this long with nobody connected and nothing running,
/// or up to twice that when something ran in it at first.
const ORPHAN: Duration = Duration::from_secs(600);
/// How long a program may take to read what was typed for it and nobody else.
const READS: Duration = Duration::from_secs(5);
/// Less than a terminal takes unread, so that writing it never waits: a write that waits goes on
/// into whatever reads next.
const CHUNK: usize = 512;
/// The longest that `type_if` may take. Everybody else's typing waits for it.
const LIMIT: Duration = Duration::from_secs(30);

/// Ctrl-C and its like, pressed alone: a terminal acts on them at once, whatever waits to be read.
pub fn stops(bytes: &[u8]) -> bool {
    matches!(bytes, [0x03 | 0x1a | 0x1c]) || key_stops(bytes)
}

/// The same from a terminal on Windows, which says each key and its release as
/// `CSI key;scan;character;down;state;times _`.
fn key_stops(bytes: &[u8]) -> bool {
    let Ok(mut rest) = std::str::from_utf8(bytes) else { return false };
    let mut stops = false;
    while let Some((key, after)) = rest.strip_prefix("\x1b[").and_then(|key| key.split_once('_')) {
        let mut fields = key.split(';');
        let (code, _, character, down) =
            (fields.next(), fields.next(), fields.next(), fields.next());
        // Shift, Ctrl and Alt go down with it.
        if down == Some("1") && !matches!(code, Some("16" | "17" | "18")) {
            if !matches!(character, Some("3" | "26" | "28")) {
                return false;
            }
            stops = true;
        }
        rest = after;
    }
    stops && rest.is_empty()
}

/// Ctrl-U, which takes away what is typed of a line.
const CLEAR: &[u8] = b"\x15";

/// What comes before words that go in as one paste.
const PASTE: &[u8] = b"\x1b[200~";

/// Whether nothing of these bytes stays behind in a terminal that keeps what is typed until a line
/// ends: the line has its end, or a key took it away or handed it over.
fn ends_line(bytes: &[u8]) -> bool {
    // Ctrl-C, Ctrl-D, Ctrl-U, Ctrl-Z and Ctrl-\.
    matches!(bytes.last(), Some(b'\r' | b'\n' | 0x03 | 0x04 | 0x15 | 0x1a | 0x1c))
}

fn key(byte: u8) -> bool {
    byte < b' ' || byte == 0x7f
}

/// How much to write in one go, without stopping inside an escape sequence: an Esc on its own is a
/// key.
fn cut(bytes: &[u8]) -> usize {
    if bytes.len() <= CHUNK {
        return bytes.len();
    }
    let escape = bytes[CHUNK - 8..CHUNK].iter().rposition(|&byte| byte == 0x1b);
    escape.map_or(CHUNK, |at| CHUNK - 8 + at)
}

/// The terminal and what runs in it.
pub trait Pty: Send + Sync {
    fn resize(&self, size: TermSize, pixels: (u16, u16));
    /// The terminal is still taking the last new size, and a key that goes in now may get lost. For
    /// a second at most.
    fn settling(&self) -> bool {
        false
    }
    /// The process group in front, or zero.
    fn front(&self) -> u32;
    /// This program runs, and it is what reads the typing: it or its group is in front.
    fn takes(&self, program: u32) -> bool;
    /// The terminal shows what is typed. False where the system doesn't say.
    fn shows(&self) -> bool;
    /// How many typed bytes nothing has read yet. A look that fails counts as some: it is no proof
    /// that all was read.
    fn unread(&self) -> usize;
    /// Returns once what was just written for `program` is there for `unread` to count, where that
    /// takes a moment. One that stays while `program` reads goes on no longer once `stopped` says so.
    fn arrived(&self, _program: u32, _stopped: &dyn Fn(usize) -> bool) {}
    /// Lets a moment pass while `program` reads. It may end meanwhile. The same goes for `stopped`.
    fn wait(&self, _program: u32, _stopped: &dyn Fn() -> bool) {
        thread::sleep(Duration::from_micros(200));
    }
    /// Throws those away.
    fn drop_unread(&self);
    /// The same, right after `typed` went in. True if that is what was there, all of it: then nobody
    /// has taken any of it, and nobody will. One that looks first and takes then can have seen it,
    /// as Cygwin does for a moment. False where the system doesn't tell what it throws away.
    fn take_back(&self, _typed: &[u8]) -> bool {
        self.drop_unread();
        false
    }
    /// Keeps whoever started `program` from running until the returned value is dropped: once the
    /// program ends, a shell behind it would read what it left before that can be thrown away.
    fn hold_back(&self, _program: u32) -> Option<Box<dyn std::any::Any>> {
        None
    }
    /// The terminal keeps what is typed until a line ends, and `unread` doesn't count a line that
    /// is half typed.
    fn line_mode(&self) -> bool {
        false
    }
    /// The terminal reads like this now. False where the system doesn't say.
    fn reads(&self, _how: Reads) -> bool {
        false
    }
    /// Something was printed that nobody has taken out of the terminal yet. False where the system
    /// doesn't say.
    fn printing(&self) -> bool {
        false
    }
    /// No process but the shell has this terminal, and the shell is still a shell.
    fn alone(&self) -> bool;
    /// Hangs up the way a closed window does and makes sure of it. Returns at once, with the
    /// thread that does the making sure: the holder may not leave before it is done.
    fn hang_up(&self) -> Option<thread::JoinHandle<()>>;
}

/// A connection to the socket.
pub trait Wire: Read + Write + Send + Sized + 'static {
    fn another(&self) -> io::Result<Self>;
    /// Nothing more goes out. What comes in can still be read.
    fn finish(&self);
    fn cut(&self);
}

/// What never changes about a session.
#[derive(Clone, Debug, Default)]
pub struct Facts {
    pub session: String,
    pub version: String,
    pub shell: u32,
    pub started_as: String,
    pub tty: String,
    pub started: u64,
    pub from_window: bool,
    pub own_window: bool,
    /// The file that leads here, which `kr uninstall` removes: the socket, or on Windows what stands
    /// for it.
    pub socket: Option<PathBuf>,
}

pub struct Holder {
    state: Mutex<State>,
    /// There may be something to send to a connection.
    news: Condvar,
    /// There is input to type, or room for more.
    typing: Condvar,
    /// A window has taken output, or nobody waits for one.
    room: Condvar,
    /// Somebody came or went, or the shell ended.
    life: Condvar,
    /// Output is on its way from the terminal into the ring.
    taking: AtomicBool,
    pty: Box<dyn Pty>,
    instance: u64,
    facts: Facts,
}

impl Holder {
    pub fn new(state: State, pty: Box<dyn Pty>, instance: u64, facts: Facts) -> Arc<Holder> {
        Arc::new(Holder {
            state: Mutex::new(state),
            news: Condvar::new(),
            typing: Condvar::new(),
            room: Condvar::new(),
            life: Condvar::new(),
            taking: AtomicBool::new(false),
            pty,
            instance,
            facts,
        })
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// To be said before output is read, where that is known: a look that finds none waiting in the
    /// terminal has to know that some is neither there nor in the ring.
    pub fn taking(&self, now: bool) {
        self.taking.store(now, Ordering::SeqCst);
    }

    pub fn output(&self, bytes: &[u8]) {
        let mut state = self.state();
        state.ring.push(bytes);
        self.taking(false);
        self.news.notify_all();
        // The program is held back by not reading what it prints next.
        while let Some(wait) = state.held_back() {
            let waited = self.room.wait_timeout(state, wait);
            state = waited.unwrap_or_else(|poisoned| poisoned.into_inner()).0;
        }
    }

    /// The shell has ended. Nothing is held back from here on.
    pub fn shell_gone(&self) {
        self.state().shell_gone = true;
        self.room.notify_all();
    }

    /// The shell is gone.
    pub fn end(&self, mut ended: Ended) {
        let mut state = self.state();
        ended.typed = state.typed_any;
        ended.closed = state.closing;
        ended.age = now().saturating_sub(self.facts.started);
        state.ended = Some(ended);
        drop(state);
        self.news.notify_all();
        self.typing.notify_all();
        self.life.notify_all();
    }

    pub fn close(&self) {
        self.close_if(|_| true);
    }

    fn close_if(&self, still: impl FnOnce(&State) -> bool) {
        let mut state = self.state();
        if !still(&state) || std::mem::replace(&mut state.closing, true) {
            return;
        }
        drop(state);
        self.typing.notify_all();
        self.room.notify_all();
        let hanging = self.pty.hang_up();
        let mut state = self.state();
        (state.hanging, state.hung) = (hanging, true);
        drop(state);
        self.life.notify_all();
    }

    /// Takes one connection, with a thread for each direction.
    pub fn serve<W: Wire>(self: &Arc<Self>, wire: W) -> io::Result<()> {
        let out = wire.another()?;
        let conn = self.state().join();
        self.life.notify_all();
        let holder = self.clone();
        spawn(move || holder.writes(conn, out)).inspect_err(|_| self.leave(conn))?;
        let holder = self.clone();
        spawn(move || holder.reads(conn, wire)).inspect_err(|_| self.leave(conn))?;
        Ok(())
    }

    fn leave(&self, conn: u64) {
        self.state().conns.remove(&conn);
        self.news.notify_all();
        self.typing.notify_all();
        self.room.notify_all();
        self.life.notify_all();
    }

    fn reads(&self, conn: u64, mut wire: impl Wire) {
        while let Ok(Some((kind, body))) = proto::read(&mut wire) {
            match kind {
                proto::HELLO => self.hello(conn, &body),
                proto::REQUEST => self.request(conn, &body),
                proto::INPUT => {
                    if let Some((instance, number, bytes)) = proto::parse_input(&body)
                        && instance == self.instance
                        && !bytes.is_empty()
                    {
                        self.input(conn, number, bytes);
                    }
                }
                proto::FITS => {
                    if let Some((size, pixels)) = proto::parse_fits(&body) {
                        // Under the lock, so that two of these can't reach the terminal in another
                        // order than the ring.
                        let mut state = self.state();
                        let resize = state.fits(conn, size, pixels);
                        self.apply(resize);
                    }
                }
                proto::GROUND => {
                    let dark = proto::parse_ground(&body);
                    if let Some(who) = self.state().conns.get_mut(&conn).filter(|who| who.window) {
                        who.dark = dark;
                    }
                }
                // A kind from a later version.
                _ => {}
            }
            self.news.notify_all();
        }
        self.leave(conn);
        wire.cut();
    }

    fn hello(&self, conn: u64, body: &[u8]) {
        let Ok(hello) = serde_json::from_slice::<Hello>(body) else { return };
        let welcome = Welcome {
            instance: self.instance,
            version: self.facts.version.clone(),
            session: self.facts.session.clone(),
        };
        let mut state = self.state();
        if let Some(who) = state.conns.get_mut(&conn) {
            who.client = hello.client;
            who.window = hello.window;
            who.out.extend(proto::json(proto::WELCOME, &welcome));
        }
    }

    fn request(&self, conn: u64, body: &[u8]) {
        let Some((head, blob)) = proto::split(body) else { return };
        let Ok(request) = serde_json::from_slice::<Request>(head) else { return };
        let mut reply = Reply { id: request.id, ..Reply::default() };
        let mut answer = Vec::new();
        let info = (request.op == "info").then(|| self.info());
        if request.op == "close" {
            self.close();
        }
        if request.op == "forget" {
            self.forget(&request.name);
        }
        let mut state = self.state();
        match request.op.as_str() {
            "attach" => {
                let (first, next) = (state.ring.first(), state.ring.next());
                (reply.first, reply.next, reply.fresh) = (first, next, !state.window_seen);
                if let Some(who) = state.conns.get_mut(&conn) {
                    let at = if request.new { next } else { request.from.unwrap_or(first) };
                    who.at = Some(at.min(next));
                    (who.size_sent, who.desk_sent, who.ended_sent) = (None, None, false);
                    let window = who.window;
                    state.window_seen |= window;
                }
            }
            "info" => reply.info = info,
            "stash" => {
                if !state.stash(&request.name, blob) {
                    reply.error = Some("full".into());
                }
            }
            "stashed" => {
                if let Some(blob) = state.stashed(&request.name) {
                    reply.found = true;
                    answer.clone_from(blob);
                }
            }
            "close" | "forget" => {}
            // Whoever writes into the terminal sees it.
            "stop" => state.stops += 1,
            "type" | "type_unshown" => {
                if let Some(program) = request.program {
                    let unshown = request.op == "type_unshown";
                    let within = request.within.map(Duration::from_millis);
                    let (lines, when) = (request.lines, None);
                    let (stops, id) = (request.stops.unwrap_or(state.stops), request.id);
                    let only = Only { program, unshown, within, lines, when, stops, conn, id };
                    state.input_for(only, blob);
                    self.typing.notify_all();
                    // Whoever writes into the terminal answers.
                    return;
                }
                reply.error = Some("unsupported".into());
            }
            "type_if" => {
                let only_if = request.only_if.map(serde_json::from_value::<If>);
                // A number that no program has would mean whatever reads.
                let nobody = |only_if: &If| only_if.program.is_some_and(|it| it.pid == ANYBODY);
                if let Some(Ok(only_if)) = only_if.filter(|it| !it.as_ref().is_ok_and(nobody)) {
                    let limit = request.limit.map_or(READS, Duration::from_millis).min(LIMIT);
                    let only = Only {
                        program: only_if.program.map_or(ANYBODY, |program| program.pid),
                        unshown: only_if.reads == Some(Reads::Unshown),
                        within: request.within.map(Duration::from_millis),
                        lines: false,
                        when: Some(When { only_if, until: Instant::now() + limit }),
                        stops: state.stops,
                        conn,
                        id: request.id,
                    };
                    state.input_for(only, blob);
                    self.typing.notify_all();
                    return;
                }
                reply.error = Some("unsupported".into());
            }
            _ => reply.error = Some("unsupported".into()),
        }
        // Queued under the same lock as the attach, so that no output gets in front of it.
        state.tell(conn, proto::with_blob(proto::REPLY, &reply, &answer));
    }

    /// A phone was removed: what it typed and no program has taken yet goes.
    fn forget(&self, phone: &str) {
        let mut state = self.state();
        if state.forget(phone) {
            // Not under the lock: a console answers only while its output is taken, which needs it.
            state.flushing = true;
            drop(state);
            self.empty();
            self.state().flushing = false;
        }
        // For who waited for room in the queue, and for who writes into the terminal.
        self.typing.notify_all();
    }

    fn info(&self) -> Info {
        // Both look at the whole system, so not under the lock.
        let (front, alone) = (self.pty.front(), self.pty.alone());
        let state = self.state();
        let facts = &self.facts;
        Info {
            version: facts.version.clone(),
            session: facts.session.clone(),
            holder: std::process::id(),
            shell: facts.shell,
            started_as: facts.started_as.clone(),
            front,
            started: facts.started,
            size: state.size,
            first: state.ring.first(),
            next: state.ring.next(),
            desk: state.desk(),
            from_window: facts.from_window,
            own_window: facts.own_window,
            alone,
            tty: facts.tty.clone(),
        }
    }

    fn input(&self, conn: u64, number: u64, bytes: &[u8]) {
        let settling = self.pty.settling();
        let mut state = self.state();
        let resize = state.input(conn, number, bytes, settling);
        // The program gets its new size before the key that was typed for it.
        self.apply(resize);
        self.typing.notify_all();
        self.news.notify_all();
        // A program that doesn't read holds back whoever types at it, and nobody else. One whose
        // phone was removed types nothing more, and holds nothing back.
        while state.input_bytes > QUEUE
            && !state.closing
            && state.ended.is_none()
            && state.takes(conn)
        {
            state = self.typing.wait(state).unwrap_or_else(|poisoned| poisoned.into_inner());
        }
    }

    fn apply(&self, resize: Option<Resize>) {
        if let Some(resize) = resize {
            self.pty.resize(resize.size, resize.pixels);
        }
    }

    fn writes(&self, conn: u64, mut wire: impl Wire) {
        let mut batch = Vec::new();
        loop {
            batch.clear();
            let last = {
                let mut state = self.state();
                loop {
                    let Some(last) = state.collect(conn, &mut batch) else { return };
                    if !batch.is_empty() || last {
                        if let Some(conn) = state.conns.get_mut(&conn) {
                            conn.writing = Some(Instant::now());
                        }
                        break last;
                    }
                    state = self.news.wait(state).unwrap_or_else(|poisoned| poisoned.into_inner());
                }
            };
            // In pieces, to see that a slow one takes something.
            for piece in batch.chunks(PIECE) {
                if wire.write_all(piece).is_err() {
                    self.leave(conn);
                    return wire.cut();
                }
                if let Some(conn) = self.state().conns.get_mut(&conn) {
                    conn.writing = Some(Instant::now());
                }
            }
            if let Some(conn) = self.state().conns.get_mut(&conn) {
                conn.writing = None;
            }
            self.room.notify_all();
            if last {
                wire.finish();
                if let Some(conn) = self.state().conns.get_mut(&conn) {
                    conn.told = true;
                }
                self.life.notify_all();
                return;
            }
        }
    }

    /// Writes the input into the terminal, on a thread of its own: a program that doesn't read must
    /// not stop anything else.
    pub fn types(self: &Arc<Self>, mut terminal: impl Write + Send + 'static) -> io::Result<()> {
        let holder = self.clone();
        spawn(move || {
            loop {
                let Some(Input { client, number, bytes, only }) = holder.next_input() else {
                    return;
                };
                let number = match only {
                    Some(only) => {
                        let done = match &only.when {
                            Some(when) if only.program == ANYBODY => {
                                holder.put(&mut terminal, &only, when, &bytes)
                            }
                            _ => holder.hand(&mut terminal, &only, &bytes),
                        };
                        let mut reply = Reply { id: only.id, ..Reply::default() };
                        if let Err(no) = done {
                            (reply.error, reply.read) = (Some(no.error.to_owned()), no.read);
                            if only.when.is_some() {
                                reply.failed = Some(no.failed.to_owned());
                            }
                        }
                        let reply = proto::with_blob(proto::REPLY, &reply, &[]);
                        holder.state().tell(only.conn, reply);
                        0
                    }
                    None if holder.pass(&mut terminal, &client, &bytes) => number,
                    None => 0,
                };
                holder.state().typed(&client, number, bytes.len());
                holder.typing.notify_all();
                holder.news.notify_all();
            }
        })
        .map(drop)
    }

    /// Throws away what waits in the terminal. The system feeds in more as it is emptied.
    fn empty(&self) {
        // Twice in a row: more may still be on its way after one look that finds nothing.
        let mut quiet = 0;
        for _ in 0..100 {
            self.pty.drop_unread();
            thread::sleep(Duration::from_millis(1));
            quiet = if self.pty.unread() == 0 { quiet + 1 } else { 0 };
            if quiet == 2 {
                break;
            }
        }
        self.state().half = None;
    }

    /// Writes what one screen typed, a piece at a time: what a program is slow to read can still
    /// be dropped.
    fn pass(&self, terminal: &mut impl Write, client: &str, bytes: &[u8]) -> bool {
        let mut rest = bytes;
        loop {
            let (removed, alone) = {
                let state = self.state();
                (state.writing != client, state.alone)
            };
            if removed {
                // The piece that was on its way when the phone was removed is there by now.
                if alone {
                    self.empty();
                }
                return false;
            }
            if rest.is_empty() {
                return true;
            }
            let (chunk, after) = rest.split_at(cut(rest));
            let half = self.half(chunk, ANYBODY);
            if terminal.write_all(chunk).is_err() {
                return false;
            }
            self.state().wrote(chunk, half);
            rest = after;
        }
    }

    /// Writes for whatever reads, if what it asks for holds. All of it, because what somebody types
    /// from then on comes behind it.
    fn put(
        &self,
        terminal: &mut impl Write,
        only: &Only,
        when: &When,
        bytes: &[u8],
    ) -> Result<(), No> {
        let refused = |failed| No { error: "refused", failed, read: None };
        loop {
            if let Some(failed) = self.fails(only, when) {
                return Err(refused(failed));
            }
            if self.may_write(only) {
                break;
            }
            thread::sleep(Duration::from_millis(1));
        }
        let half = self.half(bytes, ANYBODY);
        terminal.write_all(bytes).map_err(|_| refused("program"))?;
        self.state().wrote(bytes, half);
        Ok(())
    }

    /// What `type_if` asks for and doesn't hold now, right before the first byte goes in. Whatever
    /// is typed from here on comes behind it: one thread writes, and takes the next input only when
    /// it is done.
    fn fails(&self, only: &Only, when: &When) -> Option<&'static str> {
        let only_if = &when.only_if;
        if Instant::now() > when.until {
            return Some("late");
        }
        if only_if.reads.is_some_and(|how| !self.pty.reads(how)) {
            return Some("reads");
        }
        // In this order: what was just typed is shown a moment later, and what isn't in the terminal
        // any more is on its way or in the ring.
        let printing = only_if.printed.is_some() && {
            self.pty.unread();
            self.pty.printing()
        };
        let state = self.state();
        let more = printing || self.taking.load(Ordering::SeqCst);
        if only.stops != state.stops || only_if.stops.is_some_and(|stops| stops != state.stops) {
            return Some("stops");
        }
        if only_if.keys.is_some_and(|keys| keys != state.keys) {
            return Some("keys");
        }
        only_if.printed.is_some_and(|at| more || state.ring.next() > at).then_some("printed")
    }

    /// Nothing goes in while the terminal is emptied. And from the first byte on, whoever typed last
    /// is not the last any more.
    fn may_write(&self, only: &Only) -> bool {
        let mut state = self.state();
        let may = !state.flushing && state.stops == only.stops;
        if may {
            state.writing.clear();
        }
        may
    }

    /// These bytes would be half a line. To be asked before they go in: a program that takes keys
    /// one by one may have them, and go over to whole lines, a moment later.
    fn half(&self, bytes: &[u8], program: u32) -> Option<u32> {
        (!ends_line(bytes) && self.pty.line_mode()).then_some(program)
    }

    /// Somebody has typed half a line, and these words would become the rest of it. An Enter or
    /// another key is meant for what stands there, and so are more words for the same program: one
    /// that takes single keys may not have said so yet when it has just started.
    fn joins(&self, only: &Only, bytes: &[u8]) -> bool {
        let words = bytes.first().is_some_and(|&byte| !key(byte)) || bytes.starts_with(PASTE);
        let half = self.state().half;
        let others = half.is_some_and(|program| only.unshown || program != only.program);
        words && others && self.pty.line_mode()
    }

    /// What the terminal is set to says that these words aren't for what reads there now. `before`:
    /// what of them is written already.
    fn refuses(&self, only: &Only, before: &[u8]) -> bool {
        if only.unshown {
            return self.pty.shows();
        }
        let lines = self.pty.line_mode();
        // Whoever has the start of a line gets the rest of it.
        let starts = before.last().is_none_or(|&byte| byte == b'\r');
        // A line for whatever reads is no answer to a question for a secret.
        let secret = only.within.is_some() && lines && !self.pty.shows();
        secret || only.lines && starts && !lines
    }

    /// Types for one program and nobody else: what it leaves unread, a shell behind it would run.
    fn hand(&self, terminal: &mut impl Write, only: &Only, bytes: &[u8]) -> Result<(), No> {
        let when = only.when.as_ref();
        let until = when.map_or_else(|| Instant::now() + READS, |when| when.until);
        // A number that was used again is another program.
        let started = when.and_then(|when| when.only_if.program).map(|program| program.started);
        let takes = || {
            self.pty.takes(only.program)
                && started.is_none_or(|at| crate::started(only.program) == Some(at))
        };
        let mut rest = bytes;
        // When the line that is to be read now went in, and how much of it has by now.
        let mut wrote: Option<(Instant, usize)> = None;
        // The program has read a line of these before that one.
        let mut lines = false;
        // Until the answer is known: before the first byte goes in and until the last is gone.
        let behind = self.pty.hold_back(only.program);
        // Somebody who presses Ctrl-C at the desk doesn't wait for a program to read.
        let stopped = || self.state().stops != only.stops;
        let over = || stopped() || Instant::now() > until;
        // Whoever takes a paste reads all of it, and is left inside it without its end.
        let by_line = only.within.is_some() && !bytes.starts_with(PASTE);
        let late = |at: Instant| only.within.is_some_and(|within| at.elapsed() > within);
        // Some of it was read, and how much.
        let (mut part, mut read) = (false, None);
        let failed = loop {
            // In this order: a program that reads no more never does again.
            let unread = self.pty.unread();
            // Also before the first byte and between two lines, where nothing is unread.
            let stop = (unread > 0 || !rest.is_empty()) && stopped();
            // A program that has begun to read gets its time for the rest.
            let ignored = wrote.is_some_and(|(at, all)| unread >= all && late(at));
            let gone = !takes();
            if gone || stop || ignored || Instant::now() > until {
                // It may have read everything and then ended, as a pager does on "q". Windows throws
                // the rest away by itself, so there nothing left says nothing.
                let unread = self.pty.unread();
                let all = cfg!(unix) && rest.is_empty() && unread == 0;
                part = lines || cfg!(unix) && wrote.is_some_and(|(_, all)| unread < all);
                let went = &bytes[..bytes.len() - rest.len()];
                read = when.and_then(|_| self.was_read(went, unread));
                // Before the first write, what is there is the person's and stays.
                if !went.is_empty() {
                    if self.pty.take_back(went) && when.is_some() {
                        read = Some(0);
                    }
                    self.state().half = None;
                }
                break (!all).then_some(match (gone, stop) {
                    (true, _) => "program",
                    (_, true) => "stops",
                    _ => "late",
                });
            }
            if unread > 0 && rest.len() < bytes.len() {
                self.pty.wait(only.program, &over);
            } else if unread > 0 {
                // Typed by the person before this: Windows would throw it away with ours if we
                // followed the program and it ended.
                if let Some(why) = when.and_then(|when| self.fails(only, when)) {
                    break Some(why);
                }
                thread::sleep(Duration::from_millis(1));
            } else if rest.is_empty() {
                break None;
            } else if let before = &bytes[..bytes.len() - rest.len()]
                && let Some(why) = when
                    .filter(|_| before.is_empty())
                    // The program last: the terminal may be set for another one that has it by now.
                    .and_then(|when| self.fails(only, when).or((!takes()).then_some("program")))
                    .or_else(|| self.refuses(only, before).then_some("reads"))
            {
                // Nothing is unread, so what ends a line has been read.
                part = lines || before.last() == Some(&b'\r');
                read = when.and_then(|_| self.was_read(before, 0));
                // The start of a long line would become the start of the secret.
                if !before.is_empty() && !ends_line(before) {
                    self.pty.drop_unread();
                    self.state().half = None;
                }
                break Some(why);
            } else if rest.len() == bytes.len() && self.joins(only, bytes) {
                // A secret is typed blind, and what stood there before its question is no part of
                // it. Most programs have thrown that away without a word, so it goes.
                if !only.unshown || terminal.write_all(CLEAR).is_err() {
                    break Some("half");
                }
                self.state().wrote(CLEAR, None);
            } else if !self.may_write(only) {
                thread::sleep(Duration::from_millis(1));
            } else {
                let mut length = cut(rest);
                // A line at a time for a program that may read one and no more.
                if by_line && let Some(end) = rest[..length].iter().position(|&byte| byte == b'\r')
                {
                    length = end + 1;
                }
                if by_line && bytes[..bytes.len() - rest.len()].last() == Some(&b'\r') {
                    (wrote, lines) = (None, true);
                }
                let (chunk, after) = rest.split_at(length);
                let half = self.half(chunk, only.program);
                if terminal.write_all(chunk).is_err() {
                    break Some("program");
                }
                self.state().wrote(chunk, half);
                let (at, all) = wrote.unwrap_or_else(|| (Instant::now(), 0));
                // Windows counts keys and not bytes, and stays here until they are read.
                let most = Cell::new(1);
                self.pty.arrived(only.program, &|left| {
                    most.set(most.get().max(left));
                    over() || left >= most.get() && late(at)
                });
                let count = if cfg!(unix) { chunk.len() } else { most.get() };
                wrote = Some((at, all + count));
                rest = after;
            }
        };
        drop(behind);
        let error = match when {
            Some(_) if rest.len() == bytes.len() => "refused",
            Some(_) => "part",
            None if part => "part",
            None => {
                read = (rest.len() == bytes.len()).then_some(0);
                "gone"
            }
        };
        failed.map_or(Ok(()), |failed| Err(No { error, failed, read }))
    }

    /// How many of the bytes that went in were read, where the system can tell. Half a line that the
    /// terminal keeps was not, and doesn't count as unread either.
    fn was_read(&self, went: &[u8], unread: usize) -> Option<u64> {
        let enter = |byte: &u8| matches!(byte, b'\r' | b'\n');
        let whole = match self.pty.line_mode() {
            // A key that edits the line takes bytes away.
            true if went.iter().any(|byte| key(*byte) && !enter(byte)) => return None,
            true => went.iter().rposition(enter).map_or(0, |at| at + 1),
            false => went.len(),
        };
        (cfg!(unix) && !went.is_empty()).then_some(whole.saturating_sub(unread) as u64)
    }

    fn next_input(&self) -> Option<Input> {
        let mut state = self.state();
        loop {
            let settling = self.pty.settling();
            if !state.flushing
                && let Some(input) = state.next(settling)
            {
                // Words for one program wait until nothing else does: hand() says when they go in.
                if input.only.is_none() {
                    let other = phone_of(&state.writing) != phone_of(&input.client);
                    state.writing.clone_from(&input.client);
                    // Only a phone, which is "<key>/<screen>", can be removed.
                    if other && input.client.contains('/') {
                        // Not known until it was looked at, which is not done under the lock.
                        state.alone = false;
                        let ended_line = state.ended_line;
                        drop(state);
                        let alone = (ended_line || !self.pty.line_mode()) && self.pty.unread() == 0;
                        self.state().alone = alone;
                    }
                }
                return Some(input);
            }
            if state.ended.is_some() {
                return None;
            }
            state = if settling {
                // Nothing says when the terminal has settled.
                let woken = self.typing.wait_timeout(state, Duration::from_millis(1));
                woken.unwrap_or_else(|poisoned| poisoned.into_inner()).0
            } else {
                self.typing.wait(state).unwrap_or_else(|poisoned| poisoned.into_inner())
            };
        }
    }

    /// Returns when the holder has nothing left to do.
    pub fn keep(&self) {
        let mut state = self.state();
        // Since when nobody has been connected, and whether the shell was alone then.
        let mut empty: Option<(Instant, bool)> = None;
        while state.ended.is_none() {
            let nobody = state.conns.is_empty() && !state.closing;
            // Nobody can come any more, as after `kr uninstall`: when the last window has gone, that
            // is a terminal that was closed.
            if nobody {
                drop(state);
                if self.unreachable() {
                    self.close_if(|state| state.conns.is_empty());
                }
                state = self.state();
                // Somebody may have come, or the shell ended, while we looked.
                if state.ended.is_some() || !state.conns.is_empty() || state.closing {
                    continue;
                }
            }
            // Without the main process nobody else ends sessions that were left behind.
            if !(nobody && (self.facts.from_window || self.facts.own_window)) {
                empty = None;
                state = self.life.wait(state).unwrap_or_else(|poisoned| poisoned.into_inner());
                continue;
            }
            let Some((since, was_alone)) = empty else {
                drop(state);
                empty = Some((Instant::now(), self.pty.alone()));
                state = self.state();
                continue;
            };
            let left = ORPHAN.saturating_sub(since.elapsed());
            if left.is_zero() {
                drop(state);
                if was_alone && self.pty.alone() {
                    // Somebody may have come while we looked.
                    self.close_if(|state| state.conns.is_empty());
                }
                empty = None;
                state = self.state();
                continue;
            }
            let waited = self.life.wait_timeout(state, left);
            state = waited.unwrap_or_else(|poisoned| poisoned.into_inner()).0;
        }
        // Whoever is attached gets the last output, and a window that is on its way gets its moment.
        // Written is enough: the socket keeps it, whether or not they hang up. A window at the desk
        // gets it however long its terminal takes; closing that window ends the wait.
        let due = (self.facts.from_window || self.facts.own_window) && !state.window_seen;
        let until = Instant::now() + if due { WINDOW_DUE } else { LAST };
        loop {
            let waits = |conn: &Conn| conn.at.is_some() && !conn.told;
            let left = until.saturating_duration_since(Instant::now());
            let window = state.conns.values().any(|conn| conn.window && waits(conn));
            let others = state.conns.values().any(waits) || (due && !state.window_seen);
            let hanging_up = state.closing && !state.hung;
            if !window && !hanging_up && (!others || left.is_zero()) {
                break;
            }
            let pause = Duration::from_millis(100);
            let waited = self.life.wait_timeout(state, left.clamp(Duration::from_millis(1), pause));
            state = waited.unwrap_or_else(|poisoned| poisoned.into_inner()).0;
        }
        // What didn't hear the hang-up is killed before we go.
        let hanging = state.hanging.take();
        drop(state);
        if let Some(hanging) = hanging {
            let _ = hanging.join();
        }
    }

    fn unreachable(&self) -> bool {
        let gone = |path: &PathBuf| {
            std::fs::symlink_metadata(path).is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
        };
        self.facts.socket.as_ref().is_some_and(gone)
    }
}

/// Why typing wasn't done, as the reply has it.
struct No {
    error: &'static str,
    failed: &'static str,
    read: Option<u64>,
}

/// Milliseconds since 1970.
pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_millis() as u64)
}

pub fn spawn(run: impl FnOnce() + Send + 'static) -> io::Result<thread::JoinHandle<()>> {
    thread::Builder::new().stack_size(STACK).spawn(run)
}

#[cfg(test)]
mod tests {
    use super::stops;

    #[test]
    fn a_lone_ctrl_c_stops_also_as_windows_says_it() {
        assert!(stops(b"\x03"));
        // Ctrl down, C down, both up again.
        assert!(stops(b"\x1b[17;29;0;1;8;1_\x1b[67;46;3;1;8;1_\x1b[67;46;3;0;8;1_"));
        assert!(stops(b"\x1b[67;46;3;1;8;1_"));
        // Its release alone, a letter with it, and text that only looks like one.
        assert!(!stops(b"\x1b[67;46;3;0;8;1_"));
        assert!(!stops(b"\x1b[67;46;3;1;8;1_\x1b[65;30;97;1;0;1_"));
        assert!(!stops(b"\x1b[67;46;99;1;0;1_"));
        assert!(!stops(b"a\x1b[67;46;3;1;8;1_"));
        assert!(!stops(b"\x1b[67;46;3;1;8;1_a"));
    }
}
