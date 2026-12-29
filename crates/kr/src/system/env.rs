// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The environment of a new terminal window. The main process has what the service manager gave
//! it, or what the shell that started it had. A login shell adds the rest.

use crate::paths;
use std::ffi::OsString;
use std::process::Command;

/// What a program needs to show something on the screen. A Linux desktop tells the person's
/// systemd about these when somebody logs in, often after the main process has started.
const SCREEN: [&str; 7] = [
    "WAYLAND_DISPLAY",
    "DISPLAY",
    "XAUTHORITY",
    "XDG_CURRENT_DESKTOP",
    "XDG_SESSION_TYPE",
    "XDG_SESSION_DESKTOP",
    "DESKTOP_SESSION",
];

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
    for (name, value) in screen() {
        set(&name, value.into());
    }
    set("TERM", "xterm-256color".into());
    set("COLORTERM", "truecolor".into());
    set("HOME", paths::home().into());
    set("SHELL", super::login_shell().into());
    if ["LANG", "LC_ALL", "LC_CTYPE"].iter().all(|name| std::env::var_os(name).is_none()) {
        set("LANG", if cfg!(target_os = "macos") { "en_US.UTF-8" } else { "C.UTF-8" }.into());
    }
    environment
}

fn screen() -> Vec<(String, String)> {
    if !cfg!(target_os = "linux") {
        return Vec::new();
    }
    let shown = Command::new("systemctl").args(["--user", "show-environment"]).output();
    let shown = shown.map(|out| String::from_utf8_lossy(&out.stdout).into_owned());
    shown
        .unwrap_or_default()
        .lines()
        .filter_map(|line| line.split_once('='))
        .filter(|(name, _)| SCREEN.contains(name))
        .map(|(name, value)| (name.to_owned(), value.to_owned()))
        .collect()
}
