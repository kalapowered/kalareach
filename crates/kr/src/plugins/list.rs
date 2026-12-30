// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The signed list of plugins, which brings new and changed ones between releases. Like the list
//! of versions, its first line holds signatures of the release keys and the rest is JSON. It is
//! the whole set, never a change to one, and its number only grows. A program that it leaves out
//! stays as it came with `kr`.

use crate::{paths, system, update};
use anyhow::{Context, ensure};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::PathBuf;
use std::time::Duration;

#[derive(Debug, Serialize, Deserialize)]
pub struct List {
    /// "stable" or "test".
    pub channel: String,
    /// Higher is newer. The plugins that come with `kr` have one too.
    pub serial: u64,
    /// The files by their path, such as "nano.toml".
    pub plugins: BTreeMap<String, String>,
}

/// Text files of a few kilobytes each.
const LARGEST: usize = 1 << 20;
const LONGEST: Duration = Duration::from_secs(60);

/// The list that was fetched last, if it is still ours.
pub fn stored() -> Option<List> {
    let bytes = std::fs::read(file()).ok()?;
    open(&bytes, &kr_brand::RELEASE_KEYS).ok()
}

/// Where it is kept, as it came.
pub fn file() -> PathBuf {
    paths::root().join("plugins.list")
}

fn open(bytes: &[u8], keys: &[&str]) -> anyhow::Result<List> {
    let body = update::manifest::signed(bytes, keys)?;
    serde_json::from_slice(body).context("this is no list of plugins")
}

/// Gets the channel's list and keeps it if it is newer than what is here. Only under the lock of
/// the updates.
pub async fn fetch(client: &reqwest::Client, channel: &str) -> anyhow::Result<()> {
    // After a change of channel, the other one's list no longer counts.
    if stored().is_some_and(|list| list.channel != channel) {
        std::fs::remove_file(file()).map_err(update::fetch::disk)?;
    }
    let url = format!("{}/{channel}.plugins", update::fetch::downloads());
    let bytes = tokio::time::timeout(LONGEST, update::fetch::small(client, &url, LARGEST))
        .await
        .context("The download server takes too long to answer.")??;
    let Some(bytes) = bytes else { return Ok(()) };
    let list =
        open(&bytes, &kr_brand::RELEASE_KEYS).context("The list of plugins can't be trusted")?;
    ensure!(list.channel == channel, "The list of plugins is for another channel.");
    ensure!(!list.plugins.is_empty(), "The list of plugins is empty.");
    // An old list that is served again changes nothing.
    let here = stored().map_or(kr_plugins::SERIAL, |stored| stored.serial.max(kr_plugins::SERIAL));
    if list.serial > here {
        let new = file().with_extension("new");
        let mut out = std::fs::File::create(&new).map_err(update::fetch::disk)?;
        out.write_all(&bytes).map_err(update::fetch::disk)?;
        out.sync_all().map_err(update::fetch::disk)?;
        system::make_private(&new)?;
        system::replace(&new, &file())?;
    }
    Ok(())
}
