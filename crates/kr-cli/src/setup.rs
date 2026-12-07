//! `kr setup`: the guided first run of a host.

use kr_client::shown::Shown;
use kr_ipc::paths::HostPaths;

use crate::cli::SetupArguments;
use crate::error::{CliError, Result};
use crate::report::Completion;

/// Runs `kr setup`.
///
/// # Errors
///
/// Fails with a refusal that says the command is not built yet.
pub async fn run(
    _paths: &HostPaths,
    _arguments: &SetupArguments,
    _json: bool,
) -> Result<Completion> {
    Err(CliError::Other(Shown::said("kr setup is not built yet")))
}
