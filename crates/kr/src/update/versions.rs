// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! `versions/<version>/kr`, and `bin/kr`, which starts one of them.
//!
//! Every process that runs from a version holds a shared lock in its folder, so an old version is
//! deleted only when nothing runs from it any more: no holder, no window.

use super::{VERSION, state};
use crate::paths;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const PROGRAM: &str = if cfg!(windows) { "kr.exe" } else { "kr" };
const IN_USE: &str = ".running";

pub fn folder(version: &str) -> PathBuf {
    paths::versions().join(version)
}

pub fn program(version: &str) -> PathBuf {
    folder(version).join(PROGRAM)
}

/// This process was started from an installed copy, not from a build folder.
pub fn running_installed() -> bool {
    let Ok(exe) = std::env::current_exe() else { return false };
    let Ok(exe) = exe.canonicalize() else { return false };
    paths::versions().canonicalize().is_ok_and(|versions| exe.starts_with(versions))
}

/// The version that `bin/kr` starts.
pub fn installed() -> Option<String> {
    let target = std::fs::read_link(paths::bin()).ok()?;
    Some(target.parent()?.file_name()?.to_str()?.to_owned())
}

/// Points `bin/kr` to a version in one step, so it is never missing.
pub fn point_to(version: &str) -> io::Result<()> {
    let bin = paths::bin();
    let folder = bin.parent().ok_or(io::ErrorKind::NotFound)?;
    std::fs::create_dir_all(folder)?;
    let new = folder.join(".kr.new");
    match std::fs::remove_file(&new) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    link(&Path::new("../versions").join(version).join(PROGRAM), &new)?;
    std::fs::rename(&new, &bin)?;
    sync_folder(folder);
    Ok(())
}

#[cfg(unix)]
fn link(to: &Path, at: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(to, at)
}

// Windows has no link that everybody may make. Its half of the updater is still to come.
#[cfg(windows)]
fn link(_to: &Path, _at: &Path) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

/// Copies a program in as a version. It appears whole or not at all.
pub fn add(version: &str, from: &Path) -> io::Result<()> {
    let folder = folder(version);
    std::fs::create_dir_all(&folder)?;
    let new = folder.join(".kr.new");
    std::fs::copy(from, &new)?;
    make_runnable(&new)?;
    File::open(&new)?.sync_all()?;
    std::fs::rename(&new, program(version))?;
    sync_folder(&folder);
    Ok(())
}

pub fn make_runnable(file: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o755))?;
    }
    #[cfg(windows)]
    let _ = file;
    Ok(())
}

/// Makes a rename in this folder survive a power cut.
pub fn sync_folder(folder: &Path) {
    // Not every system lets a folder be opened, and the rename has happened either way.
    if let Ok(folder) = File::open(folder) {
        let _ = folder.sync_all();
    }
}

/// Says that this process runs from its version, for as long as it lives.
pub fn mark_in_use() {
    let Ok(file) =
        File::options().create(true).truncate(false).write(true).open(folder(VERSION).join(IN_USE))
    else {
        return;
    };
    if file.lock_shared().is_ok() {
        std::mem::forget(file);
    }
}

/// Held while something changes the versions, so there are never two updates at once. `None` if
/// another process holds it.
pub fn lock_updates() -> io::Result<Option<File>> {
    let lock = update_lock()?;
    match lock.try_lock() {
        Ok(()) => Ok(Some(lock)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(error)) => Err(error),
    }
}

/// The same lock, waiting a while for whoever has it.
pub fn wait_for_updates(at_most: Duration) -> Option<File> {
    let start = Instant::now();
    loop {
        match lock_updates() {
            Ok(None) if start.elapsed() < at_most => {
                std::thread::sleep(Duration::from_millis(100));
            }
            got => return got.ok().flatten(),
        }
    }
}

fn update_lock() -> io::Result<File> {
    let root = paths::root();
    std::fs::create_dir_all(&root)?;
    File::options().create(true).truncate(false).write(true).open(root.join("update.lock"))
}

/// Deletes the versions that nothing runs from any more, and what a broken off update left.
/// Not `bin/kr`'s, not this one, and not the one to go back to while a new one is on trial.
pub fn remove_unused(_updates: &File) {
    let Ok(entries) = std::fs::read_dir(paths::versions()) else { return };
    let installed = installed();
    let previous = state::load().trial.map(|trial| trial.previous);
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if name == VERSION || [&installed, &previous].iter().any(|v| v.as_deref() == Some(name)) {
            continue;
        }
        let path = entry.path();
        let lock = File::options().create(true).truncate(false).write(true).open(path.join(IN_USE));
        // Held until the folder is gone.
        if let Ok(lock) = lock
            && lock.try_lock().is_ok()
        {
            let _ = std::fs::remove_dir_all(path);
        }
    }
}
