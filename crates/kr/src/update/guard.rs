// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! A new version is on trial until its main process has run well for a moment. If it fails to get
//! there three times in a row, or comes up and doesn't say that it is healthy, the version before
//! comes back and the new one isn't tried again.
//!
//! This has to work in a version that has a bug anywhere else, so it runs before everything else
//! and uses nothing but files.

use super::{VERSION, run, state, versions};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

const TRIES: u32 = 3;
/// A main process that isn't healthy after this long won't be.
const PATIENCE: Duration = Duration::from_secs(60);
/// One that is healthy and still there after this long has made it. A crash sooner counts.
const PROVEN: Duration = Duration::from_secs(30);

static HEALTHY: AtomicBool = AtomicBool::new(false);

/// The first thing that `kr main` does. If this version has had its chances, it doesn't return: the
/// version before takes over.
pub fn on_start() {
    let installed = versions::installed();
    // macOS starts a copy that only a running version renews. One that was left behind, by a way
    // back that was cut short for one, would be started for ever if it can't stay up.
    #[cfg(target_os = "macos")]
    if let Some(installed) = installed.as_deref().filter(|installed| *installed != VERSION)
        && versions::running_installed()
        // Without that file there is only this program to start, again and again.
        && versions::program(installed).exists()
    {
        let error = run::restart();
        eprintln!("Couldn't start the installed version: {error}");
    }
    let worn_out = state::change(|state| {
        // A trial of another version than the installed one, which runs: the power went before the
        // switch. What was to be gone back to still is. Where this one is what was to be gone back
        // to, the note stays: whoever wrote it may be about to switch.
        if installed.as_deref() == Some(VERSION)
            && let Some(mut trial) =
                state.trial.take_if(|trial| trial.version != VERSION && trial.previous != VERSION)
        {
            trial.version = VERSION.to_owned();
            trial.starts = 0;
            state.trial = Some(trial);
        }
        let trial = state.trial.as_mut().filter(|trial| trial.version == VERSION)?;
        trial.starts += 1;
        (trial.starts > TRIES).then(|| trial.previous.clone())
    });
    // Where the start can't be counted, on a full disk for one, a broken version would be started
    // for ever. So the proven one comes back.
    if let Some(previous) = worn_out.unwrap_or_else(|_| on_trial()) {
        go_back(&previous);
    }
    // Early, and in a process of its own: whatever is broken further on, the next version gets in.
    run::look();
    std::thread::spawn(watch);
}

/// Steps in for a main process that doesn't get as far as saying that it is healthy. Such a one
/// doesn't get to where it moves to another version either, so that is done from here too.
fn watch() {
    std::thread::sleep(PATIENCE);
    while !HEALTHY.load(Ordering::SeqCst) {
        if versions::installed().is_some_and(|installed| installed != VERSION) {
            let error = run::restart();
            eprintln!("Couldn't start the installed version: {error}");
        } else if let Some(previous) = on_trial() {
            go_back(&previous);
        }
        // Again and again: a download can keep the way back waiting for a while.
        std::thread::sleep(Duration::from_secs(10));
    }
}

/// `kr main` listens and has found every session. `answers` asks it whether it still does.
pub fn healthy(answers: fn() -> bool) {
    HEALTHY.store(true, Ordering::SeqCst);
    // What the shells load matches the version that runs, also after going back.
    if let Err(error) = crate::shell::write_files() {
        tracing::warn!("shell files: {error}");
    }
    std::thread::spawn(move || {
        std::thread::sleep(PROVEN);
        // One that hangs by now is not proven. It is started anew, and that start counts.
        while !answers() {
            std::thread::sleep(Duration::from_secs(5));
        }
        // Computers set up by an earlier version keep the task and the lines that it wrote.
        #[cfg(windows)]
        crate::system::refresh_task();
        let Ok(Some(lock)) = versions::wait_for_updates(Duration::from_secs(20 * 60)) else {
            return;
        };
        for left in crate::shell::refresh() {
            tracing::warn!("start files: {left}");
        }
        // With the lock nobody is switching, so a trial of another version is one that never took
        // over.
        if versions::installed().as_deref() == Some(VERSION) {
            #[cfg(target_os = "macos")]
            crate::system::refresh_service();
            let _ = state::change(|state| state.trial = None);
        }
        versions::remove_unused(&lock);
    });
}

/// `kr main` ends because it was asked to. That start says nothing against a version on trial.
pub fn stopped() {
    let _ = state::change(|state| {
        if let Some(trial) = state.trial.as_mut().filter(|trial| trial.version == VERSION) {
            trial.starts = trial.starts.saturating_sub(1);
        }
    });
}

/// The version before this one, while this one is on trial.
fn on_trial() -> Option<String> {
    // A damaged file is put right here too, so that the way back doesn't wait for another writer.
    let state = state::read().or_else(|_| state::change(|state| state.clone())).ok()?;
    let trial = state.trial?;
    // Also where a newer one was noted and never took over: this one is as unproven as it was.
    let ours = trial.version == VERSION
        || (trial.previous != VERSION && versions::installed().as_deref() == Some(VERSION));
    ours.then_some(trial.previous)
}

fn go_back(previous: &str) {
    // Nothing else moves versions meanwhile. If somebody holds on, the next start tries again.
    let Ok(Some(_lock)) = versions::wait_for_updates(Duration::from_secs(5 * 60)) else { return };
    // Things may have changed while waiting.
    if HEALTHY.load(Ordering::SeqCst)
        || on_trial().is_none()
        || !versions::program(previous).exists()
    {
        return;
    }
    // Noted first, so that it isn't installed again. If that can't be written, the old one still
    // comes back: a kr that runs matters more.
    let _ = state::change(|state| {
        if !state.bad.iter().any(|version| version == VERSION) {
            state.bad.push(VERSION.to_owned());
        }
    });
    if versions::point_to(previous).is_err() {
        return;
    }
    let _ = state::change(|state| state.trial = None);
    eprintln!("kr {VERSION} didn't start, so kr {previous} is back.");
    let error = run::restart();
    eprintln!("Couldn't start it: {error}");
}
