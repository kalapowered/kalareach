// SPDX-License-Identifier: Apache-2.0

//! The raw part of a terminal stream: `u8` kind, `u32` length, that many bytes. Numbers are
//! big-endian. Readers skip kinds they don't know.

use crate::TermSize;

/// From the app: `u64` number, then the bytes that were typed. Numbers start at 1 for a new
/// `screen` and go up by one. The machine ignores a number it has already typed.
pub const INPUT: u8 = 1;
/// From the app: `u16` columns, `u16` rows that would fit this screen. The terminal takes this size
/// with the next input from here.
pub const FITS: u8 = 2;
/// From the app: `u64` offset. It has drawn everything before it, from `OUTPUT` or `SNAPSHOT`. The
/// machine then knows how far behind the app is, and draws it a fresh screen instead of sending
/// all that happened. Send it after every few frames that were drawn.
pub const SEEN: u8 = 3;

/// From the machine: `u64` offset of the first byte, then output.
pub const OUTPUT: u8 = 11;
/// From the machine: forget what you have and draw this. `u64` offset where the output goes on, then
/// escape sequences that draw the scrollback and the screen.
pub const SNAPSHOT: u8 = 12;
/// From the machine: `u64`, all input up to this number has been typed.
pub const TYPED: u8 = 13;
/// From the machine: `u16` columns, `u16` rows. The terminal has this size from here on.
pub const SIZE: u8 = 14;
/// From the machine: the session has ended.
pub const ENDED: u8 = 15;

/// No terminal frame is bigger than this.
pub const MAX: usize = 4 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Term {
    Input {
        number: u64,
        bytes: Vec<u8>,
    },
    Fits(TermSize),
    Seen {
        offset: u64,
    },
    Output {
        offset: u64,
        bytes: Vec<u8>,
    },
    Snapshot {
        offset: u64,
        bytes: Vec<u8>,
    },
    Typed {
        number: u64,
    },
    Size(TermSize),
    Ended,
    /// A kind from a later version. Skip it.
    Unknown(u8),
}

impl Term {
    /// The whole frame, ready to send.
    pub fn encode(&self) -> Vec<u8> {
        let (kind, number, bytes): (u8, Option<u64>, &[u8]) = match self {
            Term::Input { number, bytes } => (INPUT, Some(*number), bytes),
            Term::Seen { offset } => (SEEN, Some(*offset), &[]),
            Term::Output { offset, bytes } => (OUTPUT, Some(*offset), bytes),
            Term::Snapshot { offset, bytes } => (SNAPSHOT, Some(*offset), bytes),
            Term::Typed { number } => (TYPED, Some(*number), &[]),
            Term::Fits(size) => return sized(FITS, *size),
            Term::Size(size) => return sized(SIZE, *size),
            Term::Ended => (ENDED, None, &[]),
            Term::Unknown(kind) => (*kind, None, &[]),
        };
        let len = number.map_or(0, |_| 8) + bytes.len();
        let mut out = Vec::with_capacity(5 + len);
        out.push(kind);
        out.extend((len as u32).to_be_bytes());
        if let Some(number) = number {
            out.extend(number.to_be_bytes());
        }
        out.extend(bytes);
        out
    }

    /// `kind` and the bytes after the length. Nothing if the bytes are too short for the kind.
    pub fn decode(kind: u8, body: &[u8]) -> Option<Term> {
        let number = || Some(u64::from_be_bytes(body.get(..8)?.try_into().ok()?));
        let size = || {
            Some(TermSize {
                cols: u16::from_be_bytes(body.get(..2)?.try_into().ok()?),
                rows: u16::from_be_bytes(body.get(2..4)?.try_into().ok()?),
            })
        };
        Some(match kind {
            INPUT => Term::Input { number: number()?, bytes: body[8..].to_vec() },
            OUTPUT => Term::Output { offset: number()?, bytes: body[8..].to_vec() },
            SNAPSHOT => Term::Snapshot { offset: number()?, bytes: body[8..].to_vec() },
            TYPED => Term::Typed { number: number()? },
            SEEN => Term::Seen { offset: number()? },
            FITS => Term::Fits(size()?),
            SIZE => Term::Size(size()?),
            ENDED => Term::Ended,
            other => Term::Unknown(other),
        })
    }
}

fn sized(kind: u8, size: TermSize) -> Vec<u8> {
    let mut out = vec![kind, 0, 0, 0, 4];
    out.extend(size.cols.to_be_bytes());
    out.extend(size.rows.to_be_bytes());
    out
}
