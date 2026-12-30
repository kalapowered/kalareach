// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Two programs that every Windows has and that `kr` uses as tools. They are named here and nowhere
//! else: what they are to a person who types into them stands in their plugins.

/// Runs a script of ours, from Linux inside Windows.
#[cfg(target_os = "linux")]
pub const SCRIPTS: &str = r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe";

/// The smallest program that can hold a session.
#[cfg(windows)]
pub fn command_line() -> std::path::PathBuf {
    let windows = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    std::path::Path::new(&windows).join(r"System32\cmd.exe")
}
