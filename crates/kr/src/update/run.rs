// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! When to look: in the main process at its start and every few hours, and from a window. Each
//! look is `kr update --quiet` in a process of its own, so it gets through also when whoever asked
//! for it doesn't live long.
//!
//! The main process holds a lock and has its number in `run/update.pid`, so others can ask it to
//! look, to take up newer plugins or to move to a newer version: with SIGHUP, or on Windows with a
//! named event.

use super::{VERSION, state, versions};
use crate::{paths, system};
use std::fs::{File, TryLockError};
use std::time::Duration;

const EVERY: u64 = 6 * 60 * 60;
/// Added by chance, so not every machine asks at the same moment.
const SPREAD: u64 = 60 * 60;
/// After a failure: the network may just not be up yet.
const AGAIN: u64 = 20 * 60;
/// Wakes this often to compare the clock, because timers stand still while a laptop sleeps.
const TICK: Duration = Duration::from_secs(10 * 60);
/// The longest that a new version waits for somebody who is busy with a code: `kr pair` shows one
/// code after another for as long as it is open.
const HOLD: Duration = Duration::from_secs(10 * 60);

/// Runs in the main process for as long as it lives. It returns when another version is installed:
/// save what the sessions need, then call [`restart`]. It doesn't return while `waiting` says that
/// somebody is in the middle of something that a restart would break off.
pub async fn follow(updating: impl Fn(bool) + Sync, waiting: impl Fn() -> bool + Sync) {
    // Before anybody can know the number: SIGHUP must not end the process.
    #[cfg(unix)]
    let mut asked = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup()).ok();
    #[cfg(windows)]
    let mut asked = crate::system::asked("look").ok();
    let _announced = announce();
    // One that runs from a build folder has nothing to look for. It has a number for `kr stop`, and
    // an installed copy with the same folder may ask it to look.
    if !versions::running_installed() {
        return std::future::pending().await;
    }
    // A build from source that was set up goes on from here: uninstalling ends it by its number. It
    // never looks for updates, because `look` does nothing in such a build.
    let spread = chance() % SPREAD;
    loop {
        if versions::installed().is_some_and(|installed| installed != VERSION) {
            let since = std::time::Instant::now();
            while waiting() && since.elapsed() < HOLD {
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            updating(true);
            return;
        }
        let state = state::load();
        if state::since(state.checked) >= EVERY + spread && state::since(state.tried) >= AGAIN {
            look();
        }
        if let Some(asked) = &mut asked {
            tokio::select! {
                _ = tokio::time::sleep(TICK) => {}
                _ = asked.recv() => {
                    crate::plugins::apps::look_again();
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
    if !super::updates() || state::since(state::load().tried) < 60 {
        return;
    }
    look_by_itself();
}

/// `kr update --quiet` off this terminal: closing the window neither ends it nor makes the terminal
/// ask about it.
#[cfg(unix)]
fn look_by_itself() {
    use std::process::Stdio;
    let mut look = std::process::Command::new(paths::this_kr());
    look.args(["update", "--quiet"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    look.env_remove("KR_SESSION").env_remove("KR_TTY");
    crate::system::on_its_own(&mut look);
    if let Ok(mut first) = look.spawn() {
        let _ = first.wait();
    }
}

#[cfg(windows)]
fn look_by_itself() {
    use kr_hold::windows::spawn::{Console, Stdio, detached};
    let env: Vec<_> = std::env::vars_os().filter(|(name, _)| name != "KR_SESSION").collect();
    let args = ["update".as_ref(), "--quiet".as_ref()];
    // Without the handles of this process, or whoever reads what `kr` says would wait for it.
    let kr = paths::this_kr();
    let _ = detached(&kr, &args, &env, &paths::root(), Stdio::default(), Console::Hidden);
}

/// With this exit code a `kr main` asks whoever watches it for the installed one.
pub const RESTART: i32 = 75;

/// Whether `kr main --watch` started this main process.
pub fn watched() -> bool {
    std::env::args().any(|arg| arg == "--watched")
}

/// Replaces this process by the installed `kr main`. It returns only if that failed.
pub fn restart() -> std::io::Error {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        crate::system::let_sleep();
        // One that was built here and never installed has no fixed place, and starts itself. It
        // waits for the lock: a child that is just being started may still hold it for a moment.
        let watched = watched().then_some("--watched");
        let kr = paths::this_kr();
        // What the person allowed stays with this place.
        #[cfg(target_os = "macos")]
        let kr = versions::place_main().unwrap_or(kr);
        std::process::Command::new(kr).args(["main", "--replace"]).args(watched).exec()
    }
    #[cfg(windows)]
    {
        // Whoever watches this one starts the next.
        if watched() {
            std::process::exit(RESTART);
        }
        match crate::system::replace_main() {
            // The new one waits until we are gone.
            Ok(()) => std::process::exit(0),
            Err(error) => error,
        }
    }
}

/// A person ran `kr`, or opened a window: looks if nobody has for a while. It never waits.
pub fn nudge() {
    if !super::updates() {
        return;
    }
    // Sooner while the main process runs. Without one, at most once an hour.
    let patience = if main_process().is_some() { 10 * 60 } else { 60 * 60 };
    let state = state::load();
    if state::since(state.checked) > patience && state::since(state.tried) > patience {
        look();
    }
}

/// Asks the main process to look again, to take up newer plugins that came, and to move to the
/// installed version if it isn't on it.
pub fn ask(main: u32) {
    #[cfg(unix)]
    signal(main, libc::SIGHUP);
    #[cfg(windows)]
    crate::system::ask(main, "look");
}

/// Ends the main process, for uninstalling where no service does it.
pub fn end(main: u32) {
    #[cfg(unix)]
    signal(main, libc::SIGTERM);
    #[cfg(windows)]
    crate::system::ask(main, "stop");
}

/// Ends a main process that no longer does what it is asked. It may be killed at any moment.
pub fn kill(main: u32) {
    #[cfg(unix)]
    signal(main, libc::SIGKILL);
    #[cfg(windows)]
    crate::system::kill(main);
}

#[cfg(unix)]
fn signal(process: u32, signal: libc::c_int) {
    // SAFETY: a plain system call. The number is of a process that holds our lock.
    unsafe { libc::kill(process as libc::pid_t, signal) };
}

/// Windows lets nobody else read a file that is locked, so there the number is beside the lock.
const LOCK: &str = if cfg!(windows) { "update.running" } else { "update.pid" };

fn lock_file() -> std::io::Result<File> {
    // Never the folder above it: where KalaReach was taken off, nothing comes back.
    let _ = std::fs::create_dir(paths::run());
    system::lock_file(&paths::run().join(LOCK))
}

fn announce() -> Option<File> {
    let lock = lock_file().ok()?;
    // Emptied first, so that nobody reads the number of a process that is long gone and signals
    // whatever has that number now.
    std::fs::write(paths::run().join("update.pid"), "").ok()?;
    // Somebody who is looking at it lets go in a moment. There is only one main process.
    lock.lock().ok()?;
    std::fs::write(paths::run().join("update.pid"), std::process::id().to_string()).ok()?;
    Some(lock)
}

/// The number of the main process, if one runs on this computer.
pub fn main_process() -> Option<u32> {
    // Shared, so that two who look at once don't take each other for the main process.
    if !matches!(lock_file().ok()?.try_lock_shared(), Err(TryLockError::WouldBlock)) {
        return None;
    }
    let number = std::fs::read_to_string(paths::run().join("update.pid")).ok()?;
    let number = number.trim().parse().ok()?;
    // Where the main process runs on another computer with this home folder, that number is some
    // other program's here, or nobody's.
    #[cfg(unix)]
    if !system::is_main(number) {
        return None;
    }
    Some(number)
}

fn chance() -> u64 {
    let mut bytes = [0; 8];
    let _ = ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut bytes);
    u64::from_le_bytes(bytes)
}
