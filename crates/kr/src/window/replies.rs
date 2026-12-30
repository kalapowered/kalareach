// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Tells what a person did from what their terminal said by itself. Only the person counts: an
//! answer to a program's question must not take the size back from a phone.

use kr_vt::{Control, Cutter, Piece, dark_answer};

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

/// Whether the terminal is dark, if it says so in these bytes. What it says may be cut in two, so
/// `cutter` is the same for all that is typed.
pub fn dark(cutter: &mut Cutter, typed: &[u8]) -> Option<bool> {
    let mut dark = None;
    cutter.feed(typed, |piece| {
        if let Piece::Sequence(sequence) = piece {
            dark = dark_answer(sequence).or(dark);
        }
    });
    dark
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
        // Windows spells out each key, down and up. The key that opened a window comes up in it,
        // and Shift, Ctrl, Alt or the Windows key alone types nothing, as when somebody leaves the
        // window with Alt+Tab. Alt that comes up can bring a character typed by its number.
        (None, b'_') => {
            let (key, character) = (control.number(0), control.number(2));
            let alone = matches!(key, 0x10..=0x12 | 0x5b | 0x5c) && character == 0;
            let up = control.number(3) == 0 && key != 0x12;
            alone || up
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ground_is_read_from_among_other_answers() {
        let mut cutter = Cutter::default();
        let mut dark = |typed: &[u8]| dark(&mut cutter, typed);
        assert_eq!(dark(b"\x1b[?62c\x1b]11;rgb:1e1e/1e1e/1e1e\x07\x1b[1;1R"), Some(true));
        assert_eq!(dark(b"\x1b]10;rgb:0/0/0\x07]11;rgb:0/0/0"), None);
        // In two parts, and behind a key that looks like the start of one.
        assert_eq!(dark(b"\x1b]11;rgb:ffff/ff"), None);
        assert_eq!(dark(b"ff/ffff\x1b\\"), Some(false));
        assert_eq!(dark(b"\x1b]"), None);
        assert_eq!(dark(b"\x1b]11;rgb:0/0/0\x07"), Some(true));
    }

    #[test]
    fn a_key_counts_and_an_answer_does_not() {
        for answer in ["\x1b[?62;22c", "\x1b[12;40R", "\x1b]11;rgb:0/0/0\x1b\\", "\x1b[I"] {
            assert!(only_the_terminal(answer.as_bytes()), "{answer:?}");
        }
        for key in ["a", "\r", "\x1b", "\x1b[A", "\x1bOP", "\x1b[1;5R", "\x1b[200~x\x1b[201~"] {
            assert!(!only_the_terminal(key.as_bytes()), "{key:?}");
        }
        // As Windows spells them: Enter comes up, Alt goes down, Ctrl comes up.
        for nothing in ["\x1b[13;28;13;0;0;1_", "\x1b[18;56;0;1;2;1_", "\x1b[17;29;0;0;0;1_"] {
            assert!(only_the_terminal(nothing.as_bytes()), "{nothing:?}");
        }
        // Enter goes down and comes up, an arrow, and the character of Alt with a number.
        let enter = "\x1b[13;28;13;1;0;1_\x1b[13;28;13;0;0;1_";
        for key in [enter, "\x1b[38;72;0;1;256;1_", "\x1b[18;56;8364;0;0;1_"] {
            assert!(!only_the_terminal(key.as_bytes()), "{key:?}");
        }
    }
}
