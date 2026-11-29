//! What an automatic update does around the update itself: the gate that reads this host's policy
//! first, the exit each way it can end has, and the line it leaves in the store's log.
//!
//! `kr host update --automatic` is the update that a scheduler of the owner's own runs, and nobody
//! reads its exit as it happens. It changes the release only where the host's configuration
//! document says `automatic` and names a channel. A run that finds the host unready for it, or the
//! channel out of reach, or another update running or waiting, does nothing, says why and exits 0:
//! the next run goes on from where this one stopped. A run that refuses what it was offered, or
//! could not do what it set out to, exits 1, except that a failure with an exit of its own keeps
//! it: 2 for a usage error and 3 for a local failure. The update a person runs keeps every exit it
//! had.
//! Each run appends one line to `automatic-update.log` in the store, which nothing reads back: the
//! document, the store and the record decide what an update does.

use std::io::Write as _;

use kr_client::shown;
use kr_client::shown::{Said as _, Shown};
use kr_ipc::install::Store;
use kr_ipc::paths::HostPaths;
use kr_protocol::hostinfo::configuration::UpdatePolicy;
use kr_protocol::update::ReleaseName;

use super::Updated;
use crate::error::{CliError, Result};
use crate::output::{Asked, Line, Request};
use crate::stdout_line;

/// The log in the store that each automatic run adds one line to.
const LOG_FILE: &str = "automatic-update.log";

/// The size past which the log is emptied before a run writes to it, as the control daemon's log
/// is.
const LOG_LIMIT: u64 = 1024 * 1024;

/// What the policy says of this run.
pub enum Gate {
    /// The document chooses automatic updates and names a channel.
    Open,
    /// It does not: why, for the person who reads the log.
    Closed(Shown),
}

/// What the default environment's configuration document chooses for updates.
pub struct Choice {
    /// The policy; a document that holds none reads as manual.
    pub policy: UpdatePolicy,
    /// The channel's address, where one is named.
    pub source: Option<String>,
}

/// Reads what this host's configuration document chooses for updates.
///
/// # Errors
///
/// Returns a refusal when the document cannot be used, so that nothing it chooses is known.
pub fn choice(paths: &HostPaths) -> Result<Choice> {
    let environment = crate::resolve::select(paths, None)?;
    let loaded = crate::doctor::configuration::load(&environment.paths);
    if loaded.fails_closed() {
        return Err(CliError::Other(Shown::said(
            "this host's configuration document cannot be used, so whether this host updates \
             itself is not known; kr doctor shows what is wrong with it, and the document is put \
             right by hand: no update command mends it; kr host update --archive <file> updates \
             this host",
        )));
    }
    let updates = loaded.document.as_ref().map(|document| &document.updates);
    Ok(Choice {
        policy: updates
            .and_then(|updates| updates.policy())
            .unwrap_or(UpdatePolicy::Manual),
        source: updates
            .and_then(|updates| updates.source())
            .map(str::to_owned),
    })
}

/// A kind of host that no automatic update runs on, whatever its document chooses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unsupported {
    /// A Windows host: nothing of this release runs an automatic update there.
    Windows,
    /// A host whose releases a package manager installed and updates.
    PackageManager,
}

/// Says which kind of host this is, where it is one that no automatic update runs on.
///
/// # Errors
///
/// Returns the reason the record of a package manager could not be read.
pub fn unsupported(store: &Store) -> Result<Option<Unsupported>> {
    if cfg!(windows) {
        return Ok(Some(Unsupported::Windows));
    }
    Ok(super::installer(store)?.map(|_| Unsupported::PackageManager))
}

impl Unsupported {
    /// What an automatic run on such a host is refused with.
    fn refusal(self, store: &Store) -> Shown {
        match self {
            Self::Windows => Shown::said(
                "automatic updates are not available on Windows in this release; kr host update \
                 --archive <file> updates this host",
            ),
            Self::PackageManager => shown!(
                "a package manager installed this host's releases, as {} records, and it updates \
                 them, so an automatic update of kr would work against it; update kr with that \
                 package manager, and kr host update --policy manual ends this refusal",
                Shown::root(&store.root().join("installer"))
            ),
        }
    }
}

/// What `kr host versions` says of the choice: the words of the policy that is in force, and where
/// this host is one that no automatic update runs on, that no run happens.
#[must_use]
pub fn choice_lines(choice: Option<&Choice>, unsupported: Option<Unsupported>) -> Vec<Line> {
    match choice {
        None => vec![stdout_line!(
            "updates.policy is not known: this host's configuration document cannot be used; kr \
             doctor shows why."
        )],
        Some(Choice {
            policy: UpdatePolicy::Automatic,
            source: Some(source),
        }) if unsupported.is_some() => vec![match unsupported {
            Some(Unsupported::Windows) => stdout_line!(
                "updates.policy is automatic and names {}, but this host runs no automatic \
                 update, because automatic updates are not available on Windows in this release; \
                 kr host update --policy manual takes the choice back.",
                Asked::text(Request::Updates, source)
            ),
            _ => stdout_line!(
                "updates.policy is automatic and names {}, but this host runs no automatic \
                 update, because a package manager installed its releases and updates them; kr \
                 host update --policy manual takes the choice back.",
                Asked::text(Request::Updates, source)
            ),
        }],
        Some(Choice {
            policy: UpdatePolicy::Automatic,
            source: Some(source),
        }) => vec![stdout_line!(
            "updates.policy is automatic: when kr host update --automatic runs, this host reads \
             {}, and installs the newest release the update channel has signed for this system, \
             as kr host update does, and keeps the release before it for kr host rollback, where \
             its stores permit. Running sessions keep the release they started from. The control \
             daemon restarts, and a new session is refused while it does. This release installs \
             no timer: a scheduler of your own runs kr host update --automatic. A new channel \
             root, a release that drops a protocol major this host accepts, and a release that is \
             not above one this host rolled back from are never installed this way: kr host \
             update --archive <file> takes them.",
            Asked::text(Request::Updates, source)
        )],
        Some(_) => vec![stdout_line!(
            "updates.policy is manual: this host changes release only when you run kr host \
             update."
        )],
    }
}

/// Reads this host's policy, before an automatic run does anything else. A policy of `automatic`
/// with no source is a document that cannot be used, so it is a refusal and not a closed gate.
///
/// A manual policy is read before the kind of host is: it ends the run with exit 0 on every host,
/// and only the words that say what to do instead depend on the kind.
///
/// # Errors
///
/// Returns a refusal when the document cannot be used, so that the policy is not known, and where
/// the policy is automatic but this host is a Windows one, or one whose releases a package manager
/// keeps: neither is updated by itself.
pub fn gate(paths: &HostPaths, store: &Store) -> Result<Gate> {
    let choice = choice(paths)?;
    let here = unsupported(store);
    if choice.policy != UpdatePolicy::Automatic {
        return Ok(Gate::Closed(Shown::said(match here {
            Ok(Some(Unsupported::Windows)) => {
                "this host's update policy is manual, so this automatic update did nothing; \
                 automatic updates are not available on Windows in this release, and kr host \
                 update --archive <file> updates this host"
            }
            Ok(Some(Unsupported::PackageManager)) => {
                "this host's update policy is manual, so this automatic update did nothing; a \
                 package manager installed this host's releases and updates them, so update kr \
                 with that package manager"
            }
            _ => {
                "this host's update policy is manual, so this automatic update did nothing; kr \
                 host update --policy automatic --source <address> chooses automatic updates"
            }
        })));
    }
    if let Some(kind) = here? {
        return Err(CliError::Other(kind.refusal(store)));
    }
    Ok(Gate::Open)
}

/// How an automatic run ended, in the word its log line carries and in the result the command
/// ends with.
///
/// An update that waits is an exit 9 for a person, who runs it again once what holds it has
/// changed. Nobody is there to read that exit when a scheduler runs the command, and the next run
/// goes on, so here it is an exit 0 with the reason said.
pub fn ended(result: Result<Updated>, current: &ReleaseName) -> (&'static str, Result<Updated>) {
    match result {
        Ok(updated) if updated.skipped.is_some() => ("skipped", Ok(updated)),
        Ok(updated) if updated.source == updated.target => ("current", Ok(updated)),
        Ok(updated) => ("updated", Ok(updated)),
        Err(CliError::UpdateDeferred(why)) => ("waits", Ok(Updated::skipped(current.clone(), why))),
        Err(error) => ("failed", Err(error)),
    }
}

/// Adds the line for a run that ended as `outcome` to the store's log. A line that cannot be
/// written is said on standard error, and changes nothing about how the run ended.
pub fn record(store: &Store, current: &ReleaseName, outcome: &str, ended: &Result<Updated>) {
    let (target, reason) = match ended {
        Ok(updated) if updated.skipped.is_none() => (Some(&updated.target), None),
        Ok(updated) => (None, updated.skipped.clone()),
        Err(error) => (None, Some(error.said())),
    };
    let line = format!(
        "{} {} {} {} {}\n",
        jiff::Timestamp::now().strftime("%Y-%m-%dT%H:%M:%SZ"),
        outcome,
        crate::shown::release(current),
        target.map_or_else(
            || "none".to_owned(),
            |target| crate::shown::release(target).to_string()
        ),
        reason.map_or_else(
            || "-".to_owned(),
            |reason| reason.to_string().replace('\n', " ")
        ),
    );
    if let Err(error) = append(store, &line) {
        let _ = writeln!(
            std::io::stderr(),
            "{}",
            shown!(
                "this automatic update could not be recorded in {}: {}",
                Shown::root(&store.root().join(LOG_FILE)),
                Shown::io(&error)
            )
        );
    }
}

/// Appends `line` to the log, never through a link and never waiting on it, emptying the log first
/// when it has grown past [`LOG_LIMIT`].
fn append(store: &Store, line: &str) -> std::io::Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.append(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        // FILE_FLAG_OPEN_REPARSE_POINT: a link is opened as itself and never as what it names, and
        // the check below that the file is a file then refuses it.
        options.custom_flags(0x0020_0000);
    }
    let mut file = options.open(store.root().join(LOG_FILE))?;
    let about = file.metadata()?;
    if !about.is_file() {
        return Err(std::io::Error::other("it is not a file"));
    }
    if about.len() > LOG_LIMIT {
        file.set_len(0)?;
    }
    file.write_all(line.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// KR-REQ-26.09: a run that fails ends as it failed: its line says `failed`, and the command
    /// ends with the error it met, whose exit and words are its own. A usage error exits 2, a host
    /// that is unavailable exits 3, and so does a local failure of the IPC.
    #[test]
    fn a_run_that_fails_ends_with_the_exit_and_the_words_of_its_error() {
        let current = ReleaseName::new("0.1.0+aaaaaaaaaaaa").expect("a release");
        let failures = [
            (
                CliError::Usage(Shown::said("this host has no update channel")),
                2,
            ),
            (
                CliError::HostUnavailable(Shown::said("the store holds no record of releases")),
                3,
            ),
            (
                CliError::Ipc(kr_ipc::IpcError::SocketPathTooLong {
                    path: std::path::PathBuf::from("/a/very/long/path/to/the/socket"),
                    len: 104,
                    limit: 103,
                }),
                3,
            ),
        ];
        for (error, exit) in failures {
            let said = error.said().to_string();
            let (outcome, result) = ended(Err(error), &current);
            assert_eq!(outcome, "failed", "{said}");
            let kept = result.err().expect("a failure stays a failure");
            assert_eq!(kept.exit_code(), exit, "{said}");
            assert_eq!(kept.said().to_string(), said);
        }
    }
}
