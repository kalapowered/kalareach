// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The start record of a session that starts from this process: its environment, its folder, its
//! shell and its terminal, so that the session is what this window would have been.

use super::tty;
#[cfg(unix)]
use crate::hold;
use crate::hold::Start;
use crate::paths;
use std::ffi::OsString;
use std::path::PathBuf;

pub struct Wanted {
    pub session: String,
    /// The shell to run. Without it, the person's own.
    pub shell: Option<PathBuf>,
    pub login: bool,
    /// The lines in a start file asked, so the new shell stands in for the one that runs them.
    pub from_lines: bool,
    pub folder: Option<PathBuf>,
}

pub fn record(wanted: &Wanted) -> Start {
    // Windows takes no account of the case of a name.
    let ours = |name: &OsString| {
        name.eq_ignore_ascii_case("KR_SESSION") || name.eq_ignore_ascii_case("KR_TTY")
    };
    let mut env: Vec<(OsString, OsString)> =
        std::env::vars_os().filter(|(name, _)| !ours(name)).collect();
    if wanted.from_lines {
        // The shell in the session is not one level deeper than the one that it stands in for.
        let level = env.iter_mut().find(|(name, _)| name == "SHLVL");
        if let Some((_, value)) = level
            && let Some(level) = value.to_str().and_then(|level| level.parse::<u32>().ok())
        {
            *value = level.saturating_sub(1).to_string().into();
        }
    }
    let shell = wanted.shell.clone().filter(|shell| shell.is_file()).unwrap_or_else(own_shell);
    let folder = wanted.folder.clone().or_else(|| std::env::current_dir().ok());
    let folder = folder.unwrap_or_else(|| if cfg!(windows) { r"C:\" } else { "/" }.into());
    let socket = paths::session_socket(&wanted.session);
    let mut start = Start::new(&wanted.session, socket, shell, folder, env);
    start.login = wanted.login;
    if let Some((size, pixels)) = tty::size() {
        (start.size, start.pixels) = (size, pixels);
    }
    start.termios = tty::settings();
    start
}

/// The shell that `kr` was typed into, so that the session is more of the same.
#[cfg(windows)]
fn own_shell() -> PathBuf {
    crate::system::parent_shell().unwrap_or_else(crate::system::login_shell)
}

#[cfg(unix)]
fn own_shell() -> PathBuf {
    let named = std::env::var_os("SHELL").map(PathBuf::from);
    let listed = hold::user().map(|user| user.shell);
    [named, listed]
        .into_iter()
        .flatten()
        .find(|shell| shell.is_absolute() && shell.is_file())
        .unwrap_or_else(|| "/bin/sh".into())
}
