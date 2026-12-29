// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

use kr_wire::TermSize;

/// Something in the output that isn't text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Mark {
    /// The shell is about to draw its prompt (OSC 133 A).
    Prompt,
    /// The prompt is there and the person can type (OSC 133 B).
    Ready,
    /// A command starts, with its line if the shell gave it (OSC 133 C).
    Started {
        line: Option<String>,
    },
    /// The command ended (OSC 133 D).
    Ended {
        exit: Option<i32>,
    },
    /// The shell is in this folder now (OSC 7).
    Folder(String),
    Title(String),
    Bell,
    /// A full-screen program came (`true`) or went.
    FullScreen(bool),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Marked {
    /// Offset of the first byte after the mark.
    pub at: u64,
    pub mark: Mark,
}

/// Follows one session's output.
pub struct View {}

impl View {
    pub fn new(_size: TermSize, _offset: u64) -> View {
        View {}
    }

    /// Goes on from a snapshot that an earlier main process left.
    pub fn restore(_size: TermSize, _offset: u64, _snapshot: &[u8]) -> View {
        View {}
    }

    pub fn size(&mut self, _size: TermSize) {}

    /// Takes the next output and says which marks were in it.
    pub fn output(&mut self, _bytes: &[u8]) -> Vec<Marked> {
        Vec::new()
    }

    /// The next byte that it needs.
    pub fn offset(&self) -> u64 {
        0
    }

    /// Escape sequences that draw the scrollback and the screen in an empty terminal, and set the
    /// modes that the program in it uses.
    pub fn snapshot(&self) -> Vec<u8> {
        Vec::new()
    }

    /// What to type back for the queries in the last output (cursor position, colours, device).
    /// The session's task sends it only when no window is there to answer.
    pub fn replies(&mut self) -> Vec<u8> {
        Vec::new()
    }

    pub fn app_cursor(&self) -> bool {
        false
    }

    pub fn full_screen(&self) -> bool {
        false
    }

    /// The rows on the screen, as text with colours and weight (SGR) and nothing else.
    pub fn rows(&self) -> Vec<String> {
        Vec::new()
    }

    /// Row and column, from zero.
    pub fn cursor(&self) -> (u16, u16) {
        (0, 0)
    }
}

/// What a command's raw output looks like when it is done: carriage returns, backspaces, cursor
/// moves and progress bars applied, colours kept.
pub fn settle(_raw: &[u8], _cols: u16) -> String {
    String::new()
}
