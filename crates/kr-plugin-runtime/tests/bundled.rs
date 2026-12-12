//! First use of the bundled generation, with nothing reachable.
//!
//! A fresh installation has no repository. Section 11 still requires it to activate what it was
//! shipped with: bundled, installed, pinned and live-bound payloads remain available offline, a
//! package activates atomically once all its payloads verify, and a payload that is not there
//! answers `PACKAGE_UNAVAILABLE_OFFLINE` rather than a capability nobody could perform.
//!
//! The host carries a signed catalogue generation: the metadata that verifies it, its index and the
//! adapters' packages. Seeding enrols the official repository against the highest root that
//! generation ships, activates the generation through the ordinary update client over a transport
//! made of the bundle's own bytes, and installs each bundled package once, enabled, with nothing
//! granted. These cases run that over the committed bundle.
//!
//! # What this suite establishes about the network, and what it does not
//!
//! Not that the code "did not happen to need" the network. Three things, each with its own limit.
//!
//! 1. **The run is made unable to reach it.** The whole test binary is run a second time inside a
//!    kernel denial: on macOS `sandbox-exec` with a profile that denies `network*` to remote and
//!    local IP addresses (`(deny network* (remote ip))(deny network* (local ip))`), which refuses
//!    the IP sockets outright and leaves a Unix socket alone, and on Linux
//!    `bwrap --unshare-net --dev-bind / /`, which puts the process in a network namespace with no
//!    interface and no route. Both are unprivileged, and the acceptance evidence records one run of
//!    each beside an ordinary run.
//! 2. **The suite proves the denial rather than trusting the wrapper.** Those runs set
//!    `KR_REQUIRE_NO_NETWORK=1`. Every case that claims an offline result then opens two outbound
//!    TCP connections to literal addresses and sends one datagram, before it does anything else,
//!    and requires all three to fail. A wrapper that was not denying anything fails the suite here
//!    instead of letting it pass quietly; with the variable unset the suite makes no offline claim
//!    at all. The negative control for this is a run with the network available and the variable
//!    set, which fails.
//! 3. **The path under test has no way to reach it.** The catalogue's seed reads the bundle's bytes
//!    through an in-memory transport and installs from them: the catalogue is built with no
//!    network transport at all here, so there is no address, no client and no socket on it.
//!
//! The limits, stated rather than glossed. The wrappers cut off the external IP network; neither
//! forbids every socket operation, and `--dev-bind / /` leaves Unix sockets on the filesystem
//! reachable. The probes are IPv4 and cover two destinations. A denial that the code under test
//! caught and ignored would not show up here; a filter that killed the process on a socket call
//! would catch that, and is not what these wrappers do. What is established is that the bundled
//! generation seeds, and answers for what it does not carry, with the external network
//! kernel-denied to the process doing it.

use std::net::{SocketAddr, TcpStream, UdpSocket};
use std::time::Duration;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use kr_plugin_catalogue::{Catalogue, PackageCheck, PackageLimits, SeedBundle, SeedTrust};
use kr_plugin_sdk::bundle::{BundleLock, LOCK_FILE};
use kr_protocol::ids::EnvironmentId;
use kr_protocol::scalars::Uuid;

/// The variable that turns "this run claims to be offline" into something the suite checks.
const REQUIRE_NO_NETWORK: &str = "KR_REQUIRE_NO_NETWORK";

/// Proves that this process cannot reach the network, when the run says it should not be able to.
///
/// Two families, because the two wrappers refuse at different points: macOS refuses to create the
/// socket, and a network namespace creates one and has nowhere to send it. Either way the attempt
/// has to fail, and a reachable address here is a failed run rather than a passed one.
fn establish_that_nothing_reaches_the_network() {
    let Ok(required) = std::env::var(REQUIRE_NO_NETWORK) else {
        eprintln!(
            "{REQUIRE_NO_NETWORK} is not set: this run exercises the offline path and does not \
             claim the network was unreachable"
        );
        return;
    };
    assert_eq!(
        required, "1",
        "{REQUIRE_NO_NETWORK} is set to {required:?}; it is set to 1 or left unset"
    );

    for address in ["1.1.1.1:443", "8.8.8.8:53"] {
        let parsed: SocketAddr = address
            .parse()
            .expect("a literal address needs no resolver");
        let outcome = TcpStream::connect_timeout(&parsed, Duration::from_secs(2));
        assert!(
            outcome.is_err(),
            "{REQUIRE_NO_NETWORK}=1 and {address} answered, so this run was not offline"
        );
    }

    let sent = UdpSocket::bind("0.0.0.0:0").and_then(|socket| {
        socket.connect("8.8.8.8:53")?;
        socket.send(b"kalareach")
    });
    assert!(
        sent.is_err(),
        "{REQUIRE_NO_NETWORK}=1 and a datagram left this process, so this run was not offline"
    );
}

/// The repository this test binary was built from.
fn repository() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("the repository root")
}

/// The committed lock.
fn lock_text() -> String {
    std::fs::read_to_string(repository().join(LOCK_FILE)).expect("the committed lock reads")
}

/// Every file under a directory, by its path relative to it.
fn read_tree(root: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut found = BTreeMap::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(directory) = stack.pop() {
        for entry in std::fs::read_dir(&directory)
            .expect("a directory")
            .flatten()
        {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else {
                found.insert(
                    path.strip_prefix(root)
                        .expect("inside the tree")
                        .to_string_lossy()
                        .replace('\\', "/"),
                    std::fs::read(&path).expect("a file"),
                );
            }
        }
    }
    found
}

/// The committed bundle's files, as the host compiles them in.
fn committed_files() -> BTreeMap<String, Vec<u8>> {
    read_tree(&repository().join("bundled-plugins"))
}

/// A bundle of `files` under the committed lock, trusting the development lineage as this build
/// does.
fn bundle_of(
    lock: &str,
    files: BTreeMap<String, Vec<u8>>,
) -> Result<SeedBundle, kr_plugin_catalogue::CatalogueError> {
    SeedBundle::from_files(lock.as_bytes(), files, SeedTrust::compiled())
}

/// A catalogue on the internal disk with no network transport at all.
fn offline_catalogue(home: &Path) -> Catalogue {
    let mut catalogue = Catalogue::open(
        &home.join("catalogue"),
        std::sync::Arc::new(
            kr_plugin_catalogue::transport::RepositoryTransport::local_only(
                "this host has no network",
            ),
        ),
    )
    .expect("a catalogue");
    catalogue.set_fetches_network(false);
    catalogue
}

fn environment() -> EnvironmentId {
    EnvironmentId::new(Uuid::NIL)
}

/// Flips one byte of a file of the bundle.
fn flip_one_byte(files: &mut BTreeMap<String, Vec<u8>>, path: &str) {
    files.get_mut(path).expect("a bundled file")[0] ^= 1;
}

#[tokio::test]
async fn the_bundled_generation_seeds_a_fresh_installation_with_nothing_reachable() {
    establish_that_nothing_reaches_the_network();

    let home = tempfile::tempdir().expect("a directory");
    let mut catalogue = offline_catalogue(home.path());
    // A test build of this program has the tester feature only if its command line names it.
    let bundle = SeedBundle::embedded().expect("the committed bundle is whole");
    assert!(
        catalogue.repositories().expect("records").is_empty(),
        "at the base nothing is enrolled and nothing is installed"
    );

    let outcome = catalogue
        .seed(
            &bundle,
            environment(),
            kr_plugin_sdk::limits::RepositoryBudgets::defaults(),
        )
        .await;

    if !cfg!(debug_assertions) {
        // A release trusts no development root: the bundle is refused and nothing is written.
        assert!(outcome.installed.is_empty(), "{}", outcome.report());
        assert!(catalogue.repositories().expect("records").is_empty());
        return;
    }
    assert!(outcome.failure.is_none(), "{}", outcome.report());
    assert_eq!(
        outcome.installed.len(),
        bundle.packages().len(),
        "{}",
        outcome.report()
    );
    let id = kr_plugin_catalogue::RepositoryId::new("official").expect("an identifier");
    let store = catalogue.store(&id).expect("a store");
    for package in bundle.packages() {
        let installation = catalogue
            .installation(environment(), &package.plugin_id)
            .expect("records")
            .expect("the package is installed");
        assert!(installation.enabled);
        assert!(
            installation.grant.capabilities().is_empty(),
            "nothing is granted by the seed"
        );
        assert_eq!(installation.package_digest, package.manifest.digest);
        // Usable rather than merely present: the package is whole where it is installed, and its
        // manifest names the executable it recognises.
        let PackageCheck::Complete(ready) = store
            .check_package(installation.package_digest, PackageLimits::format())
            .expect("a readable store")
        else {
            panic!("{} is not a whole package", package.plugin_id);
        };
        assert!(
            !ready.manifest().match_rules.is_empty(),
            "{} recognises the application it declares",
            package.plugin_id
        );
    }
    // The declarative package presents through the document it carries.
    let example = bundle
        .packages()
        .iter()
        .find(|package| package.plugin_id.as_str() == "kalareach/example-declarative")
        .expect("the example package is bundled");
    let presentation = store
        .package_dir(example.manifest.digest)
        .join("presentation.json");
    let document: kr_plugin_sdk::presentation::PresentationManifest =
        serde_json::from_slice(&std::fs::read(presentation).expect("the document"))
            .expect("the presentation parses");
    assert!(!document.nodes.is_empty());
}

#[test]
fn every_bundled_file_is_the_file_the_lock_names() {
    establish_that_nothing_reaches_the_network();

    let bundle = bundle_of(&lock_text(), committed_files()).expect("the committed bundle is whole");
    let mut total = 0usize;
    for package in bundle.packages() {
        let mut sum = 0u64;
        for file in package.files() {
            let bytes = bundle
                .file(&format!("{}/{}", package.directory, file.path))
                .expect("a bundled file");
            assert_eq!(
                kr_plugin_sdk::digest::PayloadDigest::of(bytes),
                file.digest,
                "{} is the file the lock names",
                file.path
            );
            sum += bytes.len() as u64;
            total += 1;
        }
        assert_eq!(sum, package.total_size_bytes.get(), "{}", package.plugin_id);
    }
    assert!(total > 0);
}

/// A byte changed after the lock was written is refused, in each kind of file a bundle holds, and
/// the bundle that refuses it seeds nothing: the packages stay uninstalled.
#[tokio::test]
async fn a_byte_edited_after_the_lock_is_refused_and_the_package_stays_unactivated() {
    establish_that_nothing_reaches_the_network();

    let lock = lock_text();
    let files = committed_files();
    bundle_of(&lock, files.clone()).expect("the control: the bundle as it was locked");
    let kinds = [
        ("a metadata file", "metadata/timestamp.json"),
        ("the index", "targets/index.json"),
        (
            "a manifest",
            "targets/packages/kalareach/example-declarative/0.1.0/plugin.json",
        ),
        (
            "a payload",
            "targets/packages/kalareach/example-declarative/0.1.0/README.md",
        ),
    ];
    for (what, path) in kinds {
        let mut edited = files.clone();
        flip_one_byte(&mut edited, path);
        let error = bundle_of(&lock, edited).expect_err(what);
        assert!(
            error
                .to_string()
                .contains("is not what the bundled lock names"),
            "{what}: {error}"
        );
    }
}

/// The digest is checked before anything is read as a document: a manifest replaced by the same
/// number of bytes that are not JSON is refused for its digest, not for its syntax.
#[test]
fn the_digest_is_checked_before_anything_is_read_as_a_document() {
    establish_that_nothing_reaches_the_network();

    let path = "targets/packages/kalareach/example-declarative/0.1.0/plugin.json";
    let mut files = committed_files();
    let length = files[path].len();
    files.insert(path.to_owned(), vec![b'{'; length]);

    let error = bundle_of(&lock_text(), files).expect_err("the manifest was changed");

    assert!(
        error
            .to_string()
            .contains("is not what the bundled lock names"),
        "the refusal is about the digest and not about the syntax: {error}"
    );
}

/// A file the lock does not name, a root missing from the chain and a lock that disagrees with its
/// manifest are each refused.
#[test]
fn a_bundle_that_does_not_match_its_lock_is_refused() {
    establish_that_nothing_reaches_the_network();

    let lock = lock_text();
    let mut extra = committed_files();
    extra.insert("targets/extra.json".to_owned(), b"{}".to_vec());
    assert!(
        bundle_of(&lock, extra)
            .expect_err("an undeclared file")
            .to_string()
            .contains("which its lock does not name")
    );

    let mut gone = committed_files();
    gone.remove("targets/packages/kalareach/example-declarative/0.1.0/README.md");
    assert!(
        bundle_of(&lock, gone)
            .expect_err("a payload that is gone")
            .to_string()
            .contains("does not carry")
    );

    let disagreeing = lock.replace("\"0.1.0\"", "\"0.2.0\"");
    let error = bundle_of(&disagreeing, committed_files()).expect_err("a lock that disagrees");
    assert!(error.to_string().contains("0.1.0"), "{error}");
}

#[test]
fn a_lock_that_names_a_path_outside_the_package_does_not_read() {
    let text = lock_text();
    for unsafe_path in [
        "../escape.md",
        "/etc/hosts",
        "fixtures/../../escape.md",
        "a\\b.md",
    ] {
        let escaped = unsafe_path.replace('\\', "\\\\");
        let altered = text.replacen("\"README.md\"", &format!("\"{escaped}\""), 1);
        assert!(
            BundleLock::from_slice(altered.as_bytes(), "lock").is_err(),
            "{unsafe_path} is not a path a package may name"
        );
    }
}

/// The synchronisation script's offline half, run over the committed bundle and over copies of it
/// that have been changed. This is the check continuous integration runs, and the rejections
/// section 11 asks for at the point where a bundle is made rather than where it is read.
#[cfg(unix)]
#[test]
fn the_script_verifies_the_committed_bundle_and_refuses_a_changed_one() {
    use std::os::unix::fs::symlink;
    use std::process::Command;

    require_script_programs();

    let repository = repository();
    let script = repository.join("scripts/sync-bundled-plugins.sh");
    let copy = || {
        let directory = tempfile::tempdir().expect("a directory");
        let bundle_root = directory.path().join("bundled-plugins");
        for (path, bytes) in committed_files() {
            let target = bundle_root.join(&path);
            std::fs::create_dir_all(target.parent().expect("a parent")).expect("a directory");
            std::fs::write(&target, bytes).expect("a file");
        }
        let lock = directory.path().join(LOCK_FILE);
        std::fs::copy(repository.join(LOCK_FILE), &lock).expect("the lock copies");
        (directory, bundle_root, lock)
    };
    let verify = |bundle_root: &Path, lock: &Path, extra: &[&str]| -> std::process::Output {
        Command::new("bash")
            .arg(&script)
            .arg("--verify")
            .args(extra)
            .arg("--bundle-root")
            .arg(bundle_root)
            .arg("--lock")
            .arg(lock)
            .current_dir(&repository)
            .output()
            .expect("the script runs")
    };

    let committed = verify(
        &repository.join("bundled-plugins"),
        &repository.join(LOCK_FILE),
        &[],
    );
    assert!(
        committed.status.success(),
        "the committed bundle matches the committed lock: {}",
        String::from_utf8_lossy(&committed.stderr)
    );
    // A release trusts no root yet, so the release reading refuses the committed bundle.
    let release = verify(
        &repository.join("bundled-plugins"),
        &repository.join(LOCK_FILE),
        &["--release"],
    );
    assert!(
        !release.status.success()
            && String::from_utf8_lossy(&release.stderr).contains("a release trusts no root yet"),
        "{}",
        String::from_utf8_lossy(&release.stderr)
    );

    // One byte, an undeclared file, a link in place of a payload, a missing payload, a missing
    // root, a root.json that is not the highest root: each is a thing a bundle has to refuse, and
    // each has to be refused by the check that runs where no repository is reachable.
    /// One way a bundle can drift from the lock that names it.
    type Drift = (&'static str, Box<dyn Fn(&Path)>);
    let example = "targets/packages/kalareach/example-declarative/0.1.0";
    let cases: Vec<Drift> = vec![
        (
            "a changed byte",
            Box::new(move |root: &Path| {
                let path = root.join(example).join("README.md");
                let mut bytes = std::fs::read(&path).expect("a payload");
                bytes[0] ^= 1;
                std::fs::write(path, bytes).expect("a payload");
            }),
        ),
        (
            "an undeclared file",
            Box::new(move |root: &Path| {
                std::fs::write(root.join(example).join("extra.json"), b"{}").expect("a file");
            }),
        ),
        (
            "a link in place of a payload",
            Box::new(move |root: &Path| {
                let payload = root.join(example).join("presentation.json");
                std::fs::remove_file(&payload).expect("a removable payload");
                symlink("/etc/hosts", &payload).expect("a link");
            }),
        ),
        (
            "a payload that is gone",
            Box::new(move |root: &Path| {
                std::fs::remove_file(root.join(example).join("fixtures/visibility.json"))
                    .expect("a removable payload");
            }),
        ),
        (
            "an undeclared directory",
            Box::new(move |root: &Path| {
                std::fs::create_dir(root.join(example).join("spare")).expect("a directory");
            }),
        ),
        (
            "a numbered root that is gone",
            Box::new(|root: &Path| {
                std::fs::remove_file(root.join("metadata/1.root.json")).expect("a root");
            }),
        ),
        (
            "a root.json that is not the highest root",
            Box::new(|root: &Path| {
                std::fs::write(root.join("metadata/root.json"), b"{}").expect("a root");
            }),
        ),
    ];

    for (what, change) in cases {
        let (_directory, bundle_root, lock_path) = copy();
        change(&bundle_root);
        let outcome = verify(&bundle_root, &lock_path, &[]);
        assert!(
            !outcome.status.success(),
            "{what} is drift and the check has to say so"
        );
    }

    // A lock that names another generation than the index carries is refused.
    let (_directory, bundle_root, lock_path) = copy();
    let mut lock: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&lock_path).expect("a lock"))
            .expect("a readable lock");
    lock["source"]["generation"] = serde_json::json!("1");
    std::fs::write(&lock_path, lock.to_string()).expect("a lock");
    let outcome = verify(&bundle_root, &lock_path, &[]);
    assert!(
        !outcome.status.success()
            && String::from_utf8_lossy(&outcome.stderr).contains("the lock names generation 1"),
        "{}",
        String::from_utf8_lossy(&outcome.stderr)
    );

    // The check that scans the files is not skipped when the scan cannot be loaded: a copy of the
    // script with no scan beside it says so and fails.
    let (_directory, bundle_root, lock_path) = copy();
    let alone = tempfile::tempdir().expect("a directory");
    std::fs::create_dir_all(alone.path().join("scripts")).expect("a directory");
    std::fs::copy(
        &script,
        alone.path().join("scripts/sync-bundled-plugins.sh"),
    )
    .expect("the script copies");
    let outcome = Command::new("bash")
        .arg(alone.path().join("scripts/sync-bundled-plugins.sh"))
        .arg("--verify")
        .arg("--bundle-root")
        .arg(&bundle_root)
        .arg("--lock")
        .arg(&lock_path)
        .current_dir(alone.path())
        .output()
        .expect("the script runs");
    assert!(
        !outcome.status.success()
            && String::from_utf8_lossy(&outcome.stderr).contains("cannot be loaded"),
        "{}",
        String::from_utf8_lossy(&outcome.stderr)
    );

    // A shipped root that names a key neither the development set nor a production set commits is
    // refused, whichever root it is: the lock is made consistent with the changed bytes, so only
    // the keys are what is wrong.
    let (_directory, bundle_root, lock_path) = copy();
    let mut lock: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&lock_path).expect("a lock"))
            .expect("a readable lock");
    let root_text =
        std::fs::read_to_string(bundle_root.join("metadata/1.root.json")).expect("a root");
    let mut root: serde_json::Value = serde_json::from_str(&root_text).expect("a root document");
    let foreign = "ab".repeat(32);
    root["signed"]["roles"]["root"]["keyids"] = serde_json::json!([foreign]);
    let changed = serde_json::to_string(&root).expect("a root");
    for name in ["metadata/1.root.json", "metadata/root.json"] {
        std::fs::write(bundle_root.join(name), &changed).expect("a root");
    }
    let digest = kr_plugin_sdk::digest::PayloadDigest::of(changed.as_bytes()).to_string();
    for entry in lock["metadata"].as_array_mut().expect("metadata") {
        if entry["path"] == "metadata/1.root.json" || entry["path"] == "metadata/root.json" {
            entry["digest"] = serde_json::json!(digest);
            entry["size_bytes"] = serde_json::json!(changed.len().to_string());
        }
    }
    lock["trust_root"]["digest"] = serde_json::json!(digest);
    lock["trust_root"]["key_ids"] = serde_json::json!([foreign]);
    std::fs::write(&lock_path, lock.to_string()).expect("a lock");
    let outcome = verify(&bundle_root, &lock_path, &[]);
    assert!(
        !outcome.status.success()
            && String::from_utf8_lossy(&outcome.stderr)
                .contains("names root keys that are not all development keys"),
        "{}",
        String::from_utf8_lossy(&outcome.stderr)
    );

    // A file that is a private key, locked consistently with what it now holds, is refused by the
    // release scan's own checks, whatever the file is called.
    let (_directory, bundle_root, lock_path) = copy();
    let path = bundle_root.join(example).join("README.md");
    let secret = format!(
        "-----BEGIN PRIVATE KEY-----\n{}\n-----END PRIVATE KEY-----\n",
        "A".repeat(64)
    );
    std::fs::write(&path, &secret).expect("a payload");
    let mut lock: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&lock_path).expect("a lock"))
            .expect("a readable lock");
    let digest = kr_plugin_sdk::digest::PayloadDigest::of(secret.as_bytes()).to_string();
    let package = lock["packages"]
        .as_array_mut()
        .expect("packages")
        .iter_mut()
        .find(|package| package["plugin_id"] == "kalareach/example-declarative")
        .expect("the example package");
    let old_total: u64 = package["total_size_bytes"]
        .as_str()
        .expect("a total")
        .parse()
        .expect("a number");
    let readme = package["payloads"]
        .as_array_mut()
        .expect("payloads")
        .iter_mut()
        .find(|payload| payload["path"] == "README.md")
        .expect("the README");
    let old_size: u64 = readme["size_bytes"]
        .as_str()
        .expect("a size")
        .parse()
        .expect("a number");
    readme["digest"] = serde_json::json!(digest);
    readme["size_bytes"] = serde_json::json!(secret.len().to_string());
    package["total_size_bytes"] =
        serde_json::json!((old_total - old_size + secret.len() as u64).to_string());
    std::fs::write(&lock_path, lock.to_string()).expect("a lock");
    let outcome = verify(&bundle_root, &lock_path, &[]);
    assert!(
        !outcome.status.success()
            && String::from_utf8_lossy(&outcome.stderr).contains("holds a PEM private key"),
        "{}",
        String::from_utf8_lossy(&outcome.stderr)
    );
}

/// KR-REQ-11.08: one generation number names one index. A synchronisation that would write a lock
/// for the number the lock on disk holds, over an index whose digest is not the one that lock
/// records, stops before it writes anything: the lock and the published bundle are as they were.
/// The same index under that number, and another index under the next number, are the controls:
/// each gets past the check and stops later, at the plugin repository's missing pipeline, which
/// the repository made for this case does not carry.
#[cfg(unix)]
#[test]
fn the_script_refuses_another_index_under_the_generation_the_lock_holds() {
    use std::process::Command;

    require_programs(&["bash", "python3", "git", "tar"]);

    let repository = repository();
    let committed_lock = std::fs::read(repository.join(LOCK_FILE)).expect("the committed lock");
    let committed_index = std::fs::read(repository.join("bundled-plugins/targets/index.json"))
        .expect("the committed index");
    let held = kr_plugin_sdk::digest::PayloadDigest::of(&committed_index).to_string();
    let lock_value: serde_json::Value =
        serde_json::from_slice(&committed_lock).expect("a readable lock");
    let recorded = lock_value["metadata"]
        .as_array()
        .expect("metadata")
        .iter()
        .find(|entry| entry["path"] == "targets/index.json")
        .expect("the lock names the index")["digest"]
        .as_str()
        .expect("a digest")
        .to_owned();
    assert_eq!(
        recorded, held,
        "the committed lock records the committed index"
    );
    let number = lock_value["source"]["generation"]
        .as_str()
        .expect("a generation")
        .to_owned();

    // A copy of the script beside no other file of the repository, a lock to hold, and a plugin
    // repository of one commit whose development generation holds `index`.
    let run = |index: &[u8], lock_bytes: &[u8]| {
        let directory = tempfile::tempdir().expect("a directory");
        let alone = directory.path().join("checkout");
        std::fs::create_dir_all(alone.join("scripts")).expect("a directory");
        let script = alone.join("scripts/sync-bundled-plugins.sh");
        std::fs::copy(repository.join("scripts/sync-bundled-plugins.sh"), &script)
            .expect("the script copies");
        let lock = directory.path().join("bundled-plugins.lock");
        std::fs::write(&lock, lock_bytes).expect("the lock copies");
        let bundle = directory.path().join("bundled-plugins");

        let plugins = directory.path().join("plugins");
        std::fs::create_dir_all(plugins.join("snapshots/development/targets"))
            .expect("a directory");
        std::fs::write(
            plugins.join("snapshots/development/targets/index.json"),
            index,
        )
        .expect("the index writes");
        let git = |arguments: &[&str]| {
            let output = Command::new("git")
                .arg("-C")
                .arg(&plugins)
                .args(["-c", "user.name=test", "-c", "user.email=test@example.test"])
                .args(arguments)
                .output()
                .expect("git runs");
            assert!(
                output.status.success(),
                "git {arguments:?}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8_lossy(&output.stdout).trim().to_owned()
        };
        git(&["init", "--quiet"]);
        git(&["add", "-A"]);
        git(&["commit", "--quiet", "--message", "a generation"]);
        let commit = git(&["rev-parse", "HEAD"]);

        let output = Command::new("bash")
            .arg(&script)
            .arg("--plugins")
            .arg(&plugins)
            .args(["--commit", &commit])
            .arg("--bundle-root")
            .arg(&bundle)
            .arg("--lock")
            .arg(&lock)
            .current_dir(&alone)
            .output()
            .expect("the script runs");
        assert_eq!(
            std::fs::read(&lock).expect("the lock is there"),
            lock_bytes,
            "the lock is as it was"
        );
        assert!(!bundle.exists(), "no bundle was published");
        (
            output.status.success(),
            String::from_utf8_lossy(&output.stdout).into_owned(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
            commit,
        )
    };
    // The line the script writes once the check has passed, and what it says when it refuses.
    let passed = |stdout: &str, commit: &str| {
        stdout.contains(&format!("verifying snapshots/development at {commit}"))
    };

    // Other bytes under the number the lock holds.
    let mut other = committed_index.clone();
    other.extend_from_slice(b"\n");
    let changed = kr_plugin_sdk::digest::PayloadDigest::of(&other).to_string();
    let (success, stdout, stderr, commit) = run(&other, &committed_lock);
    assert!(!success, "{stderr}");
    assert!(!passed(&stdout, &commit), "{stdout}");
    assert!(
        stderr.contains("already locked")
            && stderr.contains(&format!("generation {number} "))
            && stderr.contains(&held)
            && stderr.contains(&changed),
        "{stderr}"
    );

    // The same index: the check passes, and the script stops where the repository has no pipeline.
    let (success, stdout, stderr, commit) = run(&committed_index, &committed_lock);
    assert!(!success && passed(&stdout, &commit), "{stdout}{stderr}");
    assert!(
        !stderr.contains(&changed) && !stderr.contains("already locked"),
        "{stderr}"
    );

    // Other bytes under the next number.
    let mut next: serde_json::Value = serde_json::from_slice(&committed_index).expect("an index");
    next["generation"] =
        serde_json::json!((number.parse::<u64>().expect("a number") + 1).to_string());
    let (success, stdout, stderr, commit) = run(
        &serde_json::to_vec(&next).expect("an index"),
        &committed_lock,
    );
    assert!(!success && passed(&stdout, &commit), "{stdout}{stderr}");
    assert!(!stderr.contains("already locked"), "{stderr}");

    // A lock that names no generation cannot be compared with, and is refused rather than read as
    // a number of its own.
    let mut nameless = lock_value.clone();
    nameless["source"]
        .as_object_mut()
        .expect("a source")
        .remove("generation");
    let (success, stdout, stderr, commit) = run(
        &committed_index,
        serde_json::to_string_pretty(&nameless)
            .expect("a lock")
            .as_bytes(),
    );
    assert!(!success && !passed(&stdout, &commit), "{stdout}{stderr}");
    assert!(stderr.contains("names no generation"), "{stderr}");
}

/// The cleanup the script runs when it is interrupted, taken from the script's own text: from the
/// function that names the lock's owner, through the traps, to the line that takes the lock.
#[cfg(unix)]
fn cleanup_block() -> String {
    let text = std::fs::read_to_string(repository().join("scripts/sync-bundled-plugins.sh"))
        .expect("the script reads");
    let start = text
        .find("owner_of_publish_lock() {")
        .expect("the script names the lock's owner");
    let end = text
        .find("mkdir \"$publish_lock\"")
        .expect("the script takes the lock after its traps");
    assert!(start < end && text[start..end].contains("trap "));
    text[start..end].to_owned()
}

/// What the cleanup leaves on disk when a signal ends a run, in each state it can be in: the bundle
/// published and the lock not, the lock installed too, and nothing published. A signal runs the
/// cleanup once: the pending lock is the only copy of the lock that describes the new bundle, so a
/// second pass that took the run for an unpublished one would delete it; and a second signal while
/// the cleanup runs does not abandon it.
#[cfg(unix)]
#[test]
fn an_interrupted_sync_keeps_what_it_published_and_puts_back_what_it_did_not() {
    use std::process::Command;

    require_programs(&["bash", "python3"]);
    let block = cleanup_block();
    // The harness is started with SIGINT at its default, whatever it was when this process started:
    // a background job of a shell without job control (a job started over ssh, as the build box
    // does) ignores it, and bash can neither trap nor reset a signal that was ignored at entry.
    let run = |state: &str, signals: &[&str]| {
        let directory = tempfile::tempdir().expect("a directory");
        let root = directory.path();
        // The first signal ends the run; any other arrives while its cleanup is running, which a
        // slow `rm` makes long enough to hit.
        let kills = match signals {
            [first] => format!("kill -{first} $$\n"),
            [first, later] => format!(
                "rm() {{ sleep 1; command rm \"$@\"; }}\n( sleep 0.4; kill -{later} $$ ) &\n\
                 kill -{first} $$\n"
            ),
            _ => unreachable!("one signal, or one and a later one"),
        };
        let harness = format!(
            r#"set -euo pipefail
root="$1"
work="$root/work"; mkdir -p "$work"
bundle_root="$root/bundled-plugins"
lock_file="$root/bundled-plugins.lock"
publish_lock="$root/.sync.lock"; held_lock=false
stage_root="$root/stage"; staged_bundle="$stage_root/bundle"
pending_lock="$root/.bundled-plugins.lock.pending"
retiring="$root/.bundled-plugins.retiring"
rename_path() {{ python3 -c 'import os, sys; os.rename(sys.argv[1], sys.argv[2])' "$1" "$2"; }}
{block}
mkdir -p "$stage_root" "$publish_lock"
echo "$$ now" > "$publish_lock/owner"; held_lock=true
case "$2" in
  bundle-published)
    echo previous > "$lock_file"
    mkdir -p "$retiring" "$bundle_root"; echo previous > "$retiring/file"; echo new > "$bundle_root/file"
    echo new > "$pending_lock" ;;
  lock-installed)
    echo new > "$lock_file"
    mkdir -p "$retiring" "$bundle_root"; echo previous > "$retiring/file"; echo new > "$bundle_root/file" ;;
  *)
    echo previous > "$lock_file"
    mkdir -p "$staged_bundle" "$retiring"; echo previous > "$retiring/file"; echo new > "$pending_lock" ;;
esac
{kills}sleep 5
"#
        );
        let output = Command::new("python3")
            .args([
                "-c",
                "import os, signal, sys; signal.signal(signal.SIGINT, signal.SIG_DFL); \
                 os.execvp(sys.argv[1], sys.argv[1:])",
                "bash",
                "-c",
                &harness,
                "harness",
            ])
            .arg(root)
            .arg(state)
            .output()
            .expect("bash runs");
        (
            directory,
            String::from_utf8_lossy(&output.stderr).into_owned(),
            output.status.code(),
        )
    };
    let read = |root: &Path, name: &str| std::fs::read_to_string(root.join(name)).ok();

    for (signal, code) in [("TERM", 143), ("INT", 130)] {
        let (directory, stderr, status) = run("bundle-published", &[signal]);
        let root = directory.path();
        assert_eq!(status, Some(code), "{signal}: {stderr}");
        assert!(
            root.join(".bundled-plugins.lock.pending").is_file(),
            "{signal}: the pending lock is the only copy of the lock for the new bundle: {stderr}"
        );
        assert_eq!(read(root, "bundled-plugins/file").as_deref(), Some("new\n"));
        assert!(
            root.join(".bundled-plugins.retiring/file").is_file(),
            "{signal}: the previous bundle is kept: {stderr}"
        );
        assert!(!root.join("stage").exists(), "{signal}: {stderr}");
        assert!(
            !root.join(".sync.lock").exists(),
            "{signal}: the publication lock is released"
        );
        assert!(stderr.contains("the new lock is at"), "{signal}: {stderr}");

        let (directory, stderr, status) = run("lock-installed", &[signal]);
        let root = directory.path();
        assert_eq!(status, Some(code), "{signal}: {stderr}");
        assert_eq!(
            read(root, "bundled-plugins/file").as_deref(),
            Some("new\n"),
            "{signal}: the published bundle stays: {stderr}"
        );
        assert_eq!(read(root, "bundled-plugins.lock").as_deref(), Some("new\n"));
        assert!(
            !root.join(".bundled-plugins.retiring").exists(),
            "{signal}: once the lock is installed the previous bundle is nothing: {stderr}"
        );
        assert!(
            !root.join(".sync.lock").exists(),
            "{signal}: the publication lock is released"
        );

        let (directory, stderr, status) = run("nothing-published", &[signal]);
        let root = directory.path();
        assert_eq!(status, Some(code), "{signal}: {stderr}");
        assert_eq!(
            read(root, "bundled-plugins/file").as_deref(),
            Some("previous\n"),
            "{signal}: the previous bundle is put back: {stderr}"
        );
        assert!(
            !root.join(".bundled-plugins.lock.pending").exists(),
            "{signal}: an unpublished run drops its pending lock: {stderr}"
        );
        assert!(!root.join("stage").exists(), "{signal}: {stderr}");
        assert!(
            !root.join(".sync.lock").exists(),
            "{signal}: the publication lock is released"
        );
    }

    // A second signal straight after the first does not abandon the cleanup.
    let (directory, stderr, status) = run("nothing-published", &["TERM", "INT"]);
    let root = directory.path();
    assert_eq!(status, Some(143), "{stderr}");
    assert_eq!(
        read(root, "bundled-plugins/file").as_deref(),
        Some("previous\n"),
        "{stderr}"
    );
    assert!(!root.join(".bundled-plugins.retiring").exists(), "{stderr}");
}

// ---------------------------------------------------------------------------------------------
// The tester flavour of the script
// ---------------------------------------------------------------------------------------------

/// The identifiers of the two agents, which a tester bundle carries and no others.
#[cfg(unix)]
const TESTER_IDS: [&str; 2] = ["kalareach/claude-code", "kalareach/codex"];

/// The identifier a fixture gives its root key: none of the development set's and none of the
/// production set's, and the identifier of a key that signs nothing.
#[cfg(unix)]
fn fixture_key() -> String {
    "ab".repeat(32)
}

/// The script cases fail where a program that they need cannot be started: a case that returned
/// there would be counted as passed with nothing run.
#[cfg(unix)]
fn require_programs(programs: &[&str]) {
    for program in programs {
        assert!(
            std::process::Command::new(program)
                .arg("--version")
                .output()
                .is_ok(),
            "the script cases need {program}, and it cannot be started on this machine"
        );
    }
}

/// The programs that every script case needs: `bash` runs the script and `python3` is read by it.
#[cfg(unix)]
fn require_script_programs() {
    require_programs(&["bash", "python3"]);
}

/// A bundle for the script's tester flavour, in a directory of its own, with the paths of the four
/// files it reads and writes, and the script that is run over it.
#[cfg(unix)]
struct TesterBundle {
    directory: tempfile::TempDir,
    bundle_root: PathBuf,
    lock: PathBuf,
    trust_out: PathBuf,
    files_out: PathBuf,
    script: PathBuf,
}

#[cfg(unix)]
impl TesterBundle {
    /// Runs the script in the tester flavour over this bundle, with `extra` arguments before the
    /// four paths.
    fn run(&self, extra: &[&str]) -> std::process::Output {
        std::process::Command::new("bash")
            .arg(&self.script)
            .args(["--flavour", "tester"])
            .args(extra)
            .arg("--bundle-root")
            .arg(&self.bundle_root)
            .arg("--lock")
            .arg(&self.lock)
            .arg("--trust-out")
            .arg(&self.trust_out)
            .arg("--files-out")
            .arg(&self.files_out)
            .current_dir(repository())
            .output()
            .expect("the script runs")
    }

    /// A list of the tester roots with this text, and its path as text.
    fn list(&self, name: &str, text: &str) -> String {
        let path = self.directory.path().join(name);
        std::fs::write(&path, text).expect("a list");
        path.to_str().expect("a path of text").to_owned()
    }

    /// The lock as the script reads it.
    fn lock_value(&self) -> serde_json::Value {
        serde_json::from_slice(&std::fs::read(&self.lock).expect("a lock"))
            .expect("a readable lock")
    }

    fn write_lock(&self, lock: &serde_json::Value) {
        std::fs::write(&self.lock, lock.to_string()).expect("a lock");
    }

    /// Puts `bytes` in the bundle at `path` and the lock's account of that file, its digest and its
    /// length, beside them, so that the lock stays consistent with the bundle.
    fn replace(&self, path: &str, bytes: &[u8]) {
        let mut lock = self.lock_value();
        let digest = kr_plugin_sdk::digest::PayloadDigest::of(bytes).to_string();
        for entry in lock["metadata"].as_array_mut().expect("metadata") {
            if entry["path"] == path {
                entry["digest"] = serde_json::json!(digest);
                entry["size_bytes"] = serde_json::json!(bytes.len().to_string());
            }
        }
        std::fs::write(self.bundle_root.join(path), bytes).expect("a file");
        self.write_lock(&lock);
    }

    /// Changes the root role of the root the bundle ships, in both files that hold that root, and
    /// the lock's account of them (the digest and the key identifiers), so that the one thing that
    /// differs from a valid bundle is what `change` does to the role.
    fn change_root(&self, change: impl FnOnce(&mut serde_json::Value)) {
        self.change_roles(|roles| change(&mut roles["root"]));
    }

    /// Changes the `roles` member of the root the bundle ships, in both files that hold that root,
    /// and the lock's account of them (the digest and the key identifiers), so that the one thing
    /// that differs from a valid bundle is what `change` does to the member.
    fn change_roles(&self, change: impl FnOnce(&mut serde_json::Value)) {
        self.change_signed(|signed| change(&mut signed["roles"]));
    }

    /// Changes the `signed` member of the root the bundle ships, in both files that hold that root,
    /// and the lock's account of them (the digest and the key identifiers), so that the one thing
    /// that differs from a valid bundle is what `change` does to the member.
    fn change_signed(&self, change: impl FnOnce(&mut serde_json::Value)) {
        let mut root: serde_json::Value = serde_json::from_slice(
            &std::fs::read(self.bundle_root.join("metadata/1.root.json")).expect("a root"),
        )
        .expect("a root document");
        change(&mut root["signed"]);
        let bytes = serde_json::to_vec(&root).expect("a root");
        for path in ["metadata/1.root.json", "metadata/root.json"] {
            self.replace(path, &bytes);
        }
        let mut lock = self.lock_value();
        lock["trust_root"]["digest"] =
            serde_json::json!(kr_plugin_sdk::digest::PayloadDigest::of(&bytes).to_string());
        // A `signed` or `roles` member or a role that is no object, and a role whose `keyids` is
        // absent or no list, has none for the lock to copy: the lock names none, and what a case
        // reads is the script's own finding about the member.
        lock["trust_root"]["key_ids"] = match &root["signed"]["roles"]["root"]["keyids"] {
            keys @ serde_json::Value::Array(_) => keys.clone(),
            _ => serde_json::json!([]),
        };
        self.write_lock(&lock);
    }

    /// Changes the entries of the index, and the lock's account of it (the digest and the length),
    /// so that the one thing that differs from a valid bundle is what `change` does to them.
    fn change_index(&self, change: impl FnOnce(&mut Vec<serde_json::Value>)) {
        let mut index: serde_json::Value = serde_json::from_slice(
            &std::fs::read(self.bundle_root.join("targets/index.json")).expect("an index"),
        )
        .expect("a readable index");
        change(index["entries"].as_array_mut().expect("entries"));
        self.replace(
            "targets/index.json",
            &serde_json::to_vec(&index).expect("an index"),
        );
    }

    /// The two generated files as they stand, the trust file and then the table of files; a file
    /// that is not there is `None`.
    fn generated(&self) -> [Option<Vec<u8>>; 2] {
        [&self.trust_out, &self.files_out].map(|path| std::fs::read(path).ok())
    }

    /// The names in the directory that holds the bundle, the lock and the generated files.
    fn names(&self) -> std::collections::BTreeSet<String> {
        std::fs::read_dir(self.directory.path())
            .expect("a directory")
            .map(|entry| {
                entry
                    .expect("an entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect()
    }

    /// What the script says, line by line, where a check of this bundle refuses it for exactly
    /// these findings, in this order: each finding, then the count that closes them.
    fn findings(&self, findings: &[&str]) -> Vec<String> {
        let mut said: Vec<String> = findings
            .iter()
            .map(|finding| (*finding).to_owned())
            .collect();
        said.push(format!(
            "{} finding(s) against {}",
            findings.len(),
            self.lock.display()
        ));
        said
    }
}

/// Puts `bytes` among the files at `path`, and the lock's account of that file, its digest and its
/// length, beside them.
#[cfg(unix)]
fn replace_file(
    lock: &mut serde_json::Value,
    files: &mut BTreeMap<String, Vec<u8>>,
    path: &str,
    bytes: Vec<u8>,
) {
    let digest = kr_plugin_sdk::digest::PayloadDigest::of(&bytes).to_string();
    for entry in lock["metadata"].as_array_mut().expect("metadata") {
        if entry["path"] == path {
            entry["digest"] = serde_json::json!(digest);
            entry["size_bytes"] = serde_json::json!(bytes.len().to_string());
        }
    }
    files.insert(path.to_owned(), bytes);
}

/// A bundle as the tester flavour reads it, made of the committed one: the lock and the files cut
/// to the two agents' packages, the index cut to their entries, and the root naming the fixture's
/// key in place of the development key. The lock stays consistent with the files, so that the
/// script can refuse only what a case changes.
#[cfg(unix)]
fn tester_bundle() -> TesterBundle {
    let directory = tempfile::tempdir().expect("a directory");
    let bundle_root = directory.path().join("bundled-plugins-tester");
    let lock_path = directory.path().join("bundled-plugins-tester.lock");
    let trust_out = directory.path().join("seed_trust_tester.rs");
    let files_out = directory.path().join("bundled_files_tester.rs");
    let mut lock: serde_json::Value = serde_json::from_str(&lock_text()).expect("a readable lock");
    let mut files = committed_files();

    let packages = lock["packages"].as_array_mut().expect("packages");
    packages.retain(|package| TESTER_IDS.iter().any(|id| package["plugin_id"] == *id));
    let kept: Vec<String> = packages
        .iter()
        .map(|package| {
            package["directory"]
                .as_str()
                .expect("a directory")
                .to_owned()
        })
        .collect();
    assert_eq!(
        kept.len(),
        TESTER_IDS.len(),
        "the committed lock names both agents"
    );
    files.retain(|path, _| {
        path.starts_with("metadata/")
            || path == "targets/index.json"
            || kept
                .iter()
                .any(|package| path.starts_with(&format!("{package}/")))
    });

    let mut index: serde_json::Value =
        serde_json::from_slice(&files["targets/index.json"]).expect("an index");
    let entries = index["entries"].as_array_mut().expect("entries");
    entries.retain(|entry| TESTER_IDS.iter().any(|id| entry["plugin_id"] == *id));
    let index_bytes = serde_json::to_vec(&index).expect("an index");
    replace_file(&mut lock, &mut files, "targets/index.json", index_bytes);

    let key = fixture_key();
    let mut root: serde_json::Value =
        serde_json::from_slice(&files["metadata/1.root.json"]).expect("a root document");
    root["signed"]["roles"]["root"]["keyids"] = serde_json::json!([key]);
    let changed = serde_json::to_vec(&root).expect("a root");
    let digest = kr_plugin_sdk::digest::PayloadDigest::of(&changed).to_string();
    for path in ["metadata/1.root.json", "metadata/root.json"] {
        replace_file(&mut lock, &mut files, path, changed.clone());
    }
    lock["trust_root"]["digest"] = serde_json::json!(digest);
    lock["trust_root"]["key_ids"] = serde_json::json!([key]);
    lock["source"]["generation_path"] = serde_json::json!("snapshots/tester");

    for (path, bytes) in &files {
        let target = bundle_root.join(path);
        std::fs::create_dir_all(target.parent().expect("a parent")).expect("a directory");
        std::fs::write(&target, bytes).expect("a file");
    }
    std::fs::write(&lock_path, lock.to_string()).expect("a lock");
    TesterBundle {
        directory,
        bundle_root,
        lock: lock_path,
        trust_out,
        files_out,
        script: repository().join("scripts/sync-bundled-plugins.sh"),
    }
}

/// What the script said, as text.
#[cfg(unix)]
fn said(outcome: &std::process::Output) -> String {
    String::from_utf8_lossy(&outcome.stderr).into_owned()
}

/// Each line of what the script said, without the name it says it under. A line that does not
/// carry the name is kept as it is, so that a case that compares the lines shows it.
#[cfg(unix)]
fn said_lines(outcome: &std::process::Output) -> Vec<String> {
    said(outcome)
        .lines()
        .map(|line| {
            line.strip_prefix("sync-bundled-plugins: ")
                .unwrap_or(line)
                .to_owned()
        })
        .collect()
}

/// The identifier of the development key, which the committed root names and a tester root never
/// may.
#[cfg(unix)]
fn development_key() -> String {
    let lock: serde_json::Value = serde_json::from_str(&lock_text()).expect("a readable lock");
    lock["trust_root"]["key_ids"][0]
        .as_str()
        .expect("the committed root's key")
        .to_owned()
}

/// A valid tester bundle with the two generated files that the script made from it: the fixture
/// was generated and then verified, and both runs succeeded, so that a case that makes one change
/// to it refuses for that change alone.
#[cfg(unix)]
fn prepared_tester_bundle() -> TesterBundle {
    let bundle = tester_bundle();
    let generated = bundle.run(&["--generate"]);
    assert!(
        generated.status.success(),
        "the valid fixture generates: {}",
        said(&generated)
    );
    let verified = bundle.run(&["--verify"]);
    assert!(
        verified.status.success(),
        "the valid fixture verifies: {}",
        said(&verified)
    );
    bundle
}

/// The default flavour is the flavour the script had: asked to generate the two files from the
/// committed bundle, with no flavour and with `--flavour development`, it writes exactly the
/// committed `seed_trust.rs` and `bundled_files.rs`.
#[cfg(unix)]
#[test]
fn the_default_flavour_generates_the_committed_files_byte_for_byte() {
    require_script_programs();
    let repository = repository();
    for extra in [&[][..], &["--flavour", "development"][..]] {
        let directory = tempfile::tempdir().expect("a directory");
        let trust = directory.path().join("seed_trust.rs");
        let files = directory.path().join("bundled_files.rs");
        let outcome = std::process::Command::new("bash")
            .arg(repository.join("scripts/sync-bundled-plugins.sh"))
            .arg("--generate")
            .args(extra)
            .arg("--bundle-root")
            .arg(repository.join("bundled-plugins"))
            .arg("--lock")
            .arg(repository.join(LOCK_FILE))
            .arg("--trust-out")
            .arg(&trust)
            .arg("--files-out")
            .arg(&files)
            .current_dir(&repository)
            .output()
            .expect("the script runs");
        assert!(outcome.status.success(), "{extra:?}: {}", said(&outcome));
        for (made, committed) in [
            (&trust, "crates/kr-plugin-catalogue/src/seed_trust.rs"),
            (&files, "crates/kr-plugin-catalogue/src/bundled_files.rs"),
        ] {
            assert_eq!(
                std::fs::read(made).expect("a generated file"),
                std::fs::read(repository.join(committed)).expect("a committed file"),
                "{extra:?}: {committed} is what the script generates"
            );
        }
    }
}

/// The tester flavour writes the root role's key identifiers and the threshold of the highest root
/// as the tester set, and the table of the files under the tester bundle's own names; and it
/// verifies a bundle of the two agents' packages whose root is not the development key, with no
/// list of the tester roots and with a list that holds the root key.
#[cfg(unix)]
#[test]
fn the_tester_flavour_generates_its_files_and_verifies_a_tester_bundle() {
    require_script_programs();
    let key = fixture_key();
    let bundle = tester_bundle();

    let generated = bundle.run(&["--generate"]);
    assert!(generated.status.success(), "{}", said(&generated));
    let root: serde_json::Value = serde_json::from_slice(
        &std::fs::read(bundle.bundle_root.join("metadata/root.json")).expect("a root"),
    )
    .expect("a root document");
    let threshold = root["signed"]["roles"]["root"]["threshold"]
        .as_u64()
        .expect("a threshold");
    let trust = std::fs::read_to_string(&bundle.trust_out).expect("the trust file");
    assert!(
        trust.contains(&format!(
            "pub const TESTER_ROOT_KEYS: &[&str] = &[\n    \"{key}\",\n];"
        )),
        "the root role's key is the tester set: {trust}"
    );
    assert!(
        trust.contains(&format!(
            "pub const TESTER_ROOT_THRESHOLD: u64 = {threshold};"
        )),
        "the root's own threshold is the tester set's: {trust}"
    );
    let files = std::fs::read_to_string(&bundle.files_out).expect("the table of files");
    assert!(
        files.contains("/../../bundled-plugins-tester.lock\"")
            && files.contains("/../../bundled-plugins-tester/metadata/root.json\""),
        "the table names the tester bundle and its lock"
    );
    assert!(
        !files.contains("/../../bundled-plugins/"),
        "the table names nothing of the development bundle"
    );

    let verified = bundle.run(&["--verify"]);
    assert!(verified.status.success(), "{}", said(&verified));
    let list = bundle.list(
        "tester-roots.txt",
        &format!("# the tester roots\n\n{key}\n"),
    );
    let listed = bundle.run(&["--verify", "--tester-roots", &list]);
    assert!(listed.status.success(), "{}", said(&listed));
}

/// A generation that the script refuses replaces no file. A tester bundle whose root is the
/// development key is refused as the tester root, and the two generated files stay as they were,
/// byte for byte, where they were there and where they were not.
#[cfg(unix)]
#[test]
fn a_refused_generation_replaces_no_file() {
    require_script_programs();
    let finding = "metadata/1.root.json names a key of the development set, which a tester bundle never trusts";

    // The two files were there: a valid bundle, generated, and then rooted in the development key.
    let bundle = prepared_tester_bundle();
    let (before, names) = (bundle.generated(), bundle.names());
    assert!(
        before.iter().all(Option::is_some),
        "the valid fixture holds both generated files"
    );
    bundle.change_root(|role| role["keyids"] = serde_json::json!([development_key()]));
    let refused = bundle.run(&["--generate"]);
    assert!(
        !refused.status.success(),
        "a generation of that bundle is refused: {}",
        said(&refused)
    );
    assert_eq!(
        said_lines(&refused),
        bundle.findings(&[finding]),
        "it is refused for that and for nothing else"
    );
    assert_eq!(
        bundle.generated(),
        before,
        "both generated files are as they were"
    );
    assert_eq!(bundle.names(), names, "nothing was written beside them");

    // The two files were not there.
    let bare = tester_bundle();
    bare.change_root(|role| role["keyids"] = serde_json::json!([development_key()]));
    let names = bare.names();
    let refused = bare.run(&["--generate"]);
    assert!(
        !refused.status.success(),
        "a generation of that bundle is refused: {}",
        said(&refused)
    );
    assert_eq!(
        said_lines(&refused),
        bare.findings(&[finding]),
        "it is refused for that and for nothing else"
    );
    assert_eq!(
        bare.generated(),
        [None, None],
        "neither generated file was made"
    );
    assert_eq!(bare.names(), names, "nothing was written at all");
}

/// A threshold that is a string is refused, though it reads as 1: the number is written into
/// source as an integer, and the string is not one. The verification and the generation both
/// refuse it for that finding alone, and the generation leaves both generated files as they were.
#[cfg(unix)]
#[test]
fn a_tester_root_whose_threshold_is_a_string_is_refused() {
    require_script_programs();
    let finding = "metadata/1.root.json has a roles.root.threshold that is not the integer 1";
    let bundle = prepared_tester_bundle();
    let before = bundle.generated();
    bundle.change_root(|role| role["threshold"] = serde_json::json!("1"));

    let verified = bundle.run(&["--verify"]);
    assert!(!verified.status.success(), "{}", said(&verified));
    assert_eq!(
        said_lines(&verified),
        bundle.findings(&[finding]),
        "the verification refuses it for that and for nothing else"
    );
    let generated = bundle.run(&["--generate"]);
    assert!(!generated.status.success(), "{}", said(&generated));
    assert_eq!(
        said_lines(&generated),
        bundle.findings(&[finding]),
        "the generation refuses it for that and for nothing else"
    );
    assert_eq!(
        bundle.generated(),
        before,
        "a refused generation leaves both generated files as they were"
    );
}

/// A key identifier in capitals is refused, though it has 64 hexadecimal digits: the identifier a
/// host compares is lowercase. The verification and the generation both refuse it for that
/// finding alone, and the generation leaves both generated files as they were.
#[cfg(unix)]
#[test]
fn a_tester_root_whose_key_identifier_is_in_capitals_is_refused() {
    require_script_programs();
    let finding = "metadata/1.root.json has a key identifier in roles.root.keyids that is not 64 lowercase hexadecimal digits";
    let bundle = prepared_tester_bundle();
    let before = bundle.generated();
    bundle.change_root(|role| role["keyids"] = serde_json::json!([fixture_key().to_uppercase()]));

    let verified = bundle.run(&["--verify"]);
    assert!(!verified.status.success(), "{}", said(&verified));
    assert_eq!(
        said_lines(&verified),
        bundle.findings(&[finding]),
        "the verification refuses it for that and for nothing else"
    );
    let generated = bundle.run(&["--generate"]);
    assert!(!generated.status.success(), "{}", said(&generated));
    assert_eq!(
        said_lines(&generated),
        bundle.findings(&[finding]),
        "the generation refuses it for that and for nothing else"
    );
    assert_eq!(
        bundle.generated(),
        before,
        "a refused generation leaves both generated files as they were"
    );
}

/// A key identifier that holds a quote is refused, though its length is 64: it would end the
/// literal that it is written in. The verification and the generation both refuse it for that
/// finding alone, and the generation leaves both generated files as they were.
#[cfg(unix)]
#[test]
fn a_tester_root_whose_key_identifier_holds_a_quote_is_refused() {
    require_script_programs();
    let finding = "metadata/1.root.json has a key identifier in roles.root.keyids that is not 64 lowercase hexadecimal digits";
    let quoted = format!("{}\"", "a".repeat(63));
    assert_eq!(quoted.len(), 64, "the identifier has the length of one");
    let bundle = prepared_tester_bundle();
    let before = bundle.generated();
    bundle.change_root(|role| role["keyids"] = serde_json::json!([quoted]));

    let verified = bundle.run(&["--verify"]);
    assert!(!verified.status.success(), "{}", said(&verified));
    assert_eq!(
        said_lines(&verified),
        bundle.findings(&[finding]),
        "the verification refuses it for that and for nothing else"
    );
    let generated = bundle.run(&["--generate"]);
    assert!(!generated.status.success(), "{}", said(&generated));
    assert_eq!(
        said_lines(&generated),
        bundle.findings(&[finding]),
        "the generation refuses it for that and for nothing else"
    );
    assert_eq!(
        bundle.generated(),
        before,
        "a refused generation leaves both generated files as they were"
    );
}

/// A root whose root role holds two keys is refused, each of them a good identifier: a tester root
/// has one root key and a threshold of 1. The verification and the generation both refuse it for
/// that finding alone, and the generation leaves both generated files as they were.
#[cfg(unix)]
#[test]
fn a_tester_root_with_two_root_keys_is_refused() {
    require_script_programs();
    let finding =
        "metadata/1.root.json names 2 keys in roles.root.keyids, and a tester root names one";
    let bundle = prepared_tester_bundle();
    let before = bundle.generated();
    bundle.change_root(|role| role["keyids"] = serde_json::json!([fixture_key(), "cd".repeat(32)]));

    let verified = bundle.run(&["--verify"]);
    assert!(!verified.status.success(), "{}", said(&verified));
    assert_eq!(
        said_lines(&verified),
        bundle.findings(&[finding]),
        "the verification refuses it for that and for nothing else"
    );
    let generated = bundle.run(&["--generate"]);
    assert!(!generated.status.success(), "{}", said(&generated));
    assert_eq!(
        said_lines(&generated),
        bundle.findings(&[finding]),
        "the generation refuses it for that and for nothing else"
    );
    assert_eq!(
        bundle.generated(),
        before,
        "a refused generation leaves both generated files as they were"
    );
}

/// A root whose root role holds no key is refused. The verification and the generation both
/// refuse it for that finding alone, and the generation leaves both generated files as they were.
#[cfg(unix)]
#[test]
fn a_tester_root_with_no_root_key_is_refused() {
    require_script_programs();
    let finding =
        "metadata/1.root.json names no key in roles.root.keyids, and a tester root names one";
    let bundle = prepared_tester_bundle();
    let before = bundle.generated();
    bundle.change_root(|role| role["keyids"] = serde_json::json!([]));

    let verified = bundle.run(&["--verify"]);
    assert!(!verified.status.success(), "{}", said(&verified));
    assert_eq!(
        said_lines(&verified),
        bundle.findings(&[finding]),
        "the verification refuses it for that and for nothing else"
    );
    let generated = bundle.run(&["--generate"]);
    assert!(!generated.status.success(), "{}", said(&generated));
    assert_eq!(
        said_lines(&generated),
        bundle.findings(&[finding]),
        "the generation refuses it for that and for nothing else"
    );
    assert_eq!(
        bundle.generated(),
        before,
        "a refused generation leaves both generated files as they were"
    );
}

/// A root whose root role has no `keyids` member is refused with the finding of that member, and the
/// script ends with its findings and not with a traceback. The verification and the generation both
/// refuse it for that finding alone, and the generation leaves both generated files as they were.
#[cfg(unix)]
#[test]
fn a_tester_root_whose_root_role_has_no_key_member_is_refused() {
    require_script_programs();
    let finding =
        "metadata/1.root.json names no key in roles.root.keyids, and a tester root names one";
    let bundle = prepared_tester_bundle();
    let before = bundle.generated();
    bundle.change_root(|role| {
        role.as_object_mut()
            .expect("a root role is an object")
            .remove("keyids");
    });

    let verified = bundle.run(&["--verify"]);
    assert!(!verified.status.success(), "{}", said(&verified));
    assert_eq!(
        said_lines(&verified),
        bundle.findings(&[finding]),
        "the verification refuses it for that and for nothing else"
    );
    let generated = bundle.run(&["--generate"]);
    assert!(!generated.status.success(), "{}", said(&generated));
    assert_eq!(
        said_lines(&generated),
        bundle.findings(&[finding]),
        "the generation refuses it for that and for nothing else"
    );
    assert_eq!(
        bundle.generated(),
        before,
        "a refused generation leaves both generated files as they were"
    );
}

/// A root whose root role has a `keyids` member that is null is refused with the finding of that
/// member, and the script ends with its findings and not with a traceback. The verification and the
/// generation both refuse it for that finding alone, and the generation leaves both generated files
/// as they were.
#[cfg(unix)]
#[test]
fn a_tester_root_whose_root_role_has_a_null_key_member_is_refused() {
    require_script_programs();
    let finding =
        "metadata/1.root.json names no key in roles.root.keyids, and a tester root names one";
    let bundle = prepared_tester_bundle();
    let before = bundle.generated();
    bundle.change_root(|role| role["keyids"] = serde_json::Value::Null);

    let verified = bundle.run(&["--verify"]);
    assert!(!verified.status.success(), "{}", said(&verified));
    assert_eq!(
        said_lines(&verified),
        bundle.findings(&[finding]),
        "the verification refuses it for that and for nothing else"
    );
    let generated = bundle.run(&["--generate"]);
    assert!(!generated.status.success(), "{}", said(&generated));
    assert_eq!(
        said_lines(&generated),
        bundle.findings(&[finding]),
        "the generation refuses it for that and for nothing else"
    );
    assert_eq!(
        bundle.generated(),
        before,
        "a refused generation leaves both generated files as they were"
    );
}

/// A root whose `roles` member is null holds no root role: it is refused with the findings of a root
/// role that names no key and no threshold, and the script ends with its findings and not with a
/// traceback. The verification and the generation both refuse it for those findings alone, and the
/// generation leaves both generated files as they were.
#[cfg(unix)]
#[test]
fn a_tester_root_whose_roles_member_is_null_is_refused() {
    require_script_programs();
    let findings = [
        "metadata/1.root.json names no key in roles.root.keyids, and a tester root names one",
        "metadata/1.root.json has a roles.root.threshold that is not the integer 1",
    ];
    let bundle = prepared_tester_bundle();
    let before = bundle.generated();
    bundle.change_roles(|roles| *roles = serde_json::Value::Null);

    let verified = bundle.run(&["--verify"]);
    assert!(!verified.status.success(), "{}", said(&verified));
    assert_eq!(
        said_lines(&verified),
        bundle.findings(&findings),
        "the verification refuses it for those and for nothing else"
    );
    let generated = bundle.run(&["--generate"]);
    assert!(!generated.status.success(), "{}", said(&generated));
    assert_eq!(
        said_lines(&generated),
        bundle.findings(&findings),
        "the generation refuses it for those and for nothing else"
    );
    assert_eq!(
        bundle.generated(),
        before,
        "a refused generation leaves both generated files as they were"
    );
}

/// A root whose `roles` member is a list holds no root role either: the same findings, and no
/// traceback, from the verification and from the generation, which leaves both generated files as
/// they were.
#[cfg(unix)]
#[test]
fn a_tester_root_whose_roles_member_is_a_list_is_refused() {
    require_script_programs();
    let findings = [
        "metadata/1.root.json names no key in roles.root.keyids, and a tester root names one",
        "metadata/1.root.json has a roles.root.threshold that is not the integer 1",
    ];
    let bundle = prepared_tester_bundle();
    let before = bundle.generated();
    bundle.change_roles(|roles| *roles = serde_json::json!([1, 2]));

    let verified = bundle.run(&["--verify"]);
    assert!(!verified.status.success(), "{}", said(&verified));
    assert_eq!(
        said_lines(&verified),
        bundle.findings(&findings),
        "the verification refuses it for those and for nothing else"
    );
    let generated = bundle.run(&["--generate"]);
    assert!(!generated.status.success(), "{}", said(&generated));
    assert_eq!(
        said_lines(&generated),
        bundle.findings(&findings),
        "the generation refuses it for those and for nothing else"
    );
    assert_eq!(
        bundle.generated(),
        before,
        "a refused generation leaves both generated files as they were"
    );
}

/// A root whose root role is a list, not an object, is refused with the same findings and no
/// traceback, by the verification and by the generation, which leaves both generated files as they
/// were.
#[cfg(unix)]
#[test]
fn a_tester_root_whose_root_role_is_a_list_is_refused() {
    require_script_programs();
    let findings = [
        "metadata/1.root.json names no key in roles.root.keyids, and a tester root names one",
        "metadata/1.root.json has a roles.root.threshold that is not the integer 1",
    ];
    let bundle = prepared_tester_bundle();
    let before = bundle.generated();
    bundle.change_root(|role| *role = serde_json::json!([1]));

    let verified = bundle.run(&["--verify"]);
    assert!(!verified.status.success(), "{}", said(&verified));
    assert_eq!(
        said_lines(&verified),
        bundle.findings(&findings),
        "the verification refuses it for those and for nothing else"
    );
    let generated = bundle.run(&["--generate"]);
    assert!(!generated.status.success(), "{}", said(&generated));
    assert_eq!(
        said_lines(&generated),
        bundle.findings(&findings),
        "the generation refuses it for those and for nothing else"
    );
    assert_eq!(
        bundle.generated(),
        before,
        "a refused generation leaves both generated files as they were"
    );
}

/// A root whose `signed` member is null is no root document: it is refused with the finding that any
/// document which is no root gets, and the script ends with that finding and not with a traceback or
/// a pass. The verification and the generation both refuse it for that finding alone, and the
/// generation leaves both generated files as they were. A root that the host cannot parse as a root
/// is one that the script refuses, as the host does.
#[cfg(unix)]
#[test]
fn a_tester_root_whose_signed_member_is_null_is_refused() {
    require_script_programs();
    let finding = "metadata/1.root.json is not a root document: its signed member is no object";
    let bundle = prepared_tester_bundle();
    let before = bundle.generated();
    bundle.change_signed(|signed| *signed = serde_json::Value::Null);

    let verified = bundle.run(&["--verify"]);
    assert!(!verified.status.success(), "{}", said(&verified));
    assert_eq!(
        said_lines(&verified),
        bundle.findings(&[finding]),
        "the verification refuses it for that and for nothing else"
    );
    let generated = bundle.run(&["--generate"]);
    assert!(!generated.status.success(), "{}", said(&generated));
    assert_eq!(
        said_lines(&generated),
        bundle.findings(&[finding]),
        "the generation refuses it for that and for nothing else"
    );
    assert_eq!(
        bundle.generated(),
        before,
        "a refused generation leaves both generated files as they were"
    );
}

/// A tester bundle whose root names the development key is refused as the tester root, since
/// anybody can sign with that key. The trust file that the bundle holds is made to say what the
/// script would have written for that root, so that the root is the one fault.
#[cfg(unix)]
#[test]
fn a_tester_bundle_rooted_in_the_development_key_is_refused() {
    require_script_programs();
    let (key, development) = (fixture_key(), development_key());
    let bundle = prepared_tester_bundle();
    bundle.change_root(|role| role["keyids"] = serde_json::json!([development]));
    let held = std::fs::read_to_string(&bundle.trust_out).expect("the trust file");
    assert_eq!(
        held.matches(&key).count(),
        1,
        "the trust file names the fixture's key once"
    );
    std::fs::write(&bundle.trust_out, held.replace(&key, &development)).expect("the trust file");

    let refused = bundle.run(&["--verify"]);
    assert!(!refused.status.success(), "{}", said(&refused));
    assert_eq!(
        said_lines(&refused),
        bundle.findings(&[
            "metadata/1.root.json names a key of the development set, which a tester bundle never trusts"
        ]),
        "it is refused for that and for nothing else"
    );
}

/// A tester bundle whose root names a key of the production set is refused. The script that is run
/// is a copy whose production set holds the fixture's key, with the scan that it loads beside it:
/// the committed script holds no production key yet.
#[cfg(unix)]
#[test]
fn a_tester_bundle_rooted_in_a_production_key_is_refused() {
    require_script_programs();
    let mut bundle = prepared_tester_bundle();
    let original = std::fs::read_to_string(repository().join("scripts/sync-bundled-plugins.sh"))
        .expect("the script");
    assert_eq!(
        original.matches("production_root_keys=()").count(),
        1,
        "the script names its production set once"
    );
    let alone = tempfile::tempdir().expect("a directory");
    std::fs::create_dir_all(alone.path().join("scripts")).expect("a directory");
    bundle.script = alone.path().join("scripts/sync-bundled-plugins.sh");
    std::fs::write(
        &bundle.script,
        original.replace(
            "production_root_keys=()",
            &format!("production_root_keys=(\"{}\")", fixture_key()),
        ),
    )
    .expect("a copy of the script");
    std::fs::copy(
        repository().join("scripts/check-release-secrets.py"),
        alone.path().join("scripts/check-release-secrets.py"),
    )
    .expect("the scan copies");

    let refused = bundle.run(&["--verify"]);
    assert!(!refused.status.success(), "{}", said(&refused));
    assert_eq!(
        said_lines(&refused),
        bundle.findings(&[
            "metadata/1.root.json names a production key, which a tester bundle never trusts"
        ]),
        "it is refused for that and for nothing else"
    );
}

/// A tester bundle is refused under `--release`: a release trusts no tester bundle.
#[cfg(unix)]
#[test]
fn a_tester_bundle_is_refused_under_release() {
    require_script_programs();
    let bundle = prepared_tester_bundle();
    let refused = bundle.run(&["--verify", "--release"]);
    assert!(!refused.status.success(), "{}", said(&refused));
    assert_eq!(
        said_lines(&refused),
        bundle.findings(&["a release trusts no tester bundle, so --release refuses it"]),
        "it is refused for that and for nothing else"
    );
}

/// An index that lists a package of a third identifier is refused for both of what it breaks: the
/// identifier outside the two agents', and the count of entries.
#[cfg(unix)]
#[test]
fn an_index_that_lists_a_third_package_is_refused() {
    require_script_programs();
    let bundle = prepared_tester_bundle();
    bundle.change_index(|entries| {
        let mut other = entries[0].clone();
        other["plugin_id"] = serde_json::json!("kalareach/example-declarative");
        entries.push(other);
    });

    let refused = bundle.run(&["--verify"]);
    assert!(!refused.status.success(), "{}", said(&refused));
    assert_eq!(
        said_lines(&refused),
        bundle.findings(&[
            "targets/index.json lists 1 package identifier(s) outside the two agents'",
            "targets/index.json lists 3 entries, and a tester bundle carries one for each of the two agents",
        ]),
        "it is refused for those two and for nothing else"
    );
}

/// An index that lists two versions of one agent is refused by the count of its entries alone: the
/// identifiers are the two agents', and the lock's version of each stands in the index.
#[cfg(unix)]
#[test]
fn an_index_with_two_versions_of_one_agent_is_refused() {
    require_script_programs();
    let bundle = prepared_tester_bundle();
    bundle.change_index(|entries| {
        let mut other = entries[0].clone();
        other["version"] = serde_json::json!("9.9.9");
        entries.push(other);
    });

    let refused = bundle.run(&["--verify"]);
    assert!(!refused.status.success(), "{}", said(&refused));
    assert_eq!(
        said_lines(&refused),
        bundle.findings(&[
            "targets/index.json lists 3 entries, and a tester bundle carries one for each of the two agents"
        ]),
        "it is refused for the count and for nothing else"
    );
}

/// A root key that the list of the tester roots does not hold is refused.
#[cfg(unix)]
#[test]
fn a_root_key_that_the_list_of_roots_does_not_hold_is_refused() {
    require_script_programs();
    let bundle = prepared_tester_bundle();
    let other = bundle.list("other-roots.txt", &format!("{}\n", "cd".repeat(32)));

    let refused = bundle.run(&["--verify", "--tester-roots", &other]);
    assert!(!refused.status.success(), "{}", said(&refused));
    assert_eq!(
        said_lines(&refused),
        bundle.findings(&[
            "metadata/1.root.json names a root key that the list of the tester roots does not hold"
        ]),
        "it is refused for that and for nothing else"
    );
}

/// A list of the tester roots that names a development key is refused, whole, at the line that
/// names it.
#[cfg(unix)]
#[test]
fn a_list_of_roots_that_names_a_development_key_is_refused() {
    require_script_programs();
    let bundle = prepared_tester_bundle();
    let naming = bundle.list(
        "development-roots.txt",
        &format!("{}\n{}\n", fixture_key(), development_key()),
    );

    let refused = bundle.run(&["--verify", "--tester-roots", &naming]);
    assert!(!refused.status.success(), "{}", said(&refused));
    assert_eq!(
        said_lines(&refused),
        vec![format!(
            "the list of the tester roots {naming} line 2 names a key of the development set"
        )],
        "it is refused for that and for nothing else"
    );
}

/// A list of the tester roots that is not a list is refused, whole, at the line that is not one.
#[cfg(unix)]
#[test]
fn a_list_of_roots_that_is_not_a_list_is_refused() {
    require_script_programs();
    let bundle = prepared_tester_bundle();
    let broken = bundle.list(
        "broken-roots.txt",
        &format!("{}\nnot an identifier\n", fixture_key()),
    );

    let refused = bundle.run(&["--verify", "--tester-roots", &broken]);
    assert!(!refused.status.success(), "{}", said(&refused));
    assert_eq!(
        said_lines(&refused),
        vec![format!(
            "the list of the tester roots {broken} line 2 is neither blank, a comment nor one identifier"
        )],
        "it is refused for that and for nothing else"
    );
}

/// A list of the tester roots goes with `--verify` alone: a copy reads the list that the pinned
/// commit carries, so the argument without it is refused before anything is read.
#[cfg(unix)]
#[test]
fn the_roots_argument_without_verify_is_refused() {
    require_script_programs();
    let bundle = prepared_tester_bundle();
    let list = bundle.list("roots.txt", &format!("{}\n", fixture_key()));

    let refused = bundle.run(&["--tester-roots", &list]);
    assert!(!refused.status.success(), "{}", said(&refused));
    assert_eq!(
        said_lines(&refused),
        vec![
            "--tester-roots belongs to --verify: a copy reads the list that the pinned commit carries"
                .to_owned()
        ],
        "it is refused for that and for nothing else"
    );
}

/// A flavour that is neither development nor tester is refused.
#[cfg(unix)]
#[test]
fn an_unknown_flavour_is_refused() {
    require_script_programs();
    let bundle = prepared_tester_bundle();

    let refused = bundle.run(&["--verify", "--flavour", "preview"]);
    assert!(!refused.status.success(), "{}", said(&refused));
    assert_eq!(
        said_lines(&refused),
        vec!["--flavour is development or tester, not preview".to_owned()],
        "it is refused for that and for nothing else"
    );
}

/// The development flavour takes no list of the tester roots.
#[cfg(unix)]
#[test]
fn the_development_flavour_takes_no_list_of_tester_roots() {
    require_script_programs();
    let bundle = prepared_tester_bundle();
    let list = bundle.list("roots.txt", &format!("{}\n", fixture_key()));

    let refused = std::process::Command::new("bash")
        .arg(repository().join("scripts/sync-bundled-plugins.sh"))
        .args(["--verify", "--tester-roots", &list])
        .current_dir(repository())
        .output()
        .expect("the script runs");
    assert!(!refused.status.success(), "{}", said(&refused));
    assert_eq!(
        said_lines(&refused),
        vec!["--tester-roots belongs to the tester flavour".to_owned()],
        "it is refused for that and for nothing else"
    );
}
