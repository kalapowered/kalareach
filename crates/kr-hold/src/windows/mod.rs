// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Windows: the pseudoconsole, the named pipe, the processes.
//!
//! - `pipe.rs`: named pipes that only this person can open, in place of Unix sockets.
//! - `conpty.rs`: the pseudoconsole and the shell in it.
//! - `console.rs`: which processes use a console, and which of them is in front.
//! - `spawn.rs`: processes that don't belong to whoever starts them.

pub mod conpty;
pub mod console;
pub mod pipe;
mod run;
pub mod spawn;
mod start;
pub mod sys;

pub use run::run;
pub use start::start;

/// When a process started, as [`crate::proto::Program`] has it. Nothing for one that isn't there.
pub fn started(pid: u32) -> Option<u64> {
    Some(console::started(pid)).filter(|&at| at != 0)
}
