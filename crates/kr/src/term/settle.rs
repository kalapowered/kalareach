// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The text of a command's output as a person saw it: carriage returns, backspaces, cursor moves and
//! progress bars applied, colours kept.

use super::draw;
use super::emu::Emulator;
use kr_wire::TermSize;

/// Programs move the cursor up over their own progress bars, so it has to be taller than they are.
const ROWS: u16 = 200;

/// Takes a command's output as it comes.
pub struct Settler {
    emulator: Emulator,
    cols: u16,
}

impl Settler {
    pub fn new(cols: u16) -> Settler {
        let emulator = Emulator::new(TermSize { cols, rows: ROWS }, |_| 5000);
        Settler { emulator, cols }
    }

    pub fn feed(&mut self, bytes: &[u8]) {
        self.emulator.feed(bytes);
    }

    pub fn resize(&mut self, cols: u16) {
        if cols != self.cols {
            self.cols = cols;
            self.emulator.resize(TermSize { cols, rows: ROWS });
        }
    }

    /// The last `most` lines, and whether there is more above them.
    pub fn tail(&mut self, most: usize) -> (String, bool) {
        let (lines, more) = self.emulator.with_primary(|grid, _| draw::lines(grid, most));
        (lines.join("\n"), more)
    }
}

/// What a command's raw output looks like when it is done.
pub fn settle(raw: &[u8], cols: u16) -> String {
    let mut settler = Settler::new(cols);
    settler.feed(raw);
    settler.tail(usize::MAX).0
}
