//! `kr restore`: bringing back the sessions a restart ended.

use kr_client::shown::Shown;
use kr_ipc::paths::HostPaths;

use crate::cli::RestoreArguments;
use crate::error::{CliError, Result};
use crate::report::Completion;

/// Runs `kr restore`.
///
/// # Errors
///
/// Fails with a refusal that says the command is not built yet.
pub async fn run(
    _paths: &HostPaths,
    _arguments: &RestoreArguments,
    _json: bool,
) -> Result<Completion> {
    Err(CliError::Other(Shown::said("kr restore is not built yet")))
}
