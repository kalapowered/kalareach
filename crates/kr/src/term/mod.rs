// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! A terminal emulator that follows a session: snapshots as escape sequences, the marks in the
//! output, the text of a command's output, and the text on a full screen.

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

pub use asked::{Asked, Seen, asked, read_as_line};
pub use contain::{abort_unless_contained, is_contained, set_hook};
pub use keys::key_bytes;
pub use marks::{Gift, Mark, Marked};
pub use settle::{Settler, settle};
pub use view::View;
