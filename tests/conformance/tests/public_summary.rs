//! The public summary that `kr-conformance summarize` writes from a result: its explicit schema, the
//! text it never carries, what its `passed` means, that its verdicts and counts are the result's,
//! the digest of the result file, and what it refuses.
//!
//! Each case builds a result as JSON, reads it into the crate's own `Document` and writes it to a
//! file of its own, then calls the command's library function over two files. No case starts a
//! program.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use kr_conformance::evidence::{Figure, KnownDifference};
use kr_conformance::id::Family;
use kr_conformance::identity::{
    Bounds, Commit, PackageVersion, PlanRecord, System, TerminalProfile, Tool, ToolSource,
    Toolchain,
};
use kr_conformance::map::{Binding, Reference};
use kr_conformance::observe::{Found, Observed, Program};
use kr_conformance::public_summary::{self, SCHEMA};
use kr_conformance::report::{
    ApplicationRecord, Counts, Document, IdentifierRecord, Identity, KnownDifferenceEntry, Outcome,
    RunRecord, RunRecordHeader, StepRecord, Summary, TerminalRecord, TestRecord, Verdict,
};
use serde_json::{Value, json};

fn digest(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// A passed result of one part of a plan: a Rust test that passed after a failed attempt, a test
/// whose only outcome is a known difference, a failed identifier, and one that was not run.
fn fixture() -> Value {
    json!({
        "schema": "kalareach.conformance/1",
        "repository": "kalareach",
        "run": {
            "started": "2026-09-25T10:00:00Z",
            "finished": "2026-09-25T10:41:07Z",
            "platform": "linux",
            "system": { "os": "linux", "release": "Ubuntu 24.04.3 LTS, Linux 6.11.0", "arch": "x86_64", "target": "x86_64-unknown-linux-gnu" },
            "commit": { "id": "0123456789abcdef0123456789abcdef01234567", "modified": false },
            "plan": { "path": "conformance/plan.toml", "sha256": "5f1c000000000000000000000000000000000000000000000000000000009a2b" },
            "tool": {
                "name": "kr-conformance",
                "version": "0.1.0",
                "release": "kalareach-conformance-1.0.0",
                "source": "tree",
                "bounds": { "sections": 30, "acceptance_rows": 35, "performance_rows": 10 }
            },
            "toolchain": {
                "rustc": "rustc 1.97.1 (abc 2026-01-01)",
                "cargo": "cargo 1.97.1 (abc 2026-01-01)",
                "node": "v22.23.1",
                "pnpm": "11.14.0",
                "typescript": "5.9.3",
                "phones": { "gradle": "8.14.3" }
            },
            "terminal_profile": { "profile": "kr-vt/1", "term": "xterm-256color" },
            "packages": [ { "name": "kr-term", "version": "0.1.0" } ],
            "applications": [ { "id": "neovim", "version": "0.12.5", "status": "installed", "url": "https://example.test/nvim", "sha256": "abcd", "build": "release", "reason": null } ],
            "selection": ["rust", "typescript"],
            "part": "2/3",
            "all_terminals": false,
            "evidence_directory": "/tmp/kr-test-artifacts"
        },
        "steps": [
            { "number": 1, "group": "rust", "what": "the workspace's tests", "command": "cargo test --locked --workspace", "needs": ["KR_SECRET_NAME"], "exit": 0, "seconds": 812, "log": "conformance/logs/01-tests.log", "error": null }
        ],
        "identifiers": {
            "KR-REQ-29.01": {
                "family": "requirement",
                "verdict": "passed",
                "counts": { "passed": 2, "failed": 0, "ignored": 1, "not_run": 0, "not_built": 0, "known_difference": 1, "flaky": 1 },
                "tests": [
                    {
                        "test": "kr-conformance --test report a_secret_test_name",
                        "source": "tests/conformance/tests/report.rs:10",
                        "keyed_by": "attached_comment",
                        "outcome": "passed",
                        "flaky": true,
                        "runs": [ { "step": 1, "outcome": "passed", "flaky": true } ],
                        "command": "cargo test -p kr-conformance --test report a_secret_test_name",
                        "needs": ["KR_SECRET_NAME"]
                    },
                    {
                        "test": "kr-conformance --test applications neovim::wide",
                        "source": "tests/conformance/tests/applications/neovim.rs:238",
                        "keyed_by": "test_name",
                        "outcome": "known_difference",
                        "reason": "a reason text that the summary never carries",
                        "runs": [ { "step": 1, "outcome": "ignored", "reason": "a reason text" } ],
                        "known_differences": [ { "package": "kr-conformance", "target": "applications", "test": "neovim::wide", "subject": "a skin tone", "application": "draws it as one cluster", "grid": "gives it 4 cells", "observed": "the observed text" } ]
                    }
                ]
            },
            "KR-REQ-05.01": {
                "family": "requirement",
                "verdict": "known_difference",
                "counts": { "passed": 0, "failed": 0, "ignored": 0, "not_run": 0, "not_built": 0, "known_difference": 1 },
                "tests": []
            },
            "KR-ACC-004": {
                "family": "acceptance",
                "verdict": "failed",
                "counts": { "passed": 1, "failed": 2, "ignored": 0, "not_run": 3, "not_built": 4, "known_difference": 0 },
                "tests": [],
                "references": [ { "source": "scripts/performance.sh:4", "context": "a script" } ]
            },
            "KR-PERF-004": {
                "family": "performance",
                "verdict": "not_run",
                "counts": { "passed": 0, "failed": 0, "ignored": 0, "not_run": 0, "not_built": 0, "known_difference": 0 },
                "tests": [],
                "figures": [ { "file": "a/figure.txt", "measurement": "a measurement", "lines": ["a line"] } ]
            }
        },
        "failures_outside_identifiers": [],
        "known_differences": [
            { "identifiers": ["KR-REQ-29.01"], "package": "kr-conformance", "target": "applications", "test": "neovim::wide", "subject": "a skin tone", "application": "draws it as one cluster", "grid": "gives it 4 cells", "observed": "the observed text" }
        ],
        "problems": [],
        "warnings": ["a warning text"],
        "summary": {
            "identifiers": 4, "passed": 1, "failed": 1, "not_run": 1, "known_difference": 1, "known_differences": 1,
            "tests": { "passed": 3, "failed": 2, "ignored": 1, "not_run": 3, "not_built": 4, "known_difference": 2, "flaky": 1 },
            "failed_steps": [], "failed_with_damage_seen": [], "failed_otherwise": []
        }
    })
}

/// A result with every member of every type that it holds present: each optional member is set,
/// each list has an item, and every text is a text of its own. Each type is built by name with all
/// its members, so a member added to a type of the result stops this from compiling until it is
/// set here, and the sentinel case then walks it.
#[allow(clippy::too_many_lines)]
fn complete_document() -> Document {
    let found = |kind: &str| match kind {
        "read" => Found::Read {
            size: 12,
            first_bytes: "first bytes text".to_owned(),
            modified: Some(1_700_000_000),
            created: Some(1_700_000_001),
            damage: Some("damage text".to_owned()),
        },
        "other" => Found::Other {
            kind: "a socket".to_owned(),
        },
        _ => Found::NotRead {
            reason: "not read reason text".to_owned(),
        },
    };
    let known = KnownDifference {
        package: "kr-conformance".to_owned(),
        target: "applications".to_owned(),
        test: "neovim::wide".to_owned(),
        subject: "a skin tone".to_owned(),
        application: "draws it as one cluster".to_owned(),
        grid: "gives it 4 cells".to_owned(),
        observed: "the observed text".to_owned(),
    };
    let counts = |passed, failed| Counts {
        passed,
        failed,
        ignored: 1,
        not_run: 2,
        not_built: 3,
        known_difference: 4,
        flaky: 5,
    };
    let record = |step: usize, name: &str| TestRecord {
        identity: Identity::Named(name.to_owned()),
        test: format!("kr-conformance --test report {name}"),
        source: "tests/conformance/tests/report.rs:10".to_owned(),
        keyed_by: Binding::AttachedComment,
        outcome: Outcome::Passed,
        reason: Some("a reason text that the summary never carries".to_owned()),
        flaky: true,
        runs: vec![RunRecord {
            step,
            outcome: Outcome::Ignored,
            reason: Some("a run reason text".to_owned()),
            flaky: true,
        }],
        command: Some("cargo test -p kr-conformance --test report a_secret_test_name".to_owned()),
        needs: vec!["KR_SECRET_NAME".to_owned()],
        known_differences: vec![known.clone()],
    };
    Document {
        schema: "kalareach.conformance/1".to_owned(),
        repository: "kalareach".to_owned(),
        run: RunRecordHeader {
            started: "2026-09-25T10:00:00Z".to_owned(),
            finished: "2026-09-25T10:41:07Z".to_owned(),
            platform: "linux".to_owned(),
            system: System {
                os: "linux".to_owned(),
                release: "Ubuntu 24.04.3 LTS".to_owned(),
                arch: "x86_64".to_owned(),
                target: "x86_64-unknown-linux-gnu".to_owned(),
            },
            commit: Commit {
                id: "0123456789abcdef0123456789abcdef01234567".to_owned(),
                modified: false,
            },
            plan: PlanRecord {
                path: "conformance/plan.toml".to_owned(),
                sha256: "5f1c000000000000000000000000000000000000000000000000000000009a2b"
                    .to_owned(),
            },
            tool: Tool {
                name: "kr-conformance".to_owned(),
                version: "0.1.0".to_owned(),
                release: Some("kalareach-conformance-1.0.0".to_owned()),
                source: Some(ToolSource::Tree),
                bounds: Bounds {
                    sections: 30,
                    acceptance_rows: 35,
                    performance_rows: 10,
                },
            },
            toolchain: Toolchain {
                rustc: Some("rustc 1.97.1 (abc 2026-01-01)".to_owned()),
                cargo: Some("cargo 1.97.1 (abc 2026-01-01)".to_owned()),
                node: Some("v22.23.1".to_owned()),
                pnpm: Some("11.14.0".to_owned()),
                typescript: Some("5.9.3".to_owned()),
                phones: BTreeMap::from([("gradle".to_owned(), "8.14.3".to_owned())]),
            },
            terminal_profile: Some(TerminalProfile {
                profile: "kr-vt/1".to_owned(),
                term: "xterm-256color".to_owned(),
            }),
            packages: vec![PackageVersion {
                name: "kr-term".to_owned(),
                version: "0.1.0".to_owned(),
            }],
            applications: Some(vec![ApplicationRecord {
                id: "neovim".to_owned(),
                version: "0.12.5".to_owned(),
                status: "installed".to_owned(),
                url: Some("https://example.test/nvim".to_owned()),
                sha256: Some("abcd".to_owned()),
                build: Some("release".to_owned()),
                reason: Some("an application reason text".to_owned()),
            }]),
            selection: vec!["rust".to_owned(), "typescript".to_owned()],
            part: Some("2/3".to_owned()),
            all_terminals: false,
            evidence_directory: "/tmp/kr-test-artifacts".to_owned(),
        },
        steps: vec![
            StepRecord {
                number: 1,
                group: "rust".to_owned(),
                what: "the workspace's tests".to_owned(),
                command: "cargo test --locked --workspace".to_owned(),
                needs: vec!["KR_SECRET_NAME".to_owned()],
                exit: Some(0),
                seconds: 812,
                log: "conformance/logs/01-tests.log".to_owned(),
                error: None,
                observation: None,
            },
            StepRecord {
                number: 2,
                group: "rust".to_owned(),
                what: "a step that could not start".to_owned(),
                command: "cargo build --locked".to_owned(),
                needs: vec![],
                exit: None,
                seconds: 1,
                log: "conformance/logs/02-build.log".to_owned(),
                error: Some("a step error text".to_owned()),
                observation: Some(Observed {
                    log: Some(found("read")),
                    programs: vec![
                        Program {
                            path: "/tmp/runner/kr-program-one".to_owned(),
                            lines: vec!["a line the program said".to_owned()],
                            said_by_runner: true,
                            observed_at: 1_700_000_002,
                            file: found("other"),
                        },
                        Program {
                            path: "/tmp/runner/kr-program-two".to_owned(),
                            lines: vec![],
                            said_by_runner: false,
                            observed_at: 1_700_000_003,
                            file: found("not_read"),
                        },
                    ],
                    test_failed: false,
                    unexplained_failure: true,
                    incomplete: true,
                }),
            },
        ],
        identifiers: BTreeMap::from([
            (
                "KR-REQ-29.01".to_owned(),
                IdentifierRecord {
                    family: Family::Requirement,
                    verdict: Verdict::Passed,
                    counts: counts(2, 0),
                    tests: vec![record(1, "a_secret_test_name")],
                    references: vec![Reference {
                        source: "scripts/performance.sh:4".to_owned(),
                        context: "a script".to_owned(),
                    }],
                    figures: vec![Figure {
                        file: "a/figure.txt".to_owned(),
                        measurement: "a measurement".to_owned(),
                        lines: vec!["a figure line".to_owned()],
                    }],
                },
            ),
            (
                "KR-ACC-004".to_owned(),
                IdentifierRecord {
                    family: Family::Acceptance,
                    verdict: Verdict::Failed,
                    counts: counts(1, 2),
                    tests: vec![],
                    references: vec![],
                    figures: vec![],
                },
            ),
        ]),
        failures_outside_identifiers: vec!["a failure outside text".to_owned()],
        known_differences: vec![KnownDifferenceEntry {
            identifiers: vec!["KR-REQ-29.01".to_owned()],
            difference: known,
        }],
        problems: vec!["a problem text".to_owned()],
        terminals: Some(vec![TerminalRecord {
            terminal: "a-terminal-name".to_owned(),
            outcome: Outcome::KnownDifference,
            reason: "a terminal reason text".to_owned(),
        }]),
        warnings: vec!["a warning text".to_owned()],
        summary: Summary {
            identifiers: 2,
            passed: 1,
            failed: 1,
            not_run: 0,
            known_difference: 0,
            known_differences: 1,
            tests: counts(3, 2),
            failed_steps: vec![2],
            failed_with_damage_seen: vec![],
            failed_otherwise: vec![2],
        },
    }
}

/// The fixture with the failure class that `change` makes, as a failed identifier, with the totals
/// of the result that say so.
fn failing(change: impl FnOnce(&mut Value)) -> Value {
    let mut value = fixture();
    change(&mut value);
    value
}

fn write_result(value: &Value) -> (tempfile::TempDir, PathBuf) {
    let directory = tempfile::tempdir().expect("a directory");
    let path = directory.path().join("result.json");
    std::fs::write(
        &path,
        serde_json::to_string_pretty(value).expect("JSON") + "\n",
    )
    .expect("the result file");
    (directory, path)
}

/// The summary the command writes for `value`, as text and as JSON.
fn summarized(value: &Value) -> (String, Value) {
    let (directory, result) = write_result(value);
    let out = directory.path().join("summary.json");
    public_summary::summarize(&result, &out).expect("a summary is written");
    let text = std::fs::read_to_string(&out).expect("the summary file");
    let parsed = serde_json::from_str(&text).expect("the summary is JSON");
    (text, parsed)
}

fn document_of(value: &Value) -> Document {
    serde_json::from_value(value.clone()).expect("a document")
}

/// Every key path of `value` whose value is not an object, with the identifiers' own ids standing
/// as `<id>`: the ids are data, and the rest is the schema.
fn leaf_paths(value: &Value) -> BTreeSet<String> {
    fn walk(value: &Value, path: &str, found: &mut BTreeSet<String>) {
        match value {
            Value::Object(map) => {
                for (key, inner) in map {
                    let key = if path == "identifiers" { "<id>" } else { key };
                    let here = if path.is_empty() {
                        key.to_owned()
                    } else {
                        format!("{path}.{key}")
                    };
                    walk(inner, &here, found);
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

/// What the command makes of `value`: its answer, and whether it left a file at `--out`.
fn attempt(value: &Value) -> (Result<(), public_summary::Refusal>, bool) {
    let (directory, result) = write_result(value);
    let out = directory.path().join("summary.json");
    let outcome = public_summary::summarize(&result, &out);
    (outcome, out.exists())
}

/// KR-REQ-29.01, the public summary: it holds none of the free text of a result. Every string of the
/// result that the summary does not carry is replaced by a sentinel of its own, found by walking the
/// serialised complete result (every member of every type set, so a member added later must be set
/// in `complete_document` to compile and is then covered); the summary, searched as text, holds no
/// sentinel, and holds each value that it does carry. A string that must stay one of a closed set
/// of words for the result to read is kept, and the case names those words.
#[test]
fn the_summary_holds_no_text_of_the_result_that_it_does_not_name_and_every_text_it_does() {
    let mut value = serde_json::to_value(complete_document()).expect("the result as JSON");
    // The result's own schema is what makes the file a result, and the summary names its own.
    let allowed_pointers: BTreeSet<&str> = [
        "/schema",
        "/repository",
        "/run/commit/id",
        "/run/platform",
        "/run/selection/0",
        "/run/selection/1",
        "/run/tool/name",
        "/run/tool/version",
        "/run/tool/release",
        "/run/tool/source",
        "/run/plan/sha256",
        "/run/part",
    ]
    .into();
    fn pointers(value: &Value, here: &str, found: &mut Vec<String>) {
        match value {
            Value::String(_) => found.push(here.to_owned()),
            Value::Array(items) => {
                for (at, item) in items.iter().enumerate() {
                    pointers(item, &format!("{here}/{at}"), found);
                }
            }
            Value::Object(map) => {
                for (key, item) in map {
                    pointers(item, &format!("{here}/{key}"), found);
                }
            }
            _ => {}
        }
    }
    // The ids of the identifiers are carried, and so are their values; the names of the phone
    // tools are free text: a key is a string of the result too.
    let phones = value["run"]["toolchain"]["phones"]
        .as_object_mut()
        .expect("phones");
    let tool = phones.remove("gradle").expect("a tool");
    phones.insert("SENTINEL-phones-key".to_owned(), tool);
    let mut all = Vec::new();
    pointers(&value, "", &mut all);
    let mut sentinels = Vec::new();
    let mut kept = Vec::new();
    for (number, pointer) in all.iter().enumerate() {
        if allowed_pointers.contains(pointer.as_str()) {
            continue;
        }
        let before = value.pointer(pointer).expect("a string").clone();
        let sentinel = format!("SENTINEL-{number}-{}", pointer.replace('/', "-"));
        *value.pointer_mut(pointer).expect("a string") = json!(sentinel);
        if serde_json::from_value::<Document>(value.clone()).is_ok() {
            sentinels.push(sentinel);
        } else {
            *value.pointer_mut(pointer).expect("a string") = before.clone();
            kept.push((pointer.clone(), before));
        }
    }
    sentinels.push("SENTINEL-phones-key".to_owned());
    let closed = [
        "kalareach.conformance/1",
        "requirement",
        "acceptance",
        "performance",
        "passed",
        "failed",
        "ignored",
        "not_run",
        "not_built",
        "known_difference",
        "attached_comment",
        "test_name",
        "read",
        "other",
        "not_read",
    ];
    for (pointer, kept) in &kept {
        assert!(
            kept.as_str().is_some_and(|word| closed.contains(&word)),
            "{pointer}: {kept} stays as it is for the result to read, and it is not one of the closed words"
        );
    }
    assert!(
        sentinels.len() > 30,
        "the walk replaced {} strings",
        sentinels.len()
    );
    let (text, _) = summarized(&value);
    for sentinel in &sentinels {
        assert!(
            !text.contains(sentinel.as_str()),
            "the summary carries {sentinel}:\n{text}"
        );
    }
    for allowed in [
        "kalareach",
        "0123456789abcdef0123456789abcdef01234567",
        "linux",
        "rust",
        "typescript",
        "kr-conformance",
        "0.1.0",
        "kalareach-conformance-1.0.0",
        "tree",
        "2/3",
        "5f1c000000000000000000000000000000000000000000000000000000009a2b",
        "KR-REQ-29.01",
        "KR-ACC-004",
    ] {
        assert!(
            text.contains(allowed),
            "the summary lacks {allowed}:\n{text}"
        );
    }
    // Never the plan's path, a name of a test, a command or a reason.
    for never in [
        "conformance/plan.toml",
        "a_secret_test_name",
        "KR_SECRET_NAME",
        "cargo test",
        "a reason text",
    ] {
        assert!(
            !text.contains(never),
            "the summary carries {never}:\n{text}"
        );
    }
}

/// KR-REQ-29.01, the public summary: its key set is the list that the README states, read from the
/// README, so a field added to the summary without a decision to state it fails here. The key set
/// does not depend on the data: a result with no release, no source and no part has the same keys.
#[test]
fn the_summarys_key_set_is_the_list_the_readme_states() {
    let readme = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("docs/conformance/README.md"),
    )
    .expect("the README");
    let section = readme
        .split("\n## ")
        .find(|section| section.starts_with("The summary\n"))
        .expect("the README has a section named The summary");
    let stated: BTreeSet<String> = section
        .lines()
        .filter(|line| line.starts_with("| `"))
        .filter_map(|line| line.split('`').nth(1))
        .map(str::to_owned)
        .collect();
    assert!(
        stated.len() > 30,
        "the README's table lists {} keys",
        stated.len()
    );
    let (_, full) = summarized(&fixture());
    let written = leaf_paths(&full);
    assert_eq!(written, stated, "the summary's key paths and the README's");
    let mut bare = fixture();
    bare["run"]["tool"]
        .as_object_mut()
        .expect("tool")
        .retain(|key, _| key != "release" && key != "source");
    bare["run"].as_object_mut().expect("run").remove("part");
    let (_, without) = summarized(&bare);
    assert_eq!(
        leaf_paths(&without),
        stated,
        "the key set with no release, no source and no part"
    );
    assert!(without["tool"]["release"].is_null() && without["selection"]["part"].is_null());
}

/// KR-REQ-29.01, the public summary: the README's example is the summary the tool writes, key for
/// key, with the identifiers' ids standing as data.
#[test]
fn the_readmes_example_summary_has_the_keys_of_the_summary_the_tool_writes() {
    let readme = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("docs/conformance/README.md"),
    )
    .expect("the README");
    let section = readme
        .split("\n## ")
        .find(|section| section.starts_with("The summary\n"))
        .expect("the README has a section named The summary");
    let start = section.find("```json\n").expect("an example") + "```json\n".len();
    let end = start
        + section[start..]
            .find("\n```")
            .expect("the example is closed");
    let example: Value = serde_json::from_str(&section[start..end]).expect("the example is JSON");
    let (_, written) = summarized(&fixture());
    assert_eq!(leaf_paths(&written), leaf_paths(&example));
    assert_eq!(example["schema"], json!(SCHEMA));
}

/// The answer of the document and the answer of the summary of `value`, so that each case of
/// `passed` asserts both sides and the expected answer, never `passed` alone.
fn both_answers(value: &Value) -> (bool, Value) {
    let (_, summary) = summarized(value);
    (document_of(value).passed(), summary["passed"].clone())
}

/// KR-REQ-29.01, the public summary: `passed` is `Document::passed()` over the whole document. A
/// control: a result in which nothing failed has `passed` true on both sides.
#[test]
fn an_all_passed_result_is_passed_on_both_sides() {
    let mut value = fixture();
    value["identifiers"]["KR-ACC-004"]["verdict"] = json!("passed");
    value["summary"]["failed"] = json!(0);
    value["summary"]["passed"] = json!(2);
    let (document, summary) = both_answers(&value);
    assert!(document, "the document's own answer");
    assert_eq!(summary, json!(true), "the summary's answer");
}

/// KR-REQ-29.01: a failed identifier makes the run not passed, on both sides.
#[test]
fn a_failed_identifier_is_not_passed_on_both_sides() {
    let (document, summary) = both_answers(&fixture());
    assert!(!document, "the document's own answer");
    assert_eq!(summary, json!(false), "the summary's answer");
}

/// KR-REQ-29.01: a problem makes the run not passed, on both sides.
#[test]
fn a_problem_is_not_passed_on_both_sides() {
    let value = failing(|value| {
        value["summary"]["failed"] = json!(0);
        value["problems"] = json!(["a record could not be read"]);
    });
    let (document, summary) = both_answers(&value);
    assert!(!document, "the document's own answer");
    assert_eq!(summary, json!(false), "the summary's answer");
}

/// KR-REQ-29.01: a failed step makes the run not passed, on both sides.
#[test]
fn a_failed_step_is_not_passed_on_both_sides() {
    let value = failing(|value| {
        value["summary"]["failed"] = json!(0);
        value["summary"]["failed_steps"] = json!([1]);
        value["summary"]["failed_otherwise"] = json!([1]);
    });
    let (document, summary) = both_answers(&value);
    assert!(!document, "the document's own answer");
    assert_eq!(summary, json!(false), "the summary's answer");
}

/// KR-REQ-29.01: a failure outside any identifier makes the run not passed, on both sides.
#[test]
fn a_failure_outside_an_identifier_is_not_passed_on_both_sides() {
    let value = failing(|value| {
        value["summary"]["failed"] = json!(0);
        value["failures_outside_identifiers"] = json!(["kr-x --test t a_test"]);
    });
    let (document, summary) = both_answers(&value);
    assert!(!document, "the document's own answer");
    assert_eq!(summary, json!(false), "the summary's answer");
}

/// KR-REQ-29.01: a terminal that did not pass makes the run not passed, on both sides, and a matrix
/// in which every terminal passed does not.
#[test]
fn a_terminal_that_did_not_pass_is_not_passed_on_both_sides() {
    let mut value = failing(|value| {
        value["summary"]["failed"] = json!(0);
        value["terminals"] = json!([
            { "terminal": "xterm", "outcome": "passed", "reason": "ran" },
            { "terminal": "kitty", "outcome": "not_run", "reason": "no such program" }
        ]);
    });
    let (document, summary) = both_answers(&value);
    assert!(
        !document,
        "the document's own answer with a terminal not run"
    );
    assert_eq!(
        summary,
        json!(false),
        "the summary's answer with a terminal not run"
    );
    value["terminals"][1]["outcome"] = json!("passed");
    let (document, summary) = both_answers(&value);
    assert!(
        document,
        "the document's own answer with every terminal passed"
    );
    assert_eq!(
        summary,
        json!(true),
        "the summary's answer with every terminal passed"
    );
}

/// KR-REQ-29.01: each identifier's verdict and seven counts are the result's, for a result with a
/// known difference and a flaky run, and the numbers are the lengths of the result's lists and its
/// totals under the names the result gives them.
#[test]
fn verdicts_and_counts_are_the_results_for_every_identifier() {
    let value = fixture();
    let (_, summary) = summarized(&value);
    let identifiers = value["identifiers"].as_object().expect("identifiers");
    assert_eq!(
        summary["identifiers"]
            .as_object()
            .expect("identifiers")
            .len(),
        identifiers.len()
    );
    for (id, record) in identifiers {
        assert_eq!(
            summary["identifiers"][id]["verdict"], record["verdict"],
            "{id}: the verdict"
        );
        let counts = &summary["identifiers"][id]["counts"];
        for name in [
            "passed",
            "failed",
            "ignored",
            "not_run",
            "not_built",
            "known_difference",
            "flaky",
        ] {
            assert_eq!(
                counts[name],
                record["counts"].get(name).cloned().unwrap_or(json!(0)),
                "{id}: {name}"
            );
        }
    }
    assert_eq!(summary["identifiers"]["KR-REQ-29.01"]["counts"]["flaky"], 1);
    assert_eq!(
        summary["identifiers"]["KR-REQ-29.01"]["counts"]["known_difference"],
        1
    );
    assert_eq!(
        summary["identifiers"]["KR-REQ-05.01"]["verdict"],
        "known_difference"
    );
    let totals = &value["summary"];
    for name in [
        "identifiers",
        "passed",
        "failed",
        "not_run",
        "known_difference",
        "known_differences",
    ] {
        assert_eq!(summary["counts"][name], totals[name], "counts.{name}");
    }
    for name in [
        "passed",
        "failed",
        "ignored",
        "not_run",
        "not_built",
        "known_difference",
        "flaky",
    ] {
        assert_eq!(
            summary["counts"]["tests"][name], totals["tests"][name],
            "counts.tests.{name}"
        );
    }
}

/// KR-REQ-29.01: the failure counts are the lengths of the result's lists and the number of
/// terminals that did not pass, never a step number or a text.
#[test]
fn the_failure_counts_are_lengths_and_numbers_only() {
    let value = failing(|value| {
        value["problems"] = json!(["one", "two"]);
        value["summary"]["failed_steps"] = json!([4, 9, 11]);
        value["failures_outside_identifiers"] = json!(["a", "b", "c", "d"]);
        value["terminals"] = json!([
            { "terminal": "a", "outcome": "passed", "reason": "" },
            { "terminal": "b", "outcome": "not_run", "reason": "x" },
            { "terminal": "c", "outcome": "failed", "reason": "y" }
        ]);
    });
    let (_, summary) = summarized(&value);
    assert_eq!(summary["counts"]["problems"], 2);
    assert_eq!(summary["counts"]["failed_steps"], 3);
    assert_eq!(summary["counts"]["failures_outside_identifiers"], 4);
    assert_eq!(summary["counts"]["terminals_not_passed"], 2);
    // With no terminal matrix there are none that did not pass.
    let (_, plain) = summarized(&fixture());
    assert_eq!(plain["counts"]["terminals_not_passed"], 0);
}

/// KR-REQ-29.01: the identities come from the members of the result that hold them: the commit and
/// whether it was modified, the digest of the plan and not its path, the platform, the groups, the
/// part as `number/parts` and whether the whole terminal matrix was asked for.
#[test]
fn the_identities_come_from_the_members_that_hold_them() {
    let mut value = fixture();
    value["run"]["commit"]["modified"] = json!(true);
    value["run"]["all_terminals"] = json!(true);
    let (_, summary) = summarized(&value);
    assert_eq!(summary["schema"], SCHEMA);
    assert_eq!(summary["schema"], "kalareach.conformance-summary/1");
    assert_eq!(summary["repository"], "kalareach");
    assert_eq!(
        summary["commit"],
        "0123456789abcdef0123456789abcdef01234567"
    );
    assert_eq!(summary["modified"], true);
    assert_eq!(summary["tool"]["name"], "kr-conformance");
    assert_eq!(summary["tool"]["release"], "kalareach-conformance-1.0.0");
    assert_eq!(summary["tool"]["source"], "tree");
    assert_eq!(summary["tool"]["bounds"], value["run"]["tool"]["bounds"]);
    assert_eq!(summary["plan_sha256"], value["run"]["plan"]["sha256"]);
    assert_eq!(summary["platform"], "linux");
    assert_eq!(
        summary["selection"]["groups"],
        json!(["rust", "typescript"])
    );
    assert_eq!(summary["selection"]["part"], "2/3");
    assert_eq!(summary["selection"]["all_terminals"], true);
    // The two flags are independent: each one set alone is read from its own member.
    for (modified, all_terminals) in [(true, false), (false, true)] {
        let mut alone = fixture();
        alone["run"]["commit"]["modified"] = json!(modified);
        alone["run"]["all_terminals"] = json!(all_terminals);
        let (_, summary) = summarized(&alone);
        assert_eq!(summary["modified"], json!(modified));
        assert_eq!(summary["selection"]["all_terminals"], json!(all_terminals));
    }
    // A result of the whole plan has no part.
    let mut whole = fixture();
    whole["run"].as_object_mut().expect("run").remove("part");
    let (_, summary) = summarized(&whole);
    assert!(summary["selection"]["part"].is_null());
}

/// KR-REQ-29.01: `result_sha256` is the digest of the bytes of the file as they were read: a result
/// with other whitespace is another file and gives another digest, which is the digest of those
/// bytes and not of the result written out again.
#[test]
fn the_result_digest_is_the_digest_of_the_files_bytes() {
    let value = fixture();
    let directory = tempfile::tempdir().expect("a directory");
    let mut digests = Vec::new();
    for (name, bytes) in [
        (
            "pretty.json",
            (serde_json::to_string_pretty(&value).expect("JSON") + "\n").into_bytes(),
        ),
        (
            "compact.json",
            serde_json::to_string(&value).expect("JSON").into_bytes(),
        ),
    ] {
        let result = directory.path().join(name);
        std::fs::write(&result, &bytes).expect("a result");
        let out = directory.path().join(format!("{name}.summary"));
        public_summary::summarize(&result, &out).expect("a summary");
        let summary: Value =
            serde_json::from_str(&std::fs::read_to_string(&out).expect("a summary")).expect("JSON");
        assert_eq!(summary["result_sha256"], json!(digest(&bytes)), "{name}");
        digests.push(summary["result_sha256"].clone());
    }
    assert_ne!(digests[0], digests[1], "other whitespace, another digest");
}

/// KR-REQ-29.01: a failed run still has a summary, which says it did not pass; the file is pretty
/// JSON that ends in a newline, as the result is.
#[test]
fn a_failed_run_still_has_a_summary_that_ends_in_a_newline() {
    let (text, summary) = summarized(&fixture());
    assert_eq!(summary["passed"], false);
    assert!(text.ends_with("}\n"), "{text:?}");
    assert!(text.contains("\n  \"schema\""), "pretty JSON: {text}");
}

/// KR-REQ-29.01: a result that is missing, is not a file that can be read or is not JSON is refused
/// with its reason, and nothing is written.
#[test]
fn a_result_that_is_missing_unreadable_or_not_json_is_refused_and_nothing_is_written() {
    let directory = tempfile::tempdir().expect("a directory");
    let out = directory.path().join("summary.json");
    let missing = directory.path().join("no-such-result.json");
    let refusal = public_summary::summarize(&missing, &out).expect_err("a missing result");
    assert!(
        refusal.to_string().contains("no-such-result.json"),
        "{refusal}"
    );
    assert!(!out.exists());
    // A folder cannot be read as a file.
    let refusal = public_summary::summarize(directory.path(), &out).expect_err("a folder");
    assert!(!refusal.to_string().is_empty());
    assert!(!out.exists());
    let text = directory.path().join("text.json");
    std::fs::write(&text, "this is not JSON\n").expect("a file");
    let refusal = public_summary::summarize(&text, &out).expect_err("not JSON");
    assert!(
        refusal.to_string().contains("JSON") || refusal.to_string().contains("json"),
        "{refusal}"
    );
    assert!(!out.exists());
}

/// KR-REQ-29.01: a result of another schema is refused and the reason names the schema it holds.
#[test]
fn a_result_of_another_schema_is_refused() {
    let mut value = fixture();
    value["schema"] = json!("kalareach.conformance/2");
    let (outcome, written) = attempt(&value);
    let reason = outcome.expect_err("another schema is refused").to_string();
    assert!(!written, "no file is written for a refused result");
    assert!(
        reason.contains("schema") && reason.contains("kalareach.conformance/2"),
        "{reason}"
    );
}

/// KR-REQ-29.01: a result of an older tool, with no `tool` or no `plan` in its run, lacks a member
/// that the document needs and is refused, naming the member.
#[test]
fn a_result_with_no_tool_or_no_plan_is_refused_by_the_member_it_lacks() {
    for member in ["tool", "plan"] {
        let mut value = fixture();
        value["run"].as_object_mut().expect("run").remove(member);
        let (outcome, written) = attempt(&value);
        let reason = outcome.expect_err("a result with no member").to_string();
        assert!(
            !written,
            "{member}: no file is written for a refused result"
        );
        assert!(reason.contains(member), "{member}: {reason}");
    }
    let mut value = fixture();
    value.as_object_mut().expect("document").remove("summary");
    let (outcome, written) = attempt(&value);
    let reason = outcome.expect_err("a result with no totals").to_string();
    assert!(!written, "no file is written for a refused result");
    assert!(reason.contains("summary"), "{reason}");
}

/// KR-REQ-29.01: a part that is not `number/parts` is refused, so that text of a result cannot
/// reach the summary through the part.
#[test]
fn a_part_that_is_not_a_number_of_parts_is_refused() {
    for part in ["a secret", "0/3", "4/3", "2/", "-1/3"] {
        let mut value = fixture();
        value["run"]["part"] = json!(part);
        let (outcome, written) = attempt(&value);
        let reason = outcome.expect_err(part).to_string();
        assert!(!written, "{part}: no file is written for a refused result");
        assert!(reason.contains("part"), "{part}: {reason}");
    }
}

/// KR-REQ-29.01: an `--out` that exists is not overwritten, and its directory must exist.
#[test]
fn an_out_that_exists_is_not_overwritten_and_its_directory_must_exist() {
    let (directory, result) = write_result(&fixture());
    let out = directory.path().join("summary.json");
    std::fs::write(&out, "an earlier summary\n").expect("a file");
    let refusal = public_summary::summarize(&result, &out).expect_err("an existing out");
    assert!(refusal.to_string().contains("summary.json"), "{refusal}");
    assert_eq!(
        std::fs::read_to_string(&out).expect("the file"),
        "an earlier summary\n",
        "nothing is overwritten"
    );
    let elsewhere = directory.path().join("no-such-folder").join("summary.json");
    let refusal = public_summary::summarize(&result, &elsewhere).expect_err("no directory");
    assert!(!refusal.to_string().is_empty());
    assert!(!elsewhere.exists());
}
