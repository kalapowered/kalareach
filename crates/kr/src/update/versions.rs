// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! `versions/<version>/kr`, and `bin/kr`, which starts one of them: a symlink to it, or on Windows a
//! second name of the same file.
//!
//! Every process that runs from a version holds a shared lock in its folder, so an old version is
//! deleted only when nothing runs from it any more: no holder, no window.

use super::manifest::is_newer;
use super::{VERSION, state};
use crate::paths;
use std::cmp::Ordering;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
#[cfg(target_os = "macos")]
use std::sync::atomic::{AtomicU32, Ordering as AtomicOrdering};
use std::time::{Duration, Instant};

pub const PROGRAM: &str = if cfg!(windows) { "kr.exe" } else { "kr" };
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
    let inside =
        |folder: PathBuf| folder.canonicalize().is_ok_and(|folder| exe.starts_with(folder));
    #[cfg(target_os = "macos")]
    if runs_from_main() {
        return true;
    }
    // Windows says the name that the program was started by, which may be the one in `bin`.
    inside(paths::versions())
        || cfg!(windows) && paths::bin().parent().is_some_and(|bin| inside(bin.into()))
}

/// This process was started from [`paths::main_kr`].
#[cfg(target_os = "macos")]
pub fn runs_from_main() -> bool {
    let exe = std::env::current_exe().and_then(|exe| exe.canonicalize());
    exe.is_ok_and(|exe| paths::main_kr().canonicalize().is_ok_and(|main| exe == main))
}

/// The version that `bin/kr` starts. None too where its program is gone, and `bin/kr` starts nothing.
#[cfg(unix)]
pub fn installed() -> Option<String> {
    let bin = paths::bin();
    let target = std::fs::read_link(&bin).ok()?;
    let version = target.parent()?.file_name()?.to_str()?.to_owned();
    bin.exists().then_some(version)
}

#[cfg(windows)]
pub fn installed() -> Option<String> {
    let bin = paths::bin();
    let versions = std::fs::read_dir(paths::versions()).ok()?;
    versions
        .flatten()
        .filter_map(|entry| entry.file_name().into_string().ok())
        .find(|version| crate::system::same_file(&bin, &program(version)))
}

/// What a lost `update.json` may have said: the installed version, and to go back to should it not
/// run, the newest one on disk from before it.
pub fn trial_from_disk() -> Option<state::Trial> {
    let version = installed()?;
    let previous = std::fs::read_dir(paths::versions())
        .ok()?
        .flatten()
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| is_newer(&version, name) && program(name).exists())
        .max_by(|a, b| if is_newer(a, b) { Ordering::Greater } else { Ordering::Less })?;
    Some(state::Trial { version, previous, starts: 0 })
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
    link(version, &new)?;
    std::fs::rename(&new, &bin)?;
    sync_folder(folder);
    Ok(())
}

/// Versions up to this one don't know [`paths::main_kr`] and wouldn't update from there. Remove this
/// once nobody goes back to one of them.
#[cfg(target_os = "macos")]
const ONLY_IN_VERSIONS: &str = "0.1.1968";

/// Puts the installed version where macOS starts it, and gives that place.
#[cfg(target_os = "macos")]
pub fn place_main() -> io::Result<PathBuf> {
    let version = installed().ok_or(io::ErrorKind::NotFound)?;
    if !is_newer(&version, ONLY_IN_VERSIONS) {
        return Err(io::ErrorKind::Unsupported.into());
    }
    let main = paths::main_kr();
    let folder = main.parent().ok_or(io::ErrorKind::NotFound)?;
    std::fs::create_dir_all(folder)?;
    // Two threads may do this at once, and half a program here would never start again. So each has
    // a file of its own until it is whole.
    static COUNT: AtomicU32 = AtomicU32::new(0);
    let number = COUNT.fetch_add(1, AtomicOrdering::Relaxed);
    let new = folder.join(format!(".kr.new-{}-{number}", std::process::id()));
    // On a Mac's own disk both share their blocks. The one that runs keeps its file.
    let made = std::fs::copy(program(&version), &new)
        .and_then(|_| make_runnable(&new))
        .and_then(|()| File::options().write(true).open(&new)?.sync_all())
        .and_then(|()| std::fs::rename(&new, &main));
    if let Err(error) = made {
        let _ = std::fs::remove_file(&new);
        return Err(error);
    }
    sync_folder(folder);
    Ok(main)
}

#[cfg(unix)]
fn link(version: &str, at: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(Path::new("../versions").join(version).join(PROGRAM), at)
}

/// A symlink needs rights that people don't have. A second name doesn't, and renaming it over a
/// program that runs works too.
#[cfg(windows)]
fn link(version: &str, at: &Path) -> io::Result<()> {
    std::fs::hard_link(program(version), at)
}

/// Copies a program in as a version. It appears whole or not at all.
pub fn add(version: &str, from: &Path) -> io::Result<()> {
    let folder = folder(version);
    std::fs::create_dir_all(&folder)?;
    let new = folder.join(".kr.new");
    std::fs::copy(from, &new)?;
    make_runnable(&new)?;
    // Windows only writes out what was opened for writing.
    File::options().write(true).open(&new)?.sync_all()?;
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
    let Ok(file) = crate::system::lock_file(&folder(VERSION).join(IN_USE)) else { return };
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
pub fn wait_for_updates(at_most: Duration) -> io::Result<Option<File>> {
    let start = Instant::now();
    loop {
        match lock_updates()? {
            None if start.elapsed() < at_most => std::thread::sleep(Duration::from_millis(100)),
            got => return Ok(got),
        }
    }
}

fn update_lock() -> io::Result<File> {
    let root = paths::root();
    // Often the first to make the folder, on a computer where kr is being set up.
    crate::system::private_folder(&root)?;
    File::options().create(true).truncate(false).write(true).open(root.join("update.lock"))
}

/// Deletes the versions that nothing runs from any more, and what a broken off update left.
/// Not `bin/kr`'s, not this one, and not the one to go back to while a new one is on trial.
pub fn remove_unused(_updates: &File) {
    let Ok(entries) = std::fs::read_dir(paths::versions()) else { return };
    let installed = installed();
    // Without knowing which one to go back to, everything stays.
    let Ok(state) = state::read() else { return };
    let previous = state.trial.map(|trial| trial.previous);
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
