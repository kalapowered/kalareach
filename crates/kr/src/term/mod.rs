// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! A terminal emulator that follows a session: snapshots as escape sequences, the marks in the
//! output, the text of a command's output, and the text on a full screen.

mod answers;
mod asked;
mod contain;
mod draw;
mod emu;
mod keys;
mod marks;
mod scan;
mod settle;
mod snapshot;
#[cfg(test)]
mod tests;
mod view;

pub use answers::asks_yes_or_no;
pub use asked::{Asked, Seen, asked, read_as_line};
pub use contain::{abort_unless_contained, is_contained, set_hook};
pub use keys::key_bytes;
pub use marks::{Gift, Mark, Marked};
pub use settle::{Place, Settler};
pub use view::View;

/// Undoes what an agent's screen switches on in the terminal, for a screen that we ended. Setting
/// the scroll region moves the cursor to the top, so the cursor is saved around that: the shell
/// would otherwise write its prompt over the first lines of the window.
pub const SCREEN_UNDO: &str = "\x1b[?1049l\x1b[<u\x1b[>4;0m\x1b[?2004l\x1b[?1004l\x1b[?1000l\x1b[?1002l\
\x1b[?1003l\x1b[?1006l\x1b[?1007l\x1b7\x1b[r\x1b8\x1b[0 q\x1b[?25h";
