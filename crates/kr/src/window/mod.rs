// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! A session in a terminal window at the desk. Raw bytes both ways, straight to the holder.
//!
//! - `kr` on its own: a new session here, until it ends.
//! - `kr new`: starts a session and prints its name, for the lines in the shells' start files.
//! - `kr window <session>`: shows one, for the same lines and for windows that `kr` opens.

#[cfg_attr(windows, allow(dead_code))]
mod history;
#[cfg_attr(windows, allow(dead_code))]
mod modes;
#[cfg_attr(windows, allow(dead_code))]
mod replies;
#[cfg_attr(windows, allow(dead_code))]
mod seq;

#[cfg(unix)]
mod record;
#[cfg(unix)]
mod show;
#[cfg(unix)]
mod tty;
#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub use unix::{here, inside, new, open, run};

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::{here, inside, new, open, run};

/// What `kr window` exits with when its session has ended or was closed. The lines in the shells'
/// start files close the window then. Anything else leaves the person a normal prompt.
pub const ENDED: u8 = 93;
