//! How the result reads the reports of the steps that run a package's JavaScript tests: which cases
//! pair across steps, what a flaky run is, and what a test no step reported came to.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use kr_conformance::id::Identifier;
use kr_conformance::js::{self, Case, Report};
use kr_conformance::map::{Binding, Key, Map, Place};
use kr_conformance::plan::{Platform, Reading, Step};
use kr_conformance::plan_file::{Plan, Values};
use kr_conformance::report::{self, Document, Gathered, Options, Outcome};
use kr_conformance::run::Executed;

const PACKAGE: &str = "apps/companion";
const FILE: &str = "apps/companion/test/forms.test.ts";
const ROW: &str = "KR-REQ-29.01";

fn core_plan() -> Plan {
    let repository = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..");
    Plan::load(&repository, None).expect("core's plan file")
}

/// The step of core's plan that runs the companion's tests.
fn companion_step() -> Step {
    core_plan()
        .steps(
            Platform::Linux,
            &["typescript".to_owned()],
            &Values::evidence("/tmp/e"),
            None,
        )
        .into_iter()
        .find(|step| matches!(&step.reading, Reading::Vitest { directory, .. } if directory == PACKAGE))
        .expect("the companion's Vitest step")
}

/// A step that ran to its end and wrote `report`.
fn ran(step: Step, report: Report) -> Executed {
    Executed {
        step,
        exit: Some(0),
        seconds: 0,
        log: "conformance/logs/x.log".to_owned(),
        binaries: Vec::new(),
        built: Vec::new(),
        listed: BTreeMap::new(),
        js: Some(report),
        lane: None,
        tools: Vec::new(),
        error: None,
        blocked: None,
        observation: None,
        timed_out: false,
    }
}

fn case(line: usize, title: &str, outcome: js::Outcome) -> Case {
    Case {
        file: FILE.to_owned(),
        line,
        titles: vec![title.to_owned()],
        project: None,
        identity: None,
        outcome,
        reason: None,
        flaky: false,
    }
}

fn report_of(cases: Vec<Case>) -> Report {
    Report {
        cases,
        errors: Vec::new(),
    }
}

/// The result of a Linux run of the typescript group over a map that keys the tests of
/// `places` (a line and a title each) to the requirement, and the steps that ran.
fn assembled(places: &[(usize, &str)], executed: &[Executed]) -> Document {
    let mut map = Map::default();
    for (line, title) in places {
        map.keys
            .entry(ROW.parse::<Identifier>().expect("an identifier"))
            .or_default()
            .insert(
                Place::TypeScript {
                    package: PACKAGE.to_owned(),
                    file: FILE.to_owned(),
                    line: *line,
                    title: (*title).to_owned(),
                },
                Key {
                    binding: Binding::Title,
                    source: format!("{FILE}:{line}"),
                },
            );
    }
    let groups = vec!["typescript".to_owned()];
    let options = Options {
        root: PathBuf::from("/tmp/r"),
        evidence: PathBuf::from("/tmp/e"),
        selection: Some(groups.clone()),
        all_terminals: false,
        platform: Platform::Linux,
        plan: core_plan(),
        typescript_compiler: None,
        applications: None,
        lister: PathBuf::from("/tmp/l"),
        environment: Vec::new(),
        part: None,
        tool_release: None,
        tool_source: None,
        runner_base: PathBuf::new(),
    };
    report::assemble(
        &options,
        &groups,
        &map,
        executed,
        Gathered::default(),
        "2026-11-28T00:00:00Z".to_owned(),
    )
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: a test
/// that passed after a failed attempt is counted once in the identifier's `flaky` count whatever
/// its outcome, its record and its run carry the flag, a reason that holds the word does not count,
/// and a result with no flaky run holds no `flaky` member at all.
#[test]
fn a_flaky_run_is_counted_once_by_its_flag_and_never_by_its_words() {
    let mut flaky = case(3, "retried", js::Outcome::Passed);
    flaky.flaky = true;
    let mut worded = case(5, "says flaky", js::Outcome::Passed);
    worded.reason = Some("a flaky reason, said in words".to_owned());
    let steady = case(7, "steady", js::Outcome::Passed);
    let places = [(3, "retried"), (5, "says flaky"), (7, "steady")];
    let document = assembled(
        &places,
        &[ran(
            companion_step(),
            report_of(vec![flaky, worded, steady.clone()]),
        )],
    );
    let identifier = &document.identifiers[ROW];
    assert_eq!(identifier.counts.flaky, 1, "{identifier:?}");
    assert_eq!(document.summary.tests.flaky, 1);
    let flags: Vec<bool> = identifier.tests.iter().map(|test| test.flaky).collect();
    assert_eq!(flags, [true, false, false], "{identifier:?}");
    assert!(identifier.tests[0].runs[0].flaky, "{identifier:?}");
    assert_eq!(identifier.counts.passed, 3, "{identifier:?}");
    let json = serde_json::to_string(&document).expect("JSON");
    assert!(
        json.contains("\"flaky\":true") && json.contains("\"flaky\":1"),
        "{json}"
    );
    // The same run with no flaky case: the result holds no word of it.
    let clean = assembled(
        &[(7, "steady")],
        &[ran(companion_step(), report_of(vec![steady]))],
    );
    let json = serde_json::to_string(&clean).expect("JSON");
    assert!(!json.contains("flaky"), "{json}");
    assert_eq!(clean.identifiers[ROW].counts.flaky, 0);
    assert_eq!(clean.identifiers[ROW].counts.passed, 1);
    assert_eq!(Outcome::Passed, clean.identifiers[ROW].tests[0].outcome);
}

/// A step of the same package that ran to its end, as a second configuration of its tests.
fn second(report: Report) -> Executed {
    ran(companion_step(), report)
}

/// A step that was attempted and left nothing that could be read.
fn unreadable(why: &str) -> Executed {
    Executed {
        js: None,
        error: Some(why.to_owned()),
        ..ran(companion_step(), Report::default())
    }
}

fn rows(line: usize, title: &str, outcomes: &[js::Outcome]) -> Vec<Case> {
    outcomes
        .iter()
        .map(|outcome| case(line, title, *outcome))
        .collect()
}

fn steps_of(document: &Document) -> Vec<Vec<usize>> {
    document.identifiers[ROW]
        .tests
        .iter()
        .map(|test| test.runs.iter().map(|run| run.step).collect())
        .collect()
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: a test
/// that only the second configuration of a package reports reads from that report, and the first
/// configuration, which never held the test, adds no record.
#[test]
fn a_test_only_the_second_configuration_reports_reads_from_its_report() {
    use js::Outcome::{Failed, Passed};
    let first = ran(
        companion_step(),
        report_of(vec![case(9, "another test", Passed)]),
    );
    let both = |second_outcome| {
        assembled(
            &[(3, "only the second")],
            &[
                first.clone(),
                second(report_of(vec![case(3, "only the second", second_outcome)])),
            ],
        )
    };
    let document = both(Passed);
    let record = &document.identifiers[ROW].tests[0];
    assert_eq!(
        (record.outcome.clone(), steps_of(&document)),
        (Outcome::Passed, vec![vec![2]])
    );
    assert_eq!(document.identifiers[ROW].tests.len(), 1, "{record:?}");
    let document = both(Failed);
    assert_eq!(document.identifiers[ROW].tests[0].outcome, Outcome::Failed);
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: a
/// first configuration whose report cannot be read and a second whose report names the test: the
/// test passes, the first step is failed and the run fails.
#[test]
fn an_unreadable_first_configuration_fails_its_step_and_not_the_second_ones_test() {
    let document = assembled(
        &[(3, "t")],
        &[
            unreadable("the report is not JSON"),
            second(report_of(vec![case(3, "t", js::Outcome::Passed)])),
        ],
    );
    let record = &document.identifiers[ROW].tests[0];
    assert_eq!(record.outcome, Outcome::Passed, "{record:?}");
    assert_eq!(steps_of(&document), [vec![2]]);
    assert_eq!(document.summary.failed_steps, [1]);
    assert!(!document.passed());
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: a case
/// with one key that both configurations report once is one test with two runs, and a failure of
/// either run fails it.
#[test]
fn a_case_both_configurations_report_once_is_one_test_with_a_run_from_each() {
    use js::Outcome::{Failed, Passed};
    let document = assembled(
        &[(3, "t")],
        &[
            ran(companion_step(), report_of(vec![case(3, "t", Passed)])),
            second(report_of(vec![case(3, "t", Failed)])),
        ],
    );
    let tests = &document.identifiers[ROW].tests;
    assert_eq!(tests.len(), 1, "{tests:?}");
    assert_eq!(steps_of(&document), [vec![1, 2]]);
    assert_eq!(tests[0].outcome, Outcome::Failed);
    assert_eq!(document.identifiers[ROW].counts.failed, 1);
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: two
/// rows of one title reported in opposite order of outcome by two configurations are four tests,
/// each with the one run of its step, and the counts say what each configuration said.
#[test]
fn rows_of_one_title_that_two_configurations_report_in_opposite_order_stay_four_tests() {
    use js::Outcome::{Ignored, Passed};
    let document = assembled(
        &[(3, "row")],
        &[
            ran(
                companion_step(),
                report_of(rows(3, "row", &[Passed, Ignored])),
            ),
            second(report_of(rows(3, "row", &[Ignored, Passed]))),
        ],
    );
    let identifier = &document.identifiers[ROW];
    assert_eq!(identifier.tests.len(), 4, "{:?}", identifier.tests);
    assert!(identifier.tests.iter().all(|test| test.runs.len() == 1));
    assert_eq!(steps_of(&document), [vec![1], vec![1], vec![2], vec![2]]);
    assert_eq!(
        (identifier.counts.passed, identifier.counts.ignored),
        (2, 2)
    );
    let names: std::collections::BTreeSet<&str> = identifier
        .tests
        .iter()
        .map(|test| test.test.as_str())
        .collect();
    assert_eq!(
        names.len(),
        4,
        "each record has a name of its own: {names:?}"
    );
    assert!(
        identifier.tests.iter().all(|test| test
            .reason
            .as_deref()
            .is_some_and(|reason| reason.contains("could not be paired across steps"))),
        "{:?}",
        identifier.tests
    );
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: rows
/// of one title never pair by position: not when the two configurations report a different number
/// of them, and not when every outcome is equal; and a token that both configurations give a case
/// pairs the two.
#[test]
fn rows_of_one_title_pair_only_by_a_token_both_configurations_give() {
    use js::Outcome::Passed;
    let two = || rows(3, "row", &[Passed, Passed]);
    let uneven = assembled(
        &[(3, "row")],
        &[
            ran(companion_step(), report_of(two())),
            second(report_of(rows(3, "row", &[Passed, Passed, Passed]))),
        ],
    );
    assert_eq!(uneven.identifiers[ROW].tests.len(), 5);
    let equal = assembled(
        &[(3, "row")],
        &[
            ran(companion_step(), report_of(two())),
            second(report_of(two())),
        ],
    );
    assert_eq!(equal.identifiers[ROW].tests.len(), 4);
    assert_eq!(equal.identifiers[ROW].counts.passed, 4);
    // The second step reports its rows in the other order, and the two tokens carry two outcomes:
    // rows that paired by their place would pair `a` with `b` and read both tests failed.
    let row = |token: &str, outcome: js::Outcome| {
        let mut row = case(3, "row", outcome);
        row.identity = Some(token.to_owned());
        row
    };
    let paired = assembled(
        &[(3, "row")],
        &[
            ran(
                companion_step(),
                report_of(vec![
                    row("a", js::Outcome::Passed),
                    row("b", js::Outcome::Failed),
                ]),
            ),
            second(report_of(vec![
                row("b", js::Outcome::Failed),
                row("a", js::Outcome::Passed),
            ])),
        ],
    );
    assert_eq!(paired.identifiers[ROW].tests.len(), 2);
    assert_eq!(steps_of(&paired), [vec![1, 2], vec![1, 2]]);
    assert_eq!(
        outcomes_and_flags(&paired),
        [(Outcome::Passed, false), (Outcome::Failed, false)]
    );
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: two
/// titles at one line are two keys and pair as any two cases do, and two source keys for one test
/// are one test.
#[test]
fn two_titles_at_one_line_pair_normally_and_two_keys_for_one_test_make_one_record() {
    use js::Outcome::Passed;
    let both = || {
        let mut cases = rows(3, "first", &[Passed]);
        cases.extend(rows(3, "second", &[Passed]));
        report_of(cases)
    };
    let document = assembled(
        &[(3, "first"), (3, "second")],
        &[ran(companion_step(), both()), second(both())],
    );
    assert_eq!(steps_of(&document), [vec![1, 2], vec![1, 2]]);
    let rowed = assembled(
        &[(3, "row")],
        &[ran(
            companion_step(),
            report_of(rows(3, "row", &[Passed, Passed])),
        )],
    );
    assert_eq!(
        rowed.identifiers[ROW].tests.len(),
        2,
        "one step: the rows keep their names"
    );
    assert!(
        rowed.identifiers[ROW].tests[0]
            .test
            .ends_with("(row 1 of the 2 with this title)"),
        "{:?}",
        rowed.identifiers[ROW].tests
    );
}

/// The step of the companion that a command which copies `report` to its output and exits 0 made of
/// it: the step's own execution, run in a scratch root.
#[cfg(unix)]
fn executed_over(report: &serde_json::Value) -> Executed {
    let root = tempfile::tempdir().expect("a root");
    let canonical = std::fs::canonicalize(root.path()).expect("its path");
    let evidence = tempfile::tempdir().expect("an evidence directory");
    let output = evidence.path().join("report.json");
    let source = root.path().join("source.json");
    std::fs::write(&source, report.to_string()).expect("a report to copy");
    let mut step = companion_step();
    step.command = vec![
        "cp".to_owned(),
        source.to_string_lossy().into_owned(),
        output.to_string_lossy().into_owned(),
    ];
    step.output = Some(output.to_string_lossy().into_owned());
    step.directory = String::new();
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
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: a
/// report whose file or test status the reader does not know fails its step although the command
/// exited 0, and the keyed test the report holds as passed reads failed, naming the report, where
/// the same report with a status the reporters write passes.
#[cfg(unix)]
#[test]
fn a_report_with_an_unknown_status_fails_its_step_and_its_tests_though_the_command_exits_0() {
    let report = |file: &str, test: &str| {
        serde_json::json!({ "testResults": [{
            "name": FILE, "status": file, "message": "",
            "assertionResults": [{
                "ancestorTitles": [], "title": "t", "status": test,
                "location": { "line": 3, "column": 3 }
            }]
        }] })
    };
    let ran_well = executed_over(&report("passed", "passed"));
    assert_eq!(ran_well.exit, Some(0));
    assert!(ran_well.error.is_none(), "{ran_well:?}");
    let well = assembled(&[(3, "t")], &[ran_well]);
    assert_eq!(well.identifiers[ROW].tests[0].outcome, Outcome::Passed);
    for (file, test) in [("passed", "odd"), ("odd", "passed")] {
        let odd = executed_over(&report(file, test));
        assert_eq!(odd.exit, Some(0), "{file} {test}");
        assert!(
            odd.error
                .as_deref()
                .is_some_and(|why| why.contains("status")),
            "{file} {test}: {odd:?}"
        );
        assert!(odd.js.is_none(), "{file} {test}");
        let document = assembled(&[(3, "t")], &[odd]);
        let identifier = &document.identifiers[ROW];
        assert_eq!(
            identifier.tests[0].outcome,
            Outcome::Failed,
            "{file} {test}"
        );
        assert_eq!(identifier.counts.failed, 1, "{file} {test}");
        assert_eq!(document.summary.failed_steps, [1], "{file} {test}");
    }
}

/// The outcome and the flag of each test of the identifier, in its order.
fn outcomes_and_flags(document: &Document) -> Vec<(Outcome, bool)> {
    document.identifiers[ROW]
        .tests
        .iter()
        .map(|test| (test.outcome.clone(), test.flaky))
        .collect()
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: two
/// tests of one file that hold equal titles at two lines are two tests, reported or not: neither
/// takes the other's outcome, flag or place in the counts.
#[test]
fn equal_titles_at_two_lines_are_two_records_with_their_own_outcomes_and_flags() {
    use js::Outcome::{Failed, Passed};
    let mut first = case(3, "same", Passed);
    first.flaky = true;
    let second = case(9, "same", Failed);
    let places = [(3, "same"), (9, "same")];
    let document = assembled(
        &places,
        &[ran(companion_step(), report_of(vec![first, second]))],
    );
    let identifier = &document.identifiers[ROW];
    assert_eq!(
        outcomes_and_flags(&document),
        [(Outcome::Passed, true), (Outcome::Failed, false)],
        "{identifier:?}"
    );
    let counts = &identifier.counts;
    assert_eq!((counts.passed, counts.failed, counts.flaky), (1, 1, 1));
    assert_eq!(document.summary.tests.failed, 1);
    // Two tests that no report holds are two records too.
    let unreported = assembled(
        &places,
        &[ran(
            companion_step(),
            report_of(vec![case(5, "other", Passed)]),
        )],
    );
    assert_eq!(unreported.identifiers[ROW].tests.len(), 2);
    assert_eq!(unreported.identifiers[ROW].counts.not_run, 2);
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: a test
/// that two projects run under one title is a test for each project, and each record's name says the
/// project.
#[test]
fn one_title_run_by_two_projects_is_two_records_each_naming_its_project() {
    use js::Outcome::{Failed, Passed};
    let mut chromium = case(3, "same", Passed);
    chromium.project = Some("chromium".to_owned());
    chromium.flaky = true;
    let mut firefox = case(3, "same", Failed);
    firefox.project = Some("firefox".to_owned());
    let document = assembled(
        &[(3, "same")],
        &[ran(companion_step(), report_of(vec![chromium, firefox]))],
    );
    let identifier = &document.identifiers[ROW];
    assert_eq!(
        outcomes_and_flags(&document),
        [(Outcome::Passed, true), (Outcome::Failed, false)],
        "{identifier:?}"
    );
    assert!(identifier.tests[0].test.ends_with("(project chromium)"));
    assert!(identifier.tests[1].test.ends_with("(project firefox)"));
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: three
/// steps whose rows of one title carry the tokens `[a, b]`, `[b, c]` and `[c, a]` give three tests,
/// each with the two runs that carry its token, its own outcome and its own flag.
#[test]
fn rows_whose_tokens_overlap_across_three_steps_stay_three_tests() {
    use js::Outcome::{Failed, Passed};
    let row = |token: &str, outcome: js::Outcome, flaky: bool| {
        let mut row = case(3, "row", outcome);
        row.identity = Some(token.to_owned());
        row.flaky = flaky;
        row
    };
    let (a, b, c) = (
        || row("a", Passed, false),
        || row("b", Failed, false),
        || row("c", Passed, true),
    );
    let document = assembled(
        &[(3, "row")],
        &[
            ran(companion_step(), report_of(vec![a(), b()])),
            second(report_of(vec![b(), c()])),
            second(report_of(vec![c(), a()])),
        ],
    );
    let identifier = &document.identifiers[ROW];
    assert_eq!(steps_of(&document), [vec![1, 3], vec![1, 2], vec![2, 3]]);
    assert_eq!(
        outcomes_and_flags(&document),
        [
            (Outcome::Passed, false),
            (Outcome::Failed, false),
            (Outcome::Passed, true)
        ],
        "{identifier:?}"
    );
    let counts = &identifier.counts;
    assert_eq!((counts.passed, counts.failed, counts.flaky), (2, 1, 1));
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: only a
/// step whose `covers` match a test's file reads for it, so a report of another configuration that
/// names the same file adds no run.
#[test]
fn a_report_of_a_step_that_does_not_cover_the_file_adds_no_run() {
    use js::Outcome::{Failed, Passed};
    let covering = |covers: &[&str]| {
        let mut step = companion_step();
        step.reading = Reading::Vitest {
            directory: PACKAGE.to_owned(),
            config: None,
            covers: covers.iter().map(|cover| (*cover).to_owned()).collect(),
        };
        step
    };
    let document = assembled(
        &[(3, "t")],
        &[
            ran(
                covering(&["apps/companion/test/**"]),
                report_of(vec![case(3, "t", Passed)]),
            ),
            ran(
                covering(&["apps/companion/e2e/**"]),
                report_of(vec![case(3, "t", Failed)]),
            ),
        ],
    );
    let record = &document.identifiers[ROW].tests[0];
    assert_eq!(record.outcome, Outcome::Passed, "{record:?}");
    assert_eq!(steps_of(&document), [vec![1]]);
    // The second step reported a failed case for a file its `covers` do not match: the case is
    // keyed, so no failure is left outside, and the step's exit status is 0, so the result says the
    // two disagree, one problem for the case, and the run does not pass.
    assert_eq!(document.problems.len(), 1, "{:?}", document.problems);
    let problem = &document.problems[0];
    assert!(
        problem.contains("step 2") && problem.contains(FILE) && problem.contains("`covers`"),
        "{problem}"
    );
    assert!(!document.passed());
    // The same first step alone reports nothing outside its `covers`.
    let alone = assembled(
        &[(3, "t")],
        &[ran(
            covering(&["apps/companion/test/**"]),
            report_of(vec![case(3, "t", Passed)]),
        )],
    );
    assert!(alone.problems.is_empty(), "{:?}", alone.problems);
    assert!(alone.passed());
}

fn reasons(document: &Document) -> Vec<String> {
    document.identifiers[ROW]
        .tests
        .iter()
        .map(|test| test.reason.clone().unwrap_or_default())
        .collect()
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: a test
/// that no readable report names reads from what each covering step did: both steps unreadable is a
/// failed test that names both steps and their errors.
#[test]
fn a_test_no_readable_report_names_is_failed_by_each_unreadable_step_naming_it() {
    let document = assembled(
        &[(3, "t")],
        &[
            unreadable("the first is not JSON"),
            unreadable("the second has no file"),
        ],
    );
    let record = &document.identifiers[ROW].tests[0];
    assert_eq!(record.outcome, Outcome::Failed, "{record:?}");
    assert_eq!(steps_of(&document), [vec![1, 2]]);
    let reason = record.reason.as_deref().unwrap_or_default();
    assert!(
        reason.contains("step 1") && reason.contains("the first is not JSON"),
        "{reason}"
    );
    assert!(
        reason.contains("step 2") && reason.contains("the second has no file"),
        "{reason}"
    );
    assert_eq!(document.summary.failed_steps, [1, 2]);
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: a step
/// that never started because a set-up step failed or a budget was spent makes the test not run with
/// that step's reason, first among its reasons; an attempted step with no readable report beside it
/// makes the test failed, and a readable step that lacks the test adds only its own not-run reason.
#[test]
fn the_reasons_a_test_no_step_reported_is_not_run_or_failed_come_in_a_fixed_order() {
    let step = companion_step();
    let set_up = kr_conformance::run::not_run(&step, 4, "the set-up", "exited with status 1");
    let budget = kr_conformance::run::not_run_for_budget(&step, 2);
    let lacking = ran(
        companion_step(),
        report_of(vec![case(9, "another test", js::Outcome::Passed)]),
    );
    // A set-up step failed, and a step that lacks the test comes after: not run, the set-up first.
    let document = assembled(&[(3, "t")], &[set_up.clone(), lacking.clone()]);
    let record = &document.identifiers[ROW].tests[0];
    assert_eq!(record.outcome, Outcome::NotRun, "{record:?}");
    let reason = record.reason.as_deref().unwrap_or_default();
    let (first, then) = (
        reason.find("set-up step 4"),
        reason.find("did not hold this test"),
    );
    assert!(
        first.is_some() && then.is_some() && first < then,
        "{reason}"
    );
    assert_eq!(steps_of(&document), [vec![1, 2]]);
    // The step lacking the test comes first in the plan: its reason still comes second.
    let document = assembled(&[(3, "t")], &[lacking, set_up.clone()]);
    let reason = reasons(&document).remove(0);
    let (first, then) = (
        reason.find("set-up step 4"),
        reason.find("did not hold this test"),
    );
    assert!(first < then, "{reason}");
    // A budget spent reads the same, with the budget's reason.
    let document = assembled(&[(3, "t")], &[budget]);
    assert_eq!(document.identifiers[ROW].tests[0].outcome, Outcome::NotRun);
    assert!(
        reasons(&document)[0].contains("budget was spent by step 2"),
        "{:?}",
        reasons(&document)
    );
    // An attempted step with no readable report beside a step that never started: failed.
    let document = assembled(&[(3, "t")], &[set_up, unreadable("the file is not there")]);
    let record = &document.identifiers[ROW].tests[0];
    assert_eq!(record.outcome, Outcome::Failed, "{record:?}");
    assert_eq!(document.identifiers[ROW].verdict, report::Verdict::Failed);
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: an
/// empty report is a failed step, and the test it covers is failed with the report's own words.
#[cfg(unix)]
#[test]
fn an_empty_report_fails_its_step_and_the_tests_it_covers() {
    let root = tempfile::tempdir().expect("a root");
    let canonical = std::fs::canonicalize(root.path()).expect("its path");
    let evidence = tempfile::tempdir().expect("an evidence directory");
    let output = evidence.path().join("report.json");
    let source = root.path().join("source.json");
    std::fs::write(&source, r#"{"testResults": []}"#).expect("a report to copy");
    let mut step = companion_step();
    step.command = vec![
        "cp".to_owned(),
        source.to_string_lossy().into_owned(),
        output.to_string_lossy().into_owned(),
    ];
    step.output = Some(output.to_string_lossy().into_owned());
    step.env = Vec::new();
    step.needs = Vec::new();
    let lister = PathBuf::from("/nonexistent/lister");
    let place = kr_conformance::run::Place {
        root: &canonical,
        directory: &canonical,
        evidence: evidence.path(),
        environment: &[],
        lister: &lister,
        deadline: None,
    };
    let executed = kr_conformance::run::execute(&step, 1, &place, &[]);
    let document = assembled(&[(3, "t")], &[executed]);
    let record = &document.identifiers[ROW].tests[0];
    assert_eq!(record.outcome, Outcome::Failed, "{record:?}");
    assert!(
        record
            .reason
            .as_deref()
            .unwrap_or_default()
            .contains(js::HOLDS_NO_TEST),
        "{record:?}"
    );
    assert_eq!(document.summary.failed_steps, [1]);
}

fn fixture_report(version: &str) -> Report {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/js-reports");
    let text = std::fs::read_to_string(folder.join(format!("vitest-{version}/report.json")))
        .expect("the stored report");
    let root = Path::new("/captured");
    let value = serde_json::from_str(&text.replace("${ROOT}", "/captured")).expect("JSON");
    kr_conformance::vitest::parse(&value, root).expect("readable")
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: a keyed
/// test of a file whose `beforeAll` threw reads not run with the reason the report allows, where it
/// once read ignored, and the file's failure fails the step.
#[test]
fn a_keyed_test_its_suites_set_up_stopped_is_not_run_and_the_step_fails() {
    for version in ["5.0.1", "4.1.11"] {
        let mut report = fixture_report(version);
        report
            .cases
            .retain(|case| case.file == "before-all.test.ts");
        report
            .errors
            .retain(|error| error.contains("before-all.test.ts"));
        for case in &mut report.cases {
            case.file = FILE.to_owned();
        }
        let errors = report.errors.clone();
        let mut executed = ran(companion_step(), report);
        executed.error = Some(format!("the report holds errors: {}", errors.join("; ")));
        let document = assembled(&[(7, "is stopped first")], &[executed]);
        let identifier = &document.identifiers[ROW];
        let record = &identifier.tests[0];
        assert_eq!(record.outcome, Outcome::NotRun, "{version}: {record:?}");
        assert!(
            record
                .reason
                .as_deref()
                .unwrap_or_default()
                .contains("does not show"),
            "{record:?}"
        );
        assert_eq!(document.summary.failed_steps, [1], "{version}");
        assert!(!document.passed());
    }
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: a case
/// a reader reports as not run keeps its reason and reads not run, in its record and in its
/// identifier.
#[test]
fn a_case_a_reader_reports_not_run_keeps_its_reason_and_reads_not_run() {
    let mut stopped = case(3, "t", js::Outcome::NotRun);
    stopped.reason = Some("its worker was stopped".to_owned());
    let document = assembled(
        &[(3, "t")],
        &[ran(companion_step(), report_of(vec![stopped]))],
    );
    let record = &document.identifiers[ROW].tests[0];
    assert_eq!(record.outcome, Outcome::NotRun);
    assert_eq!(record.reason.as_deref(), Some("its worker was stopped"));
    assert_eq!(document.identifiers[ROW].verdict, report::Verdict::NotRun);
}

/// A step of the companion's package that runs with `config` and covers the package.
fn step_with_config(config: Option<&str>) -> Step {
    let mut step = companion_step();
    step.reading = Reading::Vitest {
        directory: PACKAGE.to_owned(),
        config: config.map(str::to_owned),
        covers: vec![format!("{PACKAGE}/**")],
    };
    step
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: a test
/// that passed after a failed attempt in one configuration and failed in the other reads failed,
/// keeps its flag, and is reproduced by the command of the run that failed, with that step's
/// `--config`, where it passed in the other configuration.
#[test]
fn a_flaky_pass_beside_a_failure_keeps_its_flag_and_the_failed_runs_command() {
    use js::Outcome::{Failed, Passed};
    let mut flaky = case(3, "t", Passed);
    flaky.flaky = true;
    let document = assembled(
        &[(3, "t")],
        &[
            ran(step_with_config(None), report_of(vec![flaky])),
            ran(
                step_with_config(Some("vitest.second.ts")),
                report_of(vec![case(3, "t", Failed)]),
            ),
        ],
    );
    let identifier = &document.identifiers[ROW];
    let record = &identifier.tests[0];
    assert_eq!(record.outcome, Outcome::Failed, "{record:?}");
    assert!(record.flaky, "{record:?}");
    assert_eq!(
        record.runs.iter().map(|run| run.flaky).collect::<Vec<_>>(),
        [true, false]
    );
    assert_eq!((identifier.counts.failed, identifier.counts.flaky), (1, 1));
    let command = record.command.as_deref().expect("a command");
    assert!(command.contains("--config vitest.second.ts"), "{command}");
    // The same two runs the other way round: the failed run is the first, and its command has no config.
    let mut flaky = case(3, "t", Passed);
    flaky.flaky = true;
    let reversed = assembled(
        &[(3, "t")],
        &[
            ran(
                step_with_config(None),
                report_of(vec![case(3, "t", Failed)]),
            ),
            ran(
                step_with_config(Some("vitest.second.ts")),
                report_of(vec![flaky]),
            ),
        ],
    );
    let command = reversed.identifiers[ROW].tests[0]
        .command
        .as_deref()
        .expect("a command");
    assert!(!command.contains("--config"), "{command}");
    assert!(reversed.identifiers[ROW].tests[0].flaky);
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: the
/// command that reproduces a test comes from the step that reported it, so the second
/// configuration's command holds its `--config`, and a pattern accepts the title names of both
/// Vitest versions, which join a suite's and a test's titles with ` > ` or a space.
#[test]
fn the_command_of_a_test_is_the_reporting_steps_with_its_config_and_both_name_joins() {
    let with_config = step_with_config;
    let mut nested = case(3, "t", js::Outcome::Passed);
    nested.titles = vec!["suite".to_owned(), "t (a)".to_owned()];
    let only_second = assembled(
        &[(3, "t (a)")],
        &[
            ran(
                with_config(None),
                report_of(vec![case(9, "other", js::Outcome::Passed)]),
            ),
            ran(
                with_config(Some("vitest.second.ts")),
                report_of(vec![nested.clone()]),
            ),
        ],
    );
    let command = only_second.identifiers[ROW].tests[0]
        .command
        .clone()
        .expect("a command");
    assert_eq!(
        command,
        "pnpm --dir apps/companion exec vitest run --config vitest.second.ts test/forms.test.ts -t '^suite(?: > | )t \\(a\\)$'"
    );
    let first_only = assembled(
        &[(3, "t (a)")],
        &[ran(with_config(None), report_of(vec![nested]))],
    );
    let command = first_only.identifiers[ROW].tests[0]
        .command
        .clone()
        .expect("a command");
    assert!(!command.contains("--config"), "{command}");
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: the
/// generated command selects the case it names in the Vitest that core installs: run on a project
/// with a suite whose title holds characters of a pattern, it selects that case and no other.
#[cfg(unix)]
#[test]
#[ignore = "runs core's installed Vitest on a project of its own: the host first runs `pnpm install --frozen-lockfile`"]
fn the_generated_command_selects_the_case_it_names_in_the_installed_vitest() {
    use std::process::Command;
    let repository = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..");
    let modules = repository.join("packages/protocol/node_modules");
    assert!(
        modules.join("vitest").exists(),
        "the packages are installed: {modules:?}"
    );
    let project = tempfile::tempdir().expect("a project");
    std::fs::create_dir(project.path().join("test")).expect("a folder");
    std::fs::write(
        project.path().join("package.json"),
        r#"{"private":true,"type":"module"}"#,
    )
    .expect("a manifest");
    std::fs::write(
        project.path().join("test/forms.test.ts"),
        "import { describe, expect, it } from 'vitest';\n\
         describe('suite (a)', () => {\n  it('selects [this] one', () => { expect(1).toBe(1); });\n  \
         it('and not this one', () => { expect(1).toBe(2); });\n});\n",
    )
    .expect("a source");
    std::os::unix::fs::symlink(&modules, project.path().join("node_modules")).expect("a link");
    let mut named = case(3, "selects [this] one", js::Outcome::Passed);
    named.titles = vec!["suite (a)".to_owned(), "selects [this] one".to_owned()];
    let document = assembled(
        &[(3, "selects [this] one")],
        &[ran(companion_step(), report_of(vec![named]))],
    );
    let command = document.identifiers[ROW].tests[0]
        .command
        .clone()
        .expect("a command");
    let command = command.replacen(
        "--dir apps/companion",
        &format!("--dir '{}'", project.path().display()),
        1,
    );
    let output = Command::new("sh")
        .arg("-c")
        .arg(&command)
        .output()
        .expect("pnpm runs");
    let text = String::from_utf8_lossy(&output.stdout).into_owned()
        + &String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{command}\n{text}");
    assert!(
        text.contains("1 passed") && !text.contains("failed"),
        "{command}\n{text}"
    );
}
