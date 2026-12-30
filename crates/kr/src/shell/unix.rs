// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Which shells a person has on Linux and macOS.

use super::Start;
use crate::hold;
use crate::shells::Shell;
use std::fs;
use std::io;
use std::os::unix::fs::{DirBuilderExt, symlink};
use std::path::{Path, PathBuf};

/// Whether it is this person's login shell, or another one that they have set up.
pub fn uses(start: &Start) -> bool {
    let login = hold::user().map(|user| user.shell);
    let login = login.as_deref().and_then(Path::file_name);
    let mut kinds = start.kinds().iter();
    login.is_some_and(|name| start.kinds().iter().any(|kind| name == kind.as_str()))
        || start.signs().iter().any(|sign| sign.exists()) && kinds.any(|kind| installed(kind))
}

fn installed(shell: &str) -> bool {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let usual = ["/bin", "/usr/bin", "/usr/local/bin", "/opt/homebrew/bin"].map(PathBuf::from);
    usual.into_iter().chain(std::env::split_paths(&path)).any(|folder| folder.join(shell).is_file())
}

/// A shell here takes the lines as they are.
pub fn prepare(_shell: &Shell) -> io::Result<()> {
    Ok(())
}

pub fn folder(path: &Path) -> io::Result<()> {
    fs::DirBuilder::new().recursive(true).mode(0o700).create(path)
}

/// The path as one word of a script.
pub fn word(shell: &Shell, path: &Path) -> io::Result<String> {
    let path = super::start::text(path)?;
    shell.quote(&path).ok_or_else(|| super::start::no_answer(shell))
}

/// Links that put `kr` in front of a program inside a session.
pub fn shims(folder: &Path) -> io::Result<()> {
    for name in super::SHIMS {
        match symlink("../bin/kr", folder.join(name)) {
            Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
            _ => {}
        }
    }
    Ok(())
}
