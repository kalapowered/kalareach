// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! One update: look, download beside the old one, check, let it test itself, and only then point
//! `bin/kr` to it. Anything that fails leaves the old version as it was.

use super::manifest::{self, File};
use super::{VERSION, fetch, run, state, versions};
use crate::plugins::{self, list};
use anyhow::{Context, bail, ensure};
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

/// How long the new version has to test itself.
const SELFTEST: Duration = Duration::from_secs(60);
/// A version doesn't wait longer than this for the plugins.
const PLUGINS: Duration = Duration::from_secs(3 * 60);
/// A version that failed its own check isn't downloaded again for this long.
const LATER: u64 = 24 * 60 * 60;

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

/// Looks for newer plugins and a newer version on this computer's channel, and installs them.
/// `no_plugins` hears why the plugins can't be had, which holds no version back.
pub async fn install_newest(no_plugins: impl Fn(&anyhow::Error)) -> anyhow::Result<Outcome> {
    // Never anything new where KalaReach was taken off, also not while waiting for the lock.
    let installed_here = || {
        ensure!(crate::paths::versions().is_dir(), "KalaReach isn't installed.");
        Ok(())
    };
    installed_here()?;
    let Some(lock) = versions::lock_updates()? else { return Ok(Outcome::Busy) };
    installed_here()?;
    versions::remove_unused(&lock);
    let mut state = state::change(|state| {
        state.tried = state::now();
        state.clone()
    })?;
    let client = crate::web::client()?;
    let mut found = None;
    if state.test && !state.chosen {
        // On test only for want of a stable version. Once there is one for this computer, that
        // is over. A list that can't be fetched or trusted changes nothing.
        let stable = fetch::manifest(&client, "stable").await.ok().flatten();
        if let Some(stable) =
            stable.filter(|stable| stable.files.contains_key(&manifest::this_system()))
        {
            // `kr update --test` may have been typed while the list was on its way.
            state = state::change(|state| {
                state.test &= state.chosen;
                state.clone()
            })?;
            found = (!state.test).then_some(stable);
        }
    }
    // New and changed plugins come between versions, whatever happens to the version. The lock keeps
    // two looks from writing over each other, and anything from being written while KalaReach is
    // taken off.
    let before = plugins::stamp();
    let fetched = tokio::time::timeout(PLUGINS, list::fetch(&client, state.channel())).await;
    if let Err(error) = fetched.context("That takes too long.").flatten() {
        no_plugins(&error);
    }
    // The main process takes them up now, so that the next program that starts has them.
    if plugins::stamp() != before
        && let Some(main) = run::main_process()
    {
        run::ask(main);
    }
    if found.is_none() {
        found = fetch::manifest(&client, state.channel()).await?;
    }
    state::change(|state| state.checked = state::now())?;
    let current = versions::installed().unwrap_or_else(|| VERSION.to_owned());
    let Some(found) = found.filter(|found| manifest::is_newer(&found.version, &current)) else {
        return Ok(Outcome::Newest(current));
    };
    let failed = state
        .failed
        .as_ref()
        .is_some_and(|failed| failed.version == found.version && state::since(failed.at) < LATER);
    if failed || state.bad.contains(&found.version) {
        return Ok(Outcome::Skipped { newest: found.version, kept: current });
    }
    let file = found
        .files
        .get(&manifest::this_system())
        .context("The new version has nothing for this kind of computer.")?;
    take(&client, file, &found.version, &current, state.test).await?;
    Ok(Outcome::Updated { from: current, to: found.version })
}

async fn take(
    client: &reqwest::Client,
    file: &File,
    version: &str,
    current: &str,
    test_channel: bool,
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
        let tested = selftest(&beside.join(versions::PROGRAM), version).await;
        if tested.is_err() {
            let failed = state::Failed { version: version.to_owned(), at: state::now() };
            state::change(|state| state.failed = Some(failed))?;
        }
        tested
    }
    .await;
    if let Err(error) = ready {
        let _ = remove(&beside);
        return Err(error);
    }

    let folder = versions::folder(version);
    remove(&folder)?;
    versions::sync_folder(&beside);
    // Somebody may have changed their mind, or installed another version, during the download.
    ensure!(state::load().test == test_channel, "The setting changed. Run kr update again.");
    ensure!(
        versions::installed().is_none_or(|installed| installed == current),
        "Another version was installed meanwhile. Run kr update again."
    );
    std::fs::rename(&beside, &folder).map_err(fetch::disk)?;
    versions::sync_folder(&crate::paths::versions());
    // On trial before it takes over, so a power cut can't leave it in charge without one.
    put_on_trial(version, current).map_err(fetch::disk)?;
    versions::point_to(version).map_err(fetch::disk)
}

/// Marks a version that is about to take over from `current`.
pub fn put_on_trial(version: &str, current: &str) -> std::io::Result<()> {
    state::change(|state| {
        // While one is on trial, the one to go back to is still the one that was proven, also when
        // the one on trial never got to take over.
        let previous = match state.trial.take() {
            Some(trial) if trial.previous != version => trial.previous,
            _ => current.to_owned(),
        };
        state.trial = Some(state::Trial { version: version.to_owned(), previous, starts: 0 });
    })
}

/// The same test for a version that somebody installs over another.
pub fn check(program: &Path, version: &str) -> anyhow::Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    runtime.block_on(selftest(program, version))
}

/// Runs the new program's own test, in an empty home of its own.
async fn selftest(program: &Path, version: &str) -> anyhow::Result<()> {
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
    // Everything that it starts ends with this, because a group can't be ended on Windows.
    #[cfg(windows)]
    let _job = child.raw_handle().map(crate::system::end_with_us).transpose()?;
    let group = child.id();
    let Ok(status) = tokio::time::timeout(SELFTEST, child.wait()).await else {
        clean_up(&home.0, group);
        bail!("The new version didn't finish its own check in time.");
    };
    let said = std::fs::read_to_string(&output).unwrap_or_default();
    let passed = status?.success() && said.lines().last() == Some(&format!("ok {version}"));
    if !passed {
        clean_up(&home.0, group);
    }
    ensure!(passed, "The new version failed its own check.");
    Ok(())
}

/// A check that hangs or crashes leaves what it started behind: a main process in its group, and a
/// holder that is nobody's child.
fn clean_up(home: &Path, group: Option<u32>) {
    // Windows ends what it started with the job that it is in.
    #[cfg(windows)]
    let _ = group;
    #[cfg(unix)]
    if let Some(group) = group {
        // SAFETY: a plain system call. The number stays taken while anything of the group runs.
        unsafe { libc::killpg(group as libc::pid_t, libc::SIGKILL) };
    }
    let sockets = std::fs::read_dir(home.join("run/s")).into_iter().flatten().flatten();
    for entry in sockets {
        if let Ok(mut holder) = kr_hold::Conn::connect(&entry.path(), "update", false) {
            let _ = holder.close();
        }
    }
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
