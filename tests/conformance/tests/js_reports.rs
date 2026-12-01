//! The JavaScript result contract, read from the reports the tools wrote: what each Vitest report
//! says of a test, a file and the run, and what the reader hands the aggregation.

use std::path::{Path, PathBuf};

use kr_conformance::js::{self, Case, Outcome, Report};
use kr_conformance::vitest;
use serde_json::{Value, json};

/// The versions whose reports the folder holds, as their directories name them.
const VERSIONS: [&str; 2] = ["5.0.1", "4.1.11"];

fn folder(version: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/js-reports")
        .join(format!("vitest-{version}"))
}

/// The stored report of `version` with the root its file names carry replaced by `root`.
fn stored(version: &str, root: &Path) -> Value {
    let text = std::fs::read_to_string(folder(version).join("report.json")).expect("the report");
    serde_json::from_str(&text.replace("${ROOT}", &root.to_string_lossy().replace('\\', "/")))
        .expect("JSON")
}

/// The stored report of `version`, read as the plan's step reads it, in a copy's root.
fn read(version: &str) -> Report {
    let root = tempfile::tempdir().expect("a root");
    let root = std::fs::canonicalize(root.path()).expect("its canonical path");
    vitest::parse(&stored(version, &root), &root).expect("the stored report is readable")
}

fn of<'r>(report: &'r Report, file: &str) -> Vec<&'r Case> {
    report
        .cases
        .iter()
        .filter(|case| case.file == file)
        .collect()
}

fn outcomes(cases: &[&Case]) -> Vec<(String, Outcome)> {
    cases
        .iter()
        .map(|case| (case.titles.join(" > "), case.outcome))
        .collect()
}

fn text_of(case: &Case) -> &str {
    case.reason.as_deref().unwrap_or_default()
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: a
/// captured report names the tool, its version and the command that wrote it, the version is the
/// one of the folder it is in, the report holds the fields the reader reads, and it keeps no path of
/// the machine that captured it.
#[test]
fn each_captured_report_names_its_tool_version_and_command_and_keeps_no_path() {
    for version in VERSIONS {
        let provenance =
            std::fs::read_to_string(folder(version).join("PROVENANCE")).expect("a provenance");
        let field = |name: &str| {
            provenance
                .lines()
                .find_map(|line| line.strip_prefix(&format!("{name}: ")))
                .unwrap_or_else(|| panic!("{version}: no `{name}` in the provenance"))
        };
        assert_eq!(field("tool"), "vitest");
        assert_eq!(field("version"), version);
        assert!(
            field("command").contains("--includeTaskLocation"),
            "{version}"
        );
        assert!(!field("date").is_empty());
        let text = std::fs::read_to_string(folder(version).join("report.json")).expect("a report");
        let value: Value = serde_json::from_str(&text).expect("JSON");
        let files = value["testResults"].as_array().expect("test results");
        assert!(!files.is_empty(), "{version}");
        for file in files {
            assert!(
                file["name"]
                    .as_str()
                    .is_some_and(|name| name.starts_with("${ROOT}/")),
                "{version}: {file}"
            );
            assert!(file["status"].is_string(), "{version}");
            for test in file["assertionResults"].as_array().expect("results") {
                assert!(test["location"]["line"].is_u64(), "{version}: {test}");
                assert!(test["ancestorTitles"].is_array(), "{version}: {test}");
                assert!(test["status"].is_string(), "{version}: {test}");
            }
        }
        assert!(
            !text.contains("/Users/") && !text.contains("/Volumes/"),
            "{version}: a path of the capture machine"
        );
    }
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: a test
/// its author declared skipped or a to-do, in a file that did not fail, is ignored with the word the
/// report gives; the tests that ran keep their outcomes.
#[test]
fn a_declared_skip_and_a_todo_in_a_file_that_did_not_fail_are_ignored() {
    for version in VERSIONS {
        let report = read(version);
        let cases = of(&report, "skips.test.ts");
        assert_eq!(
            outcomes(&cases),
            [
                ("surface > draws".to_owned(), Outcome::Passed),
                ("surface > is declared skipped".to_owned(), Outcome::Ignored),
                ("surface > is declared todo".to_owned(), Outcome::Ignored),
            ],
            "{version}"
        );
        assert!(
            text_of(cases[1]).contains("skipped"),
            "{version}: {:?}",
            cases[1]
        );
        assert!(
            text_of(cases[2]).contains("todo"),
            "{version}: {:?}",
            cases[2]
        );
        assert!(
            cases
                .iter()
                .all(|case| !case.flaky && case.project.is_none())
        );
        assert!(
            cases.iter().all(|case| case.identity.is_none()),
            "{version}"
        );
    }
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: a test
/// that passed on a retry is held by both versions as `passed` with the failure message of the
/// attempt that failed, and no field of the report counts the retries, so the reader reads it passed
/// with no flag: this reader does not read the sign of a retried pass.
#[test]
fn a_test_that_passed_on_a_retry_reads_passed_with_no_flag_in_both_versions() {
    for version in VERSIONS {
        let root = tempfile::tempdir().expect("a root");
        let root = std::fs::canonicalize(root.path()).expect("its canonical path");
        let value = stored(version, &root);
        let held = value["testResults"]
            .as_array()
            .expect("files")
            .iter()
            .find(|file| {
                file["name"]
                    .as_str()
                    .is_some_and(|name| name.ends_with("/retry.test.ts"))
            })
            .expect("the retry file");
        let test = &held["assertionResults"][0];
        assert_eq!(test["status"], "passed", "{version}");
        assert!(
            test["failureMessages"]
                .as_array()
                .is_some_and(|messages| !messages.is_empty()),
            "{version}: the report keeps the failed attempt's message"
        );
        let report = vitest::parse(&value, &root).expect("readable");
        let cases = of(&report, "retry.test.ts");
        assert_eq!(
            outcomes(&cases),
            [(
                "relay > passes on its second attempt".to_owned(),
                Outcome::Passed
            )],
            "{version}"
        );
        assert!(!cases[0].flaky && cases[0].reason.is_none(), "{version}");
        assert!(
            report.errors.iter().all(|error| !error.contains("retry")),
            "{version}: {:?}",
            report.errors
        );
    }
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: a file
/// whose every test is declared skipped passes as a file, and its tests read ignored with the
/// status in the reason; the file adds no error.
#[test]
fn a_file_whose_every_test_is_skipped_reads_ignored_and_adds_no_error() {
    for version in VERSIONS {
        let report = read(version);
        let cases = of(&report, "all-skipped.test.ts");
        assert_eq!(
            outcomes(&cases),
            [
                ("retired > first".to_owned(), Outcome::Ignored),
                ("retired > second".to_owned(), Outcome::Ignored),
            ],
            "{version}"
        );
        assert!(
            cases.iter().all(|case| text_of(case).contains("skipped")),
            "{version}"
        );
        assert!(
            report
                .errors
                .iter()
                .all(|error| !error.contains("all-skipped")),
            "{version}: {:?}",
            report.errors
        );
    }
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: a
/// test whose suite's `beforeAll` threw is read from the report as it is, `skipped` in a file that
/// failed, and reads not run, not ignored; the report holds the file's failure as an error, since
/// no test of it failed.
#[test]
fn a_test_its_suites_before_all_stopped_is_not_run_and_the_file_is_an_error() {
    for version in VERSIONS {
        let report = read(version);
        let cases = of(&report, "before-all.test.ts");
        assert_eq!(
            outcomes(&cases),
            [
                ("set-up > is stopped first".to_owned(), Outcome::NotRun),
                ("set-up > is stopped second".to_owned(), Outcome::NotRun),
            ],
            "{version}"
        );
        assert!(
            cases
                .iter()
                .all(|case| text_of(case).contains("does not show")),
            "{version}: {cases:?}"
        );
        assert!(
            report
                .errors
                .iter()
                .any(|error| error.contains("before-all.test.ts")),
            "{version}: {:?}",
            report.errors
        );
    }
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: a file
/// whose `afterAll` threw, with every test passed, is an error of the report, and its tests keep
/// what they came to; a file that could not be collected has no test and is an error that holds
/// the tool's message.
#[test]
fn a_file_that_failed_with_no_failed_test_is_an_error_and_keeps_its_passed_tests() {
    for version in VERSIONS {
        let report = read(version);
        assert_eq!(
            outcomes(&of(&report, "after-all.test.ts")),
            [(
                "tear-down > passes before the tear-down".to_owned(),
                Outcome::Passed
            )],
            "{version}"
        );
        assert!(of(&report, "collect.test.ts").is_empty(), "{version}");
        let errors = &report.errors;
        assert!(
            errors.iter().any(|e| e.contains("after-all.test.ts")),
            "{version}: {errors:?}"
        );
        assert!(
            errors.iter().any(
                |e| e.contains("collect.test.ts") && e.contains("the file cannot be collected")
            ),
            "{version}: {errors:?}"
        );
        // Three files failed with no failed test: no other file is an error.
        assert_eq!(errors.len(), 3, "{version}: {errors:?}");
    }
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: a
/// declared skip in a file that also holds a failed test reads not run with the reason that the
/// report cannot tell a declared skip from a stopped test, and the file is not an error of its own:
/// its failed test is the failure.
#[test]
fn a_skipped_test_beside_an_ordinary_failure_is_not_run_and_the_file_is_no_error() {
    for version in VERSIONS {
        let report = read(version);
        let cases = of(&report, "mixed.test.ts");
        assert_eq!(
            outcomes(&cases),
            [
                ("mixed > fails ordinarily".to_owned(), Outcome::Failed),
                (
                    "mixed > is declared skipped beside a failure".to_owned(),
                    Outcome::NotRun
                ),
                (
                    "mixed > passes beside a failure".to_owned(),
                    Outcome::Passed
                ),
            ],
            "{version}"
        );
        assert!(
            text_of(cases[1]).contains("does not show"),
            "{version}: {:?}",
            cases[1]
        );
        assert!(
            report
                .errors
                .iter()
                .all(|error| !error.contains("mixed.test.ts")),
            "{version}: {:?}",
            report.errors
        );
    }
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: the
/// rows of a table declared by one call are read in the report's order at one line, each with its
/// own outcome.
#[test]
fn the_rows_of_one_table_are_read_in_order_at_one_line_with_their_own_outcomes() {
    for version in VERSIONS {
        let report = read(version);
        let cases = of(&report, "rows.test.ts");
        let lines: Vec<usize> = cases.iter().map(|case| case.line).collect();
        assert_eq!(lines, [4, 4, 7, 7], "{version}");
        let results: Vec<Outcome> = cases.iter().map(|case| case.outcome).collect();
        assert_eq!(
            results,
            [
                Outcome::Passed,
                Outcome::Passed,
                Outcome::Passed,
                Outcome::Failed
            ],
            "{version}"
        );
        assert_eq!(cases[0].titles, cases[1].titles, "{version}");
    }
}

fn one_test(file_status: &str, status: &str) -> Value {
    json!({ "testResults": [{
        "name": "/r/a.test.ts", "status": file_status, "message": "",
        "assertionResults": [{
            "ancestorTitles": ["s"], "title": "t", "status": status,
            "location": { "line": 3, "column": 3 }
        }]
    }] })
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: a test
/// the report holds as pending reads not run, in a file that passed and in one that failed.
#[test]
fn a_pending_test_is_not_run_wherever_it_is() {
    for file in ["passed", "failed"] {
        let report = vitest::parse(&one_test(file, "pending"), Path::new("/r")).expect("reads");
        assert_eq!(report.cases[0].outcome, Outcome::NotRun, "{file}");
    }
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: a file
/// or a test whose status is missing, is not text or is a word the installed reporters never write
/// is refused, naming the status, and the statuses they write are read.
#[test]
fn a_status_the_reporters_never_write_is_refused_and_the_ones_they_write_are_read() {
    let refused = |value: Value, what: &str| {
        let refusal = vitest::parse(&value, Path::new("/r")).expect_err(what);
        assert!(refusal.contains("status"), "{what}: {refusal}");
    };
    for odd in [
        json!("odd"),
        json!(""),
        json!(3),
        json!(null),
        json!("Passed"),
    ] {
        let mut file = one_test("passed", "passed");
        file["testResults"][0]["status"] = odd.clone();
        refused(file, &format!("file status {odd}"));
        let mut test = one_test("passed", "passed");
        test["testResults"][0]["assertionResults"][0]["status"] = odd.clone();
        refused(test, &format!("test status {odd}"));
    }
    let mut file = one_test("passed", "passed");
    file["testResults"][0]
        .as_object_mut()
        .expect("a file")
        .remove("status");
    refused(file, "no file status");
    let mut test = one_test("passed", "passed");
    test["testResults"][0]["assertionResults"][0]
        .as_object_mut()
        .expect("a test")
        .remove("status");
    refused(test, "no test status");
    for status in ["passed", "failed", "pending", "skipped", "todo"] {
        for file in ["passed", "failed"] {
            vitest::parse(&one_test(file, status), Path::new("/r"))
                .unwrap_or_else(|why| panic!("{file} file, {status} test: {why}"));
        }
    }
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: a
/// report that holds no test and no error is not read, and a report without locations or titles is
/// refused.
#[test]
fn an_empty_report_and_a_report_without_locations_or_titles_are_refused() {
    let empty = json!({ "testResults": [] });
    assert_eq!(
        vitest::parse(&empty, Path::new("/r")).expect_err("refused"),
        js::HOLDS_NO_TEST
    );
    let no_location = json!({ "testResults": [{
        "name": "/r/a.test.ts", "status": "passed", "assertionResults": [
            { "ancestorTitles": [], "title": "t", "status": "passed" }
        ]
    }] });
    assert!(vitest::parse(&no_location, Path::new("/r")).is_err());
    let no_title = json!({ "testResults": [{
        "name": "/r/a.test.ts", "status": "passed", "assertionResults": [
            { "status": "passed", "location": { "line": 1, "column": 1 } }
        ]
    }] });
    assert!(vitest::parse(&no_title, Path::new("/r")).is_err());
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: a step
/// whose report holds an error has failed whatever its exit status, and its readable cases stay; a
/// step whose report holds no test has failed and has no report.
#[cfg(unix)]
#[test]
fn a_step_whose_report_holds_an_error_or_no_test_has_failed() {
    use kr_conformance::plan::{Reading, Step};
    let run = |version: Option<&str>| {
        let root = tempfile::tempdir().expect("a root");
        let canonical = std::fs::canonicalize(root.path()).expect("its path");
        let evidence = tempfile::tempdir().expect("an evidence directory");
        let output = evidence.path().join("report.json");
        let source = root.path().join("source.json");
        let value = version.map_or_else(
            || json!({ "testResults": [] }),
            |version| stored(version, &canonical),
        );
        std::fs::write(&source, value.to_string()).expect("a report to copy");
        let step = Step {
            id: "web".to_owned(),
            group: "typescript".to_owned(),
            what: "the package's tests".to_owned(),
            command: vec![
                "cp".to_owned(),
                source.to_string_lossy().into_owned(),
                output.to_string_lossy().into_owned(),
            ],
            needs: Vec::new(),
            reading: Reading::Vitest {
                directory: ".".to_owned(),
                config: None,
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
    let with_errors = run(Some("5.0.1"));
    assert_eq!(with_errors.exit, Some(0));
    assert!(with_errors.error.is_some(), "{with_errors:?}");
    assert!(
        with_errors
            .js
            .as_ref()
            .is_some_and(|report| !report.cases.is_empty())
    );
    let empty = run(None);
    assert!(
        empty
            .error
            .as_deref()
            .is_some_and(|e| e.contains(js::HOLDS_NO_TEST)),
        "{empty:?}"
    );
    assert!(empty.js.is_none());
}
