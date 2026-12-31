// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The messages on a holder's socket.
//!
//! **The promise.** A holder can never be updated while it runs, so every later `kr` has to work
//! with it. This protocol only ever gets additions. A reader skips a kind that it doesn't know,
//! ignores fields that it doesn't know, and accepts a binary body that is longer than it expects. A
//! request that the holder doesn't know gets the answer "unsupported". `tests/golden.rs` keeps the
//! bytes of the first release readable.
//!
//! A frame is one byte of kind, a big-endian `u32` length and that many bytes of body. What is typed
//! and what comes out are raw bytes. Everything else is JSON. The body of a [`REQUEST`] or a
//! [`REPLY`] is a big-endian `u32` length, a JSON head of that length, and raw bytes.

use kr_wire::TermSize;
use serde::{Deserialize, Serialize};
use std::io::{self, Read};

/// No frame is bigger than this: the whole stash and a little more.
pub const MAX: usize = 17 * 1024 * 1024;

/// From a client, first: [`Hello`].
pub const HELLO: u8 = 1;
/// From a client: [`Request`] with its blob. One [`REPLY`] with the same id answers it.
pub const REQUEST: u8 = 2;
/// From a client: `u64` instance, `u64` number, typed bytes. Number 0 is typed every time it comes
/// and doesn't count as somebody typing: the replies of a terminal, or `kr` itself.
pub const INPUT: u8 = 3;
/// From a client: `u16` columns, rows, pixels across, pixels down that fit its screen.
pub const FITS: u8 = 4;
/// From a window: one byte, 1 if its terminal is dark and 0 if it is light. A holder from before
/// this passes it over.
pub const GROUND: u8 = 5;

/// From the holder, the answer to `HELLO`: [`Welcome`].
pub const WELCOME: u8 = 65;
/// From the holder: [`Reply`] with its blob.
pub const REPLY: u8 = 66;
/// From the holder: `u64` offset of the first byte, output.
pub const OUTPUT: u8 = 67;
/// From the holder: `u16` columns, rows. The terminal has this size from here on.
pub const SIZE: u8 = 68;
/// From the holder: `u64`, the first offset that is left. What came before it is gone.
pub const GAP: u8 = 69;
/// From the holder, to who is attached: `u64`, all input of this screen up to this number has been
/// typed.
pub const TYPED: u8 = 70;
/// From the holder: [`Desk`].
pub const DESK: u8 = 71;
/// From the holder: [`Ended`]. Nothing follows.
pub const ENDED: u8 = 72;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Hello {
    /// The same after a reconnect, so that input which was sent twice is typed once.
    pub client: String,
    /// A window at the desk.
    pub window: bool,
    /// The version of `kr` on this side.
    pub version: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Welcome {
    /// Random for every holder. Input names it, so nothing that was meant for an old terminal is
    /// ever typed into a new one.
    pub instance: u64,
    pub version: String,
    pub session: String,
}

/// `op` is "attach", "info", "stash", "stashed", "close", "type", "type_unshown", "type_if", "stop"
/// or "forget". Later versions add more.
///
/// `stop` does what Ctrl-C does to a `type` and a `type_if`, without a key: one that waits isn't
/// typed any more, and what the program hasn't read of the one that is being typed is taken back.
/// For a program that another key stops.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Request {
    pub id: u64,
    pub op: String,
    /// `attach`: from this offset. Without it and without `new`, from as far back as there is.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<u64>,
    /// `attach`: only what comes from now on.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub new: bool,
    /// `stash` and `stashed`: which blob. `forget`: the phone.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub name: String,
    /// `type`: the blob is typed for this process and no other. The reply comes once it has read
    /// all of it, or says "gone": then what it didn't read is thrown away, so that a shell behind
    /// it never runs it.
    ///
    /// `type_unshown`: the same, only while the terminal doesn't show what is typed, as for a
    /// password. Once it shows it again nothing more is typed, and the reply says "gone". It is an
    /// operation of its own so that a holder from before it types nothing: it says "unsupported".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub program: Option<u32>,
    /// `type` and `type_if`: only for a program that reads now. The blob goes in line by line, and a
    /// line of which it has read nothing for this many milliseconds is taken back. The reply to a
    /// `type` says "gone" if it has read nothing at all and "part" if it has read some. A holder
    /// from before this gives it as long as any other.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub within: Option<u64>,
    /// `type`: only while the terminal keeps typing until a line ends, as it does for what a shell
    /// runs by itself, but not at its prompt. The reply says "gone" there.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub lines: bool,
    /// `type` and `type_unshown`: only while [`Desk::stops`] is still this. The reply says "gone" if
    /// Ctrl-C got here first. A holder from before this types it behind that.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stops: Option<u64>,
    /// `type_if`: an [`If`], which says when the blob is typed. JSON here, because the reply is
    /// "unsupported" if there is a condition in it that this holder doesn't know: leaving it out
    /// would type what must not be typed.
    #[serde(rename = "if", skip_serializing_if = "Option::is_none")]
    pub only_if: Option<serde_json::Value>,
    /// `type_if`: how many milliseconds all of it may take from now on, 30,000 at most. Without it
    /// 5,000.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<u64>,
}

/// What has to hold when the blob of a `type_if` goes in. All of it is looked at right before the
/// first byte is written: whatever somebody types from then on comes behind the whole blob. What is
/// left out doesn't matter.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct If {
    /// This program is what reads the terminal. Then the blob is for it alone, as with `type`: the
    /// reply comes once it has read all of it, and what it hasn't read when it ends, when somebody
    /// presses Ctrl-C or when the time is over is taken back. Without a program the reply comes once
    /// all is written, and it stays there for whatever reads.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub program: Option<Program>,
    /// Nothing was printed at this offset or after it. Windows doesn't tell what is printed and still
    /// on its way.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub printed: Option<u64>,
    /// [`Desk::keys`] is still this.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keys: Option<u64>,
    /// [`Desk::stops`] is still this.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stops: Option<u64>,
    /// Windows doesn't say, so there it never holds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reads: Option<Reads>,
}

/// A process that can't be taken for a later one with its number.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Program {
    pub pid: u32,
    /// As [`crate::started`] gives it: when it started, in a unit of the system's own. Linux: clock
    /// ticks since the computer started. macOS: microseconds since 1970. Windows: 100 nanoseconds
    /// since 1601.
    pub started: u64,
}

/// How the terminal is set to read.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Reads {
    /// It keeps what is typed until a line ends, and shows it.
    Lines,
    /// It hands over each key.
    Keys,
    /// It doesn't show what is typed, as for a password. A program that takes keys and draws them
    /// itself looks the same.
    Unshown,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Reply {
    pub id: u64,
    /// Why it wasn't done: "unsupported", "full", "gone", "part", and for `type_if` "refused":
    /// nothing went in. There "part" says that the rest after `read` was taken back or not typed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// `type_if`: what didn't hold: "program", "printed", "keys", "stops" or "reads". Or "half":
    /// somebody has typed half a line, and these words would become the rest of it. Or "late": it
    /// took longer than it may.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failed: Option<String>,
    /// `type_if` with "part": how many bytes the program had read, which may be none. What it read
    /// while the rest was taken back is not counted. Nothing if nobody can tell: on Windows, except
    /// that it was none, and where a key among them edits the line that the terminal keeps. With
    /// "gone": zero where nothing went in, which an earlier version doesn't say.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub read: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub info: Option<Info>,
    /// `attach`: the bytes that the holder has now.
    pub first: u64,
    pub next: u64,
    /// `attach`: no window has attached before, so nothing in the output has been answered yet.
    pub fresh: bool,
    /// `stashed`: there is such a blob.
    pub found: bool,
}

/// Who is at the desk.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Desk {
    /// A window shows this session now.
    pub window: bool,
    /// When somebody last typed in that window, in milliseconds since 1970.
    pub typed: u64,
    /// A window has shown this session, now or before. `window` is also true for the moment that
    /// one is on its way, and one whose shell has stopped waiting never comes. A holder that was
    /// started by an earlier version doesn't say.
    pub opened: Option<bool>,
    /// How often somebody has typed, in that window or in a phone's Terminal. A holder that doesn't
    /// know `type_if` says zero here and below.
    pub keys: u64,
    /// How often Ctrl-C or its like was typed alone, by anybody or by `kr` for whatever reads, but
    /// not one in a `type` or a `type_if`. It is counted before the terminal gets it. A `stop` counts
    /// too.
    pub stops: u64,
    /// The terminal of the window that answers what programs ask is dark. Nothing if that window
    /// doesn't know, if there is none, or from an earlier holder.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dark: Option<bool>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Info {
    /// The version of `kr` that holds this session.
    pub version: String,
    pub session: String,
    pub holder: u32,
    pub shell: u32,
    /// The program that was started as its shell, which may have turned into another one since.
    /// Empty from an earlier version.
    pub started_as: String,
    /// The process group in front of the terminal. Zero if the system doesn't say.
    pub front: u32,
    /// Milliseconds since 1970.
    pub started: u64,
    pub size: TermSize,
    /// The bytes that the holder still has.
    pub first: u64,
    pub next: u64,
    pub desk: Desk,
    /// Started for somebody at the desk, not from a phone.
    pub from_window: bool,
    /// Only for a session whose window `kr` opened itself.
    pub own_window: bool,
    /// No other process has this terminal, background and disowned jobs included.
    pub alone: bool,
    /// The name of the terminal, such as "/dev/ttys004".
    pub tty: String,
}

/// How the shell ended.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Ended {
    pub exit: Option<i32>,
    pub signal: Option<i32>,
    /// Somebody had typed something into it.
    pub typed: bool,
    /// How long the session lived, in milliseconds.
    pub age: u64,
    /// Somebody asked to close the session before the shell ended.
    pub closed: bool,
}

impl Ended {
    pub fn failed(&self) -> bool {
        self.signal.is_some() || self.exit.is_some_and(|code| code != 0)
    }
}

/// Where the output starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum From {
    /// As far back as the holder has it.
    Start,
    /// This byte, if the holder still has it. Otherwise the first one that it has.
    Offset(u64),
    /// Only what comes from now on.
    Now,
}

/// What a client reads.
#[derive(Debug)]
pub enum Msg {
    Welcome(Welcome),
    Reply(Box<Reply>, Vec<u8>),
    Output {
        offset: u64,
        bytes: Vec<u8>,
    },
    Size(TermSize),
    Gap(u64),
    Typed(u64),
    Desk(Desk),
    Ended(Ended),
    /// A kind from a later version, or one that this version can't read.
    Unknown,
}

impl Msg {
    pub fn decode(kind: u8, mut body: Vec<u8>) -> Msg {
        let msg = match kind {
            WELCOME => serde_json::from_slice(&body).ok().map(Msg::Welcome),
            REPLY => split(&body).and_then(|(head, blob)| {
                let reply = serde_json::from_slice(head).ok()?;
                Some(Msg::Reply(reply, blob.to_vec()))
            }),
            OUTPUT => number(&body).map(|offset| Msg::Output { offset, bytes: body.split_off(8) }),
            SIZE => parse_size(&body).map(Msg::Size),
            GAP => number(&body).map(Msg::Gap),
            TYPED => number(&body).map(Msg::Typed),
            DESK => serde_json::from_slice(&body).ok().map(Msg::Desk),
            // Whatever else it says, the session is over.
            ENDED => Some(Msg::Ended(serde_json::from_slice(&body).unwrap_or_default())),
            _ => None,
        };
        msg.unwrap_or(Msg::Unknown)
    }
}

impl Request {
    pub fn attach(id: u64, from: From) -> Request {
        let (offset, new) = match from {
            From::Start => (None, false),
            From::Offset(offset) => (Some(offset), false),
            From::Now => (None, true),
        };
        Request { id, op: "attach".into(), from: offset, new, ..Request::default() }
    }

    pub fn op(id: u64, op: &str) -> Request {
        Request { id, op: op.into(), ..Request::default() }
    }

    pub fn type_if(only_if: &If) -> Request {
        // This type always serializes.
        let only_if = serde_json::to_value(only_if).ok();
        Request { op: "type_if".into(), only_if, ..Request::default() }
    }

    pub fn named(id: u64, op: &str, name: &str) -> Request {
        Request { id, op: op.into(), name: name.into(), ..Request::default() }
    }
}

/// The next frame, or nothing when the other side closed the connection between two frames.
pub fn read(from: &mut impl Read) -> io::Result<Option<(u8, Vec<u8>)>> {
    let mut head = [0u8; 5];
    let mut got = 0;
    while got < head.len() {
        match from.read(&mut head[got..]) {
            Ok(0) if got == 0 => return Ok(None),
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(n) => got += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    let len = length(&head)?;
    let mut body = vec![0; len];
    from.read_exact(&mut body)?;
    Ok(Some((head[0], body)))
}

/// The length in a frame's first five bytes.
pub fn length(head: &[u8; 5]) -> io::Result<usize> {
    let len = u32::from_be_bytes([head[1], head[2], head[3], head[4]]) as usize;
    if len > MAX {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "a frame is too big"));
    }
    Ok(len)
}

fn start(kind: u8, len: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(5 + len);
    out.push(kind);
    out.extend((len as u32).to_be_bytes());
    out
}

pub fn frame(kind: u8, parts: &[&[u8]]) -> Vec<u8> {
    let mut out = start(kind, parts.iter().map(|part| part.len()).sum());
    for part in parts {
        out.extend_from_slice(part);
    }
    out
}

pub fn json(kind: u8, value: &impl Serialize) -> Vec<u8> {
    // These types always serialize.
    let body = serde_json::to_vec(value).unwrap_or_default();
    frame(kind, &[&body])
}

/// A `REQUEST` or a `REPLY`.
pub fn with_blob(kind: u8, head: &impl Serialize, blob: &[u8]) -> Vec<u8> {
    let head = serde_json::to_vec(head).unwrap_or_default();
    frame(kind, &[&(head.len() as u32).to_be_bytes(), &head, blob])
}

/// The JSON head and the blob of a `REQUEST` or a `REPLY`.
pub fn split(body: &[u8]) -> Option<(&[u8], &[u8])> {
    let len = u32::from_be_bytes(body.get(..4)?.try_into().ok()?) as usize;
    body.get(4..)?.split_at_checked(len)
}

pub fn input(instance: u64, number: u64, bytes: &[u8]) -> Vec<u8> {
    frame(INPUT, &[&instance.to_be_bytes(), &number.to_be_bytes(), bytes])
}

/// Instance, number and bytes of an `INPUT`.
pub fn parse_input(body: &[u8]) -> Option<(u64, u64, &[u8])> {
    Some((number(body)?, number(body.get(8..)?)?, body.get(16..)?))
}

/// The `u64` at the start of a body: `GAP`, `TYPED` and the offset of `OUTPUT`.
pub fn number(body: &[u8]) -> Option<u64> {
    Some(u64::from_be_bytes(body.get(..8)?.try_into().ok()?))
}

pub fn fits(size: TermSize, pixels: (u16, u16)) -> Vec<u8> {
    let parts = [size.cols, size.rows, pixels.0, pixels.1].map(u16::to_be_bytes);
    frame(FITS, &[parts.as_flattened()])
}

/// Size and pixels of a `FITS`. Pixels may be missing.
pub fn parse_fits(body: &[u8]) -> Option<(TermSize, (u16, u16))> {
    let at = |i: usize| Some(u16::from_be_bytes(body.get(i..i + 2)?.try_into().ok()?));
    let size = TermSize { cols: at(0)?, rows: at(2)? };
    Some((size, (at(4).unwrap_or(0), at(6).unwrap_or(0))))
}

pub fn ground(dark: bool) -> Vec<u8> {
    frame(GROUND, &[&[u8::from(dark)]])
}

/// What a `GROUND` says.
pub fn parse_ground(body: &[u8]) -> Option<bool> {
    body.first().map(|dark| *dark != 0)
}

pub fn size(size: TermSize) -> Vec<u8> {
    frame(SIZE, &[&size.cols.to_be_bytes(), &size.rows.to_be_bytes()])
}

pub fn parse_size(body: &[u8]) -> Option<TermSize> {
    parse_fits(body).map(|(size, _)| size)
}
