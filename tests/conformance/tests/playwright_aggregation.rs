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

/// The companion's wrapper with the JSON reporter beside the list: a script of the package that
/// builds and serves the pages and then runs Playwright with the words after its name.
const WRAPPER: [&str; 5] = [
    "pnpm",
    "-C",
    "apps/companion",
    "e2e",
    "--reporter=list,json",
];

/// Playwright's own command, which names its `test` subcommand.
const DIRECT: [&str; 7] = [
    "pnpm",
    "-C",
    "apps/companion",
    "exec",
    "playwright",
    "test",
    "--reporter=list,json",
];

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
    assembled_in(core_plan(), line, title, executed)
}

/// The same over `plan`, which names the steps that the run could have run.
fn assembled_in(plan: Plan, line: usize, title: &str, executed: &[Executed]) -> Document {
    assembled_over(plan, &["typescript"], line, title, executed)
}

/// The same for a run that selects `groups` of `plan`.
fn assembled_over(
    plan: Plan,
    groups: &[&str],
    line: usize,
    title: &str,
    executed: &[Executed],
) -> Document {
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
    let groups: Vec<String> = groups.iter().map(|group| (*group).to_owned()).collect();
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
/// the words that hold a placeholder, and with the test's project and its file and line right after
/// the `test` subcommand; a test with no project names none.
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
        on(playwright_step(&DIRECT, &covers), Some("one")),
        [Some(
            "KR_E2E_BROWSERS=1 pnpm -C apps/companion exec playwright test --project=one '(^|/)browser/forms\\.spec\\.ts$:12'"
                .to_owned()
        )]
    );
    let spelled = [
        "pnpm",
        "-C",
        "apps/companion",
        "exec",
        "playwright",
        "test",
        "--reporter",
        "json",
        "--workers=1",
    ];
    assert_eq!(
        on(playwright_step(&spelled, &covers), Some("two")),
        [Some(
            "KR_E2E_BROWSERS=1 pnpm -C apps/companion exec playwright test --project=two '(^|/)browser/forms\\.spec\\.ts$:12' --workers=1"
                .to_owned()
        )]
    );
    let mut placed = playwright_step(
        &[
            "pnpm",
            "exec",
            "playwright",
            "test",
            "--reporter=json",
            "--output=/tmp/e/pw",
        ],
        &covers,
    );
    placed.directory = PACKAGE.to_owned();
    placed.placeholder_words = vec![5];
    assert_eq!(
        on(placed, None),
        [Some(
            "cd apps/companion && KR_E2E_BROWSERS=1 pnpm exec playwright test '(^|/)browser/forms\\.spec\\.ts$:12'"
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
            playwright_step(&DIRECT, &["apps/companion/browser/**"]),
            report_of(vec![case(30, "another", Some("one"), Passed)]),
        )],
    );
    let record = &document.identifiers[ROW].tests[0];
    assert_eq!(record.outcome, Outcome::NotRun, "{record:?}");
    let command = record.command.as_deref().expect("a command");
    let (note, rest) = note_and_command(command);
    assert_eq!(
        rest,
        "KR_E2E_BROWSERS=1 pnpm -C apps/companion exec playwright test '(^|/)browser/forms\\.spec\\.ts$:12'"
    );
    assert!(
        note.is_some_and(|note| note.contains("this command runs every case at this line")),
        "a command with no project runs the line in every project: {command}"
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

/// The commands of the records of the tests that `step` reported at line 12 of the file.
fn commands(step: Step, cases: Vec<Case>) -> Vec<String> {
    let document = assembled(12, "submits", &[ran(step, report_of(cases))]);
    document.identifiers[ROW]
        .tests
        .iter()
        .map(|test| test.command.clone().expect("a command"))
        .collect()
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: a
/// test that no report of the run holds never gets the command of another runner: where no step that
/// ran covers it and the plan's Playwright step does, it gets none; where a Playwright step and a
/// Vitest step both cover it, whichever comes first, it gets none; where only a Vitest step covers
/// it, it gets Vitest's.
#[test]
fn a_test_no_report_holds_never_gets_the_command_of_another_runner() {
    use js::Outcome::Passed;
    let command_of = |plan: Plan, executed: Vec<Executed>| {
        assembled_in(plan, 12, "submits", &executed).identifiers[ROW].tests[0]
            .command
            .clone()
    };
    let other = || report_of(vec![case(30, "another", Some("one"), Passed)]);
    let playwright = |covers: &[&str]| playwright_step(&DIRECT, covers);
    let planned = Plan::of_steps(
        "typescript",
        vec![playwright(&["apps/companion/browser/**"])],
    );
    assert_eq!(command_of(planned, Vec::new()), None);
    for playwright_first in [false, true] {
        let vitest = ran(vitest_step(), other());
        let browser = ran(playwright(&["apps/companion/**"]), other());
        let executed = if playwright_first {
            vec![browser, vitest]
        } else {
            vec![vitest, browser]
        };
        let steps = executed.iter().map(|done| done.step.clone()).collect();
        let command = command_of(Plan::of_steps("typescript", steps), executed);
        assert_eq!(command, None, "playwright first: {playwright_first}");
    }
    let command = command_of(core_plan(), vec![ran(vitest_step(), other())]);
    assert!(
        command.is_some_and(|command| command.contains("vitest run")),
        "a Vitest test no report holds keeps Vitest's command"
    );
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: the
/// file in a Playwright test's command is a pattern that ends at the file's end and starts at a
/// folder, since Playwright reads a filter as an unanchored expression: `forms.spec.ts` never
/// selects `forms.spec.tsx` or `xforms.spec.ts`.
#[test]
fn the_file_in_a_playwright_command_is_anchored_at_its_end_and_at_a_folder() {
    use js::Outcome::Passed;
    let step = playwright_step(&DIRECT, &["apps/companion/browser/**"]);
    let found = commands(step, vec![case(12, "submits", Some("one"), Passed)]);
    let pattern = found[0].rsplit(' ').next().expect("a word");
    assert!(
        pattern.starts_with("'(^|/)browser/") && pattern.ends_with("\\.spec\\.ts$:12'"),
        "{pattern}"
    );
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: the
/// command of a Playwright test replaces the step's own file filters, `--project` words and
/// `--shard`, since Playwright adds filters and projects together and a shard can leave the test
/// out; the step's other options stay with their values.
#[test]
fn a_filter_a_project_and_a_shard_among_the_steps_words_are_replaced() {
    use js::Outcome::Passed;
    let words = [
        "pnpm",
        "exec",
        "playwright",
        "test",
        "browser/smoke",
        "--project=two",
        "--project",
        "three",
        "four",
        "--shard",
        "1/2",
        "--config",
        "playwright.config.ts",
        "--reporter=json",
        "-g",
        "@smoke",
    ];
    let step = playwright_step(&words, &["apps/companion/browser/**"]);
    let found = commands(step, vec![case(12, "submits", Some("one"), Passed)]);
    assert_eq!(
        found,
        [
            "KR_E2E_BROWSERS=1 pnpm exec playwright test --project=one '(^|/)browser/forms\\.spec\\.ts$:12' --config playwright.config.ts -g @smoke"
        ]
    );
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: a
/// project name that Playwright reads as a wildcard (it has no literal form for `*`) gives a command
/// that says it may run more than the test; a plain name gives a command with no note.
#[test]
fn a_project_name_that_is_a_wildcard_marks_the_command_as_possibly_wider() {
    use js::Outcome::Passed;
    let step = playwright_step(&DIRECT, &["apps/companion/browser/**"]);
    let found = commands(
        step.clone(),
        vec![case(12, "submits", Some("wide*"), Passed)],
    );
    let (note, rest) = note_and_command(&found[0]);
    assert!(
        note.is_some_and(|note| note.contains("may run more than this case")),
        "{}",
        found[0]
    );
    assert!(
        rest.contains("--project='wide*'") || rest.contains("'--project=wide*'"),
        "{rest}"
    );
    let plain = commands(step, vec![case(12, "submits", Some("wide"), Passed)]);
    assert_eq!(note_and_command(&plain[0]).0, None, "{}", plain[0]);
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: tests
/// that one call declares share a line, and their one command runs them all, so each record's
/// command says "this command runs every case at this line"; a test alone at its line says nothing.
#[test]
fn generated_tests_at_one_line_share_a_command_that_says_it_runs_every_case_there() {
    use js::Outcome::{Failed, Passed};
    let step = playwright_step(&DIRECT, &["apps/companion/browser/**"]);
    let shared = commands(
        step.clone(),
        vec![
            case(12, "submits (a)", Some("one"), Passed),
            case(12, "submits (b)", Some("one"), Failed),
        ],
    );
    assert_eq!(shared.len(), 2);
    assert_eq!(shared[0], shared[1], "one command for both");
    assert!(
        note_and_command(&shared[0])
            .0
            .is_some_and(|note| note.contains("this command runs every case at this line")),
        "{}",
        shared[0]
    );
    let alone = commands(step.clone(), vec![case(12, "submits", Some("one"), Passed)]);
    assert_eq!(note_and_command(&alone[0]).0, None, "{}", alone[0]);
    let projects = commands(
        step,
        vec![
            case(12, "submits", Some("one"), Passed),
            case(12, "submits", Some("two"), Passed),
        ],
    );
    assert!(
        projects
            .iter()
            .all(|command| note_and_command(command).0.is_none()),
        "a project of its own is a command of its own: {projects:?}"
    );
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: a step
/// that runs Playwright through a wrapper script has words that this tool cannot read, which can
/// hold a filter or a project, so its command says that it may run more than the test, and keeps
/// the wrapper's words.
#[test]
fn a_command_through_a_wrapper_says_it_may_run_more_than_the_test() {
    use js::Outcome::Passed;
    let step = playwright_step(&WRAPPER, &["apps/companion/browser/**"]);
    let found = commands(step, vec![case(12, "submits", Some("one"), Passed)]);
    let (note, rest) = note_and_command(&found[0]);
    assert!(
        note.is_some_and(|note| note.contains("may run more than this case")),
        "{}",
        found[0]
    );
    assert_eq!(
        rest,
        "KR_E2E_BROWSERS=1 pnpm -C apps/companion e2e --project=one '(^|/)browser/forms\\.spec\\.ts$:12'"
    );
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: the
/// project and the file of a Playwright test go right after the `test` subcommand, before every other
/// word of the step: after `--` Playwright reads no option and takes no file filter, and an option
/// with an optional value (`--update-snapshots`) takes the next word that is no option as its value.
/// A wrapper's command, which has no subcommand to read, takes them before its first `--`, or at the
/// end.
#[test]
fn the_selection_of_a_playwright_test_comes_right_after_the_test_subcommand() {
    use js::Outcome::Passed;
    let covers = ["apps/companion/browser/**"];
    let on = |words: &[&str], project: Option<&str>| {
        let found = commands(
            playwright_step(words, &covers),
            vec![case(12, "submits", project, Passed)],
        );
        note_and_command(&found[0]).1.to_owned()
    };
    let words = |tail: &[&'static str]| {
        let mut words = vec!["pnpm", "exec", "playwright", "test", "--reporter=json"];
        words.extend(tail);
        words
    };
    assert_eq!(
        on(&words(&["--", "--flag"]), Some("one")),
        "KR_E2E_BROWSERS=1 pnpm exec playwright test --project=one '(^|/)browser/forms\\.spec\\.ts$:12' -- --flag"
    );
    assert_eq!(
        on(&words(&["--update-snapshots"]), None),
        "KR_E2E_BROWSERS=1 pnpm exec playwright test '(^|/)browser/forms\\.spec\\.ts$:12' --update-snapshots"
    );
    assert_eq!(
        on(&words(&["--update-snapshots", "--", "--flag"]), None),
        "KR_E2E_BROWSERS=1 pnpm exec playwright test '(^|/)browser/forms\\.spec\\.ts$:12' --update-snapshots -- --flag"
    );
    assert_eq!(
        on(
            &[
                "pnpm",
                "-C",
                "apps/companion",
                "e2e",
                "--reporter=list,json",
                "--",
                "custom"
            ],
            Some("one")
        ),
        "KR_E2E_BROWSERS=1 pnpm -C apps/companion e2e --project=one '(^|/)browser/forms\\.spec\\.ts$:12' -- custom"
    );
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: a
/// `test` word is Playwright's subcommand only after `playwright` or after the path of its `cli.js`.
/// A package script that is called `test`, or a folder that is called `test`, is no subcommand: the
/// command that names no subcommand is a wrapper's, says that it may run more than the test, and
/// keeps every word it has; a folder called `test` before the real subcommand stays too.
#[test]
fn a_test_word_is_playwrights_subcommand_only_after_playwright_or_its_cli() {
    use js::Outcome::Passed;
    let covers = ["apps/companion/browser/**"];
    let on = |words: &[&str]| {
        let found = commands(
            playwright_step(words, &covers),
            vec![case(12, "submits", Some("one"), Passed)],
        );
        let (note, rest) = note_and_command(&found[0]);
        (note.is_some(), rest.to_owned())
    };
    let pattern = "'(^|/)browser/forms\\.spec\\.ts$:12'";
    assert_eq!(
        on(&["pnpm", "-C", "apps/companion", "test", "--reporter=json"]),
        (
            true,
            format!("KR_E2E_BROWSERS=1 pnpm -C apps/companion test --project=one {pattern}")
        ),
        "a package's `test` script is a wrapper"
    );
    assert_eq!(
        on(&["node", "tools/cli.js", "test", "--reporter=json"]),
        (
            true,
            format!("KR_E2E_BROWSERS=1 node tools/cli.js test --project=one {pattern}")
        ),
        "the `cli.js` of another tool is a wrapper"
    );
    assert_eq!(
        on(&[
            "pnpm",
            "-C",
            "test",
            "exec",
            "playwright",
            "test",
            "browser/smoke",
            "--reporter=json"
        ]),
        (
            false,
            format!("KR_E2E_BROWSERS=1 pnpm -C test exec playwright test --project=one {pattern}")
        ),
        "a folder called `test` before the subcommand is no subcommand"
    );
    assert_eq!(
        on(&[
            "node",
            "node_modules/@playwright/test/cli.js",
            "test",
            "--reporter=json",
            "--workers=2"
        ]),
        (
            false,
            format!(
                "KR_E2E_BROWSERS=1 node node_modules/@playwright/test/cli.js test --project=one {pattern} --workers=2"
            )
        ),
        "the `cli.js` of Playwright names the subcommand"
    );
    for cli in [
        "node_modules/playwright/cli.js",
        "node_modules/playwright-core/cli.js",
    ] {
        assert_eq!(
            on(&["node", cli, "test", "--reporter=json"]),
            (
                false,
                format!("KR_E2E_BROWSERS=1 node {cli} test --project=one {pattern}")
            ),
            "the `cli.js` of {cli} names the subcommand"
        );
    }
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: the
/// value that follows a spaced `--reporter` or `--shard` leaves the command with its option, in a
/// command that names no subcommand too, where no word is read as a file filter.
#[test]
fn the_spaced_value_of_a_reporter_or_a_shard_leaves_the_command_with_its_option() {
    use js::Outcome::Passed;
    let step = playwright_step(
        &[
            "pnpm",
            "-C",
            "apps/companion",
            "e2e",
            "--reporter",
            "list,json",
            "--shard",
            "1/2",
            "--retries",
            "2",
        ],
        &["apps/companion/browser/**"],
    );
    let found = commands(step, vec![case(12, "submits", Some("one"), Passed)]);
    assert_eq!(
        note_and_command(&found[0]).1,
        "KR_E2E_BROWSERS=1 pnpm -C apps/companion e2e --retries 2 --project=one '(^|/)browser/forms\\.spec\\.ts$:12'"
    );
}

/// The plan of a package whose unit tests are in one group and whose end-to-end tests are in
/// another.
const TWO_GROUPS: &str = "repository = 'planted'
groups = ['unit', 'e2e']
[rust]
manifests = []
[ignored_runs]
held = false
[typescript]
packages = ['apps/companion']
compiler_from = []
skip_directories = []
[unrun]
bench = 'b'
typescript = 't'

[[step]]
id = 'unit'
group = 'unit'
what = 'the companion unit tests'
platforms = ['linux']
reading = 'vitest'
package = 'apps/companion'
covers = ['apps/companion/src/**']
output = '{evidence}/conformance/unit.json'
command = ['pnpm', '--dir', 'apps/companion', 'run', 'test', '--reporter=json', '--outputFile.json={output}']

[[step]]
id = 'e2e'
group = 'e2e'
what = 'the companion end-to-end tests'
platforms = ['linux']
reading = 'playwright'
package = 'apps/companion'
covers = ['apps/companion/browser/**']
output = '{evidence}/conformance/e2e.json'
command = ['pnpm', '-C', 'apps/companion', 'exec', 'playwright', 'test', '--reporter=list,json']
env = { PLAYWRIGHT_JSON_OUTPUT_FILE = '{output}' }
";

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: a
/// test that no report holds never gets the command of another runner when the Playwright step that
/// covers it is in a group that the run does not select: the steps of the plan name the runner of
/// every test, so a run of the unit group alone gives a browser test no Vitest command.
#[test]
fn a_test_gets_no_other_runners_command_when_its_runners_step_is_in_an_unselected_group() {
    use js::Outcome::Passed;
    let repository = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..");
    let plan = Plan::parse(TWO_GROUPS, &repository).expect("a plan of two groups");
    let unit = plan
        .steps(
            Platform::Linux,
            &["unit".to_owned()],
            &Values::evidence("/tmp/e"),
            None,
        )
        .pop()
        .expect("the unit step");
    let other = Case {
        file: "apps/companion/src/a.test.ts".to_owned(),
        ..case(30, "another", None, Passed)
    };
    let document = assembled_over(
        plan,
        &["unit"],
        12,
        "submits",
        &[ran(unit, report_of(vec![other]))],
    );
    let record = &document.identifiers[ROW].tests[0];
    assert_eq!(record.outcome, Outcome::NotRun, "{record:?}");
    assert_eq!(record.command, None, "{record:?}");
}
