// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The text of a command's output as a person saw it: carriage returns, backspaces, cursor moves and
//! progress bars applied, colours kept.

use super::contain::contained;
use super::draw;
use super::emu::Emulator;
use super::scan::{Found, Scanner, Sequence};
use alacritty_terminal::grid::Dimensions;
use kr_wire::TermSize;
use serde::{Deserialize, Serialize};

/// Programs move the cursor up over their own progress bars, so it has to be taller than they are.
const ROWS: u16 = 200;
/// The most lines of a command's output that are kept.
const HISTORY: usize = 5000;

/// Where on its screen a command's output begins: the screen's height, and the row from zero.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Place {
    pub rows: u16,
    pub row: u16,
}

/// Takes a command's output as it comes.
pub struct Settler {
    emulator: Emulator,
    scanner: Scanner,
    found: Vec<Found>,
    cols: u16,
    place: Option<Place>,
}

impl Settler {
    pub fn new(cols: u16) -> Settler {
        Settler::at(cols, None)
    }

    /// With a `place`, as the output looked on that screen from that row on. The console on Windows
    /// puts some of what it prints by row and column of its screen, such as what is typed at a
    /// program's question: read from another row, that lands rows away from the question.
    pub fn at(cols: u16, place: Option<Place>) -> Settler {
        let rows = place.map_or(ROWS, |place| place.rows);
        let emulator = Emulator::new(TermSize { cols, rows }, |_| HISTORY);
        let mut settler =
            Settler { emulator, scanner: Scanner::new(0), found: Vec::new(), cols, place };
        settler.start();
        settler
    }

    /// Puts the cursor where the output begins.
    fn start(&mut self) {
        if let Some(place) = self.place {
            self.emulator.feed(format!("\x1b[{};1H", place.row + 1).as_bytes());
        }
    }

    pub fn place(&self) -> Option<Place> {
        self.place
    }

    pub fn cols(&self) -> u16 {
        self.cols
    }

    /// As new, but keeping the rows that it has made.
    pub fn clear(&mut self) {
        self.scanner = Scanner::new(0);
        self.found.clear();
        let reset = || {
            self.emulator.unmute();
            // Out of any sequence that was half there, then the terminal's own reset.
            self.emulator.feed(b"\x18\x1bc");
            // What it would have answered to the output is for nobody.
            self.emulator.answers(&mut Vec::new());
        };
        if contained(reset).is_none() {
            self.start_over();
        }
        self.start();
    }

    pub fn feed(&mut self, bytes: &[u8]) {
        if contained(|| self.take(bytes)).is_none() {
            self.start_over();
        }
    }

    fn take(&mut self, bytes: &[u8]) {
        let base = self.scanner.consumed();
        self.scanner.scan(bytes, &mut self.found);
        let mut fed = 0;
        for Found { from, at, what } in self.found.drain(..) {
            let until = match what {
                Sequence::Mute | Sequence::Unmute => at,
                Sequence::Skip => from,
                Sequence::Cancel => at - 1,
                _ => continue,
            };
            let end = (until.saturating_sub(base) as usize).max(fed);
            self.emulator.feed(&bytes[fed..end]);
            fed = end;
            match what {
                Sequence::Skip => fed = fed.max(at.saturating_sub(base) as usize),
                Sequence::Cancel => {
                    self.emulator.feed(b"\x18");
                    fed = at.saturating_sub(base) as usize;
                }
                Sequence::Mute => self.emulator.mute(),
                _ => {
                    self.emulator.unmute();
                    // The `ESC` that ended a string came with the bytes before.
                    if at < base {
                        self.emulator.feed(b"\x1b");
                    }
                }
            }
        }
        self.emulator.feed(&bytes[fed..]);
    }

    /// A new emulator in place of one that panicked: what it had is lost.
    fn start_over(&mut self) {
        *self = Settler::at(self.cols, self.place);
    }

    /// The last `most` lines, and whether there is more above them.
    pub fn tail(&mut self, most: usize) -> (String, bool) {
        let above = self.place.map_or(0, |place| place.row.into());
        let read = || {
            self.emulator.with_primary(|grid, _| {
                let (lines, more) = draw::lines(grid, most, above);
                (lines, more || grid.history_size() >= HISTORY)
            })
        };
        let Some((lines, more)) = contained(read) else {
            self.start_over();
            return (String::new(), true);
        };
        (lines.join("\n"), more)
    }
}

/// What a command's raw output looks like when it is done.
pub fn settle(raw: &[u8], cols: u16) -> String {
    let mut settler = Settler::new(cols);
    settler.feed(raw);
    settler.tail(usize::MAX).0
}
