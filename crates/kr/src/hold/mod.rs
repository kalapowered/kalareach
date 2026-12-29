// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The holder: one small process per session that owns the terminal. The process itself, the
//! messages on its socket and the client of windows are in the `kr-hold` crate, which has no async
//! runtime because it must work with every later version of `kr`.
//!
//! - `client.rs`: how the main process talks to a holder.

mod client;
#[cfg_attr(windows, path = "windows.rs")]
#[cfg_attr(unix, path = "unix.rs")]
mod transport;

pub use client::{Client, Closed, Desk, From, Info, News, Screen};
#[cfg(unix)]
pub use kr_hold::user;
pub use kr_hold::{Start, Started, new_id, run, start};
