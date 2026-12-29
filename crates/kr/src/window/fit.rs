// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Somebody else may type, on a phone, and the session then takes that screen's size. This window
//! draws what fits of it, and draws the screen afresh when the size changes hands.

use super::modes;
use crate::term::View;
use kr_wire::TermSize;
use std::collections::VecDeque;
use std::time::Duration;

/// How many of its own sizes a window remembers. The holder says them back, some of them late.
const OWN: usize = 8;

#[derive(Default)]
pub struct Fit {
    /// The sizes that this window asked for.
    asked: VecDeque<TermSize>,
    /// The size of the session as last handled.
    session: Option<TermSize>,
    /// It was another one than this window's.
    other: bool,
}

impl Fit {
    pub fn asks(&mut self, size: TermSize) {
        self.asked.truncate(OWN - 1);
        self.asked.push_front(size);
    }

    /// The session has this size now, in a window of that size. True if the screen has to be drawn
    /// afresh.
    pub fn changed(&mut self, session: TermSize, window: TermSize) -> bool {
        if self.session.replace(session) == Some(session) {
            return false;
        }
        let other = session != window;
        if let Some(at) = self.asked.iter().position(|&size| size == session) {
            // The holder answers in order: sizes from before this one can't come back any more.
            self.asked.truncate(at + 1);
            // An old answer to a window that has been resized again since.
            if other {
                return false;
            }
        }
        std::mem::replace(&mut self.other, other) || other
    }
}

/// Lines that are wider than the window are cut off instead of wrapping into the next one.
pub fn wrapping(session: TermSize, window: TermSize) -> &'static [u8] {
    if session.cols > window.cols { b"\x1b[?7l" } else { b"\x1b[?7h" }
}

/// The screen of a session as far as it fits in this window, and the offset where the output goes
/// on. It starts with `undo`, which takes back the modes of the terminal, and sets those of the
/// session anew: what changed them may be in output that the window skips. Nothing if the main
/// process doesn't answer.
pub fn screen(
    session: &str,
    window: TermSize,
    undo: &[u8],
    within: Duration,
) -> Option<(u64, Vec<u8>)> {
    let (offset, size, snapshot) = crate::hub::client::snapshot(session, within)?;
    // Only for what it looks like, so no marks are read.
    let view = View::restore(size, offset, &snapshot, "");
    let (line, column) = view.cursor();
    // Of a taller screen, the part with the cursor.
    let top = (line + 1).saturating_sub(window.rows);
    let mut out = undo.to_vec();
    out.extend(modes::setting(&snapshot));
    out.extend(b"\x1b[m\x1b[?7l\x1b[H\x1b[2J");
    let rows = view.rows();
    for (at, row) in rows.iter().skip(top.into()).take(window.rows.into()).enumerate() {
        out.extend(format!("\x1b[{};1H{row}\x1b[m", at + 1).bytes());
    }
    let column = column.min(window.cols.saturating_sub(1));
    out.extend(format!("\x1b[{};{}H", line - top + 1, column + 1).bytes());
    out.extend(wrapping(size, window));
    Some((offset, out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draws_afresh_when_the_size_changes_hands() {
        let size = |cols| TermSize { cols, rows: 24 };
        let mut fit = Fit::default();
        fit.asks(size(100));
        assert!(!fit.changed(size(100), size(100)));
        // The person resizes the window twice and the first answer comes late.
        fit.asks(size(110));
        fit.asks(size(120));
        assert!(!fit.changed(size(110), size(120)));
        assert!(!fit.changed(size(120), size(120)));
        // A phone with a size that the window had before types, then the desk again.
        assert!(fit.changed(size(100), size(120)));
        assert!(fit.changed(size(120), size(120)));
        assert!(fit.changed(size(40), size(120)));
        assert!(!fit.changed(size(40), size(120)));
        assert!(fit.changed(size(120), size(120)));
    }
}
