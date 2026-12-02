//! The census, against temporary git repositories that have a local bare origin: a release tag, a
//! later commit, and the inputs the census reads at both.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{Value, json};

use crate::census::{CensusOptions, CensusReport, census, check_identities};
use crate::command_line::Crawls;
use crate::public_contract::DIALECT;
use crate::{Invocation, invocation};

/// The record of the table of public majors a tree commits, one row of it.
#[derive(Clone)]
struct Major {
    major: u16,
    versions: Vec<&'static str>,
    replaced: Option<&'static str>,
    supported_until: Option<&'static str>,
    retired: bool,
}

impl Major {
    fn first() -> Self {
        Self {
            major: 1,
            versions: vec!["1.0"],
            replaced: None,
            supported_until: None,
            retired: false,
        }
    }

    fn source(&self) -> String {
        let versions: Vec<String> = self
            .versions
            .iter()
            .map(|version| {
                let (major, minor) = version.split_once('.').expect("major.minor");
                format!("ProtocolVersion::new({major}, {minor})")
            })
            .collect();
        let day = |day: Option<&str>| match day {
            Some(day) => format!("Some(\"{day}\")"),
            None => "None".to_owned(),
        };
        format!(
            "    PublicMajor {{\n        major: {},\n        versions: &[{}],\n        replaced: {},\n        \
             supported_until: {},\n        retired: {},\n    }},\n",
            self.major,
            versions.join(", "),
            day(self.replaced),
            day(self.supported_until),
            self.retired,
        )
    }
}

/// What a commit holds of the record of the release below its level.
#[derive(Clone, PartialEq)]
enum Record {
    /// No file.
    Absent,
    /// The record that names the release the base of the pair is.
    Matching,
    /// A file with this text.
    Text(String),
}

/// What one commit of the fixture repository holds: the files the census reads. A `None` is a file
/// the commit does not have.
#[derive(Clone)]
struct Tree {
    version: &'static str,
    schema: Option<Value>,
    worker: Option<Value>,
    authority: Option<Value>,
    sdk: Option<Value>,
    contract: Option<Value>,
    wit: Option<String>,
    /// The plugin host protocol names the source declares: one name is a constant, more are a list.
    host: Option<&'static str>,
    majors: Option<Vec<Major>>,
    /// `stored-formats.lock`.
    lock: Option<Value>,
    /// The source of a file of the wire crate that holds limit constants; none where it is empty.
    limits: &'static str,
    /// Further files of the wire crate: each one's path below `crates/kr-protocol/src` and its source.
    wire_files: &'static [(&'static str, &'static str)],
    /// The source of a file of another crate; none where it is empty.
    elsewhere: &'static str,
    record: Record,
    /// The recorded frames of the fourth plugin host protocol, as the text of the file.
    frames: Option<String>,
}

fn protocol(definitions: Value, properties: Value) -> Value {
    json!({
        "$schema": DIALECT,
        "title": "Protocol",
        "description": "The protocol.",
        "type": "object",
        "properties": properties,
        "$defs": definitions,
    })
}

fn worker(surface: &[&str], peer: &[&str], methods: &[&str], events: &[&str]) -> Value {
    json!({
        "surface_roots": surface,
        "peer_roots": peer,
        "methods": methods
            .iter()
            .map(|name| json!({ "name": name, "params": "PeerParams", "result": "PeerResult" }))
            .collect::<Vec<Value>>(),
        "events": events
            .iter()
            .map(|name| json!({ "name": name, "payload": "PeerResult" }))
            .collect::<Vec<Value>>(),
    })
}

fn authority(rows: &[(&str, &str)], count: u64, denied: bool) -> Value {
    json!({
        "description": "One authority entry for each method.",
        "method_count": count,
        "methods": rows
            .iter()
            .map(|(method, effect)| json!({ "method": method, "name": method, "effect": effect }))
            .collect::<Vec<Value>>(),
        "unlisted_methods_are_denied": denied,
    })
}

fn contract(version: &str) -> Value {
    json!({
        "sdk_version": version,
        "wit_version": "0.1.0",
        "arrivals": [{ "definition": "Manifest", "member": "name", "sdk_version": "0.1.5" }],
        "capabilities": ["read", "write"],
    })
}

const WIT: &str = "package kalareach:plugin@0.1.0;\n\ninterface host {\n  read: func();\n}\n";

/// Where a commit keeps the recorded frames of the fourth plugin host protocol.
const FRAMES_PATH: &str = "crates/kr-plugin-service/tests/recorded/host-4-frames.json";

/// A session of the recorded frames: two frames kept as bytes, one kept as its length and digest,
/// two notices and the shape of one exchange.
fn frames_session() -> Value {
    json!({
        "frames": [
            { "connection": 0, "kind": "request:hello", "hex": "a164626f6479a0" },
            { "connection": 0, "kind": "response:hello", "hex": "a164626f6479a1" },
            {
                "connection": 1,
                "kind": "response:document",
                "length": 9000,
                "digest": "0f1e2d3c4b5a69788796a5b4c3d2e1f00f1e2d3c4b5a69788796a5b4c3d2e1f0",
            },
        ],
        "notices": ["notice:document", "notice:gap"],
        "shape": [["request:hello", "response:hello"]],
    })
}

/// The smallest record of the frames that reads: the two sessions and the two descriptors.
fn frames_record() -> Value {
    json!({
        "open": frames_session(),
        "closed": frames_session(),
        "descriptors": {
            "descriptor-3-served-by-the-test": { "protocol": "fixture-host/3" },
            "descriptor-4-stated-by-the-hello": { "protocol": "fixture-host/4" },
        },
    })
}

/// A store of the lock, with the values the lock holds for each member of its entry.
fn store(
    scope: &str,
    name: &str,
    version: u64,
    migrates_from: u64,
    reads_through: Option<u64>,
) -> Value {
    let mut entry = json!({
        "store": name,
        "scope": scope,
        "path": format!("{name}/*.json"),
        "recording": { "kind": "json_member", "member": "version", "absent": 0 },
        "version": version,
        "migrates_from": migrates_from,
    });
    if let Some(through) = reads_through {
        entry["reads_through"] = json!(through);
    }
    json!({
        "entry": entry,
        "digest": "229a74397c636e7453e591bc3c9bd0df702823e8e6d8b67f7e8b27363cbfe672",
        "kept": ["Record", "Result (crates/kr-controller/src/records.rs)"],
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

fn lock(stores: Vec<Value>, named: Vec<Value>) -> Value {
    json!({ "format": 1, "stores": stores, "named": named })
}

impl Tree {
    /// A tree at `version` that every input of the census can be read from.
    fn at(version: &'static str) -> Self {
        Self {
            version,
            schema: Some(protocol(
                json!({
                    "Existing": {
                        "type": "object",
                        "properties": { "id": { "type": "string" } },
                        "required": ["id"],
                    },
                }),
                json!({}),
            )),
            worker: Some(worker(
                &["ControlFrame"],
                &["PeerParams", "PeerResult"],
                &["session.read"],
                &["session.output"],
            )),
            authority: Some(authority(&[("session.read", "read")], 1, true)),
            sdk: Some(protocol(
                json!({ "Manifest": { "type": "object", "properties": { "name": { "type": "string" } } } }),
                json!({}),
            )),
            contract: Some(contract("0.1.6")),
            wit: Some(WIT.to_owned()),
            host: Some("fixture-host/3"),
            majors: Some(vec![Major::first()]),
            lock: Some(lock(
                vec![store("environment", "agent-tools", 1, 0, None)],
                vec![named(
                    "environment",
                    "*.partial",
                    "a temporary file an interrupted write left",
                )],
            )),
            limits: "",
            wire_files: &[],
            elsewhere: "",
            record: Record::Absent,
            frames: Some(
                serde_json::to_string_pretty(&frames_record()).expect("the recorded frames"),
            ),
        }
    }

    fn with_schema(self, definitions: Value, properties: Value) -> Self {
        Self {
            schema: Some(protocol(definitions, properties)),
            ..self
        }
    }
}

struct Repo {
    directory: PathBuf,
    origin: PathBuf,
}

impl Repo {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "kr-protocol-gen-census-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let (directory, origin) = (root.join("work"), root.join("origin.git"));
        std::fs::create_dir_all(&directory).expect("a directory");
        std::fs::create_dir_all(&origin).expect("a directory");
        let repo = Self { directory, origin };
        repo.git_in(&repo.origin, &["init", "-q", "--bare", "-b", "main"]);
        repo.git(&["init", "-q", "-b", "main"]);
        repo.git(&[
            "remote",
            "add",
            "origin",
            &repo.origin.display().to_string(),
        ]);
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

    /// Writes `contents` at `path`, or removes the file where there are none.
    fn put(&self, path: &str, contents: Option<String>) {
        match contents {
            Some(contents) => self.write(path, &contents),
            None => {
                let _ = std::fs::remove_file(self.directory.join(path));
            }
        }
    }

    /// A commit holding `tree`; its full hash.
    fn commit(&self, tree: &Tree, note: &str) -> String {
        // The wire crate's files of the commit before are not the files of this one.
        let _ = std::fs::remove_dir_all(self.directory.join("crates/kr-protocol/src"));
        let pretty = |value: &Option<Value>| {
            value
                .as_ref()
                .map(|value| serde_json::to_string_pretty(value).expect("text"))
        };
        self.write(
            "packages/protocol/package.json",
            &format!("{{\"version\": \"{}\"}}\n", tree.version),
        );
        self.put(
            "packages/protocol/schema/kalareach-protocol.schema.json",
            pretty(&tree.schema),
        );
        self.put(
            "packages/plugin-sdk/schema/kalareach-plugin-sdk.schema.json",
            pretty(&tree.sdk),
        );
        self.put(
            "packages/plugin-sdk/schema/package-contract.json",
            pretty(&tree.contract),
        );
        self.put(
            "packages/protocol/schema/method-authority.json",
            pretty(&tree.authority),
        );
        self.put(
            "crates/kr-protocol/worker-surface.json",
            tree.worker.as_ref().map(Value::to_string),
        );
        self.put(
            "packages/plugin-sdk/wit/kalareach-plugin.wit",
            tree.wit.clone(),
        );
        self.put(
            "crates/kr-protocol/src/retained.rs",
            tree.host.map(|host| {
                // One name is stated as a name, as every release before the list does; more are a list.
                if host.contains(',') {
                    let names: String = host
                        .split(',')
                        .map(|name| format!("\"{name}\", "))
                        .collect();
                    format!("pub const PLUGIN_HOST_PROTOCOLS: &[&str] = &[{names}];\n")
                } else {
                    format!("pub const PLUGIN_HOST_PROTOCOL: &str = \"{host}\";\n")
                }
            }),
        );
        self.put(
            "crates/kr-protocol/src/hello.rs",
            tree.majors.as_ref().map(|majors| {
                let newest = majors.iter().map(|row| row.major).max().expect("a row");
                let rows: String = majors.iter().map(Major::source).collect();
                format!(
                    "pub const PROTOCOL_VERSION: ProtocolVersion = ProtocolVersion::new({newest}, 0);\n\n\
                     pub const PUBLIC_MAJORS: &[PublicMajor] = &[\n{rows}];\n"
                )
            }),
        );
        self.put("stored-formats.lock", pretty(&tree.lock));
        self.put(FRAMES_PATH, tree.frames.clone());
        self.put(
            "crates/kr-protocol/src/wire_limits.rs",
            (!tree.limits.is_empty()).then(|| tree.limits.to_owned()),
        );
        for (path, source) in tree.wire_files {
            self.write(&format!("crates/kr-protocol/src/{path}"), source);
        }
        self.put(
            "crates/kr-other/src/lib.rs",
            (!tree.elsewhere.is_empty()).then(|| tree.elsewhere.to_owned()),
        );
        self.put(
            "crates/kr-protocol/retained/0.78/RELEASE",
            match &tree.record {
                Record::Text(text) => Some(text.clone()),
                Record::Absent | Record::Matching => None,
            },
        );
        self.write("note", note);
        self.git(&["add", "-A"]);
        self.git(&["commit", "-q", "-m", note]);
        self.git(&["rev-parse", "HEAD"]).trim().to_owned()
    }

    /// Tags `commit` as the release of `version`, here and on origin; the tag.
    fn release(&self, version: &str, commit: &str) -> String {
        let tag = format!("packages/v{version}+{}", &commit[..12]);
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

/// The record the head of a pair commits for the release before it.
fn matching_record(tag: &str, commit: &str) -> String {
    format!(
        "release={}\ncommit={commit}\nreleased=2026-11-23T07:40:22+02:00\nsource=the committer date of the commit\n",
        tag.strip_prefix("packages/v").expect("a release tag")
    )
}

/// A release at the base and a commit after it.
struct Pair {
    repo: Repo,
    tag: String,
    base: String,
    head: String,
}

fn pair(name: &str, base: &Tree, head: &Tree) -> Pair {
    let repo = Repo::new(name);
    let base_commit = repo.commit(base, "the release");
    let tag = repo.release(base.version, &base_commit);
    let mut head_tree = head.clone();
    if head_tree.record == Record::Matching {
        head_tree.record = Record::Text(matching_record(&tag, &base_commit));
    }
    let head_commit = repo.commit(&head_tree, "after");
    Pair {
        repo,
        tag,
        base: base_commit,
        head: head_commit,
    }
}

fn options(base: &str, head: &str) -> CensusOptions {
    CensusOptions {
        base: base.to_owned(),
        head: head.to_owned(),
        complete: false,
        content: false,
        strict_base: false,
        command_line: None,
    }
}

fn run(repo: &Repo, base: &str, head: &str) -> CensusReport {
    census(&repo.directory, &options(base, head))
}

fn strict(repo: &Repo, base: &str, head: &str) -> CensusReport {
    census(
        &repo.directory,
        &CensusOptions {
            strict_base: true,
            ..options(base, head)
        },
    )
}

fn run_pair(fixture: &Pair) -> CensusReport {
    run(&fixture.repo, &fixture.tag, &fixture.head)
}

/// The lines of `report` that are records: no `== ` line and no `# ` line.
fn records(report: &CensusReport) -> Vec<&str> {
    report
        .text
        .lines()
        .filter(|line| !line.starts_with("== ") && !line.starts_with("# "))
        .collect()
}

/// The records of `input`, as key, kind and digest.
fn lines_of<'a>(report: &'a CensusReport, input: &str) -> Vec<(&'a str, &'a str, &'a str)> {
    records(report)
        .into_iter()
        .filter_map(|line| {
            let columns: Vec<&str> = line.split('\t').collect();
            (columns.len() == 4 && columns[0] == input)
                .then(|| (columns[1], columns[2], columns[3]))
        })
        .collect()
}

/// The digest of the record of `input` with `key` and `kind`, when there is one.
fn digest_of(report: &CensusReport, input: &str, key: &str, kind: &str) -> Option<String> {
    lines_of(report, input)
        .into_iter()
        .find(|line| line.0 == key && line.1 == kind)
        .map(|line| line.2.to_owned())
}

fn has(report: &CensusReport, input: &str, key: &str, kind: &str) -> bool {
    digest_of(report, input, key, kind).is_some()
}

/// The first 12 hex characters of the SHA-256 of `canonical`, which is written out by hand in each
/// case that checks a digest.
fn digest12(canonical: &str) -> String {
    kr_cbor::sha256(canonical.as_bytes())
        .iter()
        .take(6)
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn names_an_input(report: &CensusReport, input: &str) -> bool {
    report.errors.iter().any(|error| error.starts_with(input))
}

#[test]
fn census_prints_the_fixed_list_of_kinds() {
    let existing = json!({ "Existing": { "type": "object" } });
    let base = Tree::at("0.78.0").with_schema(existing.clone(), json!({}));
    let head = Tree::at("0.79.0").with_schema(existing, json!({}));
    let fixture = pair("kinds", &base, &head);
    let report = run_pair(&fixture);
    assert_eq!(report.exit, 0, "{:?}", report.errors);
    assert!(
        report.text.lines().any(|line| line
            == "== kinds added, removed, changed, definition added, definition removed, \
                definition changed, root-entry added, root-entry removed, root-entry changed, \
                root-keywords changed, walker added, walker removed, walker changed, required, text, \
                member, reach, update, not listed, absent"),
        "{}",
        report.text
    );
}

#[test]
fn census_prints_a_new_root_entry_that_names_an_existing_definition() {
    let definitions =
        json!({ "Existing": { "type": "object", "properties": { "id": { "type": "string" } } } });
    let base = Tree::at("0.78.0").with_schema(definitions.clone(), json!({}));
    let head = Tree::at("0.79.0").with_schema(
        definitions,
        json!({ "fresh": { "$ref": "#/$defs/Existing" } }),
    );
    let fixture = pair("root-entry", &base, &head);
    let report = run_pair(&fixture);
    assert_eq!(report.exit, 0, "{:?}", report.errors);
    assert!(!records(&report).is_empty(), "{}", report.text);
    let digest = digest_of(&report, "protocol", "$root.fresh", "root-entry added");
    assert_eq!(
        digest,
        Some(digest12(
            r##"{"after":{"$ref":"#/$defs/Existing"},"before":null,"kind":"root-entry added"}"##
        ))
    );
    // The definition it names is in both commits and does not move; the walker lists no arrival.
    let protocol = lines_of(&report, "protocol");
    assert_eq!(protocol.len(), 1, "{protocol:?}");
}

#[test]
fn census_prints_a_reference_moved_to_an_equal_definition() {
    let definitions = |target: &str| {
        json!({
            "EqualA": { "type": "string" },
            "EqualB": { "type": "string" },
            "Holder": {
                "type": "object",
                "properties": { "item": { "$ref": format!("#/$defs/{target}") } },
            },
        })
    };
    let base = Tree::at("0.78.0").with_schema(definitions("EqualA"), json!({}));
    let head = Tree::at("0.79.0").with_schema(definitions("EqualB"), json!({}));
    let fixture = pair("moved-reference", &base, &head);
    let report = run_pair(&fixture);
    assert_eq!(report.exit, 0, "{:?}", report.errors);
    assert!(!records(&report).is_empty(), "{}", report.text);
    assert_eq!(
        digest_of(&report, "protocol", "Holder", "definition changed"),
        Some(digest12(
            r##"{"after":{"properties":{"item":{"$ref":"#/$defs/EqualB"}},"type":"object"},"before":{"properties":{"item":{"$ref":"#/$defs/EqualA"}},"type":"object"},"kind":"definition changed"}"##
        ))
    );
    // The walker follows the reference and finds the two definitions equal: it has nothing to say.
    let protocol = lines_of(&report, "protocol");
    assert!(
        protocol
            .iter()
            .all(|line| !line.1.starts_with("walker") && line.1 != "required"),
        "{protocol:?}"
    );
}

#[test]
fn census_prints_a_required_change_apart_from_the_member_change() {
    let definitions = |changed: bool| {
        json!({
            "Definition": {
                "type": "object",
                "properties": { "member": { "type": if changed { "integer" } else { "string" } } },
                "required": if changed { json!(["member"]) } else { json!([]) },
            },
            "FlagOnly": {
                "type": "object",
                "properties": { "flag": { "type": "string" } },
                "required": if changed { json!(["flag"]) } else { json!([]) },
            },
            "Third": {
                "type": "object",
                "properties": {
                    "member": {
                        "type": if changed { "integer" } else { "string" },
                        "format": if changed { "time" } else { "date" },
                    },
                },
            },
        })
    };
    let base = Tree::at("0.78.0").with_schema(definitions(false), json!({}));
    let head = Tree::at("0.79.0").with_schema(definitions(true), json!({}));
    let fixture = pair("required-apart", &base, &head);
    let report = run_pair(&fixture);
    assert_eq!(report.exit, 0, "{:?}", report.errors);
    assert!(!records(&report).is_empty(), "{}", report.text);
    let required = digest_of(
        &report,
        "protocol",
        "Definition.member|now required",
        "required",
    );
    assert_eq!(
        required,
        Some(digest12(
            r#"{"at":"Definition.member","detail":"now required","kind":"required"}"#
        ))
    );
    let property = digest_of(
        &report,
        "protocol",
        "Definition.member|type",
        "walker changed",
    );
    assert_eq!(
        property,
        Some(digest12(
            r#"{"at":"Definition.member","detail":"type","kind":"walker changed"}"#
        ))
    );
    assert_ne!(required, property);
    let flag = digest_of(
        &report,
        "protocol",
        "FlagOnly.flag|now required",
        "required",
    );
    assert!(flag.is_some());
    assert_ne!(flag, required);
    assert!(has(
        &report,
        "protocol",
        "Third.member|type",
        "walker changed"
    ));
    assert!(has(
        &report,
        "protocol",
        "Third.member|format",
        "walker changed"
    ));
}

#[test]
fn census_refuses_two_lines_of_one_identity() {
    let first = "protocol\tAlpha\tdefinition added\t0123456789ab".to_owned();
    let other_key = "protocol\tBeta\tdefinition added\t0123456789ab".to_owned();
    let other_kind = "protocol\tAlpha\twalker added\t0123456789ab".to_owned();
    let other_digest = "protocol\tAlpha\tdefinition added\tba9876543210".to_owned();
    let distinct = [first.clone(), other_key, other_kind, other_digest];
    assert!(check_identities(&distinct).is_ok());
    let repeated = [first.clone(), first];
    assert!(check_identities(&repeated).is_err());
}

#[test]
fn census_prints_an_optional_member_of_a_read_only_metadata_object() {
    let definitions = |extra: bool, marked: bool| {
        let mut meta = json!({
            "type": "object",
            "properties": { "id": { "type": "string" } },
            "required": ["id"],
        });
        if marked {
            meta["x-kalareach-read-only-metadata"] = json!(true);
        }
        if extra {
            meta["properties"]["extra"] = json!({ "type": "string" });
        }
        json!({ "Meta": meta })
    };
    let base = Tree::at("0.78.0").with_schema(definitions(false, true), json!({}));
    let head = Tree::at("0.79.0").with_schema(definitions(true, true), json!({}));
    // The premise: the public contract's own report leaves this member out, because an earlier
    // reader skips a member of a read-only metadata object, and the marker alone is the reason:
    // the same two schemas without it report the member.
    let (old, new) = (
        base.schema.as_ref().expect("a schema"),
        head.schema.as_ref().expect("a schema"),
    );
    let rejected = crate::public_contract::compare(old, new).expect("both schemas are cut");
    assert!(
        !rejected.iter().any(|line| line.contains("Meta.extra")),
        "{rejected:?}"
    );
    let unmarked_old = protocol(definitions(false, false), json!({}));
    let unmarked_new = protocol(definitions(true, false), json!({}));
    let rejected = crate::public_contract::compare(&unmarked_old, &unmarked_new)
        .expect("both schemas are cut");
    assert!(
        rejected.iter().any(|line| line.contains("Meta.extra")),
        "{rejected:?}"
    );
    let fixture = pair("read-only-metadata", &base, &head);
    let report = run_pair(&fixture);
    assert_eq!(report.exit, 0, "{:?}", report.errors);
    assert!(!records(&report).is_empty(), "{}", report.text);
    // The public contract's report drops this member, because an earlier reader skips it.
    assert!(has(
        &report,
        "protocol",
        "Meta.extra|a member",
        "walker added"
    ));
    assert!(has(&report, "protocol", "Meta", "definition changed"));
}

#[test]
fn census_exits_2_for_an_input_absent_at_the_head() {
    let whole = Tree::at("0.79.0");
    let variants: Vec<(&str, Tree)> = vec![
        (
            "protocol",
            Tree {
                schema: None,
                ..whole.clone()
            },
        ),
        (
            "worker-table",
            Tree {
                worker: None,
                ..whole.clone()
            },
        ),
        (
            "method-authority",
            Tree {
                authority: None,
                ..whole.clone()
            },
        ),
        (
            "sdk",
            Tree {
                sdk: None,
                ..whole.clone()
            },
        ),
        (
            "package-contract",
            Tree {
                contract: None,
                ..whole.clone()
            },
        ),
        (
            "wit",
            Tree {
                wit: None,
                ..whole.clone()
            },
        ),
        (
            "lock",
            Tree {
                lock: None,
                ..whole.clone()
            },
        ),
        (
            "plugin-host",
            Tree {
                host: None,
                ..whole.clone()
            },
        ),
        (
            "public-majors",
            Tree {
                majors: None,
                ..whole.clone()
            },
        ),
        (
            "host-record",
            Tree {
                frames: None,
                ..whole.clone()
            },
        ),
    ];
    let repo = Repo::new("absent-head");
    let base_commit = repo.commit(&Tree::at("0.78.0"), "the release");
    let tag = repo.release("0.78.0", &base_commit);
    let control = repo.commit(&whole, "every input");
    let report = run(&repo, &tag, &control);
    assert_eq!(report.exit, 0, "{:?}", report.errors);
    for (input, tree) in &variants {
        let head = repo.commit(tree, input);
        let report = run(&repo, &tag, &head);
        assert_eq!(report.exit, 2, "{input}: {}", report.text);
        assert!(
            names_an_input(&report, input),
            "{input}: {:?}",
            report.errors
        );
        assert!(records(&report).is_empty(), "{input}: {}", report.text);
    }
}

#[test]
fn census_exits_2_for_a_base_input_absent() {
    let whole = Tree::at("0.78.0");
    let variants: Vec<(&str, Tree)> = vec![
        (
            "protocol",
            Tree {
                schema: None,
                ..whole.clone()
            },
        ),
        (
            "worker-table",
            Tree {
                worker: None,
                ..whole.clone()
            },
        ),
        (
            "method-authority",
            Tree {
                authority: None,
                ..whole.clone()
            },
        ),
        (
            "sdk",
            Tree {
                sdk: None,
                ..whole.clone()
            },
        ),
        (
            "package-contract",
            Tree {
                contract: None,
                ..whole.clone()
            },
        ),
        (
            "wit",
            Tree {
                wit: None,
                ..whole.clone()
            },
        ),
        (
            "plugin-host",
            Tree {
                host: None,
                ..whole.clone()
            },
        ),
        (
            "public-majors",
            Tree {
                majors: None,
                ..whole.clone()
            },
        ),
    ];
    let repo = Repo::new("absent-base");
    let mut bases = Vec::new();
    for (input, tree) in &variants {
        let commit = repo.commit(tree, input);
        bases.push((*input, repo.release("0.78.0", &commit)));
    }
    let control_commit = repo.commit(&whole, "every input");
    let control = repo.release("0.78.0", &control_commit);
    let head = repo.commit(&Tree::at("0.79.0"), "after");
    let report = run(&repo, &control, &head);
    assert_eq!(report.exit, 0, "{:?}", report.errors);
    for (input, tag) in &bases {
        let report = run(&repo, tag, &head);
        assert_eq!(report.exit, 2, "{input}: {}", report.text);
        assert!(
            names_an_input(&report, input),
            "{input}: {:?}",
            report.errors
        );
        assert!(records(&report).is_empty(), "{input}: {}", report.text);
    }
}

#[test]
fn census_prints_one_absent_line_for_a_file_that_a_release_below_the_first_level_lacks() {
    let base = Tree {
        frames: None,
        ..Tree::at("0.78.0")
    };
    let fixture = pair("absent-line", &base, &Tree::at("0.79.0"));
    let report = run_pair(&fixture);
    assert_eq!(report.exit, 0, "{:?}", report.errors);
    let digest =
        digest12(r#"{"after":{"present":true},"before":{"present":false},"kind":"absent"}"#);
    assert_eq!(
        lines_of(&report, "host-record"),
        vec![(FRAMES_PATH, "absent", digest.as_str())],
        "{}",
        report.text
    );
    let wanted = format!(
        "== input host-record read {FRAMES_PATH} at {} only (absent at the base)",
        &fixture.head[..12]
    );
    assert!(
        report.text.lines().any(|line| line == wanted),
        "{}",
        report.text
    );
    for count in [
        "== count host-record absent 1",
        "== count host-record total 1",
    ] {
        assert!(
            report.text.lines().any(|line| line == count),
            "{count}: {}",
            report.text
        );
    }
    // The other inputs are read as before.
    assert!(
        report
            .text
            .lines()
            .any(|line| line.starts_with("== input lock read ")),
        "{}",
        report.text
    );
}

#[test]
fn census_exits_2_for_a_file_that_a_release_at_the_first_level_lacks() {
    let base = Tree {
        frames: None,
        ..Tree::at("0.79.0")
    };
    let fixture = pair("absent-first-level", &base, &Tree::at("0.80.0"));
    let report = run_pair(&fixture);
    assert_eq!(report.exit, 2, "{}", report.text);
    assert!(
        names_an_input(&report, "host-record"),
        "{:?}",
        report.errors
    );
    assert!(records(&report).is_empty(), "{}", report.text);
}

#[test]
fn census_exits_2_for_a_file_absent_at_the_head_whatever_the_base() {
    let without = |version: &'static str| Tree {
        frames: None,
        ..Tree::at(version)
    };
    for (name, base) in [
        ("base-has-it", Tree::at("0.78.0")),
        ("base-lacks-it", without("0.78.0")),
    ] {
        let fixture = pair(&format!("absent-head-{name}"), &base, &without("0.79.0"));
        let report = run_pair(&fixture);
        assert_eq!(report.exit, 2, "{name}: {}", report.text);
        assert!(
            report
                .errors
                .iter()
                .any(|error| error.starts_with("host-record")
                    && error.contains("absent at the head")),
            "{name}: {:?}",
            report.errors
        );
        assert!(records(&report).is_empty(), "{name}: {}", report.text);
    }
}

#[test]
fn census_reads_the_plugin_host_names_from_source_at_both_commits() {
    let base = Tree {
        host: Some("fixture-host/3"),
        ..Tree::at("0.78.0")
    };
    let more = Tree {
        host: Some("fixture-host/3,fixture-host/4"),
        ..Tree::at("0.79.0")
    };
    let moved = Tree {
        host: Some("fixture-host/4"),
        ..Tree::at("0.79.0")
    };
    let fixture = pair("plugin-host-more", &base, &more);
    let report = run_pair(&fixture);
    assert_eq!(report.exit, 0, "{:?}", report.errors);
    assert!(!records(&report).is_empty(), "{}", report.text);
    let host = lines_of(&report, "plugin-host");
    assert_eq!(host.len(), 1, "{host:?}");
    assert_eq!(
        digest_of(&report, "plugin-host", "fixture-host/4", "added"),
        Some(digest12(
            r#"{"after":"fixture-host/4","before":null,"kind":"added"}"#
        ))
    );
    let fixture = pair("plugin-host-moved", &base, &moved);
    let report = run_pair(&fixture);
    assert_eq!(report.exit, 0, "{:?}", report.errors);
    assert!(has(&report, "plugin-host", "fixture-host/3", "removed"));
    assert!(has(&report, "plugin-host", "fixture-host/4", "added"));
    assert_eq!(lines_of(&report, "plugin-host").len(), 2);
}

#[test]
fn census_prints_every_field_of_a_public_major_row() {
    let base = Tree::at("0.78.0");
    let changed = |row: Major| Tree {
        majors: Some(vec![row]),
        ..Tree::at("0.79.0")
    };
    let repo = Repo::new("public-majors");
    let base_commit = repo.commit(&base, "the release");
    let tag = repo.release("0.78.0", &base_commit);
    let unchanged = repo.commit(&Tree::at("0.79.0"), "unchanged");
    let control = run(&repo, &tag, &unchanged);
    assert_eq!(control.exit, 0, "{:?}", control.errors);
    assert!(lines_of(&control, "public-majors").is_empty());
    let variants = [
        (
            "versions",
            Major {
                versions: vec!["1.0", "1.1"],
                ..Major::first()
            },
        ),
        (
            "replaced",
            Major {
                replaced: Some("2026-03-01"),
                ..Major::first()
            },
        ),
        (
            "supported_until",
            Major {
                supported_until: Some("2027-03-01"),
                ..Major::first()
            },
        ),
        (
            "retired",
            Major {
                retired: true,
                ..Major::first()
            },
        ),
    ];
    let mut digests = Vec::new();
    for (field, row) in variants {
        let head = repo.commit(&changed(row), field);
        let report = run(&repo, &tag, &head);
        assert_eq!(report.exit, 0, "{field}: {:?}", report.errors);
        assert!(!records(&report).is_empty(), "{field}: {}", report.text);
        let digest = digest_of(&report, "public-majors", "major:1", "changed");
        assert!(digest.is_some(), "{field}: {}", report.text);
        digests.push(digest);
        // The digest of the table's source is a line of its own.
        assert!(
            has(&report, "public-majors", "digest", "changed"),
            "{field}: {}",
            report.text
        );
    }
    assert_eq!(
        digests[3],
        Some(digest12(
            r#"{"after":"major=1 versions=1.0 replaced=- supported_until=- retired=true","before":"major=1 versions=1.0 replaced=- supported_until=- retired=false","kind":"changed"}"#
        ))
    );
    for (at, digest) in digests.iter().enumerate() {
        assert!(!digests[..at].contains(digest), "{digests:?}");
    }
}

#[test]
fn census_prints_the_worker_roots_and_peer_roots() {
    let base = Tree {
        worker: Some(worker(
            &["A", "B"],
            &["P", "Q"],
            &["session.read"],
            &["session.output"],
        )),
        ..Tree::at("0.78.0")
    };
    let repo = Repo::new("worker-roots");
    let base_commit = repo.commit(&base, "the release");
    let tag = repo.release("0.78.0", &base_commit);
    let surface = repo.commit(
        &Tree {
            worker: Some(worker(
                &["A", "B", "C"],
                &["P", "Q"],
                &["session.read"],
                &["session.output"],
            )),
            ..Tree::at("0.79.0")
        },
        "a surface root",
    );
    let report = run(&repo, &tag, &surface);
    assert_eq!(report.exit, 0, "{:?}", report.errors);
    assert!(!records(&report).is_empty(), "{}", report.text);
    assert!(has(&report, "worker-table", "surface_roots:C", "added"));
    assert_eq!(
        lines_of(&report, "worker-table").len(),
        1,
        "{}",
        report.text
    );
    let peer = repo.commit(
        &Tree {
            worker: Some(worker(
                &["A", "B"],
                &["P", "R"],
                &["session.read"],
                &["session.output"],
            )),
            ..Tree::at("0.79.0")
        },
        "a peer root",
    );
    let report = run(&repo, &tag, &peer);
    assert_eq!(report.exit, 0, "{:?}", report.errors);
    assert!(has(&report, "worker-table", "peer_roots:Q", "removed"));
    assert!(has(&report, "worker-table", "peer_roots:R", "added"));
    assert_eq!(
        lines_of(&report, "worker-table").len(),
        2,
        "{}",
        report.text
    );
}

#[test]
fn census_prints_the_wit_as_one_keyed_line_with_comment_lines_for_its_diff() {
    let changed = "package kalareach:plugin@0.1.0;\n\ninterface host {\n  read: func();\n  write: func();\n}\n";
    let base = Tree::at("0.78.0");
    let head = Tree {
        wit: Some(changed.to_owned()),
        ..Tree::at("0.79.0")
    };
    let fixture = pair("wit", &base, &head);
    let report = run_pair(&fixture);
    assert_eq!(report.exit, 0, "{:?}", report.errors);
    assert!(!records(&report).is_empty(), "{}", report.text);
    let wit = lines_of(&report, "wit");
    assert_eq!(wit.len(), 1, "{wit:?}");
    assert_eq!(wit[0].0, "kalareach-plugin.wit");
    assert_eq!(wit[0].1, "changed");
    assert_eq!(
        wit[0].2,
        digest12(&format!(
            r#"{{"after":{},"before":{},"kind":"changed"}}"#,
            Value::from(changed),
            Value::from(WIT)
        ))
    );
    let comments: Vec<&str> = report
        .text
        .lines()
        .filter(|line| line.starts_with("# "))
        .collect();
    assert!(comments.contains(&"# +  write: func();"), "{comments:?}");
    // The diff follows the keyed line, and every line of it is a comment.
    let text: Vec<&str> = report.text.lines().collect();
    let at = text
        .iter()
        .position(|line| line.starts_with("wit\t"))
        .expect("the keyed line");
    assert!(text[at + 1].starts_with("# "), "{}", text[at + 1]);
    // An input that does not change prints neither.
    let unchanged = pair("wit-unchanged", &base, &Tree::at("0.79.0"));
    let report = run_pair(&unchanged);
    assert_eq!(report.exit, 0, "{:?}", report.errors);
    assert!(lines_of(&report, "wit").is_empty());
    assert!(!report.text.lines().any(|line| line.starts_with("# ")));
}

#[test]
fn census_exits_2_when_the_base_is_no_release_tag() {
    let fixture = pair("no-release-tag", &Tree::at("0.78.0"), &Tree::at("0.79.0"));
    let control = run_pair(&fixture);
    assert_eq!(control.exit, 0, "{:?}", control.errors);
    let by_commit = run(&fixture.repo, &fixture.base, &fixture.head);
    assert_eq!(by_commit.exit, 2, "{}", by_commit.text);
    let by_branch = run(&fixture.repo, "main", &fixture.head);
    assert_eq!(by_branch.exit, 2, "{}", by_branch.text);
    assert!(records(&by_branch).is_empty());
}

#[test]
fn census_prints_the_base_check_and_fails_it_in_strict() {
    let head = Tree {
        record: Record::Matching,
        ..Tree::at("0.79.0")
    };
    let fixture = pair("base-check", &Tree::at("0.78.0"), &head);
    let release = fixture.tag.strip_prefix("packages/v").expect("a tag");
    let line = format!(
        "== base {} {} predecessor {} retained-release {release} agree yes",
        fixture.tag, fixture.base, fixture.tag
    );
    let report = run_pair(&fixture);
    assert_eq!(report.exit, 0, "{:?}", report.errors);
    assert!(
        report.text.lines().any(|found| found == line),
        "{}",
        report.text
    );
    let control = strict(&fixture.repo, &fixture.tag, &fixture.head);
    assert_eq!(control.exit, 0, "{:?}", control.errors);
    // One isolated disagreement: the head's record names another commit.
    let other = fixture.repo.commit(
        &Tree {
            record: Record::Text(matching_record(&fixture.tag, &fixture.head)),
            ..Tree::at("0.79.0")
        },
        "a record of another commit",
    );
    let loose = run(&fixture.repo, &fixture.tag, &other);
    assert_eq!(loose.exit, 0, "{:?}", loose.errors);
    assert!(
        loose
            .text
            .lines()
            .any(|found| found.starts_with("== base ") && found.ends_with(" agree no")),
        "{}",
        loose.text
    );
    let refused = strict(&fixture.repo, &fixture.tag, &other);
    assert_eq!(refused.exit, 2, "{}", refused.text);
}

#[test]
fn census_content_holds_no_header_line() {
    let definitions = |extra: bool| {
        let mut definitions = json!({ "Existing": { "type": "object" } });
        if extra {
            definitions["Fresh"] = json!({ "type": "string", "description": "A new one." });
        }
        definitions
    };
    let base = Tree::at("0.78.0").with_schema(definitions(false), json!({}));
    let head = Tree {
        wit: Some(
            "package kalareach:plugin@0.1.0;\n\ninterface host {\n  read: func();\n  write: func();\n}\n"
                .to_owned(),
        ),
        ..Tree::at("0.79.0").with_schema(definitions(true), json!({}))
    };
    let fixture = pair("content", &base, &head);
    let report = run_pair(&fixture);
    assert_eq!(report.exit, 0, "{:?}", report.errors);
    assert!(
        report.text.starts_with("== census base "),
        "{}",
        report.text
    );
    assert!(report.text.lines().any(|line| line.starts_with("# ")));
    let content = census(
        &fixture.repo.directory,
        &CensusOptions {
            content: true,
            ..options(&fixture.tag, &fixture.head)
        },
    );
    assert_eq!(content.exit, 0, "{:?}", content.errors);
    assert!(!content.text.is_empty());
    assert!(
        content
            .text
            .lines()
            .all(|line| !line.starts_with("== ") && !line.starts_with("# ")),
        "{}",
        content.text
    );
    let expected: String = records(&report)
        .iter()
        .map(|line| format!("{line}\n"))
        .collect();
    assert_eq!(content.text, expected);
}

#[test]
fn census_refuses_a_key_that_holds_a_tab() {
    let definitions =
        |name: &str| json!({ "Existing": { "type": "object" }, name: { "type": "string" } });
    let base =
        Tree::at("0.78.0").with_schema(json!({ "Existing": { "type": "object" } }), json!({}));
    let repo = Repo::new("tab-key");
    let base_commit = repo.commit(&base, "the release");
    let tag = repo.release("0.78.0", &base_commit);
    let control = repo.commit(
        &Tree::at("0.79.0").with_schema(definitions("Good Name"), json!({})),
        "a name with a space",
    );
    let report = run(&repo, &tag, &control);
    assert_eq!(report.exit, 0, "{:?}", report.errors);
    assert!(has(&report, "protocol", "Good Name", "definition added"));
    for name in ["Bad\tName", "Bad\nName"] {
        let head = repo.commit(
            &Tree::at("0.79.0").with_schema(definitions(name), json!({})),
            "an unprintable name",
        );
        let report = run(&repo, &tag, &head);
        assert_eq!(report.exit, 2, "{name:?}: {}", report.text);
        assert!(!report.errors.is_empty());
        assert!(records(&report).is_empty(), "{name:?}: {}", report.text);
    }
}

#[test]
fn census_prints_a_changed_method_authority_row_and_top_level_member() {
    let base = Tree {
        authority: Some(authority(
            &[("session.read", "read"), ("session.gone", "read")],
            2,
            true,
        )),
        ..Tree::at("0.78.0")
    };
    let head = Tree {
        authority: Some(authority(
            &[("session.read", "write"), ("session.write", "write")],
            2,
            false,
        )),
        ..Tree::at("0.79.0")
    };
    let head = Tree {
        authority: head.authority.map(|mut document| {
            document["method_count"] = json!(3);
            document
        }),
        ..head
    };
    let fixture = pair("method-authority", &base, &head);
    let report = run_pair(&fixture);
    assert_eq!(report.exit, 0, "{:?}", report.errors);
    assert!(!records(&report).is_empty(), "{}", report.text);
    assert!(has(
        &report,
        "method-authority",
        "methods:session.read",
        "changed"
    ));
    assert!(has(
        &report,
        "method-authority",
        "methods:session.write",
        "added"
    ));
    assert!(has(
        &report,
        "method-authority",
        "methods:session.gone",
        "removed"
    ));
    assert!(has(&report, "method-authority", "method_count", "changed"));
    assert!(has(
        &report,
        "method-authority",
        "unlisted_methods_are_denied",
        "changed"
    ));
    // A keyed list prints its rows and no line of its own; a member that did not change prints nothing.
    let lines = lines_of(&report, "method-authority");
    assert_eq!(lines.len(), 5, "{lines:?}");
}

#[test]
fn census_prints_a_changed_package_contract_member() {
    let base = Tree::at("0.78.0");
    let mut document = contract("0.1.7");
    document["arrivals"] = json!([
        { "definition": "Manifest", "member": "name", "sdk_version": "0.1.5" },
        { "definition": "Manifest", "member": "kind", "sdk_version": "0.1.7" },
    ]);
    document["acp_launch"] = json!({ "timeout": 5 });
    document
        .as_object_mut()
        .expect("an object")
        .remove("wit_version");
    let head = Tree {
        contract: Some(document),
        ..Tree::at("0.79.0")
    };
    let fixture = pair("package-contract", &base, &head);
    let report = run_pair(&fixture);
    assert_eq!(report.exit, 0, "{:?}", report.errors);
    assert!(!records(&report).is_empty(), "{}", report.text);
    assert!(has(&report, "package-contract", "sdk_version", "changed"));
    assert!(has(&report, "package-contract", "arrivals", "changed"));
    assert!(has(&report, "package-contract", "acp_launch", "added"));
    assert!(has(&report, "package-contract", "wit_version", "removed"));
    // A list is one line, and `capabilities` did not change.
    assert_eq!(lines_of(&report, "package-contract").len(), 4);
}

#[test]
fn census_prints_a_new_sdk_definition_and_member() {
    let manifest = |extra: bool| {
        let mut manifest =
            json!({ "type": "object", "properties": { "name": { "type": "string" } } });
        if extra {
            manifest["properties"]["added"] = json!({ "type": "string" });
        }
        manifest
    };
    let base = Tree {
        sdk: Some(protocol(json!({ "Manifest": manifest(false) }), json!({}))),
        ..Tree::at("0.78.0")
    };
    let head = Tree {
        sdk: Some(protocol(
            json!({ "Manifest": manifest(true), "Fresh": { "type": "string" } }),
            json!({}),
        )),
        ..Tree::at("0.79.0")
    };
    let fixture = pair("sdk", &base, &head);
    let report = run_pair(&fixture);
    assert_eq!(report.exit, 0, "{:?}", report.errors);
    assert!(!records(&report).is_empty(), "{}", report.text);
    assert!(has(&report, "sdk", "Fresh", "definition added"));
    assert!(has(&report, "sdk", "Manifest", "definition changed"));
    assert!(has(
        &report,
        "sdk",
        "Manifest.added|a member",
        "walker added"
    ));
    assert!(has(&report, "sdk", "Fresh#text", "text"));
    assert!(lines_of(&report, "protocol").is_empty());
}

#[test]
fn census_prints_a_renamed_event_of_the_worker_table() {
    let base = Tree {
        worker: Some(worker(
            &["A"],
            &["P"],
            &["session.read"],
            &["session.output"],
        )),
        ..Tree::at("0.78.0")
    };
    let head = Tree {
        worker: Some(worker(
            &["A"],
            &["P"],
            &["session.read"],
            &["session.output.changed"],
        )),
        ..Tree::at("0.79.0")
    };
    let fixture = pair("renamed-event", &base, &head);
    let report = run_pair(&fixture);
    assert_eq!(report.exit, 0, "{:?}", report.errors);
    assert!(!records(&report).is_empty(), "{}", report.text);
    assert!(has(
        &report,
        "worker-table",
        "events:session.output",
        "removed"
    ));
    assert!(has(
        &report,
        "worker-table",
        "events:session.output.changed",
        "added"
    ));
    assert_eq!(lines_of(&report, "worker-table").len(), 2);
}

/// A crawl file for `commit`: its first line, the line of the command `kr`, and `rows`. The digest
/// of the binary follows the commit, as two builds of two commits give two binaries.
fn crawl_text(commit: &str, rows: &[&str]) -> String {
    let mut text = format!(
        "== crawl commit {commit} binary-sha256 {commit:0<64} platform x86_64-unknown-linux-gnu profile release width none\n\
         command\tkr\t-\n"
    );
    for row in rows {
        text.push_str(row);
        text.push('\n');
    }
    text
}

/// The census of `fixture` with the crawl files that hold `base` and `head`.
fn crawled(fixture: &Pair, base: &str, head: &str) -> CensusReport {
    let root = fixture.repo.directory.parent().expect("a root");
    let (base_file, head_file) = (root.join("crawl-base.txt"), root.join("crawl-head.txt"));
    std::fs::write(&base_file, base).expect("a crawl file");
    std::fs::write(&head_file, head).expect("a crawl file");
    crawled_files(fixture, base_file, head_file)
}

fn crawled_files(fixture: &Pair, base: PathBuf, head: PathBuf) -> CensusReport {
    census(
        &fixture.repo.directory,
        &CensusOptions {
            command_line: Some(Crawls { base, head }),
            ..options(&fixture.tag, &fixture.head)
        },
    )
}

const LIST_FLAG: &str = "option\tkr list --include-closed\t-\t-\t-";
const EXPORT_FORMAT: &str = "option\tkr export --format\t-\t<FORMAT>\tjson";

#[test]
fn census_prints_a_planted_flag_of_the_command_line() {
    let fixture = pair("cli-planted", &Tree::at("0.78.0"), &Tree::at("0.79.0"));
    let planted = "option\tkr list --planted\t-\t<WHAT>\t-";
    let report = crawled(
        &fixture,
        &crawl_text(&fixture.base, &[LIST_FLAG]),
        &crawl_text(&fixture.head, &[LIST_FLAG, planted]),
    );
    assert_eq!(report.exit, 0, "{:?}", report.errors);
    assert_eq!(
        lines_of(&report, "command-line"),
        [(
            "option kr list --planted",
            "added",
            digest12(r#"{"after":"-\t<WHAT>\t-","before":null,"kind":"added"}"#).as_str()
        )],
        "{}",
        report.text
    );
    let detail = format!(
        "== input command-line read the crawls of kr at {} and {} (2 and 3 lines; platforms \
         x86_64-unknown-linux-gnu and x86_64-unknown-linux-gnu; profiles release and release)",
        &fixture.base[..12],
        &fixture.head[..12]
    );
    assert!(
        report.text.lines().any(|line| line == detail),
        "{}",
        report.text
    );
    assert!(
        report
            .text
            .lines()
            .any(|line| line == "== count command-line added 1"),
        "{}",
        report.text
    );
}

#[test]
fn census_prints_a_changed_default_of_the_command_line() {
    let fixture = pair("cli-default", &Tree::at("0.78.0"), &Tree::at("0.79.0"));
    let report = crawled(
        &fixture,
        &crawl_text(&fixture.base, &[LIST_FLAG, EXPORT_FORMAT]),
        &crawl_text(
            &fixture.head,
            &[
                LIST_FLAG,
                "option\tkr export --format\t-\t<FORMAT>\tasciicast",
            ],
        ),
    );
    assert_eq!(report.exit, 0, "{:?}", report.errors);
    assert_eq!(
        lines_of(&report, "command-line"),
        [(
            "option kr export --format",
            "changed",
            digest12(
                r#"{"after":"-\t<FORMAT>\tasciicast","before":"-\t<FORMAT>\tjson","kind":"changed"}"#
            )
            .as_str()
        )],
        "{}",
        report.text
    );
}

#[test]
fn census_prints_a_removed_flag_of_the_command_line() {
    let fixture = pair("cli-removed", &Tree::at("0.78.0"), &Tree::at("0.79.0"));
    let report = crawled(
        &fixture,
        &crawl_text(&fixture.base, &[LIST_FLAG, EXPORT_FORMAT]),
        &crawl_text(&fixture.head, &[EXPORT_FORMAT]),
    );
    assert_eq!(report.exit, 0, "{:?}", report.errors);
    assert_eq!(
        lines_of(&report, "command-line"),
        [(
            "option kr list --include-closed",
            "removed",
            digest12(r#"{"after":null,"before":"-\t-\t-","kind":"removed"}"#).as_str()
        )],
        "{}",
        report.text
    );
}

#[test]
fn census_exits_2_when_a_crawl_names_another_commit() {
    let fixture = pair("cli-commit", &Tree::at("0.78.0"), &Tree::at("0.79.0"));
    let other = "f".repeat(40);
    // Each file is right for the other side of the pair, or for neither.
    for (base, head) in [
        (&fixture.head, &fixture.head),
        (&fixture.base, &fixture.base),
        (&fixture.base, &other),
        (&other, &fixture.head),
    ] {
        let report = crawled(
            &fixture,
            &crawl_text(base, &[LIST_FLAG]),
            &crawl_text(head, &[LIST_FLAG, EXPORT_FORMAT]),
        );
        assert_eq!(report.exit, 2, "{base} {head}: {}", report.text);
        assert!(
            names_an_input(&report, "command-line"),
            "{:?}",
            report.errors
        );
        assert!(
            lines_of(&report, "command-line").is_empty(),
            "{}",
            report.text
        );
    }
    let right = crawled(
        &fixture,
        &crawl_text(&fixture.base, &[LIST_FLAG]),
        &crawl_text(&fixture.head, &[LIST_FLAG]),
    );
    assert_eq!(right.exit, 0, "{:?}", right.errors);
}

/// The census of the fixture's two crawls, each header rewritten by the function for its side.
fn crawled_as(
    fixture: &Pair,
    base: impl FnOnce(String) -> String,
    head: impl FnOnce(String) -> String,
) -> CensusReport {
    crawled(
        fixture,
        &base(crawl_text(&fixture.base, &[LIST_FLAG])),
        &head(crawl_text(&fixture.head, &[LIST_FLAG, EXPORT_FORMAT])),
    )
}

fn is_refused_for(report: &CensusReport, word: &str) -> bool {
    report.exit == 2
        && names_an_input(report, "command-line")
        && report.errors.iter().any(|error| error.contains(word))
        && lines_of(report, "command-line").is_empty()
}

/// The census of two crawls that both carry `other` in place of the usual value of the header's
/// `word`, then of a pair where only the head does, then of a pair where only the base does.
fn header_word_reports(name: &str, word: &str, usual: &str, other: &str) -> [CensusReport; 3] {
    let fixture = pair(name, &Tree::at("0.78.0"), &Tree::at("0.79.0"));
    let set =
        |text: String| text.replacen(&format!("{word} {usual}"), &format!("{word} {other}"), 1);
    [
        crawled_as(&fixture, set, set),
        crawled_as(&fixture, |text| text, set),
        crawled_as(&fixture, set, |text| text),
    ]
}

#[test]
fn census_exits_2_when_two_crawls_differ_in_platform() {
    let [alike, head_differs, base_differs] = header_word_reports(
        "cli-platform",
        "platform",
        "x86_64-unknown-linux-gnu",
        "aarch64-apple-darwin",
    );
    assert_eq!(alike.exit, 0, "{:?}", alike.errors);
    assert!(
        is_refused_for(&head_differs, "platform"),
        "{}",
        head_differs.text
    );
    assert!(
        is_refused_for(&base_differs, "platform"),
        "{}",
        base_differs.text
    );
}

#[test]
fn census_exits_2_when_two_crawls_differ_in_profile() {
    let [alike, head_differs, base_differs] =
        header_word_reports("cli-profile", "profile", "release", "debug");
    assert_eq!(alike.exit, 0, "{:?}", alike.errors);
    assert!(
        is_refused_for(&head_differs, "profile"),
        "{}",
        head_differs.text
    );
    assert!(
        is_refused_for(&base_differs, "profile"),
        "{}",
        base_differs.text
    );
}

#[test]
fn census_exits_2_when_two_crawls_differ_in_width() {
    let [alike, head_differs, base_differs] =
        header_word_reports("cli-width", "width", "none", "80");
    assert_eq!(alike.exit, 0, "{:?}", alike.errors);
    assert!(
        is_refused_for(&head_differs, "width"),
        "{}",
        head_differs.text
    );
    assert!(
        is_refused_for(&base_differs, "width"),
        "{}",
        base_differs.text
    );
}

#[test]
fn census_exits_2_when_two_commits_have_one_binary() {
    let fixture = pair("cli-binary", &Tree::at("0.78.0"), &Tree::at("0.79.0"));
    let one = "1".repeat(64);
    let with_digest = |text: String| {
        let at = text.find("binary-sha256 ").expect("a digest") + "binary-sha256 ".len();
        format!("{}{one}{}", &text[..at], &text[at + 64..])
    };
    // The control: two binaries of two commits are read.
    let right = crawled_as(&fixture, |text| text, |text| text);
    assert_eq!(right.exit, 0, "{:?}", right.errors);
    let same = crawled_as(&fixture, with_digest, with_digest);
    assert!(is_refused_for(&same, "binary"), "{}", same.text);
}

#[test]
fn census_exits_2_for_a_crawl_it_cannot_read() {
    let fixture = pair("cli-unreadable", &Tree::at("0.78.0"), &Tree::at("0.79.0"));
    let good = crawl_text(&fixture.head, &[LIST_FLAG]);
    let base = crawl_text(&fixture.base, &[LIST_FLAG]);
    let unreadable = [
        // The first line lacks the width.
        good.replacen(" width none", "", 1),
        // A commit that is not a full hash.
        good.replacen(&fixture.head, &fixture.head[..12], 1),
        // A line that is not a command, an option or an argument.
        format!("{good}flag\tkr list --x\t-\n"),
        // A flag without its three cells.
        format!("{good}option\tkr list --x\t-\n"),
        // Two lines of one key.
        format!("{good}{LIST_FLAG}\n"),
        // No line for the command kr.
        good.replacen("command\tkr\t-\n", "", 1),
        String::new(),
    ];
    for head in unreadable {
        let report = crawled(&fixture, &base, &head);
        assert_eq!(report.exit, 2, "{head:?}: {}", report.text);
        assert!(
            names_an_input(&report, "command-line"),
            "{:?}",
            report.errors
        );
    }
    let root = fixture.repo.directory.parent().expect("a root");
    let missing = crawled_files(&fixture, root.join("no-base.txt"), root.join("no-head.txt"));
    assert_eq!(missing.exit, 2, "{}", missing.text);
    assert!(
        names_an_input(&missing, "command-line"),
        "{:?}",
        missing.errors
    );
}

#[test]
fn census_without_crawls_does_not_see_the_command_line() {
    let fixture = pair("cli-not-seen", &Tree::at("0.78.0"), &Tree::at("0.79.0"));
    let report = run_pair(&fixture);
    assert_eq!(report.exit, 0, "{:?}", report.errors);
    assert!(
        report
            .text
            .lines()
            .any(|line| line == "== input command-line not seen"),
        "{}",
        report.text
    );
    assert!(lines_of(&report, "command-line").is_empty());
    // A complete census does not fail on this input.
    let complete = census(
        &fixture.repo.directory,
        &CensusOptions {
            complete: true,
            ..options(&fixture.tag, &fixture.head)
        },
    );
    assert!(
        !names_an_input(&complete, "command-line"),
        "{:?}",
        complete.errors
    );
}

#[test]
fn census_prints_a_root_keyword_change_in_layer_n() {
    let schema = |target: &str| {
        let mut schema = protocol(
            json!({ "EqualA": { "type": "string" }, "EqualB": { "type": "string" } }),
            json!({}),
        );
        schema["$ref"] = json!(format!("#/$defs/{target}"));
        schema
    };
    let base = Tree {
        schema: Some(schema("EqualA")),
        ..Tree::at("0.78.0")
    };
    let head = Tree {
        schema: Some(schema("EqualB")),
        ..Tree::at("0.79.0")
    };
    let fixture = pair("root-keyword", &base, &head);
    let report = run_pair(&fixture);
    assert_eq!(report.exit, 0, "{:?}", report.errors);
    assert!(!records(&report).is_empty(), "{}", report.text);
    assert!(has(&report, "protocol", "$root", "root-keywords changed"));
    // Both definitions are in both commits and equal: the walker follows the reference and is silent.
    assert_eq!(lines_of(&report, "protocol").len(), 1, "{}", report.text);
}

#[test]
fn census_prints_nothing_for_the_title_and_description_of_a_schemas_own_root() {
    // The title and the description of the root, inside its keywords and inside the entry of its
    // properties, are in no record: a change of any of them prints nothing, in either schema.
    let schema = |root_text: &str, entry_text: &str, definition_text: &str| {
        let mut schema = protocol(
            json!({ "Existing": { "type": "object", "description": definition_text } }),
            json!({ "entry": {
                "$ref": "#/$defs/Existing",
                "title": entry_text,
                "description": entry_text,
            } }),
        );
        schema["title"] = json!(root_text);
        schema["description"] = json!(root_text);
        // The same texts inside another keyword of the root.
        schema["allOf"] = json!([{ "title": root_text, "description": root_text }]);
        schema
    };
    let tree = |version: &'static str, text: &str, definition_text: &str| Tree {
        schema: Some(schema(text, text, definition_text)),
        sdk: Some(schema(text, text, definition_text)),
        ..Tree::at(version)
    };
    let base = tree("0.78.0", "first", "first");
    let fixture = pair("root-text", &base, &tree("0.79.0", "second", "first"));
    let report = run_pair(&fixture);
    assert_eq!(report.exit, 0, "{:?}", report.errors);
    assert!(records(&report).is_empty(), "{}", report.text);
    assert!(
        report
            .text
            .lines()
            .find_map(|line| line.strip_prefix("== not seen "))
            .is_some_and(|line| line.contains("title") && line.contains("root")),
        "{}",
        report.text
    );
    // The control: the text of a definition is a record, so the fixture does read annotations.
    let moved = pair(
        "root-text-control",
        &base,
        &tree("0.79.0", "second", "second"),
    );
    let control = run_pair(&moved);
    assert_eq!(control.exit, 0, "{:?}", control.errors);
    assert!(
        has(&control, "protocol", "Existing#text", "text"),
        "{}",
        control.text
    );
    assert!(
        has(&control, "sdk", "Existing#text", "text"),
        "{}",
        control.text
    );
}

#[test]
fn census_keeps_a_member_named_description_as_data() {
    let definitions = |kind: &str| {
        json!({
            "Named": {
                "type": "object",
                "description": "A text.",
                "properties": { "description": { "type": kind } },
            },
        })
    };
    let base = Tree::at("0.78.0").with_schema(definitions("string"), json!({}));
    let head = Tree::at("0.79.0").with_schema(definitions("integer"), json!({}));
    let fixture = pair("named-member", &base, &head);
    let report = run_pair(&fixture);
    assert_eq!(report.exit, 0, "{:?}", report.errors);
    assert!(!records(&report).is_empty(), "{}", report.text);
    assert_eq!(
        digest_of(&report, "protocol", "Named", "definition changed"),
        Some(digest12(
            r#"{"after":{"properties":{"description":{"type":"integer"}},"type":"object"},"before":{"properties":{"description":{"type":"string"}},"type":"object"},"kind":"definition changed"}"#
        ))
    );
}

#[test]
fn census_prints_a_changed_member_description_as_the_definitions_text_line() {
    let definitions = |member: &str, own: &str| {
        json!({
            "Documented": {
                "type": "object",
                "properties": { "field": { "type": "string", "description": member } },
            },
            "Own": { "type": "string", "description": own },
            "Steady": { "type": "string", "description": "Never changes." },
        })
    };
    let base = Tree::at("0.78.0").with_schema(definitions("Old text.", "Old own."), json!({}));
    let mut changed = definitions("New text.", "New own.");
    changed["Fresh"] = json!({ "type": "string", "title": "A new one" });
    let head = Tree::at("0.79.0").with_schema(changed, json!({}));
    let fixture = pair("member-description", &base, &head);
    let report = run_pair(&fixture);
    assert_eq!(report.exit, 0, "{:?}", report.errors);
    assert!(!records(&report).is_empty(), "{}", report.text);
    assert_eq!(
        digest_of(&report, "protocol", "Documented#text", "text"),
        Some(digest12(
            r#"{"after":{"/properties/field/description":"New text."},"before":{"/properties/field/description":"Old text."},"kind":"text"}"#
        ))
    );
    assert!(has(&report, "protocol", "Own#text", "text"));
    // A definition that is new has a text line, read against nothing.
    assert_eq!(
        digest_of(&report, "protocol", "Fresh#text", "text"),
        Some(digest12(
            r#"{"after":{"/title":"A new one"},"before":null,"kind":"text"}"#
        ))
    );
    assert!(!has(&report, "protocol", "Steady#text", "text"));
    // The texts are no part of layer N.
    assert!(!has(
        &report,
        "protocol",
        "Documented",
        "definition changed"
    ));
    assert!(!has(&report, "protocol", "Own", "definition changed"));
}

#[test]
fn census_binds_two_changes_that_share_a_walker_label_through_layer_n() {
    let choice = |one_of: u32, any_of: u32| {
        json!({
            "Choice": {
                "oneOf": [{ "type": "string", "maxLength": one_of }],
                "anyOf": [{ "type": "string", "maxLength": any_of }],
            },
        })
    };
    let repo = Repo::new("shared-label");
    let base = Tree::at("0.78.0").with_schema(choice(5, 5), json!({}));
    let base_commit = repo.commit(&base, "the release");
    let tag = repo.release("0.78.0", &base_commit);
    let mut seen = Vec::new();
    for (note, one_of, any_of) in [("oneOf", 6, 5), ("anyOf", 5, 6), ("both", 6, 6)] {
        let head = repo.commit(
            &Tree::at("0.79.0").with_schema(choice(one_of, any_of), json!({})),
            note,
        );
        let report = run(&repo, &tag, &head);
        assert_eq!(report.exit, 0, "{note}: {:?}", report.errors);
        assert!(!records(&report).is_empty(), "{note}: {}", report.text);
        // The walker names the place and not the list: one line, whichever list changed.
        let walker: Vec<_> = lines_of(&report, "protocol")
            .into_iter()
            .filter(|line| line.1 == "walker changed")
            .collect();
        assert_eq!(walker.len(), 1, "{note}: {walker:?}");
        let definition = digest_of(&report, "protocol", "Choice", "definition changed");
        assert!(definition.is_some(), "{note}: {}", report.text);
        seen.push((walker[0].2.to_owned(), definition));
    }
    assert_eq!(seen[0].0, seen[1].0);
    assert_eq!(seen[1].0, seen[2].0);
    assert_ne!(seen[0].1, seen[1].1);
    assert_ne!(seen[0].1, seen[2].1);
    assert_ne!(seen[1].1, seen[2].1);
}

#[test]
fn census_checks_a_lower_level_base_against_the_predecessor_and_the_release_record() {
    let repo = Repo::new("lower-level");
    let first_commit = repo.commit(&Tree::at("0.78.0"), "first release of the level");
    let first = repo.release("0.78.0", &first_commit);
    let second_commit = repo.commit(&Tree::at("0.78.0"), "second release of the level");
    let second = repo.release("0.78.0", &second_commit);
    let record = |text: String| Tree {
        record: Record::Text(text),
        ..Tree::at("0.79.0")
    };
    let agreeing = repo.commit(&record(matching_record(&second, &second_commit)), "agrees");
    let release = second.strip_prefix("packages/v").expect("a tag");
    let line = format!(
        "== base {second} {second_commit} predecessor {second} retained-release {release} agree yes"
    );
    let report = strict(&repo, &second, &agreeing);
    assert_eq!(report.exit, 0, "{:?}", report.errors);
    assert!(
        report.text.lines().any(|found| found == line),
        "{}",
        report.text
    );
    let no_lines = |report: &CensusReport| {
        report
            .text
            .lines()
            .filter(|line| line.starts_with("== base-check "))
            .count()
    };
    assert_eq!(no_lines(&report), 0);
    // The release before the head is the second, not the first: the first is a base that is not it.
    let report = strict(&repo, &first, &agreeing);
    assert_eq!(report.exit, 2, "{}", report.text);
    assert!(
        report
            .text
            .lines()
            .any(|found| found.starts_with("== base ")
                && found.contains(&format!("predecessor {second} "))
                && found.ends_with(" agree no")),
        "{}",
        report.text
    );
    // Each part of the record on its own.
    let elsewhere = record(matching_record(&second, &first_commit));
    let by_commit = repo.commit(&elsewhere, "a record of another commit");
    let report = strict(&repo, &second, &by_commit);
    assert_eq!(report.exit, 2, "{}", report.text);
    assert_eq!(no_lines(&report), 1, "{}", report.text);
    let named = record(matching_record(&first, &second_commit));
    let by_name = repo.commit(&named, "a record of another release");
    let report = strict(&repo, &second, &by_name);
    assert_eq!(report.exit, 2, "{}", report.text);
    assert_eq!(no_lines(&report), 1, "{}", report.text);
}

#[test]
fn census_checks_a_same_level_base_against_the_kept_releases() {
    let repo = Repo::new("same-level");
    let first_commit = repo.commit(&Tree::at("0.78.0"), "a release of the level");
    let first = repo.release("0.78.0", &first_commit);
    let head = repo.commit(&Tree::at("0.78.0"), "a later commit of the level");
    let report = strict(&repo, &first, &head);
    assert_eq!(report.exit, 0, "{:?}", report.errors);
    assert!(
        report.text.lines().any(|found| found
            == format!(
                "== base {first} {first_commit} predecessor not-applied retained-release not-applied agree yes"
            )),
        "{}",
        report.text
    );
    // A release of the head's own commit is not among the releases kept for it.
    let own = repo.release("0.78.0", &head);
    let loose = run(&repo, &own, &head);
    assert_eq!(loose.exit, 0, "{:?}", loose.errors);
    assert!(
        loose
            .text
            .lines()
            .any(|found| found.starts_with("== base ") && found.ends_with(" agree no")),
        "{}",
        loose.text
    );
    let refused = strict(&repo, &own, &head);
    assert_eq!(refused.exit, 2, "{}", refused.text);
}

#[test]
fn census_reads_agree_yes_for_a_same_level_base_that_lies_after_the_head() {
    // Whether the base agrees is a question of the kept releases, not of history.
    let repo = Repo::new("base-after-head");
    let head = repo.commit(&Tree::at("0.78.0"), "the head");
    let later = repo.commit(&Tree::at("0.78.0"), "a release after the head");
    let tag = repo.release("0.78.0", &later);
    let report = strict(&repo, &tag, &head);
    assert_eq!(report.exit, 0, "{:?}", report.errors);
    assert!(
        report
            .text
            .lines()
            .any(|found| found.starts_with("== base ") && found.ends_with(" agree yes")),
        "{}",
        report.text
    );
}

#[test]
fn census_exits_2_when_the_base_is_above_the_head_level() {
    let repo = Repo::new("above-level");
    let lower = repo.commit(&Tree::at("0.78.0"), "the lower level");
    let upper_commit = repo.commit(&Tree::at("0.79.0"), "the upper level");
    let upper = repo.release("0.79.0", &upper_commit);
    let after = repo.commit(&Tree::at("0.79.0"), "after");
    let control = run(&repo, &upper, &after);
    assert_eq!(control.exit, 0, "{:?}", control.errors);
    let above = run(&repo, &upper, &lower);
    assert_eq!(above.exit, 2, "{}", above.text);
    assert!(records(&above).is_empty());
}

#[test]
fn census_prints_agree_no_when_the_head_has_no_release_record() {
    let head = |record: Record| Tree {
        record,
        ..Tree::at("0.79.0")
    };
    let fixture = pair("no-record", &Tree::at("0.78.0"), &head(Record::Matching));
    let control = strict(&fixture.repo, &fixture.tag, &fixture.head);
    assert_eq!(control.exit, 0, "{:?}", control.errors);
    let without = fixture
        .repo
        .commit(&head(Record::Absent), "no release record");
    let report = run(&fixture.repo, &fixture.tag, &without);
    assert_eq!(report.exit, 0, "{:?}", report.errors);
    assert!(
        report
            .text
            .lines()
            .any(|found| found.starts_with("== base ")
                && found.contains(" retained-release none ")
                && found.ends_with(" agree no")),
        "{}",
        report.text
    );
    let refused = strict(&fixture.repo, &fixture.tag, &without);
    assert_eq!(refused.exit, 2, "{}", refused.text);
}

#[test]
fn census_prints_agree_no_when_no_release_below_is_tagged_in_the_head_history() {
    let repo = Repo::new("outside-history");
    repo.commit(&Tree::at("0.79.0"), "the start of the history");
    repo.git(&["checkout", "-q", "-b", "side"]);
    let outside_commit = repo.commit(&Tree::at("0.78.0"), "a release on another line");
    let outside = repo.release("0.78.0", &outside_commit);
    repo.git(&["checkout", "-q", "main"]);
    let head = repo.commit(&Tree::at("0.79.0"), "the head");
    let report = run(&repo, &outside, &head);
    assert_eq!(report.exit, 0, "{:?}", report.errors);
    assert!(
        report
            .text
            .lines()
            .any(|found| found.starts_with("== base ")
                && found.contains(" predecessor none ")
                && found.ends_with(" agree no")),
        "{}",
        report.text
    );
    let refused = strict(&repo, &outside, &head);
    assert_eq!(refused.exit, 2, "{}", refused.text);
    // The same base inside the head's history is the release before it.
    let inside = pair(
        "inside-history",
        &Tree::at("0.78.0"),
        &Tree {
            record: Record::Matching,
            ..Tree::at("0.79.0")
        },
    );
    let control = strict(&inside.repo, &inside.tag, &inside.head);
    assert_eq!(control.exit, 0, "{:?}", control.errors);
}

#[test]
fn census_keeps_method_descriptions_by_method_name() {
    let method = |branches: &[(&str, &str)]| {
        let branches: Vec<Value> = branches
            .iter()
            .map(|(name, description)| {
                json!({ "const": name, "description": description, "type": "string" })
            })
            .collect();
        json!({ "Method": { "description": "Method names.", "oneOf": branches } })
    };
    let repo = Repo::new("method-text");
    let base = Tree::at("0.78.0").with_schema(
        method(&[("a.one", "First."), ("b.two", "Second.")]),
        json!({}),
    );
    let base_commit = repo.commit(&base, "the release");
    let tag = repo.release("0.78.0", &base_commit);
    let head = |branches: &[(&str, &str)], note: &str| {
        repo.commit(
            &Tree::at("0.79.0").with_schema(method(branches), json!({})),
            note,
        )
    };
    // Two methods swap places with their descriptions: no description changed.
    let swapped = head(&[("b.two", "Second."), ("a.one", "First.")], "swapped");
    let report = run(&repo, &tag, &swapped);
    assert_eq!(report.exit, 0, "{:?}", report.errors);
    assert!(!records(&report).is_empty(), "{}", report.text);
    assert!(has(&report, "protocol", "Method", "definition changed"));
    assert!(
        !has(&report, "protocol", "Method#text", "text"),
        "{}",
        report.text
    );
    // A description that changes is printed, whichever place its method has.
    let changed = head(&[("a.one", "Changed."), ("b.two", "Second.")], "changed");
    let report = run(&repo, &tag, &changed);
    assert_eq!(report.exit, 0, "{:?}", report.errors);
    assert_eq!(
        digest_of(&report, "protocol", "Method#text", "text"),
        Some(digest12(
            r#"{"after":{"annotations":{"/description":"Method names."},"methods":[["a.one","Changed."],["b.two","Second."]]},"before":{"annotations":{"/description":"Method names."},"methods":[["a.one","First."],["b.two","Second."]]},"kind":"text"}"#
        ))
    );
    let again = head(
        &[("a.one", "Changed again."), ("b.two", "Second.")],
        "again",
    );
    let other = run(&repo, &tag, &again);
    assert_eq!(other.exit, 0, "{:?}", other.errors);
    let (first, second) = (
        digest_of(&report, "protocol", "Method#text", "text"),
        digest_of(&other, "protocol", "Method#text", "text"),
    );
    assert!(second.is_some());
    assert_ne!(first, second);
}

/// A commit of `repo` that holds `text` at `path` on top of what the last commit holds; its hash.
fn commit_over(repo: &Repo, path: &str, text: &str, note: &str) -> String {
    repo.write(path, text);
    repo.write("note", note);
    repo.git(&["add", "-A"]);
    repo.git(&["commit", "-q", "-m", note]);
    repo.git(&["rev-parse", "HEAD"]).trim().to_owned()
}

#[test]
fn census_exits_2_for_an_input_that_does_not_parse() {
    let json = "{ \"unfinished\": ";
    let source = "// the declaration is not here\n";
    let inputs = [
        (
            "protocol",
            "packages/protocol/schema/kalareach-protocol.schema.json",
            json,
        ),
        (
            "worker-table",
            "crates/kr-protocol/worker-surface.json",
            json,
        ),
        (
            "method-authority",
            "packages/protocol/schema/method-authority.json",
            json,
        ),
        (
            "sdk",
            "packages/plugin-sdk/schema/kalareach-plugin-sdk.schema.json",
            json,
        ),
        (
            "package-contract",
            "packages/plugin-sdk/schema/package-contract.json",
            json,
        ),
        ("lock", "stored-formats.lock", json),
        ("plugin-host", "crates/kr-protocol/src/retained.rs", source),
        ("public-majors", "crates/kr-protocol/src/hello.rs", source),
        (
            "limits",
            "crates/kr-protocol/src/wire_limits.rs",
            "pub const MAX_FRAME_BYTES: usize = ;\n",
        ),
        ("host-record", FRAMES_PATH, json),
    ];
    // At the head.
    let repo = Repo::new("unparseable-head");
    let release = repo.commit(&Tree::at("0.78.0"), "the release");
    let tag = repo.release("0.78.0", &release);
    let control = repo.commit(&Tree::at("0.79.0"), "every input");
    let report = run(&repo, &tag, &control);
    assert_eq!(report.exit, 0, "{:?}", report.errors);
    for (input, path, text) in inputs {
        let head = commit_over(&repo, path, text, input);
        let report = run(&repo, &tag, &head);
        assert_eq!(report.exit, 2, "{input}: {}", report.text);
        assert!(
            names_an_input(&report, input),
            "{input}: {:?}",
            report.errors
        );
        assert!(records(&report).is_empty(), "{input}: {}", report.text);
        repo.commit(&Tree::at("0.79.0"), "every input again");
    }
    // At the base.
    let whole = pair("unparseable-base", &Tree::at("0.78.0"), &Tree::at("0.79.0"));
    let report = run_pair(&whole);
    assert_eq!(report.exit, 0, "{:?}", report.errors);
    for (input, path, text) in inputs {
        let repo = Repo::new(&format!("unparseable-base-{input}"));
        repo.commit(&Tree::at("0.78.0"), "the tree of the release");
        let base = commit_over(&repo, path, text, input);
        let tag = repo.release("0.78.0", &base);
        let head = repo.commit(&Tree::at("0.79.0"), "after");
        let report = run(&repo, &tag, &head);
        assert_eq!(report.exit, 2, "{input}: {}", report.text);
        assert!(
            names_an_input(&report, input),
            "{input}: {:?}",
            report.errors
        );
        assert!(records(&report).is_empty(), "{input}: {}", report.text);
    }
}

#[test]
fn census_exits_2_for_a_release_record_that_does_not_parse() {
    let head = |record: Record| Tree {
        record,
        ..Tree::at("0.79.0")
    };
    let fixture = pair("bad-record", &Tree::at("0.78.0"), &head(Record::Matching));
    let control = strict(&fixture.repo, &fixture.tag, &fixture.head);
    assert_eq!(control.exit, 0, "{:?}", control.errors);
    let good = matching_record(&fixture.tag, &fixture.base);
    let without = |key: &str| -> String {
        good.lines()
            .filter(|line| !line.starts_with(&format!("{key}=")))
            .map(|line| format!("{line}\n"))
            .collect()
    };
    let variants = [
        ("no release", without("release")),
        ("no commit", without("commit")),
        (
            "a key twice",
            format!("{good}release=0.78.0+000000000000\n"),
        ),
        (
            "a line that is no key and value",
            format!("{good}garbage\n"),
        ),
    ];
    for (name, text) in variants {
        let commit = fixture.repo.commit(&head(Record::Text(text)), name);
        let report = run(&fixture.repo, &fixture.tag, &commit);
        assert_eq!(report.exit, 2, "{name}: {}", report.text);
        assert!(records(&report).is_empty(), "{name}: {}", report.text);
        assert!(
            report.errors.iter().any(|error| error.contains("RELEASE")),
            "{name}: {:?}",
            report.errors
        );
    }
}

#[test]
fn census_exits_2_when_the_release_tags_are_not_origins() {
    let fixture = pair("foreign-tags", &Tree::at("0.78.0"), &Tree::at("0.79.0"));
    let report = run_pair(&fixture);
    assert_eq!(report.exit, 0, "{:?}", report.errors);
    // A release tag that only this checkout has.
    let later = fixture.repo.commit(&Tree::at("0.78.1"), "a later release");
    let tag = format!("packages/v0.78.1+{}", &later[..12]);
    fixture.repo.git(&["tag", &tag, &later]);
    let report = run_pair(&fixture);
    assert_eq!(report.exit, 2, "{}", report.text);
    assert!(records(&report).is_empty(), "{}", report.text);
    assert!(
        report.errors.iter().any(|error| error.contains("origin")),
        "{:?}",
        report.errors
    );
    // The same tag on origin too: the checkout agrees again.
    fixture.repo.git(&["push", "-q", "origin", &tag]);
    let report = run_pair(&fixture);
    assert_eq!(report.exit, 0, "{:?}", report.errors);
    // A release tag that only origin has.
    fixture.repo.git(&["tag", "-d", &tag]);
    let report = run_pair(&fixture);
    assert_eq!(report.exit, 2, "{}", report.text);
    assert!(records(&report).is_empty(), "{}", report.text);
}

const LIMITS_BEFORE: &str = "\
pub const MAX_FRAME_BYTES: usize = 8 * 1024;
pub const QUEUE_MAX: u32 = 16;
pub const HOST_NEWS_LIMIT: usize = 64;
pub const MAX_GONE: u32 = 1;
pub const BURST: u32 = 3;
";

const LIMITS_AFTER: &str = "\
pub const MAX_FRAME_BYTES: usize = 16 * 1024;
pub const QUEUE_MAX: u32 = 16;
/// Spelled in another layout, with the same tokens.
pub const HOST_NEWS_LIMIT:usize=64;
pub const MAX_NEW: u32 = 5;
pub const WINDOW_LIMIT_MS: u64 = 300;
pub const NEW_MAX: u8 = 2;
pub const BURST: u32 = 4;
";

#[test]
fn census_prints_each_limit_of_the_wire_crate_that_one_side_lacks_or_has_differently() {
    let base = Tree {
        limits: LIMITS_BEFORE,
        ..Tree::at("0.78.0")
    };
    let head = Tree {
        limits: LIMITS_AFTER,
        ..Tree::at("0.79.0")
    };
    let report = run_pair(&pair("limits-changes", &base, &head));
    assert_eq!(report.exit, 0, "{:?}", report.errors);
    let mut printed: Vec<(&str, &str)> = lines_of(&report, "limits")
        .into_iter()
        .map(|(key, kind, _)| (key, kind))
        .collect();
    printed.sort_unstable();
    // `BURST` matches no pattern of the name rule, and `HOST_NEWS_LIMIT` has the same tokens.
    assert_eq!(
        printed,
        vec![
            ("MAX_FRAME_BYTES", "changed"),
            ("MAX_GONE", "removed"),
            ("MAX_NEW", "added"),
            ("NEW_MAX", "added"),
            ("WINDOW_LIMIT_MS", "added"),
        ],
        "{}",
        report.text
    );
    // The value of a line is the item's token text, a space between each two tokens.
    assert_eq!(
        digest_of(&report, "limits", "MAX_FRAME_BYTES", "changed"),
        Some(digest12(
            r#"{"after":"pub const MAX_FRAME_BYTES : usize = 16 * 1024 ;","before":"pub const MAX_FRAME_BYTES : usize = 8 * 1024 ;","kind":"changed"}"#
        ))
    );
    assert_eq!(
        digest_of(&report, "limits", "MAX_GONE", "removed"),
        Some(digest12(
            r#"{"after":null,"before":"pub const MAX_GONE : u32 = 1 ;","kind":"removed"}"#
        ))
    );
}

#[test]
fn census_prints_a_change_to_an_earlier_definition_of_a_limit_name() {
    // The retained record keeps the later definition of a name that two files define; a change to
    // the earlier one is still a change of the wire crate.
    let base = Tree {
        wire_files: &[
            ("a_first.rs", "pub const MAX_TWICE: usize = 1;\n"),
            ("z_last.rs", "pub const MAX_TWICE: usize = 2;\n"),
        ],
        ..Tree::at("0.78.0")
    };
    let head = Tree {
        wire_files: &[
            ("a_first.rs", "pub const MAX_TWICE: usize = 3;\n"),
            ("z_last.rs", "pub const MAX_TWICE: usize = 2;\n"),
        ],
        ..Tree::at("0.79.0")
    };
    let report = run_pair(&pair("limits-defined-twice", &base, &head));
    assert_eq!(report.exit, 0, "{:?}", report.errors);
    let printed: Vec<(&str, &str)> = lines_of(&report, "limits")
        .into_iter()
        .map(|(key, kind, _)| (key, kind))
        .collect();
    assert_eq!(printed, vec![("MAX_TWICE", "changed")], "{}", report.text);
    // The value of the line is the text of each definition, in path order, one on each line.
    assert_eq!(
        digest_of(&report, "limits", "MAX_TWICE", "changed"),
        Some(digest12(
            r#"{"after":"pub const MAX_TWICE : usize = 3 ;\npub const MAX_TWICE : usize = 2 ;","before":"pub const MAX_TWICE : usize = 1 ;\npub const MAX_TWICE : usize = 2 ;","kind":"changed"}"#
        ))
    );
}

#[test]
fn census_does_not_read_test_code_in_any_form_of_file() {
    // Each file below holds test code that no product build reads, in one of the ways a file can:
    // an out-of-line module under `cfg(test)`, in the two layouts of a module's folder, and under
    // `cfg(all(.., test, ..))`; a file whose own attributes say `cfg(test)`; the module of a
    // `lib.rs` or a `mod.rs`, whose file lies beside it and not in a folder named for it; a module
    // inside an inline test module; and the folders under those. Each names a limit, and the same
    // name as the product's where it can.
    const PRODUCT: &str = "\
pub const MAX_PRODUCT: usize = 1;
#[cfg(any(test, unix))]
mod any_configuration {
    pub const MAX_ANY_CONFIGURATION: usize = 7;
}
#[cfg(not(test))]
mod not_test {
    pub const MAX_NOT_TEST: usize = 8;
}
#[cfg(all(unix, test))]
mod all_inline {
    pub const MAX_ALL_INLINE: usize = 9;
}
#[cfg(test)]
mod tests;
#[cfg(test)]
mod checks;
#[cfg(all(test, unix))]
mod all_checks;
";
    let base = Tree {
        wire_files: &[("product.rs", "pub const MAX_PRODUCT: usize = 1;\n")],
        ..Tree::at("0.78.0")
    };
    let head = Tree {
        wire_files: &[
            ("product.rs", PRODUCT),
            (
                "product/tests.rs",
                "pub const MAX_PRODUCT: usize = 2;\nmod deeper;\n",
            ),
            (
                "product/tests/deeper.rs",
                "pub const MAX_DEEPER_THAN_TESTS: usize = 3;\n",
            ),
            (
                "product/checks/mod.rs",
                "pub const MAX_CHECKS_MOD: usize = 4;\nmod more;\n",
            ),
            (
                "product/checks/more.rs",
                "pub const MAX_BELOW_CHECKS_MOD: usize = 5;\n",
            ),
            (
                "product/all_checks.rs",
                "pub const MAX_ALL_MODULE: usize = 6;\n",
            ),
            (
                "attribute_only.rs",
                "#![cfg(test)]\nmod inside;\npub const MAX_FILE_ATTRIBUTE: usize = 10;\n",
            ),
            (
                "attribute_only/inside.rs",
                "pub const MAX_BELOW_FILE_ATTRIBUTE: usize = 11;\n",
            ),
            ("lib.rs", "#[cfg(test)]\nmod beside_lib;\n"),
            ("beside_lib.rs", "pub const MAX_BESIDE_LIB: usize = 12;\n"),
            ("folder/mod.rs", "#[cfg(test)]\nmod beside_mod;\n"),
            (
                "folder/beside_mod.rs",
                "pub const MAX_BESIDE_MOD: usize = 13;\n",
            ),
            (
                "enclosed.rs",
                "#[cfg(test)]\nmod outer {\n    mod inner;\n}\n",
            ),
            (
                "enclosed/outer/inner.rs",
                "pub const MAX_IN_ENCLOSED_MODULE: usize = 14;\n",
            ),
        ],
        ..Tree::at("0.79.0")
    };
    let report = run_pair(&pair("limits-test-code-files", &base, &head));
    assert_eq!(report.exit, 0, "{:?}", report.errors);
    // The two constants whose `cfg` is not test-only are product code: they are the control that
    // the case does not skip every constant under a `cfg`.
    let printed: Vec<(&str, &str)> = lines_of(&report, "limits")
        .into_iter()
        .map(|(key, kind, _)| (key, kind))
        .collect();
    assert_eq!(
        printed,
        vec![
            ("MAX_ANY_CONFIGURATION", "added"),
            ("MAX_NOT_TEST", "added")
        ],
        "{}",
        report.text
    );
}

#[test]
fn census_does_not_read_a_limit_of_another_crate() {
    let head = Tree {
        elsewhere: "pub const MAX_OTHER_BYTES: usize = 9;\n",
        ..Tree::at("0.79.0")
    };
    let report = run_pair(&pair("limits-elsewhere", &Tree::at("0.78.0"), &head));
    assert_eq!(report.exit, 0, "{:?}", report.errors);
    assert!(lines_of(&report, "limits").is_empty(), "{}", report.text);
    assert!(
        report
            .text
            .lines()
            .any(|line| line.starts_with("== not seen ") && line.contains("another crate")),
        "{}",
        report.text
    );
}

#[test]
fn census_names_what_it_does_not_see() {
    // None of these changes prints a record, and the lines of `== not seen` say so.
    let mut spelled = contract("0.1.6");
    spelled["weight"] = json!(1.5);
    let base = Tree {
        worker: Some(worker(
            &["ControlFrame"],
            &["PeerParams", "PeerResult"],
            &["session.read"],
            &[],
        )),
        host: Some("fixture-host/3,fixture-host/4"),
        contract: Some(spelled.clone()),
        ..Tree::at("0.78.0")
    };
    let mut head_worker = worker(
        &["ControlFrame"],
        &["PeerResult", "PeerParams"],
        &["session.read"],
        &[],
    );
    head_worker
        .as_object_mut()
        .expect("an object")
        .remove("events");
    let mut head = Tree {
        worker: Some(head_worker),
        host: Some("fixture-host/4,fixture-host/3"),
        contract: Some(spelled.clone()),
        ..Tree::at("0.79.0")
    };
    head.schema
        .as_mut()
        .and_then(Value::as_object_mut)
        .expect("a schema")
        .remove("properties");
    let fixture = pair("not-seen", &base, &head);
    // The same members in another layout: no space in place of the indentation.
    let relaid = commit_over(
        &fixture.repo,
        "packages/plugin-sdk/schema/package-contract.json",
        &spelled.to_string(),
        "the same contract in one line",
    );
    let report = run(&fixture.repo, &fixture.tag, &relaid);
    assert_eq!(report.exit, 0, "{:?}", report.errors);
    assert!(records(&report).is_empty(), "{}", report.text);
    // The same text with an escape for a character and another spelling of a number.
    let escaped = spelled
        .to_string()
        .replace("\"0.1.6\"", "\"0\\u002e1\\u002e6\"")
        .replace("\"weight\":1.5", "\"weight\":1.50");
    assert!(
        escaped.contains("\\u002e") && escaped.contains("1.50"),
        "{escaped}"
    );
    let respelled = commit_over(
        &fixture.repo,
        "packages/plugin-sdk/schema/package-contract.json",
        &escaped,
        "the same contract with an escape and a number spelled otherwise",
    );
    let report = run(&fixture.repo, &fixture.tag, &respelled);
    assert_eq!(report.exit, 0, "{:?}", report.errors);
    assert!(records(&report).is_empty(), "{}", report.text);
    let unseen: Vec<&str> = report
        .text
        .lines()
        .filter_map(|line| line.strip_prefix("== not seen "))
        .collect();
    let says = |words: &[&str]| {
        unseen
            .iter()
            .any(|line| words.iter().all(|word| line.contains(word)))
    };
    assert!(says(&["order", "names"]), "{unseen:?}");
    assert!(says(&["absent", "empty"]), "{unseen:?}");
    assert!(says(&["layout"]), "{unseen:?}");
    assert!(says(&["escape", "spelling of a number"]), "{unseen:?}");
    assert!(says(&["keyword"]), "{unseen:?}");
    assert!(says(&["wire crate", "no pattern"]), "{unseen:?}");
    assert!(says(&["another crate"]), "{unseen:?}");
    assert!(says(&["limit constant", "not plain pub"]), "{unseen:?}");
    assert!(says(&["pub limit constant", "attribute"]), "{unseen:?}");
    assert!(says(&["names another constant"]), "{unseen:?}");
    // What the help shows and the crawl does not keep, and what help does not show at all.
    for words in [
        &["aliases"][..],
        &["possible", "values"],
        &["required"],
        &["exit", "codes"],
        &["--json", "output"],
        &["standard", "input"],
        &["hidden", "arguments"],
    ] {
        assert!(says(words), "{words:?}: {unseen:?}");
    }
    assert!(
        says(&["recorded frame", "reads and writes back"]),
        "{unseen:?}"
    );
}

#[test]
fn census_gives_the_cause_when_the_release_before_the_head_cannot_be_named() {
    let repo = Repo::new("wrong-version");
    // The tag states a version that its commit's package does not.
    let commit = repo.commit(&Tree::at("0.78.1"), "a commit whose package states 0.78.1");
    let tag = repo.release("0.78.0", &commit);
    let head = repo.commit(&Tree::at("0.79.0"), "the head");
    let report = run(&repo, &tag, &head);
    assert_eq!(report.exit, 0, "{:?}", report.errors);
    assert!(
        report
            .text
            .lines()
            .any(|found| found.starts_with("== base ")
                && found.contains(" predecessor none ")
                && found.ends_with(" agree no")),
        "{}",
        report.text
    );
    let reason = crate::predecessor::before(&repo.directory, &head)
        .expect_err("the tag states another version than its commit's package");
    let cause = reason.lines().next().expect("a line");
    assert!(
        report
            .text
            .lines()
            .any(|found| found.starts_with("== base-check ") && found.contains(cause)),
        "{}",
        report.text
    );
}

fn words(arguments: &[&str]) -> Vec<String> {
    arguments
        .iter()
        .map(|argument| (*argument).to_owned())
        .collect()
}

fn is_refused(arguments: &[&str]) -> bool {
    matches!(invocation(&words(arguments)), Invocation::Refused(_))
}

/// The arguments of a census with every flag that takes a value.
const CENSUS_ARGUMENTS: [&str; 9] = [
    "--census",
    "--base",
    "packages/v0.78.0+0123456789ab",
    "--head",
    "HEAD",
    "--cli-base",
    "base.txt",
    "--cli-head",
    "head.txt",
];

#[test]
fn census_refuses_to_run_with_another_mode_in_either_order() {
    let others: [&[&str]; 12] = [
        &["--in-level"],
        &["--in-level", "--without-the-cut"],
        &["--level-releases"],
        &["--public-contract"],
        &["--predecessor"],
        &["--release-commit", "0.78", "0123456789abcdef"],
        &["--retain", "0.78", "--commit", "0123456789abcdef"],
        &["--check"],
        &["--out-dir", "elsewhere"],
        &["--help"],
        &["-h"],
        &["--no-such-flag"],
    ];
    for other in others {
        let after: Vec<&str> = CENSUS_ARGUMENTS.iter().chain(other).copied().collect();
        let before: Vec<&str> = other.iter().chain(&CENSUS_ARGUMENTS).copied().collect();
        assert!(is_refused(&after), "{after:?}");
        assert!(is_refused(&before), "{before:?}");
        // The same mode alone is left to the code that reads it.
        assert!(
            matches!(invocation(&words(other)), Invocation::Other),
            "{other:?}"
        );
    }
    assert!(matches!(
        invocation(&words(&CENSUS_ARGUMENTS)),
        Invocation::Census(_)
    ));
}

#[test]
fn census_refuses_a_flag_where_a_value_is_required() {
    let values = [
        ("--base", "packages/v0.78.0+0123456789ab"),
        ("--head", "HEAD"),
        ("--cli-base", "base.txt"),
        ("--cli-head", "head.txt"),
    ];
    for (taker, _) in values {
        for flag in ["--complete", "--strict-base", "--content"] {
            let mut arguments = vec!["--census"];
            for (name, value) in values {
                arguments.extend([name, if name == taker { flag } else { value }]);
            }
            assert!(is_refused(&arguments), "{arguments:?}");
        }
        // A flag that ends the arguments has no value either.
        let mut open = vec!["--census"];
        for (name, value) in values.iter().filter(|(name, _)| *name != taker) {
            open.extend([*name, *value]);
        }
        open.push(taker);
        assert!(is_refused(&open), "{open:?}");
    }
    let mut control = CENSUS_ARGUMENTS.to_vec();
    control.extend(["--complete", "--strict-base"]);
    let Invocation::Census(options) = invocation(&words(&control)) else {
        panic!("{control:?} is a census");
    };
    assert!(options.complete && options.strict_base && !options.content);
    assert_eq!(options.head, "HEAD");
    let crawls = options.command_line.expect("two crawl files");
    assert_eq!(
        (crawls.base, crawls.head),
        (PathBuf::from("base.txt"), PathBuf::from("head.txt"))
    );
}

#[test]
fn census_refuses_a_census_flag_given_twice() {
    // Each flag that a census takes, with the value it takes. The second copy is refused whether
    // its value is the first one's or another.
    let flags: [(&str, Option<(&str, &str)>); 8] = [
        ("--census", None),
        (
            "--base",
            Some((
                "packages/v0.78.0+0123456789ab",
                "packages/v0.78.1+ba9876543210",
            )),
        ),
        ("--head", Some(("HEAD", "main"))),
        ("--cli-base", Some(("base.txt", "other-base.txt"))),
        ("--cli-head", Some(("head.txt", "other-head.txt"))),
        ("--complete", None),
        ("--content", None),
        ("--strict-base", None),
    ];
    let control: Vec<&str> = CENSUS_ARGUMENTS
        .iter()
        .copied()
        .chain(["--complete", "--content", "--strict-base"])
        .collect();
    assert!(
        matches!(invocation(&words(&control)), Invocation::Census(_)),
        "{control:?}"
    );
    for (flag, values) in flags {
        let again: Vec<Vec<&str>> = match values {
            Some((first, second)) => vec![vec![flag, first], vec![flag, second]],
            None => vec![vec![flag]],
        };
        for copy in again {
            let mut arguments = control.clone();
            arguments.extend(copy);
            assert!(is_refused(&arguments), "{arguments:?}");
        }
    }
}

#[test]
fn census_refuses_a_census_flag_without_the_census() {
    for flag in [
        "--base",
        "--head",
        "--cli-base",
        "--cli-head",
        "--complete",
        "--content",
        "--strict-base",
    ] {
        assert!(is_refused(&[flag, "value"]), "{flag}");
        assert!(is_refused(&["--check", flag]), "{flag}");
    }
    assert!(is_refused(&["--census", "--base", "tag"]));
    assert!(is_refused(&[
        "--census",
        "--base",
        "packages/v0.78.0+0123456789ab",
        "--head",
        "HEAD",
        "--cli-base",
        "base.txt",
    ]));
}

mod host_record;
mod lock;
