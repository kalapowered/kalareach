// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Programs that every Windows or every Mac has and that `kr` uses as tools. They are named here and
//! nowhere else: what they are to a person who runs them stands in their plugins.

/// Runs a script of ours, from Linux inside Windows.
#[cfg(target_os = "linux")]
pub const SCRIPTS: &str = r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe";

/// The smallest program that can hold a session.
#[cfg(windows)]
pub fn command_line() -> std::path::PathBuf {
    let windows = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    std::path::Path::new(&windows).join(r"System32\cmd.exe")
}

/// Keeps a Mac awake for as long as it runs.
#[cfg(unix)]
pub const KEEPS_AWAKE: &str = "/usr/bin/caffeinate";

/// Runs AppleScript.
#[cfg(target_os = "macos")]
pub const APPLESCRIPT: &str = "/usr/bin/osascript";

/// Runs the file with which Terminal opens a window, whatever shell a person uses.
pub const TERMINAL_FILES: &str = "/bin/bash";
