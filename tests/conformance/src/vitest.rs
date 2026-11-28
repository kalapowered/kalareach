//! Reads a vitest JSON report: each test's file, the line its call starts on, its titles as the run
//! expanded them, and its status.

use std::path::Path;

use serde_json::Value;

use crate::js::{Case, Outcome, Report};

/// Why a test of a failed file that the report holds as skipped or pending is not run: Vitest marks
/// a test `skipped` both when its author declared it skipped and when its suite's `beforeAll` or its
/// file failed first, and the report keeps no sign of which.
const STOPPED: &str = "its file failed, and the report does not show whether this test was \
                       skipped on purpose or stopped by the failure";

/// Why a test the report holds as pending is not run: it had no result when the report was written.
const PENDING: &str = "the report holds it as pending, with no result";

/// What a failed file with no failed test and no message of its own is, as an error of the report.
const FILE_FAILED: &str = "the file failed, and the report names no failed test in it";

/// Reads the report at `path`, whose test files are named relative to the repository at `root`.
///
/// # Errors
///
/// Returns why the report could not be read.
pub fn read(path: &Path, root: &Path) -> Result<Report, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|error| format!("{} could not be read: {error}", path.display()))?;
    let value: Value = serde_json::from_str(&text)
        .map_err(|error| format!("{} is not JSON: {error}", path.display()))?;
    parse(&value, root)
}

/// Reads a report that has been parsed.
///
/// # Errors
///
/// Returns the field that is missing.
pub fn parse(value: &Value, root: &Path) -> Result<Report, String> {
    let root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_owned());
    let mut report = Report::default();
    for file in value["testResults"]
        .as_array()
        .ok_or("the report has no test results")?
    {
        let name = file["name"].as_str().ok_or("a test file without a name")?;
        let path = Path::new(name);
        let path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());
        let relative = path
            .strip_prefix(&root)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");
        // The report marks a file failed when the file failed or any of its tests did.
        let file_failed = file["status"].as_str() == Some("failed");
        let first = report.cases.len();
        for test in file["assertionResults"]
            .as_array()
            .ok_or("a file without results")?
        {
            let line = test["location"]["line"]
                .as_u64()
                .and_then(|line| usize::try_from(line).ok())
                .ok_or("a test without a location; the report needs --includeTaskLocation")?;
            let (outcome, reason) = match test["status"].as_str() {
                Some("passed") => (Outcome::Passed, None),
                Some("failed") => (Outcome::Failed, None),
                Some("skipped" | "pending") if file_failed => {
                    (Outcome::NotRun, Some(STOPPED.to_owned()))
                }
                Some("pending") => (Outcome::NotRun, Some(PENDING.to_owned())),
                Some(status) => (Outcome::Ignored, Some(format!("{status} in its suite"))),
                None => (Outcome::Failed, None),
            };
            let mut titles: Vec<String> = test["ancestorTitles"]
                .as_array()
                .ok_or("a test without its suites' titles")?
                .iter()
                .map(|title| title.as_str().map(str::to_owned))
                .collect::<Option<_>>()
                .ok_or("a suite title that is not text")?;
            titles.push(
                test["title"]
                    .as_str()
                    .ok_or("a test without a title")?
                    .to_owned(),
            );
            report.cases.push(Case {
                file: relative.clone(),
                line,
                titles,
                project: None,
                identity: None,
                outcome,
                reason,
                flaky: false,
            });
        }
        // A file that failed and holds no failed test failed in a hook or while it was collected,
        // which no case carries.
        if file_failed
            && !report.cases[first..]
                .iter()
                .any(|case| case.outcome == Outcome::Failed)
        {
            let message = file["message"].as_str().map_or("", str::trim);
            report.errors.push(format!(
                "{relative}: {}",
                if message.is_empty() {
                    FILE_FAILED
                } else {
                    message
                }
            ));
        }
    }
    report.non_empty()
}
