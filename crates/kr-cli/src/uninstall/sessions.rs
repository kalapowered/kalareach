//! The live sessions of every environment that uses this host's store, and how uninstall ends them
//! when the person asked it to.

use std::process::Stdio;
use std::time::{Duration, Instant};

use kr_client::shown;
use kr_client::shown::Shown;
use kr_ipc::install::Store;
use kr_ipc::paths::{EnvironmentPaths, HostPaths};
use kr_protocol::ids::EnvironmentId;
use kr_protocol::session::DisplayNumber;

use crate::error::{CliError, Result};
use crate::update::inventory;

/// How long one `kr close` is given to say that it has finished.
const CLOSE_BOUND: Duration = Duration::from_secs(30);

/// How long the sessions are given to be gone after every close has been asked.
const GONE_BOUND: Duration = Duration::from_secs(30);

/// How long the look at the sessions waits between two looks while they go.
const GONE_POLL: Duration = Duration::from_millis(500);

/// The live sessions of one environment.
pub(super) struct Live {
    /// The environment.
    pub(super) environment: EnvironmentId,
    /// The display number of each session whose worker answers.
    pub(super) displays: Vec<DisplayNumber>,
}

/// What stops the removal when the sessions of an environment cannot be read.
fn unreadable(environment: EnvironmentId, why: &Shown) -> CliError {
    CliError::Other(shown!(
        "the sessions of environment {} could not be listed: {}. Nothing was removed.",
        environment,
        *why
    ))
}

/// Every environment whose state this host's store records, and this host's own.
pub(super) fn environments(
    paths: &HostPaths,
    store: Option<&Store>,
) -> Result<Vec<(EnvironmentId, EnvironmentPaths)>> {
    let mut found: Vec<(EnvironmentId, EnvironmentPaths)> = Vec::new();
    if let Some(store) = store {
        for environment in inventory::environments(store)?.environments {
            found.push((environment.environment_id, environment.paths));
        }
    }
    if let Some(id) = paths.recorded_environment_id()?
        && !found.iter().any(|(known, _)| *known == id)
    {
        found.push((id, paths.environment(id)));
    }
    Ok(found)
}

/// The live sessions of every environment that uses the store, each environment with at least one.
///
/// # Errors
///
/// Fails when the store's environments cannot be listed, or when the descriptors of one cannot be
/// read whole: what cannot be read is not taken to be empty.
pub(super) async fn live(paths: &HostPaths, store: Option<&Store>) -> Result<Vec<Live>> {
    let mut lives = Vec::new();
    for (environment, environment_paths) in environments(paths, store)? {
        let entries = kr_ipc::descriptor::read_all(&environment_paths)
            .map_err(|error| unreadable(environment, &Shown::ipc(&error)))?;
        if let Some(entry) = entries.iter().find(|entry| entry.descriptor.is_err()) {
            return Err(unreadable(
                environment,
                &shown!("{} could not be read", Shown::root(&entry.path)),
            ));
        }
        if entries.is_empty() {
            continue;
        }
        let displays: Vec<DisplayNumber> = inventory::described(&environment_paths)
            .await
            .into_iter()
            .map(|stated| stated.display)
            .collect();
        if !displays.is_empty() {
            lives.push(Live {
                environment,
                displays,
            });
        }
    }
    Ok(lives)
}

/// What a person is told about sessions that are live.
pub(super) fn said(lives: &[Live]) -> Vec<Shown> {
    lives
        .iter()
        .map(|live| {
            let mut said = shown!("environment {} has live sessions:", live.environment);
            for display in &live.displays {
                said = shown!("{} {}", said, display.get());
            }
            said
        })
        .collect()
}

/// Asks each live session to close, with this program's own `kr close`, and waits for them to be
/// gone.
///
/// # Errors
///
/// Fails when a session is still live when the wait ends, or when the sessions can no longer be
/// read.
pub(super) async fn end(paths: &HostPaths, store: Option<&Store>, lives: &[Live]) -> Result<()> {
    let program = kr_ipc::install::this_process()
        .map_err(|error| {
            CliError::Other(shown!(
                "the sessions cannot be closed: this program could not be found: {}",
                crate::update::said(error)
            ))
        })?
        .own(kr_ipc::install::Program::Kr);
    for live in lives {
        for display in &live.displays {
            let mut close = tokio::process::Command::new(&program);
            close
                .args(["close", &display.get().to_string(), "--environment"])
                .arg(live.environment.to_string())
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            // The answer is read from the sessions themselves below, not from the exit status.
            let _ = tokio::time::timeout(CLOSE_BOUND, close.status()).await;
        }
    }
    let limit = Instant::now() + GONE_BOUND;
    loop {
        let remaining = self::live(paths, store).await?;
        if remaining.is_empty() {
            return Ok(());
        }
        if Instant::now() >= limit {
            let said = self::said(&remaining);
            return Err(CliError::Other(shown!(
                "sessions did not end within {} seconds, so nothing more was removed: {}",
                GONE_BOUND.as_secs(),
                said.first().cloned().unwrap_or_else(|| Shown::said("none"))
            )));
        }
        tokio::time::sleep(GONE_POLL).await;
    }
}
