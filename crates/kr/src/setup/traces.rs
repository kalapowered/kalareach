// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What setup changes outside its own folder: the start files that have our lines, folders that it
//! had to make for them and for the service, on Linux that services keep running after logout, and
//! on Windows the entry in PATH and that PowerShell runs scripts. It is written down, so that
//! uninstall can put it back.

use crate::paths;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// In the line of a folder otherwise.
const LINGER: &str = "linger";
const PATH: &str = "path";
/// In front of the PowerShell whose execution policy it is.
const POLICY: &str = "policy ";
/// In front of a start file that has our lines.
const LINES: &str = "lines ";

/// Says that the folder is ours, which is what allows uninstall to delete it.
pub fn mark() -> io::Result<()> {
    crate::system::private_folder(&paths::root())?;
    File::options().create(true).append(true).open(file()).map(drop)
}

/// The folders that the service may need, of which these aren't there yet.
pub fn missing() -> Vec<PathBuf> {
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .unwrap_or_else(|| paths::home().join(".config"));
    let mut folders = vec![
        config.clone(),
        config.join("systemd"),
        config.join("systemd/user"),
        config.join("systemd/user/default.target.wants"),
        paths::home().join("Library/LaunchAgents"),
    ];
    folders.retain(|folder| !folder.exists());
    folders
}

/// The folders that this file is in and that aren't there yet.
pub fn missing_above(file: &Path) -> Vec<PathBuf> {
    let above = file.ancestors().skip(1).take_while(|folder| !folder.exists());
    let mut folders: Vec<PathBuf> = above.map(Path::to_path_buf).collect();
    folders.reverse();
    folders
}

/// Call for a start file that has our lines.
pub fn note_lines(file: &Path) {
    note(&format!("{LINES}{}", file.display()));
}

/// The start files that got our lines.
pub fn with_lines() -> Vec<PathBuf> {
    read().lines().filter_map(|line| line.strip_prefix(LINES)).map(PathBuf::from).collect()
}

/// Writes down which of the missing ones are there now. Outer ones are listed before inner ones.
pub fn note_made(missing: &[PathBuf]) {
    for folder in missing.iter().filter(|folder| folder.is_dir()) {
        note(&folder.display().to_string());
    }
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

/// Call if setup is what lets this PowerShell run scripts.
#[cfg(windows)]
pub fn note_policy(program: &Path) {
    note(&format!("{POLICY}{}", program.display()));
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
    #[cfg(windows)]
    for program in said.lines().filter_map(|line| line.strip_prefix(POLICY)) {
        crate::shell::forget_policy(program.as_ref());
    }
    // The inner ones were listed last.
    let other = |line: &&str| {
        [LINGER, PATH].contains(line) || line.starts_with(POLICY) || line.starts_with(LINES)
    };
    for folder in said.lines().rev().filter(|line| !other(line)) {
        let _ = std::fs::remove_dir(folder);
    }
}

fn file() -> PathBuf {
    paths::root().join("made")
}
