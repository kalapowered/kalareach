//! The release record cites what a release was qualified against, and a record that is missing or
//! moved is refused.
//!
//! The repositories cited from are made here: a plugins repository whose commit the bundled
//! catalogue names, and a checkout of the release's own with the files the lock lists.

use std::path::{Path, PathBuf};
use std::process::Command;

use kr_release::record::{self, Elsewhere};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

fn hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn git(directory: &Path, arguments: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(directory)
        .args(arguments)
        .output()
        .expect("git runs");
    assert!(
        output.status.success(),
        "git {arguments:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

/// A repository with one file committed, and the commit.
fn repository_with(file: &str, contents: &str) -> (tempfile::TempDir, String) {
    let directory = tempfile::tempdir().expect("a directory");
    git(directory.path(), &["init", "-q"]);
    git(
        directory.path(),
        &["config", "user.email", "a@example.test"],
    );
    git(directory.path(), &["config", "user.name", "a"]);
    let path = directory.path().join(file);
    std::fs::create_dir_all(path.parent().expect("a parent")).expect("a directory");
    std::fs::write(&path, contents).expect("a file");
    git(directory.path(), &["add", "."]);
    git(directory.path(), &["commit", "-q", "-m", "a record"]);
    let commit = git(directory.path(), &["rev-parse", "HEAD"]);
    (directory, commit)
}

/// The notes of the plugins repository, as the lock cites them.
const NOTES: &str = "# Qualification notes\n";

struct Fixture {
    checkout: tempfile::TempDir,
    plugins: tempfile::TempDir,
    commit: String,
}

fn write(checkout: &Path, path: &str, contents: &str) {
    let file = checkout.join(path);
    std::fs::create_dir_all(file.parent().expect("a parent")).expect("a directory");
    std::fs::write(file, contents).expect("a file");
}

/// Leaves `channel`'s folder as the only channel folder of the checkout's `release/`.
fn select_channel(checkout: &Path, channel: &str) {
    for name in ["production-channel", "tester-channel"] {
        let _ = std::fs::remove_dir_all(checkout.join("release").join(name));
    }
    write(checkout, &format!("release/{channel}/root.json"), "{}");
}

/// Writes one bundled catalogue of a checkout: its lock, which names the plugins commit and pins the
/// index and its targets metadata, and the two files. `folder` and `lock` are the bundle's own.
fn write_bundle(root: &Path, folder: &str, lock: &str, commit: &str, index: &Value) {
    let index_text = index.to_string();
    let targets_text = json!({ "signed": { "targets": { "index.json": { "hashes": { "sha256": hex(index_text.as_bytes()) } } } } })
        .to_string();
    write(
        root,
        lock,
        &json!({
            "source": { "commit": commit },
            "metadata": [
                { "path": "targets/index.json", "digest": hex(index_text.as_bytes()) },
                { "path": "metadata/targets.json", "digest": hex(targets_text.as_bytes()) },
            ],
        })
        .to_string(),
    );
    write(root, &format!("{folder}/targets/index.json"), &index_text);
    write(
        root,
        &format!("{folder}/metadata/targets.json"),
        &targets_text,
    );
}

/// The production bundle's folder and lock, and the tester bundle's.
const PRODUCTION_BUNDLE: (&str, &str) = ("bundled-plugins", "bundled-plugins.lock");
const TESTER_BUNDLE: (&str, &str) = ("bundled-plugins-tester", "bundled-plugins-tester.lock");

/// A checkout of the production channel, with a lock, a bundled catalogue naming the plugins commit
/// and the files the lock lists. `index` is the catalogue's index, in both bundles.
fn fixture(index: &Value) -> Fixture {
    fixture_in(index, "production-channel")
}

/// A checkout whose `release/` folder holds the named channel's folder, and both bundles with the
/// same index and the one plugins commit.
fn fixture_in(index: &Value, channel: &str) -> Fixture {
    let (plugins, commit) = repository_with("docs/qualification-notes.md", NOTES);
    let checkout = tempfile::tempdir().expect("a directory");
    let root = checkout.path();
    write(root, &format!("release/{channel}/root.json"), "{}");
    write(root, "Cargo.lock", "# lock\n");
    write(
        root,
        "crates/kr-describe/profiles/small.json",
        &json!({
            "profile_id": "small",
            "model": { "repository": "a/b", "revision": "r1" },
            "conversion": { "revision": "r2" },
            "runtime": { "llama_cpp_revision": "r3" },
            "assets": [{ "file_name": "w.gguf", "sha256": "ab" }],
        })
        .to_string(),
    );
    for (folder, lock) in [PRODUCTION_BUNDLE, TESTER_BUNDLE] {
        write_bundle(root, folder, lock, &commit, index);
    }
    let lock = json!({
        "format": 1,
        "classes": {
            "vendor_routes": { "state": "recorded", "records": [{
                "repository": "https://example.test/kalareach-plugins",
                "revision": commit,
                "path": "docs/qualification-notes.md",
                "sha256": hex(NOTES.as_bytes()),
            }]},
            "dependency_and_runtime_revisions": { "state": "recorded", "records": [{ "path": "Cargo.lock" }] },
            "model_assets": { "state": "recorded", "records": [{ "path": "crates/kr-describe/profiles/*.json" }] },
            "provider_event_schemas": { "state": "unavailable", "capability": "voice.call", "reason": "this release leaves voice calls off" },
            "service_limits": { "state": "unavailable", "capability": "voice.call", "reason": "this release leaves voice calls off" },
        },
    });
    write(root, record::LOCK, &lock.to_string());
    Fixture {
        checkout,
        plugins,
        commit,
    }
}

/// The catalogue index this repository bundles, whose one entry names no build.
fn no_builds() -> Value {
    let path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../bundled-plugins/targets/index.json");
    let mut index: Value =
        serde_json::from_slice(&std::fs::read(path).expect("the index")).expect("an index");
    index["entries"] = json!([index["entries"][0].clone()]);
    index
}

/// A qualification result, as the signed index states one.
fn qualification() -> Value {
    json!({
        "capability_id": "agent.approval.respond/1",
        "capability_version": "1.0.0",
        "subject": "claude 2.1.278",
        "state": "version_qualified",
        "source": "signed_record",
        "profile_digest": "cd".repeat(32),
        "statement": "every case of the version qualification passed",
    })
}

fn edit_lock(fixture: &Fixture, edit: &dyn Fn(&mut Value)) {
    let path = fixture.checkout.path().join(record::LOCK);
    let mut lock: Value =
        serde_json::from_slice(&std::fs::read(&path).expect("a lock")).expect("a lock");
    edit(&mut lock);
    std::fs::write(path, lock.to_string()).expect("the lock");
}

fn elsewhere(fixture: &Fixture) -> Elsewhere {
    Elsewhere {
        plugins: Some(fixture.plugins.path().to_path_buf()),
        web: None,
    }
}

const TARGET: &str = "aarch64-apple-darwin";

/// KR-REQ-01.26: the record lists every class with the digest of each record, the model profiles'
/// revisions and assets among them, and the record the plugins repository holds at the cited
/// commit is read and held to its digest.
#[test]
fn the_record_lists_each_class_with_the_digest_of_every_record() {
    let fixture = fixture(&no_builds());
    let made = record::build(fixture.checkout.path(), TARGET, &elsewhere(&fixture), false)
        .expect("a record");
    let classes = made["classes"].as_array().expect("classes");
    assert_eq!(classes.len(), record::CLASSES.len());
    let vendor = &classes[0]["records"][0];
    assert_eq!(vendor["sha256"], hex(NOTES.as_bytes()));
    assert_eq!(vendor["read"], true, "the plugins repository was at hand");
    let model = &classes[2]["records"][0];
    assert_eq!(model["details"]["model_revision"], "r1");
    assert_eq!(model["details"]["runtime_revision"], "r3");
    assert_eq!(model["details"]["assets"][0]["file_name"], "w.gguf");
    assert_eq!(classes[3]["state"], "unavailable");
    assert_eq!(made["capabilities"], json!([]));

    // Without the repository at hand the record is cited by its digest and says it was not read.
    let cited = record::build(
        fixture.checkout.path(),
        TARGET,
        &Elsewhere::default(),
        false,
    )
    .expect("a record");
    assert_eq!(cited["classes"][0]["records"][0]["read"], false);
}

/// KR-REQ-01.26: a record that is missing or moved is refused.
#[test]
fn a_record_that_is_missing_or_moved_is_refused() {
    let fixture = fixture(&no_builds());
    let built = |fixture: &Fixture| {
        record::build(fixture.checkout.path(), TARGET, &elsewhere(fixture), false)
    };

    // The record is not the one that was cited.
    edit_lock(&fixture, &|lock| {
        lock["classes"]["vendor_routes"]["records"][0]["sha256"] = json!("0".repeat(64));
    });
    assert!(
        built(&fixture)
            .expect_err("a moved record")
            .to_string()
            .contains("not the record that was cited")
    );

    // The path is not in the repository at that commit.
    edit_lock(&fixture, &|lock| {
        lock["classes"]["vendor_routes"]["records"][0]["sha256"] = json!(hex(NOTES.as_bytes()));
        lock["classes"]["vendor_routes"]["records"][0]["path"] = json!("docs/gone.md");
    });
    assert!(
        built(&fixture)
            .expect_err("a missing record")
            .to_string()
            .contains("is missing from")
    );

    // A file of this checkout that is gone.
    edit_lock(&fixture, &|lock| {
        lock["classes"]["vendor_routes"]["records"][0]["path"] =
            json!("docs/qualification-notes.md");
        lock["classes"]["dependency_and_runtime_revisions"]["records"][0]["path"] =
            json!("Cargo.gone");
    });
    assert!(
        built(&fixture)
            .expect_err("a missing file")
            .to_string()
            .contains("is missing")
    );

    // A commit other than the one the bundled catalogue was taken from.
    edit_lock(&fixture, &|lock| {
        lock["classes"]["dependency_and_runtime_revisions"]["records"][0]["path"] =
            json!("Cargo.lock");
        lock["classes"]["vendor_routes"]["records"][0]["revision"] = json!("1".repeat(40));
    });
    assert!(
        built(&fixture)
            .expect_err("another commit")
            .to_string()
            .contains("bundled catalogue")
    );
    let _ = &fixture.commit;
}

/// KR-REQ-01.26: a class that is pending passes a run that proves the pipeline and not a release,
/// and a class that is unavailable names the capability it leaves off.
#[test]
fn a_pending_class_is_not_signed_for_release() {
    let fixture = fixture(&no_builds());
    edit_lock(&fixture, &|lock| {
        lock["classes"]["service_limits"] =
            json!({ "state": "pending", "reason": "not yet recorded" });
    });
    let root = fixture.checkout.path();
    let refused = record::build(root, TARGET, &elsewhere(&fixture), false).expect_err("pending");
    assert!(refused.to_string().contains("pending"), "{refused}");
    let allowed =
        record::build(root, TARGET, &elsewhere(&fixture), true).expect("a development run");
    assert_eq!(allowed["classes"][4]["state"], "pending");

    edit_lock(&fixture, &|lock| {
        lock["classes"]["service_limits"] = json!({ "state": "unavailable" });
    });
    let refused =
        record::build(root, TARGET, &elsewhere(&fixture), false).expect_err("no capability");
    assert!(
        refused.to_string().contains("which capability"),
        "{refused}"
    );

    edit_lock(&fixture, &|lock| {
        lock["classes"]
            .as_object_mut()
            .expect("classes")
            .remove("service_limits");
    });
    assert!(record::build(root, TARGET, &elsewhere(&fixture), false).is_err());
}

/// KR-REQ-12.33, KR-REQ-01.26: every capability a release enables by evidence cites the
/// qualification of its plugin, and a build whose plugin cites none is refused.
#[test]
fn a_build_whose_plugin_cites_no_qualification_enables_nothing() {
    let build = json!({
        "application": "claude", "distribution": "npm", "version": "2.1.278",
        "os": "mac_os", "architecture": "aarch64", "executable_digest": "ab".repeat(32),
    });
    let mut index = no_builds();
    index["entries"][0]["builds"] = json!([build]);
    let fixture = fixture(&index);
    let refused = record::build(fixture.checkout.path(), TARGET, &elsewhere(&fixture), false)
        .expect_err("no evidence");
    assert!(refused.to_string().contains("no evidence"), "{refused}");

    // With a qualification cited, the capability is enabled with it; for another platform's build
    // nothing is enabled.
    let mut index = no_builds();
    index["entries"][0]["builds"] = json!([build]);
    index["entries"][0]["qualification"] = json!([qualification()]);
    let fixture = self::fixture(&index);
    let made = record::build(fixture.checkout.path(), TARGET, &elsewhere(&fixture), false)
        .expect("a record");
    assert_eq!(made["capabilities"][0]["capability"], "metadata.match");
    assert_eq!(
        made["capabilities"][0]["qualification"][0]["subject"],
        "claude 2.1.278"
    );
    let elsewhere_made = record::build(
        fixture.checkout.path(),
        "x86_64-unknown-linux-gnu",
        &elsewhere(&fixture),
        false,
    )
    .expect("a record");
    assert_eq!(elsewhere_made["capabilities"], json!([]));
}

/// KR-REQ-12.33, KR-REQ-01.26: the agent builds and the evidence a release cites are read from the
/// index the bundled catalogue is locked to, as the catalogue reads it: an index other than the
/// locked one, a result that is not a result, and a result that claims what a host alone can
/// establish are each refused.
#[test]
fn the_index_a_release_cites_is_the_locked_one_and_a_catalogue_index() {
    let mut index = no_builds();
    index["entries"][0]["builds"] = json!([{
        "application": "claude", "distribution": "npm", "version": "2.1.278",
        "os": "mac_os", "architecture": "aarch64", "executable_digest": "ab".repeat(32),
    }]);
    index["entries"][0]["qualification"] = json!([qualification()]);
    let fixture = fixture(&index);
    let built = |fixture: &Fixture| {
        record::build(fixture.checkout.path(), TARGET, &elsewhere(fixture), false)
    };
    built(&fixture).expect("the control: the locked index, with a result");

    // An index that the lock does not pin: another generation's, put in beside the lock.
    let path = fixture
        .checkout
        .path()
        .join("bundled-plugins/targets/index.json");
    let kept = std::fs::read(&path).expect("the index");
    let mut moved = index.clone();
    moved["generation"] = json!(99);
    std::fs::write(&path, moved.to_string()).expect("moved");
    // With the targets metadata brought along, so that only the lock stands against it.
    let targets = fixture
        .checkout
        .path()
        .join("bundled-plugins/metadata/targets.json");
    let kept_targets = std::fs::read(&targets).expect("the metadata");
    std::fs::write(
        &targets,
        json!({ "signed": { "targets": { "index.json": { "hashes": { "sha256": hex(moved.to_string().as_bytes()) } } } } })
            .to_string(),
    )
    .expect("moved");
    let refused = built(&fixture).expect_err("another index");
    assert!(refused.to_string().contains("pins"), "{refused}");
    std::fs::write(&path, kept).expect("put back");
    std::fs::write(&targets, kept_targets).expect("put back");

    // A result that is not one, and one that claims a capability is available on a host.
    for (what, result) in [
        ("a null", Value::Null),
        ("a claim of host availability", {
            let mut result = qualification();
            result["state"] = json!("qualified_available");
            result
        }),
    ] {
        let mut index = index.clone();
        index["entries"][0]["qualification"] = json!([result]);
        let fixture = self::fixture(&index);
        assert!(built(&fixture).is_err(), "{what}");
    }
}

/// KR-REQ-01.26: a class the release says it leaves off for want of a capability does not name a
/// capability an agent build of the release enables.
#[test]
fn a_class_left_off_does_not_name_a_capability_that_is_enabled() {
    let mut index = no_builds();
    index["entries"][0]["builds"] = json!([{
        "application": "claude", "distribution": "npm", "version": "2.1.278",
        "os": "mac_os", "architecture": "aarch64", "executable_digest": "ab".repeat(32),
    }]);
    index["entries"][0]["qualification"] = json!([qualification()]);
    let fixture = fixture(&index);
    edit_lock(&fixture, &|lock| {
        lock["classes"]["service_limits"]["capability"] = json!("metadata.match");
    });
    let refused = record::build(fixture.checkout.path(), TARGET, &elsewhere(&fixture), false)
        .expect_err("an enabled capability left off");
    assert!(refused.to_string().contains("metadata.match"), "{refused}");
}

/// An index whose one entry names a build, and whose qualification result has the `subject` given,
/// so that a record shows which index it was read from.
fn index_with_build(subject: &str) -> Value {
    let mut index = no_builds();
    index["entries"][0]["builds"] = json!([{
        "application": "claude", "distribution": "npm", "version": "2.1.278",
        "os": "mac_os", "architecture": "aarch64", "executable_digest": "ab".repeat(32),
    }]);
    let mut result = qualification();
    result["subject"] = json!(subject);
    index["entries"][0]["qualification"] = json!([result]);
    index
}

/// KR-REQ-12.33, KR-REQ-01.26: a cut reads the index and the targets metadata of the bundle of its
/// own kind: a tester checkout reads the tester bundle's index and a production checkout the
/// production one, though the other bundle's index and targets metadata cannot be read at all. The
/// other bundle's lock stays readable, which a checkout holds one plugins commit by.
#[test]
fn a_cut_reads_the_index_and_targets_metadata_of_its_own_bundle_only() {
    let production_index = index_with_build("claude 2.1.278");
    let tester_index = index_with_build("claude 2.1.279");
    for (channel, other, subject) in [
        ("production-channel", TESTER_BUNDLE, "claude 2.1.278"),
        ("tester-channel", PRODUCTION_BUNDLE, "claude 2.1.279"),
    ] {
        let fixture = fixture_in(&production_index, channel);
        let root = fixture.checkout.path();
        write_bundle(
            root,
            TESTER_BUNDLE.0,
            TESTER_BUNDLE.1,
            &fixture.commit,
            &tester_index,
        );
        // The other bundle's index and metadata are made unreadable: a folder stands where each
        // file was. Its lock stays, which a checkout holds one plugins commit by.
        for file in ["targets/index.json", "metadata/targets.json"] {
            let path = root.join(other.0).join(file);
            std::fs::remove_file(&path).expect("a file");
            std::fs::create_dir(&path).expect("a folder in its place");
        }
        let made = record::build(root, TARGET, &elsewhere(&fixture), false);
        assert!(made.is_ok(), "{channel}: {made:?}");
        let made = made.expect("a record");
        assert_eq!(
            made["capabilities"][0]["qualification"][0]["subject"], subject,
            "{channel}"
        );
    }
}

/// The record names the kind of its cut, and a tree whose record names the other kind is refused
/// by the checkout that makes the other kind.
#[test]
fn the_record_names_the_kind_of_its_cut_and_a_tree_of_the_other_kind_is_refused() {
    let fixture = fixture_in(&index_with_build("claude 2.1.278"), "tester-channel");
    let root = fixture.checkout.path();
    let made = record::build(root, TARGET, &elsewhere(&fixture), false).expect("a tester record");
    assert_eq!(made["cut"], "tester");
    let tree = tempfile::tempdir().expect("a tree");
    record::write(tree.path(), &made).expect("the record is written");
    record::held(tree.path(), root, TARGET, &elsewhere(&fixture), false)
        .expect("the control: a tree of the checkout's own kind");

    // The same tree, held to a checkout that carries the production channel's folder.
    select_channel(root, "production-channel");
    let production = record::build(root, TARGET, &elsewhere(&fixture), false).expect("a record");
    assert_eq!(production["cut"], "production");
    let refused = record::held(tree.path(), root, TARGET, &elsewhere(&fixture), false)
        .expect_err("a tester tree under a production checkout");
    assert!(
        refused
            .to_string()
            .contains("not the record this checkout makes"),
        "{refused}"
    );
}

/// A checkout is made from one plugins revision: two locks that name two commits are refused, for a
/// cut of either kind, and a checkout that holds one lock is not.
#[test]
fn two_bundles_that_name_two_plugins_commits_are_refused() {
    let fixture = fixture(&no_builds());
    let root = fixture.checkout.path();
    record::build(root, TARGET, &elsewhere(&fixture), false)
        .expect("the control: both locks name one commit");

    let tester_lock = root.join(TESTER_BUNDLE.1);
    let mut lock: Value =
        serde_json::from_slice(&std::fs::read(&tester_lock).expect("a lock")).expect("a lock");
    lock["source"]["commit"] = json!("1".repeat(40));
    std::fs::write(&tester_lock, lock.to_string()).expect("the lock");
    for channel in ["production-channel", "tester-channel"] {
        select_channel(root, channel);
        let refused = record::build(root, TARGET, &elsewhere(&fixture), false)
            .expect_err("two plugins commits");
        assert!(
            refused.to_string().contains("different plugins commits"),
            "{channel}: {refused}"
        );
    }

    // With the tester bundle's lock gone, a production cut's lock stands alone and names the commit.
    std::fs::remove_file(&tester_lock).expect("the lock goes");
    select_channel(root, "production-channel");
    record::build(root, TARGET, &elsewhere(&fixture), false)
        .expect("a checkout with one lock is made from that lock's commit");
}

/// The lock a record cites is the one of its cut: the records name the production bundle's lock, and
/// a tester cut cites the tester bundle's in that place.
#[test]
fn the_record_cites_the_lock_of_its_own_cut() {
    for (channel, cited, other) in [
        (
            "production-channel",
            "bundled-plugins.lock",
            "bundled-plugins-tester.lock",
        ),
        (
            "tester-channel",
            "bundled-plugins-tester.lock",
            "bundled-plugins.lock",
        ),
    ] {
        let fixture = fixture_in(&no_builds(), channel);
        edit_lock(&fixture, &|lock| {
            lock["classes"]["dependency_and_runtime_revisions"]["records"] =
                json!([{ "path": "Cargo.lock" }, { "path": "bundled-plugins.lock" }]);
        });
        let made = record::build(fixture.checkout.path(), TARGET, &elsewhere(&fixture), false)
            .expect("a record");
        let records = made["classes"][1]["records"].as_array().expect("records");
        assert!(
            records.iter().any(|record| record["path"] == cited),
            "{channel} cites {cited}"
        );
        assert!(
            records.iter().all(|record| record["path"] != other),
            "{channel} does not cite {other}"
        );
    }
}

/// The record this repository's lock makes, with no other repository at hand: every class is
/// recorded and every file the lock lists is here.
#[test]
fn this_repository_s_lock_makes_a_record() {
    let checkout: PathBuf = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let made = record::build(&checkout, TARGET, &Elsewhere::default(), false).expect("a record");
    let classes = made["classes"].as_array().expect("classes");
    assert!(classes.iter().all(|class| class["state"] == "recorded"));
    assert!(classes[2]["records"].as_array().expect("profiles").len() >= 2);
}
