//! The Node reader, over the reports that the reporter module wrote for Node 22.23.2: what each
//! report says of a test, a suite and a file, and what the reader hands the aggregation.

use std::path::{Path, PathBuf};

use kr_conformance::js::{self, Case, Outcome, Report};
use kr_conformance::node;
use serde_json::{Value, json};

const OUTCOMES: &str = "pkg/outcomes.mjs";
const HOOKS: &str = "pkg/hooks.mjs";
const CRASH: &str = "pkg/crash.mjs";

/// The reports the folder holds, as their files name them.
const REPORTS: [&str; 5] = ["outcomes", "hooks", "crash", "empty", "all"];

fn folder() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/js-reports/node-22.23.2")
}

/// The stored report called `name`, with the root its paths carry replaced by `root`.
fn stored(name: &str, root: &Path) -> String {
    std::fs::read_to_string(folder().join(format!("{name}.jsonl")))
        .expect("the report")
        .replace("${ROOT}", &root.to_string_lossy().replace('\\', "/"))
}

/// The stored report `name`, edited line by line by `change`, as the reader reads it.
fn edited(name: &str, change: impl FnOnce(&mut Vec<Value>)) -> Result<Report, String> {
    let directory = tempfile::tempdir().expect("a root");
    let root = std::fs::canonicalize(directory.path()).expect("its canonical path");
    let mut lines: Vec<Value> = stored(name, &root)
        .lines()
        .map(|line| serde_json::from_str(line).expect("JSON"))
        .collect();
    change(&mut lines);
    let text: String = lines.iter().map(|line| format!("{line}\n")).collect();
    node::parse(&text, &root)
}

/// The text `text` as the reader reads it, in the root of a copy.
fn parsed(text: &str) -> Result<Report, String> {
    let directory = tempfile::tempdir().expect("a root");
    let root = std::fs::canonicalize(directory.path()).expect("its canonical path");
    node::parse(text, &root)
}

/// The stored report called `name`, read as the plan's step reads it, in the root of a copy.
fn read(name: &str) -> Report {
    let directory = tempfile::tempdir().expect("a root");
    let root = std::fs::canonicalize(directory.path()).expect("its canonical path");
    node::parse(&stored(name, &root), &root).expect("the stored report is readable")
}

/// The cases of `file` that hold the titles `titles`, in the report's order.
fn of<'r>(report: &'r Report, file: &str, titles: &[&str]) -> Vec<&'r Case> {
    report
        .cases
        .iter()
        .filter(|case| case.file == file && case.titles == titles)
        .collect()
}

/// The one case of `file` that holds `titles`.
fn one<'r>(report: &'r Report, file: &str, titles: &[&str]) -> &'r Case {
    let found = of(report, file, titles);
    assert_eq!(found.len(), 1, "{file} {titles:?}: {:?}", report.cases);
    found[0]
}

fn text_of(case: &Case) -> &str {
    case.reason.as_deref().unwrap_or_default()
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: a test
/// that passed reads passed and one that failed reads failed, each with the file and the line its
/// call starts on and no reason, and the report's file names are relative to the repository.
#[test]
fn a_test_that_passed_reads_passed_and_one_that_failed_reads_failed() {
    let report = read("outcomes");
    let passed = one(&report, OUTCOMES, &["passes"]);
    assert_eq!((passed.outcome, passed.line), (Outcome::Passed, 4));
    assert_eq!(passed.reason, None);
    let failed = one(&report, OUTCOMES, &["fails"]);
    assert_eq!((failed.outcome, failed.line), (Outcome::Failed, 6));
    assert_eq!(failed.reason, None);
    assert!(report.errors.is_empty(), "{:?}", report.errors);
}

/// KR-REQ-29.01: a declared skip reads ignored with the text its author wrote, or `skip` when the
/// author wrote none, and the directive counts whether the test would have passed or failed.
#[test]
fn a_declared_skip_reads_ignored_with_its_text_or_the_word_skip() {
    let report = read("outcomes");
    let with_text = one(&report, OUTCOMES, &["skipped with text"]);
    assert_eq!(with_text.outcome, Outcome::Ignored);
    assert_eq!(with_text.reason.as_deref(), Some("not now"));
    let plain = one(&report, OUTCOMES, &["skipped plainly"]);
    assert_eq!(plain.outcome, Outcome::Ignored);
    assert_eq!(plain.reason.as_deref(), Some("skip"));
    let chained = one(&report, OUTCOMES, &["chained skip"]);
    assert_eq!(chained.outcome, Outcome::Ignored);
    assert_eq!(
        one(&report, OUTCOMES, &["skip that would fail"]).outcome,
        Outcome::Ignored
    );
}

/// KR-REQ-29.01: a to-do test reads ignored with its text, or `todo`, whether it passed or failed:
/// a failing to-do test does not fail Node's run, so it is no failure of the step.
#[test]
fn a_todo_test_reads_ignored_whether_it_passed_or_failed() {
    let report = read("outcomes");
    let passing = one(&report, OUTCOMES, &["todo that passes"]);
    assert_eq!(passing.outcome, Outcome::Ignored);
    assert_eq!(passing.reason.as_deref(), Some("later"));
    let failing = one(&report, OUTCOMES, &["todo that fails"]);
    assert_eq!(failing.outcome, Outcome::Ignored);
    assert_eq!(failing.reason.as_deref(), Some("todo"));
    assert!(report.errors.is_empty(), "{:?}", report.errors);
}

/// KR-REQ-29.01: the directive reads before the outcome on both events: a skip on a failed event
/// reads ignored as a to-do on one does, and a skip on a passed event too.
#[test]
fn a_directive_on_a_failed_event_reads_ignored_as_it_does_on_a_passed_one() {
    let report = edited("outcomes", |lines| {
        for line in lines.iter_mut() {
            if line["type"] == "test:fail" && line["data"]["name"] == "fails" {
                line["data"]["skip"] = "skipped later".into();
            }
        }
    })
    .expect("a report");
    let skipped = one(&report, OUTCOMES, &["fails"]);
    assert_eq!(skipped.outcome, Outcome::Ignored);
    assert_eq!(skipped.reason.as_deref(), Some("skipped later"));
}

/// KR-REQ-29.01: a suite is no test. The report holds a suite's start and its end, and the reader
/// reads neither as a case.
#[test]
fn a_suite_is_no_case() {
    let report = read("outcomes");
    for titles in [&["outer"][..], &["outer", "deep"]] {
        assert!(
            of(&report, OUTCOMES, titles).is_empty(),
            "{titles:?} is a suite"
        );
    }
    assert_eq!(report.cases.len(), 20, "{:?}", report.cases);
}

/// KR-REQ-29.01: the titles of a test are the titles of its suites, outermost first, and its own,
/// as the events nest.
#[test]
fn the_titles_of_a_test_come_from_the_suites_that_it_stands_in() {
    let report = read("outcomes");
    assert!(
        report
            .cases
            .iter()
            .any(|case| case.file == OUTCOMES && case.titles == ["outer", "deep", "inner one"]),
        "{:?}",
        report.cases
    );
    assert_eq!(
        one(&report, OUTCOMES, &["outer", "deep", "inner one"]).line,
        26
    );
    assert_eq!(
        one(&report, OUTCOMES, &["outer", "deep", "inner two"]).outcome,
        Outcome::Failed
    );
    assert_eq!(
        one(&report, OUTCOMES, &["outer", "sibling"]).outcome,
        Outcome::Passed
    );
    // A test declared inside another test stands under its title.
    assert_eq!(
        one(&report, OUTCOMES, &["with subtests", "second subtest"]).outcome,
        Outcome::Passed
    );
}

/// KR-REQ-29.01: a suite that failed only because a child failed holds no failure of its own: the
/// child is the one failed case, and the report holds no error.
#[test]
fn a_suite_that_failed_because_a_child_failed_adds_no_second_failure() {
    let report = read("outcomes");
    let failed: Vec<&Case> = report
        .cases
        .iter()
        .filter(|case| case.titles.first().is_some_and(|title| title == "outer"))
        .filter(|case| case.outcome == Outcome::Failed)
        .collect();
    assert_eq!(failed.len(), 1, "{failed:?}");
    assert_eq!(failed[0].titles, ["outer", "deep", "inner two"]);
    assert!(report.errors.is_empty(), "{:?}", report.errors);
}

/// KR-REQ-29.01: the tests that a loop declares stand at one line, each its own case, in the report's
/// order, and a case has no token of its own that the tool gave it.
#[test]
fn the_tests_of_a_loop_are_cases_of_one_line_and_each_is_kept() {
    let report = read("outcomes");
    let rows: Vec<(&[String], Outcome)> = report
        .at(OUTCOMES, 35)
        .map(|case| (case.titles.as_slice(), case.outcome))
        .collect();
    assert_eq!(
        rows,
        [
            (&["row alpha".to_owned()][..], Outcome::Passed),
            (&["row alpha".to_owned()][..], Outcome::Passed),
            (&["row beta".to_owned()][..], Outcome::Passed),
        ]
    );
    let same: Vec<Outcome> = report.at(OUTCOMES, 39).map(|case| case.outcome).collect();
    assert_eq!(same, [Outcome::Passed, Outcome::Failed]);
    assert!(report.cases.iter().all(|case| case.identity.is_none()));
    assert!(report.cases.iter().all(|case| case.project.is_none()));
}

/// KR-REQ-29.01: Node has no retry, so no case is flaky.
#[test]
fn no_case_is_flaky() {
    for name in ["outcomes", "hooks", "all"] {
        let report = read(name);
        assert!(!report.cases.is_empty(), "{name}");
        assert!(report.cases.iter().all(|case| !case.flaky), "{name}");
    }
}

/// The report `outcomes`, with the events that end the test called `sibling` given `skip` and
/// `todo`.
fn with_directives(skip: Option<&str>, todo: Option<&str>) -> Report {
    edited("outcomes", |lines| {
        for line in lines
            .iter_mut()
            .filter(|line| line["type"] == "test:pass" && line["data"]["name"] == "sibling")
        {
            if let Some(text) = skip {
                line["data"]["skip"] = Value::String(text.to_owned());
            }
            if let Some(text) = todo {
                line["data"]["todo"] = Value::String(text.to_owned());
            }
        }
    })
    .expect("the edited report is read")
}

/// KR-REQ-29.01: where an event holds both directives the skip is the one that counts, and a
/// directive whose text is empty reads as its word, as one that is `true` does.
#[test]
fn a_skip_wins_over_a_todo_and_a_directive_of_empty_text_reads_as_its_word() {
    let both = with_directives(Some("not now"), Some("later"));
    let case = one(&both, OUTCOMES, &["outer", "sibling"]);
    assert_eq!(case.outcome, Outcome::Ignored);
    assert_eq!(text_of(case), "not now");
    let empty_skip = with_directives(Some(""), None);
    assert_eq!(
        text_of(one(&empty_skip, OUTCOMES, &["outer", "sibling"])),
        "skip"
    );
    let empty_todo = with_directives(None, Some(""));
    assert_eq!(
        text_of(one(&empty_todo, OUTCOMES, &["outer", "sibling"])),
        "todo"
    );
}

/// The places in `lines` of the events of the top-level test called `title`, from its start to its
/// end.
fn block_of(lines: &[Value], title: &str) -> std::ops::RangeInclusive<usize> {
    let at = |is_start: bool| {
        lines.iter().position(|line| {
            (line["type"] == "test:start") == is_start
                && line["data"]["name"] == title
                && line["data"]["nesting"] == 0
        })
    };
    at(true).expect("its start")..=at(false).expect("its end")
}

/// KR-REQ-29.01: a failed set-up hook marks as not run the tests that Node cancelled under its own
/// suite and no others: not a test that its parent's timeout cancelled earlier in the file, and not
/// a test of another file whose events came between the suite's start and its end.
#[test]
fn a_failed_hook_marks_only_the_tests_cancelled_under_its_own_suite() {
    let earlier = edited("hooks", |lines| {
        let range = block_of(lines, "parent that times out");
        let block: Vec<Value> = lines.drain(range).collect();
        for (offset, line) in block.into_iter().enumerate() {
            lines.insert(1 + offset, line);
        }
    })
    .expect("the edited report is read");
    let child = one(
        &earlier,
        HOOKS,
        &["parent that times out", "child still running"],
    );
    assert_eq!(child.outcome, Outcome::Failed);
    assert_eq!(
        one(&earlier, HOOKS, &["broken setup", "first child"]).outcome,
        Outcome::NotRun
    );
    let between = edited("hooks", |lines| {
        let range = block_of(lines, "parent that times out");
        let mut copy: Vec<Value> = lines[range].to_vec();
        for line in &mut copy {
            let file = line["data"]["file"]
                .as_str()
                .expect("a file")
                .replace("hooks.mjs", "other.mjs");
            line["data"]["file"] = Value::String(file);
        }
        let start = lines
            .iter()
            .position(|line| {
                line["type"] == "test:start"
                    && line["data"]["name"] == "broken setup"
                    && line["data"]["nesting"] == 0
            })
            .expect("the suite's start");
        for (offset, line) in copy.into_iter().enumerate() {
            lines.insert(start + 1 + offset, line);
        }
    })
    .expect("the edited report is read");
    let other = one(
        &between,
        "pkg/other.mjs",
        &["parent that times out", "child still running"],
    );
    assert_eq!(other.outcome, Outcome::Failed);
    assert_eq!(
        one(&between, HOOKS, &["broken setup", "first child"]).outcome,
        Outcome::NotRun
    );
}

/// KR-REQ-29.01: a test that starts deeper than the suites that have started is refused at its own
/// line, and not only where its end fails to match.
#[test]
fn a_test_that_starts_deeper_than_any_suite_has_started_is_refused_at_its_start() {
    let event = |kind: &str, name: &str, nesting: u64, line: u64| {
        let mut data = json!({
            "name": name, "nesting": nesting, "line": line, "column": 1, "file": "/r/pkg/a.mjs"
        });
        if kind != "test:start" {
            data["details"] = json!({ "type": "test" });
        }
        format!("{}\n", json!({ "type": kind, "data": data }))
    };
    let text = format!(
        "{}{}{}{}",
        "{\"type\":\"node:version\",\"version\":\"22.23.2\"}\n",
        event("test:start", "outer", 0, 3),
        event("test:start", "deep", 2, 5),
        event("test:pass", "outer", 0, 3)
    );
    let refusal = parsed(&text).expect_err("events that do not nest");
    assert!(
        refusal.contains("line 3") && refusal.contains("do not nest"),
        "{refusal}"
    );
}

/// KR-REQ-29.01: a suite whose set-up hook failed is an error of the report, which fails the step;
/// the tests that Node cancelled under it, and the tests of a suite inside it, read not run with a
/// reason that says their suite's set-up failed, and a suite that failed in its tear-down hook is an
/// error too, with its tests as they came out.
#[test]
fn a_suite_whose_hook_failed_is_an_error_and_the_tests_under_it_are_not_run() {
    let report = read("hooks");
    assert_eq!(report.errors.len(), 2, "{:?}", report.errors);
    assert!(
        report.errors[0].contains("broken setup") && report.errors[0].contains("setup failed"),
        "{:?}",
        report.errors
    );
    assert!(
        report.errors[1].contains("broken teardown")
            && report.errors[1].contains("teardown failed"),
        "{:?}",
        report.errors
    );
    for titles in [
        &["broken setup", "first child"][..],
        &["broken setup", "nested", "grandchild"],
    ] {
        let case = one(&report, HOOKS, titles);
        assert_eq!(case.outcome, Outcome::NotRun, "{titles:?}");
        assert!(text_of(case).contains("set-up"), "{titles:?}: {case:?}");
    }
    assert_eq!(
        one(
            &report,
            HOOKS,
            &["broken teardown", "ran before the teardown"]
        )
        .outcome,
        Outcome::Passed
    );
}

/// KR-REQ-29.01: a test that Node cancelled because its parent ended first, under no failed hook,
/// reads failed: its parent timed out, and the test never finished.
#[test]
fn a_test_cancelled_by_its_parent_under_no_failed_hook_reads_failed() {
    let report = read("hooks");
    let child = one(
        &report,
        HOOKS,
        &["parent that times out", "child still running"],
    );
    assert_eq!(child.outcome, Outcome::Failed);
    assert!(text_of(child).contains("parent"), "{child:?}");
    assert_eq!(
        one(&report, HOOKS, &["parent that times out"]).outcome,
        Outcome::Failed
    );
}

/// KR-REQ-29.01: a test of a healthy suite reads as it came out, and the suite that held a failed
/// child adds no error.
#[test]
fn the_tests_of_a_suite_that_held_a_failed_child_read_as_they_came_out() {
    let report = read("hooks");
    assert_eq!(
        one(
            &report,
            HOOKS,
            &["healthy suite with a failing child", "good child"]
        )
        .outcome,
        Outcome::Passed
    );
    assert_eq!(
        one(
            &report,
            HOOKS,
            &["healthy suite with a failing child", "bad child"]
        )
        .outcome,
        Outcome::Failed
    );
    assert!(
        report
            .errors
            .iter()
            .all(|error| !error.contains("healthy suite")),
        "{:?}",
        report.errors
    );
}

/// KR-REQ-29.01: a file that failed while it loaded, which Node reports as a test named by the file,
/// is an error of the report with its exit code, and not a case.
#[test]
fn a_file_that_failed_to_load_is_an_error_and_not_a_case() {
    let directory = tempfile::tempdir().expect("a root");
    let root = std::fs::canonicalize(directory.path()).expect("its canonical path");
    let result = node::parse(&stored("crash", &root), &root);
    assert!(result.is_ok(), "{result:?}");
    let report = result.expect("the report is read");
    assert!(report.cases.is_empty(), "{:?}", report.cases);
    assert_eq!(report.errors.len(), 1, "{:?}", report.errors);
    assert!(
        report.errors[0].contains(CRASH) && report.errors[0].contains("exit code 1"),
        "{:?}",
        report.errors
    );
}

/// KR-REQ-29.01: a file that declares no test, which Node reports as one test named by the file that
/// passed, is no case, and a report of no case and no error is no report.
#[test]
fn a_file_with_no_test_gives_no_case_and_an_empty_report_is_refused() {
    let refusal = parsed(&stored("empty", Path::new("/r"))).expect_err("an empty report");
    assert_eq!(refusal, js::HOLDS_NO_TEST);
}

/// KR-REQ-29.01: a report of several files reads each file's tests under the suites of that file.
#[test]
fn a_report_of_several_files_reads_each_files_titles_alone() {
    let report = read("all");
    assert_eq!(report.cases.len(), 20 + 7, "{:?}", report.cases);
    assert_eq!(report.errors.len(), 3, "{:?}", report.errors);
    assert_eq!(
        one(&report, OUTCOMES, &["outer", "sibling"]).outcome,
        Outcome::Passed
    );
    assert_eq!(
        one(&report, HOOKS, &["broken setup", "first child"]).outcome,
        Outcome::NotRun
    );
}

/// KR-REQ-29.01, the stored reports' provenance: each report names the Node that wrote it on its
/// first line, the version is the one the provenance file names, and no stored path is a path of
/// the machine that captured them.
#[test]
fn the_stored_reports_name_their_version_and_hold_no_absolute_path() {
    let provenance = std::fs::read_to_string(folder().join("PROVENANCE")).expect("provenance");
    let version = provenance
        .lines()
        .find_map(|line| line.strip_prefix("version: "))
        .expect("a version line");
    for name in REPORTS {
        let text = std::fs::read_to_string(folder().join(format!("{name}.jsonl"))).expect("report");
        let first: Value =
            serde_json::from_str(text.lines().next().expect("a line")).expect("JSON");
        assert_eq!(first["type"], "node:version", "{name}");
        assert_eq!(first["version"], version, "{name}");
        for line in text.lines() {
            let value: Value = serde_json::from_str(line).expect("JSON");
            let mut found = Vec::new();
            absolute_paths(&value, &mut found);
            assert!(found.is_empty(), "{name}: {found:?}");
        }
    }
}

/// Every string of `value` that starts with `/`, which is an absolute path of the machine that
/// captured the report: the stored reports write the capture's root as `${ROOT}`.
fn absolute_paths(value: &Value, found: &mut Vec<String>) {
    match value {
        Value::String(text) if text.starts_with('/') => found.push(text.clone()),
        Value::Array(items) => items.iter().for_each(|item| absolute_paths(item, found)),
        Value::Object(members) => members
            .values()
            .for_each(|member| absolute_paths(member, found)),
        _ => {}
    }
}

/// KR-REQ-29.01: a report that cannot be read, a line that is not JSON and a report of the wrong
/// shape are each refused with a reason of their own, and none reads as a pass.
#[test]
fn a_report_that_is_missing_not_json_or_of_the_wrong_shape_is_refused() {
    let directory = tempfile::tempdir().expect("a root");
    let missing = node::read(&directory.path().join("nothing.jsonl"), directory.path())
        .expect_err("a missing report");
    assert!(missing.contains("could not be read"), "{missing}");

    let version = r#"{"type":"node:version","version":"22.23.2"}"#;
    let refusal = parsed(&format!("{version}\nnot json\n")).expect_err("not JSON");
    assert!(
        refusal.contains("line 2") && refusal.contains("not JSON"),
        "{refusal}"
    );

    for (what, line, says) in [
        ("an event with no type", r#"{"data":{}}"#, "`type`"),
        (
            "an event of a type the reporter does not write",
            r#"{"type":"test:diagnostic","data":{}}"#,
            "test:diagnostic",
        ),
        ("an event with no data", r#"{"type":"test:pass"}"#, "`data`"),
        (
            "a test with no name",
            r#"{"type":"test:start","data":{"nesting":0,"line":1,"column":1,"file":"/r/a.mjs"}}"#,
            "`name`",
        ),
        (
            "a test with no line",
            r#"{"type":"test:start","data":{"name":"t","nesting":0,"column":1,"file":"/r/a.mjs"}}"#,
            "`line`",
        ),
        (
            "a test with a nesting that is no number",
            r#"{"type":"test:start","data":{"name":"t","nesting":"0","line":1,"column":1,"file":"/r/a.mjs"}}"#,
            "`nesting`",
        ),
    ] {
        let refusal = parsed(&format!("{version}\n{line}\n")).expect_err(what);
        assert!(refusal.contains(says), "{what}: {refusal}");
    }
}

/// KR-REQ-29.01: an event whose suites did not start before it, which a report of tests that ran
/// side by side would give, is refused, since the titles would be a guess.
#[test]
fn an_event_that_does_not_nest_in_the_events_before_it_is_refused() {
    let refusal = edited("outcomes", |lines| {
        // Drop the start of the suite "outer", so that the tests under it have no suite to nest in.
        lines.retain(|line| !(line["type"] == "test:start" && line["data"]["name"] == "outer"));
    })
    .expect_err("a report whose events do not nest");
    assert!(refusal.contains("nest"), "{refusal}");
}

/// KR-REQ-29.01: a status, a directive or a kind of test that the reporter does not write is
/// refused, since the word could stand for a failure.
#[test]
fn a_directive_or_a_kind_the_reporter_does_not_write_is_refused() {
    for (what, change, says) in [
        (
            "a skip that is a number",
            Box::new(|data: &mut Value| data["skip"] = 3.into()) as Box<dyn Fn(&mut Value)>,
            "`skip`",
        ),
        (
            "a todo that is a list",
            Box::new(|data: &mut Value| data["todo"] = Value::Array(Vec::new())),
            "`todo`",
        ),
        (
            "a kind that is neither test nor suite",
            Box::new(|data: &mut Value| data["details"]["type"] = "hook".into()),
            "`details.type`",
        ),
    ] {
        let refusal = edited("outcomes", |lines| {
            for line in lines.iter_mut() {
                if line["type"] == "test:pass" && line["data"]["name"] == "passes" {
                    change(&mut line["data"]);
                }
            }
        })
        .expect_err(what);
        assert!(refusal.contains(says), "{what}: {refusal}");
    }
}

/// KR-REQ-29.01: the reader reads the reports of Node 22.23, every patch release of that line, and
/// refuses a report of any other version or of none, and names the version it found.
#[test]
fn a_report_of_a_node_version_the_reader_does_not_read_is_refused() {
    for version in ["22.23.1", "22.23.2", "22.23.10"] {
        let report = edited("outcomes", |lines| lines[0]["version"] = version.into());
        assert!(report.is_ok(), "{version}: {:?}", report.err());
    }
    for version in [
        "22.24.0",
        "22.22.9",
        "20.19.0",
        "22.23",
        "22.23.",
        "22.23.x",
        "22.23.1-rc.1",
        "122.23.1",
        "22.230.1",
    ] {
        let refusal =
            edited("outcomes", |lines| lines[0]["version"] = version.into()).expect_err(version);
        assert!(
            refusal.contains(version) && refusal.contains("22.23"),
            "{version}: {refusal}"
        );
    }
    let numeric = edited("outcomes", |lines| lines[0]["version"] = 22.into()).expect_err("number");
    assert!(numeric.contains("version"), "{numeric}");
    let headless = edited("outcomes", |lines| {
        lines.remove(0);
    })
    .expect_err("no version line");
    assert!(headless.contains("version"), "{headless}");
    let nothing = parsed("").expect_err("an empty text");
    assert!(nothing.contains("version"), "{nothing}");
}

/// KR-REQ-29.01: a report that holds the version line and nothing else is no report.
#[test]
fn a_report_of_a_version_line_only_holds_no_test() {
    let refusal =
        parsed("{\"type\":\"node:version\",\"version\":\"22.23.2\"}\n").expect_err("no test");
    assert_eq!(refusal, js::HOLDS_NO_TEST);
}
