// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What the programs in the session have changed about the window's terminal, so that all of it,
//! and nothing else, can be put back when the window leaves.

use kr_vt::{Control, Cutter, Piece};
use std::collections::BTreeSet;

/// Modes that are off in a fresh terminal: cursor keys, reverse colours, origin, mouse, focus,
/// alternate screens, bracketed paste and newer ones.
const OFF: &[u32] = &[
    1, 5, 6, 9, 45, 47, 66, 1000, 1001, 1002, 1003, 1004, 1005, 1006, 1015, 1016, 1047, 1049, 2004,
    2026, 2031, 2048, 9001,
];
/// Modes that are on in a fresh terminal: wrapping and the cursor.
const ON: &[u32] = &[7, 25];

#[derive(Default)]
pub struct Modes {
    cutter: Cutter,
    changed: BTreeSet<u32>,
    /// Keyboard protocol levels pushed on the normal and on the alternate screen, and whether
    /// flags were set on them without a push.
    keys: [u32; 2],
    flags: [bool; 2],
    other_keys: bool,
    keypad: bool,
    cursor: bool,
    region: bool,
    insert: bool,
}

impl Modes {
    /// Looks at output on its way to the terminal.
    pub fn see(&mut self, output: &[u8]) {
        let mut cutter = std::mem::take(&mut self.cutter);
        cutter.feed(output, |piece| {
            if let Piece::Sequence(sequence) = piece {
                self.sequence(sequence);
            }
        });
        self.cutter = cutter;
    }

    pub fn alternate(&self) -> bool {
        [47, 1047, 1049].iter().any(|mode| self.changed.contains(mode))
    }

    /// True if the sequence set or reset a mode.
    fn sequence(&mut self, sequence: &[u8]) -> bool {
        match sequence {
            b"\x1b=" => self.keypad = true,
            b"\x1b>" => self.keypad = false,
            // A full reset puts everything back by itself.
            b"\x1bc" => *self = Modes::default(),
            _ => {}
        }
        let Some(control) = Control::of(sequence) else {
            return matches!(sequence, b"\x1b=" | b"\x1b>");
        };
        match (control.private, control.inter, control.last) {
            (Some(b'?'), b"", last @ (b'h' | b'l')) => {
                for mode in control.numbers() {
                    let changed = (OFF.contains(&mode) && last == b'h')
                        || (ON.contains(&mode) && last == b'l');
                    if changed {
                        self.changed.insert(mode);
                    } else {
                        self.changed.remove(&mode);
                    }
                }
            }
            (None, b"", last @ (b'h' | b'l')) if control.number(0) == 4 => {
                self.insert = last == b'h';
            }
            (Some(b'>'), b"", b'u') => self.keys[usize::from(self.alternate())] += 1,
            (Some(b'<'), b"", b'u') => {
                let screen = usize::from(self.alternate());
                self.keys[screen] = self.keys[screen].saturating_sub(control.number(0).max(1));
            }
            (Some(b'='), b"", b'u') => {
                let screen = usize::from(self.alternate());
                self.flags[screen] = control.number(0) != 0;
            }
            (Some(b'>'), b"", b'm') if control.number(0) == 4 => {
                self.other_keys = control.number(1) != 0;
            }
            (None, b" ", b'q') => self.cursor = control.number(0) != 0,
            (None, b"", b'r') => self.region = !control.params.is_empty(),
            _ => return false,
        }
        true
    }

    /// What to write so that the terminal is as it was.
    pub fn restore(&self) -> Vec<u8> {
        let mut out = Vec::new();
        // A sequence that was cut off would swallow what follows.
        if !self.cutter.held().is_empty() {
            out.extend(b"\x18");
        }
        out.extend(b"\x1b[m\x1b(B\x0f");
        if self.region {
            // Setting the region moves the cursor, so keep it where it is.
            out.extend(b"\x1b7\x1b[r\x1b8");
        }
        if self.insert {
            out.extend(b"\x1b[4l");
        }
        let alternate = self.alternate();
        // The keyboard levels belong to the screen that they were pushed on.
        if alternate {
            keyboard(&mut out, self.keys[1], self.flags[1]);
        }
        for &mode in &self.changed {
            if !matches!(mode, 47 | 1047 | 1049) {
                let set = if ON.contains(&mode) { 'h' } else { 'l' };
                out.extend(format!("\x1b[?{mode}{set}").bytes());
            }
        }
        for mode in [47, 1047, 1049] {
            if self.changed.contains(&mode) {
                out.extend(format!("\x1b[?{mode}l").bytes());
            }
        }
        keyboard(&mut out, self.keys[0], self.flags[0]);
        if self.other_keys {
            out.extend(b"\x1b[>4m");
        }
        if self.keypad {
            out.extend(b"\x1b>");
        }
        if self.cursor {
            out.extend(b"\x1b[0 q");
        }
        out
    }
}

/// The sequences in `output` that set modes, without the one that would move where the rows of a
/// screen are drawn (origin mode).
pub fn setting(output: &[u8]) -> Vec<u8> {
    let mut modes = Modes::default();
    let mut set = Vec::new();
    Cutter::default().feed(output, |piece| {
        if let Piece::Sequence(sequence) = piece
            && modes.sequence(sequence)
            && sequence != b"\x1b[?6h"
        {
            set.extend_from_slice(sequence);
        }
    });
    set
}

fn keyboard(out: &mut Vec<u8>, pushed: u32, set: bool) {
    if set {
        out.extend(b"\x1b[=0u");
    }
    if pushed > 0 {
        out.extend(format!("\x1b[<{pushed}u").bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn undoes_exactly_what_was_changed() {
        let mut modes = Modes::default();
        modes.see(b"\x1b[?2004h\x1b[?1049h\x1b[?25l\x1b[>1u\x1b[?1002;1006h\x1b=");
        modes.see(b"\x1b[?2004l");
        let want = "\x1b[m\x1b(B\x0f\x1b[<1u\x1b[?25h\x1b[?1002l\x1b[?1006l\x1b[?1049l\x1b>";
        assert_eq!(String::from_utf8_lossy(&modes.restore()), want);
        assert_eq!(Modes::default().restore(), b"\x1b[m\x1b(B\x0f");
    }
}
