// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! A main process may die: its sessions are in their holders, and it is started again. It may not
//! hang. A thread of its own asks it what a window asks, and starts it anew when no answer comes.

use super::client::Main;
use super::proto::{FromMain, ToMain};
use super::{Hub, log};
use std::io;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant, SystemTime};

/// Rare, as every ask wakes the computer: at rest it is most of what the main process does.
const EVERY: Duration = Duration::from_secs(20);
/// How long each ask in turn waits, longer each time, for a computer that is only busy. The last is
/// short and looks once more right before the end: an ask that failed at once says nothing about the
/// time since. So a hang is over within 55 seconds.
const PATIENCE: [Duration; 4] = [
    Duration::from_secs(5),
    Duration::from_secs(10),
    Duration::from_secs(15),
    Duration::from_secs(5),
];
/// An ask that ends this much later than it was waited for says that this thread didn't run
/// either: the computer slept, or somebody stopped the process.
const LATE: Duration = Duration::from_secs(3);

pub fn start(hub: Arc<Hub>) {
    let guard = std::thread::Builder::new().name("guard".to_owned());
    if let Err(error) = guard.spawn(move || watch(&hub)) {
        tracing::warn!("nothing watches for a hang: {error}");
    }
}

fn watch(hub: &Arc<Hub>) {
    let mut missed = 0;
    while missed < PATIENCE.len() {
        // After a miss the next ask follows at once.
        if missed == 0 {
            std::thread::sleep(EVERY);
        }
        #[cfg(debug_assertions)]
        hang_if_asked(hub);
        let patience = PATIENCE[missed];
        // The time of day goes on while a computer sleeps, which the other clock may not.
        let (asked, started) = (SystemTime::now(), Instant::now());
        match answers(patience) {
            Some(true) => {
                missed = 0;
                continue;
            }
            // Nothing is known, so nothing is counted either way.
            None => {
                std::thread::sleep(EVERY);
                continue;
            }
            Some(false) => {}
        }
        // Also when nothing could be connected to, which is known at once.
        std::thread::sleep(patience.saturating_sub(started.elapsed()));
        // One that ends late says that this thread didn't run either: nothing before it counts.
        let on_time = asked.elapsed().is_ok_and(|took| took < patience + LATE);
        missed = if on_time { missed + 1 } else { 0 };
    }
    let what = match hub.held_by() {
        Some(taker) => format!("the lock over the sessions is held, last taken at {taker}"),
        None => "another lock is held, or no task gets to run".to_owned(),
    };
    log::last_words(&format!("KalaReach stopped answering ({what}). It starts anew."));
    start_anew();
}

/// Whether the main process answers within `patience`. Nothing if it couldn't be asked.
fn answers(patience: Duration) -> Option<bool> {
    let (told, heard) = mpsc::channel();
    // A thread for the ask itself: on Linux, to connect to a process that hangs can block with no
    // time limit at all, and this thread has to stay free.
    let asker = std::thread::Builder::new().spawn(move || {
        let ask = || -> io::Result<bool> {
            let mut main = Main::greeted(patience)?;
            main.wait_for(Some(patience))?;
            main.send(&ToMain::Ping)?;
            Ok(matches!(main.recv()?, FromMain::Done))
        };
        let _ = told.send(ask().unwrap_or(false));
    });
    asker.ok()?;
    Some(heard.recv_timeout(patience).unwrap_or(false))
}

/// True if it answers now. Asked before a new version is taken for good.
pub fn answers_now() -> bool {
    answers(PATIENCE[0]) == Some(true)
}

/// Ends this process where it stands and has the next one start: no exit handler and no drop, as
/// any of them may wait for what hangs.
fn start_anew() -> ! {
    #[cfg(unix)]
    {
        // The next one takes this one's place, whoever started it, so that it also works where
        // neither launchd nor systemd looks after it.
        let error = crate::update::restart();
        log::last_words(&format!("Couldn't start anew: {error}"));
        // SAFETY: ends the process. launchd and systemd start it again after such a code.
        unsafe { libc::_exit(75) }
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};
        // With nobody watching, the next one is started from here. It waits until this is gone.
        if !std::env::args().any(|arg| arg == "--watched")
            && let Err(error) = crate::system::replace_main()
        {
            log::last_words(&format!("Couldn't start anew: {error}"));
        }
        // SAFETY: this process. Whoever watches it starts the next one at once.
        unsafe { TerminateProcess(GetCurrentProcess(), crate::update::RESTART as u32) };
        std::process::abort()
    }
}

/// For the proof that the above works, in builds from source only: the lock is taken and never
/// given back when somebody asks for that with a file.
#[cfg(debug_assertions)]
fn hang_if_asked(hub: &Arc<Hub>) {
    if std::fs::remove_file(crate::paths::run().join("hang")).is_ok() {
        let hub = hub.clone();
        std::thread::spawn(move || hub.hang());
    }
}
