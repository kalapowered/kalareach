// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! When to look: in the main process at its start and every few hours, and from a window. Each
//! look is `kr update --quiet` in a process of its own, so it gets through also when whoever asked
//! for it doesn't live long.
//!
//! The main process holds a lock on `run/update.pid` with its number in it, so others can ask it to
//! look, or to move to a newer version, with SIGHUP.

use super::{VERSION, state, versions};
use crate::paths;
use std::fs::File;
use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::time::Duration;

const EVERY: u64 = 6 * 60 * 60;
/// Added by chance, so not every machine asks at the same moment.
const SPREAD: u64 = 60 * 60;
/// After a failure: the network may just not be up yet.
const AGAIN: u64 = 20 * 60;
/// Wakes this often to compare the clock, because timers stand still while a laptop sleeps.
const TICK: Duration = Duration::from_secs(10 * 60);

/// Runs in the main process for as long as it lives. It returns when another version is installed:
/// save what the sessions need, then call [`restart`].
pub async fn follow(updating: impl Fn(bool) + Sync) {
    // A build of your own changes when you build it.
    if !versions::running_installed() {
        return std::future::pending().await;
    }
    // Before anybody can know the number: an early SIGHUP must not end the process.
    #[cfg(unix)]
    let mut asked = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup()).ok();
    let _announced = announce();
    let spread = chance() % SPREAD;
    loop {
        if versions::installed().is_some_and(|installed| installed != VERSION) {
            updating(true);
            return;
        }
        let state = state::load();
        if state::since(state.checked) >= EVERY + spread && state::since(state.tried) >= AGAIN {
            look();
        }
        #[cfg(unix)]
        if let Some(asked) = &mut asked {
            tokio::select! {
                _ = tokio::time::sleep(TICK) => {}
                _ = asked.recv() => {
                    if versions::installed().is_none_or(|installed| installed == VERSION) {
                        look();
                    }
                }
            }
            continue;
        }
        tokio::time::sleep(TICK).await;
    }
}

/// Looks for a newer version in a process of its own, unless one looked a moment ago. It doesn't
/// wait for it.
pub fn look() {
    if !versions::running_installed() || state::since(state::load().tried) < 60 {
        return;
    }
    let mut look = Command::new(paths::bin());
    look.args(["update", "--quiet"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    look.env_remove("KR_SESSION").env_remove("KR_TTY");
    #[cfg(unix)]
    // SAFETY: setsid, fork and _exit are safe to call between fork and exec.
    unsafe {
        std::os::unix::process::CommandExt::pre_exec(&mut look, || {
            // Off this terminal and on its own: closing the window neither ends it nor makes the
            // terminal ask about it. The second fork leaves nobody who has to wait for it.
            libc::setsid();
            match libc::fork() {
                -1 => Err(std::io::Error::last_os_error()),
                0 => Ok(()),
                _ => libc::_exit(0),
            }
        });
    }
    if let Ok(mut first) = look.spawn() {
        let _ = first.wait();
    }
}

/// Replaces this process by the installed `kr main`. It returns only if that failed.
pub fn restart() -> std::io::Error {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        std::process::Command::new(paths::bin()).arg("main").exec()
    }
    #[cfg(windows)]
    std::io::ErrorKind::Unsupported.into()
}

/// A person ran `kr`, or opened a window: looks if nobody has for a while. It never waits.
pub fn nudge() {
    if !versions::running_installed() {
        return;
    }
    // Sooner while the main process runs. Without one, at most once an hour.
    let patience = if main_process().is_some() { 10 * 60 } else { 60 * 60 };
    let state = state::load();
    if state::since(state.checked) > patience && state::since(state.tried) > patience {
        look();
    }
}

/// Asks the main process to look again, and to move to the installed version if it isn't on it.
pub fn ask(main: u32) {
    #[cfg(unix)]
    signal(main, libc::SIGHUP);
    #[cfg(windows)]
    let _ = main;
}

/// Ends the main process, for uninstalling where no service does it.
pub fn end(main: u32) {
    #[cfg(unix)]
    signal(main, libc::SIGTERM);
    #[cfg(windows)]
    let _ = main;
}

#[cfg(unix)]
fn signal(process: u32, signal: libc::c_int) {
    // SAFETY: a plain system call. The number is of a process that holds our lock.
    unsafe { libc::kill(process as libc::pid_t, signal) };
}

fn pid_file() -> std::io::Result<File> {
    std::fs::create_dir_all(paths::run())?;
    File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(paths::run().join("update.pid"))
}

fn announce() -> Option<File> {
    let mut file = pid_file().ok()?;
    // Somebody who is looking at it lets go in a moment. There is only one main process.
    file.lock().ok()?;
    file.set_len(0).ok()?;
    write!(file, "{}", std::process::id()).ok()?;
    Some(file)
}

/// The number of the main process, if one runs.
pub fn main_process() -> Option<u32> {
    let mut file = pid_file().ok()?;
    // Shared, so that two who look at once don't take each other for the main process.
    if file.try_lock_shared().is_ok() {
        return None;
    }
    let mut number = String::new();
    file.read_to_string(&mut number).ok()?;
    number.trim().parse().ok()
}

fn chance() -> u64 {
    let mut bytes = [0; 8];
    let _ = ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut bytes);
    u64::from_le_bytes(bytes)
}
