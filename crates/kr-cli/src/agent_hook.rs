//! `kr agent hook`: the call an agent makes into a session.

use kr_client::shown::Shown;
use kr_ipc::paths::HostPaths;

use crate::cli::AgentHookArguments;
use crate::error::{CliError, Result};
use crate::report::Completion;

/// Runs `kr agent hook`.
///
/// # Errors
///
/// Fails with a refusal that says the command is not built yet.
pub async fn run(
    _paths: &HostPaths,
    _arguments: &AgentHookArguments,
    _json: bool,
) -> Result<Completion> {
    Err(CliError::Other(Shown::said(
        "kr agent hook is not built yet",
    )))
}
