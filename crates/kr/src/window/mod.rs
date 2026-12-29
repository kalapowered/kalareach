// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! A session in a terminal window at the desk. Raw bytes both ways, straight to the holder.
//!
//! - `kr` on its own: a new session here, until it ends.
//! - `kr new`: starts a session and prints its name, for the lines in the shells' start files.
//! - `kr window <session>`: shows one, for windows that `kr` opens. The lines in a start file say
//!   the same with `KR_WINDOW` and no arguments.

#[cfg_attr(windows, allow(dead_code))]
mod history;
#[cfg_attr(windows, allow(dead_code))]
mod modes;
#[cfg_attr(windows, allow(dead_code))]
mod replies;

#[cfg(target_os = "macos")]
mod close;
#[cfg(unix)]
mod fit;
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

/// What the lines in a start file left in the environment, as arguments of `kr window`. They run
/// `kr` under the shell's own name and without arguments.
pub fn from_lines() -> Option<Vec<String>> {
    let take = |name: &str| {
        let value = std::env::var(name).ok();
        // SAFETY: this runs before there is a second thread.
        unsafe { std::env::remove_var(name) };
        value.filter(|value| !value.is_empty())
    };
    let (session, back, login) = (take("KR_WINDOW"), take("KR_BACK"), take("KR_LOGIN"));
    let mut args = vec![session?];
    #[cfg(target_os = "macos")]
    close::reap_inherited();
    if let Some(back) = back {
        args.extend(["--back".to_owned(), back]);
    }
    args.extend(login.map(|_| "--login".to_owned()));
    Some(args)
}
