// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Which sequences ask a terminal something. Its answer arrives at the program as typing, so only
//! one terminal may ever see the question.

use super::cut::Control;

/// Whether drawing this sequence makes a terminal answer.
pub fn asks(sequence: &[u8]) -> bool {
    match sequence.get(1) {
        Some(b'[') => {
            // A terminal obeys a control byte inside a sequence and goes on with the sequence.
            let bytes = sequence.iter().enumerate();
            let whole: Vec<u8> = bytes
                .filter(|&(at, &byte)| at == 0 || (byte >= 0x20 && byte != 0x7f))
                .map(|(_, &byte)| byte)
                .collect();
            Control::of(&whole).is_some_and(|control| control_asks(&control))
        }
        // Colour and clipboard queries.
        Some(b']') => parts(sequence).skip(1).any(|part| part == b"?"),
        // Capability and setting queries, and graphics queries.
        Some(b'P') => sequence[2..].starts_with(b"+q") || sequence[2..].starts_with(b"$q"),
        Some(b'_') => sequence.windows(4).any(|part| part == b"a=q," || part == b"a=q;"),
        Some(b'Z') => true,
        _ => false,
    }
}

/// The number of an `ESC ]` command: 52 for the clipboard, 9 for a notification.
pub fn command_number(sequence: &[u8]) -> Option<u32> {
    if sequence.get(1) != Some(&b']') {
        return None;
    }
    std::str::from_utf8(parts(sequence).next()?).ok()?.parse().ok()
}

/// What `;` separates in an `ESC ]` command.
fn parts(sequence: &[u8]) -> impl Iterator<Item = &[u8]> {
    let body = &sequence[2..];
    let body = body.strip_suffix(b"\x07").or_else(|| body.strip_suffix(b"\x1b\\")).unwrap_or(body);
    body.split(|&byte| byte == b';')
}

fn control_asks(control: &Control) -> bool {
    match (control.private, control.inter, control.last) {
        // Device attributes, status reports, mode queries, version, keyboard flags.
        (None | Some(b'>' | b'='), b"", b'c') => true,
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
            "\x1b[\r18t",
            "\x1b[6\x00n",
        ] {
            assert!(asks(question.as_bytes()), "{question:?}");
        }
        for other in ["\x1b[1m", "\x1b[2 q", "\x1b]0;title\x07", "\x1b]52;c;aGk=\x07", "\x1b(B"] {
            assert!(!asks(other.as_bytes()), "{other:?}");
        }
        assert_eq!(command_number(b"\x1b]52;c;aGk=\x07"), Some(52));
        assert_eq!(command_number(b"\x1b]9;done\x1b\\"), Some(9));
        assert_eq!(command_number(b"\x1b[9m"), None);
    }
}
