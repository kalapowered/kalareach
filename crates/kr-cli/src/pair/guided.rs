//! `kr pair` with no word after it: the whole pairing in one process.

use kr_client::shown::Shown;
use kr_ipc::paths::HostPaths;

use crate::error::{CliError, Result};
use crate::report::Completion;

/// Runs the guided pairing.
///
/// # Errors
///
/// Fails with a refusal that says the pairing is not built yet.
pub async fn run(_paths: &HostPaths, _json: bool) -> Result<Completion> {
    Err(CliError::Other(Shown::said(
        "kr pair is not built yet; use kr pair invite, kr pair status and kr pair confirm",
    )))
}
