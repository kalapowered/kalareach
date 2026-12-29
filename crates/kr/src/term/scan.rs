// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Finds the escape sequences in a stream of output, also when a read cuts one in two. The emulator
//! does the drawing; this finds what it doesn't keep (marks, titles, some modes) and knows where a
//! sequence ends, so that nothing is ever split. It also says what the emulator mustn't get, because
//! the emulator would keep it without end.

use unicode_width::UnicodeWidthChar;

/// A string that is longer than this is skipped. A file that a program shows (OSC 1337) is one.
const LONGEST: usize = 16 * 1024 * 1024;
/// The emulator keeps a string such as a title whole. It gets one up to here, and the rest of a
/// longer one never reaches it.
const SHOWN: usize = 4096;
/// No sequence that isn't a string means anything beyond this.
const SHORT: usize = 256;
/// The emulator keeps every mark that takes no room, such as an accent, in the cell before it. A
/// letter takes this many; more of them, and marks right after the cursor moved, are left out.
const MARKS: u8 = 16;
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
    /// The emulator gets nothing from `at` on, until `Unmute`.
    Mute,
    Unmute,
    /// The emulator doesn't get these bytes, from `from` to `at`.
    Skip,
    /// The emulator gets a `CAN` in place of the last byte, so that it doesn't do this one.
    Cancel,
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

/// A character of more than one byte, as far as it has been read.
#[derive(Default, Clone, Copy)]
struct Half {
    code: u32,
    /// Its bytes seen so far, and how many are still missing.
    have: u8,
    need: u8,
}

#[derive(Default)]
pub struct Scanner {
    state: In,
    buffer: Vec<u8>,
    /// Where the current sequence starts.
    start: u64,
    /// A character that isn't complete yet.
    half: Half,
    consumed: u64,
    /// The current string is too long for the emulator.
    long: bool,
    /// It started before the first byte that was seen, so it can't be read.
    headless: bool,
    /// Marks without room on the last letter.
    marks: u8,
}

impl Scanner {
    pub fn new(offset: u64) -> Scanner {
        Scanner { consumed: offset, ..Scanner::default() }
    }

    /// Goes on in the middle of a string that started too long ago to be read again.
    pub fn in_long_string(offset: u64, kind: u8) -> Scanner {
        let state = In::String { kind, closing: false };
        Scanner { state, consumed: offset, long: true, headless: true, ..Scanner::default() }
    }

    /// The kind of string that what comes after `pending` belongs to, when that string can't be
    /// read again from its start.
    pub fn inside_long_string(&self) -> Option<u8> {
        match self.state {
            In::String { kind, .. } if self.pending() > self.start => Some(kind),
            _ => None,
        }
    }

    /// How many bytes it has seen, counted from the start of the output.
    pub fn consumed(&self) -> u64 {
        self.consumed
    }

    /// The first byte of what isn't complete yet. Reading again from here loses nothing.
    pub fn pending(&self) -> u64 {
        let too_old = self.headless || self.consumed - self.start > RESUMABLE;
        match self.state {
            In::Text => self.consumed - u64::from(self.half.have),
            // The `ESC` that may end a string is read again.
            In::String { closing, .. } if too_old => self.consumed - u64::from(closing),
            _ if too_old => self.consumed,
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
                self.text(&text[..end], base + i as u64, found);
                i += end;
                let Some(&byte) = bytes.get(i) else { break };
                self.half = Half::default();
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
            self.step(bytes[i], base + i as u64 + 1, found);
            i += 1;
        }
        self.consumed = base + bytes.len() as u64;
    }

    /// Leaves out of what the emulator gets the marks that it would pile up in one cell.
    fn text(&mut self, text: &[u8], base: u64, found: &mut Vec<Found>) {
        if self.half.need == 0 && text.is_ascii() {
            if let Some(&last) = text.last() {
                // A mark right after a movement would add to whatever is there.
                self.marks = if last < 0x20 || last == 0x7f { MARKS } else { 0 };
            }
            return;
        }
        for (i, &byte) in text.iter().enumerate() {
            let Some(c) = self.character(byte) else { continue };
            match c.width() {
                Some(0) if self.marks < MARKS => self.marks += 1,
                Some(0) => {
                    // One that a read cut in two is already half taken, and stays.
                    let Some(start) = (i + 1).checked_sub(c.len_utf8()) else { continue };
                    let (from, at) = (base + start as u64, base + i as u64 + 1);
                    match found.last_mut() {
                        Some(skip) if matches!(skip.what, Sequence::Skip) && skip.at == from => {
                            skip.at = at
                        }
                        _ => found.push(Found { from, at, what: Sequence::Skip }),
                    }
                }
                Some(_) => self.marks = 0,
                None => self.marks = MARKS,
            }
        }
    }

    /// The character that this byte of text completes.
    fn character(&mut self, byte: u8) -> Option<char> {
        let half = &mut self.half;
        if byte & 0xc0 == 0x80 && half.need > 0 {
            half.code = half.code << 6 | u32::from(byte & 0x3f);
            half.have += 1;
            half.need -= 1;
            if half.need > 0 {
                return None;
            }
            let code = std::mem::take(half).code;
            return Some(char::from_u32(code).unwrap_or(char::REPLACEMENT_CHARACTER));
        }
        let (code, need) = match byte {
            0x00..=0x7f => (byte, 0),
            0xc2..=0xdf => (byte & 0x1f, 1),
            0xe0..=0xef => (byte & 0x0f, 2),
            0xf0..=0xf4 => (byte & 0x07, 3),
            _ => (0, 0),
        };
        *half = Half { code: code.into(), have: u8::from(need > 0), need };
        match byte {
            0x00..=0x7f => Some(char::from(byte)),
            // A stray rest of a character takes no cell, so the count of marks goes on.
            0x80..=0xbf | 0xc2..=0xf4 => None,
            _ => Some(char::REPLACEMENT_CHARACTER),
        }
    }

    fn escape(&mut self, from: u64) {
        self.state = In::Escape;
        self.start = from;
        // A long string leaves a large buffer behind.
        if self.buffer.capacity() > SHOWN {
            self.buffer = Vec::new();
        }
        self.buffer.clear();
    }

    /// The string is over, and the emulator goes on from `at`.
    fn unmute(&mut self, at: u64, found: &mut Vec<Found>) {
        self.headless = false;
        if std::mem::take(&mut self.long) {
            found.push(Found { from: self.start, at, what: Sequence::Unmute });
        }
    }

    /// One byte inside a sequence.
    fn step(&mut self, byte: u8, at: u64, found: &mut Vec<Found>) {
        // CAN and SUB give up on any sequence.
        if matches!(byte, 0x18 | 0x1a) {
            self.unmute(at, found);
            self.state = In::Text;
            self.buffer.clear();
            return;
        }
        let what = match self.state {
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
                    // The emulator keeps no `DCS`, and would read an `OSC` that is inside one.
                    self.long = byte == b'P';
                    self.long.then_some(Sequence::Mute)
                }
                0x30..=0x7e => {
                    self.state = In::Text;
                    self.marks = MARKS;
                    Some(Sequence::Esc { inner: std::mem::take(&mut self.buffer), last: byte })
                }
                // A control inside a sequence is done at once, and may move the cursor.
                0x00..=0x1f => {
                    self.marks = MARKS;
                    None
                }
                // `DEL` and everything above don't end it.
                _ => None,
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
                    // Repeating a mark would put thousands of them into one cell.
                    let repeats_marks = byte == b'b' && self.marks != 0;
                    // Colours and weight don't move the cursor.
                    if byte != b'm' {
                        self.marks = MARKS;
                    }
                    let wanted = matches!(byte, b'h' | b'l' | b'r' | b'q' | b'u')
                        || (byte == b'm' && self.buffer.first() == Some(&b'>'));
                    if repeats_marks {
                        Some(Sequence::Cancel)
                    } else {
                        wanted.then(|| Sequence::Csi {
                            params: std::mem::take(&mut self.buffer),
                            last: byte,
                        })
                    }
                }
                // A control inside a sequence is done at once, and may move the cursor.
                0x00..=0x1f => {
                    self.marks = MARKS;
                    None
                }
                _ => None,
            },
            In::String { kind, closing } => return self.string(kind, closing, byte, at, found),
        };
        if let Some(what) = what {
            found.push(Found { from: self.start, at, what });
        }
    }

    fn string(&mut self, kind: u8, closing: bool, byte: u8, at: u64, found: &mut Vec<Found>) {
        if closing {
            // tmux doubles every `ESC` of what it passes through, so a pair is one byte of it.
            if byte == 0x1b && kind == b'P' && self.buffer.starts_with(b"tmux;") {
                self.state = In::String { kind, closing: false };
            } else if byte == b'\\' {
                self.end_string(kind, at, found);
            } else {
                // Any other escape sequence cuts the string off and starts here.
                self.unmute(at - 2, found);
                self.escape(at - 2);
                self.step(byte, at, found);
            }
            return;
        }
        match byte {
            0x1b => self.state = In::String { kind, closing: true },
            0x07 if kind == b']' => self.end_string(kind, at, found),
            _ => {
                if matches!(kind, b']' | b'_') || self.buffer.len() < 5 {
                    self.keep(byte);
                }
                // The emulator keeps no other kind of string.
                if kind == b']' && !self.long && self.buffer.len() == SHOWN {
                    self.long = true;
                    found.push(Found { from: self.start, at, what: Sequence::Mute });
                }
            }
        }
    }

    fn end_string(&mut self, kind: u8, at: u64, found: &mut Vec<Found>) {
        self.state = In::Text;
        let whole = !self.headless;
        self.unmute(at, found);
        let string = std::mem::take(&mut self.buffer);
        let what = match kind {
            b']' if whole && string.len() < LONGEST => Sequence::Osc(string),
            b'_' if whole && string.len() < LONGEST => {
                self.marks = MARKS;
                Sequence::Apc(string)
            }
            _ => return,
        };
        found.push(Found { from: self.start, at, what });
    }

    fn keep(&mut self, byte: u8) {
        let most = if matches!(self.state, In::String { .. }) { LONGEST } else { SHORT };
        if self.buffer.len() < most {
            self.buffer.push(byte);
        }
    }
}
