// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Everything `kr` keeps is in one folder that only this person can read.

use std::path::PathBuf;

/// `~/.kalareach`. Tests set `KR_HOME` to a folder of their own.
pub fn root() -> PathBuf {
    if let Some(home) = std::env::var_os("KR_HOME") {
        return home.into();
    }
    std::env::home_dir().unwrap_or_else(|| PathBuf::from("/")).join(".kalareach")
}

/// Sockets. Short names, because a Unix socket path has about 100 characters at most.
pub fn run() -> PathBuf {
    root().join("run")
}

/// Where the command and the agents' hooks reach the main process.
pub fn main_socket() -> PathBuf {
    run().join("main")
}

/// Where everybody reaches the holder of one session.
pub fn session_socket(session: &str) -> PathBuf {
    run().join("s").join(session)
}

pub fn versions() -> PathBuf {
    root().join("versions")
}

/// The one path that never changes: start files, services and hooks point here.
pub fn bin() -> PathBuf {
    root().join("bin").join(if cfg!(windows) { "kr.exe" } else { "kr" })
}

pub fn machine_key() -> PathBuf {
    root().join("machine.key")
}

/// The phones that may connect.
pub fn phones() -> PathBuf {
    root().join("phones.json")
}

pub fn settings() -> PathBuf {
    root().join("settings.json")
}

/// Open sessions and their folders, for after a reboot.
pub fn sessions() -> PathBuf {
    root().join("sessions.json")
}

pub fn log() -> PathBuf {
    root().join("kr.log")
}
