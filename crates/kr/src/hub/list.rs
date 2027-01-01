// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! `sessions.json`: the open sessions and their folders, so that they come back after a reboot.

use super::Hub;
use crate::{paths, system};
use serde::{Deserialize, Serialize};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

/// How long a change waits. A computer that shuts down ends sessions too, and the main process
/// hears of its own end within this time, so that the list stays as it was.
pub const SETTLE: Duration = Duration::from_secs(1);

/// How long it waits at most where one session after the other ends, as with a script that opens them.
const SETTLE_AT_MOST: Duration = Duration::from_secs(10);

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Saved {
    /// Which start of the computer this was written in.
    pub boot: String,
    /// And which sign-in of the person, where the sessions end with it. Empty if that isn't known.
    pub sign_in: String,
    pub sessions: Vec<Entry>,
    /// Folders that sessions were in, the newest first.
    pub recent: Vec<String>,
    /// Sessions of windows that have taken the place of one from before a reboot.
    pub stood_for: Vec<String>,
    /// A window has said since this start of the computer which sessions wait for one.
    pub told: bool,
}

impl Saved {
    /// The person has signed out since, which ended their programs, and signed in again. Somebody
    /// may be signed in twice: while the one of the list lasts, what is gone has ended by itself.
    pub fn signed_out(&self) -> bool {
        let here = system::sign_in();
        !self.sign_in.is_empty()
            && !here.is_empty()
            && self.sign_in != here
            && !system::signed_in(&self.sign_in)
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Entry {
    pub id: String,
    pub number: u32,
    pub folder: String,
    /// A window has shown it.
    pub had_window: bool,
    /// Nobody ever typed into it, so there is nothing to come back to after a reboot. An earlier
    /// version doesn't say, and then it counts as used.
    pub untouched: bool,
    /// Started again after a reboot and not used since.
    pub restored: bool,
    /// How many restarts it has come back through like that.
    pub unused: u32,
    /// Its holder is still to be started, after a reboot.
    pub start: bool,
    pub agent: Option<Agent>,
}

/// The coding agent whose conversation a session is in. A reboot ends it, and what is noted here
/// opens the conversation again.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Agent {
    /// Its plugin.
    pub app: String,
    pub name: String,
    /// What follows its command, such as `--resume 40f2a499`.
    pub opens: String,
    /// The words that began a command in the line that started it. One may be an alias for it.
    pub typed: String,
    /// It opens the conversation only here.
    pub folder: String,
    /// How the last message to it began, which tells two in one folder apart. The conversation
    /// itself doesn't outlast a restart. Filled in as the list is written.
    pub said: String,
    /// The computer restarted, and it hasn't been opened since.
    pub stopped: bool,
    /// But something else was run.
    pub passed: bool,
    /// The agent has left. That may be the first sign that the computer goes down.
    #[serde(skip)]
    pub left: bool,
}

pub fn load() -> Saved {
    let file = paths::sessions();
    let Ok(json) = std::fs::read(&file) else { return Saved::default() };
    serde_json::from_slice(&json).unwrap_or_else(|error| {
        // Put aside before the next write takes its place, so that somebody can still look.
        tracing::warn!("couldn't read the list of sessions: {error}");
        let _ = std::fs::rename(&file, file.with_extension("bad"));
        Saved::default()
    })
}

pub fn write(saved: &Saved) -> std::io::Result<()> {
    system::write_whole(&paths::sessions(), &serde_json::to_vec_pretty(saved)?)
}

/// Writes the list as it is now. One at a time, so that an older one never lands on a newer one.
pub fn save(hub: &Hub) -> std::io::Result<()> {
    static WRITING: Mutex<()> = Mutex::new(());
    let _one = WRITING.lock().unwrap_or_else(PoisonError::into_inner);
    let listed = hub.listed();
    // Stopped by now: what has ended since is to stay in the list.
    if hub.frozen() {
        return Ok(());
    }
    write(&listed)
}

/// Writes the list whenever it changed, until the disk has it. A list left behind would bring
/// closed sessions back after a reboot, and not the newer ones.
pub async fn keep(hub: Arc<Hub>) {
    let mut behind = false;
    loop {
        // A list that the disk didn't take is tried again without a change. A change that comes
        // meanwhile waits as long as any other, so that what a shutdown ends stays on the list.
        if behind {
            let _ = tokio::time::timeout(SETTLE, hub.list.notified()).await;
        } else {
            hub.list.notified().await;
        }
        // A session that ends after the change waits as long from its own end on.
        let (mut rest, since) = (SETTLE, Instant::now());
        while !rest.is_zero() && since.elapsed() < SETTLE_AT_MOST {
            tokio::time::sleep(rest).await;
            rest = hub.settles();
        }
        if hub.frozen() {
            return;
        }
        // Waiting for the disk is nothing for the threads that everything shares.
        let hub = hub.clone();
        let written = tokio::task::spawn_blocking(move || save(&hub)).await;
        // Once, not for every try.
        if let Ok(Err(error)) = &written
            && !behind
        {
            tracing::warn!("couldn't write the list of sessions: {error}");
        }
        behind = !matches!(written, Ok(Ok(())));
    }
}
