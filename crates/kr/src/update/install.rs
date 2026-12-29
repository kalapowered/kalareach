// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! One update: look, download beside the old one, check, let it test itself, and only then point
//! `bin/kr` to it. Anything that fails leaves the old version as it was.

use super::manifest::{self, File};
use super::{VERSION, fetch, state, versions};
use anyhow::{Context, bail, ensure};
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

/// How long the new version has to test itself.
const SELFTEST: Duration = Duration::from_secs(60);

pub enum Outcome {
    /// Nothing to do. The version that is installed.
    Newest(String),
    Updated {
        from: String,
        to: String,
    },
    /// The newest version didn't start here before, so it waits for the one after it.
    Skipped {
        newest: String,
        kept: String,
    },
    /// Another process is at it.
    Busy,
}

/// Looks for a newer version on this computer's channel and installs it. `updating` hears `true`
/// when a download begins and `false` if it came to nothing.
pub async fn install_newest(updating: &(dyn Fn(bool) + Sync)) -> anyhow::Result<Outcome> {
    let Some(lock) = versions::lock_updates()? else { return Ok(Outcome::Busy) };
    let state = state::change(|state| {
        state.checked = state::now();
        state.clone()
    })?;
    let client = crate::web::client()?;
    let mut found = fetch::manifest(&client, state.channel()).await?;
    // Until there is a first tried version, everybody gets the test ones.
    if found.is_none() && !state.test {
        found = fetch::manifest(&client, "test").await?;
    }
    let current = versions::installed().unwrap_or_else(|| VERSION.to_owned());
    let Some(found) = found.filter(|found| manifest::is_newer(&found.version, &current)) else {
        return Ok(Outcome::Newest(current));
    };
    if state.bad.contains(&found.version) {
        return Ok(Outcome::Skipped { newest: found.version, kept: current });
    }
    let file = found
        .files
        .get(&manifest::this_system())
        .context("The new version has nothing for this kind of computer.")?;

    updating(true);
    let taken = take(&client, file, &found.version, &current).await;
    if taken.is_err() {
        updating(false);
    }
    taken?;
    versions::remove_unused(&lock, &[&current, &found.version]);
    Ok(Outcome::Updated { from: current, to: found.version })
}

async fn take(
    client: &reqwest::Client,
    file: &File,
    version: &str,
    current: &str,
) -> anyhow::Result<()> {
    let beside = versions::folder(&format!(".new-{version}"));
    let remove = |folder: &Path| match std::fs::remove_dir_all(folder) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    };
    remove(&beside)?;
    std::fs::create_dir_all(&beside).map_err(fetch::disk)?;
    let ready = async {
        fetch::program(client, file, &beside).await?;
        test(&beside.join("kr"), version).await
    }
    .await;
    if let Err(error) = ready {
        let _ = remove(&beside);
        return Err(error);
    }

    let folder = versions::folder(version);
    remove(&folder)?;
    std::fs::rename(&beside, &folder).map_err(fetch::disk)?;
    versions::sync_folder(&crate::paths::versions());
    // On trial before it takes over, so a power cut can't leave it in charge without one.
    state::change(|state| {
        let trial =
            state::Trial { version: version.to_owned(), previous: current.to_owned(), starts: 0 };
        state.trial = Some(trial);
    })
    .map_err(fetch::disk)?;
    versions::point_to(version).map_err(fetch::disk)
}

/// Runs the new program's own test, in an empty home of its own.
async fn test(program: &Path, version: &str) -> anyhow::Result<()> {
    let home = Scratch::new()?;
    let output = home.0.join("selftest.out");
    let mut command = tokio::process::Command::new(program);
    command
        .arg("selftest")
        .env("KR_HOME", &home.0)
        .env_remove("KR_SESSION")
        .stdin(Stdio::null())
        .stdout(std::fs::File::create(&output)?)
        .stderr(Stdio::null())
        .kill_on_drop(true);
    #[cfg(unix)]
    command.process_group(0);
    let mut child = command.spawn().context("The new version doesn't run on this computer.")?;
    let Ok(status) = tokio::time::timeout(SELFTEST, child.wait()).await else {
        // What it started goes with it.
        #[cfg(unix)]
        if let Some(group) = child.id() {
            // SAFETY: a plain system call. The child isn't reaped yet, so the group is its own.
            unsafe { libc::killpg(group as libc::pid_t, libc::SIGKILL) };
        }
        bail!("The new version didn't finish its own check in time.");
    };
    let said = std::fs::read_to_string(&output).unwrap_or_default();
    ensure!(
        status?.success() && said.lines().last() == Some(&format!("ok {version}")),
        "The new version failed its own check."
    );
    Ok(())
}

/// A folder of our own with a short name, because sockets go in it.
struct Scratch(std::path::PathBuf);

impl Scratch {
    fn new() -> anyhow::Result<Scratch> {
        let mut random = [0; 6];
        ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut random)
            .ok()
            .context("The system gives no random numbers.")?;
        let base = if cfg!(unix) { "/tmp".into() } else { std::env::temp_dir() };
        let folder = base.join(format!("kr-test-{}", data_encoding::HEXLOWER.encode(&random)));
        #[cfg_attr(windows, allow(unused_mut))]
        let mut new = std::fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut new, 0o700);
        new.create(&folder)?;
        Ok(Scratch(folder))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
