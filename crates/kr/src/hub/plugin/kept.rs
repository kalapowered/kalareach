// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Small values that a plugin keeps on this computer, in one file for each plugin.

use crate::{paths, system};
use std::collections::BTreeMap;
use std::sync::{Mutex, PoisonError};
use std::{fs, io};

/// All that one plugin keeps, with the names.
const MOST: usize = 64 * 1024;

/// Two instances of one plugin may write at the same time.
static ONE: Mutex<()> = Mutex::new(());

pub fn all(plugin: &str) -> BTreeMap<String, String> {
    let read = fs::read(paths::plugin_keeps(plugin)).ok();
    read.and_then(|json| serde_json::from_slice(&json).ok()).unwrap_or_default()
}

/// None forgets it. False if that would be too much.
pub fn keep(plugin: &str, name: String, value: Option<String>) -> io::Result<bool> {
    let _one = ONE.lock().unwrap_or_else(PoisonError::into_inner);
    let mut all = all(plugin);
    match value {
        Some(value) => all.insert(name, value),
        None => all.remove(&name),
    };
    if all.iter().map(|(name, value)| name.len() + value.len()).sum::<usize>() > MOST {
        return Ok(false);
    }
    let file = paths::plugin_keeps(plugin);
    if let Some(folder) = file.parent() {
        fs::create_dir_all(folder)?;
    }
    let new = file.with_extension("new");
    fs::write(&new, serde_json::to_vec(&all)?)?;
    system::make_private(&new)?;
    system::replace(&new, &file)?;
    Ok(true)
}
