//! `kr wait`: waiting for a command in a session to finish.

use kr_client::shown::Shown;
use kr_ipc::paths::HostPaths;

use crate::cli::WaitArguments;
use crate::error::{CliError, Result};
use crate::report::Completion;

/// Runs `kr wait`.
///
/// # Errors
///
/// Fails with a refusal that says the command is not built yet.
pub async fn run(
    _paths: &HostPaths,
    _arguments: &WaitArguments,
    _json: bool,
) -> Result<Completion> {
    Err(CliError::Other(Shown::said("kr wait is not built yet")))
}
