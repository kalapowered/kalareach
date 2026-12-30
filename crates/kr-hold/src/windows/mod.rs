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

use std::ffi::OsString;
use std::path::PathBuf;

/// The person as Windows has them.
pub struct User {
    pub name: OsString,
    pub home: PathBuf,
    pub shell: PathBuf,
}

pub fn user() -> Option<User> {
    Some(User {
        name: std::env::var_os("USERNAME")?,
        home: std::env::home_dir()?,
        shell: powershell(),
    })
}

/// When a process started, as [`crate::proto::Program`] has it. Nothing for one that isn't there.
pub fn started(pid: u32) -> Option<u64> {
    Some(console::started(pid)).filter(|&at| at != 0)
}

/// PowerShell 7 where it is installed, otherwise the one that is part of Windows.
pub fn powershell() -> PathBuf {
    let seven = std::env::var_os("ProgramFiles")
        .map(|folder| PathBuf::from(folder).join(r"PowerShell\7\pwsh.exe"));
    let found = std::env::var_os("PATH").and_then(|path| {
        std::env::split_paths(&path)
            .map(|folder| folder.join("pwsh.exe"))
            .find(|file| file.is_file())
    });
    let windows =
        std::env::var_os("SystemRoot").map_or_else(|| r"C:\Windows".into(), PathBuf::from);
    seven
        .filter(|file| file.is_file())
        .or(found)
        .unwrap_or_else(|| windows.join(r"System32\WindowsPowerShell\v1.0\powershell.exe"))
}
