// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Finds the escape sequences in a stream of output, also when a read cuts one in two. The emulator
//! does the drawing; this finds what it doesn't keep (marks, titles, some modes) and knows where a
//! sequence ends, so that nothing is ever split.

/// A string that is longer than this is skipped. A file that a program shows (OSC 1337) is one.
const LONGEST: usize = 32 * 1024 * 1024;
/// A sequence that is longer than this can't be resumed from its start (see [`Scanner::pending`]).
const RESUMABLE: u64 = 64 * 1024;

/// What was found, with where it starts and where the next byte after it is.
#[derive(Debug)]
pub struct Found {
    pub from: u64,
    pub at: u64,
    pub what: Sequence,
}

#[derive(Debug)]
pub enum Sequence {
    /// `ESC ]` up to BEL or `ESC \`.
    Osc(Vec<u8>),
    /// `ESC _` up to `ESC \`.
    Apc(Vec<u8>),
    /// `ESC [` with its parameters and intermediates, and the last byte. Colours are left out.
    Csi {
        params: Vec<u8>,
        last: u8,
    },
    /// `ESC` and a last byte, after intermediates.
    Esc {
        inner: Vec<u8>,
        last: u8,
    },
    Bell,
    /// Shift out (`true`) or in.
    Shift(bool),
}

#[derive(Default)]
enum In {
    #[default]
    Text,
    Escape,
    Csi,
    String {
        kind: u8,
        /// An `ESC` was the last byte.
        closing: bool,
    },
}

#[derive(Default)]
pub struct Scanner {
    state: In,
    buffer: Vec<u8>,
    /// Where the current sequence starts.
    start: u64,
    /// Bytes seen so far of a character that a read cut in two, and how many are still missing.
    half: (u8, u8),
    consumed: u64,
}

impl Scanner {
    pub fn new(offset: u64) -> Scanner {
        Scanner { consumed: offset, ..Scanner::default() }
    }

    /// How many bytes it has seen, counted from the start of the output.
    pub fn consumed(&self) -> u64 {
        self.consumed
    }

    /// The first byte of what isn't complete yet. Reading again from here loses nothing.
    pub fn pending(&self) -> u64 {
        match self.state {
            In::Text => self.consumed - u64::from(self.half.0),
            _ if self.consumed - self.start > RESUMABLE => self.consumed,
            _ => self.start,
        }
    }

    pub fn scan(&mut self, bytes: &[u8], found: &mut Vec<Found>) {
        let base = self.consumed;
        let mut i = 0;
        while i < bytes.len() {
            if matches!(self.state, In::Text) {
                let text = &bytes[i..];
                let end = text
                    .iter()
                    .position(|&b| matches!(b, 0x1b | 0x07 | 0x0e | 0x0f))
                    .unwrap_or(text.len());
                self.half = half_after(self.half, &text[..end]);
                i += end;
                let Some(&byte) = bytes.get(i) else { break };
                self.half = (0, 0);
                let from = base + i as u64;
                i += 1;
                match byte {
                    0x1b => self.escape(from),
                    0x07 => found.push(Found { from, at: from + 1, what: Sequence::Bell }),
                    _ => found.push(Found {
                        from,
                        at: from + 1,
                        what: Sequence::Shift(byte == 0x0e),
                    }),
                }
                continue;
            }
            let byte = bytes[i];
            let at = base + i as u64 + 1;
            if let Some(what) = self.step(byte, at) {
                found.push(Found { from: self.start, at, what });
            }
            i += 1;
        }
        self.consumed = base + bytes.len() as u64;
    }

    fn escape(&mut self, from: u64) {
        self.state = In::Escape;
        self.start = from;
        self.buffer.clear();
    }

    /// One byte inside a sequence. Says what the sequence was when this byte ends it.
    fn step(&mut self, byte: u8, at: u64) -> Option<Sequence> {
        // CAN and SUB give up on any sequence.
        if matches!(byte, 0x18 | 0x1a) {
            self.state = In::Text;
            return None;
        }
        match self.state {
            In::Text => None,
            In::Escape => match byte {
                0x1b => {
                    self.escape(at - 1);
                    None
                }
                0x20..=0x2f => {
                    self.keep(byte);
                    None
                }
                b'[' if self.buffer.is_empty() => {
                    self.state = In::Csi;
                    None
                }
                b']' | b'P' | b'_' | b'^' | b'X' if self.buffer.is_empty() => {
                    self.state = In::String { kind: byte, closing: false };
                    None
                }
                0x30..=0x7e => {
                    self.state = In::Text;
                    Some(Sequence::Esc { inner: std::mem::take(&mut self.buffer), last: byte })
                }
                0x00..=0x1f => None,
                _ => {
                    self.state = In::Text;
                    None
                }
            },
            In::Csi => match byte {
                0x1b => {
                    self.escape(at - 1);
                    None
                }
                0x20..=0x3f => {
                    self.keep(byte);
                    None
                }
                0x40..=0x7e => {
                    self.state = In::Text;
                    let wanted = matches!(byte, b'h' | b'l' | b'r' | b'q' | b'u' | b'p')
                        || (byte == b'm' && self.buffer.first() == Some(&b'>'));
                    wanted.then(|| Sequence::Csi {
                        params: std::mem::take(&mut self.buffer),
                        last: byte,
                    })
                }
                _ => None,
            },
            In::String { kind, closing } => self.string(kind, closing, byte, at),
        }
    }

    fn string(&mut self, kind: u8, closing: bool, byte: u8, at: u64) -> Option<Sequence> {
        if closing {
            // tmux doubles every `ESC` of what it passes through, so a pair is one byte of it.
            if byte == 0x1b && kind == b'P' && self.buffer.starts_with(b"tmux;") {
                self.state = In::String { kind, closing: false };
                return None;
            }
            if byte == b'\\' {
                return self.end_string(kind);
            }
            // Any other escape sequence cuts the string off and starts here.
            self.escape(at - 2);
            return self.step(byte, at);
        }
        match byte {
            0x1b => {
                self.state = In::String { kind, closing: true };
                None
            }
            0x07 if kind == b']' => self.end_string(kind),
            _ => {
                if matches!(kind, b']' | b'_') || self.buffer.len() < 5 {
                    self.keep(byte);
                }
                None
            }
        }
    }

    fn end_string(&mut self, kind: u8) -> Option<Sequence> {
        self.state = In::Text;
        let string = std::mem::take(&mut self.buffer);
        match kind {
            b']' if string.len() < LONGEST => Some(Sequence::Osc(string)),
            b'_' if string.len() < LONGEST => Some(Sequence::Apc(string)),
            _ => None,
        }
    }

    fn keep(&mut self, byte: u8) {
        if self.buffer.len() < LONGEST {
            self.buffer.push(byte);
        }
    }
}

/// How much of a UTF-8 character is at the end of `text`, given what was there before it.
fn half_after(before: (u8, u8), text: &[u8]) -> (u8, u8) {
    if text.is_empty() {
        return before;
    }
    let tail = text.iter().rev().take(3).take_while(|&&b| b & 0xc0 == 0x80).count();
    let Some(&lead) = text.len().checked_sub(tail + 1).map(|i| &text[i]) else {
        let tail = tail as u8;
        return if before.1 > tail { (before.0 + tail, before.1 - tail) } else { (0, 0) };
    };
    let length: usize = match lead {
        0xc2..=0xdf => 2,
        0xe0..=0xef => 3,
        0xf0..=0xf4 => 4,
        _ => return (0, 0),
    };
    let have = tail + 1;
    if have < length { (have as u8, (length - have) as u8) } else { (0, 0) }
}
