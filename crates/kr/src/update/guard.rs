// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! A new version is on trial until its main process says that it is healthy. If it fails to start
//! three times in a row, or comes up and doesn't get there, the version before comes back and the
//! new one isn't tried again.
//!
//! This has to work in a version that has a bug anywhere else, so it runs before everything else
//! and uses nothing but files.

use super::{VERSION, state, versions};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

const TRIES: u32 = 3;
/// A main process that isn't healthy after this long won't be.
const PATIENCE: Duration = Duration::from_secs(60);

static HEALTHY: AtomicBool = AtomicBool::new(false);

/// The first thing that `kr main` does. If this version has had its chances, it doesn't return: the
/// version before takes over.
pub fn on_start() {
    let worn_out = state::change(|state| {
        let trial = state.trial.as_mut().filter(|trial| trial.version == VERSION)?;
        trial.starts += 1;
        (trial.starts > TRIES).then(|| trial.previous.clone())
    });
    if let Ok(Some(previous)) = worn_out {
        go_back(&previous);
    }
    if on_trial().is_some() {
        std::thread::spawn(|| {
            std::thread::sleep(PATIENCE);
            if !HEALTHY.load(Ordering::SeqCst)
                && let Some(previous) = on_trial()
            {
                go_back(&previous);
            }
        });
    }
}

/// `kr main` listens and has found every session. The update has worked.
pub fn healthy() {
    HEALTHY.store(true, Ordering::SeqCst);
    let _ = state::change(|state| {
        if state.trial.as_ref().is_some_and(|trial| trial.version == VERSION) {
            state.trial = None;
        }
    });
    // What the shells load matches the version that runs, also after going back.
    if let Err(error) = crate::shell::write_files() {
        tracing::warn!("shell files: {error}");
    }
    if let Ok(Some(lock)) = versions::lock_updates() {
        versions::remove_unused(&lock, &[VERSION]);
    }
}

/// The version before this one, while this one is on trial.
fn on_trial() -> Option<String> {
    let trial = state::load().trial?;
    (trial.version == VERSION).then_some(trial.previous)
}

fn go_back(previous: &str) {
    if !versions::program(previous).exists() {
        return;
    }
    // Marked first: whatever happens after this, it isn't installed again.
    let marked = state::change(|state| {
        if !state.bad.iter().any(|version| version == VERSION) {
            state.bad.push(VERSION.to_owned());
        }
    });
    if marked.is_err() || versions::point_to(previous).is_err() {
        return;
    }
    let _ = state::change(|state| state.trial = None);
    eprintln!("kr {VERSION} didn't start, so kr {previous} is back.");
    let error = super::restart();
    eprintln!("Couldn't start it: {error}");
}
