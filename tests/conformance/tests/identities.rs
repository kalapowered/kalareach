//! What a result says about the program that wrote it and the plan it read: the tool's name,
//! version, declared release and source and its bounds; the plan's path and digest; and which
//! toolchain versions the plan makes the result record.
//!
//! Every case here decides from values, with no program started: the options are checked by the
//! function the command reads them through, the plan's path is worked out from paths as given, and
//! the toolchain decision is a function of the plan, the platform and the groups.

use std::path::{Path, PathBuf};

use kr_conformance::id::{ACCEPTANCE_ROWS, PERFORMANCE_ROWS, SECTIONS};
use kr_conformance::identity::{self, Bounds, Origin, TOOL_NAME, ToolSource};
use kr_conformance::plan::{self, Platform};
use kr_conformance::plan_file::{PLAN_PATH, Plan, Values};
use serde_json::{Value, json};

fn repository() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..")
}

fn core_plan() -> Plan {
    Plan::load(&repository(), None).expect("core's plan file")
}

/// The SHA-256 of `bytes` as lowercase hexadecimal, from the library the program uses, written out
/// here so that a case does not trust the program's own spelling of it.
fn digest(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// A plan with one TypeScript group and one step that runs `pnpm`, whose `[rust] manifests` is
/// `manifests`.
fn plan_with(manifests: &str) -> Plan {
    let text = format!(
        "repository = 'planted'
groups = ['typescript']
[rust]
manifests = {manifests}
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
id = 'web'
group = 'typescript'
what = 'the companion tests'
platforms = ['linux', 'macos', 'windows']
reading = 'vitest'
package = 'apps/companion'
output = '{{evidence}}/conformance/web.json'
command = ['pnpm', '--dir', 'apps/companion', 'run', 'test', '--outputFile.json={{output}}']
"
    );
    Plan::parse(&text, &repository()).expect("the plan loads")
}

fn names(groups: &[&str]) -> Vec<String> {
    groups.iter().map(|group| (*group).to_owned()).collect()
}

fn keys(value: &Value) -> Vec<&str> {
    value
        .as_object()
        .expect("an object")
        .keys()
        .map(String::as_str)
        .collect()
}

/// KR-REQ-29.01, the part about results with exact version identities: the tool names itself, gives
/// its crate's version and names the bounds of the identifier grammar it reads, from the same
/// constants the grammar uses, as three numbers and nothing that looks like a digest.
#[test]
fn the_tool_names_itself_with_its_version_and_the_bounds_it_reads() {
    let tool = identity::tool(None, None);
    assert_eq!(tool.name, "kr-conformance");
    assert_eq!(TOOL_NAME, "kr-conformance");
    assert_eq!(tool.version, env!("CARGO_PKG_VERSION"));
    assert_eq!(
        tool.bounds,
        Bounds {
            sections: SECTIONS,
            acceptance_rows: ACCEPTANCE_ROWS,
            performance_rows: PERFORMANCE_ROWS,
        }
    );
    let value = serde_json::to_value(&tool).expect("JSON");
    assert_eq!(
        value["bounds"],
        json!({ "sections": SECTIONS, "acceptance_rows": ACCEPTANCE_ROWS, "performance_rows": PERFORMANCE_ROWS })
    );
}

/// KR-REQ-29.01: a release the caller declares is recorded as given, and without the option the
/// member is not in the result.
#[test]
fn a_declared_release_is_recorded_as_given_and_left_out_without_the_option() {
    let given = " kalareach-conformance 1.2.3 ";
    let with = serde_json::to_value(identity::tool(Some(given), None)).expect("JSON");
    assert_eq!(with["release"], json!(given), "{with}");
    let without = serde_json::to_value(identity::tool(None, None)).expect("JSON");
    assert!(
        !keys(&without).contains(&"release"),
        "no release member without the option: {without}"
    );
}

/// KR-REQ-29.01: a source of `tree` is recorded as that word, and without the option the member is
/// not in the result.
#[test]
fn a_declared_source_of_tree_is_recorded_and_left_out_without_the_option() {
    let with = serde_json::to_value(identity::tool(None, Some(ToolSource::Tree))).expect("JSON");
    assert_eq!(with["source"], json!("tree"), "{with}");
    let without = serde_json::to_value(identity::tool(None, None)).expect("JSON");
    assert!(
        !keys(&without).contains(&"source"),
        "no source member without the option: {without}"
    );
}

/// KR-REQ-29.01: what the two options declare is what the run records, and no option declares
/// nothing.
#[test]
fn the_options_declare_a_release_or_a_tree_or_nothing() {
    assert_eq!(
        identity::declared_origin(Some("1.2.3"), None),
        Ok(Origin {
            release: Some("1.2.3".to_owned()),
            source: None
        })
    );
    assert_eq!(
        identity::declared_origin(None, Some("tree")),
        Ok(Origin {
            release: None,
            source: Some(ToolSource::Tree)
        })
    );
    assert_eq!(
        identity::declared_origin(None, None),
        Ok(Origin {
            release: None,
            source: None
        })
    );
}

/// KR-REQ-29.01: a release and a tree are two answers to where the tool came from, so the two
/// options together are refused, each named in the reason.
#[test]
fn a_release_and_a_tree_together_are_refused() {
    let reason = identity::declared_origin(Some("1.2.3"), Some("tree")).expect_err("two answers");
    assert!(
        reason.contains("--tool-release") && reason.contains("--tool-source"),
        "{reason}"
    );
}

/// KR-REQ-29.01: a source other than `tree` is refused, and the reason names the one word that is
/// accepted.
#[test]
fn a_source_other_than_tree_is_refused() {
    for other in ["release", "Tree", "", "tree ", "built"] {
        let reason = identity::declared_origin(None, Some(other)).expect_err(other);
        assert!(reason.contains("--tool-source"), "{other:?}: {reason}");
        assert!(reason.contains("tree"), "{other:?}: {reason}");
    }
}

/// KR-REQ-29.01: an empty release is refused.
#[test]
fn an_empty_release_is_refused() {
    let reason = identity::declared_origin(Some(""), None).expect_err("an empty release");
    assert!(
        reason.contains("--tool-release") && reason.contains("empty"),
        "{reason}"
    );
}

/// KR-REQ-29.01: the digest is the SHA-256 in lowercase hexadecimal: the two published test vectors.
#[test]
fn the_digest_is_the_sha256_in_lowercase_hexadecimal() {
    assert_eq!(
        identity::sha256_hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(
        identity::sha256_hex(b""),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
}

/// KR-REQ-29.01: the repository's own plan is recorded by its path in the repository.
#[test]
fn the_repositorys_own_plan_is_recorded_by_its_path_in_the_repository() {
    let root = Path::new("/work/tree");
    assert_eq!(identity::plan_path(root, None), PLAN_PATH);
    assert_eq!(
        identity::plan_path(root, Some(&root.join(PLAN_PATH))),
        "conformance/plan.toml"
    );
}

/// KR-REQ-29.01: a plan inside the root under another name or in another folder is recorded by its
/// path relative to the root, with forward slashes.
#[test]
fn a_plan_inside_the_root_under_another_name_or_folder_is_recorded_relative_to_the_root() {
    let root = Path::new("/work/tree");
    assert_eq!(
        identity::plan_path(root, Some(&root.join("conformance").join("night.toml"))),
        "conformance/night.toml"
    );
    assert_eq!(
        identity::plan_path(root, Some(&root.join("plans").join("a").join("plan.toml"))),
        "plans/a/plan.toml"
    );
}

/// KR-REQ-29.01: a relative root and a relative plan are each made absolute against the current
/// directory before they are compared, so the two spellings of one place agree.
#[test]
fn a_relative_root_and_a_relative_plan_are_compared_as_absolute_paths() {
    assert_eq!(
        identity::plan_path(Path::new("tree"), Some(Path::new("tree/plans/other.toml"))),
        "plans/other.toml"
    );
    let here = std::env::current_dir().expect("a current directory");
    assert_eq!(
        identity::plan_path(
            Path::new("tree"),
            Some(&here.join("tree").join("plans").join("other.toml"))
        ),
        "plans/other.toml"
    );
    // The plan is relative to the current directory, not to the root, so this one is outside it.
    assert_eq!(
        identity::plan_path(Path::new("tree"), Some(Path::new("plans/other.toml"))),
        "other.toml"
    );
}

/// KR-REQ-29.01: a plan outside the root is recorded by its file name alone, so no folder of the
/// machine that ran the report is in the result; neither is a plan that leaves the root and comes
/// back, nor one that shares only the front of the root's name.
#[test]
fn a_plan_outside_the_root_is_recorded_by_its_file_name_alone() {
    let root = Path::new("/work/tree");
    assert_eq!(
        identity::plan_path(root, Some(Path::new("/elsewhere/deep/plan.toml"))),
        "plan.toml"
    );
    assert_eq!(
        identity::plan_path(root, Some(Path::new("/work/tree-two/plan.toml"))),
        "plan.toml"
    );
    assert_eq!(
        identity::plan_path(root, Some(Path::new("/work/tree/../other/plan.toml"))),
        "plan.toml"
    );
}

/// KR-REQ-29.01: the loader records the repository's plan by its path and by the digest of the
/// bytes of the file, and one byte more gives another digest.
#[test]
fn the_loader_records_the_plans_path_and_the_digest_of_its_bytes() {
    let plan = core_plan();
    let bytes = std::fs::read(repository().join(PLAN_PATH)).expect("the plan file");
    assert_eq!(plan.identity.path, "conformance/plan.toml");
    assert_eq!(plan.identity.sha256, digest(&bytes));
    assert_eq!(plan.identity.sha256.len(), 64);
    let directory = tempfile::tempdir().expect("a directory");
    let longer = directory.path().join("longer.toml");
    let mut more = bytes;
    more.push(b'\n');
    std::fs::write(&longer, &more).expect("a copy with one byte more");
    let other = Plan::load(&repository(), Some(&longer)).expect("the copy loads");
    assert_eq!(other.identity.sha256, digest(&more));
    assert_ne!(other.identity.sha256, plan.identity.sha256);
    // The copy lies outside the repository: its file name alone.
    assert_eq!(other.identity.path, "longer.toml");
}

/// KR-REQ-29.01: a plan that names another repository changes the result's repository, which is
/// the plan's and nothing else.
#[test]
fn a_plan_that_names_another_repository_names_it_in_the_plan() {
    assert_eq!(core_plan().repository, "kalareach");
    assert_eq!(plan_with("[]").repository, "planted");
}

/// KR-REQ-29.01, the toolchain: a plan with no Rust records no Rust tools, and a plan whose
/// `[rust] manifests` names a workspace records them whatever it selects.
#[test]
fn a_plan_records_the_rust_tools_when_it_has_rust() {
    let groups = names(&["typescript"]);
    assert!(!plan_with("[]").records_rust_tools(Platform::Linux, &groups));
    assert!(plan_with("['Cargo.toml']").records_rust_tools(Platform::Linux, &groups));
    let core = core_plan();
    for platform in [Platform::Linux, Platform::MacOs, Platform::Windows] {
        assert!(
            core.records_rust_tools(platform, &core.all_groups()),
            "{platform:?}"
        );
    }
}

/// KR-REQ-29.01, the toolchain: the JavaScript tools are recorded when the selection holds a step
/// that runs `node` or `pnpm` on the platform, and not otherwise.
#[test]
fn a_plan_records_the_javascript_tools_when_a_selected_step_runs_them() {
    let groups = names(&["typescript"]);
    assert!(plan_with("[]").uses_javascript_tools(Platform::Linux, &groups));
    assert!(!plan_with("[]").uses_javascript_tools(Platform::Linux, &[]));
}

/// KR-REQ-29.01, the toolchain: the decision is taken on the selection BEFORE `--part` cuts the
/// plan. On macOS the plan is cut in three, and a part that holds no `node` or `pnpm` step is one
/// of them, yet the full selection holds one, so the run of that part still records both.
#[test]
fn a_macos_part_with_no_javascript_step_still_records_node_and_pnpm() {
    let plan = core_plan();
    let groups = plan.all_groups();
    let steps = plan.steps(Platform::MacOs, &groups, &Values::evidence("/tmp/e"), None);
    let runs_javascript = |step: &plan::Step| {
        matches!(
            step.command.first().map(String::as_str),
            Some("node" | "pnpm")
        )
    };
    assert!(
        steps.iter().any(runs_javascript),
        "the full macOS selection holds a node or pnpm step"
    );
    let without: Vec<usize> = (1..=3)
        .filter(|number| {
            !plan::part_of(steps.clone(), (*number, 3))
                .iter()
                .any(runs_javascript)
        })
        .collect();
    assert!(
        !without.is_empty(),
        "some part of three holds no node or pnpm step"
    );
    assert!(
        plan.uses_javascript_tools(Platform::MacOs, &groups),
        "parts {without:?} hold none, and the run of each still records the JavaScript tools"
    );
}

/// KR-REQ-29.01, the toolchain: a phones-only selection on macOS runs shell scripts, not `node` or
/// `pnpm`, so it records neither.
#[test]
fn a_phones_only_selection_on_macos_records_neither_node_nor_pnpm() {
    let plan = core_plan();
    let groups = names(&["phones"]);
    let steps = plan.steps(Platform::MacOs, &groups, &Values::evidence("/tmp/e"), None);
    assert!(!steps.is_empty(), "the phones group has steps on macOS");
    assert!(
        steps
            .iter()
            .all(|step| step.command.first().map(String::as_str) == Some("bash")),
        "the phones steps are shell scripts"
    );
    assert!(!plan.uses_javascript_tools(Platform::MacOs, &groups));
}
