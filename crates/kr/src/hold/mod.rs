// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The holder: one small process per session that owns the terminal. The process itself, the
//! messages on its socket and the client of windows are in the `kr-hold` crate, which has no async
//! runtime because it must work with every later version of `kr`.
//!
//! - `client.rs`: how the main process talks to a holder.
//! - `shell.rs`: what a holder has to be told about its shell.

mod client;
mod shell;
#[cfg_attr(windows, path = "windows.rs")]
#[cfg_attr(unix, path = "unix.rs")]
mod transport;

pub use client::{Client, Closed, Desk, From, News, Screen, Typed, TypedIf, forget, greets};
#[cfg(unix)]
pub use kr_hold::user;
pub use kr_hold::{If, Program, Reads, Start, Started, new_id, run, started};

#[cfg(windows)]
use std::ffi::OsString;
use std::io;

/// Starts a holder and returns once it listens. It blocks, so give it a thread.
pub fn start(start: &Start) -> io::Result<Started> {
    let mut start = start.clone();
    crate::plugins::files::surround(&mut start.env);
    #[cfg(windows)]
    shims_first(&mut start.env);
    shell::describe(&mut start);
    kr_hold::start(&start)
}

/// A command that we stand in for is ours in any shell of a session. Where a shell has no lines of
/// ours that see to that, this folder comes first.
#[cfg(windows)]
fn shims_first(env: &mut Vec<(OsString, OsString)>) {
    let ours = crate::paths::root().join("shims");
    let at = env.iter().position(|(name, _)| name.eq_ignore_ascii_case("PATH"));
    let old = at.map(|at| env.remove(at).1).unwrap_or_default();
    let theirs = std::env::split_paths(&old).filter(|dir| *dir != ours);
    let all: Vec<_> = std::iter::once(ours.clone()).chain(theirs).collect();
    env.push(("Path".into(), std::env::join_paths(all).unwrap_or(old)));
}
