//! `kr host uninstall`: removing what the host added.

use kr_client::shown::Shown;
use kr_ipc::paths::HostPaths;

use crate::cli::UninstallArguments;
use crate::error::{CliError, Result};
use crate::report::Completion;

/// Runs `kr host uninstall`.
///
/// # Errors
///
/// Fails with a refusal that says the command is not built yet.
pub async fn remove_host(
    _paths: &HostPaths,
    _arguments: &UninstallArguments,
    _json: bool,
) -> Result<Completion> {
    Err(CliError::Other(Shown::said(
        "kr host uninstall is not built yet",
    )))
}
