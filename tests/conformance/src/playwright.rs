//! Reads a Playwright JSON report: each test's file, the line its call starts on, its titles, the
//! project that ran it and what it came to.
//!
//! The report holds a file's tests as specs, each with one test for each project. When the working
//! folder of the run is the report's root folder, Playwright merges the projects of one spec into a
//! single spec of several tests, and otherwise it writes a spec for each. The reader reads every test
//! of every spec, so both layouts give the same cases.
//!
//! The report gives no token for a test of its own: the `id` of a merged spec is the first test's. A
//! case therefore has no `identity`, and rows of one title that two steps report stay separate.

use std::path::Path;

use serde_json::Value;

use crate::js::{Case, Outcome, Report};

/// What a top-level error of the report with no message is.
const NO_MESSAGE: &str = "the report holds an error with no message";

/// Why a test that the runner did not run is not run, for a test with no attempt, with an
/// interrupted one, and with attempts skipped while a pass was expected.
const NO_ATTEMPT: &str = "the runner did not run it: the report holds no attempt of it";
const INTERRUPTED: &str = "the runner did not run it: its attempt was interrupted";
const SKIPPED_BEFORE: &str = "the runner did not run it: its attempt was skipped before it ran, as \
                              the tests after a failure in a serial group are";

/// Reads the report at `path`, whose test files are named relative to the root folder that the
/// report names, which lies in the repository at `root`.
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
/// Returns the field that is missing, the status of a test that the reporter does not write (a
/// status the reader does not know could stand for a failure), or [`crate::js::HOLDS_NO_TEST`] for a
/// report that holds no test and no error.
pub fn parse(value: &Value, root: &Path) -> Result<Report, String> {
    let suites = value["suites"]
        .as_array()
        .ok_or("the report has no suites")?;
    let reports_root = value["config"]["rootDir"]
        .as_str()
        .ok_or("the report names no `config.rootDir`, which its test files are relative to")?;
    let errors = value["errors"]
        .as_array()
        .ok_or("the report has no errors")?;
    let reader = Reader {
        base: Path::new(reports_root),
        root: std::fs::canonicalize(root).unwrap_or_else(|_| root.to_owned()),
    };
    let mut report = Report::default();
    for suite in suites {
        reader.suite(suite, &mut Vec::new(), &mut report)?;
    }
    for error in errors {
        let message = plain(error["message"].as_str().unwrap_or_default());
        let first = message.lines().map(str::trim).find(|line| !line.is_empty());
        report.errors.push(first.unwrap_or(NO_MESSAGE).to_owned());
    }
    report.non_empty()
}

/// Where the report's test files are: the report's root folder, and the root they are read in.
struct Reader<'p> {
    base: &'p Path,
    root: std::path::PathBuf,
}

impl Reader<'_> {
    /// Reads a suite: its specs, and then its own suites, each under its title. The title of a file's
    /// suite is the file, so it is left out of the titles.
    fn suite(
        &self,
        suite: &Value,
        titles: &mut Vec<String>,
        report: &mut Report,
    ) -> Result<(), String> {
        for spec in suite["specs"].as_array().into_iter().flatten() {
            self.spec(spec, titles, report)?;
        }
        for child in suite["suites"].as_array().into_iter().flatten() {
            let title = child["title"].as_str().ok_or("a suite without a title")?;
            titles.push(title.to_owned());
            self.suite(child, titles, report)?;
            titles.pop();
        }
        Ok(())
    }

    /// Reads a spec: a case for each of its tests, one for each project.
    fn spec(&self, spec: &Value, titles: &[String], report: &mut Report) -> Result<(), String> {
        let file = spec["file"].as_str().ok_or("a test without a file")?;
        let line = spec["line"]
            .as_u64()
            .and_then(|line| usize::try_from(line).ok())
            .ok_or("a test without a line")?;
        let title = spec["title"].as_str().ok_or("a test without a title")?;
        let joined = self.base.join(file);
        let path = std::fs::canonicalize(&joined).unwrap_or(joined);
        let relative = path
            .strip_prefix(&self.root)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");
        for test in spec["tests"].as_array().ok_or("a test without tests")? {
            let (outcome, reason, flaky) =
                came_to(test).map_err(|why| format!("{relative}:{line}: {why}"))?;
            let mut titles = titles.to_vec();
            titles.push(title.to_owned());
            report.cases.push(Case {
                file: relative.clone(),
                line,
                titles,
                project: test["projectName"]
                    .as_str()
                    .filter(|name| !name.is_empty())
                    .map(str::to_owned),
                identity: None,
                outcome,
                reason,
                flaky,
            });
        }
        Ok(())
    }
}

/// What a test came to: its outcome, what the reader says of it, and whether it passed after a failed
/// attempt. The test's own `status` is read with its `expectedStatus` and its attempts:
///
/// - `expected` is passed, and `unexpected` is failed (a test declared to fail that passed says so);
/// - `flaky` is passed, and flaky, when an attempt came to what the test expected and that was not a
///   skip; a failed attempt and then a skip its author declared, with no pass, is `flaky` in
///   Playwright 1.63.0 and reads failed, since it never passed;
/// - `skipped` has two meanings: a test whose attempts were all skipped while it expected to be
///   skipped is a declared skip and reads ignored with the annotation's text, and every other
///   skipped test (no attempt, an interrupted one, or a skip while a pass was expected) reads not
///   run, since the runner did not run it.
fn came_to(test: &Value) -> Result<(Outcome, Option<String>, bool), String> {
    let status = test["status"].as_str().ok_or("a test without a status")?;
    let expected = test["expectedStatus"]
        .as_str()
        .ok_or("a test without its `expectedStatus`")?;
    let attempts: Vec<(u64, &str)> = test["results"]
        .as_array()
        .ok_or("a test without its results")?
        .iter()
        .map(|result| Some((result["retry"].as_u64()?, result["status"].as_str()?)))
        .collect::<Option<_>>()
        .ok_or("an attempt without its retry number or its status")?;
    let came = |wanted: &str| attempts.iter().any(|(_, status)| *status == wanted);
    // The attempts that did not come to what the test expected, as `1 (failed), 2 (timedOut)`.
    let others = || {
        attempts
            .iter()
            .filter(|(_, status)| *status != expected)
            .map(|(retry, status)| format!("{} ({status})", retry + 1))
            .collect::<Vec<_>>()
            .join(", ")
    };
    Ok(match status {
        "expected" => (Outcome::Passed, None, false),
        "unexpected" if expected == "failed" && came("passed") => (
            Outcome::Failed,
            Some("it passed, and its author declared that it fails".to_owned()),
            false,
        ),
        "unexpected" => (Outcome::Failed, None, false),
        "flaky" if expected != "skipped" && came(expected) => {
            let passed = attempts
                .iter()
                .find(|(_, status)| *status == expected)
                .map_or(0, |(retry, _)| retry + 1);
            (
                Outcome::Passed,
                Some(format!(
                    "passed on attempt {passed} after the failed attempts {}",
                    others()
                )),
                true,
            )
        }
        "flaky" => (
            Outcome::Failed,
            Some(format!(
                "a failed attempt and then a skip its author declared, and no pass: attempts {}",
                others()
            )),
            false,
        ),
        "skipped"
            if expected == "skipped"
                && !attempts.is_empty()
                && attempts.iter().all(|(_, status)| *status == "skipped") =>
        {
            (Outcome::Ignored, Some(declared(test)), false)
        }
        "skipped" if attempts.is_empty() => (Outcome::NotRun, Some(NO_ATTEMPT.to_owned()), false),
        "skipped" if came("interrupted") => (Outcome::NotRun, Some(INTERRUPTED.to_owned()), false),
        "skipped" => (Outcome::NotRun, Some(SKIPPED_BEFORE.to_owned()), false),
        other => {
            return Err(format!(
                "the status of a test, {other:?}, is not one the reporter writes (expected, \
                 unexpected, flaky, skipped)"
            ));
        }
    })
}

/// The text of the annotations with which a test's author declared it skipped: each one's kind
/// (`skip` or `fixme`) and what the author wrote beside it.
fn declared(test: &Value) -> String {
    let texts: Vec<String> = test["annotations"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|annotation| {
            let kind = annotation["type"]
                .as_str()
                .filter(|kind| matches!(*kind, "skip" | "fixme"))?;
            Some(
                match annotation["description"]
                    .as_str()
                    .filter(|text| !text.is_empty())
                {
                    Some(text) => format!("{kind}: {text}"),
                    None => kind.to_owned(),
                },
            )
        })
        .collect();
    if texts.is_empty() {
        "skipped".to_owned()
    } else {
        texts.join("; ")
    }
}

/// `text` without the colour codes that Playwright writes into a message.
fn plain(text: &str) -> String {
    let mut plain = String::with_capacity(text.len());
    let mut characters = text.chars();
    while let Some(character) = characters.next() {
        if character == '\u{1b}' {
            // A code is `ESC [` and parameters up to a letter.
            for next in characters.by_ref() {
                if next.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            plain.push(character);
        }
    }
    plain
}
