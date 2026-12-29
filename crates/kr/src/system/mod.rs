// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What differs between macOS, Linux and Windows.

use kr_wire::Os;
use std::path::{Path, PathBuf};

/// A program that runs in front of a terminal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Program {
    pub pid: u32,
    /// Its command without the folder: "claude", also when node runs it.
    pub name: String,
    pub path: PathBuf,
    pub args: Vec<String>,
}

/// The program that leads this process group.
pub fn program(_front: u32) -> Option<Program> {
    None
}

/// The folder that a process is in.
pub fn folder_of(_pid: u32) -> Option<PathBuf> {
    None
}

/// The person's own shell.
pub fn login_shell() -> PathBuf {
    PathBuf::new()
}

/// Opens a terminal window on this machine's screen that shows a session, in the terminal app that
/// the person uses.
pub fn open_window(_session: &str) -> anyhow::Result<()> {
    anyhow::bail!("not built yet")
}

/// Somebody is logged in at a screen, so `open_window` can work.
pub fn can_open_windows() -> bool {
    false
}

/// Starts the main process at login and keeps it running.
pub fn install_service() -> anyhow::Result<()> {
    anyhow::bail!("not built yet")
}

pub fn remove_service() -> anyhow::Result<()> {
    anyhow::bail!("not built yet")
}

/// Starts the main process if it isn't running.
pub fn ensure_main() -> anyhow::Result<()> {
    anyhow::bail!("not built yet")
}

/// Keeps the machine awake while this is alive.
pub struct Awake {}

pub fn keep_awake(_on_battery: bool) -> Option<Awake> {
    None
}

pub fn os() -> Os {
    if cfg!(target_os = "macos") {
        Os::Mac
    } else if cfg!(windows) {
        Os::Windows
    } else {
        Os::Linux
    }
}

/// "Riley's Mac mini", or the host name.
pub fn machine_name() -> String {
    String::new()
}

/// "macOS 27.2.1".
pub fn system_version() -> String {
    String::new()
}

/// Only this person can read or change it.
pub fn make_private(_path: &Path) -> std::io::Result<()> {
    Ok(())
}
