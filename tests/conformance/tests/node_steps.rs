//! A run of a step that reads Node's report: the tool writes its reporter module to the run's scratch
//! directory, the step runs `node --test` with it, and the result holds a record for each keyed test
//! with the step's number and the command that runs it again. Each case runs `node` over the files
//! of the tree `node-run`, copied into a Git repository, and waits for its end.
//!
//! The cases are ignored: they read JavaScript with the packages' own compiler, which
//! `pnpm install --frozen-lockfile` installs, and they run the report's own entry point, whose code
//! ends a step's processes when a time limit or a signal says so, so they run where such code may.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::Command;

use kr_conformance::evidence;
use kr_conformance::plan::Platform;
use kr_conformance::plan_file::Plan;
use kr_conformance::report::{self, Document, Options, Outcome, TestRecord};

const ROW: &str = "KR-REQ-05.01";

fn git(root: &Path, arguments: &[&str]) {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(arguments)
        .output()
        .expect("git runs");
    assert!(
        output.status.success(),
        "git {arguments:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn copy_into(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).expect("a directory");
    for entry in std::fs::read_dir(from).expect("the fixture") {
        let entry = entry.expect("an entry");
        let target = to.join(entry.file_name());
        if entry.file_type().expect("a type").is_dir() {
            copy_into(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), &target).expect("a file");
        }
    }
}

/// What a run left: the result, the directory that the run's scratch directory was made in, and the
/// evidence directory.
struct Ran {
    document: Document,
    base: tempfile::TempDir,
    _evidence: tempfile::TempDir,
}

/// A run of the tree `node-run` whose step runs the file `file` of the package.
fn run_over(file: &str) -> Ran {
    let directory = tempfile::tempdir().expect("a directory");
    let root = directory.path().canonicalize().expect("the copy's root");
    copy_into(
        &Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join("node-run"),
        &root,
    );
    let plan_path = root.join("conformance").join("plan.toml");
    let text = std::fs::read_to_string(&plan_path).expect("the fixture's plan");
    std::fs::write(
        &plan_path,
        text.replace("'units.test.mjs'", &format!("'{file}'")),
    )
    .expect("the plan");
    git(&root, &["init", "-q"]);
    git(&root, &["add", "-A"]);
    let evidence = tempfile::Builder::new()
        .prefix("kr-conformance-evidence.")
        .tempdir()
        .expect("an evidence directory");
    let base = tempfile::tempdir().expect("a directory for the runner");
    let compiler = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("apps")
        .join("companion");
    let plan = Plan::load(&root, None).unwrap_or_else(|refusal| panic!("{refusal}"));
    let options = Options {
        root: root.clone(),
        evidence: evidence::check_directory(evidence.path())
            .expect("inside the temporary directory"),
        selection: Some(vec!["typescript".to_owned()]),
        all_terminals: false,
        platform: Platform::current(),
        plan,
        typescript_compiler: Some(compiler),
        applications: None,
        environment: Vec::new(),
        lister: PathBuf::from(env!("CARGO_BIN_EXE_kr-conformance")),
        part: None,
        tool_release: None,
        tool_source: None,
        runner_base: base.path().to_path_buf(),
    };
    let document =
        report::run(&options, &mut |_| {}).unwrap_or_else(|stopped| panic!("{stopped:?}"));
    Ran {
        document,
        base,
        _evidence: evidence,
    }
}

/// The path of the reporter module that the step ran with, read from the command the record shows.
fn reporter_of(document: &Document) -> PathBuf {
    let command = &document.steps[0].command;
    let after = command
        .split("--test-reporter=")
        .nth(1)
        .unwrap_or_else(|| panic!("the command names the reporter: {command}"));
    let path: String = after
        .chars()
        .take_while(|letter| !letter.is_whitespace() && *letter != '\'')
        .collect();
    PathBuf::from(path)
}

/// The names that the directory `base` holds that are scratch directories of a run.
fn scratch_entries(base: &Path) -> Vec<String> {
    std::fs::read_dir(base)
        .expect("the runner's directory")
        .map(|entry| {
            entry
                .expect("an entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .filter(|name| name.starts_with("kr-conformance-scratch-"))
        .collect()
}

/// The record of the keyed test whose name ends with `title`.
fn record<'d>(document: &'d Document, title: &str) -> &'d TestRecord {
    let found: Vec<&TestRecord> = document.identifiers[ROW]
        .tests
        .iter()
        .filter(|test| test.test.ends_with(title))
        .collect();
    assert_eq!(found.len(), 1, "{title}: {:?}", document.identifiers[ROW]);
    found[0]
}

fn reason_of(test: &TestRecord) -> &str {
    test.reason.as_deref().unwrap_or_default()
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: a step
/// that reads Node's report gives each keyed test a record of the step's number, as the report
/// reads its outcome (a declared skip and a failing to-do test read ignored), with the command that
/// runs that one test again; and the reporter module that the step ran with was in the run's scratch
/// directory, which is gone when the run ends.
#[test]
#[ignore = "reads JavaScript with the packages' own compiler, which `pnpm install --frozen-lockfile` installs, and runs the report's entry point"]
fn a_node_step_gives_each_keyed_test_a_record_and_the_command_that_runs_it() {
    let ran = run_over("units.test.mjs");
    let document = &ran.document;
    assert!(document.steps[0].error.is_none(), "{:?}", document.steps[0]);
    let passes = record(document, "passes");
    assert_eq!(passes.outcome, Outcome::Passed);
    assert_eq!(
        passes.runs.iter().map(|run| run.step).collect::<Vec<_>>(),
        [1]
    );
    assert_eq!(
        passes.command.as_deref(),
        Some("cd web && node --test '--test-name-pattern=^passes$' units.test.mjs")
    );
    let skipped = record(document, "is skipped");
    assert_eq!(skipped.outcome, Outcome::Ignored);
    assert_eq!(reason_of(skipped), "later");
    let todo = record(document, "is a to-do that fails");
    assert_eq!(todo.outcome, Outcome::Ignored);
    assert_eq!(reason_of(todo), "todo");
    let nested = record(document, "a suite > has a test");
    assert_eq!(nested.outcome, Outcome::Passed);
    assert!(
        nested
            .command
            .as_deref()
            .is_some_and(|command| command.contains("'--test-name-pattern=^a suite has a test$'")),
        "{:?}",
        nested.command
    );
    assert!(document.passed(), "{:?}", document.problems);
    // The reporter that the step ran with stood in the run's scratch directory, which is gone now.
    let reporter = reporter_of(document);
    let base = ran
        .base
        .path()
        .canonicalize()
        .expect("the runner's directory");
    assert!(reporter.starts_with(&base), "{}", reporter.display());
    assert_eq!(
        reporter.file_name().and_then(|name| name.to_str()),
        Some("node-reporter.mjs")
    );
    assert!(
        !reporter.exists(),
        "the reporter module is removed when the run ends: {}",
        reporter.display()
    );
    assert!(
        scratch_entries(&base).is_empty(),
        "the scratch directory is removed when the run ends: {:?}",
        scratch_entries(&base)
    );
}

/// KR-REQ-29.01: a suite whose set-up hook failed is an error of the report, so the step is a failed
/// step and the run does not pass, and the keyed test under it reads not run with a reason that says
/// its suite's set-up failed: it is never passed.
#[test]
#[ignore = "reads JavaScript with the packages' own compiler, which `pnpm install --frozen-lockfile` installs, and runs the report's entry point"]
fn a_node_step_whose_suite_set_up_failed_is_a_failed_step_and_its_test_is_not_run() {
    let ran = run_over("hooks.test.mjs");
    let document = &ran.document;
    let error = document.steps[0].error.as_deref().unwrap_or_default();
    assert!(
        error.contains("the set-up failed"),
        "{:?}",
        document.steps[0]
    );
    let child = record(document, "has a child");
    assert_eq!(child.outcome, Outcome::NotRun);
    assert!(reason_of(child).contains("set-up"), "{child:?}");
    assert!(!document.passed());
    // The reporter keeps the first line of what the failure says: the second line of the hook's
    // message stays in the step's log.
    assert!(!error.contains("second line"), "{error}");
}

/// KR-REQ-29.01: a keyed test in a file that the step does not run reads not run, and gets no
/// command, and in particular not the command of another runner.
#[test]
#[ignore = "reads JavaScript with the packages' own compiler, which `pnpm install --frozen-lockfile` installs, and runs the report's entry point"]
fn a_keyed_test_that_no_node_report_holds_is_not_run_and_has_no_command() {
    let ran = run_over("units.test.mjs");
    let unlisted = record(&ran.document, "is in a file that no step runs");
    assert_eq!(unlisted.outcome, Outcome::NotRun);
    assert_eq!(unlisted.command, None, "{unlisted:?}");
}

/// KR-REQ-29.01: an ordinary failing test, which the reporter module writes as a failed test and
/// not as a passed one, reads failed beside a test that passed, and the run does not pass.
#[test]
#[ignore = "reads JavaScript with the packages' own compiler, which `pnpm install --frozen-lockfile` installs, and runs the report's entry point"]
fn a_test_that_threw_reads_failed_beside_one_that_passed() {
    let ran = run_over("fails.test.mjs");
    let document = &ran.document;
    assert_eq!(record(document, "breaks").outcome, Outcome::Failed);
    assert_eq!(record(document, "works beside it").outcome, Outcome::Passed);
    assert!(!document.passed());
}

/// KR-REQ-29.01: a file that throws while it loads, which Node reports as a failed test named by
/// the file with the exit code of its process, is an error of the report that names the file and
/// the exit code, so the step is red and the test the file declares is never passed.
#[test]
#[ignore = "reads JavaScript with the packages' own compiler, which `pnpm install --frozen-lockfile` installs, and runs the report's entry point"]
fn a_file_that_throws_while_it_loads_is_an_error_with_its_exit_code() {
    let ran = run_over("crash.test.mjs");
    let document = &ran.document;
    let error = document.steps[0].error.as_deref().unwrap_or_default();
    assert!(
        error.contains("crash.test.mjs") && error.contains("(exit code 1)"),
        "{:?}",
        document.steps[0]
    );
    assert_ne!(record(document, "never registers").outcome, Outcome::Passed);
    assert!(!document.passed());
}
