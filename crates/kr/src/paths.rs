// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Everything `kr` keeps is in one folder that only this person can read.

use std::path::{Path, PathBuf};

/// `~/.kalareach`. Tests set `KR_HOME` to a folder of their own.
pub fn root() -> PathBuf {
    if let Some(home) = std::env::var_os("KR_HOME") {
        return home.into();
    }
    home().join(".kalareach")
}

/// The person's home folder.
pub fn home() -> PathBuf {
    std::env::home_dir().unwrap_or_else(|| PathBuf::from("/"))
}

/// Sockets. Short names, because a Unix socket path has about 100 characters at most.
pub fn run() -> PathBuf {
    root().join("run")
}

/// Where the command and the agents' hooks reach the main process.
pub fn main_socket() -> PathBuf {
    run().join("main")
}

/// Held by the one main process for as long as it lives.
pub fn main_lock() -> PathBuf {
    run().join("main.lock")
}

/// The sockets of the holders.
pub fn sockets() -> PathBuf {
    run().join("s")
}

/// Where everybody reaches the holder of one session.
pub fn session_socket(session: &str) -> PathBuf {
    sockets().join(session)
}

/// Where the program itself is, in `bin` and `versions`: on Windows the folder for the programs of
/// one person, elsewhere the root.
pub fn program_root() -> PathBuf {
    #[cfg(windows)]
    if std::env::var_os("KR_HOME").is_none()
        // Installs from before 30 December 2026 have the program in the root. Remove this once
        // none is left.
        && !root().join("versions").is_dir()
        && let Some(programs) = windows_program_root()
    {
        return programs;
    }
    root()
}

/// `%LOCALAPPDATA%\Programs\KalaReach`.
#[cfg(windows)]
pub fn windows_program_root() -> Option<PathBuf> {
    let local = std::env::var_os("LOCALAPPDATA")?;
    Some(PathBuf::from(local).join(r"Programs").join(kr_brand::NAME))
}

pub fn versions() -> PathBuf {
    program_root().join("versions")
}

/// The one path that never changes: start files, services and hooks point here.
pub fn bin() -> PathBuf {
    program_root().join("bin").join(if cfg!(windows) { "kr.exe" } else { "kr" })
}

/// What macOS starts at login: a copy of the installed program. macOS keeps what the person allowed,
/// their folders for one, by the place of the program that it started, with links followed. In
/// `versions` that place would be a new one after every update.
#[cfg(target_os = "macos")]
pub fn main_kr() -> PathBuf {
    program_root().join("main").join("kr")
}

/// The `kr` to start another `kr` with. The fixed path, or this one while there is none.
pub fn this_kr() -> PathBuf {
    let bin = bin();
    if bin.exists() { bin } else { std::env::current_exe().unwrap_or(bin) }
}

pub fn machine_key() -> PathBuf {
    root().join("machine.key")
}

/// The account that this computer is signed in to, with its sign-in token.
pub fn account() -> PathBuf {
    root().join("account.json")
}

/// The phones that may connect.
pub fn phones() -> PathBuf {
    root().join("phones.json")
}

pub fn settings() -> PathBuf {
    root().join("settings.json")
}

/// When somebody last brought a pairing code that was used.
pub fn used_code() -> PathBuf {
    root().join("used-code")
}

/// Open sessions and their folders, for after a reboot.
pub fn sessions() -> PathBuf {
    root().join("sessions.json")
}

/// The person's aliases, as the last shell that started knows them.
pub fn aliases() -> PathBuf {
    root().join("aliases.json")
}

/// The terminal app that `kr` was last run from, so that a new window opens in it.
pub fn terminal() -> PathBuf {
    root().join("terminal")
}

pub fn log() -> PathBuf {
    root().join("kr.log")
}

/// There while the person has KalaReach switched off.
pub fn off() -> PathBuf {
    root().join("off")
}

/// A path as people write it, with `~` for the home folder.
pub fn shown(path: &Path) -> String {
    // In parts, because a plugin names its files with `/` on Windows too.
    let path: PathBuf = path.components().collect();
    let home = std::env::home_dir().unwrap_or_default();
    match path.strip_prefix(&home) {
        Ok(rest) => format!("~{}{}", std::path::MAIN_SEPARATOR, rest.display()),
        Err(_) => path.display().to_string(),
    }
}

/// Why the system refused something, for the middle of a sentence and without its number.
pub fn reason(error: &std::io::Error) -> String {
    let text = error.to_string();
    text.split(" (os error").next().unwrap_or_default().trim_end_matches('.').to_owned()
}
