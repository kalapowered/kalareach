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
        .find(|step| matches!(&step.reading, Reading::Vitest { directory } if directory == PACKAGE))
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
