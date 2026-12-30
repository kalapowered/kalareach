// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What has come in a stream and wasn't taken yet, as bytes or as lines.

use crate::api::Piece;
use crate::cut;
use crate::files::Failed;

/// A line whose strings are cut can be this long before that. A longer one is passed over, so that
/// one line can't fill the memory.
const LONGEST: usize = 64 << 20;
/// So many lines come at once: the place of each one is told too, which can be more than the line.
const LINES: usize = 10_000;
/// Room that is kept while nothing waits.
const KEPT: usize = 1 << 20;

pub struct Waiting {
    bytes: Vec<u8>,
    /// The place of the first of them.
    at: u64,
    /// So many of them have no end of a line.
    without: usize,
    /// The rest of a line that is too long is thrown away.
    skips: bool,
    again: bool,
    over: bool,
    exit: Option<i32>,
    /// Why nothing more comes, where that isn't its end.
    broken: Option<Failed>,
    /// Strings in a line of JSON are cut here.
    cut: Option<usize>,
    /// The longest line that a plugin gets.
    pub longest: usize,
}

impl Waiting {
    pub fn new(at: u64, cut: Option<u32>) -> Waiting {
        Waiting {
            bytes: Vec::new(),
            at,
            without: 0,
            skips: false,
            again: false,
            over: false,
            exit: None,
            broken: None,
            cut: cut.map(|cut| cut as usize),
            longest: LONGEST,
        }
    }

    /// Whether there is something to take.
    pub fn enough(&self, lines: bool) -> bool {
        self.over || self.broken.is_some() || self.has(lines)
    }

    fn has(&self, lines: bool) -> bool {
        self.again || self.bytes.len() > if lines { self.without } else { 0 }
    }

    /// The place behind the last byte.
    pub fn end_place(&self) -> u64 {
        self.at + self.bytes.len() as u64
    }

    /// Everything begins at its start again.
    pub fn anew(&mut self) {
        let (cut, longest) = (self.cut, self.longest);
        *self = Waiting { again: true, cut, longest, ..Waiting::new(0, None) };
    }

    /// Nothing more comes.
    pub fn end(&mut self, exit: Option<i32>) {
        (self.over, self.exit) = (true, exit);
    }

    /// Nothing more comes, and nobody knows what is missing.
    pub fn breaks(&mut self, why: Failed) {
        self.broken = Some(why);
    }

    pub fn add(&mut self, mut bytes: &[u8]) {
        if self.skips {
            let end = bytes.iter().position(|&byte| byte == b'\n');
            let gone = end.map_or(bytes.len(), |end| end + 1);
            self.skips = end.is_none();
            self.at += gone as u64;
            bytes = &bytes[gone..];
        }
        // Everything before was looked at already.
        if self.without == self.bytes.len() {
            let line = bytes.iter().position(|&byte| byte == b'\n');
            self.without += line.unwrap_or(bytes.len());
        }
        self.bytes.extend_from_slice(bytes);
        let longest = if self.cut.is_some() { LONGEST } else { self.longest };
        if self.without > longest {
            self.skips = self.without == self.bytes.len();
            let gone = if self.skips { self.without } else { self.without + 1 };
            self.drop_first(gone);
        }
    }

    /// Forgets the first bytes, up to the end of a line or all of them.
    fn drop_first(&mut self, bytes: usize) {
        self.bytes.drain(..bytes);
        self.at += bytes as u64;
        if self.bytes.is_empty() && self.bytes.capacity() > KEPT {
            self.bytes = Vec::new();
        }
        let line = self.bytes.iter().position(|&byte| byte == b'\n');
        self.without = line.unwrap_or(self.bytes.len());
    }

    /// At most so many bytes, or whole lines, of which the first may be longer than that. Once all
    /// that was whole is taken, a stream that broke fails.
    pub fn take(&mut self, most: usize, lines: bool) -> Result<(Piece, Vec<u8>), Failed> {
        if let Some(why) = self.broken.as_ref().filter(|_| !self.has(lines)) {
            return Err(why.clone());
        }
        let mut piece = Piece { again: self.again, ..Piece::default() };
        self.again = false;
        let mut bytes = Vec::new();
        let taken = if lines {
            self.lines(most, &mut piece.starts, &mut bytes)
        } else {
            let taken = self.bytes.len().min(most);
            bytes.extend_from_slice(&self.bytes[..taken]);
            taken
        };
        piece.at = self.at;
        self.drop_first(taken);
        piece.over = self.over && self.bytes.is_empty();
        piece.exit = self.exit.filter(|_| piece.over);
        Ok((piece, bytes))
    }

    /// Puts whole lines into `to`, and says how many bytes of what waits they were. They stand
    /// behind each other in the stream, so it ends before one that is too long.
    fn lines(&mut self, most: usize, starts: &mut Vec<u64>, to: &mut Vec<u8>) -> usize {
        let mut taken = 0;
        while taken < self.bytes.len() && starts.len() < LINES {
            let rest = &self.bytes[taken..];
            let end = rest.iter().position(|&byte| byte == b'\n').map(|end| end + 1);
            // The last line of all needs no end.
            let Some(end) = end.or(self.over.then_some(rest.len())) else { break };
            let before = to.len();
            match self.cut {
                Some(cut) => cut::strings(&rest[..end], cut, to),
                None => to.extend_from_slice(&rest[..end]),
            }
            let length = to.len() - before;
            if before > 0 && (to.len() > most || length > self.longest) {
                to.truncate(before);
                break;
            }
            if length > self.longest {
                to.clear();
                self.drop_first(end);
                continue;
            }
            if self.cut.is_some() {
                starts.push(self.at + taken as u64);
            }
            taken += end;
        }
        taken
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_that_is_too_long_is_passed_over() {
        let mut waiting = Waiting::new(0, None);
        waiting.longest = 10;
        for part in ["ab\n0123456", "78901234567890\ncd", "ef\n"] {
            waiting.add(part.as_bytes());
        }
        let (piece, lines) = waiting.take(100, true).unwrap();
        assert_eq!((piece.at, lines), (0, b"ab\n".to_vec()));
        let (piece, lines) = waiting.take(100, true).unwrap();
        assert_eq!((piece.at, lines), (3 + 22, b"cdef\n".to_vec()));
        assert!(!waiting.enough(true));
    }

    #[test]
    fn many_short_lines_come_in_parts() {
        let mut waiting = Waiting::new(0, Some(100));
        waiting.add(&b"0\n".repeat(LINES + 5));
        let (piece, lines) = waiting.take(1 << 20, true).unwrap();
        assert_eq!((piece.starts.len(), lines.len()), (LINES, LINES * 2));
        let (piece, _) = waiting.take(1 << 20, true).unwrap();
        assert_eq!((piece.at, piece.starts.len()), (LINES as u64 * 2, 5));
    }
}
