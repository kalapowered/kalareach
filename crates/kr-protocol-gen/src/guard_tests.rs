//! The guard, against temporary git repositories that have a local bare origin: the releases of one
//! level and a later commit.

use std::path::{Path, PathBuf};
use std::process::Command;

use kr_protocol::hello::PackageVersion;
use kr_protocol::update::CompatibilityLevel;
use serde_json::{Value, json};

use crate::guard::{GuardReport, run};
use crate::in_level::{Head, Outcome, WorkerSurface, check};
use crate::public_contract::{DIALECT, SdkContract};
use crate::releases::inventory;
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
    /// The plugin host protocol names the source declares.
    hosts: Vec<&'static str>,
    /// The source of the wire crate's file that holds limits.
    limits: &'static str,
    /// The version the package manifest states.
    version: &'static str,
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

/// A named entry of the lock.
fn named(scope: &str, path: &str, reason: &str) -> Value {
    json!({
        "scope": scope,
        "path": path,
        "reason": reason,
        "children": [],
        "opaque": false,
        "databases": false,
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
                    "properties": { "mutation": { "$ref": "#/$defs/ForwardedMutation" } },
                    "required": ["mutation"],
                },
                "Request": {
                    "type": "object",
                    "properties": { "method": { "$ref": "#/$defs/Method" } },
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
                "named": [named("environment", "*.partial", "a temporary file")],
            }),
            sections: vec![("authority", 2), ("own_voice", 9)],
            hosts: vec!["fixture-host/3"],
            limits: "pub const MAX_FRAME_BYTES: u32 = 1_048_576;\n",
            version: "0.79.0",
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

impl Tree {
    /// The store `name` of the lock, mutable.
    fn store_mut(&mut self, name: &str) -> &mut Value {
        self.lock["stores"]
            .as_array_mut()
            .expect("a list")
            .iter_mut()
            .find(|store| store["entry"]["store"] == name)
            .expect("the store")
    }

    /// The tree with a store of its own added to the lock.
    fn with_store(mut self, name: &str, version: u64) -> Self {
        self.lock["stores"]
            .as_array_mut()
            .expect("a list")
            .push(store(name, "environment", version));
        self
    }

    /// The tree with the store `name` reading through to `version` without writing it.
    fn with_reads_through(mut self, name: &str, version: u64) -> Self {
        self.store_mut(name)["entry"]["reads_through"] = json!(version);
        self
    }

    /// The tree with a plugin host name added.
    fn with_host(mut self, name: &'static str) -> Self {
        self.hosts.push(name);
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
            &format!("{{\"version\": \"{}\"}}\n", tree.version),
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
            &format!(
                "{}pub const SURFACE_ROOTS: &[&str] = &[\n    \"ControlFrame\",\n];\n",
                host_source(&tree.hosts)
            ),
        );
        self.write("crates/kr-protocol/src/wire_limits.rs", tree.limits);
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
        let tag = self.release_here(commit);
        self.git(&["push", "-q", "origin", &tag]);
        tag
    }

    /// Tags `commit` as the release of 0.79.0 in this checkout only; the tag.
    fn release_here(&self, commit: &str) -> String {
        let tag = format!("packages/v0.79.0+{}", &commit[..12]);
        self.git(&["tag", &tag, commit]);
        tag
    }
}

impl Drop for Repo {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(self.directory.parent().expect("a root"));
    }
}

/// One name is stated as a name, as every release before the list does; more are a list.
fn host_source(hosts: &[&str]) -> String {
    match hosts {
        [one] => format!("pub const PLUGIN_HOST_PROTOCOL: &str = \"{one}\";\n"),
        _ => {
            let names: String = hosts.iter().map(|name| format!("\"{name}\", ")).collect();
            format!("pub const PLUGIN_HOST_PROTOCOLS: &[&str] = &[{names}];\n")
        }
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
    // Only the first release lacks this peer root, so only a comparison with it refuses the
    // landing's table; the tags sort by their commits, so neither release is the one that runs first.
    second.worker["peer_roots"] = json!(["PeerParams", "PeerResult", "ForwardedMutation"]);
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
    // The second release's table is the landing's: against the first release the root list differs.
    assert!(
        refuses(
            &report,
            "none",
            "worker-table",
            "peer_roots:ForwardedMutation",
            "added"
        ),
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

#[test]
fn a_read_through_raise_passes_and_a_lowered_one_fails() {
    let release = Tree::level()
        .with_store("delivery", 2)
        .with_reads_through("delivery", 3);
    let raised = release.clone().with_reads_through("delivery", 4);
    passes(&level("raise", std::slice::from_ref(&release), &raised).run());

    let lowered = release.clone().with_reads_through("delivery", 2);
    let report = level("lowered", &[release], &lowered).run();
    assert_eq!(report.exit, 1, "{}", report.text);
    assert!(
        refuses(
            &report,
            "4",
            "lock",
            "store:environment/delivery#reads_through",
            "changed"
        ),
        "{}",
        report.text
    );
}

#[test]
fn a_store_that_starts_reading_through_passes() {
    let tree = Tree::level().with_reads_through("agent-tools", 2);
    passes(&landing("added-raise", &tree).run());
}

#[test]
fn a_read_through_raise_beside_a_permitted_section_passes() {
    let tree = Tree::level()
        .with_reads_through("configuration", 6)
        .with_section("updates", 10);
    let report = landing("raise-and-section", &tree).run();
    assert_eq!(report.exit, 0, "{}", report.text);
    assert!(failures(&report).is_empty(), "{}", report.text);
}

#[test]
fn a_read_through_raise_beside_a_section_and_an_altered_existing_section_fails() {
    let mut tree = Tree::level()
        .with_reads_through("configuration", 6)
        .with_section("updates", 10);
    tree.schema["$defs"]["ConfigurationDocument"]["properties"]["authority"] =
        json!({ "type": "integer" });
    let report = landing("altered-section", &tree).run();
    assert_eq!(report.exit, 1, "{}", report.text);
    assert!(
        refuses(
            &report,
            "6",
            "protocol",
            "ConfigurationDocument",
            "definition changed"
        ),
        "{}",
        report.text
    );
}

#[test]
fn a_pin_line_inside_a_level_fails_and_only_the_raise_line_passes() {
    let mut tree = Tree::level().with_reads_through("agent-tools", 2);
    tree.store_mut("agent-tools")["promise"] = json!({ "kept:Record": "00" });
    tree.store_mut("agent-tools")["permitted"] = json!({ "item": "kept:Record" });
    let report = landing("pin", &tree).run();
    assert_eq!(report.exit, 1, "{}", report.text);
    assert!(
        refuses(
            &report,
            "none",
            "lock",
            "store:environment/agent-tools#promise/kept:Record",
            "added"
        ),
        "{}",
        report.text
    );
    assert!(
        refuses(
            &report,
            "none",
            "lock",
            "store:environment/agent-tools#permitted",
            "added"
        ),
        "{}",
        report.text
    );
    assert!(
        !refuses(
            &report,
            "4",
            "lock",
            "store:environment/agent-tools#reads_through",
            "added"
        ),
        "{}",
        report.text
    );
}

#[test]
fn a_new_store_at_version_1_passes_with_a_note() {
    let tree = Tree::level().with_store("tokens", 1);
    let report = landing("new-store", &tree).run();
    passes(&report);
    assert!(
        report
            .text
            .lines()
            .any(|line| line.starts_with("note new store environment/tokens ")),
        "{}",
        report.text
    );
}

#[test]
fn a_new_store_at_version_2_fails() {
    let tree = Tree::level().with_store("tokens", 2);
    let report = landing("new-store-two", &tree).run();
    assert_eq!(report.exit, 1, "{}", report.text);
    assert!(
        failures(&report)
            .iter()
            .any(|line| line.starts_with("fail 5 lock\tstore:environment/tokens#version\t")),
        "{}",
        report.text
    );
}

#[test]
fn a_member_of_an_existing_store_fails() {
    let mut tree = Tree::level();
    tree.store_mut("agent-tools")["entry"]["path"] = json!("agent-tools/*.cbor");
    let report = landing("existing-store", &tree).run();
    assert_eq!(report.exit, 1, "{}", report.text);
    assert!(
        refuses(
            &report,
            "none",
            "lock",
            "store:environment/agent-tools#path",
            "changed"
        ),
        "{}",
        report.text
    );
}

#[test]
fn a_new_named_entry_passes_and_a_changed_one_fails() {
    let mut tree = Tree::level();
    tree.lock["named"]
        .as_array_mut()
        .expect("a list")
        .push(named("environment", "*.lock", "a lock file"));
    passes(&landing("named-new", &tree).run());

    let mut changed = Tree::level();
    changed.lock["named"][0]["children"] = json!(["*.part"]);
    let report = landing("named-changed", &changed).run();
    assert_eq!(report.exit, 1, "{}", report.text);
    assert!(
        refuses(
            &report,
            "8",
            "lock",
            "named:environment/*.partial#children",
            "changed"
        ),
        "{}",
        report.text
    );

    let mut removed = Tree::level();
    removed.lock["named"] = json!([]);
    let report = landing("named-removed", &removed).run();
    assert_eq!(report.exit, 1, "{}", report.text);
}

#[test]
fn a_change_to_the_reason_of_a_named_entry_alone_passes() {
    let mut tree = Tree::level();
    tree.lock["named"][0]["reason"] = json!("a file an interrupted write left");
    passes(&landing("named-reason", &tree).run());
}

#[test]
fn a_new_limit_passes_and_a_changed_one_fails() {
    let mut added = Tree::level();
    added.limits =
        "pub const MAX_FRAME_BYTES: u32 = 1_048_576;\npub const MAX_NAME_BYTES: u32 = 255;\n";
    passes(&landing("limit-new", &added).run());

    let mut changed = Tree::level();
    changed.limits = "pub const MAX_FRAME_BYTES: u32 = 2_097_152;\n";
    let report = landing("limit-changed", &changed).run();
    assert_eq!(report.exit, 1, "{}", report.text);
    assert!(
        refuses(&report, "none", "limits", "MAX_FRAME_BYTES", "changed"),
        "{}",
        report.text
    );
}

#[test]
fn an_added_plugin_host_name_passes() {
    let tree = Tree::level().with_host("fixture-host/4");
    let report = landing("host-added", &tree).run();
    assert_eq!(report.exit, 0, "{}", report.text);
    assert!(failures(&report).is_empty(), "{}", report.text);
}

#[test]
fn a_removed_plugin_host_name_fails() {
    let release = Tree::level().with_host("fixture-host/4");
    let report = level("host-removed", &[release], &Tree::level()).run();
    assert_eq!(report.exit, 1, "{}", report.text);
    assert!(
        refuses(&report, "none", "plugin-host", "fixture-host/4", "removed"),
        "{}",
        report.text
    );
}

#[test]
fn a_worker_root_list_change_alone_fails() {
    let mut tree = Tree::level();
    tree.worker["peer_roots"] = json!(["PeerParams", "PeerResult", "ForwardedMutation"]);
    let report = landing("roots-alone", &tree).run();
    assert_eq!(report.exit, 1, "{}", report.text);
    assert!(
        refuses(
            &report,
            "none",
            "worker-table",
            "peer_roots:ForwardedMutation",
            "added"
        ),
        "{}",
        report.text
    );
}

#[test]
fn an_added_plugin_host_name_beside_a_changed_worker_root_list_fails() {
    let mut tree = Tree::level().with_host("fixture-host/4");
    tree.worker["peer_roots"] = json!(["PeerParams", "PeerResult", "ForwardedMutation"]);
    let report = landing("host-and-roots", &tree).run();
    assert_eq!(report.exit, 1, "{}", report.text);
    assert!(
        refuses(&report, "10", "plugin-host", "fixture-host/4", "added"),
        "{}",
        report.text
    );
}

#[test]
fn a_base_that_the_level_does_not_keep_is_refused_and_one_it_keeps_passes() {
    let level = level("bases", &[Tree::level()], &Tree::level());
    let directory = &level.repo.directory;
    let head = level.head();
    let inventory = crate::releases::inventory(directory).expect("an inventory");
    let kept = crate::releases::kept(&inventory, head.level, &head.commit);
    let report = crate::guard::against(directory, &head, &inventory, &kept).expect("a report");
    assert_eq!(report.exit, 0, "{}", report.text);

    // A release at the commit under test is not one that the level keeps for it.
    let own = level.repo.release(&level.head);
    let everything = crate::releases::inventory(directory).expect("an inventory");
    let report =
        crate::guard::against(directory, &head, &everything, &everything).expect("a report");
    assert_eq!(report.exit, 1, "{}", report.text);
    assert!(
        report
            .text
            .contains(&format!("fail level {own} is not a release")),
        "{}",
        report.text
    );
}

impl Tree {
    /// The tree with a definition that uses `Method` under `keyword`, which a wider `Method` can
    /// narrow.
    fn with_selector(mut self, keyword: &str) -> Self {
        self.schema["$defs"]["Selector"] = match keyword {
            "oneOf" => json!({ "oneOf": [{ "$ref": "#/$defs/Method" }, { "type": "null" }] }),
            "not" => json!({ "not": { "$ref": "#/$defs/Method" } }),
            _ => json!({ "if": { "$ref": "#/$defs/Method" }, "then": { "type": "string" } }),
        };
        self.schema["$defs"]["Request"]["properties"]["selector"] =
            json!({ "$ref": "#/$defs/Selector" });
        self
    }
}

#[test]
fn a_new_method_where_method_stands_in_a_one_of_a_not_or_an_if_fails() {
    for keyword in ["oneOf", "not", "if"] {
        let release = Tree::level().with_selector(keyword);
        let head = release.clone().with_method("session.write");
        let report = level(&format!("selector-{keyword}"), &[release], &head).run();
        assert_eq!(report.exit, 1, "{keyword}: {}", report.text);
        assert!(
            failures(&report)
                .iter()
                .any(|line| line.starts_with("fail level ")
                    && line.contains("Method#const:session.write")),
            "{keyword}: {}",
            report.text
        );
        assert!(
            failures(&report)
                .iter()
                .all(|line| line.starts_with("fail level ")),
            "the census lines of a new method pass; only the level rule refuses ({keyword}): {}",
            report.text
        );
    }
}

#[test]
fn an_optional_member_of_a_metadata_object_that_a_peer_root_reaches_fails_in_the_guard_and_the_check()
 {
    let mut release = Tree::level();
    release.schema["$defs"]["PeerParams"] = json!({
        "x-kalareach-read-only-metadata": true,
        "type": "object",
        "properties": { "member": { "type": "string" } },
        "required": ["member"],
    });
    let mut head = release.clone();
    head.schema["$defs"]["PeerParams"]["properties"]["extra"] = json!({ "type": "string" });
    let level = level("peer-metadata", &[release], &head);
    let report = level.run();
    assert_eq!(report.exit, 1, "{}", report.text);
    assert!(
        failures(&report)
            .iter()
            .any(|line| line.starts_with("fail level ")),
        "{}",
        report.text
    );
    assert!(check_of(&level).is_err(), "the check refuses it too");
}

/// What `--in-level` says about the level's head.
fn check_of(level: &Level) -> Result<Outcome, String> {
    let directory = &level.repo.directory;
    check(
        directory,
        &level.head(),
        &inventory(directory).expect("an inventory"),
    )
}

#[test]
fn where_the_guard_passes_the_check_of_the_level_holds() {
    let trees = [
        ("agree-method", Tree::level().with_method("session.write")),
        ("agree-section", Tree::level().with_section("updates", 10)),
        ("agree-arrival", Tree::level().with_arrival("added")),
        ("agree-metadata", Tree::level().with_metadata_member("note")),
        ("agree-host", Tree::level().with_host("fixture-host/4")),
        (
            "agree-several",
            Tree::level()
                .with_method("session.write")
                .with_section("updates", 10)
                .with_metadata_member("note")
                .with_arrival("added"),
        ),
    ];
    for (name, tree) in trees {
        let level = landing(name, &tree);
        passes(&level.run());
        assert!(
            matches!(check_of(&level), Ok(Outcome::Held { .. })),
            "{name}: the check holds where the guard passes"
        );
    }
}

#[test]
fn a_moved_reference_and_a_reorder_fail_the_guard_and_pass_the_check() {
    let mut moved = Tree::level();
    moved.schema["$defs"]["ForwardedCopy"] = moved.schema["$defs"]["ForwardedMutation"].clone();
    let release = moved.clone();
    moved.schema["$defs"]["ControlFrame"]["properties"]["mutation"]["$ref"] =
        json!("#/$defs/ForwardedCopy");
    let level_moved = level("agree-moved", &[release], &moved);
    assert_eq!(level_moved.run().exit, 1);
    assert!(matches!(check_of(&level_moved), Ok(Outcome::Held { .. })));

    let release = Tree::level().with_method("session.write");
    let mut reordered = release.clone();
    reordered.schema["$defs"]["Method"]["oneOf"]
        .as_array_mut()
        .expect("a list")
        .reverse();
    let level_reordered = level("agree-reorder", &[release], &reordered);
    assert_eq!(level_reordered.run().exit, 1);
    assert!(matches!(
        check_of(&level_reordered),
        Ok(Outcome::Held { .. })
    ));
}

#[test]
fn releases_with_the_same_inputs_run_once_and_others_run_each() {
    let same = level("same", &[Tree::level(), Tree::level()], &Tree::level());
    let report = same.run();
    passes(&report);
    assert!(
        report.text.ends_with("== guard passed releases 2 runs 1\n"),
        "{}",
        report.text
    );

    let first = Tree::level().with_method("session.write");
    let head = first.clone().with_method("session.close");
    let apart = level("apart", &[Tree::level(), first], &head);
    let report = apart.run();
    passes(&report);
    assert!(
        report.text.ends_with("== guard passed releases 2 runs 2\n"),
        "{}",
        report.text
    );
}

#[test]
fn a_release_tag_that_origin_does_not_hold_is_refused_before_any_run() {
    let repo = Repo::new("local-tag");
    let first = repo.commit(&Tree::level(), "release 0");
    repo.release(&first);
    let second = repo.commit(&Tree::level(), "release 1");
    let local = repo.release_here(&second);
    let head = repo.commit(&Tree::level(), "after");
    let level = Level {
        repo,
        head,
        tree: Tree::level(),
    };
    let report = level.run();
    assert_eq!(report.exit, 1, "{}", report.text);
    assert!(
        report
            .text
            .contains("fail level this checkout's release tags are not origin's"),
        "{}",
        report.text
    );
    assert!(
        report
            .text
            .ends_with("== guard refused releases 2 runs 0\n"),
        "{} ({local})",
        report.text
    );
}

#[test]
fn a_release_whose_commit_states_another_version_than_its_tag_is_refused() {
    let mut other = Tree::level();
    other.version = "0.79.1";
    let level = level("version", &[other], &Tree::level());
    let report = level.run();
    assert_eq!(report.exit, 1, "{}", report.text);
    assert!(
        report
            .text
            .contains("names version 0.79.0 and its commit states 0.79.1"),
        "{}",
        report.text
    );
    assert!(
        report
            .text
            .ends_with("== guard refused releases 1 runs 0\n"),
        "{}",
        report.text
    );
}

#[test]
fn the_mode_exits_0_for_a_landing_that_passes_1_for_one_that_fails_and_2_for_an_input_it_cannot_read()
 {
    let passing = landing("exit-0", &Tree::level().with_section("updates", 10));
    assert_eq!(passing.run().exit, 0);

    let mut changed = Tree::level();
    changed.limits = "pub const MAX_FRAME_BYTES: u32 = 2_097_152;\n";
    assert_eq!(landing("exit-1", &changed).run().exit, 1);

    // A release whose lock is not a document.
    let repo = Repo::new("exit-2");
    repo.commit(&Tree::level(), "release 0");
    repo.write("stored-formats.lock", "not a lock\n");
    repo.write("note", "a lock that does not read");
    repo.git(&["add", "-A"]);
    repo.git(&["commit", "-q", "-m", "a lock that does not read"]);
    let broken = repo.git(&["rev-parse", "HEAD"]).trim().to_owned();
    repo.release(&broken);
    let head = repo.commit(&Tree::level(), "after");
    let unread = Level {
        repo,
        head,
        tree: Tree::level(),
    };
    let report = unread.run();
    assert_eq!(report.exit, 2, "{}", report.text);
    assert!(report.text.starts_with("== error "), "{}", report.text);

    // A commit that does not exist is no head.
    let report = crate::guard::at_commit(&passing.repo.directory, "no-such-commit");
    assert_eq!(report.exit, 2, "{}", report.text);
}
