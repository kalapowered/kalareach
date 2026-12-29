// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What macOS and Linux do the same way.

#[cfg(target_os = "linux")]
use super::linux as os;
#[cfg(target_os = "macos")]
use super::mac as os;
use super::{Program, names};
use crate::agents::apps;
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

/// A service may start with room for 256 open files, which is not enough for every session and
/// phone at once. This asks for more.
pub fn room_for_files() {
    let mut limit = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
    // SAFETY: both calls only read and write this value.
    unsafe {
        if libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) == 0 {
            // More than 10240 is refused by macOS.
            limit.rlim_cur = limit.rlim_cur.max(limit.rlim_max.min(8192));
            libc::setrlimit(libc::RLIMIT_NOFILE, &limit);
        }
    }
}

/// The program that leads this process group. A coding agent in the group wins over its leader,
/// so that one that a script or a wrapper runs is found too, and so does a pager, which is what
/// the person talks to, as after `git log`.
pub fn program(front: u32) -> Option<Program> {
    let mut members = os::members(front);
    // The leader first, then the oldest, so that the same one is found each time.
    members.sort_unstable_by_key(|pid| (*pid != front, *pid));
    let mut first = None;
    for pid in members {
        let Some(path) = os::exe(pid) else { continue };
        let args = os::args(pid);
        let program = Program { pid, name: names::name(&path, &args), path, args };
        if apps::known(&program).is_some_and(|app| app.agent) || names::pager(&program.name) {
            return Some(program);
        }
        first.get_or_insert(program);
    }
    first
}

/// True while the process runs or is suspended.
pub fn alive(pid: u32) -> bool {
    os::exe(pid).is_some()
}

/// The folder that a process is in.
pub fn folder_of(pid: u32) -> Option<PathBuf> {
    os::cwd(pid)
}

/// What `command` starts is on its own: off this terminal, whose end doesn't end it and which
/// never asks about it, and nobody's child, so nobody has to wait for it, also after this process
/// has become the next version. `spawn` and then `wait` is all there is to do.
pub fn on_its_own(command: &mut std::process::Command) {
    // SAFETY: setsid, fork and _exit are safe to call between fork and exec.
    unsafe {
        std::os::unix::process::CommandExt::pre_exec(command, || {
            libc::setsid();
            match libc::fork() {
                -1 => Err(std::io::Error::last_os_error()),
                0 => Ok(()),
                _ => libc::_exit(0),
            }
        });
    }
}

/// The person's own shell.
pub fn login_shell() -> PathBuf {
    // The account's record, because a service has no SHELL or an old one.
    let account = kr_hold::user().map(|user| user.shell);
    let shell = account
        .filter(|shell| shell.is_file())
        .or_else(|| std::env::var_os("SHELL").map(PathBuf::from).filter(|shell| shell.is_file()));
    shell.unwrap_or_else(|| PathBuf::from("/bin/sh"))
}

/// Forgets what was typed and not read yet, so that it can't answer a question that comes now.
pub fn forget_typed() {
    // SAFETY: tcflush takes a descriptor and a constant; on anything but a terminal it fails.
    unsafe { libc::tcflush(libc::STDIN_FILENO, libc::TCIFLUSH) };
}

/// Only this person can read or change it.
pub fn make_private(path: &Path) -> std::io::Result<()> {
    let mode = if path.is_dir() { 0o700 } else { 0o600 };
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
}

/// Moves `new` over `path` and notes the move on disk, so that a power cut can't undo it.
pub fn replace(new: &Path, path: &Path) -> std::io::Result<()> {
    std::fs::rename(new, path)?;
    // The move is done either way, so a folder that can't be synced is no reason to say it failed.
    if let Some(folder) = path.parent()
        && let Err(error) = std::fs::File::open(folder).and_then(|folder| folder.sync_all())
    {
        tracing::warn!("couldn't sync {}: {error}", folder.display());
    }
    Ok(())
}

/// Bytes that nobody can guess.
pub fn random<const N: usize>() -> [u8; N] {
    let mut bytes = [0; N];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut source| source.read_exact(&mut bytes))
        .expect("/dev/urandom can be read");
    bytes
}
