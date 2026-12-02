//! The guard, against temporary git repositories that have a local bare origin: the releases of one
//! level and a later commit.

use std::path::{Path, PathBuf};
use std::process::Command;

use kr_protocol::hello::PackageVersion;
use kr_protocol::update::CompatibilityLevel;
use serde_json::{Value, json};

use crate::guard::{GuardReport, run};
use crate::in_level::{Head, WorkerSurface};
use crate::public_contract::{DIALECT, SdkContract};
use crate::retained::{expected_public_majors_in, plugin_host_in};

/// What one commit of the fixture repository holds: the files the guard reads.
#[derive(Clone)]
struct Tree {
    schema: Value,
    sdk: Value,
    contract: Value,
    worker: Value,
    authority: Value,
    lock: Value,
    /// The sections of the configuration document that the build lists, each with its level.
    sections: Vec<(&'static str, u64)>,
}

fn protocol(definitions: Value) -> Value {
    json!({ "$schema": DIALECT, "$defs": definitions, "properties": {} })
}

fn store(name: &str, scope: &str, version: u64) -> Value {
    json!({
        "entry": {
            "store": name,
            "scope": scope,
            "path": format!("{name}/*.json"),
            "recording": { "kind": "json_member", "member": "version", "absent": 0 },
            "version": version,
            "migrates_from": 0,
        },
        "digest": "229a74397c636e7453e591bc3c9bd0df702823e8e6d8b67f7e8b27363cbfe672",
        "kept": ["Record"],
    })
}

/// The configuration document's store, at `level`, with a row for each section up to it.
fn configuration(level: u64, sections: &[(&str, u64)]) -> Value {
    let mut document = store("configuration", "configuration", 5);
    document["level"] = json!(level);
    document["near_miss"] = json!(2);
    document["members"] = sections
        .iter()
        .map(|(member, at)| json!({ "member": member, "level": at, "digest": "aa" }))
        .collect();
    document
}

impl Tree {
    /// A level as its releases have it: one method, a document with two sections, one metadata
    /// object, the plugin SDK at 0.1.6, and a table of what the worker serves.
    fn level() -> Self {
        Self {
            schema: protocol(json!({
                "ControlFrame": {
                    "type": "object",
                    "properties": {
                        "method": { "$ref": "#/$defs/Method" },
                        "mutation": { "$ref": "#/$defs/ForwardedMutation" },
                    },
                    "required": ["method"],
                },
                "Method": { "oneOf": [{ "const": "session.read", "type": "string" }] },
                "ForwardedMutation": {
                    "type": "object",
                    "properties": { "actor": { "type": "string" } },
                    "required": ["actor"],
                },
                "PeerParams": {
                    "type": "object",
                    "properties": { "member": { "type": "string" } },
                    "required": ["member"],
                },
                "PeerResult": { "type": "object", "properties": {}, "required": [] },
                "ConfigurationDocument": {
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "authority": { "type": "string" },
                        "own_voice": { "type": "string" },
                    },
                },
                "Metadata": {
                    "x-kalareach-read-only-metadata": true,
                    "type": "object",
                    "properties": { "id": { "type": "string" } },
                    "required": ["id"],
                },
            })),
            sdk: protocol(json!({
                "Manifest": {
                    "description": "The manifest.",
                    "type": "object",
                    "additionalProperties": false,
                    "properties": { "name": { "type": "string" } },
                    "required": ["name"],
                },
                "ConnectorManifest": {
                    "type": "object",
                    "properties": { "manifest": { "$ref": "#/$defs/Manifest" } },
                },
                "PluginManifest": { "type": "object", "properties": {} },
            })),
            contract: json!({ "sdk_version": "0.1.6", "wit_version": "0.1.0", "arrivals": [] }),
            worker: json!({
                "surface_roots": ["ControlFrame"],
                "peer_roots": ["PeerParams", "PeerResult"],
                "methods": [{ "name": "session.read", "params": "PeerParams", "result": "PeerResult" }],
                "events": [{ "name": "session.output", "payload": "PeerResult" }],
            }),
            authority: json!({
                "method_count": 1,
                "methods": [{ "method": "session.read", "name": "session.read", "effect": "read" }],
                "unlisted_methods_are_denied": true,
            }),
            lock: json!({
                "format": 1,
                "stores": [
                    configuration(9, &[("authority", 2), ("own_voice", 9)]),
                    store("agent-tools", "environment", 1),
                ],
                "named": [],
            }),
            sections: vec![("authority", 2), ("own_voice", 9)],
        }
    }

    /// The tree with a method added: a branch of `Method`, a row and the count of the authority table.
    fn with_method(mut self, name: &str) -> Self {
        self.schema["$defs"]["Method"]["oneOf"]
            .as_array_mut()
            .expect("a list")
            .push(json!({ "const": name, "type": "string" }));
        self.authority["methods"]
            .as_array_mut()
            .expect("a list")
            .push(json!({ "method": name, "name": name, "effect": "write" }));
        self.authority["method_count"] =
            json!(self.authority["method_count"].as_u64().unwrap() + 1);
        self
    }

    /// The tree with a section added to the document, and the lock at the section's level.
    fn with_section(mut self, name: &'static str, level: u64) -> Self {
        self.schema["$defs"]["ConfigurationDocument"]["properties"][name] =
            json!({ "type": "string" });
        self.sections.push((name, level));
        let rows: Vec<(&str, u64)> = self.sections.clone();
        let stores = self.lock["stores"].as_array_mut().expect("a list");
        stores[0] = configuration(level, &rows);
        self
    }

    /// The tree with an optional member added to the metadata object.
    fn with_metadata_member(mut self, name: &str) -> Self {
        self.schema["$defs"]["Metadata"]["properties"][name] = json!({ "type": "string" });
        self
    }

    /// The tree with an optional member added to the SDK's manifest, listed as an arrival at 0.1.7.
    fn with_arrival(mut self, name: &str) -> Self {
        self.sdk["$defs"]["Manifest"]["properties"][name] = json!({ "type": "string" });
        self.contract["sdk_version"] = json!("0.1.7");
        self.contract["arrivals"]
            .as_array_mut()
            .expect("a list")
            .push(json!({ "definition": "Manifest", "member": name, "sdk_version": "0.1.7" }));
        self
    }
}

struct Repo {
    directory: PathBuf,
}

impl Repo {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "kr-protocol-gen-guard-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let (directory, origin) = (root.join("work"), root.join("origin.git"));
        std::fs::create_dir_all(&directory).expect("a directory");
        std::fs::create_dir_all(&origin).expect("a directory");
        let repo = Self { directory };
        repo.git_in(&origin, &["init", "-q", "--bare", "-b", "main"]);
        repo.git(&["init", "-q", "-b", "main"]);
        repo.git(&["remote", "add", "origin", &origin.display().to_string()]);
        repo
    }

    fn git_in(&self, directory: &Path, arguments: &[&str]) -> String {
        let output = Command::new("git")
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", &self.directory)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(["-c", "user.name=a", "-c", "user.email=a@example.invalid"])
            .args(["-c", "commit.gpgsign=false", "-c", "tag.gpgsign=false"])
            .args(["-c", "core.hooksPath=/dev/null"])
            .args(arguments)
            .current_dir(directory)
            .output()
            .expect("git runs");
        assert!(
            output.status.success(),
            "git {arguments:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).expect("text")
    }

    fn git(&self, arguments: &[&str]) -> String {
        self.git_in(&self.directory, arguments)
    }

    fn write(&self, path: &str, contents: &str) {
        let path = self.directory.join(path);
        std::fs::create_dir_all(path.parent().expect("a parent")).expect("a directory");
        std::fs::write(path, contents).expect("a file");
    }

    fn write_json(&self, path: &str, value: &Value) {
        self.write(path, &serde_json::to_string_pretty(value).expect("text"));
    }

    /// A commit holding `tree`; its full hash.
    fn commit(&self, tree: &Tree, note: &str) -> String {
        self.write(
            "packages/protocol/package.json",
            "{\"version\": \"0.79.0\"}\n",
        );
        self.write_json(
            "packages/protocol/schema/kalareach-protocol.schema.json",
            &tree.schema,
        );
        self.write_json(
            "packages/plugin-sdk/schema/kalareach-plugin-sdk.schema.json",
            &tree.sdk,
        );
        self.write_json(
            "packages/plugin-sdk/schema/package-contract.json",
            &tree.contract,
        );
        self.write_json(
            "packages/protocol/schema/method-authority.json",
            &tree.authority,
        );
        self.write(
            "crates/kr-protocol/worker-surface.json",
            &tree.worker.to_string(),
        );
        self.write(
            "packages/plugin-sdk/wit/kalareach-plugin.wit",
            "package kalareach:plugin@0.1.0;\n\ninterface host {\n  read: func();\n}\n",
        );
        self.write(
            "crates/kr-protocol/src/retained.rs",
            "pub const PLUGIN_HOST_PROTOCOL: &str = \"fixture-host/3\";\n\
             pub const SURFACE_ROOTS: &[&str] = &[\n    \"ControlFrame\",\n];\n",
        );
        self.write(
            "crates/kr-protocol/src/hello.rs",
            "pub const PROTOCOL_VERSION: ProtocolVersion = ProtocolVersion::new(1, 0);\n\n\
             pub const PUBLIC_MAJORS: &[PublicMajor] = &[\n    PublicMajor {\n        major: 1,\n        \
             versions: &[ProtocolVersion::new(1, 0)],\n        replaced: None,\n        \
             supported_until: None,\n        retired: false,\n    },\n];\n",
        );
        self.write_json("stored-formats.lock", &tree.lock);
        self.write("note", note);
        self.git(&["add", "-A"]);
        self.git(&["commit", "-q", "-m", note]);
        self.git(&["rev-parse", "HEAD"]).trim().to_owned()
    }

    /// Tags `commit` as the release of 0.79.0, here and on origin; the tag.
    fn release(&self, commit: &str) -> String {
        let tag = format!("packages/v0.79.0+{}", &commit[..12]);
        self.git(&["tag", &tag, commit]);
        self.git(&["push", "-q", "origin", &tag]);
        tag
    }
}

impl Drop for Repo {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(self.directory.parent().expect("a root"));
    }
}

/// The releases of one level and a commit after them.
struct Level {
    repo: Repo,
    head: String,
    tree: Tree,
}

/// A level whose releases have the trees of `releases`, in order, and a commit that has `head`.
fn level(name: &str, releases: &[Tree], head: &Tree) -> Level {
    let repo = Repo::new(name);
    for (number, tree) in releases.iter().enumerate() {
        let commit = repo.commit(tree, &format!("release {number}"));
        repo.release(&commit);
    }
    let commit = repo.commit(head, "after");
    Level {
        repo,
        head: commit,
        tree: head.clone(),
    }
}

/// A level with one release, which has `Tree::level()`, and a commit that has `head`.
fn landing(name: &str, head: &Tree) -> Level {
    level(name, &[Tree::level()], head)
}

impl Level {
    /// The head of a run: the commit's tree as the build would have it.
    fn head(&self) -> Head {
        let directory = &self.repo.directory;
        Head {
            commit: self.head.clone(),
            level: CompatibilityLevel::of(PackageVersion::new(0, 79, 0)),
            schema: self.tree.schema.clone(),
            sdk_schema: self.tree.sdk.clone(),
            sdk_contract: SdkContract::parse(&self.tree.contract.to_string()).expect("a contract"),
            worker: WorkerSurface::parse(&self.tree.worker.to_string()).expect("a table"),
            plugin_host: plugin_host_in(directory, &self.head).expect("host names"),
            public_majors: expected_public_majors_in(directory, &self.head).expect("majors"),
            sections: self
                .tree
                .sections
                .iter()
                .map(|(member, level)| ((*member).to_owned(), *level))
                .collect(),
        }
    }

    fn run(&self) -> GuardReport {
        run(&self.repo.directory, &self.head())
    }
}

/// The lines of the report that refuse something.
fn failures(report: &GuardReport) -> Vec<&str> {
    report
        .text
        .lines()
        .filter(|line| line.starts_with("fail "))
        .collect()
}

/// Whether the report refuses the census line of `input`, `key` and `kind` under `class`.
fn refuses(report: &GuardReport, class: &str, input: &str, key: &str, kind: &str) -> bool {
    let prefix = format!("fail {class} {input}\t{key}\t{kind}\t");
    failures(report)
        .iter()
        .any(|line| line.starts_with(&prefix))
}

fn passes(report: &GuardReport) {
    assert_eq!(report.exit, 0, "{}", report.text);
    assert!(failures(report).is_empty(), "{}", report.text);
}

#[test]
fn a_level_with_no_other_release_prints_a_note_and_passes() {
    let level = level("alone", &[], &Tree::level());
    let report = level.run();
    passes(&report);
    assert!(
        report.text.contains("note no other release"),
        "{}",
        report.text
    );
    assert!(
        report.text.ends_with("== guard passed releases 0 runs 0\n"),
        "{}",
        report.text
    );
}

#[test]
fn the_command_line_is_not_seen_and_an_unchanged_landing_passes() {
    let report = landing("unchanged", &Tree::level()).run();
    passes(&report);
    assert!(
        report
            .text
            .lines()
            .any(|line| line == "== input command-line not seen"),
        "{}",
        report.text
    );
    assert!(
        report.text.ends_with("== guard passed releases 1 runs 1\n"),
        "{}",
        report.text
    );
}

#[test]
fn a_new_method_with_new_definitions_passes_as_a_whole() {
    let mut tree = Tree::level().with_method("session.write");
    tree.schema["$defs"]["WriteParams"] = json!({
        "type": "object",
        "properties": { "path": { "type": "string" } },
        "required": ["path"],
    });
    tree.schema["properties"]["write"] = json!({ "$ref": "#/$defs/WriteParams" });
    passes(&landing("method-and-definitions", &tree).run());
}

#[test]
fn a_root_entry_that_names_a_definition_the_release_has_fails() {
    let mut tree = Tree::level();
    tree.schema["properties"]["peer"] = json!({ "$ref": "#/$defs/PeerParams" });
    let report = landing("root-entry-existing", &tree).run();
    assert_eq!(report.exit, 1, "{}", report.text);
    assert!(
        refuses(&report, "1", "protocol", "$root.peer", "root-entry added"),
        "{}",
        report.text
    );
}

#[test]
fn a_new_configuration_section_passes() {
    let tree = Tree::level().with_section("updates", 10);
    passes(&landing("section", &tree).run());
}

#[test]
fn a_section_the_build_does_not_list_above_the_release_fails() {
    let mut tree = Tree::level().with_section("updates", 10);
    tree.sections.retain(|(name, _)| *name != "updates");
    let report = landing("section-unlisted", &tree).run();
    assert_eq!(report.exit, 1, "{}", report.text);
    assert!(
        refuses(
            &report,
            "6",
            "protocol",
            "ConfigurationDocument.updates|a member",
            "walker added"
        ),
        "{}",
        report.text
    );
}

#[test]
fn a_section_whose_level_the_lock_does_not_reach_fails() {
    let mut tree = Tree::level().with_section("updates", 10);
    tree.lock["stores"][0]["level"] = json!(9);
    let report = landing("section-level", &tree).run();
    assert_eq!(report.exit, 1, "{}", report.text);
    assert!(
        refuses(
            &report,
            "6",
            "protocol",
            "ConfigurationDocument.updates|a member",
            "walker added"
        ),
        "{}",
        report.text
    );
}

#[test]
fn an_sdk_arrival_passes() {
    let tree = Tree::level().with_arrival("added");
    passes(&landing("arrival", &tree).run());
}

#[test]
fn an_sdk_member_the_table_does_not_list_fails() {
    let mut tree = Tree::level().with_arrival("added");
    tree.contract["arrivals"] = json!([]);
    let report = landing("arrival-unlisted", &tree).run();
    assert_eq!(report.exit, 1, "{}", report.text);
    assert!(
        refuses(
            &report,
            "7",
            "sdk",
            "Manifest.added|a member",
            "walker added"
        ),
        "{}",
        report.text
    );
}

#[test]
fn an_optional_member_of_read_only_metadata_passes() {
    let tree = Tree::level().with_metadata_member("note");
    passes(&landing("metadata", &tree).run());
}

#[test]
fn an_optional_member_of_an_object_that_is_not_read_only_metadata_fails() {
    let mut tree = Tree::level();
    tree.schema["$defs"]["ForwardedMutation"]["properties"]["lease"] = json!({ "type": "string" });
    let report = landing("not-metadata", &tree).run();
    assert_eq!(report.exit, 1, "{}", report.text);
    assert!(
        refuses(
            &report,
            "3",
            "protocol",
            "ForwardedMutation.lease|a member",
            "walker added"
        ),
        "{}",
        report.text
    );
}

#[test]
fn several_permitted_additions_in_one_landing_pass() {
    let tree = Tree::level()
        .with_method("session.write")
        .with_section("updates", 10)
        .with_metadata_member("note")
        .with_arrival("added");
    passes(&landing("several", &tree).run());
}

#[test]
fn a_description_that_changes_passes() {
    let mut tree = Tree::level();
    tree.schema["$defs"]["ForwardedMutation"]["description"] = json!("A forwarded mutation.");
    passes(&landing("description", &tree).run());
}

#[test]
fn a_new_method_beside_a_moved_reference_fails() {
    let mut tree = Tree::level().with_method("session.write");
    tree.schema["$defs"]["ForwardedCopy"] = tree.schema["$defs"]["ForwardedMutation"].clone();
    tree.schema["$defs"]["ControlFrame"]["properties"]["mutation"]["$ref"] =
        json!("#/$defs/ForwardedCopy");
    let report = landing("moved-reference", &tree).run();
    assert_eq!(report.exit, 1, "{}", report.text);
    assert!(
        refuses(
            &report,
            "none",
            "protocol",
            "ControlFrame",
            "definition changed"
        ),
        "{}",
        report.text
    );
    assert!(
        !refuses(&report, "2", "protocol", "Method", "definition changed"),
        "{}",
        report.text
    );
}

#[test]
fn a_reorder_of_the_branches_of_method_fails() {
    let release = Tree::level().with_method("session.write");
    let mut tree = release.clone();
    tree.schema["$defs"]["Method"]["oneOf"]
        .as_array_mut()
        .expect("a list")
        .reverse();
    let report = level("reorder", &[release], &tree).run();
    assert_eq!(report.exit, 1, "{}", report.text);
    assert!(
        refuses(&report, "none", "protocol", "Method", "definition changed"),
        "{}",
        report.text
    );
}

#[test]
fn a_permitted_member_beside_a_forbidden_edit_of_another_member_fails() {
    let mut tree = Tree::level().with_metadata_member("note");
    tree.schema["$defs"]["Metadata"]["properties"]["id"] = json!({ "type": "integer" });
    let report = landing("forbidden-edit", &tree).run();
    assert_eq!(report.exit, 1, "{}", report.text);
    assert!(
        refuses(&report, "3", "protocol", "Metadata", "definition changed"),
        "{}",
        report.text
    );
}

#[test]
fn a_method_whose_row_or_count_is_missing_fails() {
    let mut tree = Tree::level().with_method("session.write");
    tree.authority["method_count"] = json!(1);
    let report = landing("method-count", &tree).run();
    assert_eq!(report.exit, 1, "{}", report.text);
    assert!(
        refuses(
            &report,
            "2",
            "protocol",
            "Method#const:session.write|a variant",
            "walker added"
        ),
        "{}",
        report.text
    );
}

#[test]
fn a_definition_that_a_later_release_has_and_the_landing_changes_fails() {
    let first = Tree::level();
    let mut second = Tree::level();
    second.schema["$defs"]["WriteParams"] = json!({
        "type": "object",
        "properties": { "path": { "type": "string" } },
        "required": ["path"],
    });
    let mut head = second.clone();
    head.schema["$defs"]["WriteParams"]["properties"]["path"] = json!({ "type": "integer" });
    let level = level("later-release", &[first, second], &head);
    let report = level.run();
    assert_eq!(report.exit, 1, "{}", report.text);
    // The first release lacks the definition, so against it the line says `added`; the second
    // release has it, and against that one the line is a change that no class admits.
    assert!(
        refuses(
            &report,
            "none",
            "protocol",
            "WriteParams",
            "definition changed"
        ),
        "{}",
        report.text
    );
    assert!(
        !refuses(&report, "1", "protocol", "WriteParams", "definition added"),
        "{}",
        report.text
    );
}

#[test]
fn a_new_method_with_a_worker_table_row_fails() {
    let mut tree = Tree::level().with_method("session.write");
    tree.worker["methods"]
        .as_array_mut()
        .expect("a list")
        .push(json!({ "name": "session.write", "params": "PeerParams", "result": "PeerResult" }));
    let report = landing("worker-row", &tree).run();
    assert_eq!(report.exit, 1, "{}", report.text);
    assert!(
        refuses(
            &report,
            "none",
            "worker-table",
            "methods:session.write",
            "added"
        ),
        "{}",
        report.text
    );
}

#[test]
fn the_baseline_is_read_from_git_and_a_working_copy_cannot_move_it() {
    let release = Tree::level();
    let mut tree = Tree::level();
    tree.schema["$defs"]["ForwardedMutation"]["properties"]["actor"] = json!({ "type": "integer" });
    let level = level("working-copy", std::slice::from_ref(&release), &tree);
    // The checkout now holds the release's files, so a guard that read them would see no change.
    level.repo.write_json(
        "packages/protocol/schema/kalareach-protocol.schema.json",
        &release.schema,
    );
    let report = level.run();
    assert_eq!(report.exit, 1, "{}", report.text);
    assert!(
        refuses(
            &report,
            "none",
            "protocol",
            "ForwardedMutation",
            "definition changed"
        ),
        "{}",
        report.text
    );
}
