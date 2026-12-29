// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Tells what a person did from what their terminal said by itself. Only the person counts: an
//! answer to a program's question must not take the size back from a phone.

use super::seq::{Control, Cutter, Piece};

/// Nothing in these bytes was done by a person.
pub fn only_the_terminal(typed: &[u8]) -> bool {
    let mut cutter = Cutter::default();
    let mut all = true;
    cutter.feed(typed, |piece| match piece {
        Piece::Plain(_) => all = false,
        Piece::Sequence(sequence) => all &= by_itself(sequence),
    });
    // A lone ESC or Alt+[ is still held, and is a key.
    all && cutter.held().is_empty()
}

fn by_itself(sequence: &[u8]) -> bool {
    // Answers that are strings: colours, capabilities, graphics.
    if matches!(sequence.get(1), Some(b']' | b'P' | b'_')) && sequence.len() > 2 {
        return true;
    }
    let Some(control) = Control::of(sequence) else { return false };
    match (control.private, control.last) {
        // The place of the cursor. `ESC [1;2R` and the like are F3 with Shift and friends.
        (None, b'R') => !(control.number(0) == 1 && (2..=8).contains(&control.number(1))),
        (Some(b'?'), b'R' | b'u' | b'n' | b'S') => true,
        (Some(b'?' | b'>'), b'c') => true,
        (None, b'n') => true,
        (_, b'y') => control.inter == b"$",
        (None, b't') => true,
        // Focus came or went.
        (None, b'I' | b'O') => control.params.is_empty(),
        // The mouse moved with no button down.
        (Some(b'<'), b'M') => control.number(0) & 35 == 35 && control.number(0) < 64,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_counts_and_an_answer_does_not() {
        for answer in ["\x1b[?62;22c", "\x1b[12;40R", "\x1b]11;rgb:0/0/0\x1b\\", "\x1b[I"] {
            assert!(only_the_terminal(answer.as_bytes()), "{answer:?}");
        }
        for key in ["a", "\r", "\x1b", "\x1b[A", "\x1bOP", "\x1b[1;5R", "\x1b[200~x\x1b[201~"] {
            assert!(!only_the_terminal(key.as_bytes()), "{key:?}");
        }
    }
}
