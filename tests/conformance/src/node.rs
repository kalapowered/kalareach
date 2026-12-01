//! Reads the report that the reporter module `node-reporter.mjs` writes for a `node --test` step:
//! each test's file, the line its call starts on, its titles as its suites nest and what it came to.
//!
//! The report is JSON lines. The first names the version of Node that ran, and each after it is a
//! `test:start`, `test:pass` or `test:fail` event with the names that Node gives its fields. A
//! passed or failed event follows the events of the tests under it, so the titles of a test come
//! from the events that started before it, by nesting. The reader refuses a report whose events do
//! not nest, since a report of tests that ran side by side would give each a guessed title: a start
//! must stand directly inside the tests open before it, an end must end the innermost open test, and
//! no test may be open when the report ends.
//!
//! A suite is no test. A suite whose set-up or tear-down hook failed is an error of the report,
//! and the tests that Node cancelled under it read not run, since no test of theirs ran. A suite that
//! failed only because a test in it failed adds nothing. Node reports a file as a test named by its
//! path: when the file declares no test, or none that a name pattern selected, that test passes and
//! the reader drops it; when the file failed to load, the test fails and is an error of the report.
//!
//! The report gives no token for a test of its own, so a case has no `identity`, and Node does not
//! retry a test, so no case is flaky.

use std::collections::HashMap;
use std::path::Path;

use serde_json::Value;

use crate::js::{Case, Outcome, Report};
use crate::plan;

/// The minor lines of Node whose reports the reader reads, every patch release of each: the events
/// and the failure words it reads are those of the reports captured with these versions. A line is
/// added by capturing reports with that version, with their provenance, and checking the failure
/// words against the new line.
const VERSIONS: [&str; 1] = ["22.23"];

/// Why a test that Node cancelled under a suite whose hook failed is not run.
const SET_UP_FAILED: &str = "its suite's set-up hook failed, so the test did not run";

/// Why a test that Node cancelled, with no hook of its suite failed, is failed: its parent ended
/// first.
const CANCELLED: &str = "its parent ended before it did, and Node cancelled it";

/// The name that stands for the reporter module in a step's command, between braces, and the file
/// name of the module in the run's scratch directory.
pub(crate) const PLACEHOLDER: &str = "node_reporter";
pub(crate) const REPORTER_FILE: &str = "node-reporter.mjs";

/// The reporter module, which the report writes to the run's scratch directory before its first
/// step starts.
pub(crate) const REPORTER_MODULE: &str = include_str!("../node-reporter.mjs");

/// The refusal of a step that reads Node whose command does not run `node` itself, holds `--`, or
/// does not name the tool's reporter and the file it writes, each once and in the `=` form. The
/// command of a test starts with the step's program and puts the test's name pattern among the
/// options, so another program in front of `node` would receive the pattern, and a `--` would turn
/// it into a file. The tracked-script rule takes a word of a `node --test` command that does not
/// start with a dash for a test file, so the value of an option written as a second word would be
/// read as one.
pub(crate) fn refused(command: &[String]) -> Option<String> {
    const REPORTER: &str = "--test-reporter";
    const DESTINATION: &str = "--test-reporter-destination";
    if let Some(program) = command.first().filter(|program| *program != "node") {
        return Some(format!(
            "runs `{program}`, and a node step runs `node` itself: the command of each of its tests \
             starts with the same program"
        ));
    }
    if command.iter().any(|word| word == "--") {
        return Some(
            "holds `--`: a node step writes its options and its test files without it, since the \
             command of each of its tests puts the test's name pattern among the options"
                .to_owned(),
        );
    }
    let wanted = [
        (REPORTER, format!("{REPORTER}={{{PLACEHOLDER}}}")),
        (DESTINATION, format!("{DESTINATION}={{output}}")),
    ];
    for (option, form) in &wanted {
        if command.iter().any(|word| word == option) {
            return Some(format!(
                "writes `{option}` and its value as two words; write the option in the `=` form, \
                 `{form}`"
            ));
        }
    }
    for (option, form) in &wanted {
        let words: Vec<&String> = command
            .iter()
            .filter(|word| {
                word.strip_prefix(option)
                    .is_some_and(|rest| rest.starts_with('='))
            })
            .collect();
        match words.as_slice() {
            [word] if *word == form => {}
            [] => {
                return Some(format!(
                    "does not name the {}: its command needs `{form}`",
                    if *option == REPORTER {
                        "reporter that the tool embeds"
                    } else {
                        "file the reporter writes"
                    }
                ));
            }
            [_] => {
                return Some(format!(
                    "names `{option}` with a value other than the tool's: its command needs `{form}`"
                ));
            }
            _ => {
                return Some(format!(
                    "names `{option}` more than once: its command names it once, as `{form}`"
                ));
            }
        }
    }
    None
}

/// Why a command whose pattern equals the whole title of two tests of one file runs both.
const SAME_TITLES: &str =
    "may run more than this case: another test of this file has the same titles";

/// Why a command whose pattern is the name of a suite or a test, or the own title of another
/// test, runs the tests below that name or with that title: Node selects a test when the pattern
/// matches its title, the titles above it joined by a space, or the name of a test or suite above
/// it.
const OTHERS: &str = "may run more than this case: other tests of this file match its pattern \
                      through a name of their own or of a suite or test above them";

/// Why the command of a test declared inside another test is the parent's: a test that the pattern
/// does not match is not run, and so is none inside it.
const SUBTEST: &str = "may run more than this case: it is declared inside another test, which \
                       runs with all the tests inside it";

/// The command that runs one test of a step that reads Node: `cd <directory> && ` where the step
/// has a directory, then the step's variables that hold no placeholder, then the step's options
/// (every word that starts with a dash and holds no placeholder, so the reporter's two options and
/// the step's test files stay out), the test's titles as a name pattern, and the test's file
/// relative to the step's directory. The pattern starts and ends at the whole name and holds the
/// titles joined by one space, which is how Node matches a test's titles above it. Node runs no
/// test whose parent test its pattern does not select, so the command of a test inside another test
/// is the parent's. A command that may run more than the test, since another test of the file has
/// the same titles or a name that the pattern matches, says so in a note in front of it that every
/// shell runs as nothing.
pub(crate) fn command(step: &plan::Step, report: &Report, file: &str, titles: &[String]) -> String {
    let in_file: Vec<&Case> = report
        .cases
        .iter()
        .filter(|case| case.file == file)
        .collect();
    let depth = (1..titles.len())
        .find(|&depth| in_file.iter().any(|case| case.titles == titles[..depth]))
        .unwrap_or(titles.len());
    let named = &titles[..depth];
    let whole = named.join(" ");
    let mut notes = Vec::new();
    if depth < titles.len() {
        notes.push(SUBTEST);
    } else {
        if in_file
            .iter()
            .filter(|case| case.titles.join(" ") == whole)
            .count()
            > 1
        {
            notes.push(SAME_TITLES);
        }
        if in_file.iter().any(|case| {
            case.titles.join(" ") != whole
                && (case.titles.contains(&whole)
                    || (2..case.titles.len()).any(|above| case.titles[..above].join(" ") == whole))
        }) {
            notes.push(OTHERS);
        }
    }
    let mut words: Vec<String> = step
        .command
        .iter()
        .enumerate()
        .filter(|(index, word)| {
            !step.placeholder_words.contains(index) && (*index == 0 || word.starts_with('-'))
        })
        .map(|(_, word)| word.clone())
        .collect();
    words.push(format!(
        "--test-name-pattern=^{}$",
        named
            .iter()
            .map(|title| crate::report::escape_pattern(title))
            .collect::<Vec<_>>()
            .join(" ")
    ));
    words.push(
        file.strip_prefix(&format!("{}/", step.directory))
            .filter(|_| !step.directory.is_empty())
            .unwrap_or(file)
            .to_owned(),
    );
    let text = format!(
        "{}{}",
        step.reproduction_prefix(),
        words
            .iter()
            .map(|word| plan::quote(word))
            .collect::<Vec<_>>()
            .join(" ")
    );
    if notes.is_empty() {
        text
    } else {
        format!(": {} && {text}", plan::quote(&notes.join("; ")))
    }
}

/// A test or a suite that has started and has not ended.
struct Open {
    name: String,
    line: usize,
    /// How many cases the report held when it started.
    first: usize,
}

/// A text field of an event's data, or why the event is refused.
fn words<'v>(data: &'v Value, key: &str, at: usize) -> Result<&'v str, String> {
    data[key]
        .as_str()
        .ok_or_else(|| format!("line {at}: an event whose `{key}` is missing or is no text"))
}

/// A number field of an event's data, or why the event is refused.
fn number(data: &Value, key: &str, at: usize) -> Result<usize, String> {
    data[key]
        .as_u64()
        .and_then(|number| usize::try_from(number).ok())
        .ok_or_else(|| format!("line {at}: an event whose `{key}` is missing or is no number"))
}

/// What a `skip` or a `todo` directive says: its text, or `word` when the author wrote none.
fn directive(data: &Value, key: &str, at: usize) -> Result<Option<String>, String> {
    match &data[key] {
        Value::Null => Ok(None),
        Value::Bool(true) => Ok(Some(key.to_owned())),
        Value::String(said) if said.is_empty() => Ok(Some(key.to_owned())),
        Value::String(said) => Ok(Some(said.clone())),
        _ => Err(format!(
            "line {at}: an event whose `{key}` is neither true nor text"
        )),
    }
}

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

/// Whether the version is of a line the reader reads: the line, a dot and a patch number, and
/// nothing after it.
fn check_version(first: Option<&str>) -> Result<(), String> {
    let value: Value = match first {
        Some(line) => serde_json::from_str(line)
            .map_err(|error| format!("line 1 of the report is not JSON: {error}"))?,
        None => Value::Null,
    };
    let Some(version) = (value["type"] == "node:version")
        .then(|| value["version"].as_str())
        .flatten()
    else {
        return Err(format!(
            "the report names no version of Node on its first line (it holds {})",
            first.unwrap_or("nothing")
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
            "the report was written by Node {version:?}, and the reader reads the lines {}",
            VERSIONS.join(", ")
        ))
    }
}

/// Reads the text of a report: its version line and its events.
///
/// # Errors
///
/// Returns the line that is not JSON, the event that has no field the reader needs or that the
/// reporter does not write, the events that do not nest, the version of a report that is not of a
/// line the reader reads, or [`crate::js::HOLDS_NO_TEST`] for a report that holds no test and no
/// error.
pub fn parse(text: &str, root: &Path) -> Result<Report, String> {
    let root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_owned());
    let mut lines = text.lines();
    check_version(lines.next())?;
    let mut report = Report::default();
    // What each file has started and not ended, outermost first, and the cases that Node cancelled
    // because a parent ended, until a test or suite above them ends and settles them.
    let mut open: HashMap<String, Vec<Open>> = HashMap::new();
    let mut cancelled: Vec<usize> = Vec::new();
    for (index, line) in lines.enumerate() {
        let at = index + 2;
        let event: Value = serde_json::from_str(line)
            .map_err(|error| format!("line {at} of the report is not JSON: {error}"))?;
        let kind = event["type"]
            .as_str()
            .ok_or_else(|| format!("line {at}: an event with no `type`"))?;
        if !["test:start", "test:pass", "test:fail"].contains(&kind) {
            return Err(format!(
                "line {at}: the event type {kind:?} is not one the reporter writes (test:start, \
                 test:pass, test:fail)"
            ));
        }
        let data = &event["data"];
        if !data.is_object() {
            return Err(format!("line {at}: an event with no `data`"));
        }
        let name = words(data, "name", at)?;
        let nesting = number(data, "nesting", at)?;
        let line = number(data, "line", at)?;
        let column = number(data, "column", at)?;
        let file = words(data, "file", at)?;
        let path = Path::new(file);
        let path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());
        let relative = path
            .strip_prefix(&root)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");
        let stack = open.entry(relative.clone()).or_default();
        // Node reports each file as a test named by the path it was given, at its first line.
        let own_file = nesting == 0
            && line == 1
            && column == 1
            && relative.ends_with(&name.replace('\\', "/"));
        if kind == "test:start" {
            if own_file {
                continue;
            }
            if stack.len() < nesting {
                return Err(format!(
                    "line {at}: the events do not nest: {name:?} starts at depth {nesting} in \
                     {relative}, and only {} suites have started",
                    stack.len()
                ));
            }
            if let Some(held) = stack.get(nesting) {
                return Err(format!(
                    "line {at}: the events do not nest: {name:?} starts at depth {nesting} in \
                     {relative}, and {:?} has started at that depth and not ended",
                    held.name
                ));
            }
            stack.push(Open {
                name: name.to_owned(),
                line,
                first: report.cases.len(),
            });
            continue;
        }
        let details = &data["details"];
        let suite = match details["type"].as_str() {
            Some("test") => false,
            Some("suite") => true,
            _ => {
                return Err(format!(
                    "line {at}: an event whose `details.type` is neither test nor suite"
                ));
            }
        };
        let skip = directive(data, "skip", at)?;
        let todo = directive(data, "todo", at)?;
        let failure = if kind == "test:fail" {
            let error = &details["error"];
            let word = error["failureType"].as_str().ok_or_else(|| {
                format!("line {at}: a failed event whose `details.error.failureType` is missing or is no text")
            })?;
            let message = error["message"].as_str().unwrap_or_default();
            Some((word, message, error))
        } else {
            None
        };
        if own_file {
            if let Some((_, message, error)) = failure {
                let how = match (error["exitCode"].as_u64(), error["signal"].as_str()) {
                    (Some(code), _) => format!(" (exit code {code})"),
                    (None, Some(signal)) => format!(" (signal {signal})"),
                    (None, None) => String::new(),
                };
                report
                    .errors
                    .push(format!("{relative}: the test file failed: {message}{how}"));
            }
            continue;
        }
        if stack.len() <= nesting {
            return Err(format!(
                "line {at}: the events do not nest: {name:?} ends at depth {nesting} in {relative}, \
                 and no test has started there"
            ));
        }
        if stack.len() > nesting + 1 {
            return Err(format!(
                "line {at}: the events do not nest: {name:?} ends at depth {nesting} in {relative}, \
                 but {:?} is still open at depth {}",
                stack[stack.len() - 1].name,
                stack.len() - 1
            ));
        }
        if stack[nesting].name != name || stack[nesting].line != line {
            return Err(format!(
                "line {at}: the events do not nest: {name:?} ends at depth {nesting} in {relative}, \
                 and the test that started there is not it"
            ));
        }
        let mut titles: Vec<String> = stack.iter().map(|held| held.name.clone()).collect();
        let first = stack[nesting].first;
        stack.pop();
        if suite {
            let Some((word, message, _)) = failure else {
                settle(&mut report, &mut cancelled, first, &relative, false);
                continue;
            };
            if word == "cancelledByParent" {
                // The tests under it stay cancelled for the suite above it to settle.
                continue;
            }
            let hook = word == "hookFailed";
            settle(&mut report, &mut cancelled, first, &relative, hook);
            if word == "subtestsFailed" {
                continue;
            }
            let what = if hook { "failed in a hook" } else { "failed" };
            report.errors.push(format!(
                "{relative}: the suite {} {what}: {message}",
                titles.join(" > ")
            ));
            continue;
        }
        let by_parent = skip.is_none()
            && todo.is_none()
            && matches!(failure, Some(("cancelledByParent", _, _)));
        if !by_parent {
            settle(&mut report, &mut cancelled, first, &relative, false);
        }
        let (outcome, reason) = match (skip.or(todo), failure) {
            (Some(said), _) => (Outcome::Ignored, Some(said)),
            (None, None) => (Outcome::Passed, None),
            (None, Some(("cancelledByParent", _, _))) => {
                cancelled.push(report.cases.len());
                (Outcome::Failed, Some(CANCELLED.to_owned()))
            }
            (None, Some(_)) => (Outcome::Failed, None),
        };
        report.cases.push(Case {
            file: relative,
            line,
            titles: std::mem::take(&mut titles),
            project: None,
            identity: None,
            outcome,
            reason,
            flaky: false,
        });
    }
    let mut unended: Vec<String> = open
        .iter()
        .filter(|(_, stack)| !stack.is_empty())
        .map(|(file, stack)| {
            let names: Vec<&str> = stack.iter().map(|held| held.name.as_str()).collect();
            format!("{file}: {}", names.join(" > "))
        })
        .collect();
    unended.sort();
    if !unended.is_empty() {
        return Err(format!(
            "the report ends with tests that have started and not ended ({}): the run stopped \
             before they ended",
            unended.join("; ")
        ));
    }
    report.non_empty()
}

/// Settles the tests that Node cancelled in `file` from the case `first` on, now that a test or a
/// suite that began before them has ended: they read not run when a set-up hook of that suite failed
/// (`set_up`), and as they came out when the end was of any other kind, since nothing that set up
/// the suite cancelled them.
fn settle(report: &mut Report, cancelled: &mut Vec<usize>, first: usize, file: &str, set_up: bool) {
    cancelled.retain(|&case| {
        let settled = case >= first && report.cases[case].file == file;
        if settled && set_up {
            report.cases[case].outcome = Outcome::NotRun;
            report.cases[case].reason = Some(SET_UP_FAILED.to_owned());
        }
        !settled
    });
}
