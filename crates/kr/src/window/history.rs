// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Draws output from before the window was there. It must look as it did and do nothing: no
//! question may be asked of the terminal again, or its answer would arrive as typing, and no bell,
//! notification or clipboard write may happen a second time.

use super::seq::{Control, Cutter, Piece};

/// Appends what of `output` may be drawn again.
pub fn redraw(cutter: &mut Cutter, output: &[u8], to: &mut Vec<u8>) {
    cutter.feed(output, |piece| match piece {
        // ENQ asks, BEL rings.
        Piece::Plain(bytes) => to.extend(bytes.iter().filter(|&&byte| byte != 5 && byte != 7)),
        Piece::Sequence(sequence) => {
            if !acts(sequence) {
                to.extend_from_slice(sequence);
            }
        }
    });
}

fn acts(sequence: &[u8]) -> bool {
    match sequence.get(1) {
        Some(b'[') => Control::of(sequence).is_some_and(|control| asks(&control)),
        Some(b']') => command(&sequence[2..]),
        // Capability and setting queries, and graphics queries.
        Some(b'P') => sequence[2..].starts_with(b"+q") || sequence[2..].starts_with(b"$q"),
        Some(b'_') => sequence.windows(4).any(|part| part == b"a=q," || part == b"a=q;"),
        Some(b'Z') => true,
        _ => false,
    }
}

fn asks(control: &Control) -> bool {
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

/// An `ESC ]` command: colour queries, the clipboard, notifications.
fn command(body: &[u8]) -> bool {
    let body = body.strip_suffix(b"\x07").or_else(|| body.strip_suffix(b"\x1b\\")).unwrap_or(body);
    let mut parts = body.split(|&byte| byte == b';');
    match parts.next() {
        Some(b"52" | b"9" | b"99" | b"777") => true,
        _ => parts.any(|part| part == b"?"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draws_everything_but_what_would_answer_or_act() {
        let output = "\x1b[1mhi\x07\x1b[c\x1b[>0c\x1b[6n\x1b[?2004$p\x1b[>q\x1b[?u\x1b[18t\
            \x1b]11;?\x1b\\\x1b]4;1;?\x07\x1b]52;c;aGk=\x07\x1bP+q544e\x1b\\\
            \x1b]0;title\x07\x1b]8;;http://x\x1b\\\x1b[?25l\x1b[2 q\r\n";
        let mut drawn = Vec::new();
        redraw(&mut Cutter::default(), output.as_bytes(), &mut drawn);
        let want = "\x1b[1mhi\x1b]0;title\x07\x1b]8;;http://x\x1b\\\x1b[?25l\x1b[2 q\r\n";
        assert_eq!(String::from_utf8_lossy(&drawn), want);
    }
}
