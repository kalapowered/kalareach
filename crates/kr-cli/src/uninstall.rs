//! `kr host uninstall`: takes this host's entries out of the system and stops it, and deletes no
//! folder. It then says what stays, the programs and the data, and prints the commands that remove
//! them, which a person runs.
//!
//! Uninstall replays records. Each remover works from the record of the integration it undoes (the
//! agents' installation's, the login item's, the service definition's, setup's, the shell entries',
//! the terminal profile's),
//! takes out what that record says kr wrote and keeps what a person changed since, and names every
//! file it leaves. A path outside the recorded installation is refused, and so is a link that
//! would redirect a removal. Without `--yes` the command shows its plan and changes nothing.
//!
//! The removers run in the order of [`Remover::ORDER`]: the sessions end first (only where the
//! person asked), the agents' hook entries, the login item and the service definition go by their
//! records while the daemon still runs, the daemon stops, and then the shell entry, the search path
//! block and the terminal profile go.

#[cfg(unix)]
mod path_block;
#[cfg(unix)]
mod records;
#[cfg(unix)]
mod remains;
#[cfg(unix)]
mod removal;
#[cfg(unix)]
mod sessions;

#[cfg(unix)]
pub use remains::{Target, removal_line};

use kr_client::shown::Shown;
use kr_ipc::paths::HostPaths;

use crate::cli::UninstallArguments;
#[cfg(not(unix))]
use crate::error::CliError;
use crate::error::Result;
use crate::report::Completion;

/// One thing uninstall takes away.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Remover {
    /// The live sessions, which end only where the person asked.
    Sessions,
    /// The agents' hook entries, with the skill and the tool server entry that the same record
    /// names, taken out through the daemon.
    AgentHooks,
    /// The login item.
    LoginItem,
    /// The service definition and the boot start it carries.
    ServiceDefinition,
    /// Lingering, which is offered and never taken without a yes.
    Lingering,
    /// The control daemon, and the check that no session of the store still runs.
    Daemon,
    /// The shell entry.
    ShellEntry,
    /// The search path block.
    PathBlock,
    /// The terminal profile.
    TerminalProfile,
}

impl Remover {
    /// Every remover, in the order they run. The agents' hook entries go while the daemon still
    /// runs, because the daemon's installer holds their record.
    pub const ORDER: [Self; 9] = [
        Self::Sessions,
        Self::AgentHooks,
        Self::LoginItem,
        Self::ServiceDefinition,
        Self::Lingering,
        Self::Daemon,
        Self::ShellEntry,
        Self::PathBlock,
        Self::TerminalProfile,
    ];

    /// What a person is told it is called.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Sessions => "sessions",
            Self::AgentHooks => "agents' hook entries",
            Self::LoginItem => "login item",
            Self::ServiceDefinition => "service definition",
            Self::Lingering => "lingering",
            Self::Daemon => "control daemon",
            Self::ShellEntry => "shell entry",
            Self::PathBlock => "search path block",
            Self::TerminalProfile => "terminal profile",
        }
    }
}

/// Why uninstall does not run, where it does not: it changes one user's own files, so root, which
/// has none of its own to remove, is refused before anything is read.
#[must_use]
pub fn refusal(root: bool) -> Option<Shown> {
    root.then(|| {
        Shown::said(
            "kr host uninstall removes what your own account's host added, so it does not run as \
             root. Run it again as the user the host belongs to.",
        )
    })
}

/// Whether a command line asks for `kr host uninstall`, read from its words alone: the first two
/// words that are not options, before any `--`.
#[must_use]
pub fn asks_to_uninstall(arguments: &[std::ffi::OsString]) -> bool {
    let words: Vec<&std::ffi::OsStr> = arguments
        .iter()
        .skip(1)
        .take_while(|argument| argument.as_os_str() != "--")
        .map(std::ffi::OsString::as_os_str)
        .filter(|argument| !argument.to_string_lossy().starts_with('-'))
        .take(2)
        .collect();
    words
        == [
            std::ffi::OsStr::new("host"),
            std::ffi::OsStr::new("uninstall"),
        ]
}

/// Why a command line is refused before anything is read: it asks to uninstall the host and this
/// process runs as `root`. The caller asks it before the release is inspected, before the security
/// library starts and before any path is discovered.
#[must_use]
pub fn refusal_for(arguments: &[std::ffi::OsString], root: bool) -> Option<Shown> {
    if asks_to_uninstall(arguments) {
        refusal(root)
    } else {
        None
    }
}

/// [`refusal_for`] for this process: its own arguments and its own user.
#[cfg(unix)]
#[must_use]
pub fn refusal_at_the_start() -> Option<Shown> {
    let arguments: Vec<std::ffi::OsString> = std::env::args_os().collect();
    refusal_for(&arguments, rustix::process::geteuid().is_root())
}

/// Runs `kr host uninstall`.
///
/// # Errors
///
/// Fails with a refusal for root and for a system without a host, and before anything is removed
/// where the sessions cannot be read or are live and the person did not ask to end them.
pub async fn remove_host(
    paths: &HostPaths,
    arguments: &UninstallArguments,
    json: bool,
) -> Result<Completion> {
    #[cfg(unix)]
    {
        removal::remove_host(paths, arguments, json).await
    }
    #[cfg(not(unix))]
    {
        let _ = (paths, arguments, json);
        Err(CliError::Usage(Shown::said(
            "the host runs on macOS and on Linux, so this system has nothing to uninstall",
        )))
    }
}
