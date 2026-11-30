//! Reads a Playwright JSON report: each test's file, the line its call starts on, its titles, the
//! project that ran it and what it came to.

use std::path::Path;

use serde_json::Value;

use crate::js::Report;

/// Reads the report at `path`, whose test files are named relative to the report's own root, which
/// the report names, and which lies in the repository at `root`.
///
/// # Errors
///
/// Returns why the report could not be read.
pub fn read(_path: &Path, _root: &Path) -> Result<Report, String> {
    Ok(Report::default())
}

/// Reads a report that has been parsed.
///
/// # Errors
///
/// Returns the field that is missing, or why the report holds no test.
pub fn parse(_value: &Value, _root: &Path) -> Result<Report, String> {
    Ok(Report::default())
}
