//! The public summary of a result: `kalareach.conformance-summary/1`.
//!
//! The summary is an explicit schema, not a filtered result. Every key is always present, and a
//! value that does not apply is `null`, so the key set never depends on the data. It holds the
//! identities of the run (the repository, the commit, the tool and the plan's digest), whether the
//! run passed, the numbers of what did not, and each identifier's verdict and counts. It holds no
//! test name, path, command, log, source location, step text, reason or known-difference text: the
//! full result stays in the repository's own CI artifact, and the summary names it by digest.

use std::collections::BTreeMap;
use std::fmt;
use std::io::Write as _;
use std::path::Path;

use serde::Serialize;

use crate::identity::{self, Bounds, ToolSource};
use crate::report::{Counts, Document, Outcome, SCHEMA as RESULT_SCHEMA, Verdict};

/// The summary's schema identifier.
pub const SCHEMA: &str = "kalareach.conformance-summary/1";

/// The program that wrote the result, as the summary names it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ToolIdentity {
    /// The program's name.
    pub name: String,
    /// The crate's version.
    pub version: String,
    /// The release the caller declared, or `null`.
    pub release: Option<String>,
    /// Where the caller declared the program was built, or `null`.
    pub source: Option<ToolSource>,
    /// The identifier grammar's bounds.
    pub bounds: Bounds,
}

/// Which part of the plan the result is.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Selection {
    /// The plan's groups the run selected.
    pub groups: Vec<String>,
    /// `number/parts` when the run is one part of the platform's plan, or `null`.
    pub part: Option<String>,
    /// Whether the whole terminal matrix was asked for.
    pub all_terminals: bool,
}

/// The seven counts of tests that a result keeps for an identifier and for its totals, all always
/// present.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct TestCounts {
    /// Passed.
    pub passed: usize,
    /// Failed.
    pub failed: usize,
    /// Ignored.
    pub ignored: usize,
    /// Not run.
    pub not_run: usize,
    /// Not built.
    pub not_built: usize,
    /// Known differences.
    pub known_difference: usize,
    /// With a flaky run.
    pub flaky: usize,
}

impl From<Counts> for TestCounts {
    fn from(counts: Counts) -> Self {
        Self {
            passed: counts.passed,
            failed: counts.failed,
            ignored: counts.ignored,
            not_run: counts.not_run,
            not_built: counts.not_built,
            known_difference: counts.known_difference,
            flaky: counts.flaky,
        }
    }
}

/// The numbers of the result: what failed, and the totals.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Totals {
    /// How many problems make the result incomplete.
    pub problems: usize,
    /// How many steps did not pass.
    pub failed_steps: usize,
    /// How many tests failed that name no identifier.
    pub failures_outside_identifiers: usize,
    /// How many terminals of the matrix did not pass.
    pub terminals_not_passed: usize,
    /// Identifiers in the result.
    pub identifiers: usize,
    /// Identifiers that passed.
    pub passed: usize,
    /// Identifiers that failed.
    pub failed: usize,
    /// Identifiers not run.
    pub not_run: usize,
    /// Identifiers whose only outcome is a known difference.
    pub known_difference: usize,
    /// Known differences recorded.
    pub known_differences: usize,
    /// Every test record's outcome, counted.
    pub tests: TestCounts,
}

/// One identifier: its verdict and its counts. The verdict alone is not an evidence unit, because
/// an identifier passes when any of its tests passes and none fails.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct IdentifierEvidence {
    /// Its verdict in the result.
    pub verdict: Verdict,
    /// Its tests' outcomes, counted.
    pub counts: TestCounts,
}

/// The public summary.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PublicSummary {
    /// [`SCHEMA`].
    pub schema: String,
    /// The repository.
    pub repository: String,
    /// The commit the run tested.
    pub commit: String,
    /// Whether tracked files differed from it.
    pub modified: bool,
    /// The program that wrote the result.
    pub tool: ToolIdentity,
    /// The digest of the plan file the run read; the path is never named.
    pub plan_sha256: String,
    /// The platform.
    pub platform: String,
    /// What the run selected.
    pub selection: Selection,
    /// What the result's own `passed` is, over the whole document.
    pub passed: bool,
    /// The numbers.
    pub counts: Totals,
    /// Each identifier's verdict and counts.
    pub identifiers: BTreeMap<String, IdentifierEvidence>,
    /// The digest of the result file, as bytes.
    pub result_sha256: String,
}

/// Why a summary was not written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refusal(pub String);

impl fmt::Display for Refusal {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// The summary of `document`, whose file held bytes of digest `result_sha256`.
///
/// # Errors
///
/// Returns the reason when the document holds a part that is not `number/parts`.
pub fn summary_of(document: &Document, result_sha256: &str) -> Result<PublicSummary, Refusal> {
    let run = &document.run;
    let totals = &document.summary;
    let part = run.part.as_deref().map(number_of_parts).transpose()?;
    Ok(PublicSummary {
        schema: SCHEMA.to_owned(),
        repository: document.repository.clone(),
        commit: run.commit.id.clone(),
        modified: run.commit.modified,
        tool: ToolIdentity {
            name: run.tool.name.clone(),
            version: run.tool.version.clone(),
            release: run.tool.release.clone(),
            source: run.tool.source,
            bounds: run.tool.bounds,
        },
        plan_sha256: run.plan.sha256.clone(),
        platform: run.platform.clone(),
        selection: Selection {
            groups: run.selection.clone(),
            part,
            all_terminals: run.all_terminals,
        },
        passed: document.passed(),
        counts: Totals {
            problems: document.problems.len(),
            failed_steps: totals.failed_steps.len(),
            failures_outside_identifiers: document.failures_outside_identifiers.len(),
            terminals_not_passed: document.terminals.as_ref().map_or(0, |terminals| {
                terminals
                    .iter()
                    .filter(|terminal| terminal.outcome != Outcome::Passed)
                    .count()
            }),
            identifiers: totals.identifiers,
            passed: totals.passed,
            failed: totals.failed,
            not_run: totals.not_run,
            known_difference: totals.known_difference,
            known_differences: totals.known_differences,
            tests: totals.tests.into(),
        },
        identifiers: document
            .identifiers
            .iter()
            .map(|(id, record)| {
                (
                    id.clone(),
                    IdentifierEvidence {
                        verdict: record.verdict,
                        counts: record.counts.into(),
                    },
                )
            })
            .collect(),
        result_sha256: result_sha256.to_owned(),
    })
}

/// A part as `number/parts`, written out again from its two numbers, so that no other text of the
/// result can reach the summary through it.
fn number_of_parts(text: &str) -> Result<String, Refusal> {
    let whole_number = |digits: &str| {
        (!digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit()))
            .then(|| digits.parse::<u32>().ok())
            .flatten()
    };
    text.split_once('/')
        .and_then(|(number, parts)| Some((whole_number(number)?, whole_number(parts)?)))
        .filter(|(number, parts)| (1..=*parts).contains(number))
        .map(|(number, parts)| format!("{number}/{parts}"))
        .ok_or_else(|| Refusal("the result's run.part is not <number>/<parts>".to_owned()))
}

/// Reads the result at `result` and writes its summary to `out`, which must not exist. Nothing is
/// written when the result is refused.
///
/// # Errors
///
/// Returns the reason when the result cannot be read, is not JSON, has another schema or lacks a
/// member, or when `out` exists or its directory does not.
pub fn summarize(result: &Path, out: &Path) -> Result<(), Refusal> {
    let bytes = std::fs::read(result).map_err(|error| {
        Refusal(format!(
            "the result {} could not be read: {error}",
            result.display()
        ))
    })?;
    let value: serde_json::Value = serde_json::from_slice(&bytes).map_err(|error| {
        Refusal(format!(
            "the result {} is not JSON: {error}",
            result.display()
        ))
    })?;
    match value.get("schema").and_then(serde_json::Value::as_str) {
        Some(RESULT_SCHEMA) => {}
        other => {
            return Err(Refusal(format!(
                "the result's schema is {}, not {RESULT_SCHEMA}",
                other.map_or_else(|| "missing".to_owned(), |schema| format!("{schema:?}"))
            )));
        }
    }
    let document: Document = serde_json::from_value(value).map_err(|error| {
        Refusal(format!(
            "the result does not hold what a result of this program holds: {error}"
        ))
    })?;
    let summary = summary_of(&document, &identity::sha256_hex(&bytes))?;
    let text = serde_json::to_string_pretty(&summary)
        .map_err(|error| Refusal(format!("the summary could not be written out: {error}")))?
        + "\n";
    // `create_new` makes the file only where there is none: nothing is overwritten.
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(out)
        .map_err(|error| {
            Refusal(format!(
                "{} could not be made: {error}; nothing is overwritten and its directory must exist",
                out.display()
            ))
        })?;
    // Nothing here removes a file: one that could not be written in full is named, for the person to
    // delete, and it is not a summary a reader can parse.
    file.write_all(text.as_bytes()).map_err(|error| {
        Refusal(format!(
            "{} was made and could not be written in full: {error}; delete it",
            out.display()
        ))
    })
}
