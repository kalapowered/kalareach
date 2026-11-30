//! Reads a Playwright JSON report: each test's file, the line its call starts on, its titles, the
//! project that ran it and what it came to.
//!
//! The report holds a file's tests as specs, each with one test for each project. When the working
//! folder of the run is the report's root folder, Playwright merges the projects of one spec into a
//! single spec of several tests, and otherwise it writes a spec for each. The reader reads every test
//! of every spec, so both layouts give the same cases.
//!
//! The report gives no token for a test of its own: the `id` of a merged spec is the first test's. A
//! case therefore has no `identity`, and a key that one step holds more than once stays unpaired
//! across steps.
//!
//! A damaged report is refused and never read as a pass: the report's version, its structure, its
//! counts and the agreement of each test's status with its attempts are all checked.
//!
//! The module also holds Playwright's own words for the command that runs one test: the options of
//! `playwright test` that take a value, and the notes that say where such a command may run more.

use std::path::Path;

use serde_json::Value;

use crate::js::{Case, Outcome, Report};
use crate::plan;

/// The minor lines of Playwright whose reports the reader reads, every patch release of each: the
/// layouts and statuses it reads are those of the reports captured with these versions. A line is
/// added by capturing reports with that version, with their provenance, and by checking
/// [`VALUE_OPTIONS`] against the options of `playwright test` in that version: an option that the
/// list lacks loses its value in a test's command, since the value is taken for a file filter.
const VERSIONS: [&str; 1] = ["1.63"];

/// What the reporter writes as the status of an attempt and as the status that a test expects.
const STATUSES: [&str; 5] = ["passed", "failed", "timedOut", "skipped", "interrupted"];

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
/// Returns the field that is missing or of the wrong type, the version of a report that is not of a
/// line the reader reads, a test whose status or attempts the reporter does not write or do not
/// agree, a report whose counts are not the tests it holds, or [`crate::js::HOLDS_NO_TEST`] for a
/// report that holds no test and no error.
pub fn parse(value: &Value, root: &Path) -> Result<Report, String> {
    let suites = value["suites"]
        .as_array()
        .ok_or("the report has no `suites` list")?;
    let reports_root = value["config"]["rootDir"]
        .as_str()
        .ok_or("the report names no `config.rootDir`, which its test files are relative to")?;
    let errors = value["errors"]
        .as_array()
        .ok_or("the report has no `errors` list")?;
    check_version(value)?;
    let counted = counted(value)?;
    let reader = Reader {
        base: Path::new(reports_root),
        root: std::fs::canonicalize(root).unwrap_or_else(|_| root.to_owned()),
    };
    let mut report = Report::default();
    for suite in suites {
        reader.suite(suite, &mut Vec::new(), &mut report)?;
    }
    let held = u64::try_from(report.cases.len()).unwrap_or(u64::MAX);
    if held != counted {
        return Err(format!(
            "the report's `stats` count {counted} tests and the report holds {held}: a test was lost \
             or added"
        ));
    }
    for error in errors {
        let message = plain(error["message"].as_str().unwrap_or_default());
        let first = message.lines().map(str::trim).find(|line| !line.is_empty());
        report.errors.push(first.unwrap_or(NO_MESSAGE).to_owned());
    }
    report.non_empty()
}

/// Whether the report was written by a version of a line that the reader reads: the line, a dot and
/// a patch number, and nothing after it.
fn check_version(value: &Value) -> Result<(), String> {
    let Some(version) = value["config"]["version"].as_str() else {
        return Err(format!(
            "the report names no version of Playwright in `config.version` (it holds {})",
            value["config"]["version"]
        ));
    };
    let reads = VERSIONS.iter().any(|line| {
        version
            .strip_prefix(line)
            .and_then(|rest| rest.strip_prefix('.'))
            .is_some_and(|patch| {
                !patch.is_empty() && patch.bytes().all(|digit| digit.is_ascii_digit())
            })
    });
    if reads {
        Ok(())
    } else {
        Err(format!(
            "the report was written by Playwright {version:?}, and the reader reads the lines {}",
            VERSIONS.join(", ")
        ))
    }
}

/// The number of tests that the report's `stats` count: Playwright counts every test it ran and
/// every test it did not run.
fn counted(value: &Value) -> Result<u64, String> {
    let stats = value["stats"]
        .as_object()
        .ok_or("the report has no `stats` object")?;
    ["expected", "unexpected", "flaky", "skipped"]
        .iter()
        .try_fold(0_u64, |sum, name| {
            stats
                .get(*name)
                .and_then(Value::as_u64)
                .and_then(|count| sum.checked_add(count))
                .ok_or_else(|| format!("the report's `stats` hold no usable count of `{name}`"))
        })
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
        let title = suite["title"].as_str().unwrap_or_default();
        let specs = suite["specs"]
            .as_array()
            .ok_or_else(|| format!("the suite {title:?} has no `specs` list"))?;
        for spec in specs {
            self.spec(spec, titles, report)?;
        }
        match suite.get("suites") {
            None => {}
            Some(Value::Array(children)) => {
                for child in children {
                    let title = child["title"].as_str().ok_or("a suite without a title")?;
                    titles.push(title.to_owned());
                    self.suite(child, titles, report)?;
                    titles.pop();
                }
            }
            Some(_) => {
                return Err(format!(
                    "the suite {title:?} has `suites` that is not a list"
                ));
            }
        }
        Ok(())
    }

    /// Reads a spec: a case for each of its tests, one for each project.
    fn spec(&self, spec: &Value, titles: &[String], report: &mut Report) -> Result<(), String> {
        let file = spec["file"].as_str().ok_or("a spec without a file")?;
        let line = spec["line"]
            .as_u64()
            .and_then(|line| usize::try_from(line).ok())
            .ok_or("a spec without a line")?;
        let title = spec["title"].as_str().ok_or("a spec without a title")?;
        let joined = self.base.join(file);
        let path = std::fs::canonicalize(&joined).unwrap_or(joined);
        let relative = path
            .strip_prefix(&self.root)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");
        let tests = spec["tests"]
            .as_array()
            .filter(|tests| !tests.is_empty())
            .ok_or_else(|| format!("the spec {title:?} has no `tests` list with a test in it"))?;
        for test in tests {
            let (outcome, reason, flaky) =
                came_to(test).map_err(|why| format!("{relative:?}:{line}: {why}"))?;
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

/// What one attempt came to, against what the test expected: Playwright's own sort, which gives
/// the test its status.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// The attempt was interrupted.
    Interrupted,
    /// The attempt was skipped and the test expected to be skipped.
    Declared,
    /// The attempt was skipped and the test did not expect it.
    DidNotRun,
    /// The attempt came to what the test expected.
    Expected,
    /// The attempt came to something else.
    Unexpected,
}

/// One attempt of a test: its number from 1, its status and its kind.
struct Attempt<'v> {
    number: u64,
    status: &'v str,
    kind: Kind,
}

/// The attempts of `test`, each with its number from 1 (a retry number that cannot be counted from
/// 1 is an error), after the statuses have been checked against what the reporter writes.
fn attempts_of<'v>(test: &'v Value, expected: &str) -> Result<Vec<Attempt<'v>>, String> {
    test["results"]
        .as_array()
        .ok_or("a test without its results")?
        .iter()
        .map(|result| {
            let (retry, status) = (result["retry"].as_u64(), result["status"].as_str());
            let (Some(retry), Some(status)) = (retry, status) else {
                return Err("an attempt without its retry number or its status".to_owned());
            };
            if !STATUSES.contains(&status) {
                return Err(format!(
                    "an attempt has the status {status:?}, which the reporter does not write"
                ));
            }
            let number = retry.checked_add(1).ok_or_else(|| {
                format!("the retry number {retry} of an attempt cannot be counted from 1")
            })?;
            let kind = match status {
                "interrupted" => Kind::Interrupted,
                "skipped" if expected == "skipped" => Kind::Declared,
                "skipped" => Kind::DidNotRun,
                status if status == expected => Kind::Expected,
                _ => Kind::Unexpected,
            };
            Ok(Attempt {
                number,
                status,
                kind,
            })
        })
        .collect()
}

/// The status that Playwright gives a test from its attempts (`computeTestCaseOutcome`).
fn status_of(attempts: &[Attempt<'_>]) -> &'static str {
    let count = |wanted: Kind| {
        attempts
            .iter()
            .filter(|attempt| attempt.kind == wanted)
            .count()
    };
    let (expected, unexpected, declared) = (
        count(Kind::Expected),
        count(Kind::Unexpected),
        count(Kind::Declared),
    );
    if expected == 0 && unexpected == 0 {
        "skipped"
    } else if unexpected == 0 {
        "expected"
    } else if expected == 0 && declared == 0 {
        "unexpected"
    } else {
        "flaky"
    }
}

/// What a test came to: its outcome, what the reader says of it, and whether it passed after a failed
/// attempt. The test's own `status` is read with its `expectedStatus` and its attempts, and is
/// refused unless the attempts give it:
///
/// - `expected` is passed, and `unexpected` is failed (a test declared to fail that passed says so);
/// - `flaky` is passed, and flaky, when an attempt came to what the test expected and that was not a
///   skip; a failed attempt and then a skip its author declared, with no pass, is `flaky` in
///   Playwright 1.63 and reads failed, since it never passed;
/// - `skipped` has two meanings: a test whose attempts were all skipped while it expected to be
///   skipped is a declared skip and reads ignored with the annotation's text, and every other
///   skipped test (no attempt, an interrupted one, or a skip while a pass was expected) reads not
///   run, since the runner did not run it.
fn came_to(test: &Value) -> Result<(Outcome, Option<String>, bool), String> {
    let status = test["status"].as_str().ok_or("a test without a status")?;
    let expected = test["expectedStatus"]
        .as_str()
        .ok_or("a test without its `expectedStatus`")?;
    if !["expected", "unexpected", "flaky", "skipped"].contains(&status) {
        return Err(format!(
            "the status of a test, {status:?}, is not one the reporter writes (expected, \
             unexpected, flaky, skipped)"
        ));
    }
    if !STATUSES.contains(&expected) {
        return Err(format!(
            "the `expectedStatus` of a test, {expected:?}, is not one the reporter writes"
        ));
    }
    let attempts = attempts_of(test, expected)?;
    let given = status_of(&attempts);
    if given != status {
        let listed: Vec<String> = attempts
            .iter()
            .map(|attempt| format!("{} {}", attempt.number, attempt.status))
            .collect();
        return Err(format!(
            "the test's status {status:?} does not follow from its attempts ({}), which give \
             {given:?}",
            listed.join(", ")
        ));
    }
    // The attempts that did not come to what the test expected, as `1 (failed), 2 (timedOut)`.
    let others = || {
        attempts
            .iter()
            .filter(|attempt| attempt.status != expected)
            .map(|attempt| format!("{} ({})", attempt.number, attempt.status))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let passed = attempts
        .iter()
        .find(|attempt| attempt.kind == Kind::Expected);
    Ok(match (status, passed) {
        ("expected", _) => (Outcome::Passed, None, false),
        ("unexpected", _)
            if expected == "failed"
                && attempts.iter().any(|attempt| attempt.status == "passed") =>
        {
            (
                Outcome::Failed,
                Some("it passed, and its author declared that it fails".to_owned()),
                false,
            )
        }
        ("unexpected", _) => (Outcome::Failed, None, false),
        ("flaky", Some(passed)) => {
            let reason = if expected == "passed" {
                format!(
                    "passed on attempt {} after the failed attempts {}",
                    passed.number,
                    others()
                )
            } else {
                format!(
                    "came to its expected status, {expected}, on attempt {} after attempts that \
                     did not: {}",
                    passed.number,
                    others()
                )
            };
            (Outcome::Passed, Some(reason), true)
        }
        ("flaky", None) => (
            Outcome::Failed,
            Some(format!(
                "a failed attempt and then a skip its author declared, and no pass: attempts {}",
                others()
            )),
            false,
        ),
        _ if expected == "skipped"
            && !attempts.is_empty()
            && attempts
                .iter()
                .all(|attempt| attempt.kind == Kind::Declared) =>
        {
            (Outcome::Ignored, Some(declared(test)), false)
        }
        _ if attempts.is_empty() => (Outcome::NotRun, Some(NO_ATTEMPT.to_owned()), false),
        _ if attempts
            .iter()
            .any(|attempt| attempt.kind == Kind::Interrupted) =>
        {
            (Outcome::NotRun, Some(INTERRUPTED.to_owned()), false)
        }
        _ => (Outcome::NotRun, Some(SKIPPED_BEFORE.to_owned()), false),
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

/// Why a command through a wrapper script may run more than the one test.
const WRAPPER_NOTE: &str = "may run more than this case: the step runs Playwright through a script, \
                            and the words of that script may select tests";

/// Why a command with a project whose name has a `*` may run more than the one test.
const WILDCARD_NOTE: &str =
    "may run more than this case: Playwright reads * in a project name as a wildcard";

/// What a command that selects a place, not a test, runs.
const SHARED_NOTE: &str = "this command runs every case at this line";

/// The options of `playwright test` that take a value, which the value after them is not a file
/// filter of (an option with an optional value takes the next word when it is not an option).
const VALUE_OPTIONS: [&str; 29] = [
    "--add-reporter",
    "--browser",
    "-c",
    "--config",
    "--debug",
    "--global-timeout",
    "-g",
    "--grep",
    "-G",
    "--grep-invert",
    "--last-failed-file",
    "--max-failures",
    "--only-changed",
    "--output",
    "--repeat-each",
    "--retries",
    "--run-agents",
    "--test-list",
    "--test-list-invert",
    "--timeout",
    "--trace",
    "--tsconfig",
    "--ui-host",
    "--ui-port",
    "-u",
    "--update-snapshots",
    "--update-source-method",
    "-j",
    "--workers",
];

/// What follows a word of a step's command.
#[derive(Clone, Copy)]
enum Next {
    /// Any word.
    Any,
    /// The value of an option that the test's command does not repeat.
    Dropped,
    /// The value of an option that stays.
    Kept,
    /// The names of projects, which `--project` takes up to the next option.
    Projects,
}

/// What stays of a step's command in the command of one test.
struct Kept {
    /// The words that stay.
    words: Vec<String>,
    /// Whether the command is a wrapper that names no `test` subcommand, whose own words cannot be
    /// read.
    wrapper: bool,
    /// Where the test's own words go in `words`: right after the `test` subcommand, so that no option
    /// of the step takes them as its value and no `--` comes before them; in a wrapper's command,
    /// before its first `--`, or at its end.
    selection: usize,
}

/// Whether `word` names Playwright: its `playwright` command, or the `cli.js` of its package.
fn names_playwright(word: &str) -> bool {
    let parts: Vec<&str> = word.split(['/', '\\']).collect();
    matches!(
        parts.as_slice(),
        [.., "playwright"]
            | [.., "playwright" | "playwright-core", "cli.js"]
            | [.., "@playwright", "test", "cli.js"]
    )
}

/// The words of a step's command that stay in the command of one test. The `test` subcommand is a
/// `test` word right after a word that names Playwright (see [`names_playwright`]); a command with
/// none is a wrapper's, and keeps every word. Out go the reporter's options, the words that hold a
/// placeholder, the `--project` and `--shard` words, and, after the `test` subcommand, every word
/// that is no option and no option's value, which is a file filter: Playwright adds filters and
/// projects together, so each would widen the run, and a shard can leave the test out. Words after
/// `--` are the tests' own and stay.
fn kept_words(step: &plan::Step) -> Kept {
    let test_at = step
        .command
        .windows(2)
        .position(|pair| pair[1] == "test" && names_playwright(&pair[0]))
        .map(|before| before + 1);
    let mut kept = Vec::new();
    let mut selection = None;
    let mut next = Next::Any;
    let mut after_dashes = false;
    for (index, word) in step.command.iter().enumerate() {
        let own = std::mem::replace(&mut next, Next::Any);
        if step.placeholder_words.contains(&index) {
            continue;
        }
        if after_dashes {
            kept.push(word.clone());
            continue;
        }
        match own {
            Next::Dropped => continue,
            Next::Kept if !word.starts_with('-') => {
                kept.push(word.clone());
                continue;
            }
            Next::Projects if !word.starts_with('-') => {
                next = Next::Projects;
                continue;
            }
            _ => {}
        }
        let after_test = test_at.is_some_and(|at| index > at);
        match word.as_str() {
            "--reporter" | "--shard" => next = Next::Dropped,
            "--project" => next = Next::Projects,
            _ if ["--reporter=", "--shard=", "--project="]
                .iter()
                .any(|prefix| word.starts_with(prefix)) => {}
            "--" => {
                after_dashes = true;
                selection.get_or_insert(kept.len());
                kept.push(word.clone());
            }
            _ if after_test && VALUE_OPTIONS.contains(&word.as_str()) => {
                kept.push(word.clone());
                next = Next::Kept;
            }
            _ if after_test && !word.starts_with('-') => {}
            _ => kept.push(word.clone()),
        }
        if test_at == Some(index) {
            selection = Some(kept.len());
        }
    }
    Kept {
        selection: selection.unwrap_or(kept.len()),
        words: kept,
        wrapper: test_at.is_none(),
    }
}

/// The command that runs one Playwright test with the step that reported it: `cd <directory> && `
/// where the step runs in a directory, then the step's variables that hold no placeholder, then its
/// words that stay (see [`kept_words`]) with the test's project and its file and line among them, at
/// the place that [`Kept::selection`] names. The project is one word with `=`, since `--project`
/// takes every word after it as a project's name. The file is `pattern`, the file's path relative to
/// the package with the characters of a regular expression escaped, made a pattern that starts at a
/// folder and ends at the file's end, since Playwright reads a filter as an unanchored expression. A
/// command that can run more than the test,
/// `shared` for tests that one call declares at one line, a wildcard in the project's name, or a
/// wrapper's own words, says so in a note in front of it that every shell runs as nothing.
pub(crate) fn command(
    step: &plan::Step,
    pattern: &str,
    line: usize,
    project: Option<&str>,
    shared: bool,
) -> String {
    let mut text = String::new();
    if !step.directory.is_empty() {
        text.push_str(&format!("cd {} && ", plan::quote(&step.directory)));
    }
    for (variable, value) in &step.env {
        if !step.placeholder_env.contains(variable) {
            text.push_str(&format!("{variable}={} ", plan::quote(value)));
        }
    }
    let Kept {
        mut words,
        wrapper,
        selection,
    } = kept_words(step);
    let mut chosen = Vec::new();
    if let Some(project) = project {
        chosen.push(format!("--project={project}"));
    }
    chosen.push(format!("(^|/){pattern}$:{line}"));
    for (offset, word) in chosen.into_iter().enumerate() {
        words.insert(selection + offset, word);
    }
    text.push_str(
        &words
            .iter()
            .map(|word| plan::quote(word))
            .collect::<Vec<_>>()
            .join(" "),
    );
    let mut notes = Vec::new();
    if wrapper {
        notes.push(WRAPPER_NOTE);
    }
    if project.is_some_and(|project| project.contains('*')) {
        notes.push(WILDCARD_NOTE);
    }
    if shared {
        notes.push(SHARED_NOTE);
    }
    if notes.is_empty() {
        text
    } else {
        format!(": {} && {text}", plan::quote(&notes.join("; ")))
    }
}
