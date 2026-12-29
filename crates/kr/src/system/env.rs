// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The environment of a new terminal window. The main process has what the service manager gave
//! it, or what the shell that started it had. A login shell adds the rest.

use crate::paths;
use std::ffi::OsString;

/// Names that belong to the program or the service that we run in, not to a new terminal. A name
/// that ends in an underscore stands for all that start with it.
const NOT_THEIRS: [&str; 13] = [
    "TERM",
    "SHLVL",
    "PWD",
    "OLDPWD",
    "_",
    "XPC_",
    "KR_",
    "NOTIFY_SOCKET",
    "INVOCATION_ID",
    "JOURNAL_STREAM",
    "SYSTEMD_EXEC_PID",
    "MANAGERPID",
    "MEMORY_PRESSURE_",
];

pub fn environment() -> Vec<(OsString, OsString)> {
    let mut environment: Vec<(OsString, OsString)> = std::env::vars_os()
        .filter(|(name, _)| {
            let name = name.to_string_lossy();
            // A home of its own for KalaReach has to reach what runs in the session.
            name == "KR_HOME"
                || !NOT_THEIRS.iter().any(|not| {
                    if not.len() > 1 && not.ends_with('_') {
                        name.starts_with(not)
                    } else {
                        name == *not
                    }
                })
        })
        .collect();
    let mut set = |name: &str, value: OsString| {
        environment.retain(|(old, _)| old != name);
        environment.push((name.into(), value));
    };
    set("TERM", "xterm-256color".into());
    set("COLORTERM", "truecolor".into());
    set("HOME", paths::home().into());
    set("SHELL", super::login_shell().into());
    if ["LANG", "LC_ALL", "LC_CTYPE"].iter().all(|name| std::env::var_os(name).is_none()) {
        set("LANG", if cfg!(target_os = "macos") { "en_US.UTF-8" } else { "C.UTF-8" }.into());
    }
    environment
}
