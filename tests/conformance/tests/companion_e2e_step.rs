//! Core's own plan runs the companion's end-to-end tests in a Playwright step of its own, after two
//! set-up steps that install the browsers: the words of the three steps, the files that each step
//! covers, what a test that the step reports reads, and what a macOS or a Windows run says of a test
//! that no step of it covers. The cases read core's real plan and list the real folders with the
//! standard library, so they start no program and need no installed package.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use kr_conformance::id::Identifier;
use kr_conformance::js::{self, Case, Report};
use kr_conformance::map::{Binding, Key, Map, Place};
use kr_conformance::plan::{self, Platform, Reading, Step};
use kr_conformance::plan_file::{Plan, ReadingKind, StepDef, Values};
use kr_conformance::report::{self, Document, Gathered, Options, Outcome};
use kr_conformance::run::Executed;

const ROW: &str = "KR-REQ-29.01";
const PACKAGE: &str = "apps/companion";
const UNIT: &str = "typescript-apps-companion-s-tests";
const SYSTEM_PACKAGES: &str = "typescript-the-system-packages-of-the-browsers";
const BROWSERS: &str = "typescript-the-browsers-of-the-end-to-end-tests";
/// The Playwright steps, one for each engine: the step's `id` and the engine's project.
const END_TO_END: [(&str, &str); 2] = [
    (
        "typescript-apps-companion-s-end-to-end-tests-in-chromium",
        "chromium",
    ),
    (
        "typescript-apps-companion-s-end-to-end-tests-in-webkit",
        "webkit",
    ),
];
const END_TO_END_FILES: &str = "apps/companion/e2e/**";
const UNIT_FILES: &str = "apps/companion/test/**";
/// The packages whose unit tests the plan keys, each with its `test` folder.
const UNIT_PACKAGES: [&str; 3] = ["apps/companion", "packages/protocol", "packages/plugin-sdk"];
/// What a macOS run says of a keyed TypeScript test that no step it executed covers, whether the
/// test is an end-to-end test or a unit test whose step stands in another part of the run.
const MACOS_REASON: &str = "this macOS run executed no step that covers this test: the unit tests of a TypeScript package run in the part of a macOS run that holds their step, and the companion's end-to-end tests run in the Linux report; the landing workflow's companion-e2e job runs them on Linux and on macOS";
const WINDOWS_REASON: &str = "the TypeScript suites are qualified on Linux and macOS";

fn repository() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..")
}

fn core_plan() -> Plan {
    Plan::load(&repository(), None).expect("core's plan file")
}

/// The files below `folder` (a path relative to the repository) whose names end in one of `endings`,
/// as paths relative to the repository with `/`, in the order of a walk by name.
fn files_below(folder: &str, endings: &[&str]) -> Vec<String> {
    fn walk(directory: &Path, prefix: &str, endings: &[&str], found: &mut Vec<String>) {
        let mut names: Vec<String> = std::fs::read_dir(directory)
            .expect("a folder of the tree")
            .map(|entry| {
                entry
                    .expect("an entry of the folder")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        names.sort();
        for name in names {
            let place = format!("{prefix}/{name}");
            let path = directory.join(&name);
            if path.is_dir() {
                if name != "node_modules" {
                    walk(&path, &place, endings, found);
                }
            } else if endings.iter().any(|ending| name.ends_with(ending)) {
                found.push(place);
            }
        }
    }
    let mut found = Vec::new();
    walk(&repository().join(folder), folder, endings, &mut found);
    found
}

/// The steps of the plan file that read Playwright's report.
fn playwright_definitions(plan: &Plan) -> Vec<&StepDef> {
    plan.steps
        .iter()
        .filter(|step| step.reading == ReadingKind::Playwright)
        .collect()
}

/// The step of the plan file with this `id`.
fn definition<'a>(plan: &'a Plan, id: &str) -> Option<&'a StepDef> {
    plan.steps.iter().find(|step| step.id == id)
}

/// The steps that a Linux run of the TypeScript group holds, as the run resolves them.
fn linux_typescript(plan: &Plan) -> Vec<Step> {
    plan.steps(
        Platform::Linux,
        &["typescript".to_owned()],
        &Values::evidence("/tmp/e"),
        None,
    )
}

/// The ids of the steps, on every platform and in every group of the plan, whose `covers` match `file`
/// of the companion.
fn covering(plan: &Plan, file: &str) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    for platform in [Platform::Linux, Platform::MacOs, Platform::Windows] {
        for step in plan.steps(
            platform,
            &plan.all_groups(),
            &Values::evidence("/tmp/e"),
            None,
        ) {
            let covers_it = step
                .reading
                .package_cover()
                .is_some_and(|(directory, covers)| {
                    directory == PACKAGE
                        && covers.iter().any(|pattern| plan::matches(pattern, file))
                });
            if covers_it && !found.contains(&step.id) {
                found.push(step.id);
            }
        }
    }
    found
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

fn passed(file: &str, line: usize, title: &str, project: Option<&str>) -> Case {
    Case {
        file: file.to_owned(),
        line,
        titles: vec![title.to_owned()],
        project: project.map(str::to_owned),
        identity: None,
        outcome: js::Outcome::Passed,
        reason: None,
        flaky: false,
    }
}

/// A test of a package as the key map names it: its package, its file, its line, its title and the
/// project that runs it.
struct Typed {
    package: &'static str,
    file: String,
    line: usize,
    title: &'static str,
    project: &'static str,
}

/// Two end-to-end tests, typed at the first and at the last spec file of the folder.
fn typed_end_to_end_tests() -> Vec<Typed> {
    let specs = files_below("apps/companion/e2e", &[".spec.ts"]);
    let mut typed = Vec::new();
    if let Some(first) = specs.first() {
        typed.push(Typed {
            package: PACKAGE,
            file: first.clone(),
            line: 12,
            title: "submits",
            project: "chromium",
        });
    }
    if let Some(last) = specs.last() {
        typed.push(Typed {
            package: PACKAGE,
            file: last.clone(),
            line: 30,
            title: "renders",
            project: "webkit",
        });
    }
    typed
}

/// The result of a run of `platform` over a map that keys each of `typed`, with the steps `executed`
/// and the TypeScript group selected.
fn assembled(plan: Plan, platform: Platform, typed: &[Typed], executed: &[Executed]) -> Document {
    let mut map = Map::default();
    for test in typed {
        map.keys
            .entry(ROW.parse::<Identifier>().expect("an identifier"))
            .or_default()
            .insert(
                Place::TypeScript {
                    package: test.package.to_owned(),
                    file: test.file.clone(),
                    line: test.line,
                    title: test.title.to_owned(),
                },
                Key {
                    binding: Binding::Title,
                    source: format!("{}:{}", test.file, test.line),
                },
            );
    }
    let groups = vec!["typescript".to_owned()];
    let options = Options {
        root: PathBuf::from("/tmp/r"),
        evidence: PathBuf::from("/tmp/e"),
        selection: Some(groups.clone()),
        all_terminals: false,
        platform,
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
        "2026-11-30T00:00:00Z".to_owned(),
    )
}

/// The result of a Linux run in which the companion's unit step ran first and the Playwright step
/// second, and the second reported each of `typed` as passed.
fn reported_by_playwright(plan: Plan, unit: &Step, playwright: &Step, typed: &[Typed]) -> Document {
    let unit_report = Report {
        cases: vec![passed("apps/companion/test/forms.test.ts", 5, "unit", None)],
        errors: Vec::new(),
    };
    let browser_report = Report {
        cases: typed
            .iter()
            .map(|test| passed(&test.file, test.line, test.title, Some(test.project)))
            .collect(),
        errors: Vec::new(),
    };
    let executed = [
        ran(unit.clone(), unit_report),
        ran(playwright.clone(), browser_report),
    ];
    assembled(plan, Platform::Linux, typed, &executed)
}

/// A command's words after the note in front of it, which is `: '<words>' && ` and which every shell
/// reads as nothing, and the note.
fn note_and_command(command: &str) -> (Option<&str>, &str) {
    match command
        .strip_prefix(": '")
        .and_then(|rest| rest.split_once("' && "))
    {
        Some((note, rest)) => (Some(note), rest),
        None => (None, command),
    }
}

/// A step of the TypeScript group that runs on Linux alone, with every field that the three steps of
/// the end-to-end tests leave out empty.
fn linux_typescript_step(
    id: &str,
    what: &str,
    command: &[&str],
    reading: ReadingKind,
    setup: bool,
) -> StepDef {
    StepDef {
        id: id.to_owned(),
        group: "typescript".to_owned(),
        what: what.to_owned(),
        platforms: vec![Platform::Linux],
        command: command.iter().map(|word| (*word).to_owned()).collect(),
        reading,
        package: None,
        config: None,
        covers: None,
        lane: None,
        needs: Vec::new(),
        setup,
        after: Vec::new(),
        directory: None,
        env: BTreeMap::new(),
        output: None,
        filter: None,
        skips: Vec::new(),
        skips_from: None,
        timeout: None,
        budget: None,
        weight: BTreeMap::new(),
        weighed: None,
    }
}

/// The set-up step that installs the browsers' system packages, as the plan file holds it.
fn expected_system_packages_step() -> StepDef {
    linux_typescript_step(
        SYSTEM_PACKAGES,
        "the system packages that the browsers of the end-to-end tests need, installed under a deadline",
        &[
            "bash",
            "scripts/apt-install.sh",
            "--deadline",
            "1800",
            "--names-from",
            "scripts/playwright-system-packages.sh",
        ],
        ReadingKind::Exit,
        true,
    )
}

/// The set-up step that installs the browsers, as the plan file holds it.
fn expected_browsers_step() -> StepDef {
    linux_typescript_step(
        BROWSERS,
        "the browsers that the end-to-end tests drive",
        &[
            "pnpm",
            "--dir",
            "apps/companion",
            "exec",
            "playwright",
            "install",
            "chromium",
            "webkit",
        ],
        ReadingKind::Exit,
        true,
    )
}

/// The Playwright step, as the plan file holds it.
fn expected_playwright_step(id: &str, engine: &str) -> StepDef {
    let project = format!("--project={engine}");
    let mut step = linux_typescript_step(
        id,
        &format!(
            "apps/companion's end-to-end tests in {engine}, run through the package's wrapper that builds and serves both bundles"
        ),
        &[
            "pnpm",
            "--dir",
            "apps/companion",
            "run",
            "e2e",
            "--reporter=list,json",
            &project,
        ],
        ReadingKind::Playwright,
        false,
    );
    step.package = Some(PACKAGE.to_owned());
    step.covers = Some(vec![END_TO_END_FILES.to_owned()]);
    step.after = vec![SYSTEM_PACKAGES.to_owned(), BROWSERS.to_owned()];
    step.env = BTreeMap::from([(
        "PLAYWRIGHT_JSON_OUTPUT_FILE".to_owned(),
        "{output}".to_owned(),
    )]);
    step.output = Some(format!(
        "{{evidence}}/conformance/playwright/apps-companion-{engine}.json"
    ));
    step
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: core's
/// plan runs the companion's end-to-end tests in one Playwright step of the TypeScript group, on
/// Linux only, which covers the folder of those tests, comes after the two steps that install the
/// browsers, and states no time of its own. The step is compared whole, so a changed directory,
/// package, cover, description or any other field fails here.
#[test]
fn the_plan_runs_the_companions_end_to_end_tests_in_one_playwright_step_for_each_engine_on_linux() {
    let plan = core_plan();
    let found = playwright_definitions(&plan);
    assert_eq!(
        found
            .iter()
            .map(|step| step.id.as_str())
            .collect::<Vec<_>>(),
        END_TO_END.map(|(id, _)| id)
    );
    for (step, (id, engine)) in found.iter().zip(END_TO_END) {
        // The weight and the run that gave it are the plan's to refresh: they are held by the cases of
        // the cut, and everything else of the step is compared here.
        let mut expected = expected_playwright_step(id, engine);
        expected.weight.clone_from(&step.weight);
        expected.weighed.clone_from(&step.weighed);
        assert_eq!(*step, &expected, "{id}");
    }
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: the two
/// set-up steps and then the Playwright step stand right after the companion's unit step, in the
/// order that the Playwright step's `after` names them.
#[test]
fn the_two_setup_steps_and_the_playwright_step_follow_the_companions_unit_step() {
    let plan = core_plan();
    let ids: Vec<&str> = plan.steps.iter().map(|step| step.id.as_str()).collect();
    let Some(at) = ids.iter().position(|id| *id == UNIT) else {
        panic!("core's plan has no step `{UNIT}`");
    };
    let next: Vec<&str> = ids.iter().skip(at + 1).take(3).copied().collect();
    let [(chromium, _), (webkit, _)] = END_TO_END;
    let next: Vec<&str> = next
        .into_iter()
        .chain(ids.iter().skip(at + 4).take(1).copied())
        .collect();
    assert_eq!(next, [SYSTEM_PACKAGES, BROWSERS, chromium, webkit]);
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: the
/// browsers' system packages are installed by a set-up step on Linux through the script that puts
/// every call that reaches the network under a deadline, from the list that the browsers' own dry run
/// prints. The step is compared whole.
#[test]
fn the_system_packages_of_the_browsers_are_installed_through_the_bounded_script() {
    let plan = core_plan();
    let Some(step) = definition(&plan, SYSTEM_PACKAGES) else {
        panic!("core's plan has no step `{SYSTEM_PACKAGES}`");
    };
    assert_eq!(step, &expected_system_packages_step());
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: the
/// browsers are installed by a set-up step on Linux with their own install command, and no command
/// of the plan asks for the system packages with `--with-deps` or with `install-deps`, which run
/// apt with no bound. The step is compared whole.
#[test]
fn the_browsers_are_installed_by_a_setup_step_and_no_command_installs_with_deps() {
    let plan = core_plan();
    let Some(step) = definition(&plan, BROWSERS) else {
        panic!("core's plan has no step `{BROWSERS}`");
    };
    assert_eq!(step, &expected_browsers_step());
    for other in &plan.steps {
        assert!(
            !other
                .command
                .iter()
                .any(|word| word.contains("--with-deps") || word.contains("install-deps")),
            "step `{}` installs system packages with no bound",
            other.id
        );
    }
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: the
/// Playwright step runs the companion's own wrapper, which builds and serves both bundles and then
/// runs Playwright, with the JSON reporter beside the list reporter, and writes its report beside the
/// unit step's.
#[test]
fn the_playwright_steps_run_the_wrapper_and_write_their_reports_beside_the_unit_report() {
    let plan = core_plan();
    let found = playwright_definitions(&plan);
    assert_eq!(found.len(), 2, "{found:?}");
    for (step, (_, engine)) in found.iter().zip(END_TO_END) {
        assert_eq!(
            step.command,
            [
                "pnpm",
                "--dir",
                "apps/companion",
                "run",
                "e2e",
                "--reporter=list,json",
                &format!("--project={engine}"),
            ]
        );
        assert_eq!(
            step.env,
            BTreeMap::from([(
                "PLAYWRIGHT_JSON_OUTPUT_FILE".to_owned(),
                "{output}".to_owned()
            )])
        );
        assert_eq!(
            step.output.as_deref(),
            Some(
                format!("{{evidence}}/conformance/playwright/apps-companion-{engine}.json")
                    .as_str()
            )
        );
        assert!(step.needs.is_empty(), "{step:?}");
    }
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: neither
/// the Playwright step nor the steps that install the browsers name a `timeout` or a `budget`: a kill
/// of the step's process group would leave the browsers, which Playwright starts in sessions of their
/// own, so the report's own time limit bounds them.
#[test]
fn the_playwright_step_and_its_setup_steps_name_neither_a_timeout_nor_a_budget() {
    let plan = core_plan();
    let found = playwright_definitions(&plan);
    assert_eq!(found.len(), 2, "{found:?}");
    for id in [SYSTEM_PACKAGES, BROWSERS, END_TO_END[0].0, END_TO_END[1].0] {
        let Some(step) = definition(&plan, id) else {
            panic!("core's plan has no step `{id}`");
        };
        assert_eq!(step.timeout, None, "{id}");
        assert_eq!(step.budget, None, "{id}");
    }
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: no lane
/// of core's plan names a file of the companion's end-to-end folder, since a lane shows its files as
/// not built whatever step covers them.
#[test]
fn no_lane_names_a_file_of_the_companions_end_to_end_folder() {
    let plan = core_plan();
    let specs = files_below("apps/companion/e2e", &[".spec.ts"]);
    assert!(!specs.is_empty(), "the folder holds no spec file");
    for lane in &plan.lanes {
        let named: Vec<&String> = specs
            .iter()
            .filter(|file| plan::matches(&lane.files, file))
            .collect();
        assert!(
            named.is_empty(),
            "the lane `{}` names {} end-to-end test files",
            lane.files,
            named.len()
        );
    }
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: the
/// companion's unit step covers its `test` folder, which is all that its configuration runs.
#[test]
fn the_unit_step_covers_the_companions_test_folder() {
    let plan = core_plan();
    let Some(step) = definition(&plan, UNIT) else {
        panic!("core's plan has no step `{UNIT}`");
    };
    assert_eq!(step.covers, Some(vec![UNIT_FILES.to_owned()]));
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: every
/// spec file of the companion's end-to-end folder is covered by the Playwright step and by no unit
/// step, and every unit test file of its `test` folder by the unit step and not by the Playwright
/// step.
#[test]
fn each_spec_file_is_covered_by_the_playwright_step_alone_and_each_test_file_by_the_unit_step() {
    let plan = core_plan();
    let specs = files_below("apps/companion/e2e", &[".spec.ts"]);
    let tests = files_below("apps/companion/test", &[".test.ts", ".test.tsx"]);
    assert!(
        !specs.is_empty() && !tests.is_empty(),
        "{} specs, {} tests",
        specs.len(),
        tests.len()
    );
    for file in &specs {
        assert_eq!(
            covering(&plan, file),
            END_TO_END.map(|(id, _)| id),
            "{file}"
        );
    }
    for file in &tests {
        assert_eq!(covering(&plan, file), [UNIT], "{file}");
    }
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: two
/// end-to-end tests that the Playwright step of core's plan reported as passed read passed in a
/// result, each with the number of that step, which here is the second.
#[test]
fn an_end_to_end_test_the_playwright_step_reported_passed_reads_passed_with_its_number() {
    let plan = core_plan();
    let steps = linux_typescript(&plan);
    let playwright: Vec<&Step> = steps
        .iter()
        .filter(|step| matches!(step.reading, Reading::Playwright { .. }))
        .collect();
    assert_eq!(
        playwright.len(),
        2,
        "{:?}",
        steps.iter().map(|step| &step.id).collect::<Vec<_>>()
    );
    let Some(unit) = steps.iter().find(|step| step.id == UNIT) else {
        panic!("a Linux run of the TypeScript group holds no step `{UNIT}`");
    };
    let typed = typed_end_to_end_tests();
    assert_eq!(typed.len(), 2, "the folder holds a spec file at least");
    let document = reported_by_playwright(core_plan(), unit, playwright[0], &typed);
    let tests = &document.identifiers[ROW].tests;
    assert_eq!(tests.len(), 2, "{tests:?}");
    for (test, typed) in tests.iter().zip(&typed) {
        assert!(test.test.contains(&typed.file), "{test:?}");
        assert_eq!(test.outcome, Outcome::Passed, "{test:?}");
        assert_eq!(
            test.runs.iter().map(|run| run.step).collect::<Vec<_>>(),
            [2],
            "{test:?}"
        );
    }
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: the
/// command that reproduces an end-to-end test is the Playwright step's own wrapper words with the
/// test's project and its file and line, and says that the wrapper may run more than the test; it is
/// never a bare `playwright test`, which would need the servers that the wrapper starts.
#[test]
fn an_end_to_end_test_is_reproduced_by_the_wrapper_with_its_project_and_file() {
    let plan = core_plan();
    let steps = linux_typescript(&plan);
    let playwright: Vec<&Step> = steps
        .iter()
        .filter(|step| matches!(step.reading, Reading::Playwright { .. }))
        .collect();
    assert_eq!(
        playwright.len(),
        2,
        "{:?}",
        steps.iter().map(|step| &step.id).collect::<Vec<_>>()
    );
    let Some(unit) = steps.iter().find(|step| step.id == UNIT) else {
        panic!("a Linux run of the TypeScript group holds no step `{UNIT}`");
    };
    let typed = typed_end_to_end_tests();
    assert_eq!(typed.len(), 2, "the folder holds a spec file at least");
    let document = reported_by_playwright(core_plan(), unit, playwright[0], &typed);
    let tests = &document.identifiers[ROW].tests;
    assert_eq!(tests.len(), 2, "{tests:?}");
    for (test, typed) in tests.iter().zip(&typed) {
        let command = test.command.as_deref().unwrap_or_default();
        let (note, rest) = note_and_command(command);
        assert!(
            note.is_some_and(|note| note.contains("may run more than this case")),
            "{command}"
        );
        let relative = typed
            .file
            .strip_prefix("apps/companion/")
            .unwrap_or(&typed.file)
            .replace('.', "\\.");
        assert_eq!(
            rest,
            format!(
                "pnpm --dir apps/companion run e2e --project={} '(^|/){relative}$:{}'",
                typed.project, typed.line
            )
        );
        assert!(!rest.contains("playwright test"), "{rest}");
    }
}

/// The text of the plan's `[[group_absent]]` entry of the TypeScript group for `platform`.
fn typescript_absence(plan: &Plan, platform: Platform) -> Option<String> {
    plan.group_absent
        .iter()
        .find(|absent| absent.group == "typescript" && absent.platform == platform)
        .map(|absent| absent.reason.clone())
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: a keyed
/// end-to-end test that no step of a macOS run covers is not run, with the whole text that says
/// where the companion's end-to-end tests and the unit tests run, and on a Windows run with the
/// Windows text.
#[test]
fn an_end_to_end_test_no_step_covers_reads_not_run_with_the_text_of_its_platform() {
    let plan = core_plan();
    let macos = typescript_absence(&plan, Platform::MacOs);
    assert_eq!(macos.as_deref(), Some(MACOS_REASON));
    let windows = typescript_absence(&plan, Platform::Windows);
    assert_eq!(windows.as_deref(), Some(WINDOWS_REASON));
    let typed = typed_end_to_end_tests();
    assert_eq!(typed.len(), 2, "the folder holds a spec file at least");
    for (platform, text) in [
        (Platform::MacOs, MACOS_REASON),
        (Platform::Windows, WINDOWS_REASON),
    ] {
        let document = assembled(core_plan(), platform, &typed[..1], &[]);
        let tests = &document.identifiers[ROW].tests;
        assert_eq!(tests.len(), 1, "{platform:?} {tests:?}");
        assert_eq!(tests[0].outcome, Outcome::NotRun, "{platform:?} {tests:?}");
        assert_eq!(
            tests[0].reason.as_deref(),
            Some(text),
            "{platform:?} {tests:?}"
        );
    }
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: a keyed
/// unit test of each TypeScript package on a macOS run that executed no step, as a part of the run
/// that holds none of the group's steps does, is not run, with the same whole text as an end-to-end
/// test, which says that the unit tests run in the part that holds their step.
#[test]
fn a_unit_test_on_a_macos_run_with_no_executed_step_reads_not_run_with_the_whole_text() {
    for package in UNIT_PACKAGES {
        let folder = format!("{package}/test");
        let files = files_below(&folder, &[".test.ts", ".test.tsx"]);
        let Some(file) = files.first() else {
            panic!("the folder `{folder}` holds no unit test file");
        };
        let typed = [Typed {
            package,
            file: file.clone(),
            line: 7,
            title: "unit",
            project: "",
        }];
        let document = assembled(core_plan(), Platform::MacOs, &typed, &[]);
        let tests = &document.identifiers[ROW].tests;
        assert_eq!(tests.len(), 1, "{package} {tests:?}");
        assert_eq!(tests[0].outcome, Outcome::NotRun, "{package} {tests:?}");
        assert_eq!(
            tests[0].reason.as_deref(),
            Some(MACOS_REASON),
            "{package} {tests:?}"
        );
    }
}
