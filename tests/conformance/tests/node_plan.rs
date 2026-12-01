//! The plan file's `node` reading: the reporter module that a step names with `{node_reporter}`,
//! the two reporter options it must write in the `=` form, and the keys the step takes.

use std::path::Path;

use kr_conformance::plan::{Platform, Reading, Step};
use kr_conformance::plan_file::{Plan, Values};

const HEAD: &str = "repository = 'planted'
groups = ['typescript']
[rust]
manifests = []
[ignored_runs]
held = false
[typescript]
packages = ['pkg']
compiler_from = []
skip_directories = []
[unrun]
bench = 'b'
typescript = 't'
";

/// The two options that name the tool's reporter and the file it writes, in the form that the
/// loader reads.
const REPORTING: &str = "'--test-reporter={node_reporter}', '--test-reporter-destination={output}'";

/// A repository of its own: `pkg/a.test.mjs` and `pkg/setup.mjs` are in its index, `pkg/b.test.mjs`
/// is not.
fn repository() -> tempfile::TempDir {
    let directory = tempfile::tempdir().expect("a directory");
    let root = directory.path();
    std::fs::write(root.join("Cargo.toml"), "").expect("a manifest");
    std::fs::create_dir(root.join("pkg")).expect("a package");
    for name in ["a.test.mjs", "b.test.mjs", "setup.mjs"] {
        std::fs::write(root.join("pkg").join(name), "").expect("a file");
    }
    git(root, &["init", "-q"]);
    git(
        root,
        &["add", "Cargo.toml", "pkg/a.test.mjs", "pkg/setup.mjs"],
    );
    directory
}

/// Runs `git` in `root`.
fn git(root: &Path, arguments: &[&str]) {
    let status = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(arguments)
        .status()
        .expect("git runs");
    assert!(status.success(), "git {arguments:?}: {status}");
}

/// A plan with one step that reads Node's report: the words of its command after `node --test`,
/// further keys, and what comes before the step.
fn plan_with(before: &str, words: &str, extra: &str) -> String {
    format!(
        "{HEAD}{before}[[step]]
id = 'unit'
group = 'typescript'
what = 'the package tests'
platforms = ['linux']
reading = 'node'
package = 'pkg'
output = '{{evidence}}/conformance/unit.jsonl'
command = ['node', '--test', {words}]
{extra}"
    )
}

fn plan(words: &str, extra: &str) -> String {
    plan_with("", words, extra)
}

/// The steps that the plan holds on Linux, or why it was refused.
fn steps_of(text: &str) -> Result<Vec<Step>, String> {
    let repository = repository();
    let plan = Plan::parse(text, repository.path()).map_err(|refusal| refusal.0)?;
    Ok(plan.steps(
        Platform::Linux,
        &["typescript".to_owned()],
        &Values {
            evidence: "/tmp/e",
            root: "/tmp/r",
            scratch: "/tmp/s",
        },
        None,
    ))
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: a step
/// that reads Node's report and names the tool's reporter and its destination in the `=` form loads;
/// `{node_reporter}` stands for the module in the run's scratch directory and `{output}` for the
/// step's output, and the step's words that hold them are the step's placeholder words.
#[test]
fn a_node_step_that_names_the_reporter_and_the_destination_in_the_equals_form_loads() {
    let steps = steps_of(&plan(&format!("{REPORTING}, 'pkg/a.test.mjs'"), ""));
    assert!(steps.is_ok(), "{:?}", steps.as_ref().err());
    let step = &steps.expect("a plan")[0];
    assert_eq!(
        step.command,
        [
            "node",
            "--test",
            "--test-reporter=/tmp/s/node-reporter.mjs",
            "--test-reporter-destination=/tmp/e/conformance/unit.jsonl",
            "pkg/a.test.mjs"
        ]
    );
    assert_eq!(step.placeholder_words, [2, 3]);
    assert_eq!(
        step.reading,
        Reading::Node {
            directory: "pkg".to_owned(),
            covers: vec!["pkg/**".to_owned()]
        }
    );
}

/// KR-REQ-29.01: a step that reads Node's report takes `covers` for the files whose tests it runs, and
/// a `directory` its files are looked up in, and its own variables.
#[test]
fn a_node_step_takes_covers_a_directory_and_variables() {
    let steps = steps_of(&plan(
        &format!("{REPORTING}, 'a.test.mjs'"),
        "directory = 'pkg'\ncovers = ['pkg/a.test.mjs']\nenv = { FIXED = 'one' }\n",
    ));
    assert!(steps.is_ok(), "{:?}", steps.as_ref().err());
    let step = &steps.expect("a plan")[0];
    assert_eq!(step.directory, "pkg");
    assert_eq!(step.env, [("FIXED".to_owned(), "one".to_owned())]);
    assert_eq!(
        step.reading,
        Reading::Node {
            directory: "pkg".to_owned(),
            covers: vec!["pkg/a.test.mjs".to_owned()]
        }
    );
}

/// KR-REQ-29.01: `{node_reporter}` is a placeholder of a node step's command words and of nothing
/// else: the plan's `[env]`, a variable of a step and a command of a step that reads another way
/// refuse it, with a reason that says where it belongs.
#[test]
fn node_reporter_is_a_placeholder_of_a_node_steps_command_words_only() {
    let own = format!("{REPORTING}, 'pkg/a.test.mjs'");
    for (what, text) in [
        (
            "the plan's [env]",
            plan_with("[env]\nHERE = '{node_reporter}'\n", &own, ""),
        ),
        (
            "a variable of the step",
            plan(&own, "env = { HERE = '{node_reporter}' }\n"),
        ),
        (
            "a vitest step's command",
            plan("'--test-name-pattern=x'", "")
                .replace("reading = 'node'", "reading = 'vitest'")
                .replace("'node', '--test', ", "'pnpm', '{node_reporter}', "),
        ),
    ] {
        let refusal = steps_of(&text).expect_err(what);
        assert!(
            refusal.contains("`{node_reporter}`") && refusal.contains("command"),
            "{what}: {refusal}"
        );
    }
}

/// KR-REQ-29.01: a step that reads Node's report and does not name the reporter, or does not name
/// where it writes, is refused, and so is a step that names either twice or writes either as two
/// words; each refusal names the form to write.
#[test]
fn a_node_step_with_no_reporter_or_destination_or_a_second_or_a_split_one_is_refused() {
    let reporter = "'--test-reporter={node_reporter}'";
    let destination = "'--test-reporter-destination={output}'";
    for (what, words, says) in [
        (
            "no reporter",
            format!("{destination}, 'pkg/a.test.mjs'"),
            "--test-reporter={node_reporter}",
        ),
        (
            "no destination",
            format!("{reporter}, 'pkg/a.test.mjs'"),
            "--test-reporter-destination={output}",
        ),
        (
            "a reporter that is not the tool's",
            format!("'--test-reporter=spec', {destination}, 'pkg/a.test.mjs'"),
            "--test-reporter={node_reporter}",
        ),
        (
            "a destination that is not the tool's",
            format!("{reporter}, '--test-reporter-destination=/tmp/x', 'pkg/a.test.mjs'"),
            "--test-reporter-destination={output}",
        ),
        (
            "a second reporter",
            format!("{reporter}, '--test-reporter=spec', {destination}, 'pkg/a.test.mjs'"),
            "once",
        ),
        (
            "a second destination",
            format!("{reporter}, {destination}, {destination}, 'pkg/a.test.mjs'"),
            "once",
        ),
        (
            "a reporter in two words",
            format!("'--test-reporter', '{{node_reporter}}', {destination}, 'pkg/a.test.mjs'"),
            "`=` form",
        ),
        (
            "a destination in two words",
            format!("{reporter}, '--test-reporter-destination', '{{output}}', 'pkg/a.test.mjs'"),
            "`=` form",
        ),
    ] {
        let refusal = steps_of(&plan(&words, "")).expect_err(what);
        assert!(refusal.contains("step `unit`"), "{what}: {refusal}");
        assert!(refusal.contains(says), "{what}: {refusal}");
    }
}

/// KR-REQ-29.01: the tracked-script rule still reads a node step's test files: a file that the
/// index does not hold is refused, one that it holds loads, and the reporter's words are no files.
#[test]
fn a_node_step_still_refuses_a_test_file_that_the_index_does_not_hold() {
    let refusal = steps_of(&plan(&format!("{REPORTING}, 'pkg/b.test.mjs'"), ""))
        .expect_err("an untracked file");
    assert!(
        refusal.contains("pkg/b.test.mjs") && refusal.contains("is not a tracked file"),
        "{refusal}"
    );
    let loads = steps_of(&plan(
        &format!("{REPORTING}, '--import=./pkg/setup.mjs', 'pkg/a.test.mjs'"),
        "",
    ));
    assert!(loads.is_ok(), "{:?}", loads.err());
}

/// KR-REQ-29.01: a step that reads Node's report takes a `package` and no `lane`, and no `config`,
/// since the step's own command names what it runs with; and `covers` is taken by the readings of a
/// package's tests, which the refusal for a step that is none says.
#[test]
fn a_node_step_takes_a_package_and_covers_and_no_config_or_lane() {
    let own = format!("{REPORTING}, 'pkg/a.test.mjs'");
    let refused = |text: String, says: &str| {
        let refusal = steps_of(&text).expect_err(says);
        assert!(refusal.contains(says), "{says}: {refusal}");
    };
    refused(
        plan(&own, "").replace("package = 'pkg'\n", ""),
        "reads node",
    );
    refused(plan(&own, "lane = 'junit'\n"), "reads node");
    refused(plan(&own, "config = 'node.config.mjs'\n"), "`config`");
    refused(plan(&own, "covers = []\n"), "`covers`");
    let exit = plan("'pkg/a.test.mjs'", "covers = ['pkg/**']\n")
        .replace("reading = 'node'", "reading = 'exit'")
        .replace("output = '{evidence}/conformance/unit.jsonl'\n", "")
        .replace("package = 'pkg'\n", "");
    let refusal = steps_of(&exit).expect_err("a step that reads only its exit");
    assert!(
        refusal.contains("vitest, playwright or node reading takes `covers`"),
        "{refusal}"
    );
}

/// KR-REQ-29.01: a step that reads Node's report runs `node` itself, since the command of each test
/// starts with the step's program: a step that runs it through another program, and so does not
/// read as a node command whose test files are checked, is refused.
#[test]
fn a_node_step_whose_program_is_not_node_is_refused() {
    let own = format!("{REPORTING}, 'pkg/a.test.mjs'");
    for program in ["pnpm", "bash", "python3", "cargo"] {
        let text =
            plan(&own, "").replace("command = ['node',", &format!("command = ['{program}',"));
        let refusal = steps_of(&text).expect_err(program);
        assert!(
            refusal.contains("step `unit`")
                && refusal.contains(&format!("runs `{program}`"))
                && refusal.contains("a node step runs `node`"),
            "{program}: {refusal}"
        );
    }
}

/// KR-REQ-29.01: a step that reads Node's report holds no `--`, whichever side of it the reporter's
/// options and the test files stand on: the command of a test puts its name pattern among the
/// options, where a `--` would turn the pattern into a file.
#[test]
fn a_node_step_that_holds_a_double_dash_is_refused() {
    for (what, words) in [
        (
            "the files after it",
            format!("{REPORTING}, '--', 'pkg/a.test.mjs'"),
        ),
        (
            "the reporter's options after it",
            format!("'--', {REPORTING}, 'pkg/a.test.mjs'"),
        ),
    ] {
        let refusal = steps_of(&plan(&words, "")).expect_err(what);
        assert!(
            refusal.contains("step `unit`") && refusal.contains("holds `--`"),
            "{what}: {refusal}"
        );
    }
}
