//! How the result reads the report of a step with the `playwright` reading: its projects, the command
//! that reproduces a test, and which steps cover a test's file. The tests are in a folder that no
//! lane of core's plan names: a lane answers for its files before any step is read.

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
const FILE: &str = "apps/companion/browser/forms.spec.ts";
const ROW: &str = "KR-REQ-29.01";

fn core_plan() -> Plan {
    let repository = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..");
    Plan::load(&repository, None).expect("core's plan file")
}

/// The step of core's plan that runs the companion's unit tests, which covers the whole package.
fn vitest_step() -> Step {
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

/// A step that reads Playwright's report of the companion's end-to-end tests: its command, the
/// variable that names the report, which holds a placeholder, and one that does not.
fn playwright_step(words: &[&str], covers: &[&str]) -> Step {
    Step {
        id: "e2e".to_owned(),
        command: words.iter().map(|word| (*word).to_owned()).collect(),
        reading: Reading::Playwright {
            directory: PACKAGE.to_owned(),
            covers: covers.iter().map(|cover| (*cover).to_owned()).collect(),
        },
        env: vec![
            (
                "PLAYWRIGHT_JSON_OUTPUT_FILE".to_owned(),
                "/tmp/e/conformance/e2e.json".to_owned(),
            ),
            ("KR_E2E_BROWSERS".to_owned(), "1".to_owned()),
        ],
        placeholder_env: vec!["PLAYWRIGHT_JSON_OUTPUT_FILE".to_owned()],
        placeholder_words: Vec::new(),
        output: Some("/tmp/e/conformance/e2e.json".to_owned()),
        ..vitest_step()
    }
}

/// The companion's wrapper with the JSON reporter beside the list.
const WRAPPER: [&str; 5] = [
    "pnpm",
    "-C",
    "apps/companion",
    "e2e",
    "--reporter=list,json",
];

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

fn case(line: usize, title: &str, project: Option<&str>, outcome: js::Outcome) -> Case {
    Case {
        file: FILE.to_owned(),
        line,
        titles: vec![title.to_owned()],
        project: project.map(str::to_owned),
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

/// The result of a Linux run of the typescript group over a map that keys the test of `title` at
/// `line` to the requirement, and the steps that ran.
fn assembled(line: usize, title: &str, executed: &[Executed]) -> Document {
    let mut map = Map::default();
    map.keys
        .entry(ROW.parse::<Identifier>().expect("an identifier"))
        .or_default()
        .insert(
            Place::TypeScript {
                package: PACKAGE.to_owned(),
                file: FILE.to_owned(),
                line,
                title: title.to_owned(),
            },
            Key {
                binding: Binding::Title,
                source: format!("{FILE}:{line}"),
            },
        );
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
        "2026-11-30T00:00:00Z".to_owned(),
    )
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: a test
/// that two projects run is a record for each project, named for its project and read from the
/// Playwright step's report, though the companion's other step covers the same file and holds no
/// such test.
#[test]
fn each_project_of_one_spec_is_a_record_of_its_own_naming_its_project() {
    use js::Outcome::{Failed, Passed};
    let document = assembled(
        12,
        "submits",
        &[
            ran(
                vitest_step(),
                report_of(vec![case(99, "unit", None, Passed)]),
            ),
            ran(
                playwright_step(&WRAPPER, &["apps/companion/browser/**"]),
                report_of(vec![
                    case(12, "submits", Some("one"), Passed),
                    case(12, "submits", Some("two"), Failed),
                ]),
            ),
        ],
    );
    let identifier = &document.identifiers[ROW];
    let found: Vec<(Outcome, Vec<usize>)> = identifier
        .tests
        .iter()
        .map(|test| {
            (
                test.outcome.clone(),
                test.runs.iter().map(|run| run.step).collect(),
            )
        })
        .collect();
    assert_eq!(
        found,
        [(Outcome::Passed, vec![2]), (Outcome::Failed, vec![2])],
        "{identifier:?}"
    );
    assert!(identifier.tests[0].test.ends_with("(project one)"));
    assert!(identifier.tests[1].test.ends_with("(project two)"));
    assert_eq!((identifier.counts.passed, identifier.counts.failed), (1, 1));
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: the
/// command of a Playwright test is the command of the step that reported it, in its directory and
/// with its variables that hold no placeholder, without the reporter's words (in either spelling) and
/// the words that hold a placeholder, and with the test's project and its file and line at the end;
/// a test with no project names none.
#[test]
fn the_command_of_a_playwright_test_is_the_steps_with_its_project_and_the_file_and_line() {
    use js::Outcome::Passed;
    let on = |step: Step, project: Option<&str>| {
        let document = assembled(
            12,
            "submits",
            &[ran(
                step,
                report_of(vec![case(12, "submits", project, Passed)]),
            )],
        );
        document.identifiers[ROW]
            .tests
            .iter()
            .map(|test| test.command.clone())
            .collect::<Vec<_>>()
    };
    let covers = ["apps/companion/browser/**"];
    assert_eq!(
        on(playwright_step(&WRAPPER, &covers), Some("one")),
        [Some(
            "KR_E2E_BROWSERS=1 pnpm -C apps/companion e2e --project=one 'browser/forms\\.spec\\.ts:12'"
                .to_owned()
        )]
    );
    let spelled = [
        "pnpm",
        "-C",
        "apps/companion",
        "e2e",
        "--reporter",
        "json",
        "--workers=1",
    ];
    assert_eq!(
        on(playwright_step(&spelled, &covers), Some("two")),
        [Some(
            "KR_E2E_BROWSERS=1 pnpm -C apps/companion e2e --workers=1 --project=two 'browser/forms\\.spec\\.ts:12'"
                .to_owned()
        )]
    );
    let mut placed = playwright_step(
        &["pnpm", "e2e", "--reporter=json", "--output=/tmp/e/pw"],
        &covers,
    );
    placed.directory = PACKAGE.to_owned();
    placed.placeholder_words = vec![3];
    assert_eq!(
        on(placed, None),
        [Some(
            "cd apps/companion && KR_E2E_BROWSERS=1 pnpm e2e 'browser/forms\\.spec\\.ts:12'"
                .to_owned()
        )]
    );
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: a keyed
/// test that no report holds, in a step that ran and wrote a report, is not run with the step's
/// reason, and its command selects it by its file and line in every project.
#[test]
fn a_playwright_test_no_report_names_gets_a_command_without_a_project() {
    use js::Outcome::Passed;
    let document = assembled(
        12,
        "submits",
        &[ran(
            playwright_step(&WRAPPER, &["apps/companion/browser/**"]),
            report_of(vec![case(30, "another", Some("one"), Passed)]),
        )],
    );
    let record = &document.identifiers[ROW].tests[0];
    assert_eq!(record.outcome, Outcome::NotRun, "{record:?}");
    assert_eq!(
        record.command.as_deref(),
        Some("KR_E2E_BROWSERS=1 pnpm -C apps/companion e2e 'browser/forms\\.spec\\.ts:12'")
    );
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: a
/// Playwright step whose report names a test in a file that none of its `covers` patterns match is a
/// problem of the result, as for a step that reads a package's unit tests, and the run does not pass.
#[test]
fn a_playwright_step_reporting_a_file_it_does_not_cover_is_a_problem_of_the_result() {
    use js::Outcome::Passed;
    let document = assembled(
        12,
        "submits",
        &[ran(
            playwright_step(&WRAPPER, &["apps/companion/src/**"]),
            report_of(vec![case(12, "submits", Some("one"), Passed)]),
        )],
    );
    assert_eq!(document.problems.len(), 1, "{:?}", document.problems);
    let problem = &document.problems[0];
    assert!(
        problem.contains("step 1") && problem.contains(FILE) && problem.contains("`covers`"),
        "{problem}"
    );
    assert!(!document.passed());
}
