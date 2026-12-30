// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What `kr` and the apps' core both need to know about terminal output: where each escape sequence
//! starts and ends, and which of them would make a terminal that draws them do something.

mod cut;
mod ground;
mod query;
mod secret;

pub use cut::{Control, Cutter, LONGEST, Piece};
pub use ground::{dark, dark_answer, dark_variable};
pub use query::{asks, command_number, whole};
pub use secret::{asks_secret, names_secret, words};
