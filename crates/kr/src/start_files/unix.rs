// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Which shells a person has on Linux and macOS.

use super::Start;
use crate::hold;
use crate::shells::Shell;
use std::fs;
use std::io::{self, Read};
use std::os::fd::OwnedFd;
use std::os::unix::fs::{DirBuilderExt, symlink};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Whether it is this person's login shell, or another one that they have set up.
pub fn uses(start: &Start) -> bool {
    let login = hold::user().map(|user| user.shell);
    let login = login.as_deref().and_then(Path::file_name);
    let mut kinds = start.kinds().iter();
    login.is_some_and(|name| start.kinds().iter().any(|kind| name == kind.as_str()))
        || start.signs().iter().any(|sign| sign.exists()) && kinds.any(|kind| installed(kind))
}

/// Whether its program is on this computer.
pub fn is_here(shell: &Shell) -> bool {
    installed(shell.kind())
}

fn installed(shell: &str) -> bool {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let usual = ["/bin", "/usr/bin", "/usr/local/bin", "/opt/homebrew/bin"].map(PathBuf::from);
    usual.into_iter().chain(std::env::split_paths(&path)).any(|folder| folder.join(shell).is_file())
}

/// A shell here takes the lines as they are.
pub fn prepare(_shell: &Shell) -> Result<(), String> {
    Ok(())
}

/// What a shell prints when it runs with these arguments, behind the last zero byte.
pub fn tells(program: &str, args: &[String]) -> Option<String> {
    let (mut ours, theirs) = UnixStream::pair().ok()?;
    let mut asked = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(OwnedFd::from(theirs))
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let until = Instant::now() + Duration::from_secs(5);
    while asked.try_wait().ok()?.is_none() {
        if Instant::now() > until {
            let _ = asked.kill();
            let _ = asked.wait();
            return None;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    // Not to the end: something that a start file left running can hold that open for ever.
    ours.set_nonblocking(true).ok()?;
    let mut said = Vec::new();
    match ours.read_to_end(&mut said) {
        Err(error) if error.kind() != io::ErrorKind::WouldBlock => return None,
        _ => {}
    }
    let value = said.rsplit(|&byte| byte == 0).next()?;
    String::from_utf8(value.to_vec()).ok().filter(|value| !value.is_empty())
}

pub fn folder(path: &Path) -> io::Result<()> {
    fs::DirBuilder::new().recursive(true).mode(0o700).create(path)
}

/// Links that put `kr` in front of a program inside a session.
pub fn shims(folder: &Path) -> io::Result<()> {
    for name in crate::plugins::stand_ins() {
        match symlink("../bin/kr", folder.join(name)) {
            Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
            _ => {}
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shell_tells_although_its_start_file_leaves_something_running() {
        let begun = Instant::now();
        let line = r"echo mine; sleep 60 & printf '\0%s' there; kill $! 2>/dev/null; sleep 3 &";
        assert_eq!(tells("sh", &["-c".to_owned(), line.to_owned()]).as_deref(), Some("there"));
        assert!(begun.elapsed() < Duration::from_secs(3));
    }
}
