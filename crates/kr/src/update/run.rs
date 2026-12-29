// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! When to look: in the main process at its start, every few hours and when a person runs `kr`,
//! and from a new window when the main process can't start at all.
//!
//! The main process holds a lock on `run/update.pid` with its number in it, so others can ask it to
//! look, or to move to a newer version, with SIGHUP.

use super::{Outcome, VERSION, install_newest, state, versions};
use crate::paths;
use std::fs::File;
use std::io::{Read, Write};
use std::process::Stdio;
use std::time::{Duration, SystemTime};

const EVERY: Duration = Duration::from_secs(6 * 60 * 60);
/// Added by chance, so not every machine asks at the same moment.
const SPREAD: u64 = 60 * 60;
/// After a failure: the network may just not be up yet.
const AGAIN: Duration = Duration::from_secs(20 * 60);
/// Wakes this often to compare the clock, because timers stand still while a laptop sleeps.
const TICK: Duration = Duration::from_secs(10 * 60);

/// Runs in the main process for as long as it lives. It returns when another version is installed:
/// save what the sessions need, then call [`restart`].
pub async fn follow(updating: impl Fn(bool) + Sync) {
    // A build of your own changes when you build it.
    if !versions::running_installed() {
        return std::future::pending().await;
    }
    let _announced = announce();
    #[cfg(unix)]
    let mut asked = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup()).ok();
    let mut next = SystemTime::now();
    loop {
        if versions::installed().is_some_and(|installed| installed != VERSION) {
            updating(true);
            return;
        }
        if SystemTime::now() >= next {
            let wait = match install_newest(&updating).await {
                Ok(Outcome::Updated { .. }) => continue,
                Ok(_) => EVERY + Duration::from_secs(chance() % SPREAD),
                Err(error) => {
                    tracing::info!("no update: {error:#}");
                    AGAIN
                }
            };
            next = SystemTime::now() + wait;
        }
        let left = next.duration_since(SystemTime::now()).unwrap_or_default();
        #[cfg(unix)]
        if let Some(asked) = &mut asked {
            tokio::select! {
                _ = tokio::time::sleep(left.min(TICK)) => {}
                _ = asked.recv() => next = SystemTime::now(),
            }
            continue;
        }
        tokio::time::sleep(left.min(TICK)).await;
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

/// A person ran `kr`, or opened a window: has the main process look, or looks itself if there is
/// none. It never waits.
pub fn nudge() {
    if !versions::running_installed() {
        return;
    }
    let since = state::now().saturating_sub(state::load().checked);
    match main_process() {
        Some(main) if since > 10 * 60 => ask(main),
        None if since > 60 * 60 => {
            let mut look = std::process::Command::new(paths::bin());
            look.args(["update", "--quiet"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            // In a session of its own, off this terminal: closing the window neither ends it
            // nor makes the terminal ask about it.
            #[cfg(unix)]
            // SAFETY: setsid is safe to call between fork and exec.
            unsafe {
                std::os::unix::process::CommandExt::pre_exec(&mut look, || {
                    libc::setsid();
                    Ok(())
                });
            }
            let _ = look.spawn();
        }
        _ => {}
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
    file.try_lock().ok()?;
    file.set_len(0).ok()?;
    write!(file, "{}", std::process::id()).ok()?;
    Some(file)
}

/// The number of the main process, if one runs.
pub fn main_process() -> Option<u32> {
    let mut file = pid_file().ok()?;
    if file.try_lock().is_ok() {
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
