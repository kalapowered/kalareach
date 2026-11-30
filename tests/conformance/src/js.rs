//! What a reader of a JavaScript test tool's report hands the aggregation: one shape for every tool,
//! so that the report's rules about a test's identity, its outcome and the tool's own errors are
//! made once.

/// What one test came to in one step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// It ran and passed.
    Passed,
    /// It ran and failed.
    Failed,
    /// Its author declared it skipped, a to-do or a fixme, and the reason holds what the author
    /// wrote.
    Ignored,
    /// It never ran: its suite or file failed first, or the tool did not get to it.
    NotRun,
}

/// One test a step's report holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Case {
    /// The file, relative to the repository, with forward slashes.
    pub file: String,
    /// The line the test's call starts on.
    pub line: usize,
    /// The titles of the suites it is in, outermost first, and then its own, as the run expanded
    /// them: a table of tests declared by one call has a title of its own for each row.
    pub titles: Vec<String>,
    /// The project the tool ran it in, for a tool that has projects.
    pub project: Option<String>,
    /// A token that the tool gives this case and no other in the same run, when it gives one. A key
    /// that no step holds more than once pairs its cases across the steps by the key, and the token
    /// plays no part. Where any step holds a key more than once, every case of that key, in each step,
    /// is one test with a case of another step only when both give the same token.
    pub identity: Option<String>,
    /// What it came to.
    pub outcome: Outcome,
    /// What the tool or its author said of the case: the text of a declared skip, why a test did not
    /// run, or how a passed or failed case came to be one (a test that passed on a retry, a test
    /// declared to fail that passed).
    pub reason: Option<String>,
    /// Whether it passed after a failed attempt. A structured flag of the tool's report, never read
    /// from the reason's words.
    pub flaky: bool,
}

/// What a step's report holds.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Report {
    /// Each test, in the report's order.
    pub cases: Vec<Case>,
    /// What the report says went wrong that no case carries: the tool's top-level errors, a hook
    /// that failed and a file that failed with no failed test. A step whose report holds one has
    /// failed.
    pub errors: Vec<String>,
}

/// Why a report that holds no test and no error is not a report.
pub const HOLDS_NO_TEST: &str = "the report holds no test";

/// Why two steps' rows of one title are separate tests.
pub const UNPAIRED: &str = "rows of this title could not be paired across steps";

impl Report {
    /// The report, or [`HOLDS_NO_TEST`] when it names no test and no error: a step whose plan covers
    /// keyed tests has not been read by an empty report.
    ///
    /// # Errors
    ///
    /// Returns [`HOLDS_NO_TEST`] for an empty report.
    pub fn non_empty(self) -> Result<Self, String> {
        if self.cases.is_empty() && self.errors.is_empty() {
            Err(HOLDS_NO_TEST.to_owned())
        } else {
            Ok(self)
        }
    }

    /// The cases that start on `line` of `file`, in the report's order.
    pub fn at<'r>(&'r self, file: &'r str, line: usize) -> impl Iterator<Item = &'r Case> + 'r {
        self.cases
            .iter()
            .filter(move |case| case.file == file && case.line == line)
    }
}
