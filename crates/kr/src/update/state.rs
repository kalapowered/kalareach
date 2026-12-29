// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! `update.json`: which versions this computer asked for, and a new version that is on trial.
//!
//! Older and newer versions of `kr` both write it, so fields are only added, and ones that a
//! version doesn't know are written back as they were.

use crate::paths;
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::Write;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    /// The person asked for test versions.
    pub test: bool,
    pub trial: Option<Trial>,
    /// Versions that didn't start here. They are not tried again.
    pub bad: Vec<String>,
    /// When it last looked, in seconds since 1970.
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

impl State {
    pub fn channel(&self) -> &'static str {
        if self.test { "test" } else { "stable" }
    }
}

pub fn load() -> State {
    std::fs::read(paths::root().join("update.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

/// Changes the file. One process at a time, and a power cut leaves the old or the new one.
pub fn change<T>(change: impl FnOnce(&mut State) -> T) -> std::io::Result<T> {
    let root = paths::root();
    std::fs::create_dir_all(&root)?;
    let lock =
        File::options().create(true).truncate(false).write(true).open(root.join("state.lock"))?;
    lock.lock()?;
    let mut state = load();
    let result = change(&mut state);
    let new = root.join("update.json.new");
    let mut file = File::create(&new)?;
    file.write_all(&serde_json::to_vec_pretty(&state)?)?;
    file.sync_all()?;
    std::fs::rename(&new, root.join("update.json"))?;
    super::versions::sync_folder(&root);
    Ok(result)
}

pub fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}
