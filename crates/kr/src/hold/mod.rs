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
    with_our_folders(&mut start.env);
    shell::describe(&mut start);
    kr_hold::start(&start)
}

/// A command that we stand in for is ours in any shell of a session. Where a shell has no lines of
/// ours that see to that, this folder comes first. And `kr` itself is at the end: Windows gives the
/// person's new Path only to programs that start later, so a window from before the install has none.
#[cfg(windows)]
fn with_our_folders(env: &mut Vec<(OsString, OsString)>) {
    let ours = crate::paths::root().join("shims");
    let at = env.iter().position(|(name, _)| name.eq_ignore_ascii_case("PATH"));
    let old = at.map(|at| env.remove(at).1).unwrap_or_default();
    let theirs = std::env::split_paths(&old).filter(|dir| *dir != ours);
    let mut all: Vec<_> = std::iter::once(ours.clone()).chain(theirs).collect();
    let kr = crate::paths::bin();
    if let Some(folder) = kr.parent()
        && !all.iter().any(|dir| dir.as_os_str().eq_ignore_ascii_case(folder))
    {
        all.push(folder.to_owned());
    }
    env.push(("Path".into(), std::env::join_paths(all).unwrap_or(old)));
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn a_session_finds_kr_also_where_its_window_is_older_than_the_install() {
        let kr = crate::paths::bin().parent().unwrap().display().to_string();
        let shims = crate::paths::root().join("shims").display().to_string();
        let path = |before: &str| {
            let mut env = vec![("PATH".into(), before.into())];
            with_our_folders(&mut env);
            assert_eq!(env.len(), 1);
            env.remove(0).1.into_string().unwrap()
        };
        assert_eq!(path(r"C:\Windows"), format!(r"{shims};C:\Windows;{kr}"));
        let there = format!(r"{};C:\Windows", kr.to_uppercase());
        assert_eq!(path(&there), format!("{shims};{there}"), "once is enough");
    }
}
