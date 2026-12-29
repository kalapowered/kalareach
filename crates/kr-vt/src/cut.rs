// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Cuts a terminal stream into runs of plain bytes and whole escape sequences. It only finds where
//! a sequence starts and ends. What it means is for whoever reads the pieces.

/// Longer than this and it is cut off: the piece has no end, and the rest goes by as plain bytes.
/// A program copies no more than this at once.
pub const LONGEST: usize = 1024 * 1024;

#[derive(Debug, PartialEq, Eq)]
pub enum Piece<'a> {
    Plain(&'a [u8]),
    /// From its `ESC` to its last byte.
    Sequence(&'a [u8]),
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum In {
    #[default]
    Plain,
    Escape,
    /// `ESC (` and their like, up to a final byte.
    Intermediate,
    /// `ESC [`, up to a final byte.
    Control,
    /// `ESC ]`, up to `BEL` or `ESC \`.
    Command,
    /// `ESC P` and their like, up to `ESC \`. Some terminals take `BEL` there too and others
    /// don't, so it is all held until the `ESC`, which starts anew in both.
    String,
    /// `ESC` inside a string: its end, or the start of another sequence.
    StringEscape,
}

#[derive(Default)]
pub struct Cutter {
    state: In,
    held: Vec<u8>,
}

impl Cutter {
    /// The start of a sequence that hasn't ended yet.
    pub fn held(&self) -> &[u8] {
        &self.held
    }

    pub fn feed(&mut self, bytes: &[u8], mut take: impl FnMut(Piece<'_>)) {
        let mut plain = 0;
        for (i, &byte) in bytes.iter().enumerate() {
            if self.state == In::Plain {
                if byte == 0x1b {
                    if i > plain {
                        take(Piece::Plain(&bytes[plain..i]));
                    }
                    self.state = In::Escape;
                    self.held.push(byte);
                }
                continue;
            }
            // CAN and SUB abort a sequence.
            if byte == 0x18 || byte == 0x1a {
                self.held.push(byte);
                self.done(&mut take);
                plain = i + 1;
                continue;
            }
            if self.state == In::StringEscape && byte != b'\\' {
                // The string never ended. The ESC starts the next sequence.
                self.held.pop();
                self.done(&mut take);
                self.held.push(0x1b);
                self.state = In::Escape;
            }
            // In a terminal ESC also ends a sequence that isn't whole, and starts the next.
            if byte == 0x1b && matches!(self.state, In::Escape | In::Intermediate | In::Control) {
                self.done(&mut take);
                self.held.push(byte);
                self.state = In::Escape;
                plain = i + 1;
                continue;
            }
            self.held.push(byte);
            self.state = match self.state {
                In::Escape => match byte {
                    b'[' => In::Control,
                    b']' => In::Command,
                    b'P' | b'_' | b'^' | b'X' => In::String,
                    0x20..=0x2f => In::Intermediate,
                    // A terminal passes over what isn't printable, or obeys it, and goes on.
                    ..0x20 | 0x7f.. => In::Escape,
                    _ => In::Plain,
                },
                In::Intermediate => match byte {
                    0x30..=0x7e => In::Plain,
                    _ => In::Intermediate,
                },
                In::Control => match byte {
                    0x40..=0x7e => In::Plain,
                    _ => In::Control,
                },
                In::Command => match byte {
                    0x07 => In::Plain,
                    0x1b => In::StringEscape,
                    _ => In::Command,
                },
                In::String => match byte {
                    0x1b => In::StringEscape,
                    _ => In::String,
                },
                In::StringEscape | In::Plain => In::Plain,
            };
            plain = i + 1;
            if self.state == In::Plain || self.held.len() > LONGEST {
                self.done(&mut take);
            }
        }
        if self.state == In::Plain && bytes.len() > plain {
            take(Piece::Plain(&bytes[plain..]));
        }
    }

    fn done(&mut self, take: &mut impl FnMut(Piece<'_>)) {
        take(Piece::Sequence(&self.held));
        self.held.clear();
        self.state = In::Plain;
    }
}

/// The parts of a `ESC [` sequence: its private marker, parameters, intermediates and final byte.
pub struct Control<'a> {
    pub private: Option<u8>,
    pub params: &'a [u8],
    pub inter: &'a [u8],
    pub last: u8,
}

impl<'a> Control<'a> {
    pub fn of(sequence: &'a [u8]) -> Option<Control<'a>> {
        let body = sequence.strip_prefix(b"\x1b[")?;
        let (&last, body) = body.split_last()?;
        let private = body.first().copied().filter(|byte| (0x3c..=0x3f).contains(byte));
        let body = &body[usize::from(private.is_some())..];
        let cut = body.iter().position(|byte| (0x20..=0x2f).contains(byte)).unwrap_or(body.len());
        let (params, inter) = body.split_at(cut);
        Some(Control { private, params, inter, last })
    }

    /// The numbers, with 0 where one is left out.
    pub fn numbers(&self) -> impl Iterator<Item = u32> + '_ {
        let split = self.params.split(|&byte| byte == b';' || byte == b':');
        split.map(|part| std::str::from_utf8(part).ok().and_then(|p| p.parse().ok()).unwrap_or(0))
    }

    pub fn number(&self, at: usize) -> u32 {
        self.numbers().nth(at).unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_a_sequence_whole_across_reads() {
        let mut cutter = Cutter::default();
        let mut got = Vec::new();
        for part in [&b"a\x1b[3"[..], b"1mb\x1b]0;t", b"\x1b", b"\\c\x1b(Bd"] {
            cutter.feed(part, |piece| match piece {
                Piece::Plain(bytes) => got.push((false, bytes.to_vec())),
                Piece::Sequence(bytes) => got.push((true, bytes.to_vec())),
            });
        }
        let want: [(bool, &[u8]); 7] = [
            (false, b"a"),
            (true, b"\x1b[31m"),
            (false, b"b"),
            (true, b"\x1b]0;t\x1b\\"),
            (false, b"c"),
            (true, b"\x1b(B"),
            (false, b"d"),
        ];
        assert_eq!(got, want.map(|(whole, bytes)| (whole, bytes.to_vec())));
    }
}
