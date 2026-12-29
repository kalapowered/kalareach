// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Draws output from before the window was there. It must look as it did and do nothing: no
//! question may be asked of the terminal again, or its answer would arrive as typing, and no bell,
//! notification or clipboard write may happen a second time.

use kr_vt::{Cutter, Piece, asks, command_number};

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

/// A question, or a command that writes the clipboard or raises a notification.
fn acts(sequence: &[u8]) -> bool {
    asks(sequence) || matches!(command_number(sequence), Some(52 | 9 | 99 | 777))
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
