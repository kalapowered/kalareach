//! What a run writes about the program that wrote it and the plan it read, and how the program's
//! own options and its `summarize` command behave when the program is started.
//!
//! Each case here starts a program: the report's own binary over a tree of its own, or the
//! assembly of a result, which asks the toolchain for its versions. The decisions that those cases
//! rely on are held without a program in `identities.rs` and `public_summary.rs`; these cases show
//! that the program passes each of them on to the result. The trees are copies of
//! `tests/fixtures/no-root-manifest`, a Cargo workspace per directory, and a tree of one shell
//! script with no Rust; the plan of each runs a script, so the cases are Unix cases.

#![cfg(unix)]

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use kr_conformance::id::{ACCEPTANCE_ROWS, PERFORMANCE_ROWS, SECTIONS};
use kr_conformance::plan::{self, Platform, Step};
use kr_conformance::plan_file::{Plan, Values};
use kr_conformance::public_summary::SCHEMA as SUMMARY_SCHEMA;
use kr_conformance::report::{self, Document, Gathered, Options};
use kr_conformance::run::Executed;
use serde_json::{Value, json};
use tempfile::TempDir;

const BINARY: &str = env!("CARGO_BIN_EXE_kr-conformance");

const RUST_PLAN: &str = "repository = 'identities'
groups = ['rust']

[rust]
manifests = ['first/Cargo.toml', 'second/Cargo.toml']

[ignored_runs]
held = false

[unrun]
bench = 'a benchmark'
typescript = 'no step runs TypeScript'

[[step]]
id = 'check'
group = 'rust'
what = 'the root'
platforms = ['linux', 'macos', 'windows']
reading = 'build'
directory = 'first'
command = ['bash', 'check-root.sh', '{root}']
";

const PLAIN_PLAN: &str = "repository = 'plain'
groups = ['checks']

[rust]
manifests = []

[ignored_runs]
held = false

[unrun]
bench = 'a benchmark'
typescript = 'no step runs TypeScript'

[[step]]
id = 'check'
group = 'checks'
what = 'the script'
platforms = ['linux', 'macos', 'windows']
reading = 'exit'
command = ['bash', 'ok.sh']
";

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

/// A tree to run the report over: a repository named `tree`, in a directory that holds nothing else,
/// so that the program is started beside it with `--root tree`.
struct Tree {
    /// The directory the program is started in.
    case: TempDir,
}

impl Tree {
    fn root(&self) -> PathBuf {
        self.case
            .path()
            .canonicalize()
            .expect("the case's directory")
            .join("tree")
    }

    fn plan_file(&self) -> PathBuf {
        self.root().join("conformance").join("plan.toml")
    }
}

/// Makes the repository `tree` hold the files of `files` and the plan `plan`, and makes every file
/// tracked: the loader reads a plan's scripts through the index.
fn tree_of(plan: &str, files: &[(&str, &str)], fixture: Option<&str>) -> Tree {
    let case = tempfile::tempdir().expect("a directory");
    let root = case
        .path()
        .canonicalize()
        .expect("the case's directory")
        .join("tree");
    match fixture {
        Some(name) => copy_into(
            &Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests")
                .join("fixtures")
                .join(name),
            &root,
        ),
        None => std::fs::create_dir_all(&root).expect("the repository"),
    }
    std::fs::create_dir_all(root.join("conformance")).expect("a directory");
    std::fs::write(root.join("conformance").join("plan.toml"), plan).expect("the plan");
    for (path, text) in files {
        std::fs::write(root.join(path), text).expect("a script");
    }
    git(&root, &["init", "-q"]);
    git(&root, &["add", "-A"]);
    Tree { case }
}

/// Two Cargo workspaces and a plan whose one step runs a script in the first.
fn rust_tree() -> Tree {
    tree_of(
        RUST_PLAN,
        &[(
            "first/check-root.sh",
            "test -f \"$1/first/check-root.sh\"\n",
        )],
        Some("no-root-manifest"),
    )
}

/// A repository with one script, no Rust and no `cargo` step.
fn plain_tree() -> Tree {
    tree_of(PLAIN_PLAN, &[("ok.sh", "exit 0\n")], None)
}

/// What a start of `run` over a tree left.
struct Ran {
    output: Output,
    evidence: TempDir,
    /// The temporary directory the program ran with. It holds the evidence directory and the
    /// program's own runner folder, so that the case removes both, whether it passes or fails.
    _temporary: TempDir,
}

impl Ran {
    fn stderr(&self) -> String {
        String::from_utf8_lossy(&self.output.stderr).into_owned()
    }

    fn texts(&self) -> String {
        format!(
            "{}{}",
            String::from_utf8_lossy(&self.output.stdout),
            self.stderr()
        )
    }

    fn result_file(&self) -> PathBuf {
        report::result_path(self.evidence.path())
    }

    /// The result, as JSON, of a run that ended with the exit status 0.
    fn result(&self) -> Value {
        assert_eq!(self.output.status.code(), Some(0), "{}", self.texts());
        let text = std::fs::read_to_string(self.result_file()).expect("the result file");
        serde_json::from_str(&text).expect("the result is JSON")
    }
}

/// Starts `run` over `tree` with `extra` after the options every start has.
fn run_over(tree: &Tree, extra: &[&str]) -> Ran {
    let temporary = tempfile::Builder::new()
        .prefix("kr-conformance-temporary.")
        .tempdir()
        .expect("a temporary directory");
    let evidence = tempfile::Builder::new()
        .prefix("kr-conformance-evidence.")
        .tempdir_in(temporary.path())
        .expect("an evidence directory inside the temporary directory");
    let output = Command::new(BINARY)
        .current_dir(tree.case.path())
        .env("TMPDIR", temporary.path())
        .args(["run", "--root", "tree", "--evidence"])
        .arg(evidence.path())
        .args(extra)
        .output()
        .expect("the program runs");
    Ran {
        output,
        evidence,
        _temporary: temporary,
    }
}

fn digest(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn keys(value: &Value) -> BTreeSet<&str> {
    value
        .as_object()
        .expect("an object")
        .keys()
        .map(String::as_str)
        .collect()
}

/// Every key path of `value` that ends in a value that is not an object, with `[]` for the members
/// of an array.
fn key_paths(value: &Value) -> BTreeSet<String> {
    fn walk(value: &Value, path: &str, found: &mut BTreeSet<String>) {
        match value {
            Value::Object(map) => {
                for (key, inner) in map {
                    let here = if path.is_empty() {
                        key.clone()
                    } else {
                        format!("{path}.{key}")
                    };
                    walk(inner, &here, found);
                }
            }
            Value::Array(items) => {
                let here = format!("{path}[]");
                if items.is_empty() {
                    found.insert(here.clone());
                }
                for item in items {
                    walk(item, &here, found);
                }
            }
            _ => {
                found.insert(path.to_owned());
            }
        }
    }
    let mut found = BTreeSet::new();
    walk(value, "", &mut found);
    found
}

fn readme() -> String {
    std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("docs/conformance/README.md"),
    )
    .expect("the README")
}

/// The first JSON example of the README's section `heading`.
fn example_of(heading: &str) -> Value {
    let readme = readme();
    let section = readme
        .split("\n## ")
        .find(|section| section.starts_with(&format!("{heading}\n")))
        .unwrap_or_else(|| panic!("the README has a section named {heading}"));
    let start = section
        .find("```json\n")
        .unwrap_or_else(|| panic!("{heading} has a JSON example"))
        + "```json\n".len();
    let end = start
        + section[start..]
            .find("\n```")
            .expect("the example is closed");
    serde_json::from_str(&section[start..end]).expect("the example is JSON")
}

fn repository() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..")
}

/// KR-REQ-29.01, the part about results with exact version identities: a run of a tree that has no
/// tool option records the program's name, its crate's version and its bounds, the plan's path and
/// the digest of the plan file's bytes, the plan's repository, and no release and no source.
#[test]
fn a_run_records_the_tool_and_the_plan_it_read() {
    let tree = rust_tree();
    let result = run_over(&tree, &[]).result();
    let tool = &result["run"]["tool"];
    assert_eq!(tool["name"], json!("kr-conformance"));
    assert_eq!(tool["version"], json!(env!("CARGO_PKG_VERSION")));
    assert_eq!(
        tool["bounds"],
        json!({ "sections": SECTIONS, "acceptance_rows": ACCEPTANCE_ROWS, "performance_rows": PERFORMANCE_ROWS })
    );
    assert!(
        !keys(tool).contains("release") && !keys(tool).contains("source"),
        "no release and no source without the options: {tool}"
    );
    let plan = &result["run"]["plan"];
    assert_eq!(plan["path"], json!("conformance/plan.toml"));
    let bytes = std::fs::read(tree.plan_file()).expect("the plan file");
    assert_eq!(plan["sha256"], json!(digest(&bytes)), "{plan}");
    assert_eq!(result["repository"], json!("identities"));
}

/// KR-REQ-29.01, the repository the result names is the plan's: a plan that names another
/// repository gives another result.
#[test]
fn a_plan_that_names_another_repository_gives_a_result_that_names_it() {
    let result = run_over(&plain_tree(), &[]).result();
    assert_eq!(result["repository"], json!("plain"));
}

/// KR-REQ-29.01: a release the caller declares with `--tool-release` is in the result as given, and
/// no source is.
#[test]
fn a_declared_release_is_in_the_result_as_given() {
    let given = "kalareach-conformance 1.2.3";
    let result = run_over(&rust_tree(), &["--tool-release", given]).result();
    let tool = &result["run"]["tool"];
    assert_eq!(tool["release"], json!(given), "{tool}");
    assert!(!keys(tool).contains("source"), "{tool}");
}

/// KR-REQ-29.01: `--tool-source tree` puts that word in the result, and no release.
#[test]
fn a_declared_tree_is_in_the_result() {
    let result = run_over(&rust_tree(), &["--tool-source", "tree"]).result();
    let tool = &result["run"]["tool"];
    assert_eq!(tool["source"], json!("tree"), "{tool}");
    assert!(!keys(tool).contains("release"), "{tool}");
}

/// KR-REQ-29.01: a release and a tree together are two answers to where the program came from, and
/// the program refuses them with its usage line, runs nothing and writes no result.
#[test]
fn a_release_and_a_tree_together_are_refused_with_the_usage_line() {
    let ran = run_over(
        &rust_tree(),
        &["--tool-release", "1.2.3", "--tool-source", "tree"],
    );
    let stderr = ran.stderr();
    assert_eq!(ran.output.status.code(), Some(2), "{}", ran.texts());
    assert!(stderr.contains("usage: kr-conformance run"), "{stderr}");
    assert!(
        stderr.contains("--tool-release") && stderr.contains("--tool-source"),
        "{stderr}"
    );
    assert!(!ran.result_file().exists(), "a refused start runs nothing");
}

/// KR-REQ-29.01: a source other than `tree` is refused with the usage line, and the reason names
/// the word that is accepted.
#[test]
fn a_source_other_than_tree_is_refused_with_the_usage_line() {
    let ran = run_over(&rust_tree(), &["--tool-source", "release"]);
    let stderr = ran.stderr();
    assert_eq!(ran.output.status.code(), Some(2), "{}", ran.texts());
    assert!(stderr.contains("usage: kr-conformance run"), "{stderr}");
    assert!(
        stderr.contains("--tool-source") && stderr.contains("tree"),
        "{stderr}"
    );
    assert!(!ran.result_file().exists(), "a refused start runs nothing");
}

/// KR-REQ-29.01: an empty release is refused with the usage line.
#[test]
fn an_empty_release_is_refused_with_the_usage_line() {
    let ran = run_over(&rust_tree(), &["--tool-release", ""]);
    let stderr = ran.stderr();
    assert_eq!(ran.output.status.code(), Some(2), "{}", ran.texts());
    assert!(stderr.contains("usage: kr-conformance run"), "{stderr}");
    assert!(
        stderr.contains("--tool-release") && stderr.contains("empty"),
        "{stderr}"
    );
    assert!(!ran.result_file().exists(), "a refused start runs nothing");
}

/// The names of the files in `directory`, in order.
fn names_in(directory: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(directory)
        .expect("the directory")
        .map(|entry| {
            entry
                .expect("an entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    names.sort();
    names
}

/// KR-REQ-29.01: `summarize` without `--out` is refused with its reason and the usage line, and it
/// writes no file: the directory holds the result and nothing else afterwards.
#[test]
fn summarize_without_out_is_refused_with_the_usage_line_and_writes_no_file() {
    let directory = tempfile::tempdir().expect("a directory");
    let result = directory.path().join("result.json");
    std::fs::write(&result, "{}\n").expect("a result file");
    let output = Command::new(BINARY)
        .current_dir(directory.path())
        .args(["summarize", "--result"])
        .arg(&result)
        .output()
        .expect("the program runs");
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert_eq!(output.status.code(), Some(2), "{stderr}");
    assert!(
        stderr.contains("summarize needs --result and --out"),
        "{stderr}"
    );
    assert!(
        stderr.contains("kr-conformance summarize --result"),
        "{stderr}"
    );
    assert_eq!(
        names_in(directory.path()),
        ["result.json"],
        "no file is written"
    );
}

/// KR-REQ-29.01: `summarize` without `--result` is refused with its reason and the usage line, and
/// it writes no file at `--out` and none beside it.
#[test]
fn summarize_without_result_is_refused_with_the_usage_line_and_writes_no_file() {
    let directory = tempfile::tempdir().expect("a directory");
    let out = directory.path().join("summary.json");
    let output = Command::new(BINARY)
        .current_dir(directory.path())
        .args(["summarize", "--out"])
        .arg(&out)
        .output()
        .expect("the program runs");
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert_eq!(output.status.code(), Some(2), "{stderr}");
    assert!(
        stderr.contains("summarize needs --result and --out"),
        "{stderr}"
    );
    assert!(
        stderr.contains("kr-conformance summarize --result"),
        "{stderr}"
    );
    assert!(!out.exists(), "no summary is written");
    assert!(names_in(directory.path()).is_empty(), "no file is written");
}

/// KR-REQ-29.01: `summarize` with neither option is refused with its reason and the usage line.
#[test]
fn summarize_with_no_option_is_refused_with_the_usage_line_and_writes_no_file() {
    let directory = tempfile::tempdir().expect("a directory");
    let output = Command::new(BINARY)
        .current_dir(directory.path())
        .arg("summarize")
        .output()
        .expect("the program runs");
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert_eq!(output.status.code(), Some(2), "{stderr}");
    assert!(
        stderr.contains("summarize needs --result and --out"),
        "{stderr}"
    );
    assert!(
        stderr.contains("kr-conformance summarize --result"),
        "{stderr}"
    );
    assert!(names_in(directory.path()).is_empty(), "no file is written");
}

/// KR-REQ-29.01, the toolchain: a tree with no Rust and no `cargo` step leaves `rustc` and `cargo`
/// out of the result, and records no `node` and no `pnpm` where no step runs them.
#[test]
fn a_tree_with_no_rust_has_no_rustc_and_no_cargo_in_its_result() {
    let result = run_over(&plain_tree(), &[]).result();
    let toolchain = &result["run"]["toolchain"];
    assert!(
        !keys(toolchain).contains("rustc") && !keys(toolchain).contains("cargo"),
        "{toolchain}"
    );
    assert!(
        toolchain["node"].is_null() && toolchain["pnpm"].is_null(),
        "{toolchain}"
    );
}

/// KR-REQ-29.01, the toolchain: a tree with Rust records the compiler's and Cargo's versions.
#[test]
fn a_tree_with_rust_has_rustc_and_cargo_in_its_result() {
    let result = run_over(&rust_tree(), &[]).result();
    let toolchain = &result["run"]["toolchain"];
    let text = |key: &str| toolchain[key].as_str().unwrap_or_default().to_owned();
    assert!(text("rustc").starts_with("rustc "), "{toolchain}");
    assert!(text("cargo").starts_with("cargo "), "{toolchain}");
}

/// The text of the program's version line, as the report records it (it asks the program in the
/// directory of the root that the report was made over), or `None` when it is not installed.
fn version_of(program: &str, directory: &Path) -> Option<String> {
    let output = Command::new(program)
        .arg("--version")
        .current_dir(directory)
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
        .filter(|text| !text.is_empty())
}

fn core_plan() -> Plan {
    Plan::load(&repository(), None).expect("core's plan file")
}

fn ran(step: Step) -> Executed {
    Executed {
        step,
        exit: Some(0),
        seconds: 0,
        log: "conformance/logs/x.log".to_owned(),
        binaries: Vec::new(),
        built: Vec::new(),
        listed: BTreeMap::new(),
        js: None,
        lane: None,
        tools: Vec::new(),
        error: None,
        blocked: None,
        observation: None,
        timed_out: false,
    }
}

/// The result of a run of `part` (the number of the part and the number of parts) of core's plan on
/// `platform`, over `groups`, assembled from the steps of that part.
fn assembled(
    platform: Platform,
    groups: &[String],
    part: Option<(usize, usize)>,
    root: &Path,
) -> Document {
    let plan = core_plan();
    let steps = plan.steps(platform, groups, &Values::evidence("/tmp/e"), None);
    let steps = match part {
        Some(part) => plan::part_of(steps, part),
        None => steps,
    };
    let executed: Vec<Executed> = steps.into_iter().map(ran).collect();
    let options = Options {
        root: root.to_path_buf(),
        evidence: PathBuf::from("/tmp/e"),
        selection: Some(groups.to_vec()),
        all_terminals: false,
        platform,
        plan,
        typescript_compiler: None,
        applications: None,
        lister: PathBuf::from("/tmp/l"),
        environment: Vec::new(),
        part,
        tool_release: None,
        tool_source: None,
        runner_base: PathBuf::new(),
    };
    report::assemble(
        &options,
        groups,
        &kr_conformance::map::Map::default(),
        &executed,
        Gathered::default(),
        "2026-12-01T00:00:00Z".to_owned(),
    )
}

/// KR-REQ-29.01, the toolchain: the run of a part of the macOS plan that holds no `node` and no
/// `pnpm` step still records both, because the decision is taken on the whole selection before the
/// plan is cut into parts.
#[test]
fn a_macos_part_that_holds_no_javascript_step_records_node_and_pnpm() {
    let plan = core_plan();
    let groups = plan.all_groups();
    let steps = plan.steps(Platform::MacOs, &groups, &Values::evidence("/tmp/e"), None);
    let runs_javascript = |step: &Step| {
        matches!(
            step.command.first().map(String::as_str),
            Some("node" | "pnpm")
        )
    };
    let parts = 3;
    let part = (1..=parts)
        .find(|number| {
            !plan::part_of(steps.clone(), (*number, parts))
                .iter()
                .any(runs_javascript)
        })
        .expect("a part of the macOS plan that holds no node or pnpm step");
    let directory = tempfile::tempdir().expect("a directory");
    let document = assembled(
        Platform::MacOs,
        &groups,
        Some((part, parts)),
        directory.path(),
    );
    let node = version_of("node", directory.path());
    assert!(node.is_some(), "node is installed where these cases run");
    assert_eq!(document.run.toolchain.node, node);
    // Where pnpm is installed the record holds its version, and where it is not, neither side does.
    assert_eq!(
        document.run.toolchain.pnpm,
        version_of("pnpm", directory.path())
    );
    assert_eq!(document.run.part, Some(format!("{part}/{parts}")));
}

/// KR-REQ-29.01, the toolchain: a selection of shell-script steps records neither `node` nor
/// `pnpm`, whatever is installed, and a plan with Rust still records the compiler and Cargo.
#[test]
fn a_selection_of_shell_scripts_records_neither_node_nor_pnpm() {
    let directory = tempfile::tempdir().expect("a directory");
    let document = assembled(
        Platform::MacOs,
        &["phones".to_owned()],
        None,
        directory.path(),
    );
    assert_eq!(document.run.toolchain.node, None);
    assert_eq!(document.run.toolchain.pnpm, None);
    assert!(document.run.toolchain.rustc.is_some() && document.run.toolchain.cargo.is_some());
}

/// KR-REQ-29.01: a run followed by `summarize` of its own result, the two programs end to end. The
/// summary names the tree's commit, the plan's digest and the digest of the result file; it is the
/// summary of a passed run; and a second `summarize` into the same file is refused and leaves the
/// first untouched.
#[test]
fn the_summary_of_a_runs_own_result_names_what_the_run_recorded() {
    let tree = rust_tree();
    let ran = run_over(&tree, &["--tool-source", "tree"]);
    let result = ran.result();
    let out = ran.evidence.path().join("summary.json");
    let summarize = |out: &Path| {
        Command::new(BINARY)
            .args(["summarize", "--result"])
            .arg(ran.result_file())
            .arg("--out")
            .arg(out)
            .output()
            .expect("the program runs")
    };
    let first = summarize(&out);
    assert_eq!(
        first.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    let text = std::fs::read_to_string(&out).expect("the summary");
    assert!(text.ends_with("}\n"), "pretty JSON with a closing newline");
    let summary: Value = serde_json::from_str(&text).expect("the summary is JSON");
    assert_eq!(summary["schema"], json!(SUMMARY_SCHEMA));
    assert_eq!(summary["repository"], result["repository"]);
    assert_eq!(summary["commit"], result["run"]["commit"]["id"]);
    assert_eq!(summary["tool"]["name"], json!("kr-conformance"));
    assert_eq!(summary["tool"]["source"], json!("tree"));
    assert_eq!(summary["tool"]["release"], Value::Null);
    assert_eq!(summary["plan_sha256"], result["run"]["plan"]["sha256"]);
    assert_eq!(
        summary["result_sha256"],
        json!(digest(
            &std::fs::read(ran.result_file()).expect("the result bytes")
        ))
    );
    assert_eq!(summary["passed"], json!(true));
    assert!(
        !text.contains("conformance/plan.toml") && !text.contains("check-root"),
        "the summary names neither the plan's path nor a step: {text}"
    );
    let second = summarize(&out);
    assert_eq!(second.status.code(), Some(2));
    assert_eq!(
        std::fs::read_to_string(&out).expect("the summary"),
        text,
        "a summary that exists is not overwritten"
    );
}

/// The members a result's `run` always held, which a result written with the tool and the plan
/// identities still holds.
const RUN_MEMBERS: [&str; 10] = [
    "started",
    "finished",
    "platform",
    "system",
    "commit",
    "toolchain",
    "packages",
    "selection",
    "all_terminals",
    "evidence_directory",
];

/// KR-REQ-29.01: what a run writes now differs from what it wrote before the identities only by
/// the members that this adds: `run` holds the same members and the tool and the plan beside them,
/// the toolchain of a tree with Rust holds the same four, and the document holds the same members.
#[test]
fn a_result_differs_only_by_the_tool_and_the_plan_in_its_run() {
    let result = run_over(&rust_tree(), &[]).result();
    let mut expected: BTreeSet<&str> = RUN_MEMBERS.into_iter().collect();
    expected.extend(["tool", "plan"]);
    assert_eq!(keys(&result["run"]), expected);
    assert_eq!(
        keys(&result["run"]["toolchain"]),
        BTreeSet::from(["rustc", "cargo", "node", "pnpm"])
    );
    assert_eq!(
        keys(&result),
        BTreeSet::from([
            "schema",
            "repository",
            "run",
            "steps",
            "identifiers",
            "failures_outside_identifiers",
            "known_differences",
            "problems",
            "warnings",
            "summary",
        ])
    );
}

/// A path of a result's `run` that a run of the case's tree need not hold, and why: the example in
/// the README shows every optional member at once.
const EXCUSED: [(&str, &str); 6] = [
    (
        "run.terminal_profile",
        "the case's plan names no terminal profile",
    ),
    (
        "run.applications",
        "no group of the case's plan runs applications",
    ),
    ("run.part", "the case runs the whole plan"),
    (
        "run.toolchain.typescript",
        "the case's map reads no TypeScript",
    ),
    (
        "run.toolchain.phones",
        "no group of the case's plan runs the phones' tests",
    ),
    (
        "run.tool.release",
        "a run declares a release or a tree and never both, and the case declares a tree",
    ),
];

fn excused(path: &str) -> bool {
    EXCUSED.iter().any(|(prefix, _)| {
        path == *prefix
            || path.starts_with(&format!("{prefix}."))
            || path.starts_with(&format!("{prefix}[]"))
    })
}

/// KR-REQ-29.01: the README's example of a result holds the members of a real run's `run`, key for
/// key, except the members that the case's tree and options cannot make present and that
/// `EXCUSED` names.
#[test]
fn the_readmes_example_of_run_holds_the_keys_of_a_real_run() {
    let result = run_over(&rust_tree(), &["--tool-source", "tree"]).result();
    let example = example_of("The result");
    let stated: BTreeSet<String> = key_paths(&example["run"])
        .into_iter()
        .map(|path| format!("run.{path}"))
        .filter(|path| !excused(path))
        .collect();
    let written: BTreeSet<String> = key_paths(&result["run"])
        .into_iter()
        .map(|path| format!("run.{path}"))
        .filter(|path| !excused(path))
        .collect();
    assert_eq!(written, stated, "a real run's `run` and the README's");
    // Each excused member is one that the README shows, so that the list does not hide a member
    // the README leaves out.
    let shown = key_paths(&example["run"]);
    for (prefix, reason) in EXCUSED {
        let own = prefix.strip_prefix("run.").expect("a path of run");
        assert!(
            shown.iter().any(|path| path == own
                || path.starts_with(&format!("{own}."))
                || path.starts_with(&format!("{own}[]"))),
            "the README's example shows {prefix}: {reason}"
        );
    }
}
