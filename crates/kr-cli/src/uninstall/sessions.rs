//! This host's own live sessions, how uninstall ends them when the person asked it to, and the
//! other environments that the store records, which uninstall leaves alone.

use std::process::Stdio;
use std::time::{Duration, Instant};

use kr_client::shown;
use kr_client::shown::Shown;
use kr_ipc::identity::{ProcessState, process_state};
use kr_ipc::install::Store;
use kr_ipc::paths::{EnvironmentPaths, HostPaths, RUNTIME_DIR_VARIABLE, STATE_DIR_VARIABLE};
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

/// The live sessions of this host's own environment.
pub(super) struct Live {
    /// The environment.
    pub(super) environment: EnvironmentId,
    /// The display number of each session whose worker runs.
    pub(super) displays: Vec<DisplayNumber>,
}

/// An environment that the store records besides this host's own.
pub(super) struct Other {
    /// Its identity.
    pub(super) id: EnvironmentId,
    /// Its folders.
    pub(super) paths: EnvironmentPaths,
    /// The roots it was started with.
    pub(super) host: HostPaths,
}

/// The other environments that the store records.
#[derive(Default)]
pub(super) struct Others {
    /// Those that could be looked at.
    pub(super) known: Vec<Other>,
    /// Those that could not, each said with its roots and why.
    pub(super) unreached: Vec<Shown>,
}

/// What stops the removal when the sessions of an environment cannot be read.
fn unreadable(environment: EnvironmentId, why: &Shown) -> CliError {
    CliError::Other(shown!(
        "the sessions of environment {} could not be listed: {}. Nothing was removed.",
        environment,
        *why
    ))
}

/// The environments that the store records besides this host's own, which uninstall leaves alone.
///
/// # Errors
///
/// Fails when the store's record of environments cannot be read.
pub(super) fn others(paths: &HostPaths, store: Option<&Store>) -> Result<Others> {
    let mut found = Others::default();
    let Some(store) = store else {
        return Ok(found);
    };
    let own = paths.recorded_environment_id()?;
    let surveyed = inventory::environments(store)?;
    for environment in surveyed.environments {
        if Some(environment.environment_id) != own {
            found.known.push(Other {
                id: environment.environment_id,
                paths: environment.paths,
                host: environment.host,
            });
        }
    }
    for lost in surveyed.unreached {
        found.unreached.push(shown!(
            "the roots {} and {} could not be looked at: {}",
            Shown::root(&lost.runtime_root),
            Shown::root(&lost.state_root),
            lost.reason
        ));
    }
    Ok(found)
}

/// The live sessions of this host's own environment. A session is live while its worker's process
/// runs, whether or not the worker answers; a descriptor whose process has ended is not.
///
/// # Errors
///
/// Fails when the descriptors cannot be read whole, or when whether a worker's process runs cannot
/// be read: what cannot be read is not taken to be empty.
pub(super) fn live(paths: &HostPaths) -> Result<Option<Live>> {
    let Some(environment) = paths.recorded_environment_id()? else {
        return Ok(None);
    };
    let entries = kr_ipc::descriptor::read_all(&paths.environment(environment))
        .map_err(|error| unreadable(environment, &Shown::ipc(&error)))?;
    let mut displays = Vec::new();
    for entry in entries {
        let descriptor = entry.descriptor.map_err(|_| {
            unreadable(
                environment,
                &shown!("{} could not be read", Shown::root(&entry.path)),
            )
        })?;
        match process_state(&descriptor.process_start_identity) {
            ProcessState::Ended => {}
            ProcessState::Running => displays.push(descriptor.display_number),
            ProcessState::Unknown { .. } => {
                return Err(unreadable(
                    environment,
                    &shown!(
                        "whether the worker of session {} runs could not be read",
                        descriptor.display_number.get()
                    ),
                ));
            }
        }
    }
    Ok((!displays.is_empty()).then_some(Live {
        environment,
        displays,
    }))
}

/// What a person is told about sessions that are live.
pub(super) fn said(live: &Live) -> Shown {
    let mut said = shown!("environment {} has live sessions:", live.environment);
    for display in &live.displays {
        said = shown!("{} {}", said, display.get());
    }
    said
}

/// Asks each live session to close, with this program's own `kr close` under this host's own
/// roots, and waits for them to be gone. A `kr close` that passes its bound is ended and collected
/// when its handle is dropped, never left running.
///
/// # Errors
///
/// Fails when a session is still live when the wait ends, or when the sessions can no longer be
/// read.
pub(super) async fn end(paths: &HostPaths, live: &Live) -> Result<()> {
    let program = kr_ipc::install::this_process()
        .map_err(|error| {
            CliError::Other(shown!(
                "the sessions cannot be closed: this program could not be found: {}",
                crate::update::said(error)
            ))
        })?
        .own(kr_ipc::install::Program::Kr);
    for display in &live.displays {
        let mut close = tokio::process::Command::new(&program);
        close
            .args(["close", &display.get().to_string(), "--environment"])
            .arg(live.environment.to_string())
            .env(RUNTIME_DIR_VARIABLE, paths.runtime_root())
            .env(STATE_DIR_VARIABLE, paths.state_root())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            // The one place this command ends a process, and only its own child: it is ended
            // through the handle of the `kr close` that this function started and still holds,
            // never by a number from a file or a table, and the handle is dropped, so the child is
            // collected, at the bound above. Its case runs on the build host only, with a stand-in
            // `kr close` that hangs, and no row mutates this line or the wait around it.
            .kill_on_drop(true);
        // The answer is read from the sessions themselves below, not from the exit status.
        if let Ok(mut child) = close.spawn() {
            let _ = tokio::time::timeout(CLOSE_BOUND, child.wait()).await;
        }
    }
    let limit = Instant::now() + GONE_BOUND;
    loop {
        let Some(remaining) = self::live(paths)? else {
            return Ok(());
        };
        if Instant::now() >= limit {
            return Err(CliError::Other(shown!(
                "sessions did not end within {} seconds, so nothing more was removed: {}",
                GONE_BOUND.as_secs(),
                self::said(&remaining)
            )));
        }
        tokio::time::sleep(GONE_POLL).await;
    }
}
