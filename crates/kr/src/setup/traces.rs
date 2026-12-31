// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What setup changes outside its own folder: the start files that have our lines, folders that it
//! had to make for them and for the service, on Linux that services keep running after logout, and
//! on Windows the entry in PATH and what the check of a shell changed. It is written down, so that
//! uninstall can put it back.

use crate::{paths, system};
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// In the line of a folder otherwise.
const LINGER: &str = "linger";
const PATH: &str = "path";
/// In front of the shell whose check changed something.
const CHECK: &str = "policy ";
/// In front of a start file that has our lines.
const LINES: &str = "lines ";

/// Says that the folder is ours, which is what allows uninstall to delete it.
pub fn mark() -> io::Result<()> {
    system::private_folder(&paths::root())?;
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
    read()
        .unwrap_or_default()
        .lines()
        .filter_map(|line| line.strip_prefix(LINES))
        .map(PathBuf::from)
        .collect()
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

/// Call if the check of this shell changed something.
#[cfg(windows)]
pub fn note_check(program: &Path) {
    note(&format!("{CHECK}{}", program.display()));
}

fn note(what: &str) {
    if let Err(error) = note_in(&file(), what) {
        tracing::warn!("couldn't note for uninstall '{what}': {error}");
    }
}

fn note_in(file: &Path, what: &str) -> io::Result<()> {
    // What can't be read now is not written over.
    let mut said = read_from(file)?;
    if said.lines().any(|line| line == what) {
        return Ok(());
    }
    said.push_str(what);
    said.push('\n');
    system::write_whole(file, said.as_bytes())
}

pub fn read() -> io::Result<String> {
    read_from(&file())
}

/// Every line that still reads counts, whatever became of the others. The last one of a damaged file
/// can be cut short, and would name another folder.
fn read_from(file: &Path) -> io::Result<String> {
    let said = match std::fs::read(file) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(String::new()),
        said => String::from_utf8_lossy(&said?).into_owned(),
    };
    Ok(said.rfind('\n').map_or("", |end| &said[..=end]).to_owned())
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
    for program in said.lines().filter_map(|line| line.strip_prefix(CHECK)) {
        crate::start_files::undo_check(program.as_ref());
    }
    // The inner ones were listed last.
    let other = |line: &&str| {
        [LINGER, PATH].contains(line) || line.starts_with(CHECK) || line.starts_with(LINES)
    };
    for folder in said.lines().rev().filter(|line| !other(line)) {
        let _ = std::fs::remove_dir(folder);
    }
}

fn file() -> PathBuf {
    paths::root().join("made")
}

#[cfg(test)]
mod tests {
    use super::{note_in, read_from};

    #[test]
    fn a_damaged_one_keeps_what_still_reads() {
        let folder = std::env::temp_dir().join(format!("kr-made-{}", std::process::id()));
        std::fs::create_dir_all(&folder).expect("a folder");
        let file = folder.join("made");
        for what in ["linger", "/home/sam/.config", "linger"] {
            note_in(&file, what).expect("noted");
        }
        assert_eq!(read_from(&file).expect("read"), "linger\n/home/sam/.config\n");

        std::fs::write(&file, b"linger\n\xff\xfe\n/home/sam/.co").expect("damaged");
        note_in(&file, "path").expect("noted");
        let said = read_from(&file).expect("read");
        let lines: Vec<&str> = said.lines().collect();
        assert_eq!((lines.len(), lines[0], lines[2]), (3, "linger", "path"));
        std::fs::remove_dir_all(&folder).expect("removed");
    }
}
