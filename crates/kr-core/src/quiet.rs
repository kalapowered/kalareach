// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Output as a phone's terminal view may draw it. The view would answer a program's question as if
//! the person had typed it, on top of the answer from the computer, so the questions are left out.
//! So are notifications, which belong to the desk. What the program copies still reaches the phone.

use kr_vt::{Cutter, LONGEST, Piece, asks, command_number, whole};

#[derive(Default)]
pub(crate) struct Quiet {
    /// Holds a sequence whose end hasn't arrived.
    cutter: Cutter,
    /// The view still waits for the end of the last sequence: another one broke it off.
    open: bool,
    /// What is left of a string that was too long to hold goes by.
    dropping: bool,
}

impl Quiet {
    pub fn pass(&mut self, output: &[u8]) -> Vec<u8> {
        let mut drawn = Vec::with_capacity(output.len());
        let (open, dropping) = (&mut self.open, &mut self.dropping);
        self.cutter.feed(output, |piece| match piece {
            // ENQ asks.
            Piece::Plain(mut bytes) => {
                // Such a string is an image or a copy, and would fill the screen as text.
                if *dropping {
                    let end = bytes.iter().position(|&byte| matches!(byte, 0x07 | 0x18 | 0x1a));
                    bytes = end.map_or(&[][..], |at| &bytes[at + 1..]);
                    *dropping = end.is_none();
                }
                drawn.extend(bytes.iter().filter(|&&byte| byte != 5));
                *open = false;
            }
            Piece::Sequence(sequence) => {
                // The `ESC \` that ends the string is dropped with it. Another sequence ends it too.
                let dropped = std::mem::replace(
                    dropping,
                    sequence.len() > LONGEST
                        && matches!(sequence.get(1), Some(b']' | b'P' | b'_' | b'^' | b'X')),
                );
                if dropped && sequence == b"\x1b\\" {
                    return;
                }
                // One that was cut off for its length is left out too. Without its start, the
                // rest of it is plain text.
                let hidden = sequence.len() > LONGEST
                    || asks(sequence)
                    || matches!(command_number(sequence), Some(9 | 99 | 777));
                if !hidden {
                    // ENQ asks, also from inside a sequence.
                    drawn.extend(sequence.iter().filter(|&&byte| byte != 5));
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

    #[test]
    fn a_question_cut_off_for_its_length_is_never_asked() {
        let mut quiet = Quiet::default();
        let mut long = b"\x1b[6".to_vec();
        long.resize(LONGEST + 1, 0);
        long.push(b'n');
        assert_eq!(quiet.pass(&long), b"n");
    }

    #[test]
    fn a_picture_too_long_to_hold_does_not_show_as_text() {
        let mut long = b"a\x1b]1337;File=inline=1:".to_vec();
        long.resize(LONGEST + 4096, b'A');
        for end in [&b"\x07b"[..], b"\x1b\\b"] {
            let mut quiet = Quiet::default();
            let mut drawn = quiet.pass(&long);
            drawn.extend(quiet.pass(end));
            assert_eq!(drawn, b"ab");
        }
    }
}
