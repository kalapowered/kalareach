// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! A terminal emulator that follows a session: snapshots as escape sequences, the marks in the
//! output, the text of a command's output, and the text on a full screen.

mod keys;
mod view;

pub use keys::key_bytes;
pub use view::{Mark, Marked, View, settle};
