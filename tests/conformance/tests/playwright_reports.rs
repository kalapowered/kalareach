//! The Playwright reader, over the JSON reports that Playwright 1.63.0 wrote: what each report says of
//! a test, its project and the run, and what the reader hands the aggregation.

use std::path::{Path, PathBuf};

use kr_conformance::js::{Case, Outcome, Report};
use kr_conformance::playwright;
use serde_json::{Value, json};

/// The file of the tests that every outcome is in, as the repository holds it: the reports' root
/// folder is the folder of the tests, so the reader joins it to the file's own name.
const OUTCOMES: &str = "outcomes/e2e/outcomes.spec.ts";

/// The reports the folder holds, as their files name them.
const REPORTS: [&str; 7] = [
    "outcomes-merged",
    "outcomes-split",
    "stopped",
    "broken",
    "empty",
    "timedout",
    "limited",
];

fn folder() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/js-reports/playwright-1.63.0")
}

/// The stored report called `name`, with the root its paths carry replaced by `root`.
fn stored(name: &str, root: &Path) -> Value {
    let text = std::fs::read_to_string(folder().join(format!("{name}.json"))).expect("the report");
    serde_json::from_str(&text.replace("${ROOT}", &root.to_string_lossy().replace('\\', "/")))
        .expect("JSON")
}

/// The stored report called `name`, read as the plan's step reads it, in the root of a copy.
fn read(name: &str) -> Report {
    let directory = tempfile::tempdir().expect("a root");
    let root = std::fs::canonicalize(directory.path()).expect("its canonical path");
    playwright::parse(&stored(name, &root), &root).expect("the stored report is readable")
}

/// The cases of `file`, in the report's order.
fn of<'r>(report: &'r Report, file: &str) -> Vec<&'r Case> {
    report
        .cases
        .iter()
        .filter(|case| case.file == file)
        .collect()
}

/// The cases of the outcomes file that stand in the suite `suite` and ran in `project`, in the
/// report's order.
fn group<'r>(report: &'r Report, suite: &str, project: &str) -> Vec<&'r Case> {
    of(report, OUTCOMES)
        .into_iter()
        .filter(|case| {
            case.titles.first().is_some_and(|title| title == suite)
                && case.project.as_deref() == Some(project)
        })
        .collect()
}

/// The file of the run that stopped at its first failure.
const STOPPED: &str = "stopped/e2e/stopped.spec.ts";

/// The cases of the stopped run whose own title is `title`.
fn stopped<'r>(report: &'r Report, title: &str) -> Vec<&'r Case> {
    of(report, STOPPED)
        .into_iter()
        .filter(|case| case.titles.last().is_some_and(|last| last == title))
        .collect()
}

/// The last title of each case, and what it came to.
fn came_to<'r>(cases: &[&'r Case]) -> Vec<(&'r str, Outcome)> {
    cases
        .iter()
        .map(|case| (case.titles.last().map_or("", String::as_str), case.outcome))
        .collect()
}

fn text_of(case: &Case) -> &str {
    case.reason.as_deref().unwrap_or_default()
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

/// The stored report `name`, edited by `change`, as the reader reads it.
fn parsed(name: &str, change: impl FnOnce(&mut Value)) -> Result<Report, String> {
    let directory = tempfile::tempdir().expect("a root");
    let root = std::fs::canonicalize(directory.path()).expect("its canonical path");
    let mut value = stored(name, &root);
    change(&mut value);
    playwright::parse(&value, &root)
}

/// Every test object of `suite` and the suites in it.
fn tests_of<'v>(suite: &'v mut Value, found: &mut Vec<&'v mut Value>) {
    let Some(members) = suite.as_object_mut() else {
        return;
    };
    for (name, member) in members.iter_mut() {
        let Some(items) = member.as_array_mut() else {
            continue;
        };
        match name.as_str() {
            "suites" => items.iter_mut().for_each(|child| tests_of(child, found)),
            "specs" => {
                for spec in items {
                    if let Some(tests) = spec.get_mut("tests").and_then(Value::as_array_mut) {
                        found.extend(tests.iter_mut());
                    }
                }
            }
            _ => {}
        }
    }
}

/// Every spec of `suite` and of the suites in it, with its file set to `file`.
fn rename_specs(suite: &mut Value, file: &str) {
    if let Some(specs) = suite.get_mut("specs").and_then(Value::as_array_mut) {
        for spec in specs {
            spec["file"] = json!(file);
        }
    }
    if let Some(children) = suite.get_mut("suites").and_then(Value::as_array_mut) {
        for child in children {
            rename_specs(child, file);
        }
    }
}

/// The stored report `name` with the first test for which `pick` holds edited by `change`, as the
/// reader reads it.
fn edited(
    name: &str,
    pick: impl Fn(&Value) -> bool,
    change: impl FnOnce(&mut Value),
) -> Result<Report, String> {
    parsed(name, |report| {
        let mut tests = Vec::new();
        for suite in report["suites"].as_array_mut().expect("suites") {
            tests_of(suite, &mut tests);
        }
        let test = tests
            .into_iter()
            .find(|test| pick(test))
            .expect("a test of that kind");
        change(test);
    })
}

/// Which test of a report a case damages, and how.
type Pick = fn(&Value) -> bool;
type Change = fn(&mut Value);

/// A test with one attempt that came to what it expected, which passed.
fn passed_at_once(test: &Value) -> bool {
    test["status"] == "expected"
        && test["expectedStatus"] == "passed"
        && test["results"]
            .as_array()
            .is_some_and(|attempts| attempts.len() == 1)
}

/// A test that passed on a retry.
fn passed_on_a_retry(test: &Value) -> bool {
    test["status"] == "flaky"
        && test["expectedStatus"] == "passed"
        && test["results"][1]["status"] == "passed"
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: a test
/// whose attempts do not give the status it reports is refused, whatever the status, so that a
/// damaged report is never read as a pass: an attempt that was interrupted, failed, timed out or was
/// skipped under a status of `expected`, a test with no attempt where its status needs one, and an
/// `expectedStatus` the reporter does not write.
#[test]
fn a_test_whose_attempts_do_not_give_its_reported_status_is_refused() {
    for attempt in ["interrupted", "failed", "timedOut", "skipped"] {
        let why = edited("outcomes-merged", passed_at_once, |test| {
            test["results"][0]["status"] = json!(attempt);
        })
        .expect_err("an attempt that is not the test's status is refused");
        assert!(why.contains("attempt"), "{attempt}: {why}");
    }
    let damage: [(Pick, Change, &str); 4] = [
        (
            passed_at_once,
            |test| test["results"] = json!([]),
            "attempt",
        ),
        (
            passed_at_once,
            |test| test["status"] = json!("unexpected"),
            "attempt",
        ),
        (
            passed_on_a_retry,
            |test| test["results"] = json!([{"retry": 0, "status": "failed"}]),
            "attempt",
        ),
        (
            passed_on_a_retry,
            |test| test["expectedStatus"] = json!("weird"),
            "expectedStatus",
        ),
    ];
    for (pick, change, words) in damage {
        let why = edited("outcomes-merged", pick, change)
            .expect_err("a status that its attempts do not give is refused");
        assert!(why.contains(words), "{words}: {why}");
    }
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: an
/// attempt whose status is a word the reporter does not write, or is not text, is refused by the
/// check of the words, so that a damaged report is never read as a result. Each of the first two
/// damages gives a test whose status its attempts would agree with if the word were read as a
/// failure, so only the check of the words refuses it.
#[test]
fn an_attempt_with_a_status_the_reporter_does_not_write_is_refused_by_its_own_check() {
    let damage: [(Pick, Change, &str); 3] = [
        (
            passed_on_a_retry,
            |test| test["results"][0]["status"] = json!("weird"),
            "which the reporter does not write",
        ),
        (
            passed_at_once,
            |test| {
                test["status"] = json!("unexpected");
                test["results"] = json!([{"retry": 0, "status": "weird"}]);
            },
            "which the reporter does not write",
        ),
        (
            passed_at_once,
            |test| test["results"][0]["status"] = json!(7),
            "retry number or its status",
        ),
    ];
    for (pick, change, words) in damage {
        let why = edited("outcomes-merged", pick, change)
            .expect_err("an attempt with a status the reporter does not write is refused");
        assert!(why.contains(words), "{words}: {why}");
    }
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: a suite
/// whose `specs` is missing or is not a list, a suite whose `suites` is not a list, and a spec whose
/// `tests` is missing, is not a list or holds no test are refused, so that a damaged report never
/// loses a test without a word (a spec with no test is refused by its own check, in a report whose
/// counts still agree); a suite with no `suites` member reads.
#[test]
fn a_suite_or_spec_of_the_wrong_type_or_a_spec_with_no_test_is_refused() {
    let damage: [(Change, &str); 6] = [
        (
            |report| report["suites"][0]["specs"] = json!("damaged"),
            "specs",
        ),
        (
            |report| {
                let suite = report["suites"][0]["suites"][0]
                    .as_object_mut()
                    .expect("a suite");
                suite.remove("specs");
            },
            "specs",
        ),
        (
            |report| report["suites"][0]["suites"][0]["suites"] = json!(3),
            "suites",
        ),
        (
            |report| {
                let suites = report["suites"].as_array_mut().expect("suites");
                suites.push(json!({"title": "failed suite", "specs": "damaged"}));
            },
            "specs",
        ),
        (
            // A copy of a spec with its tests emptied adds no test, so the report's counts still
            // agree with its tests and only the check of the spec itself can refuse it.
            |report| {
                let specs = report["suites"][0]["specs"].as_array_mut().expect("specs");
                let mut empty = specs[0].clone();
                empty["tests"] = json!([]);
                specs.push(empty);
            },
            "has no `tests` list with a test in it",
        ),
        (
            |report| report["suites"][0]["specs"][0]["tests"] = json!("damaged"),
            "has no `tests` list with a test in it",
        ),
    ];
    for (change, words) in damage {
        let why =
            parsed("outcomes-merged", change).expect_err("a damaged suite or spec is refused");
        assert!(why.contains(words), "{words}: {why}");
    }
    assert!(
        parsed("outcomes-merged", |report| {
            let suite = report["suites"][0]["suites"][0]
                .as_object_mut()
                .expect("a suite");
            suite.remove("suites");
        })
        .is_ok(),
        "a suite with no `suites` member reads"
    );
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: a report
/// whose `stats` are missing or are not counts, or count other tests than the report holds, is
/// refused: Playwright counts every test it ran or did not run, so a report that lost a test, or a
/// whole file, is told by its counts.
#[test]
fn a_report_whose_counts_do_not_match_its_tests_is_refused() {
    let damage: [fn(&mut Value); 6] = [
        |report| {
            report.as_object_mut().expect("a report").remove("stats");
        },
        |report| report["stats"] = json!("none"),
        |report| report["stats"]["unexpected"] = json!("seven"),
        |report| {
            let expected = report["stats"]["expected"].as_u64().expect("a count");
            report["stats"]["expected"] = json!(expected + 1);
        },
        |report| {
            let specs = report["suites"][0]["specs"].as_array_mut().expect("specs");
            specs.pop();
        },
        |report| {
            let suites = report["suites"].as_array_mut().expect("suites");
            suites.clear();
        },
    ];
    for (index, change) in damage.into_iter().enumerate() {
        let why = parsed("outcomes-merged", change)
            .expect_err("a report whose counts do not match its tests is refused");
        assert!(why.contains("stats"), "damage {index}: {why}");
    }
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: a report
/// whose `config.version` is missing, is not text, or is not of the minor line that the reader's
/// captures were made with is refused with the version it holds, and any patch release of that line
/// reads. The whole text is the version: a line with no patch number, or with a patch that is not a
/// number, or with anything after the patch, is refused.
#[test]
fn a_report_of_another_version_or_of_none_is_refused_naming_the_version_found() {
    for version in [
        "1.62.0",
        "1.64.0",
        "2.0.0",
        "1.6.3",
        "latest",
        "1.63",
        "1.63.",
        "1.63.bad",
        "1.63.+1",
        "1.63.0-next",
        "1.63.0.1",
    ] {
        let why = parsed("outcomes-merged", |report| {
            report["config"]["version"] = json!(version);
        })
        .expect_err("another version is refused");
        assert!(why.contains(version), "{version}: {why}");
    }
    let damage: [fn(&mut Value); 2] = [
        |report| {
            report["config"]
                .as_object_mut()
                .expect("a config")
                .remove("version");
        },
        |report| report["config"]["version"] = json!(1.63),
    ];
    for change in damage {
        let why = parsed("outcomes-merged", change).expect_err("no version in text is refused");
        assert!(why.contains("config.version"), "{why}");
    }
    for version in ["1.63.0", "1.63.7", "1.63.12"] {
        let result = parsed("outcomes-merged", |report| {
            report["config"]["version"] = json!(version);
        });
        assert!(result.is_ok(), "{version}: {result:?}");
    }
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: a
/// version of the report that holds a line break stays inside one line of the error that quotes it,
/// so that the progress output keeps one line for each problem.
#[test]
fn a_version_with_a_line_break_stays_on_one_line_of_the_error_that_quotes_it() {
    let why = parsed("outcomes-merged", |report| {
        report["config"]["version"] = json!("1.62\nsecond line");
    })
    .expect_err("another version is refused");
    assert!(why.contains("1.62"), "{why:?}");
    assert!(!why.contains('\n'), "{why:?}");
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: the
/// file of a spec whose name holds a line break stays inside one line of the error of one of its
/// tests, for the same reason.
#[test]
fn a_spec_file_with_a_line_break_stays_on_one_line_of_the_error_of_its_test() {
    let why = parsed("outcomes-merged", |report| {
        let suites = report["suites"].as_array_mut().expect("suites");
        for suite in suites.iter_mut() {
            rename_specs(suite, "folder\nforms.spec.ts");
        }
        let mut tests = Vec::new();
        for suite in suites.iter_mut() {
            tests_of(suite, &mut tests);
        }
        tests[0]["status"] = json!("weird");
    })
    .expect_err("a status the reporter does not write is refused");
    assert!(why.contains("forms.spec.ts"), "{why:?}");
    assert!(!why.contains('\n'), "{why:?}");
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: a retry
/// number that cannot be counted from 1 is an error of the reader, whatever the build, and never a
/// panic or a wrapped number.
#[test]
fn a_retry_number_that_cannot_be_counted_is_a_reader_error() {
    for (failed, passed) in [(u64::MAX, 1), (0, u64::MAX)] {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            edited("outcomes-merged", passed_on_a_retry, |test| {
                test["results"] = json!([
                    {"retry": failed, "status": "failed"},
                    {"retry": passed, "status": "passed"}
                ]);
            })
        }));
        assert!(
            result.is_ok(),
            "the reader panicked at the retry numbers {failed} and {passed}"
        );
        let why = result
            .expect("the reader did not panic")
            .expect_err("a retry number that cannot be counted is refused");
        assert!(why.contains("retry"), "{why}");
    }
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: each
/// captured report names the tool, its version and the command that wrote it, the version is the
/// one the report itself records, and a report keeps no path of the machine that captured it.
#[test]
fn each_captured_report_names_its_tool_version_and_command_and_keeps_no_path() {
    let provenance = std::fs::read_to_string(folder().join("PROVENANCE")).expect("a provenance");
    let field = |name: &str| {
        provenance
            .lines()
            .find_map(|line| line.strip_prefix(&format!("{name}: ")))
            .unwrap_or_else(|| panic!("no `{name}` in the provenance"))
    };
    assert_eq!(field("tool"), "playwright");
    assert_eq!(field("version"), "1.63.0");
    assert!(!field("node").is_empty() && !field("date").is_empty());
    for name in REPORTS {
        let text =
            std::fs::read_to_string(folder().join(format!("{name}.json"))).expect("a report");
        let value: Value = serde_json::from_str(&text).expect("JSON");
        // The command that the provenance gives is the command line that the report records, with
        // the capture's folder as `${ROOT}`, and the folder it ran in.
        let argv: Vec<&str> = value["config"]["argv"]
            .as_array()
            .expect("the command line the report records")
            .iter()
            .filter_map(Value::as_str)
            .collect();
        let command = format!("command {name}");
        assert!(
            provenance.lines().any(|line| line.starts_with(&format!(
                "{command}: node {}, run in ${{ROOT}}",
                argv[1..].join(" ")
            ))),
            "{name}: the provenance's command is not the report's own: {argv:?}"
        );
        assert!(field(&command).contains("--reporter=json"), "{name}");
        assert_eq!(value["config"]["version"], "1.63.0", "{name}");
        assert!(
            value["suites"].is_array() && value["errors"].is_array(),
            "{name}"
        );
        assert!(
            value["config"]["rootDir"]
                .as_str()
                .is_some_and(|root| root.starts_with("${ROOT}/")),
            "{name}"
        );
        let mut absolute = Vec::new();
        absolute_paths(&value, &mut absolute);
        assert!(
            absolute.is_empty(),
            "{name}: a path of the capture machine: {absolute:?}"
        );
    }
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: a test
/// reads passed when it passed and failed when it failed, in the project that ran it, so a test that
/// fails in one project only is a passed case and a failed case.
#[test]
fn a_test_reads_passed_or_failed_by_its_status_in_the_project_that_ran_it() {
    for name in ["outcomes-merged", "outcomes-split"] {
        let report = read(name);
        let mut top: Vec<(String, String, Outcome, usize)> = of(&report, OUTCOMES)
            .into_iter()
            .filter(|case| case.titles.len() == 1)
            .map(|case| {
                (
                    case.titles[0].clone(),
                    case.project.clone().unwrap_or_default(),
                    case.outcome,
                    case.line,
                )
            })
            .collect();
        top.sort_by(|a, b| (&a.0, &a.1).cmp(&(&b.0, &b.1)));
        let wanted = |title: &str, project: &str, outcome: Outcome, line: usize| {
            (title.to_owned(), project.to_owned(), outcome, line)
        };
        assert_eq!(
            top,
            [
                wanted("fails", "one", Outcome::Failed, 7),
                wanted("fails", "two", Outcome::Failed, 7),
                wanted(
                    "fails in the second project only",
                    "one",
                    Outcome::Passed,
                    11
                ),
                wanted(
                    "fails in the second project only",
                    "two",
                    Outcome::Failed,
                    11
                ),
                wanted("passes", "one", Outcome::Passed, 3),
                wanted("passes", "two", Outcome::Passed, 3),
            ],
            "{name}"
        );
        assert!(
            of(&report, OUTCOMES)
                .iter()
                .filter(|case| case.titles.len() == 1)
                .all(|case| case.reason.is_none() && !case.flaky && case.identity.is_none()),
            "{name}"
        );
    }
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: a test
/// its author declared skipped or fixme, by its title or at run time, reads ignored with the text of
/// the annotation: its kind, and what the author wrote beside it.
#[test]
fn a_declared_skip_reads_ignored_with_the_annotations_kind_and_text() {
    for name in ["outcomes-merged", "outcomes-split"] {
        let report = read(name);
        for project in ["one", "two"] {
            let wanted = [
                ("skipped by its title", "skip", None),
                (
                    "skipped at run time with a reason",
                    "skip",
                    Some("needs the second server"),
                ),
                ("fixme by its title", "fixme", None),
                (
                    "fixme at run time with a reason",
                    "fixme",
                    Some("waits for the next release"),
                ),
            ];
            let declared = group(&report, "declared", project);
            assert_eq!(
                came_to(&declared),
                wanted.map(|(title, _, _)| (title, Outcome::Ignored)),
                "{name} {project}"
            );
            for (case, (title, kind, written)) in declared.iter().zip(wanted) {
                assert!(
                    text_of(case).contains(kind),
                    "{name} {project} {title}: {:?}",
                    case.reason
                );
                if let Some(written) = written {
                    assert!(
                        text_of(case).contains(written),
                        "{name} {project} {title}: {:?}",
                        case.reason
                    );
                }
                assert!(!case.flaky, "{name} {project} {title}");
            }
        }
    }
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: a test
/// the runner did not run, which the report holds as `skipped` while a pass was expected (the tests
/// after a failure in a serial group) or with no result at all (the tests after the run stopped),
/// reads not run and says that the runner did not run it; it is never a declared skip.
#[test]
fn a_test_the_runner_did_not_run_reads_not_run_and_says_so() {
    for name in ["outcomes-merged", "outcomes-split"] {
        let report = read(name);
        for project in ["one", "two"] {
            let serial = group(&report, "serial", project);
            assert_eq!(
                came_to(&serial),
                [
                    ("fails first", Outcome::Failed),
                    ("is not run after the failure", Outcome::NotRun)
                ],
                "{name} {project}"
            );
            assert!(
                text_of(serial[1]).contains("did not run")
                    && text_of(serial[1]).contains("skipped before it ran"),
                "{name} {project}: {:?}",
                serial[1].reason
            );
        }
    }
    let report = read("stopped");
    let never_started = stopped(&report, "has not started when the run stops");
    assert_eq!(
        came_to(&never_started),
        [("has not started when the run stops", Outcome::NotRun)]
    );
    assert!(
        text_of(never_started[0]).contains("did not run")
            && text_of(never_started[0]).contains("no attempt"),
        "{:?}",
        never_started[0].reason
    );
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: a test
/// whose attempt was interrupted, as the run stopped at its failure limit while the test ran, reads not
/// run and says that it was interrupted; the test that failed keeps its own outcome.
#[test]
fn an_interrupted_test_reads_not_run_and_says_it_was_interrupted() {
    let report = read("stopped");
    let running = stopped(&report, "is still running when the run stops");
    assert_eq!(
        came_to(&running),
        [("is still running when the run stops", Outcome::NotRun)]
    );
    assert!(
        text_of(running[0]).contains("interrupted"),
        "{:?}",
        running[0].reason
    );
    let failed = stopped(&report, "fails after a moment");
    assert_eq!(
        came_to(&failed),
        [("fails after a moment", Outcome::Failed)]
    );
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: a test
/// declared to fail that failed reads passed, and one declared to fail that passed reads failed and
/// says that its author declared that it fails.
#[test]
fn an_expected_failure_reads_passed_and_an_unexpected_pass_reads_failed() {
    for name in ["outcomes-merged", "outcomes-split"] {
        let report = read(name);
        for project in ["one", "two"] {
            let declared = group(&report, "declared to fail", project);
            assert_eq!(
                came_to(&declared),
                [
                    ("fails as it says", Outcome::Passed),
                    ("passes though it says it fails", Outcome::Failed)
                ],
                "{name} {project}"
            );
            assert!(
                declared[0].reason.is_none() && !declared[0].flaky,
                "{name} {project}: {:?}",
                declared[0].reason
            );
            assert!(
                text_of(declared[1]).contains("declared"),
                "{name} {project}: {:?}",
                declared[1].reason
            );
        }
    }
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: a test
/// that passed on a retry reads passed with the flag set and a reason that names each failed attempt;
/// no other case carries the flag.
#[test]
fn a_test_that_passed_on_a_retry_reads_passed_flaky_and_names_its_failed_attempts() {
    for name in ["outcomes-merged", "outcomes-split"] {
        let report = read(name);
        for project in ["one", "two"] {
            let retries = group(&report, "retries", project);
            assert_eq!(
                came_to(&retries).into_iter().take(2).collect::<Vec<_>>(),
                [
                    ("passes on the second attempt", Outcome::Passed),
                    ("passes on the third attempt", Outcome::Passed)
                ],
                "{name} {project}"
            );
            assert!(retries[0].flaky && retries[1].flaky, "{name} {project}");
            assert!(
                text_of(retries[0]).contains("1 (failed)"),
                "{name} {project}: {:?}",
                retries[0].reason
            );
            assert!(
                text_of(retries[1]).contains("1 (failed)")
                    && text_of(retries[1]).contains("2 (failed)"),
                "{name} {project}: {:?}",
                retries[1].reason
            );
        }
        let flaky = report.cases.iter().filter(|case| case.flaky).count();
        assert_eq!(flaky, 4, "{name}: two tests in each of two projects");
    }
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: a test
/// with a failed attempt and then a skip its author declared, and no pass, which Playwright 1.63.0
/// reports as `flaky`, reads failed with no flag, since it never passed.
#[test]
fn a_failed_attempt_and_a_declared_skip_with_no_pass_reads_failed_and_not_flaky() {
    for name in ["outcomes-merged", "outcomes-split"] {
        let report = read(name);
        for project in ["one", "two"] {
            let retries = group(&report, "retries", project);
            assert_eq!(
                came_to(&retries).last().copied(),
                Some((
                    "fails once and then declares itself skipped",
                    Outcome::Failed
                )),
                "{name} {project}"
            );
            let last = retries[2];
            assert!(!last.flaky, "{name} {project}");
            assert!(
                text_of(last).contains("no pass"),
                "{name} {project}: {:?}",
                last.reason
            );
        }
    }
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: two
/// projects of one spec are one spec of two tests when the working folder of the run is the report's
/// root folder, and two specs of one test each when it is another folder; the reader reads every test
/// of every spec, so both reports hold the same cases.
#[test]
fn two_projects_of_one_spec_read_the_same_whether_the_report_merges_them_or_not() {
    let tests_in_each_spec = |name: &str| -> Vec<usize> {
        let value = stored(name, Path::new("/capture"));
        let mut counts = Vec::new();
        let mut pending: Vec<&Value> = value["suites"].as_array().expect("suites").iter().collect();
        while let Some(suite) = pending.pop() {
            for spec in suite["specs"].as_array().into_iter().flatten() {
                counts.push(spec["tests"].as_array().expect("tests").len());
            }
            pending.extend(suite["suites"].as_array().into_iter().flatten());
        }
        counts
    };
    let merged = tests_in_each_spec("outcomes-merged");
    let split = tests_in_each_spec("outcomes-split");
    assert!(
        !merged.is_empty() && merged.iter().all(|count| *count == 2),
        "{merged:?}"
    );
    assert!(
        !split.is_empty() && split.iter().all(|count| *count == 1),
        "{split:?}"
    );
    let keys = |name: &str| -> Vec<String> {
        let mut keys: Vec<String> = read(name)
            .cases
            .iter()
            .map(|case| {
                format!(
                    "{}:{} {} | {:?} | {:?} | {}",
                    case.file,
                    case.line,
                    case.titles.join(" > "),
                    case.project,
                    case.outcome,
                    case.flaky
                )
            })
            .collect();
        keys.sort();
        keys
    };
    let (merged, split) = (keys("outcomes-merged"), keys("outcomes-split"));
    assert_eq!(merged.len(), 28, "fourteen tests in each of two projects");
    assert_eq!(merged, split);
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: a spec's
/// `file` is relative to the report's `config.rootDir`, which the report names; the reader joins the two
/// and gives the path from the root the report is read in.
#[test]
fn a_spec_file_is_joined_to_the_reports_root_dir_and_made_relative_to_the_root() {
    let directory = tempfile::tempdir().expect("a root");
    let base = std::fs::canonicalize(directory.path()).expect("its canonical path");
    let value = stored("outcomes-merged", &base);
    let whole = playwright::parse(&value, &base).expect("readable");
    let files: Vec<&str> = whole.cases.iter().map(|case| case.file.as_str()).collect();
    assert!(
        !files.is_empty() && files.iter().all(|file| *file == OUTCOMES),
        "{files:?}"
    );
    // Read from a root one folder below, the same report names the same files from there.
    let below = playwright::parse(&value, &base.join("outcomes")).expect("readable");
    let files: Vec<&str> = below.cases.iter().map(|case| case.file.as_str()).collect();
    assert!(
        !files.is_empty() && files.iter().all(|file| *file == "e2e/outcomes.spec.ts"),
        "{files:?}"
    );
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: a
/// top-level error of the report is an error of the step, with the first line of its message and no
/// colour codes; a report that holds an error and no test is read, and its step has failed.
#[test]
fn a_top_level_error_is_an_error_of_the_report_with_its_first_line_and_no_colour_codes() {
    let broken = read("broken");
    assert!(broken.cases.is_empty());
    assert_eq!(broken.errors, ["Error: this file fails when it loads"]);
    let stopped = read("stopped");
    assert_eq!(
        stopped.errors,
        ["Testing stopped early after 1 maximum allowed failures."]
    );
    assert_eq!(stopped.cases.len(), 3);
    // Playwright writes a message of several lines, with the code frame after the first: only the
    // first line with text is the error.
    let directory = tempfile::tempdir().expect("a root");
    let root = std::fs::canonicalize(directory.path()).expect("its canonical path");
    let mut several = stored("broken", &root);
    several["errors"][0]["message"] =
        json!("\n  Error: first line\n\n  at a.spec.ts:3\n> 3 | throw");
    let report = playwright::parse(&several, &root).expect("readable");
    assert_eq!(report.errors, ["Error: first line"]);
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: a report
/// whose `suites` is empty and that holds no error never passes: it is refused with the words that
/// the aggregation reads as a report that holds no test.
#[test]
fn a_report_with_an_empty_suites_list_never_passes() {
    let directory = tempfile::tempdir().expect("a root");
    let root = std::fs::canonicalize(directory.path()).expect("its canonical path");
    let result = playwright::parse(&stored("empty", &root), &root);
    assert_eq!(
        result.map(|_| ()),
        Err(kr_conformance::js::HOLDS_NO_TEST.to_owned())
    );
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: a report
/// that is missing, is not JSON, has the wrong shape, or holds a test status that Playwright does not
/// write is refused with what is wrong, so that its step fails whatever its exit status.
#[test]
fn a_report_that_is_missing_not_json_or_of_the_wrong_shape_is_refused() {
    let directory = tempfile::tempdir().expect("a root");
    let root = std::fs::canonicalize(directory.path()).expect("its canonical path");
    let refused = |result: Result<Report, String>, words: &str| {
        assert!(
            result.as_ref().is_err_and(|why| why.contains(words)),
            "{words}: {result:?}"
        );
    };
    refused(
        playwright::read(&root.join("none.json"), &root),
        "could not be read",
    );
    std::fs::write(root.join("text.json"), "no JSON here").expect("a file");
    refused(
        playwright::read(&root.join("text.json"), &root),
        "is not JSON",
    );
    refused(playwright::parse(&json!({}), &root), "suites");
    refused(
        playwright::parse(
            &json!({"config": {"rootDir": "/x"}, "suites": 3, "errors": []}),
            &root,
        ),
        "suites",
    );
    refused(
        playwright::parse(&json!({"suites": [], "errors": []}), &root),
        "rootDir",
    );
    let mut odd = stored("outcomes-merged", &root);
    odd["suites"][0]["specs"][0]["tests"][0]["status"] = json!("weird");
    refused(playwright::parse(&odd, &root), "weird");
    let mut odd = stored("outcomes-merged", &root);
    odd["suites"][0]["specs"][0]["tests"][0]["expectedStatus"] = json!(3);
    refused(playwright::parse(&odd, &root), "expectedStatus");
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: a step
/// with the `playwright` reading is run, and what it wrote to its output is read as Playwright's
/// report: the cases of a report that ran, an error of a run that stopped (the step has failed and the
/// cases still count), and a report that holds no test (no cases, and the step has failed).
#[cfg(unix)]
#[test]
fn a_playwright_step_that_ran_is_read_from_the_file_it_wrote() {
    use kr_conformance::js;
    use kr_conformance::plan::{Reading, Step};
    let run = |name: &str| {
        let root = tempfile::tempdir().expect("a root");
        let canonical = std::fs::canonicalize(root.path()).expect("its path");
        let evidence = tempfile::tempdir().expect("an evidence directory");
        let output = evidence.path().join("report.json");
        let source = canonical.join("source.json");
        std::fs::write(&source, stored(name, &canonical).to_string()).expect("a report to copy");
        let step = Step {
            id: "e2e".to_owned(),
            group: "typescript".to_owned(),
            what: "the end-to-end tests".to_owned(),
            command: vec![
                "cp".to_owned(),
                source.to_string_lossy().into_owned(),
                output.to_string_lossy().into_owned(),
            ],
            needs: Vec::new(),
            reading: Reading::Playwright {
                directory: ".".to_owned(),
                covers: vec!["**".to_owned()],
            },
            filter: None,
            skips: Vec::new(),
            directory: String::new(),
            env: Vec::new(),
            output: Some(output.to_string_lossy().into_owned()),
            setup: false,
            after: Vec::new(),
            timeout: None,
            budget: None,
            weight: None,
            placeholder_env: Vec::new(),
            placeholder_words: Vec::new(),
        };
        let lister = PathBuf::from("/nonexistent/lister");
        let place = kr_conformance::run::Place {
            root: &canonical,
            directory: &canonical,
            evidence: evidence.path(),
            environment: &[],
            lister: &lister,
            deadline: None,
        };
        kr_conformance::run::execute(&step, 1, &place, &[])
    };
    let outcomes = run("outcomes-merged");
    assert_eq!((outcomes.exit, outcomes.error.as_ref()), (Some(0), None));
    assert!(
        outcomes.js.is_some(),
        "the step's output was read as a report: {:?}",
        outcomes.error
    );
    let report = outcomes.js.expect("the step's report");
    assert_eq!(of(&report, OUTCOMES).len(), 28, "the cases of the run");
    let stopped = run("stopped");
    assert!(
        stopped
            .error
            .as_deref()
            .is_some_and(|error| error.contains("the report holds errors")
                && error.contains("Testing stopped early")),
        "{:?}",
        stopped.error
    );
    assert_eq!(stopped.js.expect("the cases still count").cases.len(), 3);
    let empty = run("empty");
    assert!(
        empty
            .error
            .as_deref()
            .is_some_and(|error| error.contains(js::HOLDS_NO_TEST)),
        "{:?}",
        empty.error
    );
    assert!(empty.js.is_none());
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: a
/// top-level error with no message is still an error of the report, so that the step has failed. The
/// report holds tests, so that nothing but the error's own entry can show it.
#[test]
fn a_top_level_error_with_no_message_is_still_an_error_of_the_report() {
    let report = parsed("limited", |report| {
        report["errors"] = json!([{"stack": "at a place"}]);
    })
    .expect("a report that holds tests and an error");
    assert!(!report.cases.is_empty());
    assert_eq!(report.errors.len(), 1, "{:?}", report.errors);
    assert!(
        report.errors[0].contains("error with no message"),
        "{:?}",
        report.errors
    );
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: a
/// project whose name is empty, which a configuration with no project gives every test, is no
/// project, so a record names none and its command selects none.
#[test]
fn an_empty_project_name_is_no_project() {
    for name in ["stopped", "timedout", "limited"] {
        let report = read(name);
        assert!(!report.cases.is_empty(), "{name}");
        assert!(
            report.cases.iter().all(|case| case.project.is_none()),
            "{name}"
        );
    }
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: a test
/// that expects to be skipped and has no attempt at all was not run, and is not a declared skip.
#[test]
fn a_declared_skip_with_no_attempt_reads_not_run() {
    let declared = |test: &Value| {
        test["status"] == "skipped"
            && test["expectedStatus"] == "skipped"
            && test["results"]
                .as_array()
                .is_some_and(|attempts| !attempts.is_empty())
    };
    let result = edited("outcomes-merged", declared, |test| {
        test["results"] = json!([]);
    });
    assert!(result.is_ok(), "{result:?}");
    let report = result.expect("a report");
    let count = |wanted: Outcome| {
        report
            .cases
            .iter()
            .filter(|case| case.outcome == wanted)
            .count()
    };
    assert_eq!(count(Outcome::NotRun), 3, "two not run and the one edited");
    assert_eq!(
        count(Outcome::Ignored),
        7,
        "eight declared skips and one edited"
    );
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: the
/// reason of a test that passed on a retry names the number of the attempt that passed.
#[test]
fn a_test_that_passed_on_a_retry_names_the_attempt_that_passed() {
    let report = read("outcomes-merged");
    let retries = group(&report, "retries", "one");
    assert!(
        text_of(retries[0]).contains("attempt 2"),
        "{:?}",
        retries[0].reason
    );
    assert!(
        text_of(retries[1]).contains("attempt 3"),
        "{:?}",
        retries[1].reason
    );
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: an
/// attempt that ran past its time is a failed attempt: a test that did so in every attempt reads
/// failed, and one that did so and then passed reads passed with the flag and names the attempt.
#[test]
fn an_attempt_that_timed_out_is_a_failed_attempt_of_its_test() {
    let report = read("timedout");
    assert!(report.errors.is_empty());
    let cases: Vec<&Case> = report.cases.iter().collect();
    assert_eq!(
        came_to(&cases),
        [
            ("runs past its time in every attempt", Outcome::Failed),
            ("runs past its time once and then passes", Outcome::Passed)
        ]
    );
    assert!(!cases[0].flaky && cases[1].flaky);
    assert!(
        text_of(cases[1]).contains("1 (timedOut)"),
        "{:?}",
        cases[1].reason
    );
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: a run
/// that stops at the failure limit that its command line sets reads the failed test as failed, the
/// tests that never ran as not run with that said, and the stop as an error of the report.
#[test]
fn a_run_stopped_by_its_failure_limit_reads_its_unrun_tests_not_run() {
    let report = read("limited");
    let cases: Vec<&Case> = report.cases.iter().collect();
    assert_eq!(
        came_to(&cases),
        [
            ("fails first", Outcome::Failed),
            ("would pass after the failure", Outcome::NotRun),
            ("is in the file after the failure", Outcome::NotRun)
        ]
    );
    assert!(
        text_of(cases[1]).contains("did not run") && text_of(cases[2]).contains("did not run"),
        "{:?} {:?}",
        cases[1].reason,
        cases[2].reason
    );
    assert_eq!(report.errors.len(), 1);
    assert!(
        report.errors[0].contains("stopped early"),
        "{:?}",
        report.errors
    );
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: the
/// reason of a test declared to fail that came to its failure on a retry does not call the attempts
/// before it failed ones, since it expected the failure and they passed.
#[test]
fn a_test_declared_to_fail_that_failed_on_a_retry_does_not_call_its_passes_failures() {
    let result = edited("outcomes-merged", passed_on_a_retry, |test| {
        test["expectedStatus"] = json!("failed");
        test["results"] = json!([
            {"retry": 0, "status": "passed"},
            {"retry": 1, "status": "failed"}
        ]);
    });
    assert!(result.is_ok(), "{result:?}");
    let report = result.expect("a report");
    let edited_case = report
        .cases
        .iter()
        .find(|case| text_of(case).contains("1 (passed)"))
        .expect("the edited test names its first attempt");
    assert!(edited_case.flaky);
    assert!(
        !text_of(edited_case).contains("failed attempts"),
        "{:?}",
        edited_case.reason
    );
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: a test
/// whose `results` is missing or is not a list, or whose attempt is not an object with a retry number
/// and a status, is refused.
#[test]
fn a_test_without_results_or_with_results_of_the_wrong_type_is_refused() {
    let damage: [(Change, &str); 4] = [
        (
            |test| {
                test.as_object_mut().expect("a test").remove("results");
            },
            "results",
        ),
        (|test| test["results"] = json!("none"), "results"),
        (|test| test["results"] = json!([3]), "attempt"),
        (
            |test| test["results"][0]["retry"] = json!("first"),
            "attempt",
        ),
    ];
    for (change, words) in damage {
        let why = edited("outcomes-merged", passed_at_once, change)
            .expect_err("a test without usable results is refused");
        assert!(why.contains(words), "{words}: {why}");
    }
}
