//! How the result reads the report of a step with the `node` reading: the command that reproduces a
//! test, which steps cover a test's file, and what a test that no report holds gets. The tests are
//! in a folder that no lane of core's plan names: a lane answers for its files before any step is
//! read.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use kr_conformance::id::Identifier;
use kr_conformance::js::{self, Case, Report};
use kr_conformance::map::{Binding, Key, Map, Place};
use kr_conformance::plan::{self, Platform, Reading, Step};
use kr_conformance::plan_file::{Plan, ReadingKind, Values};
use kr_conformance::report::{self, Document, Gathered, Options};
use kr_conformance::run::Executed;

const PACKAGE: &str = "apps/companion";
const FILE: &str = "apps/companion/node-tests/forms.test.mjs";
const ROW: &str = "KR-REQ-29.01";

fn core_plan() -> Plan {
    let repository = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..");
    Plan::load(&repository, None).expect("core's plan file")
}

/// The step of core's plan that runs the companion's unit tests, widened to cover the whole package:
/// core's step names only the package's `test` folder, and the cases here put a Node test file of
/// another folder under it.
fn vitest_step() -> Step {
    let mut step = core_plan()
        .steps(
            Platform::Linux,
            &["typescript".to_owned()],
            &Values::evidence("/tmp/e"),
            None,
        )
        .into_iter()
        .find(|step| matches!(&step.reading, Reading::Vitest { directory, .. } if directory == PACKAGE))
        .expect("the companion's Vitest step");
    if let Reading::Vitest { covers, .. } = &mut step.reading {
        *covers = vec![format!("{PACKAGE}/**")];
    }
    step
}

/// The words of a node step's command: the reporter and its destination, which hold placeholders,
/// two options of the step, and two test files.
const WORDS: [&str; 8] = [
    "node",
    "--test",
    "--test-reporter=/tmp/s/node-reporter.mjs",
    "--test-reporter-destination=/tmp/e/conformance/unit.jsonl",
    "--import=./setup.mjs",
    "--experimental-test-module-mocks",
    "node-tests/forms.test.mjs",
    "node-tests/other.test.mjs",
];

/// A step that reads Node's report of the companion's tests, which runs in the package's directory
/// with a variable that holds no placeholder and one that does.
fn node_step(words: &[&str], covers: &[&str]) -> Step {
    Step {
        id: "unit".to_owned(),
        command: words.iter().map(|word| (*word).to_owned()).collect(),
        reading: Reading::Node {
            directory: PACKAGE.to_owned(),
            covers: covers.iter().map(|cover| (*cover).to_owned()).collect(),
        },
        directory: PACKAGE.to_owned(),
        env: vec![
            ("KR_FIXED".to_owned(), "1".to_owned()),
            (
                "KR_OUT".to_owned(),
                "/tmp/e/conformance/unit.jsonl".to_owned(),
            ),
        ],
        placeholder_env: vec!["KR_OUT".to_owned()],
        placeholder_words: vec![2, 3],
        output: Some("/tmp/e/conformance/unit.jsonl".to_owned()),
        ..vitest_step()
    }
}

/// A command's words, as the record shows it, and the note that its first word may be: a note in
/// front of the command is `: '<words>' && `, which every shell runs and reads as nothing.
fn note_and_command(command: &str) -> (Option<&str>, &str) {
    match command
        .strip_prefix(": '")
        .and_then(|rest| rest.split_once("' && "))
    {
        Some((note, rest)) => (Some(note), rest),
        None => (None, command),
    }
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

fn case(file: &str, line: usize, titles: &[&str]) -> Case {
    Case {
        file: file.to_owned(),
        line,
        titles: titles.iter().map(|title| (*title).to_owned()).collect(),
        project: None,
        identity: None,
        outcome: js::Outcome::Passed,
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

/// The result of a Linux run of the typescript group over `plan` and a map that keys the test of
/// `title` at `line` of the file to the requirement, and the steps that ran.
fn assembled_in(plan: Plan, line: usize, title: &str, executed: &[Executed]) -> Document {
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
        plan,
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
        "2026-12-01T00:00:00Z".to_owned(),
    )
}

/// The commands of the records of the tests that `step` reported at `line` of the file.
fn commands_at(step: Step, line: usize, cases: Vec<Case>) -> Vec<String> {
    let document = assembled_in(core_plan(), line, "title", &[ran(step, report_of(cases))]);
    document.identifiers[ROW]
        .tests
        .iter()
        .map(|test| test.command.clone().expect("a command"))
        .collect()
}

const COVERS: [&str; 1] = ["apps/companion/node-tests/**"];

/// What a command that may run another test of its file says in front of it.
const SAME_TITLES: &str =
    "may run more than this case: another test of this file has the same titles";
const BELOW: &str = "may run more than this case: other tests of this file match its pattern \
                     through a name of their own or of a suite or test above them";
const SUBTEST: &str = "may run more than this case: it is declared inside another test, which \
                       runs with all the tests inside it";

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: the
/// command of a Node test is the command of the step that reported it, in its directory and with its
/// variables that hold no placeholder, with the step's options and without the reporter's words and
/// the step's test files, and with the test's titles as an anchored name pattern, joined by one
/// space as Node matches them, and the test's own file.
#[test]
fn the_command_of_a_node_test_is_the_steps_options_with_the_pattern_and_the_file() {
    let found = commands_at(
        node_step(&WORDS, &COVERS),
        12,
        vec![case(FILE, 12, &["outer", "deep", "inner two"])],
    );
    assert_eq!(
        found,
        [
            "cd apps/companion && KR_FIXED=1 node --test --import=./setup.mjs \
             --experimental-test-module-mocks '--test-name-pattern=^outer deep inner two$' \
             node-tests/forms.test.mjs"
        ]
    );
}

/// KR-REQ-29.01: the pattern holds each title with the characters of a regular expression escaped,
/// the titles joined by one space and never by ` > `, and starts and ends at the whole name.
#[test]
fn the_pattern_escapes_each_title_and_joins_them_with_one_space() {
    let found = commands_at(
        node_step(&WORDS, &COVERS),
        12,
        vec![case(FILE, 12, &["a.b (c)", "[d] *", "it's"])],
    );
    assert!(
        found[0].contains(r"'--test-name-pattern=^a\.b \(c\) \[d\] \* it'\''s$'"),
        "{}",
        found[0]
    );
    assert!(!found[0].contains(" > "), "{}", found[0]);
}

/// KR-REQ-29.01: a command that selects by a title that another test of the file also has says so in
/// a note in front of it, for the tests of a loop that give one title and for two tests of one
/// title; the rows of a loop whose titles differ, and a test of another file with the same titles,
/// give none.
#[test]
fn a_command_that_may_run_another_test_of_the_file_says_so() {
    let notes_of = |cases: Vec<Case>| -> Vec<Option<String>> {
        commands_at(node_step(&WORDS, &COVERS), 12, cases)
            .iter()
            .map(|command| note_and_command(command).0.map(str::to_owned))
            .collect()
    };
    let note = Some(SAME_TITLES.to_owned());
    // The rows of a loop that give one title.
    assert_eq!(
        notes_of(vec![case(FILE, 12, &["row"]), case(FILE, 12, &["row"]),]),
        [note.clone(), note.clone()]
    );
    // Two tests of one title, at two lines.
    assert_eq!(
        notes_of(vec![case(FILE, 12, &["row"]), case(FILE, 30, &["row"])]),
        [note]
    );
    // The rows of a loop whose titles differ, and the same title in another file.
    assert_eq!(
        notes_of(vec![
            case(FILE, 12, &["row alpha"]),
            case(FILE, 12, &["row beta"]),
            case(FILE, 12, &["row gamma"]),
        ]),
        [None, None, None]
    );
    assert_eq!(
        notes_of(vec![
            case(FILE, 12, &["row"]),
            case("apps/companion/node-tests/other.test.mjs", 12, &["row"]),
        ]),
        [None]
    );
}

/// KR-REQ-29.01: Node selects every test below a test or a suite whose name the pattern matches, so
/// the command of a test with tests inside it, or of a test named as a suite that holds other
/// tests, says so; a test inside another test is selected with that test, so its command is the
/// parent's, with a note that says so.
#[test]
fn a_command_that_selects_the_tests_below_a_name_says_so_and_a_subtest_takes_its_parents() {
    let note_of = |line: usize, cases: Vec<Case>| {
        let found = commands_at(node_step(&WORDS, &COVERS), line, cases);
        let (note, command) = note_and_command(&found[0]);
        (note.map(str::to_owned), command.to_owned())
    };
    let parent = || case(FILE, 12, &["parent"]);
    let sub = || case(FILE, 13, &["parent", "sub"]);
    let (note, command) = note_of(12, vec![parent(), sub()]);
    assert_eq!(note.as_deref(), Some(BELOW));
    assert!(
        command.contains("'--test-name-pattern=^parent$'"),
        "{command}"
    );
    let (note, command) = note_of(13, vec![parent(), sub()]);
    assert_eq!(note.as_deref(), Some(SUBTEST));
    assert!(
        command.contains("'--test-name-pattern=^parent$'"),
        "{command}"
    );
    // A test whose name is a suite's joined name.
    let (note, _) = note_of(
        12,
        vec![case(FILE, 12, &["x y"]), case(FILE, 20, &["x", "y", "z"])],
    );
    assert_eq!(note.as_deref(), Some(BELOW));
    // A test whose whole name is the own title of a test in a suite: Node matches a pattern against
    // each test's own title too.
    let (note, _) = note_of(
        12,
        vec![case(FILE, 12, &["works"]), case(FILE, 20, &["b", "works"])],
    );
    assert_eq!(note.as_deref(), Some(BELOW));
    // A test with nothing below it and no equal title has no note.
    let (note, _) = note_of(12, vec![parent(), case(FILE, 30, &["parental"])]);
    assert_eq!(note, None);
}

/// KR-REQ-29.01: a test inside a test inside a test is selected with the outermost test of the
/// three, since Node runs no test whose parent test the pattern does not select: its command is the
/// outermost one's, and a test between them has the command of the same test.
#[test]
fn a_test_two_tests_deep_takes_the_pattern_of_the_outermost_test() {
    let cases = || {
        vec![
            case(FILE, 12, &["parent"]),
            case(FILE, 13, &["parent", "mid"]),
            case(FILE, 14, &["parent", "mid", "leaf"]),
        ]
    };
    for line in [13, 14] {
        let found = commands_at(node_step(&WORDS, &COVERS), line, cases());
        let (note, command) = note_and_command(&found[0]);
        assert_eq!(note, Some(SUBTEST), "line {line}: {command}");
        assert!(
            command.contains("'--test-name-pattern=^parent$'"),
            "line {line}: {command}"
        );
    }
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: a
/// test that no report of the run holds never gets the command of another runner: where only the
/// plan's Node step covers it, and where it and a Vitest step both do, it gets none. The Vitest step
/// is core's, with its `covers` set to the package (`apps/companion/**`), so that both readers cover
/// the Node test file whatever the live plan's own `covers` is; the case first asserts that both do.
#[test]
fn a_test_no_report_holds_never_gets_the_command_of_another_runner() {
    let command_of = |plan: Plan, executed: Vec<Executed>| {
        assembled_in(plan, 12, "title", &executed).identifiers[ROW].tests[0]
            .command
            .clone()
    };
    let other = || report_of(vec![case(FILE, 30, &["another"])]);
    let node = || node_step(&WORDS, &COVERS);
    // Each step of the case covers the file, so that no change of a `covers` makes the rule's
    // assertions below pass without reaching the rule.
    let wide = || node_step(&WORDS, &["apps/companion/**"]);
    for step in [vitest_step(), node(), wide()] {
        let (_, covers) = step
            .reading
            .package_cover()
            .expect("a step that names a package");
        assert!(
            covers.iter().any(|pattern| plan::matches(pattern, FILE)),
            "the step {} covers {FILE}: {covers:?}",
            step.id
        );
    }
    // The step is in the plan and did not run: no report holds the test.
    let planned = Plan::of_steps("typescript", vec![node()]);
    assert_eq!(command_of(planned, Vec::new()), None);
    // The step ran and its report lacks the test.
    let planned = Plan::of_steps("typescript", vec![node()]);
    assert_eq!(command_of(planned, vec![ran(node(), other())]), None);
    // A Vitest step covers the file too, in either order.
    for node_first in [false, true] {
        let vitest = ran(vitest_step(), other());
        let browser = ran(wide(), other());
        let executed = if node_first {
            vec![browser, vitest]
        } else {
            vec![vitest, browser]
        };
        let steps = executed.iter().map(|done| done.step.clone()).collect();
        let command = command_of(Plan::of_steps("typescript", steps), executed);
        assert_eq!(command, None, "node first: {node_first}");
    }
    // Where only a Vitest step covers it, the test keeps Vitest's command. The plan is that one step,
    // with its `covers` set to the package: core's own step does not cover the file. The plan names
    // Vitest, and no other reader, for the file.
    let control = Plan::of_steps("typescript", vec![vitest_step()]);
    assert_eq!(
        control.readings_covering(PACKAGE, FILE),
        vec![ReadingKind::Vitest]
    );
    let command = command_of(control, vec![ran(vitest_step(), other())]);
    assert!(
        command.is_some_and(|command| command.contains("vitest run")),
        "a Vitest test no report holds keeps Vitest's command"
    );
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: a Node
/// step whose report names a test in a file that none of its `covers` patterns match is a problem of
/// the result, as for a step that reads a package's unit tests, and the run does not pass.
#[test]
fn a_node_step_reporting_a_file_it_does_not_cover_is_a_problem_of_the_result() {
    let document = assembled_in(
        core_plan(),
        12,
        "title",
        &[ran(
            node_step(&WORDS, &["apps/companion/src/**"]),
            report_of(vec![case(FILE, 12, &["title"])]),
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
