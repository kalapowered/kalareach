//! The result's `Document` over the TypeScript-only tree, written out so that two commits of the
//! repository can be compared byte for byte: the map and the argument dumps hold no results and no
//! reasons for a test that was not run, so only the `Document` shows a change to either.
//!
//! The case is ignored: it reads TypeScript with the packages' own compiler, which
//! `pnpm install --frozen-lockfile` installs, and writes to a directory the person names. It uses
//! the report's own entry point and the plan file's keys, so the same file runs at an earlier commit.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::Command;

use kr_conformance::evidence;
use kr_conformance::plan::Platform;
use kr_conformance::plan_file::Plan;
use kr_conformance::report::{self, Options};

/// The environment variable that names the directory the documents are written to.
const DIRECTORY: &str = "KR_CONFORMANCE_DOCUMENT_DIRECTORY";

/// The step that stands in for a Vitest run: it writes the captured report it is given to the file
/// it is given, with the root of the capture replaced by the root of the tested copy.
const REPORT_SCRIPT: &str = "const fs = require('fs');
const path = require('path');
const [captured, output] = process.argv.slice(2);
const text = fs.readFileSync(captured, 'utf8').split('${ROOT}').join(process.cwd());
fs.mkdirSync(path.dirname(output), { recursive: true });
fs.writeFileSync(output, text);
";

/// A report in which the keyed test of `web/forms.test.ts` passed.
const PASSED: &str = r#"{"testResults":[{"name":"${ROOT}/web/forms.test.ts","status":"passed","message":"","assertionResults":[
  {"ancestorTitles":["the web package"],"title":"keeps its title","status":"passed","location":{"line":5,"column":3}}]}]}"#;

/// A report that holds a test of another file only.
const OTHER: &str = r#"{"testResults":[{"name":"${ROOT}/web/calls.test.ts","status":"passed","message":"","assertionResults":[
  {"ancestorTitles":["every form of a call"],"title":"a string title","status":"passed","location":{"line":6,"column":3}}]}]}"#;

/// A report in which the file's `beforeAll` threw: the file failed with no message of its own and
/// the keyed test was skipped.
const STOPPED: &str = r#"{"testResults":[{"name":"${ROOT}/web/forms.test.ts","status":"failed","message":"","assertionResults":[
  {"ancestorTitles":["the web package"],"title":"keeps its title","status":"skipped","location":{"line":5,"column":3}}]}]}"#;

/// What each tree is run with: the name of its document, and for each step the captured report that
/// the step writes. The steps all run the package `web`.
const TREES: [(&str, &[&str]); 3] = [
    // One step, and the keyed test passed: no run is flaky, no file failed, no row repeats.
    ("passed", &[PASSED]),
    // Two configurations: only the second reports the keyed test.
    ("second-configuration", &[OTHER, PASSED]),
    // The only step's report holds a failed file whose keyed test was skipped.
    ("stopped-file", &[STOPPED]),
];

fn repository() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .canonicalize()
        .expect("the repository's root")
}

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

/// A copy of the TypeScript-only tree in a Git repository of its own, with one step for each report
/// of `reports`, each of which runs the package `web` and writes the report it is given.
fn tree(reports: &[&str]) -> (tempfile::TempDir, PathBuf) {
    let directory = tempfile::tempdir().expect("a directory");
    let root = directory.path().canonicalize().expect("the copy's root");
    copy_into(
        &Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join("typescript-only"),
        &root,
    );
    std::fs::write(root.join("scripts").join("report.js"), REPORT_SCRIPT).expect("a script");
    std::fs::create_dir(root.join("reports")).expect("a directory");
    let plan_path = root.join("conformance").join("plan.toml");
    let text = std::fs::read_to_string(&plan_path).expect("the fixture's plan");
    let (head, _) = text.split_once("[[step]]").expect("the fixture's step");
    let mut plan = head.to_owned();
    for (number, report) in reports.iter().enumerate() {
        let id = if number == 0 {
            "web".to_owned()
        } else {
            format!("web-{}", number + 1)
        };
        std::fs::write(root.join("reports").join(format!("{id}.json")), report)
            .expect("a captured report");
        plan.push_str(&format!(
            "[[step]]\nid = '{id}'\ngroup = 'typescript'\nwhat = \"the web package's tests\"\n\
             platforms = ['linux', 'macos']\nreading = 'vitest'\npackage = 'web'\n\
             output = '{{evidence}}/conformance/{id}.json'\n\
             command = ['node', 'scripts/report.js', 'reports/{id}.json', '{{output}}']\n\n"
        ));
    }
    std::fs::write(plan_path, plan).expect("the plan");
    git(&root, &["init", "-q"]);
    git(&root, &["add", "-A"]);
    (directory, root)
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs: the `Document` that the report
/// gives over the TypeScript-only tree, written without its `run` member (the run's date, host and
/// commit differ between two runs of one tree) to `<directory>/<name>.json` for each tree of
/// `TREES`, where the directory is the one `KR_CONFORMANCE_DOCUMENT_DIRECTORY` names. It must lie
/// outside the repository.
#[test]
#[ignore = "writes the result's documents for a comparison of two commits, to the directory KR_CONFORMANCE_DOCUMENT_DIRECTORY names; reads TypeScript with the packages' own compiler, which `pnpm install --frozen-lockfile` installs"]
fn the_documents_of_the_typescript_only_tree_are_written_without_their_run() {
    let directory = PathBuf::from(
        std::env::var(DIRECTORY).unwrap_or_else(|_| panic!("{DIRECTORY} names a directory")),
    );
    // The directory is refused by its name before it is made, and again by its own path after.
    let inside = |path: &Path| path.starts_with(repository());
    assert!(
        directory.is_absolute() && !inside(&directory),
        "{directory:?} is not an absolute path outside the repository"
    );
    std::fs::create_dir_all(&directory).expect("the directory");
    let directory = directory.canonicalize().expect("the directory's own path");
    assert!(
        !inside(&directory),
        "{directory:?} is inside the repository"
    );
    let compiler = repository().join("apps").join("companion");
    for (name, reports) in TREES {
        let (_copy, root) = tree(reports);
        let evidence = tempfile::Builder::new()
            .prefix("kr-conformance-evidence.")
            .tempdir()
            .expect("an evidence directory");
        let base = tempfile::tempdir().expect("a directory for the runner");
        let plan = Plan::load(&root, None).unwrap_or_else(|refusal| panic!("{name}: {refusal}"));
        let options = Options {
            root: root.clone(),
            evidence: evidence::check_directory(evidence.path())
                .expect("inside the temporary directory"),
            selection: Some(vec!["typescript".to_owned()]),
            all_terminals: false,
            platform: Platform::current(),
            plan,
            typescript_compiler: Some(compiler.clone()),
            applications: None,
            environment: Vec::new(),
            lister: PathBuf::from(env!("CARGO_BIN_EXE_kr-conformance")),
            part: None,
            tool_release: None,
            tool_source: None,
            runner_base: base.path().to_path_buf(),
        };
        let document = report::run(&options, &mut |_| {})
            .unwrap_or_else(|stopped| panic!("{name}: {stopped:?}"));
        let mut value = serde_json::to_value(&document).expect("JSON");
        value
            .as_object_mut()
            .expect("an object")
            .remove("run")
            .expect("a run member");
        // The evidence directory is new for each run and named in each step's command.
        let text = (serde_json::to_string_pretty(&value).expect("JSON") + "\n")
            .replace(&*options.evidence.to_string_lossy(), "${EVIDENCE}");
        assert!(
            value["identifiers"]["KR-REQ-05.01"].is_object(),
            "{name}: the keyed row is in the document"
        );
        std::fs::write(directory.join(format!("{name}.json")), text).expect("a document");
    }
}
