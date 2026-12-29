// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Output as a phone's terminal view may draw it. The view would answer a program's question as if
//! the person had typed it, on top of the answer from the computer, so the questions are left out.
//! So are notifications, which belong to the desk. What the program copies still reaches the phone.

use kr_vt::{Cutter, Piece, asks, command_number};

#[derive(Default)]
pub(crate) struct Quiet {
    /// Holds a sequence whose end hasn't arrived.
    cutter: Cutter,
    /// The view still waits for the end of the last sequence: another one broke it off.
    open: bool,
}

impl Quiet {
    pub fn pass(&mut self, output: &[u8]) -> Vec<u8> {
        let mut drawn = Vec::with_capacity(output.len());
        let open = &mut self.open;
        self.cutter.feed(output, |piece| match piece {
            // ENQ asks.
            Piece::Plain(bytes) => {
                drawn.extend(bytes.iter().filter(|&&byte| byte != 5));
                *open = false;
            }
            Piece::Sequence(sequence) => {
                if !asks(sequence) && !matches!(command_number(sequence), Some(9 | 99 | 777)) {
                    drawn.extend_from_slice(sequence);
                    *open = !whole(sequence);
                } else if std::mem::take(open) {
                    // What broke it off isn't drawn, so CAN ends it in its place.
                    drawn.push(0x18);
                }
            }
        });
        drawn
    }
}

/// Whether a terminal is through with this sequence, or still waits for its end.
fn whole(sequence: &[u8]) -> bool {
    match sequence.get(1) {
        None => false,
        Some(b'[') => sequence.len() > 2 && matches!(sequence.last(), Some(0x40..=0x7e)),
        Some(b']' | b'P' | b'_' | b'^' | b'X') => {
            sequence.ends_with(b"\x07") || sequence.ends_with(b"\x1b\\")
        }
        Some(0x20..=0x2f) => matches!(sequence.last(), Some(0x30..=0x7e)),
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_that_answers_is_drawn_and_a_copy_is() {
        let mut quiet = Quiet::default();
        let mut drawn = quiet.pass(b"\x1b[31ma\x07\x05\x1b[c\x1b]11;?\x07\x1b]9;hi\x07\x1b]52;c;");
        drawn.extend(quiet.pass(b"aGk=\x07\x1b[6"));
        drawn.extend(quiet.pass(b"nb"));
        assert_eq!(drawn, b"\x1b[31ma\x07\x1b]52;c;aGk=\x07b");
        // An ESC before the question doesn't hide it.
        for hidden in [&b"\x1b\x1b[c"[..], b"\x1b[\x1b[6n", b"\x1b \x1b[c", b"\x1b\x1b]11;?\x07"] {
            let drawn = quiet.pass(hidden);
            assert!(drawn.ends_with(b"\x18"), "{drawn:?}");
        }
    }
}
