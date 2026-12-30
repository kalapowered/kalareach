// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! `run/main.lock`, which the one main process holds for as long as it lives. A network drive shares
//! it between the computers that have this home folder, so it says on which of them that is.

use crate::{paths, system, update};
use std::fs::{File, TryLockError};
use std::io::{self, ErrorKind, Write};
use std::time::{Duration, Instant};

/// The main process ends within a few seconds of being asked. One that hangs is ended then.
const PATIENCE: Duration = Duration::from_secs(15);
const GONE: Duration = Duration::from_secs(20);

/// The folders and the file of the lock, which the main process needs before anything else. Where
/// they can't be had, as on a disk that has turned read-only, none can start.
pub fn folders() -> io::Result<File> {
    for folder in [paths::root(), paths::run(), paths::sockets()] {
        system::private_folder(&folder)?;
        system::make_private(&folder)?;
    }
    system::lock_file(&paths::main_lock())
}

/// Takes the lock, or nothing where another main process has it.
pub fn take(lock: &File) -> io::Result<bool> {
    // Whoever looks whether one runs has the lock too, for less than a moment.
    for _ in 0..5 {
        match lock.try_lock() {
            Ok(()) => return Ok(true),
            Err(TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(20)),
            Err(TryLockError::Error(error)) => return Err(error),
        }
    }
    Ok(false)
}

/// Writes this computer into the lock that was just taken.
pub fn sign(mut lock: &File) -> io::Result<()> {
    lock.set_len(0)?;
    lock.write_all(format!("{}\n{}\n", system::boot_id(), system::machine_name()).as_bytes())?;
    // Another computer sees it only once the network drive has it.
    lock.sync_data()
}

fn held() -> io::Result<bool> {
    let path = paths::main_lock();
    // One that can't be written can still be asked, except on NFSv4.
    let lock = File::options().read(true).write(true).open(&path).or_else(|_| File::open(&path));
    let lock = match lock {
        // What this person can't open, no main process of theirs holds.
        Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::PermissionDenied) => {
            return Ok(false);
        }
        lock => lock?,
    };
    match lock.try_lock() {
        Ok(()) => Ok(false),
        Err(TryLockError::WouldBlock) => Ok(true),
        Err(TryLockError::Error(error)) => Err(error),
    }
}

/// Whether a main process runs, here or on another computer with this home folder. Where that can't
/// be told, one is taken to.
pub fn runs() -> bool {
    held().unwrap_or(true)
}

/// Asks the main process to end, ends it if it doesn't, and waits until it has. False if it is
/// still there.
pub fn ended() -> bool {
    let start = Instant::now();
    let mut asked = None;
    while runs() {
        // One that is just starting has not said its number yet.
        if let Some(main) = update::main_process() {
            match asked {
                Some(old) if old == main => {
                    if start.elapsed() > PATIENCE {
                        update::kill(main);
                    }
                }
                // The one that was asked is gone, and a `kr start` brought the next.
                Some(_) if !system::switched_off() => return true,
                _ => {
                    update::end(main);
                    asked = Some(main);
                }
            }
        }
        if start.elapsed() > GONE {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    true
}

/// The name of the other computer with this home folder that the main process runs on.
pub fn elsewhere() -> Option<String> {
    let look = || {
        let here = system::boot_id();
        let text = std::fs::read_to_string(paths::main_lock()).ok()?;
        // One from before 30 December 2026 has written nothing.
        let (boot, name) = text.split_once('\n')?;
        let other = !here.is_empty() && !boot.is_empty() && boot != here;
        // One from before that took over again here has left the text of an earlier start.
        let other = other && held().unwrap_or(false) && update::main_process().is_none();
        other.then(|| name.trim_end().to_owned())
    };
    look()?;
    // One that starts here just now has the lock before it has written who it is.
    std::thread::sleep(Duration::from_millis(200));
    look()
}
