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
const FILE: &str = "apps/companion/src/forms.test.ts";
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
    let tokened = |token: &str| {
        let mut cases = two();
        cases[0].identity = Some(format!("{token}-a"));
        cases[1].identity = Some(format!("{token}-b"));
        cases
    };
    let paired = assembled(
        &[(3, "row")],
        &[
            ran(companion_step(), report_of(tokened("same"))),
            second(report_of(tokened("same"))),
        ],
    );
    assert_eq!(paired.identifiers[ROW].tests.len(), 2);
    assert_eq!(steps_of(&paired), [vec![1, 2], vec![1, 2]]);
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
                covering(&["apps/companion/src/**"]),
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
}
