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

pub use client::{Client, Closed, Desk, From, News, Screen, Typed, TypedIf, forget};
#[cfg(unix)]
pub use kr_hold::user;
pub use kr_hold::{If, Program, Reads, Start, Started, new_id, run, started};

use std::ffi::OsString;
use std::io;

/// Starts a holder and returns once it listens. It blocks, so give it a thread.
pub fn start(start: &Start) -> io::Result<Started> {
    let mut start = start.clone();
    load_plugin(&mut start.env);
    #[cfg(windows)]
    shims_first(&mut start.env);
    shell::describe(&mut start);
    kr_hold::start(&start)
}

/// `codex` in any shell of a session is ours. The Unix shells' own lines see to that, and on Windows
/// a `cmd` has none.
#[cfg(windows)]
fn shims_first(env: &mut Vec<(OsString, OsString)>) {
    let ours = crate::paths::root().join("shims");
    let at = env.iter().position(|(name, _)| name.eq_ignore_ascii_case("PATH"));
    let old = at.map(|at| env.remove(at).1).unwrap_or_default();
    let theirs = std::env::split_paths(&old).filter(|dir| *dir != ours);
    let all: Vec<_> = std::iter::once(ours.clone()).chain(theirs).collect();
    env.push(("Path".into(), std::env::join_paths(all).unwrap_or(old)));
}

/// Every `claude` that is started in a session loads our plugin, beside the person's own.
fn load_plugin(env: &mut Vec<(OsString, OsString)>) {
    const NAME: &str = "CLAUDE_CODE_PLUGIN_DIRS";
    let ours = crate::paths::root().join("claude-plugin");
    let at = env.iter().position(|(name, _)| name == NAME);
    let old = at.map(|at| env.remove(at).1).unwrap_or_default();
    let theirs =
        std::env::split_paths(&old).filter(|dir| *dir != ours && !dir.as_os_str().is_empty());
    let all: Vec<_> = theirs.chain([ours.clone()]).collect();
    if let Ok(all) = std::env::join_paths(all) {
        env.push((NAME.into(), all));
    }
}
