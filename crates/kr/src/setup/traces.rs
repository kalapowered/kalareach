// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What setup changes outside its own folder and the start files: folders that it had to make for
//! the service and the shell lines, on Linux that services keep running after logout, and on
//! Windows the entry in PATH. It is written down, so that uninstall can put it back.

use crate::paths;
use std::path::PathBuf;
use std::process::{Command, Stdio};

/// In the line of a folder otherwise.
const LINGER: &str = "linger";
const PATH: &str = "path";

/// Call before anything is added.
pub fn note_folders() {
    let file = file();
    // The first time says how the computer was before.
    if file.exists() {
        return;
    }
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .unwrap_or_else(|| paths::home().join(".config"));
    let folders = [
        config.clone(),
        config.join("systemd"),
        config.join("systemd/user"),
        config.join("systemd/user/default.target.wants"),
        config.join("fish"),
        config.join("fish/conf.d"),
        paths::home().join("Library/LaunchAgents"),
    ];
    let missing: String = folders
        .iter()
        .filter(|folder| !folder.exists())
        .map(|folder| format!("{}\n", folder.display()))
        .collect();
    let _ = std::fs::write(file, missing);
}

/// Whether this person's services already stay after logout.
pub fn lingers() -> bool {
    #[cfg(unix)]
    if let Some(user) = kr_hold::user() {
        return PathBuf::from("/var/lib/systemd/linger").join(user.name).exists();
    }
    false
}

/// Call if setup is what made them stay.
pub fn note_linger() {
    note(LINGER);
}

/// Call if setup put `kr` on the person's PATH.
#[cfg(windows)]
pub fn note_path() {
    note(PATH);
}

fn note(what: &str) {
    let mut said = read();
    if !said.lines().any(|line| line == what) {
        said.push_str(what);
        said.push('\n');
        let _ = std::fs::write(file(), said);
    }
}

pub fn read() -> String {
    std::fs::read_to_string(file()).unwrap_or_default()
}

/// Takes back what `said` lists. A folder that the person has put something in stays.
pub fn undo(said: &str) {
    if said.lines().any(|line| line == LINGER) {
        let _ = Command::new("loginctl")
            .arg("disable-linger")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    #[cfg(windows)]
    if said.lines().any(|line| line == PATH) {
        let _ = super::windows::remove_from_path();
    }
    // The inner ones were listed last.
    for folder in said.lines().rev().filter(|line| *line != LINGER && *line != PATH) {
        let _ = std::fs::remove_dir(folder);
    }
}

fn file() -> PathBuf {
    paths::root().join("made")
}
