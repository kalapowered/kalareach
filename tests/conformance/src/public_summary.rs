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
use std::path::Path;

use serde::Serialize;

use crate::identity::{Bounds, ToolSource};
use crate::report::{Counts, Document, Verdict};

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
        let _ = counts;
        Self::default()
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
    let _ = (document, result_sha256);
    Ok(PublicSummary {
        schema: String::new(),
        repository: String::new(),
        commit: String::new(),
        modified: false,
        tool: ToolIdentity {
            name: String::new(),
            version: String::new(),
            release: None,
            source: None,
            bounds: Bounds {
                sections: 0,
                acceptance_rows: 0,
                performance_rows: 0,
            },
        },
        plan_sha256: String::new(),
        platform: String::new(),
        selection: Selection {
            groups: Vec::new(),
            part: None,
            all_terminals: false,
        },
        passed: false,
        counts: Totals {
            problems: 0,
            failed_steps: 0,
            failures_outside_identifiers: 0,
            terminals_not_passed: 0,
            identifiers: 0,
            passed: 0,
            failed: 0,
            not_run: 0,
            known_difference: 0,
            known_differences: 0,
            tests: TestCounts::default(),
        },
        identifiers: BTreeMap::new(),
        result_sha256: String::new(),
    })
}

/// Reads the result at `result` and writes its summary to `out`, which must not exist. Nothing is
/// written when the result is refused.
///
/// # Errors
///
/// Returns the reason when the result cannot be read, is not JSON, has another schema or lacks a
/// member, or when `out` exists or its directory does not.
pub fn summarize(result: &Path, out: &Path) -> Result<(), Refusal> {
    let _ = (result, out);
    Err(Refusal(String::new()))
}
