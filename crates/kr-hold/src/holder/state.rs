// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What a holder knows. One lock, held for moments only: never while anything is read or written.

use super::{now, stops};
use crate::proto::{self, Desk, Ended, If};
use crate::ring::{self, Ring};
use kr_wire::TermSize;
use std::collections::{BTreeMap, VecDeque};
use std::ops::Range;
use std::time::{Duration, Instant};

/// How many screens' last input numbers are kept.
const SCREENS: usize = 64;
/// All blobs of the stash together.
const STASH: usize = 16 * 1024 * 1024;
/// How much input waits for a program that doesn't read before a connection isn't read any more.
pub const QUEUE: usize = 1024 * 1024;
/// How far a window at the desk may be behind before the program waits for it.
const LAG: u64 = 1024 * 1024;
/// A window that has taken nothing for this long is not waited for.
const STALL: Duration = Duration::from_secs(2);

/// Whom typing at the desk is for: whatever reads.
pub const ANYBODY: u32 = 0;

pub struct State {
    pub ring: Ring,
    pub size: TermSize,
    /// The screen whose size the terminal follows: the one that typed last. None once another has
    /// taken the size while nobody else looked.
    owner: String,
    pub conns: BTreeMap<u64, Conn>,
    next_conn: u64,
    /// The one that typed last is at the back.
    screens: VecDeque<Screen>,
    pub input: VecDeque<Input>,
    pub input_bytes: usize,
    /// Who typed what is being written into the terminal now.
    pub writing: String,
    /// Nothing that somebody else typed waited in the terminal when the phone that writes now
    /// began.
    pub alone: bool,
    /// What was written into the terminal last ended a line.
    pub ended_line: bool,
    /// It is half a line, which the terminal keeps for whatever comes to read whole ones: the
    /// program it was typed for, or `ANYBODY`.
    pub half: Option<u32>,
    /// The terminal is being emptied, and nothing is written into it meanwhile.
    pub flushing: bool,
    stash: BTreeMap<String, Vec<u8>>,
    desk_typed: u64,
    /// How often somebody has typed, and how often Ctrl-C or its like was typed.
    pub keys: u64,
    pub stops: u64,
    /// A window has attached at some time.
    pub window_seen: bool,
    /// The window that starts this session has had no time to attach yet.
    window_due: Option<Instant>,
    /// Somebody typed something that counts.
    pub typed_any: bool,
    pub closing: bool,
    /// The hang-up of a close has been started.
    pub hung: bool,
    /// The shell has ended. What it left is still being read.
    pub shell_gone: bool,
    /// The thread that closes the session.
    pub hanging: Option<std::thread::JoinHandle<()>>,
    pub ended: Option<Ended>,
}

/// One connection to the socket.
#[derive(Default)]
pub struct Conn {
    pub client: String,
    pub window: bool,
    /// The size that fits this screen, and its pixels.
    pub fits: Option<(TermSize, (u16, u16))>,
    /// This window's terminal is dark, or light.
    pub dark: Option<bool>,
    /// Answers and notices. They go out before more output.
    pub out: Vec<u8>,
    /// Attached: the next byte of output to send.
    pub at: Option<u64>,
    pub size_sent: Option<TermSize>,
    pub desk_sent: Option<Desk>,
    pub ended_sent: bool,
    /// All of it is written, up to how the shell ended.
    pub told: bool,
    /// Since when what was last given to it has been on its way.
    pub writing: Option<Instant>,
    /// Nothing that it types is taken any more.
    pub removed: bool,
}

impl Conn {
    /// How long it may still take before it has taken nothing for too long.
    pub fn patience(&self) -> Option<Duration> {
        let taken = self.writing.map_or(Duration::ZERO, |since| since.elapsed());
        STALL.checked_sub(taken).filter(|left| !left.is_zero())
    }
}

/// The phone behind a screen, which is named "<phone>/<screen>".
pub fn phone_of(screen: &str) -> &str {
    screen.split_once('/').map_or(screen, |(phone, _)| phone)
}

struct Screen {
    id: String,
    accepted: u64,
    typed: u64,
}

pub struct Input {
    pub client: String,
    pub number: u64,
    pub bytes: Vec<u8>,
    /// Set for what only one program may get.
    pub only: Option<Only>,
}

/// The program that has to read it, and the question that asked for it.
pub struct Only {
    /// `ANYBODY` only with `when`.
    pub program: u32,
    /// Only while the terminal doesn't show what is typed.
    pub unshown: bool,
    /// How long all of it may lie there unread.
    pub within: Option<Duration>,
    /// Only while the terminal keeps typing until a line ends.
    pub lines: bool,
    /// What `type_if` asks for.
    pub when: Option<When>,
    /// How often Ctrl-C or its like had been typed when this came.
    pub stops: u64,
    pub conn: u64,
    pub id: u64,
}

pub struct When {
    pub only_if: If,
    pub until: Instant,
}

/// The terminal has to take another size.
pub struct Resize {
    pub size: TermSize,
    pub pixels: (u16, u16),
}

impl State {
    /// `window_due`: a window starts the session and attaches until then.
    pub fn new(size: TermSize, window_due: Option<Instant>) -> State {
        State {
            ring: Ring::new(size, ring::KEEP),
            size,
            owner: String::new(),
            conns: BTreeMap::new(),
            next_conn: 0,
            screens: VecDeque::new(),
            input: VecDeque::new(),
            input_bytes: 0,
            writing: String::new(),
            alone: false,
            ended_line: true,
            half: None,
            flushing: false,
            stash: BTreeMap::new(),
            desk_typed: 0,
            keys: 0,
            stops: 0,
            window_seen: false,
            window_due,
            typed_any: false,
            closing: false,
            hung: false,
            shell_gone: false,
            hanging: None,
            ended: None,
        }
    }

    pub fn join(&mut self) -> u64 {
        self.next_conn += 1;
        self.conns.insert(self.next_conn, Conn::default());
        self.next_conn
    }

    /// A terminal holds a program back that prints faster than it draws, and so does a window at
    /// the desk, so that it shows every line. How long to wait at most before more output is taken
    /// from it. A phone is never waited for.
    pub fn held_back(&self) -> Option<Duration> {
        // What a shell that is gone left behind fits in the ring, and a session that is closed is
        // in a hurry.
        if self.closing || self.shell_gone {
            return None;
        }
        let end = self.ring.next();
        let behind =
            |conn: &&Conn| conn.window && conn.at.is_some_and(|at| end.saturating_sub(at) > LAG);
        self.conns.values().filter(behind).filter_map(Conn::patience).max()
    }

    pub fn desk(&self) -> Desk {
        let shown = self.conns.values().any(|conn| conn.window && conn.at.is_some());
        // While the window that starts the session is on its way, the main process mustn't answer
        // what the shell asks the terminal.
        let window = shown || self.window_is_due();
        let (typed, opened) = (self.desk_typed, Some(self.window_seen));
        let dark = self.answering().and_then(|(_, window)| window.dark);
        Desk { window, typed, opened, keys: self.keys, stops: self.stops, dark }
    }

    fn window_is_due(&self) -> bool {
        !self.window_seen && self.window_due.is_some_and(|until| Instant::now() < until)
    }

    /// Takes input from a connection. A new size if the terminal has to change for it.
    pub fn input(
        &mut self,
        conn: u64,
        number: u64,
        mut bytes: &[u8],
        settling: bool,
    ) -> Option<Resize> {
        let who = self.conns.get_mut(&conn).filter(|who| !who.removed)?;
        let (client, window, fits) = (who.client.clone(), who.window, who.fits);
        // Number 0 from a window is what its terminal said by itself. So is the place of the cursor
        // while the terminal takes a new size and asks for that, whatever number it has.
        let place = || settling && cursor_place(bytes) == Some(0..bytes.len());
        let said = window && (number == 0 || place());
        if said && !self.answers(conn) {
            if number == 0 {
                return None;
            }
            bytes = &[];
        }
        let mut resize = None;
        if number != 0 {
            let screen = self.screen(&client);
            if number <= screen.accepted {
                // It was sent again. Say once more that it is typed.
                let typed = screen.typed;
                if number <= typed {
                    self.tell(conn, proto::frame(proto::TYPED, &[&typed.to_be_bytes()]));
                }
                return None;
            }
            screen.accepted = number;
            if !said {
                self.typed_any = true;
                self.keys += 1;
                if window {
                    self.desk_typed = now();
                }
                if let Some(fits) = fits {
                    self.owner.clone_from(&client);
                    resize = self.resize(fits);
                }
            }
        }
        self.stops += u64::from(stops(bytes));
        self.input_bytes += bytes.len();
        self.input.push_back(Input { client, number, bytes: bytes.to_vec(), only: None });
        resize
    }

    /// The input that goes in next. While the terminal takes a new size, that is only what says
    /// where the cursor is: the new size may be waiting for just that.
    pub fn next(&mut self, settling: bool) -> Option<Input> {
        if !settling {
            return self.input.pop_front();
        }
        // Also out of what was typed at the desk: `ESC [1;2R` and the like are F3 with Shift and
        // friends too. The rest stays in its place, with its number.
        let desk = |input: &&mut Input| input.only.is_none() && !input.client.contains('/');
        self.input.iter_mut().filter(desk).find_map(|input| {
            let place = cursor_place(&input.bytes)?;
            let bytes = input.bytes.drain(place).collect();
            Some(Input { client: input.client.clone(), number: 0, bytes, only: None })
        })
    }

    /// `half`: the terminal kept lines when these bytes went in, and they don't end one. Whom they
    /// were for.
    pub fn wrote(&mut self, bytes: &[u8], half: Option<u32>) {
        self.ended_line = matches!(bytes.last(), Some(b'\r' | b'\n'));
        // What two have a part in belongs to neither.
        let shared = self.half.is_some_and(|before| half != Some(before));
        self.half = half.map(|program| if shared { ANYBODY } else { program });
    }

    /// Whether what this connection types is still taken.
    pub fn takes(&self, conn: u64) -> bool {
        self.conns.get(&conn).is_some_and(|who| !who.removed)
    }

    /// Drops what the screens of this phone typed and no program has been given yet, and takes
    /// nothing more from their connections. True if the terminal itself is to be emptied too: the
    /// phone typed last, and nobody else's typing waited there when it began. The terminal can't
    /// tell one typist's bytes from another's.
    pub fn forget(&mut self, phone: &str) -> bool {
        // No name is no phone: the main process's own typing has none.
        if phone.is_empty() {
            return false;
        }
        for who in self.conns.values_mut().filter(|who| phone_of(&who.client) == phone) {
            who.removed = true;
        }
        let mut dropped = 0;
        self.input.retain(|input| {
            let keep = phone_of(&input.client) != phone;
            dropped += if keep { 0 } else { input.bytes.len() };
            keep
        });
        self.input_bytes -= dropped;
        let last = phone_of(&self.writing) == phone;
        if last {
            self.writing.clear();
        }
        last && self.alone
    }

    /// Takes input for one program, in line with all other input.
    pub fn input_for(&mut self, only: Only, bytes: &[u8]) {
        self.input_bytes += bytes.len();
        let (client, number, bytes) = (String::new(), 0, bytes.to_vec());
        self.input.push_back(Input { client, number, bytes, only: Some(only) });
    }

    /// Every window at the desk shows what programs ask the terminal, and only one terminal may
    /// answer: a second answer would arrive as typing. The one that typed last, or else the oldest.
    fn answers(&self, conn: u64) -> bool {
        self.answering().is_none_or(|(id, _)| id == conn)
    }

    fn answering(&self) -> Option<(u64, &Conn)> {
        let windows = self.conns.iter().filter(|(_, c)| c.window && c.at.is_some());
        let typing = windows.clone().find(|(_, c)| c.client == self.owner);
        typing.or_else(|| windows.clone().next()).map(|(&id, conn)| (id, conn))
    }

    fn screen(&mut self, id: &str) -> &mut Screen {
        let screen = match self.screens.iter().position(|screen| screen.id == id) {
            Some(at) => self.screens.remove(at),
            None => None,
        };
        let screen = screen.unwrap_or_else(|| Screen { id: id.to_owned(), accepted: 0, typed: 0 });
        self.screens.push_back(screen);
        if self.screens.len() > SCREENS {
            self.screens.pop_front();
        }
        let last = self.screens.len() - 1;
        &mut self.screens[last]
    }

    /// One input has been written to the terminal.
    pub fn typed(&mut self, client: &str, number: u64, len: usize) {
        self.input_bytes -= len;
        if number == 0 {
            return;
        }
        if let Some(screen) = self.screens.iter_mut().find(|screen| screen.id == client) {
            screen.typed = screen.typed.max(number);
        }
        let frame = proto::frame(proto::TYPED, &[&number.to_be_bytes()]);
        // Who hasn't attached only asks questions and reads nothing until it asks the next one.
        for conn in self.conns.values_mut().filter(|c| c.client == client && c.at.is_some()) {
            conn.out.extend_from_slice(&frame);
        }
    }

    /// The connection says what fits its screen.
    pub fn fits(&mut self, conn: u64, size: TermSize, pixels: (u16, u16)) -> Option<Resize> {
        let who = self.conns.get_mut(&conn)?;
        if size.cols == 0 || size.rows == 0 {
            return None;
        }
        who.fits = Some((size, pixels));
        let client = who.client.clone();
        // The window that starts a session is the first screen that the terminal follows.
        let starts = who.window && self.window_is_due();
        if starts && self.owner.is_empty() {
            self.owner.clone_from(&client);
        }
        // Without typing only the screen that the terminal already follows changes it, or one that
        // is the only one to look: nobody else would see the session change.
        if client != self.owner {
            if !self.only_screen(conn) {
                return None;
            }
            // The one that typed last is gone. If it comes back, as a phone does by itself, it
            // takes the size again when it types.
            self.owner.clear();
        }
        self.resize((size, pixels))
    }

    /// Whether neither a window at the desk nor a phone shows the session, apart from this one.
    fn only_screen(&self, conn: u64) -> bool {
        let Some(who) = self.conns.get(&conn) else { return false };
        // Somebody who says what fits and is no window is a phone, and attaches right after.
        let elsewhere = |other: &Conn| {
            other.at.is_some()
                && (other.window || other.fits.is_some())
                && phone_of(&other.client) != phone_of(&who.client)
        };
        !self.window_is_due() && !self.conns.values().any(elsewhere)
    }

    fn resize(&mut self, (size, pixels): (TermSize, (u16, u16))) -> Option<Resize> {
        if size == self.size {
            return None;
        }
        self.size = size;
        self.ring.resize(size);
        Some(Resize { size, pixels })
    }

    pub fn tell(&mut self, conn: u64, frame: Vec<u8>) {
        if let Some(conn) = self.conns.get_mut(&conn) {
            conn.out.extend(frame);
        }
    }

    /// False if the blobs would be too big together.
    pub fn stash(&mut self, name: &str, blob: &[u8]) -> bool {
        let others: usize =
            self.stash.iter().filter(|(n, _)| *n != name).map(|(_, b)| b.len()).sum();
        if others + blob.len() > STASH || (self.stash.len() >= 64 && !self.stash.contains_key(name))
        {
            return false;
        }
        self.stash.insert(name.to_owned(), blob.to_vec());
        true
    }

    pub fn stashed(&self, name: &str) -> Option<&Vec<u8>> {
        self.stash.get(name)
    }
}

impl State {
    /// Appends what goes to a connection next. Nothing if the connection is gone, otherwise whether
    /// that was the last it gets.
    pub fn collect(&mut self, conn: u64, out: &mut Vec<u8>) -> Option<bool> {
        let desk = self.desk();
        let State { ring, conns, ended, .. } = self;
        let conn = conns.get_mut(&conn)?;
        out.append(&mut conn.out);
        let Some(mut at) = conn.at else { return Some(false) };
        if at < ring.first() {
            at = ring.first();
            out.extend(proto::frame(proto::GAP, &[&at.to_be_bytes()]));
        }
        let size = ring.size_at(at);
        if conn.size_sent != Some(size) {
            conn.size_sent = Some(size);
            out.extend(proto::size(size));
        }
        if conn.desk_sent != Some(desk) {
            conn.desk_sent = Some(desk);
            out.extend(proto::json(proto::DESK, &desk));
        }
        if at < ring.next() {
            let (a, b) = ring.read(at, CHUNK);
            out.extend(proto::frame(proto::OUTPUT, &[&at.to_be_bytes(), a, b]));
            at += (a.len() + b.len()) as u64;
        }
        conn.at = Some(at);
        if let Some(ended) = ended
            && at == ring.next()
            && !conn.ended_sent
        {
            // A change of size after the last byte of output has no other chance to be said.
            let size = ring.size_at(at);
            if conn.size_sent != Some(size) {
                conn.size_sent = Some(size);
                out.extend(proto::size(size));
            }
            conn.ended_sent = true;
            out.extend(proto::json(proto::ENDED, ended));
        }
        Some(conn.ended_sent)
    }
}

/// How much output one frame carries at most.
const CHUNK: usize = 64 * 1024;

/// Which of these bytes say where the cursor is: `ESC [ row ; column R`.
fn cursor_place(bytes: &[u8]) -> Option<Range<usize>> {
    (0..bytes.len()).find_map(|at| {
        let numbers = bytes[at..].strip_prefix(b"\x1b[")?;
        let len = numbers.iter().position(|&byte| !byte.is_ascii_digit() && byte != b';')?;
        let empty = numbers[..len].split(|&byte| byte == b';').map(<[u8]>::is_empty);
        let place = numbers[len] == b'R' && empty.eq([false, false]);
        place.then_some(at..at + b"\x1b[R".len() + len)
    })
}

#[cfg(test)]
mod tests {
    use super::{Conn, Input, State};
    use kr_wire::TermSize;

    #[test]
    fn keys_wait_for_a_new_size_and_where_the_cursor_is_does_not() {
        let mut state = State::new(TermSize { cols: 80, rows: 24 }, None);
        for (number, bytes) in [
            (1, "e"),
            (0, "\x03"),
            (0, "\x1b[1;9R"),
            (0, "\r"),
            // This one has a number, because it is F3 with Shift and Alt too.
            (2, "\x1b[1;4R"),
            (3, "c\x1b[1;7Rd"),
            (0, "\x1b[?61c\x1b[24;80R"),
            (0, "\x1b[A"),
        ] {
            let bytes = bytes.into();
            state.input.push_back(Input { client: String::new(), number, bytes, only: None });
        }
        let mut all = |settling| -> Vec<(u64, String)> {
            let next = std::iter::from_fn(|| state.next(settling));
            next.map(|input| (input.number, String::from_utf8(input.bytes).unwrap())).collect()
        };
        let places = ["\x1b[1;9R", "\x1b[1;4R", "\x1b[1;7R", "\x1b[24;80R"];
        assert_eq!(all(true), places.map(|place| (0, place.to_owned())));
        let keys = [(1, "e"), (0, "\x03"), (0, ""), (0, "\r"), (2, ""), (3, "cd")];
        let keys = keys.into_iter().chain([(0, "\x1b[?61c"), (0, "\x1b[A")]);
        assert!(all(false).into_iter().eq(keys.map(|(number, key)| (number, key.to_owned()))));
    }

    #[test]
    fn where_the_cursor_is_does_not_take_the_size_from_a_phone() {
        let size = |cols| TermSize { cols, rows: 30 };
        let mut state = State::new(size(120), None);
        for (id, client, cols) in [(1, "first", 120), (2, "second", 110), (3, "phone/screen", 60)] {
            let window = !client.contains('/');
            let (client, fits) = (client.to_owned(), Some((size(cols), (0, 0))));
            state.conns.insert(id, Conn { client, window, fits, at: Some(0), ..Conn::default() });
        }
        let place = b"\x1b[1;4R";
        assert!(state.input(3, 1, b"x", false).is_some_and(|new| new.size == size(60)));
        // Only one window answers, and the number of the other one's answer is confirmed too.
        assert!(state.input(2, 1, place, true).is_none());
        assert!(state.input(1, 1, place, true).is_none());
        assert_eq!((state.owner.as_str(), state.keys), ("phone/screen", 1));
        assert_eq!(state.next(true).map(|input| input.bytes), Some(place.to_vec()));
        assert!(state.next(true).is_none());
        let left: Vec<_> = std::iter::from_fn(|| state.next(false)).collect();
        let left: Vec<_> = left.iter().map(|input| (input.number, &input.bytes[..])).collect();
        assert_eq!(left, [(1, &b"x"[..]), (1, b""), (1, b"")]);
        // From a phone, or while nothing is asked, it is F3 with Shift and Alt.
        assert!(state.input(3, 2, place, true).is_none());
        assert!(state.next(true).is_none());
        assert_eq!(state.next(false).map(|input| input.bytes), Some(place.to_vec()));
        assert!(state.input(1, 2, place, false).is_some_and(|new| new.size == size(120)));
    }

    #[test]
    fn whatever_else_a_terminal_says_waits_whole() {
        let kinds = [
            ("a mode", "\x1b[?2026;2$y"),
            ("what it is", "\x1b[?61;6;7;22c"),
            ("which version", "\x1b[>0;10;1c"),
            ("the text's colour", "\x1b]10;rgb:ffff/ffff/ffff\x1b\\"),
            ("the ground's colour", "\x1b]11;rgb:0/0/0\x07"),
            ("how it writes keys", "\x1b[?1u"),
            ("focus came", "\x1b[I"),
            ("focus went", "\x1b[O"),
            ("the mouse", "\x1b[<0;4;1M"),
            ("the place, asked in another way", "\x1b[?1;4R"),
            ("a paste", "\x1b[200~1;4R\x1b[201~"),
            ("F3", "\x1bOR"),
        ];
        for (kind, said) in kinds {
            for (number, place) in [(0, ""), (7, ""), (0, "\x1b[1;4R"), (7, "\x1b[1;4R")] {
                let mut state = State::new(TermSize { cols: 80, rows: 24 }, None);
                let bytes = format!("{said}{place}").into_bytes();
                state.input.push_back(Input { client: String::new(), number, bytes, only: None });
                let first = state.next(true).map(|input| input.bytes).unwrap_or_default();
                assert_eq!(first, place.as_bytes(), "{kind}");
                assert!(state.next(true).is_none(), "{kind}");
                let rest = state.next(false).unwrap();
                assert_eq!((rest.number, rest.bytes), (number, said.into()), "{kind}");
            }
        }
    }

    #[test]
    fn only_a_place_of_the_cursor_is_one() {
        for (yes, place) in [
            ("\x1b[1;1R", 0..6),
            ("\x1b[I\x1b[24;80R", 3..11),
            ("\x1b[24;80Rab", 0..8),
            ("\x1b[A\x1b\x1b[2;3R", 4..10),
        ] {
            assert_eq!(super::cursor_place(yes.as_bytes()), Some(place), "{yes:?}");
        }
        for no in ["", "R", "[1;1R", "\x1b[R", "\x1b[1;R", "\x1b[1;1", "\x1b[1;1;1R", "\x1b[1;1HR"]
        {
            assert_eq!(super::cursor_place(no.as_bytes()), None, "{no:?}");
        }
    }
}
