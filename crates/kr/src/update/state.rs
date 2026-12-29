// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! `update.json`: which versions this computer asked for, and a new version that is on trial.
//!
//! Older and newer versions of `kr` both write it, so fields are only added, and ones that a
//! version doesn't know are written back as they were.

use crate::paths;
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{self, Write};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    /// Test versions too. Set when it is installed, and `kr update` changes it. The download
    /// server never turns it on; see `chosen` for when a stable list turns it off.
    pub test: bool,
    /// Somebody asked for the test versions. Without this a computer got them only because there
    /// was no stable version yet, and moves to the stable ones when there is one.
    pub chosen: bool,
    pub trial: Option<Trial>,
    /// Versions that didn't start here. They are not tried again.
    pub bad: Vec<String>,
    /// A version that failed its own check, and when.
    pub failed: Option<Failed>,
    /// When it last tried to look, and when the server last answered, in seconds since 1970.
    pub tried: u64,
    pub checked: u64,
    #[serde(flatten)]
    pub other: serde_json::Map<String, serde_json::Value>,
}

/// A version that has taken over and not yet shown that it can run.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Trial {
    pub version: String,
    /// The one to go back to.
    pub previous: String,
    pub starts: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Failed {
    pub version: String,
    pub at: u64,
}

impl State {
    pub fn channel(&self) -> &'static str {
        if self.test { "test" } else { "stable" }
    }
}

pub fn load() -> State {
    read().unwrap_or_default()
}

/// A file that can't be read, or is damaged, is not an empty one: going by that would forget a
/// trial and the version to go back to.
pub fn read() -> io::Result<State> {
    match std::fs::read(paths::root().join("update.json")) {
        Ok(bytes) => {
            // One kind for all damage: an empty or cut off file would otherwise read as the end of
            // a file, and stay as it is for ever.
            let mut state: State = serde_json::from_slice(&bytes)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
            // Up to 0.1.204 an install from the test list, made while there was no tried version,
            // didn't write that down. Remove this once those have updated.
            if state.other.remove("stable_seen") == Some(false.into()) {
                state.test = true;
            }
            Ok(state)
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(State::default()),
        Err(error) => Err(error),
    }
}

/// Changes the file. One process at a time, and a power cut leaves the old or the new one.
pub fn change<T>(change: impl FnOnce(&mut State) -> T) -> io::Result<T> {
    // It doesn't make the folder: where KalaReach was taken off, nothing comes back.
    let root = paths::root();
    let lock =
        File::options().create(true).truncate(false).write(true).open(root.join("state.lock"))?;
    lock.lock()?;
    let mut state = match read() {
        // Nothing can be made of it. It is kept for whoever wants to look, and what is on disk
        // says which version there is to go back to.
        Err(error) if error.kind() == io::ErrorKind::InvalidData => {
            // Copied, not moved: cut off here, the next one still finds the damage and repairs it.
            // A full disk is no reason to leave it damaged.
            let _ = std::fs::copy(root.join("update.json"), root.join("update.json.damaged"));
            State { trial: super::versions::trial_from_disk(), ..State::default() }
        }
        state => state?,
    };
    let result = change(&mut state);
    let bytes = serde_json::to_vec_pretty(&state)?;
    let new = root.join("update.json.new");
    let written = File::create(&new)
        .and_then(|mut file| {
            file.write_all(&bytes)?;
            file.sync_all()
        })
        .and_then(|()| std::fs::rename(&new, root.join("update.json")));
    if written.is_err() {
        // A full disk, as a rule. Nothing half written stays.
        let _ = std::fs::remove_file(&new);
    }
    written?;
    super::versions::sync_folder(&root);
    Ok(result)
}

pub fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

/// How long ago that was. A clock that was set back counts as long ago rather than as never.
pub fn since(then: u64) -> u64 {
    now().abs_diff(then)
}
