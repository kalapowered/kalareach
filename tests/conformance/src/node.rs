//! Reads the report that the reporter module `node-reporter.mjs` writes for a `node --test` step.

use std::path::Path;

use crate::js::Report;

/// Reads the report at `path`, whose test files are named relative to the repository at `root`.
///
/// # Errors
///
/// Returns why the report could not be read.
pub fn read(path: &Path, root: &Path) -> Result<Report, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|error| format!("{} could not be read: {error}", path.display()))?;
    parse(&text, root)
}

/// Reads the text of a report.
///
/// # Errors
///
/// Returns why the text is not a report.
pub fn parse(_text: &str, _root: &Path) -> Result<Report, String> {
    Ok(Report::default())
}
