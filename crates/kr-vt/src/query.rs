// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Which sequences ask a terminal something. Its answer arrives at the program as typing, so only
//! one terminal may ever see the question.

use super::cut::Control;

/// Whether drawing this sequence makes a terminal answer.
pub fn asks(sequence: &[u8]) -> bool {
    let sequence = as_read(sequence);
    match sequence.get(1) {
        Some(b'[') => Control::of(&sequence).is_some_and(|control| control_asks(&control)),
        // Colour and clipboard queries, and what a terminal can do.
        Some(b']') => {
            let body = &sequence[2..];
            let digits = body.iter().take_while(|byte| byte.is_ascii_digit()).count();
            let (number, rest) = body.split_at(digits);
            let rest = rest.strip_prefix(b";").unwrap_or(rest);
            parts(&sequence).skip(1).any(|part| part == b"?")
                || number == b"1337" && rest.starts_with(b"Capabilities")
        }
        // Capability and setting queries, and graphics queries.
        Some(b'P') => {
            let after = &sequence[2..];
            let at = after.iter().position(|byte| !matches!(byte, b'0'..=b'9' | b';'));
            let query = &after[at.unwrap_or(after.len())..];
            query.starts_with(b"+q") || query.starts_with(b"$q")
        }
        // A graphics header that goes on for too long is answered with an error.
        Some(b'_') => {
            let header = sequence.iter().position(|&byte| byte == b';').unwrap_or(sequence.len());
            header > 4096 || sequence.windows(4).any(|part| part == b"a=q," || part == b"a=q;")
        }
        Some(b'Z') => true,
        _ => false,
    }
}

/// Whether a terminal is through with this sequence, or still waits for its end.
pub fn whole(sequence: &[u8]) -> bool {
    let read = as_read(sequence);
    let ends = |last: std::ops::RangeInclusive<u8>| {
        read.len() > 2 && read.last().is_some_and(|byte| last.contains(byte))
    };
    match read.get(1) {
        None => false,
        Some(b'[') => ends(0x40..=0x7e),
        Some(b']') => sequence.ends_with(b"\x07") || sequence.ends_with(b"\x1b\\"),
        Some(b'P' | b'_' | b'^' | b'X') => sequence.ends_with(b"\x1b\\"),
        Some(0x20..=0x2f) => ends(0x30..=0x7e),
        _ => true,
    }
}

/// The number of an `ESC ]` command: 52 for the clipboard, 9 for a notification.
pub fn command_number(sequence: &[u8]) -> Option<u32> {
    let sequence = as_read(sequence);
    if sequence.get(1) != Some(&b']') {
        return None;
    }
    std::str::from_utf8(parts(&sequence).next()?).ok()?.parse().ok()
}

/// The sequence as a terminal reads it: without the bytes that it passes over, or obeys and
/// forgets, and without what ended a string.
fn as_read(sequence: &[u8]) -> Vec<u8> {
    let printable = |byte: &u8| (0x20..0x7f).contains(byte);
    let mut read = vec![0x1b];
    let mut rest = sequence.iter().copied().skip(1);
    let Some(kind) = rest.find(printable) else { return read };
    read.push(kind);
    if matches!(kind, b']' | b'P' | b'_' | b'^' | b'X') {
        // CAN, SUB, ESC and, for `ESC ]`, BEL end a string, and the terminal then acts on it.
        let body = rest.take_while(|byte| {
            !(matches!(byte, 0x18 | 0x1a | 0x1b) || kind == b']' && *byte == 0x07)
        });
        read.extend(body.filter(|&byte| byte >= 0x20 && byte != 0x7f));
    } else {
        read.extend(rest.filter(printable));
    }
    read
}

/// What `;` separates in an `ESC ]` command.
fn parts(sequence: &[u8]) -> impl Iterator<Item = &[u8]> {
    sequence[2..].split(|&byte| byte == b';')
}

fn control_asks(control: &Control) -> bool {
    match (control.private, control.inter, control.last) {
        // Device attributes, status reports, mode queries, version, keyboard flags.
        // Parameters of the terminal, and the checksum of a part of the screen.
        (None, b"", b'x') | (_, b"*", b'y') => true,
        // A terminal looks only at the first mark before the `c`.
        (None | Some(b'>' | b'='), _, b'c') => true,
        (None | Some(b'?'), b"", b'n') => true,
        (_, b"$", b'p') => true,
        (Some(b'>'), b"", b'q') => true,
        (Some(b'?'), b"", b'u' | b'S') => true,
        // Reports about the window.
        (None, b"", b't') => matches!(control.number(0), 11 | 13..=16 | 18..=21),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_question_is_told_from_the_rest() {
        for question in [
            "\x1b[c",
            "\x1b[>0c",
            "\x1b[6n",
            "\x1b[?2004$p",
            "\x1b[>q",
            "\x1b[?u",
            "\x1b[18t",
            "\x1b]11;?\x1b\\",
            "\x1b]4;1;?\x07",
            "\x1b]52;c;?\x07",
            "\x1bP+q544e\x1b\\",
            "\x1bZ",
            "\x1b]1337;Capabilities\x07",
            "\x1b]1337Capabilities\x07",
            "\x1b[\r18t",
            "\x1b[6\x00n",
            "\x1b\x00[6n",
            "\x1b\x7f\r[c",
            "\x1b[>'c",
            "\x1b[8$\u{fffd}\u{fffd}p",
            "\x1b]11;?\x1a",
            "\x1b]11;?\x18",
            "\x1b]11;?\x17\x1b\\",
            "\x1b]1\x001;\x00?\x07",
            "\x1bP\x00$qm\x1b\\",
            "\x1bP\x07$qm\x1b\\",
            "\x1b[x",
            "\x1b[1;1;1;1;24;80*y",
        ] {
            assert!(asks(question.as_bytes()), "{question:?}");
        }
        for other in ["\x1b[1m", "\x1b[2 q", "\x1b]0;title\x07", "\x1b]52;c;aGk=\x07", "\x1b(B"] {
            assert!(!asks(other.as_bytes()), "{other:?}");
        }
        for (sequence, through) in [
            ("\x1b[1m", true),
            ("\x1b\x00[1m", true),
            ("\x1b\x00[", false),
            ("\x1b[1", false),
            ("\x1b]0;t\x07", true),
            ("\x1b]0;t", false),
            ("\x1bPx\x07", false),
            ("\x1b(B", true),
            ("\x1b(", false),
            ("\x1b7", true),
            ("\x1b", false),
        ] {
            assert_eq!(whole(sequence.as_bytes()), through, "{sequence:?}");
        }
        assert_eq!(command_number(b"\x1b]52;c;aGk=\x07"), Some(52));
        assert_eq!(command_number(b"\x1b]9;done\x1b\\"), Some(9));
        assert_eq!(command_number(b"\x1b[9m"), None);
    }
}
