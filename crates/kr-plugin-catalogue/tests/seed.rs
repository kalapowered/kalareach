//! Seeding the catalogue from the generation compiled into the host.
//!
//! The generations here are signed in memory, as the rest of the suite's are, and each becomes a
//! bundle with the lock a bundle has. The committed bundle itself is read once, by the case that
//! seeds from what this build compiles in: it is the development lineage's, so it is trusted by a
//! build with debug assertions and by no release.

// Each suite that includes the support module uses what it needs of it.
#[allow(dead_code)]
mod support;

#[path = "seed/removal_proof.rs"]
mod removal_proof;

#[path = "seed/setup_action.rs"]
mod setup_action;

use std::collections::BTreeSet;
use std::sync::Arc;

use kr_plugin_catalogue::db::SetupHistory::{NeverInstalled, UntouchedSeed};
use kr_plugin_catalogue::transport::RepositoryTransport;
use kr_plugin_catalogue::{
    BrokerBridge, CapabilityCeiling, Catalogue, CatalogueError, Change, Enrolment, Installation,
    InstallationGrant, LiveRelease, Owner, Permitted, Refusal, ReleaseOrigin, ReleaseState,
    RepositoryKind, SeedBundle, SeedPoint, SeedTrust, permitted_root, this_host,
};
use kr_plugin_sdk::capability::PluginCapability;
use kr_plugin_sdk::digest::PayloadDigest;
use kr_plugin_sdk::ids::PluginId;
use kr_plugin_sdk::limits::RepositoryBudgets;
use kr_plugin_sdk::version::PackageVersion;
use kr_protocol::ids::EnvironmentId;
use kr_protocol::scalars::Uuid;

use support::{Generation, GenerationSpec, KeySet, seed_bundle, seed_bundle_trusting, seed_files};

fn local() -> Arc<dyn tough::Transport + Send + Sync> {
    Arc::new(RepositoryTransport::local_only(
        "a test reads its repositories from disk",
    ))
}

fn environment() -> EnvironmentId {
    EnvironmentId::new(Uuid::NIL)
}

fn plugin() -> PluginId {
    PluginId::new("kalareach/example-declarative").expect("a valid plugin identifier")
}

fn version() -> PackageVersion {
    PackageVersion::parse("0.1.0").expect("a valid version")
}

fn allocate(home: &std::path::Path, id: EnvironmentId) {
    kr_ipc::paths::create_new_owner_only_file(
        &home.join("environment-id"),
        format!("{id}\n").as_bytes(),
    )
    .expect("identity");
    kr_ipc::paths::create_new_owner_only_file(
        &kr_ipc::paths::allocation_path(home, id),
        format!("1 {id} allocated\n").as_bytes(),
    )
    .expect("allocation");
}

fn legacy(home: &std::path::Path) {
    drop(Catalogue::open(&home.join("catalogue"), local()).expect("an existing store"));
}

fn shared_store(home: &std::path::Path) -> Catalogue {
    let mut catalogue = Catalogue::open(&home.join("catalogue"), local()).expect("a catalogue");
    catalogue.set_fetches_network(false);
    catalogue
}

/// A catalogue on the internal disk that cannot reach a network, as a fresh installation with none.
fn offline(home: &std::path::Path) -> Catalogue {
    if !home.join("environment-id").exists() {
        allocate(home, environment());
    }
    let mut catalogue = Catalogue::open_environment(
        &home.join("catalogue"),
        Arc::new(kr_plugin_catalogue::UnboundBroker),
        local(),
        environment(),
        home,
    )
    .expect("a catalogue");
    catalogue.set_fetches_network(false);
    catalogue
}

/// A generation whose package asks for capabilities past the default ceiling, the way an
/// adapter's does, as the generation numbered `generation`.
fn adapter_spec(generation: u64) -> GenerationSpec {
    GenerationSpec {
        generation,
        capabilities: vec![
            PluginCapability::MetadataMatch,
            PluginCapability::DeclarativePresentation,
            PluginCapability::BrokerSemanticEvents,
            PluginCapability::TranscriptTail,
            PluginCapability::TerminalInput,
            PluginCapability::NativeBridgeInstall,
        ],
        ..GenerationSpec::default()
    }
}

async fn adapter(home: &std::path::Path) -> Generation {
    Generation::build(home, adapter_spec(1)).await
}

fn budgets() -> RepositoryBudgets {
    RepositoryBudgets::defaults()
}

fn installed(catalogue: &Catalogue) -> Option<kr_plugin_catalogue::Installation> {
    catalogue
        .installation(environment(), &plugin())
        .expect("readable records")
}

fn records(catalogue: &Catalogue) -> Vec<(String, String)> {
    catalogue.seed_records().expect("readable records")
}

fn has_record(catalogue: &Catalogue, prefix: &str) -> bool {
    records(catalogue)
        .iter()
        .any(|(name, _)| name.starts_with(prefix))
}

// ---------------------------------------------------------------------------------------------
// What a build trusts
// ---------------------------------------------------------------------------------------------

/// A root is trusted from its root role's key identifiers and nothing it says about itself: a
/// production root needs a production set that is not empty, every key in it and the threshold; a
/// development root needs a build that admits the development set and every key in it; an empty
/// list, a key in neither and one key of each are refused.
#[test]
fn a_root_is_trusted_by_its_keys_alone() {
    let production = ["aa", "bb"];
    let development = ["dd"];
    let trusted = |keys: &[&str], threshold, production: &[&str], development: Option<&[&str]>| {
        permitted_root(keys, threshold, production, 2, development, &[], 1)
    };
    let tester_trusted = |keys: &[&str], threshold| {
        permitted_root(keys, threshold, &["aa", "bb"], 2, Some(&["dd"]), &["tt"], 1)
    };
    // The tester set trusts its own keys, as a tester root and no other kind; a key of two sets in
    // one root, and the set's key where the build knows no set, are refused.
    assert_eq!(tester_trusted(&["tt"], 1), Ok(Permitted::Tester));
    assert_eq!(tester_trusted(&["tt", "aa"], 2), Err(Refusal::Mixed));
    assert_eq!(tester_trusted(&["tt", "dd"], 1), Err(Refusal::Mixed));
    assert_eq!(
        trusted(&["tt"], 1, &["aa", "bb"], Some(&["dd"])),
        Err(Refusal::UnknownKey("tt".to_owned())),
        "a build that knows no tester set trusts no tester key"
    );
    assert_eq!(
        permitted_root(&["tt"], 0, &[], 2, None, &["tt"], 1),
        Err(Refusal::BelowThreshold { have: 0, need: 1 })
    );

    assert_eq!(
        trusted(&["aa", "bb"], 2, &production, Some(&development)),
        Ok(Permitted::Production)
    );
    assert_eq!(
        trusted(&["dd"], 1, &production, Some(&development)),
        Ok(Permitted::Development)
    );
    // A build without debug assertions admits no development key.
    assert_eq!(
        trusted(&["dd"], 1, &production, None),
        Err(Refusal::UnknownKey("dd".to_owned()))
    );
    // One key of each is neither a production root nor a development one.
    assert_eq!(
        trusted(&["aa", "dd"], 2, &production, Some(&development)),
        Err(Refusal::Mixed)
    );
    assert!(trusted(&["aa", "zz"], 2, &production, Some(&development)).is_err());
    // A production root with fewer signatures than the production threshold.
    assert_eq!(
        trusted(&["aa", "bb"], 1, &production, Some(&development)),
        Err(Refusal::BelowThreshold { have: 1, need: 2 })
    );
    // No keys, and no production set yet.
    assert_eq!(
        trusted(&[], 1, &production, Some(&development)),
        Err(Refusal::NoKeys)
    );
    assert_eq!(
        trusted(&["dd"], 1, &[], None),
        Err(Refusal::NoProductionRoot)
    );
    // A release trusts no development key whatever the root is called.
    assert!(trusted(&["dd"], 1, &[], None).is_err());
}

/// A marker in a root's signed members, whatever it says, changes nothing: only the keys decide.
#[tokio::test]
async fn a_root_marked_production_is_trusted_for_its_keys_and_never_as_production() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = Generation::build(home.path(), GenerationSpec::default()).await;
    let mut root: serde_json::Value =
        serde_json::from_slice(&generation.root_bytes_highest()).expect("a root");
    root["signed"]["production"] = serde_json::json!(true);
    let marked = serde_json::to_vec(&root).expect("a root");
    let keys = support::seed_trust_of(&generation.root_bytes_highest());
    // The development lineage's own keys, admitted: a development root, marker or no marker.
    assert_eq!(
        keys.permit(&marked).expect("trusted"),
        Permitted::Development
    );
    // The same keys where no development set is admitted, as a release is: refused.
    let release = SeedTrust::named(Vec::new(), 1, None);
    assert!(release.permit(&marked).is_err());
    assert!(release.permit(&generation.root_bytes_highest()).is_err());
}

/// A production, development or tester key names a root. The bundle can have a different root.
#[test]
fn a_build_names_a_signing_root_only_where_it_holds_a_key() {
    assert!(!SeedTrust::named(Vec::new(), 1, None).names_a_root());
    assert!(!SeedTrust::named(Vec::new(), 1, Some(Vec::new())).names_a_root());
    assert!(SeedTrust::named(vec!["a-production-key".to_owned()], 1, None).names_a_root());
    assert!(
        SeedTrust::named(Vec::new(), 1, Some(vec!["a-development-key".to_owned()])).names_a_root()
    );
    let bundle = SeedBundle::embedded().expect("a bundle");
    let tester = |keys| {
        SeedTrust::named(Vec::new(), 1, None).with_tester(
            kr_plugin_catalogue::tester::TesterSet::new(
                keys,
                1,
                kr_plugin_catalogue::tester::TesterPin::new(Vec::new()),
            ),
        )
    };
    let empty = tester(Vec::new());
    assert!(!empty.names_a_root());
    assert!(empty.permit(bundle.highest_root()).is_err());
    let unrelated = tester(vec!["an-unrelated-key".to_owned()]);
    assert!(unrelated.names_a_root());
    assert!(unrelated.permit(bundle.highest_root()).is_err());
}

/// The development lineage's key identifiers this repository commits are the ones the published
/// phrase derives, and are disjoint from the production set. A build with the tester feature embeds
/// the tester bundle, whose twin below reads it.
#[cfg(not(feature = "tester-trust"))]
#[test]
fn the_committed_development_keys_are_the_ones_the_phrase_derives() {
    use aws_lc_rs::signature::Ed25519KeyPair;
    use tough::sign::Sign as _;

    let seed = kr_plugin_sdk::digest::PayloadDigest::of(b"kalareach-plugins development key root");
    let pair = Ed25519KeyPair::from_seed_unchecked(seed.as_bytes()).expect("a key");
    let identifier = pair.tuf_key().key_id().expect("an identifier");
    let derived: String = identifier
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();

    let bundle = SeedBundle::embedded().expect("the committed bundle is whole");
    let trust = SeedTrust::compiled();
    // The production key set is empty at this revision.
    assert_eq!(trust.names_a_root(), cfg!(debug_assertions));
    // The committed root's role key is the derived one, so a build with debug assertions trusts it.
    let root = bundle.highest_root();
    let committed: serde_json::Value = serde_json::from_slice(root).expect("a root");
    let named = committed["signed"]["roles"]["root"]["keyids"][0]
        .as_str()
        .expect("a key identifier")
        .to_owned();
    assert_eq!(named, derived);
    if cfg!(debug_assertions) {
        assert_eq!(trust.permit(root).expect("trusted"), Permitted::Development);
    } else {
        assert!(
            trust.permit(root).is_err(),
            "a release trusts no development root"
        );
    }
}

/// The root that the embedded bundle of a build with the tester feature ships is the tester root:
/// the build trusts it as the tester root and not as a development or production root, with or
/// without debug assertions.
#[cfg(feature = "tester-trust")]
#[test]
fn the_embedded_tester_root_is_the_one_the_build_trusts_as_the_tester_root() {
    let bundle = SeedBundle::embedded().expect("the embedded tester bundle is whole");
    let trust = SeedTrust::compiled();
    let tester = trust.tester().expect("the tester set");
    let alone = SeedTrust::named(Vec::new(), 1, None).with_tester(tester.clone());
    assert!(alone.names_a_root());
    assert_eq!(
        alone.permit(bundle.highest_root()).expect("trusted"),
        Permitted::Tester
    );
    let empty = kr_plugin_catalogue::tester::TesterSet::new(Vec::new(), 1, tester.pin().clone());
    let without_keys = SeedTrust::named(Vec::new(), 1, None).with_tester(empty);
    assert!(!without_keys.names_a_root());
    assert!(without_keys.permit(bundle.highest_root()).is_err());
    assert!(trust.names_a_root());
    assert_eq!(
        trust.permit(bundle.highest_root()).expect("trusted"),
        Permitted::Tester,
        "the embedded root is trusted as the tester root"
    );
}

/// Empty trust refuses the ordinary bundle and writes nothing.
#[tokio::test]
async fn empty_trust_refuses_the_ordinary_bundle_and_writes_nothing() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let mut catalogue = offline(home.path());
    let (lock, files) = {
        let committed = std::fs::read(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../bundled-plugins.lock"),
        )
        .expect("the lock");
        let files: std::collections::BTreeMap<String, Vec<u8>> =
            bundle_files().into_iter().collect();
        (committed, files)
    };
    let release = SeedBundle::from_files(&lock, files, SeedTrust::named(Vec::new(), 1, None))
        .expect("the bundle is whole");

    let outcome = catalogue.seed(&release, environment(), budgets()).await;

    assert!(!outcome.committed, "{}", outcome.report());
    assert!(
        outcome
            .notes
            .iter()
            .any(|note| note.contains("trusts no bundled root"))
    );
    assert!(catalogue.repositories().expect("records").is_empty());
    assert!(records(&catalogue).is_empty());
}

/// Every file of the committed bundle, as the host compiles them in.
fn bundle_files() -> Vec<(String, Vec<u8>)> {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../bundled-plugins");
    let mut found = Vec::new();
    let mut stack = vec![root.clone()];
    while let Some(directory) = stack.pop() {
        for entry in std::fs::read_dir(&directory)
            .expect("a directory")
            .flatten()
        {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else {
                let relative = path
                    .strip_prefix(&root)
                    .expect("inside the bundle")
                    .to_string_lossy()
                    .replace('\\', "/");
                found.push((relative, std::fs::read(&path).expect("a file")));
            }
        }
    }
    found
}

// ---------------------------------------------------------------------------------------------
// The bundle is what its lock says
// ---------------------------------------------------------------------------------------------

/// A bundle whose files are not what its lock names is not a bundle: a byte changed after the
/// lock, a file the lock does not name, a root missing from the chain, a root.json that is not the
/// highest root, a lock that names another root, and a lock that disagrees with its manifest.
#[tokio::test]
async fn a_bundle_that_is_not_what_its_lock_names_is_refused() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = adapter(home.path()).await;
    let (lock, files) = seed_files(&generation);
    let trust = support::seed_trust_of(&generation.root_bytes_highest());
    let build = |lock: &str, files: std::collections::BTreeMap<String, Vec<u8>>| {
        SeedBundle::from_files(lock.as_bytes(), files, trust.clone())
    };
    build(&lock, files.clone()).expect("the control: the files as they were locked");

    let mut edited = files.clone();
    let manifest = edited
        .keys()
        .find(|path| path.ends_with("/plugin.json"))
        .expect("a manifest")
        .clone();
    edited.get_mut(&manifest).expect("the manifest")[0] ^= 1;
    let error = build(&lock, edited).expect_err("a byte edited after the lock");
    assert!(
        error
            .to_string()
            .contains("is not what the bundled lock names"),
        "{error}"
    );

    let mut extra = files.clone();
    extra.insert("targets/extra.json".to_owned(), b"{}".to_vec());
    let error = build(&lock, extra).expect_err("a file the lock does not name");
    assert!(
        error.to_string().contains("which its lock does not name"),
        "{error}"
    );

    let mut missing = files.clone();
    missing.remove("metadata/1.root.json");
    let mut lock_value: serde_json::Value = serde_json::from_str(&lock).expect("a lock");
    lock_value["metadata"]
        .as_array_mut()
        .expect("metadata")
        .retain(|entry| entry["path"] != "metadata/1.root.json");
    let error = build(&lock_value.to_string(), missing).expect_err("a root missing from the chain");
    assert!(error.to_string().contains("run from version 1"), "{error}");

    let mut other = files.clone();
    let mut changed: serde_json::Value = serde_json::from_str(&lock).expect("a lock");
    changed["trust_root"]["digest"] =
        serde_json::json!(kr_plugin_sdk::digest::PayloadDigest::of(b"another root").to_string());
    let error = build(&changed.to_string(), std::mem::take(&mut other))
        .expect_err("a lock that names another root");
    assert!(
        error.to_string().contains("does not name the highest root")
            || error.to_string().contains("does not carry"),
        "{error}"
    );

    let mut disagree: serde_json::Value = serde_json::from_str(&lock).expect("a lock");
    disagree["packages"][0]["version"] = serde_json::json!("0.9.0");
    let error = build(&disagree.to_string(), files.clone()).expect_err("a lock that disagrees");
    assert!(error.to_string().contains("disagree"), "{error}");

    // The generation the lock names is the one the index carries: a lock that names another would
    // make a store skip, or take, a generation on the strength of a number nothing signed.
    let mut renumbered: serde_json::Value = serde_json::from_str(&lock).expect("a lock");
    renumbered["source"]["generation"] = serde_json::json!("7");
    let error = build(&renumbered.to_string(), files.clone())
        .expect_err("a lock that names another generation than the index");
    assert!(error.to_string().contains("names generation 7"), "{error}");
    let mut redated: serde_json::Value = serde_json::from_str(&lock).expect("a lock");
    redated["source"]["produced_at"] = serde_json::json!("1");
    let error = build(&redated.to_string(), files)
        .expect_err("a lock that names another production time than the index");
    assert!(error.to_string().contains("built at 1"), "{error}");
}

// ---------------------------------------------------------------------------------------------
// A fresh installation
// ---------------------------------------------------------------------------------------------

/// KR-REQ-04.15, 12.01: with no repository and no network, the seed enrols the official
/// repository against the bundle's root, activates the bundled generation, and installs the
/// bundled package enabled with an empty grant: nothing past the default ceiling is effective,
/// and nothing was confirmed by an owner.
#[tokio::test]
async fn a_fresh_store_is_seeded_with_nothing_granted() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = adapter(home.path()).await;
    let bundle = seed_bundle(&generation);
    let mut catalogue = offline(home.path());
    assert!(
        installed(&catalogue).is_none(),
        "the control: at the base nothing is installed"
    );

    let outcome = catalogue.seed(&bundle, environment(), budgets()).await;

    assert!(outcome.failure.is_none(), "{}", outcome.report());
    assert!(outcome.enrolled && outcome.committed);
    assert_eq!(outcome.activated, Some(bundle.generation()));
    assert_eq!(outcome.installed, [plugin()]);
    let enrolments = catalogue.repositories().expect("records");
    assert_eq!(enrolments.len(), 1);
    let official = &enrolments[0];
    assert_eq!(official.id.as_str(), "official");
    assert_eq!(official.kind, RepositoryKind::Official);
    assert_eq!(official.root, bundle.highest_root());
    assert!(!official.budgets.full_offline_mirror);
    assert!(official.pinned_generation.is_none());

    let installation = installed(&catalogue).expect("the bundled package is installed");
    assert!(installation.enabled);
    assert!(
        installation.grant.capabilities().is_empty(),
        "an empty grant"
    );
    assert_eq!(installation.version, version());
    let effective = catalogue
        .effective_capabilities(environment(), &plugin())
        .expect("effective capabilities");
    for capability in [
        PluginCapability::TerminalInput,
        PluginCapability::NativeBridgeInstall,
        PluginCapability::TranscriptTail,
    ] {
        assert!(
            !effective.contains(&capability),
            "{capability} is past the default ceiling and stays the owner's decision"
        );
    }
    assert!(effective.contains(&PluginCapability::MetadataMatch));

    // The package is the bundle's own bytes, activated with no fetch.
    let store = catalogue.store(&official.id).expect("a store");
    assert!(matches!(
        store
            .check_package(
                installation.package_digest,
                kr_plugin_catalogue::PackageLimits::format()
            )
            .expect("a readable store"),
        kr_plugin_catalogue::PackageCheck::Complete(_)
    ));

    let provenance = catalogue
        .seed_provenance(&official.id)
        .expect("records")
        .expect("where the generation came from is recorded");
    assert_eq!(provenance["generation"], bundle.generation().get());
    assert_eq!(provenance["commit"], bundle.lock().source.commit);

    // What is recorded: the enrolment the seed made, where its generation came from and what it did
    // with the package.
    let names: Vec<String> = records(&catalogue)
        .into_iter()
        .map(|(name, _)| name)
        .collect();
    assert!(names.iter().any(|name| name.starts_with("seeded:")));
    assert!(
        names
            .iter()
            .any(|name| name.starts_with("seed_provenance:"))
    );
    assert!(names.contains(&format!("seed_installed:{}", plugin())));
}

/// A second seed does nothing durable: nothing commits and the admission revision stays.
#[tokio::test]
async fn a_second_seed_changes_nothing() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = adapter(home.path()).await;
    let bundle = seed_bundle(&generation);
    let mut catalogue = offline(home.path());
    catalogue.seed(&bundle, environment(), budgets()).await;
    let before = records(&catalogue);
    let revision = catalogue.admission_revision().expect("a revision");

    let outcome = catalogue.seed(&bundle, environment(), budgets()).await;

    assert!(outcome.failure.is_none(), "{}", outcome.report());
    assert!(!outcome.committed, "{}", outcome.report());
    assert!(outcome.installed.is_empty() && outcome.left.is_empty());
    assert_eq!(records(&catalogue), before);
    assert_eq!(
        catalogue.admission_revision().expect("a revision"),
        revision
    );
}

/// The bundle this build compiles in seeds a fresh store, on a build that trusts the development
/// lineage, with every adapter's package installed. A build with the tester feature embeds the
/// tester bundle, whose twin below seeds it.
#[cfg(not(feature = "tester-trust"))]
#[tokio::test]
async fn the_committed_bundle_seeds_a_fresh_store() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let mut catalogue = offline(home.path());
    let bundle = SeedBundle::embedded().expect("the committed bundle is whole");

    let outcome = catalogue.seed(&bundle, environment(), budgets()).await;

    if cfg!(debug_assertions) {
        assert!(outcome.failure.is_none(), "{}", outcome.report());
        assert_eq!(
            outcome.installed.len(),
            bundle.packages().len(),
            "{}",
            outcome.report()
        );
        for package in bundle.packages() {
            let installation = catalogue
                .installation(environment(), &package.plugin_id)
                .expect("records")
                .expect("installed");
            assert!(installation.enabled);
            assert!(installation.grant.capabilities().is_empty());
        }
    } else {
        assert!(
            outcome.installed.is_empty(),
            "a release trusts no development root"
        );
    }
}

/// The bundle that a build with the tester feature compiles in is the tester bundle: it holds the
/// two agents' packages, named here by their identifiers, and seeds a fresh store under the compiled
/// tester trust, with or without debug assertions. The seed installs exactly those two packages, each
/// enabled with nothing granted, and its enrolment is the tester's.
#[cfg(feature = "tester-trust")]
#[tokio::test]
async fn the_embedded_tester_bundle_seeds_a_fresh_store() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let mut catalogue = offline(home.path());
    let bundle = SeedBundle::embedded().expect("the embedded tester bundle is whole");
    let mut named: Vec<String> = AGENT_IDS.iter().map(|id| (*id).to_owned()).collect();
    named.sort();
    let mut held: Vec<String> = bundle
        .packages()
        .iter()
        .map(|package| package.plugin_id.to_string())
        .collect();
    held.sort();
    assert_eq!(
        held, named,
        "the embedded bundle holds the two agents and no other package"
    );

    let outcome = catalogue.seed(&bundle, environment(), budgets()).await;

    assert!(outcome.failure.is_none(), "{}", outcome.report());
    let mut installed: Vec<String> = outcome.installed.iter().map(ToString::to_string).collect();
    installed.sort();
    assert_eq!(
        installed,
        named,
        "the seed installs the two agents and no other package: {}",
        outcome.report()
    );
    for package in bundle.packages() {
        let installation = catalogue
            .installation(environment(), &package.plugin_id)
            .expect("records")
            .expect("installed");
        assert!(installation.enabled);
        assert!(installation.grant.capabilities().is_empty());
    }
    assert!(
        catalogue
            .is_tester_enrolment(&seeded_record(&catalogue).0)
            .expect("records"),
        "the enrolment of the seed is the tester's"
    );
}

// ---------------------------------------------------------------------------------------------
// The owner's decisions are never undone
// ---------------------------------------------------------------------------------------------

/// An owner's uninstall stays uninstalled and an owner's disable stays disabled, at every later
/// seed.
#[tokio::test]
async fn an_owners_uninstall_and_disable_are_never_undone() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = adapter(home.path()).await;
    let bundle = seed_bundle(&generation);
    let mut catalogue = offline(home.path());
    catalogue.seed(&bundle, environment(), budgets()).await;

    catalogue
        .set_enabled(environment(), &plugin(), false)
        .await
        .expect("the owner disables it");
    let outcome = catalogue.seed(&bundle, environment(), budgets()).await;
    assert!(outcome.installed.is_empty(), "{}", outcome.report());
    assert!(!installed(&catalogue).expect("still installed").enabled);

    catalogue
        .uninstall(environment(), &plugin())
        .expect("the owner uninstalls it");
    let outcome = catalogue.seed(&bundle, environment(), budgets()).await;
    assert!(outcome.installed.is_empty(), "{}", outcome.report());
    assert!(installed(&catalogue).is_none(), "the uninstall stays");
}

/// The capabilities the adapter needs beyond the repository's default ceiling.
fn adapter_grant() -> InstallationGrant {
    InstallationGrant::with([
        PluginCapability::TerminalInput,
        PluginCapability::TranscriptTail,
        PluginCapability::NativeBridgeInstall,
    ])
}

/// Installs from the owner's repository with the grants the owner confirms.
async fn install_from_owner(catalogue: &mut Catalogue, mine: &Generation, name: &str) {
    let id = kr_plugin_catalogue::RepositoryId::new(name).expect("an identifier");
    catalogue
        .enrol(
            Enrolment::new(
                id.clone(),
                RepositoryKind::Community,
                mine.metadata_url(),
                mine.targets_url(),
                mine.root_bytes(),
                budgets(),
                CapabilityCeiling::default_ceiling(),
            )
            .expect("an enrolment"),
            true,
        )
        .expect("the owner adopts the root");
    catalogue.sync(&id).await.expect("the owner syncs");
    catalogue
        .install_with(
            &id,
            environment(),
            &plugin(),
            &version(),
            mine.manifest_digest(),
            adapter_grant(),
            None,
            &mut Change::new(&Owner::confirming()),
        )
        .await
        .expect("the owner installs it");
}

/// Installs the same package in a second environment of a shared catalogue.
async fn install_elsewhere(catalogue: &mut Catalogue, mine: &Generation) -> Installation {
    let elsewhere = EnvironmentId::new(Uuid::from_bytes([1; 16]));
    catalogue
        .install_with(
            &kr_plugin_catalogue::RepositoryId::new("mine").expect("a repository"),
            elsewhere,
            &plugin(),
            &version(),
            mine.manifest_digest(),
            adapter_grant(),
            None,
            &mut Change::new(&Owner::confirming()),
        )
        .await
        .expect("the other installation");
    catalogue
        .installation(elsewhere, &plugin())
        .expect("records")
        .expect("installed")
}

/// The retirement, removal, revision and installation must agree if the decision cannot commit.
#[tokio::test]
async fn a_failed_decision_write_rolls_back_the_uninstall() {
    let home = tempfile::tempdir().expect("a directory");
    let mine = adapter(home.path()).await;
    let mut catalogue = shared_store(home.path());
    install_from_owner(&mut catalogue, &mine, "mine").await;
    let before = installed(&catalogue).expect("installed");
    let revision = catalogue.admission_revision().expect("revision");
    let db = rusqlite::Connection::open(
        catalogue
            .root()
            .join(kr_plugin_catalogue::db::DATABASE_FILE),
    )
    .expect("opens");
    db.execute_batch(
        "CREATE TRIGGER refuse_decision BEFORE INSERT ON settings
        WHEN NEW.name GLOB 'seed_installed:*' BEGIN SELECT RAISE(ABORT, 'decision refused'); END;",
    )
    .expect("a failed write");
    let result = catalogue.uninstall(environment(), &plugin());
    assert!(
        matches!(result, Err(CatalogueError::StorageUnavailable { .. })),
        "the failed write stops the removal"
    );
    assert_eq!(installed(&catalogue), Some(before));
    assert_eq!(catalogue.admission_revision().expect("revision"), revision);
    assert_eq!(recorded_format(home.path()), 2);
    assert_eq!(
        db.query_row("SELECT count(*) FROM retired_releases", [], |row| row
            .get::<_, i64>(0))
            .expect("count"),
        0
    );
    db.execute_batch("DROP TRIGGER refuse_decision")
        .expect("writes work again");
    catalogue
        .uninstall(environment(), &plugin())
        .expect("removed");
}

async fn seed_both(first: EnvironmentId, second: EnvironmentId) {
    let home = tempfile::tempdir().expect("a directory");
    let old = Generation::build(home.path(), agent_spec(1)).await;
    let trust = support::tester_trust_of(&old);
    let bundle = seed_bundle_trusting(&old, trust.clone());
    let open = || {
        let mut catalogue = shared_store(home.path());
        catalogue.trust_as(trust.clone());
        catalogue
    };
    let mut catalogue = open();
    let outcome = catalogue.seed(&bundle, first, budgets()).await;
    assert_eq!(outcome.installed, [plugin()], "{}", outcome.report());

    catalogue.stop_seed_at(Some(SeedPoint::AfterActivation));
    let stopped = catalogue.seed(&bundle, second, budgets()).await;
    assert!(stopped.failure.is_some(), "interrupted before installation");
    assert!(
        catalogue
            .installation(second, &plugin())
            .expect("records")
            .is_none()
    );
    drop(catalogue);

    let mut catalogue = open();
    let resumed = catalogue.seed(&bundle, second, budgets()).await;
    assert!(
        resumed.failure.is_none() && resumed.skipped.is_empty(),
        "{}",
        resumed.report()
    );
    assert_eq!(
        resumed.installed,
        [plugin()],
        "the first seed blocked the second environment"
    );
    let key = |id| format!("seed_installed:{id}:{}", plugin());
    for id in [first, second] {
        let package = catalogue
            .installation(id, &plugin())
            .expect("records")
            .expect("installed");
        assert!(package.enabled && package.grant.capabilities().is_empty());
        assert!(records(&catalogue).contains(&(key(id), "installed".to_owned())));
        let repeated = catalogue.seed(&bundle, id, budgets()).await;
        assert!(
            repeated.failure.is_none() && !repeated.committed,
            "{}",
            repeated.report()
        );
    }
    catalogue.uninstall(first, &plugin()).expect("removed");
    drop(catalogue);

    let mut catalogue = open();
    let outcome = catalogue.seed(&bundle, first, budgets()).await;
    assert!(
        outcome.failure.is_none() && !outcome.committed,
        "{}",
        outcome.report()
    );
    assert!(
        catalogue
            .installation(first, &plugin())
            .expect("records")
            .is_none()
    );
    let mut kept = catalogue
        .installation(second, &plugin())
        .expect("records")
        .expect("installed");
    assert!(kept.enabled);

    let other = tempfile::tempdir().expect("a directory");
    let new = Generation::build(other.path(), agent_spec(1)).await;
    let trust = support::tester_trust_of(&new);
    let bundle = seed_bundle_trusting(&new, trust.clone());
    catalogue.trust_as(trust.clone());
    catalogue.stop_seed_at(Some(SeedPoint::AfterTesterRootRemoved));
    assert!(
        catalogue
            .seed(&bundle, first, budgets())
            .await
            .failure
            .is_some()
    );
    assert!(records(&catalogue).contains(&(key(first), "left".to_owned())));
    assert!(!has_record(&catalogue, &key(second)));
    drop(catalogue);

    let mut catalogue = shared_store(home.path());
    catalogue.trust_as(trust);
    for id in [second, first] {
        let outcome = catalogue.seed(&bundle, id, budgets()).await;
        assert!(
            outcome.failure.is_none() && outcome.installed.is_empty() && outcome.skipped.is_empty(),
            "{}",
            outcome.report()
        );
    }
    kept.enabled = false;
    assert_eq!(
        catalogue.installation(second, &plugin()).expect("records"),
        Some(kept)
    );
    assert!(
        catalogue
            .installation(first, &plugin())
            .expect("records")
            .is_none()
    );
}

#[tokio::test]
async fn a_shared_seed_installs_in_both_environments() {
    seed_both(environment(), EnvironmentId::new(Uuid::from_bytes([1; 16]))).await;
}

#[tokio::test]
async fn a_shared_seed_installs_in_reverse_order() {
    seed_both(EnvironmentId::new(Uuid::from_bytes([1; 16])), environment()).await;
}

#[tokio::test]
async fn leaving_an_owners_installation_does_not_block_another_environment() {
    let home = tempfile::tempdir().expect("a directory");
    let other = tempfile::tempdir().expect("a directory");
    let mine = adapter(other.path()).await;
    let bundle = seed_bundle(&adapter(home.path()).await);
    let mut catalogue = shared_store(home.path());
    install_from_owner(&mut catalogue, &mine, "mine").await;
    let before = installed(&catalogue).expect("installed");
    let outcome = catalogue.seed(&bundle, environment(), budgets()).await;
    assert_eq!(outcome.left, [plugin()], "{}", outcome.report());
    let format = recorded_format(home.path());
    drop(catalogue);

    let mut catalogue = shared_store(home.path());
    let elsewhere = EnvironmentId::new(Uuid::from_bytes([1; 16]));
    let outcome = catalogue.seed(&bundle, elsewhere, budgets()).await;
    assert_eq!(
        outcome.installed,
        [plugin()],
        "leaving the first installation blocked the second"
    );
    assert_eq!(
        format, 3,
        "leaving the installation required a scoped decision"
    );
    assert_eq!(installed(&catalogue), Some(before));
    assert!(
        catalogue
            .installation(elsewhere, &plugin())
            .expect("records")
            .expect("installed")
            .grant
            .capabilities()
            .is_empty()
    );
}

#[tokio::test]
async fn a_shared_seed_raises_the_format_only_with_its_first_package_decision() {
    let home = tempfile::tempdir().expect("a directory");
    let bundle = seed_bundle(&adapter(home.path()).await);
    let mut catalogue = shared_store(home.path());
    let db = rusqlite::Connection::open(
        catalogue
            .root()
            .join(kr_plugin_catalogue::db::DATABASE_FILE),
    )
    .expect("opens");
    db.execute_batch(
        "CREATE TRIGGER refuse_decision AFTER INSERT ON settings
         WHEN NEW.name GLOB 'seed_installed:*' BEGIN SELECT RAISE(ABORT, 'decision refused'); END;",
    )
    .expect("a failed write");
    let outcome = catalogue.seed(&bundle, environment(), budgets()).await;
    assert!(outcome.failure.is_some());
    assert_eq!(outcome.activated, Some(bundle.generation()));
    assert!(installed(&catalogue).is_none());
    assert!(!has_record(&catalogue, "seed_installed:"));
    assert_eq!(recorded_format(home.path()), 2);
    db.execute_batch("DROP TRIGGER refuse_decision")
        .expect("writes work again");
    drop(db);
    drop(catalogue);

    let mut catalogue = shared_store(home.path());
    let outcome = catalogue.seed(&bundle, environment(), budgets()).await;
    assert_eq!(outcome.installed, [plugin()], "{}", outcome.report());
    assert_eq!(
        recorded_format(home.path()),
        3,
        "a scoped installation must exclude older readers"
    );
    let before = records(&catalogue);
    drop(catalogue);
    assert!(
        kr_plugin_catalogue::db::Db::open_as_an_older_release(&home.path().join("catalogue"), 2)
            .is_err()
    );
    assert_eq!(records(&shared_store(home.path())), before);
}

/// An older shared store can retain just one global record after an uninstall.
#[tokio::test]
async fn a_new_tester_root_preserves_unscoped_decisions_in_a_shared_store() {
    let first = tempfile::tempdir().expect("a directory");
    let second = tempfile::tempdir().expect("a directory");
    let old = Generation::build(first.path(), agent_spec(1)).await;
    let new = Generation::build(second.path(), agent_spec(1)).await;
    let elsewhere = EnvironmentId::new(Uuid::from_bytes([1; 16]));
    let key = format!("seed_installed:{}", plugin());
    for value in ["installed", "left"] {
        let home = tempfile::tempdir().expect("a directory");
        let mut catalogue = shared_store(home.path());
        let trust = support::tester_trust_of(&old);
        catalogue.trust_as(trust.clone());
        let bundle = seed_bundle_trusting(&old, trust);
        let outcome = catalogue.seed(&bundle, environment(), budgets()).await;
        assert_eq!(outcome.installed, [plugin()], "{}", outcome.report());
        let path = catalogue
            .root()
            .join(kr_plugin_catalogue::db::DATABASE_FILE);
        drop(catalogue);

        let db = rusqlite::Connection::open(path).expect("opens");
        assert_eq!(
            db.execute(
                "UPDATE settings SET name = ?1, value = ?2 WHERE name GLOB 'seed_installed:*'",
                rusqlite::params![key, value],
            )
            .expect("an older decision"),
            1
        );
        drop(db);

        for generation in [&old, &new, &new] {
            let mut catalogue = shared_store(home.path());
            let trust = support::tester_trust_of(generation);
            catalogue.trust_as(trust.clone());
            let bundle = seed_bundle_trusting(generation, trust);
            let outcome = catalogue.seed(&bundle, elsewhere, budgets()).await;
            assert!(
                outcome.failure.is_none() && outcome.skipped.is_empty(),
                "{}",
                outcome.report()
            );
            assert!(
                outcome.installed.is_empty(),
                "rotation lost the unscoped decision"
            );
            assert!(
                catalogue
                    .installation(elsewhere, &plugin())
                    .expect("records")
                    .is_none()
            );
            assert!(records(&catalogue).contains(&(key.clone(), value.to_owned())));
        }
        assert!(
            !installed(&shared_store(home.path()))
                .expect("still installed")
                .enabled
        );
    }
}

#[tokio::test]
async fn an_unreadable_decision_never_permits_a_new_installation() {
    let home = tempfile::tempdir().expect("a directory");
    let bundle = seed_bundle(&adapter(home.path()).await);
    let mut catalogue = shared_store(home.path());
    catalogue.stop_seed_at(Some(SeedPoint::AfterActivation));
    assert!(
        catalogue
            .seed(&bundle, environment(), budgets())
            .await
            .failure
            .is_some()
    );
    let db = rusqlite::Connection::open(
        catalogue
            .root()
            .join(kr_plugin_catalogue::db::DATABASE_FILE),
    )
    .expect("opens");
    drop(catalogue);
    db.execute(
        "INSERT INTO settings (name, value) VALUES (?1, CAST(X'ff' AS TEXT))",
        [format!("seed_installed:{}", plugin())],
    )
    .expect("a damaged older record");
    drop(db);
    let mut catalogue = shared_store(home.path());
    let outcome = catalogue.seed(&bundle, environment(), budgets()).await;
    assert!(matches!(
        outcome.failure,
        Some(CatalogueError::StorageUnavailable { .. })
    ));
    assert!(installed(&catalogue).is_none());
    assert_eq!(recorded_format(home.path()), 2);
}

/// A shared catalogue keeps an owner's removal across upgrades without blocking another environment.
#[tokio::test]
async fn an_uninstall_before_the_first_seed_survives_restart_and_a_new_tester_root() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let other = tempfile::tempdir().expect("a temporary directory");
    let mine = adapter(other.path()).await;
    let mut catalogue = shared_store(home.path());
    install_from_owner(&mut catalogue, &mine, "mine").await;
    let owner = catalogue.repositories().expect("records")[0].clone();
    assert!(
        !installed(&catalogue)
            .expect("installed")
            .grant
            .capabilities()
            .is_empty()
    );
    catalogue
        .uninstall(environment(), &plugin())
        .expect("removed");
    assert_eq!(
        recorded_format(home.path()),
        3,
        "a scoped removal requires format three"
    );
    assert!(
        kr_plugin_catalogue::db::Db::open_as_an_older_release(&home.path().join("catalogue"), 2)
            .is_err()
    );
    assert!(
        records(&catalogue).contains(&(
            format!("seed_installed:{}:{}", environment(), plugin()),
            "left".to_owned()
        )),
        "a scoped removal commits before any seed"
    );
    drop(catalogue);

    let elsewhere = EnvironmentId::new(Uuid::from_bytes([1; 16]));
    let mut old_installation = None;
    for round in 0..2 {
        let directory = tempfile::tempdir().expect("a temporary directory");
        let generation = Generation::build(directory.path(), agent_spec(1)).await;
        let trust = support::tester_trust_of(&generation);
        let bundle = seed_bundle_trusting(&generation, trust.clone());
        for start in 0..2 {
            let mut catalogue = shared_store(home.path());
            catalogue.trust_as(trust.clone());
            let outcome = catalogue.seed(&bundle, environment(), budgets()).await;
            assert!(outcome.failure.is_none(), "{}", outcome.report());
            assert_eq!(outcome.enrolled, start == 0);
            if start == 0 {
                assert_eq!(outcome.activated, Some(bundle.generation()));
            }
            assert!(
                outcome.installed.is_empty(),
                "a later seed respects the scoped removal"
            );
            assert!(outcome.skipped.is_empty(), "{}", outcome.report());
            assert!(installed(&catalogue).is_none(), "the uninstall stays");
            assert!(catalogue.repositories().expect("records").contains(&owner));
            if round == 0 && start == 1 {
                let control = catalogue.seed(&bundle, elsewhere, budgets()).await;
                assert_eq!(
                    control.installed,
                    [plugin()],
                    "another environment still installs"
                );
                let there = catalogue
                    .installation(elsewhere, &plugin())
                    .expect("records")
                    .expect("installed");
                assert!(there.enabled && there.grant.capabilities().is_empty());
                old_installation = Some(there);
            } else if round == 1 {
                let mut expected = old_installation.clone().expect("the old installation");
                expected.enabled = false;
                assert_eq!(
                    catalogue
                        .installation(elsewhere, &plugin())
                        .expect("records"),
                    Some(expected),
                    "the old root is disabled in the other environment"
                );
            }
        }
    }
}

/// The controller's per-plugin decision survives a root change without a receipt to restore it.
#[tokio::test]
async fn a_controller_keeps_the_removal_through_a_tester_root_change() {
    let home = tempfile::tempdir().expect("a directory");
    let other = tempfile::tempdir().expect("a directory");
    let mine = adapter(other.path()).await;
    let open = || {
        Catalogue::open_environment(
            &home.path().join("catalogue"),
            Arc::new(kr_plugin_catalogue::UnboundBroker),
            local(),
            environment(),
            home.path(),
        )
        .expect("the environment's catalogue")
    };
    let mut catalogue = open();
    install_from_owner(&mut catalogue, &mine, "mine").await;
    catalogue
        .uninstall(environment(), &plugin())
        .expect("removed");
    assert_eq!(recorded_format(home.path()), 2);
    let decision = (format!("seed_installed:{}", plugin()), "left".to_owned());
    assert!(records(&catalogue).contains(&decision));
    drop(catalogue);

    let mut previous = None;
    for _ in 0..2 {
        let directory = tempfile::tempdir().expect("a directory");
        let generation = Generation::build(directory.path(), agent_spec(1)).await;
        let trust = support::tester_trust_of(&generation);
        let bundle = seed_bundle_trusting(&generation, trust.clone());
        for start in 0..2 {
            let mut catalogue = open();
            catalogue.trust_as(trust.clone());
            let outcome = catalogue.seed(&bundle, environment(), budgets()).await;
            assert!(outcome.failure.is_none(), "{}", outcome.report());
            assert!(outcome.skipped.is_empty());
            assert_eq!(outcome.enrolled, start == 0);
            let (key, mark) = seeded_record(&catalogue);
            assert_eq!(mark, "tester");
            if start == 0 {
                assert_eq!(outcome.activated, Some(bundle.generation()));
                assert_ne!(previous.as_ref(), Some(&key));
                previous = Some(key);
            } else {
                assert_eq!(previous.as_ref(), Some(&key));
            }
            assert!(
                records(&catalogue).contains(&decision),
                "the new root keeps the controller removal"
            );
            assert!(outcome.installed.is_empty() && installed(&catalogue).is_none());
        }
    }
}

/// A controller cannot remove or seed in a neighbouring environment, even if its rows exist.
#[tokio::test]
async fn another_environment_cannot_be_removed_or_seeded_by_the_controller() {
    let home = tempfile::tempdir().expect("a directory");
    let other = tempfile::tempdir().expect("a directory");
    let mine = adapter(other.path()).await;
    let mut shared = shared_store(home.path());
    install_from_owner(&mut shared, &mine, "mine").await;
    let there = install_elsewhere(&mut shared, &mine).await;
    drop(shared);
    let mut catalogue = Catalogue::open_environment(
        &home.path().join("catalogue"),
        Arc::new(kr_plugin_catalogue::UnboundBroker),
        local(),
        environment(),
        home.path(),
    )
    .expect("opens");
    let generation = Generation::build(home.path(), agent_spec(1)).await;
    let trust = support::tester_trust_of(&generation);
    catalogue.trust_as(trust.clone());
    let bundle = seed_bundle_trusting(&generation, trust);
    let before = catalogue.installations().expect("installations");
    let repositories = catalogue.repositories().expect("repositories");
    let revision = catalogue.admission_revision().expect("revision");
    assert!(
        matches!(
            catalogue.uninstall(there.environment_id, &plugin()),
            Err(CatalogueError::InvalidArgument { .. })
        ),
        "the controller refuses a foreign uninstall"
    );
    let outcome = catalogue
        .seed(&bundle, there.environment_id, budgets())
        .await;
    assert!(
        matches!(
            outcome.failure,
            Some(CatalogueError::InvalidArgument { .. })
        ),
        "the controller refuses a foreign seed"
    );
    assert!(!outcome.committed);
    assert_eq!(catalogue.installations().expect("installations"), before);
    assert_eq!(
        catalogue.repositories().expect("repositories"),
        repositories
    );
    assert_eq!(catalogue.admission_revision().expect("revision"), revision);
    assert!(records(&catalogue).is_empty());
    assert_eq!(recorded_format(home.path()), 2);
}

/// A retained release proves removal only in the absence of a current installation.
#[tokio::test]
async fn an_upgrade_recovers_a_retired_uninstall_but_not_a_replacement() {
    let other = tempfile::tempdir().expect("a temporary directory");
    let mine = adapter(other.path()).await;
    let replacement = tempfile::tempdir().expect("a temporary directory");
    let next = Generation::build(
        replacement.path(),
        GenerationSpec {
            keys: Some(mine.keys()),
            ..adapter_spec(1)
        },
    )
    .await;
    for (removed, fault) in [(true, false), (false, false), (true, true)] {
        let home = tempfile::tempdir().expect("a temporary directory");
        let broker = Arc::new(support::HoldingBroker::default());
        let mut catalogue = Catalogue::with_broker(
            &home.path().join("catalogue"),
            Arc::clone(&broker) as Arc<dyn BrokerBridge>,
            local(),
        )
        .expect("a catalogue");
        install_from_owner(&mut catalogue, &mine, "mine").await;
        let there = install_elsewhere(&mut catalogue, &mine).await;
        broker.hold(vec![live_release(
            &installed(&catalogue).expect("installed"),
        )]);
        if removed {
            catalogue
                .uninstall(environment(), &plugin())
                .expect("removed");
        } else {
            install_from_owner(&mut catalogue, &next, "next").await;
        }
        let before = installed(&catalogue);
        drop(catalogue);
        // The older format retained the live release but no pre-seed decision.
        let db = rusqlite::Connection::open(
            home.path()
                .join("catalogue")
                .join(kr_plugin_catalogue::db::DATABASE_FILE),
        )
        .expect("opens");
        assert_eq!(
            db.query_row("SELECT count(*) FROM retired_releases", [], |row| row
                .get::<_, i64>(0))
                .expect("retirements"),
            1
        );
        db.execute(
            "DELETE FROM settings WHERE name LIKE 'seed_installed:%'",
            [],
        )
        .expect("older records");
        db.pragma_update(None, "user_version", 2)
            .expect("the older format");
        if fault {
            db.execute_batch(
                "CREATE TRIGGER refuse_recovery AFTER INSERT ON settings
                WHEN NEW.name GLOB 'seed_installed:*'
                BEGIN SELECT RAISE(ABORT, 'decision refused'); END;",
            )
            .expect("a failed recovery write");
            assert!(
                matches!(
                    Catalogue::open(&home.path().join("catalogue"), local()),
                    Err(CatalogueError::StorageUnavailable { .. })
                ),
                "the retired decision write failure stops the open"
            );
            assert_eq!(recorded_format(home.path()), 2);
            let count: i64 = db
                .query_row(
                    "SELECT count(*) FROM settings WHERE name GLOB 'seed_installed:*'",
                    [],
                    |row| row.get(0),
                )
                .expect("decisions");
            assert_eq!(count, 0);
            db.execute_batch("DROP TRIGGER refuse_recovery")
                .expect("writes work again");
        }
        drop(db);

        let mut catalogue = shared_store(home.path());
        let key = format!("seed_installed:{}:{}", environment(), plugin());
        assert_eq!(
            records(&catalogue).contains(&(key, "left".to_owned())),
            removed,
            "recover exactly the retired removal"
        );
        assert_eq!(recorded_format(home.path()), if removed { 3 } else { 2 });
        let bundle = seed_bundle(&adapter(home.path()).await);
        let outcome = catalogue.seed(&bundle, environment(), budgets()).await;
        assert!(outcome.failure.is_none(), "{}", outcome.report());
        assert_eq!(outcome.activated, Some(bundle.generation()));
        assert!(outcome.installed.is_empty(), "{}", outcome.report());
        assert!(outcome.skipped.is_empty(), "{}", outcome.report());
        assert_eq!(outcome.left.contains(&plugin()), !removed);
        assert_eq!(installed(&catalogue), before);
        assert_eq!(
            catalogue
                .installation(there.environment_id, &plugin())
                .expect("records"),
            Some(there)
        );
    }
}

/// An installation the owner made before the first seed, from another repository, with a grant and
/// in any state, is left as it is, whatever the seed's bundle carries; and removing it later
/// installs nothing.
#[tokio::test]
async fn an_installation_made_before_the_seed_is_left_as_it_is() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let other = tempfile::tempdir().expect("a temporary directory");
    let mine = adapter(other.path()).await;
    let bundle = seed_bundle(&adapter(home.path()).await);
    let mut catalogue = offline(home.path());
    install_from_owner(&mut catalogue, &mine, "mine").await;
    catalogue
        .set_enabled(environment(), &plugin(), false)
        .await
        .expect("the owner disables it");
    let before = installed(&catalogue).expect("installed");

    for _ in 0..2 {
        let outcome = catalogue.seed(&bundle, environment(), budgets()).await;
        assert!(outcome.failure.is_none(), "{}", outcome.report());
        assert!(outcome.installed.is_empty(), "{}", outcome.report());
    }

    assert_eq!(
        installed(&catalogue).expect("installed"),
        before,
        "release, grant and state"
    );
    assert_eq!(recorded_format(home.path()), 4);
    assert_eq!(
        catalogue
            .setup_history(
                environment(),
                &plugin(),
                &before.enrolment,
                before.package_digest
            )
            .expect("records"),
        None
    );
    assert_eq!(before.repository.as_str(), "mine");
    assert!(!before.enabled);
    catalogue
        .uninstall(environment(), &plugin())
        .expect("the owner removes it");
    let outcome = catalogue.seed(&bundle, environment(), budgets()).await;
    assert!(outcome.installed.is_empty(), "{}", outcome.report());
    assert!(installed(&catalogue).is_none());
}

/// A seed that stopped after its enrolment, before it reached a package the owner had installed,
/// cannot undo the owner's uninstall of it. The uninstall settles the package in its own commit.
#[tokio::test]
async fn an_uninstall_after_a_seed_that_stopped_is_never_undone() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let other = tempfile::tempdir().expect("a temporary directory");
    let mine = Generation::build(other.path(), GenerationSpec::default()).await;
    let bundle = seed_bundle(&adapter(home.path()).await);
    let mut catalogue = offline(home.path());
    let id = kr_plugin_catalogue::RepositoryId::new("mine").expect("an identifier");
    catalogue
        .enrol(
            Enrolment::new(
                id.clone(),
                RepositoryKind::Community,
                mine.metadata_url(),
                mine.targets_url(),
                mine.root_bytes(),
                budgets(),
                CapabilityCeiling::default_ceiling(),
            )
            .expect("an enrolment"),
            true,
        )
        .expect("the owner adopts the root");
    catalogue.sync(&id).await.expect("the owner syncs");
    catalogue
        .install_with(
            &id,
            environment(),
            &plugin(),
            &version(),
            mine.manifest_digest(),
            InstallationGrant::none(),
            None,
            &mut Change::new(&Owner::confirming()),
        )
        .await
        .expect("the owner installs it");

    catalogue.stop_seed_at(Some(SeedPoint::AfterEnrolment));
    let outcome = catalogue.seed(&bundle, environment(), budgets()).await;
    assert!(outcome.failure.is_some(), "the seed was stopped");
    assert!(outcome.enrolled);
    assert!(
        !has_record(&catalogue, "seed_installed:"),
        "nothing of the package is recorded yet"
    );

    catalogue
        .uninstall(environment(), &plugin())
        .expect("the owner uninstalls it");
    catalogue.stop_seed_at(None);
    let outcome = catalogue.seed(&bundle, environment(), budgets()).await;

    assert!(outcome.failure.is_none(), "{}", outcome.report());
    assert!(outcome.installed.is_empty(), "{}", outcome.report());
    assert!(installed(&catalogue).is_none(), "the uninstall stays");
    assert!(has_record(&catalogue, "seed_installed:"));
}

// ---------------------------------------------------------------------------------------------
// Stops and pins
// ---------------------------------------------------------------------------------------------

/// A stop right after the generation is active leaves a state the next start finishes: the
/// package is installed once, from the bundle's bytes.
#[tokio::test]
async fn a_stop_after_activation_is_finished_at_the_next_start() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let bundle = seed_bundle(&adapter(home.path()).await);
    let mut catalogue = offline(home.path());
    catalogue.stop_seed_at(Some(SeedPoint::AfterActivation));

    let outcome = catalogue.seed(&bundle, environment(), budgets()).await;

    assert!(outcome.failure.is_some());
    assert_eq!(outcome.activated, Some(bundle.generation()));
    assert!(installed(&catalogue).is_none());
    assert!(!has_record(&catalogue, "seed_installed:"));

    catalogue.stop_seed_at(None);
    let outcome = catalogue.seed(&bundle, environment(), budgets()).await;

    assert!(outcome.failure.is_none(), "{}", outcome.report());
    assert!(
        outcome.activated.is_none(),
        "the generation is already active"
    );
    assert_eq!(outcome.installed, [plugin()]);
    assert!(installed(&catalogue).expect("installed").enabled);
}

/// A stop between the enrolment and the sync is finished at the next start, which resumes the
/// enrolment the seed made and enrols nothing again.
#[tokio::test]
async fn a_stop_between_the_enrolment_and_the_sync_is_resumed() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let bundle = seed_bundle(&adapter(home.path()).await);
    let mut catalogue = offline(home.path());
    catalogue.stop_seed_at(Some(SeedPoint::AfterEnrolment));
    let outcome = catalogue.seed(&bundle, environment(), budgets()).await;
    assert!(outcome.failure.is_some() && outcome.enrolled);

    catalogue.stop_seed_at(None);
    let outcome = catalogue.seed(&bundle, environment(), budgets()).await;

    assert!(!outcome.enrolled, "{}", outcome.report());
    assert!(outcome.failure.is_none(), "{}", outcome.report());
    assert_eq!(outcome.activated, Some(bundle.generation()));
    assert_eq!(outcome.installed, [plugin()]);
    assert_eq!(catalogue.repositories().expect("records").len(), 1);
}

/// A pin skips the sync only: a bundle of a later generation does not move the generation, the
/// trust checkpoint or the floors, and the package the seed had not reached is still installed.
#[tokio::test]
async fn a_pin_skips_the_sync_and_not_the_installs() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = adapter(home.path()).await;
    let bundle = seed_bundle(&generation);
    let mut catalogue = offline(home.path());
    catalogue.stop_seed_at(Some(SeedPoint::AfterActivation));
    catalogue.seed(&bundle, environment(), budgets()).await;
    let id = kr_plugin_catalogue::RepositoryId::new("official").expect("an identifier");
    catalogue
        .pin(&id, Some(bundle.generation()))
        .expect("the owner pins the generation");
    let active = catalogue.active(&id).expect("records");
    let floors = (catalogue.repository(&id).expect("records"), active);

    // The host is updated to a bundle of the next generation, which the pin holds back.
    generation.rewrite_with(adapter_spec(2)).await;
    let later = seed_bundle(&generation);
    assert!(later.generation() > bundle.generation());
    catalogue.stop_seed_at(None);
    let outcome = catalogue.seed(&later, environment(), budgets()).await;

    assert!(outcome.failure.is_none(), "{}", outcome.report());
    assert!(outcome.activated.is_none(), "{}", outcome.report());
    assert!(
        outcome.choices.iter().any(|note| note.contains("pinned")),
        "{}",
        outcome.report()
    );
    assert_eq!(outcome.installed, [plugin()], "{}", outcome.report());
    assert_eq!(
        (
            catalogue.repository(&id).expect("records"),
            catalogue.active(&id).expect("records")
        ),
        floors,
        "the pinned repository is unchanged"
    );
}

/// A bundle this build does not trust is not seeded, and still serves the payloads an accepted
/// generation of an owner's repository pins by digest: those bytes are checked against the digest
/// and length that generation signed, whatever the bundle's root.
#[tokio::test]
async fn a_bundle_this_build_refuses_still_serves_the_payloads_a_generation_pins() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = adapter(home.path()).await;
    let mut catalogue = offline(home.path());
    let id = kr_plugin_catalogue::RepositoryId::new("mine").expect("an identifier");
    catalogue
        .enrol(
            Enrolment::new(
                id.clone(),
                RepositoryKind::Community,
                generation.metadata_url(),
                generation.targets_url(),
                generation.root_bytes(),
                budgets(),
                CapabilityCeiling::default_ceiling(),
            )
            .expect("an enrolment"),
            true,
        )
        .expect("the owner adopts the root");
    catalogue
        .sync(&id)
        .await
        .expect("the owner's repository syncs");

    // The bundle is one this build refuses: it trusts no root at all.
    let refused = support::seed_bundle_trusting(&generation, SeedTrust::named(Vec::new(), 1, None));
    let outcome = catalogue.seed(&refused, environment(), budgets()).await;
    assert!(
        !outcome.enrolled && outcome.installed.is_empty(),
        "{}",
        outcome.report()
    );

    // The repository is gone from where it was; its payloads are in the bundle.
    std::fs::remove_dir_all(generation.directory().join("targets")).expect("the targets go");
    let digest = catalogue
        .activate_package(
            &id,
            &plugin(),
            &version(),
            kr_plugin_catalogue::FetchReason::ExplicitInstall,
        )
        .await
        .expect("the host's own bytes are what it installs from");
    assert_eq!(digest, refused.packages()[0].manifest.digest);
}

/// The bundled metadata's expiry is reported while the bundled generation is the one in use, and
/// not once a synchronisation has moved the store past it.
#[tokio::test]
async fn expiry_is_reported_only_while_the_bundled_generation_is_in_use() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let expired = Generation::build(
        home.path(),
        GenerationSpec {
            expired: true,
            ..adapter_spec(1)
        },
    )
    .await;
    let bundle = seed_bundle(&expired);
    let mut catalogue = offline(home.path());
    let outcome = catalogue.seed(&bundle, environment(), budgets()).await;
    assert!(
        outcome.expired.is_some(),
        "the control: {}",
        outcome.report()
    );

    // The store is moved past the bundle by a synchronisation from the repository itself.
    let id = kr_plugin_catalogue::RepositoryId::new("official").expect("an identifier");
    let mut official = catalogue
        .repository(&id)
        .expect("records")
        .expect("enrolled");
    official.metadata_url = expired.metadata_url();
    official.targets_url = expired.targets_url();
    catalogue
        .update_enrolment(official, false)
        .expect("the owner points it at a mirror");
    expired.rewrite_with(adapter_spec(2)).await;
    catalogue.sync(&id).await.expect("a fresh generation");

    let outcome = catalogue.seed(&bundle, environment(), budgets()).await;
    assert!(
        outcome.expired.is_none(),
        "the bundle's age says nothing about what the host runs now: {}",
        outcome.report()
    );
}

/// A bundle whose highest root alone has expired is reported expired, as one whose roles have: the
/// update client waives the root's expiry for the bundled generation too, so the host's own reading
/// is what says so.
#[tokio::test]
async fn a_bundle_whose_root_alone_has_expired_is_reported_expired() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = adapter(home.path()).await;
    let control = seed_bundle(&generation);
    assert!(
        control
            .earliest_expiry()
            .is_some_and(|at| at > jiff::Timestamp::now()),
        "the control: nothing in the bundle has expired"
    );
    for name in ["metadata/1.root.json", "metadata/root.json"] {
        let path = generation.directory().join(name);
        let text = std::fs::read_to_string(&path).expect("a root");
        assert!(text.contains("2036-01-01T00:00:00Z"));
        std::fs::write(
            &path,
            text.replace("2036-01-01T00:00:00Z", "2020-01-01T00:00:00Z"),
        )
        .expect("a root");
    }
    let bundle = seed_bundle(&generation);

    assert!(
        bundle
            .earliest_expiry()
            .is_some_and(|at| at < jiff::Timestamp::now()),
        "the root's own expiry is read"
    );
}

/// The seeded repository's provenance is written with the commit that activates a bundled
/// generation, so it names the last bundle a generation was taken from: nothing before the
/// activation, the first bundle's generation after it, and the later bundle's after an update.
#[tokio::test]
async fn the_provenance_names_the_last_bundled_generation_taken() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = adapter(home.path()).await;
    let first = seed_bundle(&generation);
    let mut catalogue = offline(home.path());
    let id = kr_plugin_catalogue::RepositoryId::new("official").expect("an identifier");

    catalogue.stop_seed_at(Some(SeedPoint::AfterEnrolment));
    catalogue.seed(&first, environment(), budgets()).await;
    assert!(
        catalogue.seed_provenance(&id).expect("records").is_none(),
        "an enrolment that has activated nothing names no generation"
    );

    catalogue.stop_seed_at(None);
    catalogue.seed(&first, environment(), budgets()).await;
    let provenance = catalogue
        .seed_provenance(&id)
        .expect("records")
        .expect("recorded with the activation");
    assert_eq!(provenance["generation"], 1);

    generation.rewrite_with(adapter_spec(2)).await;
    let later = seed_bundle(&generation);
    let outcome = catalogue.seed(&later, environment(), budgets()).await;
    assert!(outcome.activated.is_some(), "{}", outcome.report());
    let provenance = catalogue
        .seed_provenance(&id)
        .expect("records")
        .expect("recorded");
    assert_eq!(
        provenance["generation"], 2,
        "the record follows the generation in use"
    );
}

/// A repository pinned with every package recorded is skipped with no commit at all.
#[tokio::test]
async fn a_pinned_repository_with_every_package_recorded_commits_nothing() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let bundle = seed_bundle(&adapter(home.path()).await);
    let mut catalogue = offline(home.path());
    catalogue.seed(&bundle, environment(), budgets()).await;
    let id = kr_plugin_catalogue::RepositoryId::new("official").expect("an identifier");
    catalogue
        .pin(&id, Some(bundle.generation()))
        .expect("the owner pins the generation");
    let revision = catalogue.admission_revision().expect("a revision");
    let before = records(&catalogue);

    let outcome = catalogue.seed(&bundle, environment(), budgets()).await;

    assert!(!outcome.committed, "{}", outcome.report());
    assert!(
        outcome.choices.is_empty(),
        "a pin that holds nothing back is no choice to report: {}",
        outcome.report()
    );
    assert_eq!(records(&catalogue), before);
    assert_eq!(
        catalogue.admission_revision().expect("a revision"),
        revision
    );
}

// ---------------------------------------------------------------------------------------------
// The owner's repositories
// ---------------------------------------------------------------------------------------------

/// The seed never enrols again after the owner removed what it made, and a removal is recorded.
#[tokio::test]
async fn a_removed_seed_enrolment_is_never_enrolled_again() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let bundle = seed_bundle(&adapter(home.path()).await);
    let mut catalogue = offline(home.path());
    catalogue.seed(&bundle, environment(), budgets()).await;
    let id = kr_plugin_catalogue::RepositoryId::new("official").expect("an identifier");
    catalogue
        .remove_repository(&id)
        .expect("the owner removes it");
    assert!(has_record(&catalogue, "removed:"));
    assert!(
        has_record(&catalogue, "seeded:"),
        "the record that it was made stays"
    );
    assert!(
        !has_record(&catalogue, "seed_provenance:"),
        "its provenance goes"
    );

    let outcome = catalogue.seed(&bundle, environment(), budgets()).await;

    assert!(
        !outcome.enrolled && !outcome.committed,
        "{}",
        outcome.report()
    );
    assert!(catalogue.repositories().expect("records").is_empty());
}

/// An enrolment of the owner's own, named `official` with other keys, is untouched, and the seed
/// declines durably; so does one that holds the bundle's root under another name.
#[tokio::test]
async fn an_enrolment_of_the_owners_is_untouched_and_the_seed_declines_durably() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let other = tempfile::tempdir().expect("a temporary directory");
    let mine = adapter(other.path()).await;
    let bundle = seed_bundle(&adapter(home.path()).await);
    let mut catalogue = offline(home.path());
    catalogue
        .enrol(
            Enrolment::new(
                kr_plugin_catalogue::RepositoryId::new("official").expect("an identifier"),
                RepositoryKind::Official,
                mine.metadata_url(),
                mine.targets_url(),
                mine.root_bytes(),
                budgets(),
                CapabilityCeiling::default_ceiling(),
            )
            .expect("an enrolment"),
            true,
        )
        .expect("the owner adopts the root");
    let before = catalogue.repositories().expect("records");

    let outcome = catalogue.seed(&bundle, environment(), budgets()).await;

    assert!(!outcome.enrolled, "{}", outcome.report());
    assert!(outcome.committed, "the decline is the one record it keeps");
    assert_eq!(catalogue.repositories().expect("records"), before);
    assert!(has_record(&catalogue, "declined:"));
    // Declined for good: removing the owner's own does not let the seed in.
    catalogue
        .remove_repository(
            &kr_plugin_catalogue::RepositoryId::new("official").expect("an identifier"),
        )
        .expect("the owner removes it");
    let outcome = catalogue.seed(&bundle, environment(), budgets()).await;
    assert!(
        !outcome.enrolled && !outcome.committed,
        "{}",
        outcome.report()
    );

    // The same root under another name.
    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = adapter(home.path()).await;
    let bundle = seed_bundle(&generation);
    let mut catalogue = offline(home.path());
    catalogue
        .enrol(
            Enrolment::new(
                kr_plugin_catalogue::RepositoryId::new("mirror-of-it").expect("an identifier"),
                RepositoryKind::Mirror,
                generation.metadata_url(),
                generation.targets_url(),
                generation.root_bytes(),
                budgets(),
                CapabilityCeiling::default_ceiling(),
            )
            .expect("an enrolment"),
            true,
        )
        .expect("the owner adopts the root");
    let outcome = catalogue.seed(&bundle, environment(), budgets()).await;
    assert!(!outcome.enrolled, "{}", outcome.report());
    assert!(has_record(&catalogue, "declined:"));
}

// ---------------------------------------------------------------------------------------------
// Time
// ---------------------------------------------------------------------------------------------

/// A bundle whose metadata has expired is activated all the same and reported expired; a later
/// sync, with expiry enforced, refuses expired metadata and takes a fresh generation.
#[tokio::test]
async fn an_expired_seed_is_reported_and_a_fresh_sync_replaces_it() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let expired = Generation::build(
        home.path(),
        GenerationSpec {
            expired: true,
            ..GenerationSpec::default()
        },
    )
    .await;
    let bundle = seed_bundle(&expired);
    let mut catalogue = offline(home.path());

    let outcome = catalogue.seed(&bundle, environment(), budgets()).await;

    assert!(outcome.failure.is_none(), "{}", outcome.report());
    assert!(outcome.expired.is_some(), "{}", outcome.report());
    assert_eq!(outcome.activated, Some(bundle.generation()));
    assert_eq!(outcome.installed, [plugin()]);

    // The same repository, fetched from its own location now: expired metadata is refused, and a
    // fresh generation of the same root is taken.
    let id = kr_plugin_catalogue::RepositoryId::new("official").expect("an identifier");
    let mut official = catalogue
        .repository(&id)
        .expect("records")
        .expect("enrolled");
    official.metadata_url = expired.metadata_url();
    official.targets_url = expired.targets_url();
    catalogue
        .update_enrolment(official, false)
        .expect("the owner points it at a mirror");
    expired.rewrite_expired(2).await;
    let error = catalogue
        .sync(&id)
        .await
        .expect_err("expired metadata is refused");
    assert!(
        matches!(error, CatalogueError::MetadataExpired { .. }),
        "{error}"
    );
    expired
        .rewrite_with(GenerationSpec {
            generation: 3,
            ..GenerationSpec::default()
        })
        .await;
    catalogue
        .sync(&id)
        .await
        .expect("a fresh generation is taken");
}

// ---------------------------------------------------------------------------------------------
// A network that moved on
// ---------------------------------------------------------------------------------------------

/// KR-REQ-11.08: one generation number names one index. A store that holds generation two refuses a
/// repository that publishes other bytes under two, keeps the index it holds and what it installed
/// from it, and takes the same repository once it publishes the change as generation three.
#[tokio::test]
async fn a_store_holding_generation_two_refuses_another_index_under_two_and_takes_three() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = Generation::build(home.path(), adapter_spec(2)).await;
    let bundle = seed_bundle(&generation);
    let mut catalogue = offline(home.path());
    let outcome = catalogue.seed(&bundle, environment(), budgets()).await;
    assert_eq!(
        outcome.activated,
        Some(bundle.generation()),
        "{}",
        outcome.report()
    );
    assert_eq!(bundle.generation().get(), 2);

    let id = kr_plugin_catalogue::RepositoryId::new("official").expect("an identifier");
    let mut official = catalogue
        .repository(&id)
        .expect("records")
        .expect("enrolled");
    official.metadata_url = generation.metadata_url();
    official.targets_url = generation.targets_url();
    catalogue
        .update_enrolment(official, false)
        .expect("the owner points it at a mirror");

    let held = catalogue.index(&id).expect("activated");
    assert_eq!(held.generation.get(), 2);

    // The repository is rebuilt under the number the store holds, with a different package.
    generation
        .rewrite_with(GenerationSpec {
            package_version: "0.2.0".to_owned(),
            ..adapter_spec(2)
        })
        .await;
    let refusal = catalogue
        .sync(&id)
        .await
        .expect_err("other bytes under a number the store holds");
    assert!(
        matches!(refusal, CatalogueError::Untrusted { .. })
            && refusal.to_string().contains("written once"),
        "{refusal}"
    );
    assert_eq!(
        catalogue.index(&id).expect("still active"),
        held,
        "the index the store holds stays in use"
    );
    assert_eq!(
        installed(&catalogue).expect("still installed").version,
        version()
    );

    // The same change published as the next number is taken.
    generation
        .rewrite_with(GenerationSpec {
            package_version: "0.2.0".to_owned(),
            ..adapter_spec(3)
        })
        .await;
    catalogue.sync(&id).await.expect("the next number is taken");
    let taken = catalogue.index(&id).expect("activated");
    assert_eq!(taken.generation.get(), 3);
    assert!(
        taken
            .entries
            .iter()
            .any(|entry| entry.version.to_string() == "0.2.0"),
        "the index taken is the rebuilt one"
    );
}

/// KR-REQ-11.08: a store that holds a generation number leaves a bundle that publishes another index
/// under that number alone, and the outcome says so: the number, the index the store holds and the
/// one the bundle carries, with the repository pinned to that number or not. The same bundle seeded
/// again has nothing to report.
#[tokio::test]
async fn a_bundle_with_another_index_under_a_held_number_is_reported_and_left_alone() {
    for pinned in [false, true] {
        let home = tempfile::tempdir().expect("a temporary directory");
        let generation = Generation::build(home.path(), adapter_spec(2)).await;
        let held_bundle = seed_bundle(&generation);
        let mut catalogue = offline(home.path());
        let first = catalogue.seed(&held_bundle, environment(), budgets()).await;
        assert_eq!(
            first.activated,
            Some(held_bundle.generation()),
            "{}",
            first.report()
        );
        let id = kr_plugin_catalogue::RepositoryId::new("official").expect("an identifier");
        if pinned {
            catalogue
                .pin(&id, Some(held_bundle.generation()))
                .expect("the owner pins the generation");
        }
        let held = catalogue
            .active(&id)
            .expect("records")
            .expect("the bundle is active");

        let again = catalogue.seed(&held_bundle, environment(), budgets()).await;
        assert!(
            again.notes.is_empty(),
            "the bundle the store holds has nothing to report: {}",
            again.report()
        );

        // The repository publishes a different index under the number the store holds.
        generation
            .rewrite_with(GenerationSpec {
                package_version: "0.2.0".to_owned(),
                ..adapter_spec(2)
            })
            .await;
        let other = seed_bundle(&generation);
        assert_eq!(other.generation(), held_bundle.generation());
        // The digest a store names the index by is the one of its canonical rendering.
        let index: kr_plugin_sdk::catalogue::CatalogueIndex = serde_json::from_slice(
            other
                .file("targets/index.json")
                .expect("the bundle carries its index"),
        )
        .expect("an index");
        let other_digest =
            PayloadDigest::of(index.canonical_json().expect("it renders").as_bytes());
        assert_eq!(other_digest, other.index_digest());
        assert_ne!(other_digest, held.index_digest);

        let outcome = catalogue.seed(&other, environment(), budgets()).await;
        assert!(outcome.activated.is_none(), "{}", outcome.report());
        assert_eq!(
            outcome.notes.len(),
            1,
            "pinned: {pinned}: {}",
            outcome.report()
        );
        let note = &outcome.notes[0];
        assert!(
            note.contains("generation 2")
                && note.contains(&held.index_digest.to_string())
                && note.contains(&other_digest.to_string()),
            "pinned: {pinned}: {note}"
        );
        assert_eq!(
            catalogue.active(&id).expect("records"),
            Some(held),
            "the index the store holds stays in use"
        );
    }
}

/// Marks the release revoked, as a later generation publishes it.
fn revoked(entry: &mut kr_plugin_sdk::catalogue::IndexEntry) {
    entry.revocation =
        kr_protocol::scalars::Nullable(Some(kr_plugin_sdk::catalogue::RevocationRecord {
            reason: kr_plugin_sdk::catalogue::RevocationReason::Vulnerable,
            revoked_at: kr_plugin_sdk::scalars::TimestampMs::new(1_760_000_100_000),
            statement: kr_plugin_sdk::text::Summary::new("Replaced by a later release")
                .expect("a valid statement"),
        }));
}

/// A store a network sync moved past the bundle finishes the packages the seed had not reached,
/// from the active index and the bundle's bytes; an index that no longer lists the package, or
/// lists it revoked, skips it with a reason and records nothing, so a later index that lists it is
/// taken. An index that lists it at another digest is skipped the same way, and is not reached
/// here: the bundle holds no bytes for any other digest, so the later guard in the fetch refuses
/// it too.
#[tokio::test]
async fn a_store_moved_past_the_bundle_finishes_what_it_can() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = adapter(home.path()).await;
    let bundle = seed_bundle(&generation);
    let mut catalogue = offline(home.path());
    catalogue.stop_seed_at(Some(SeedPoint::AfterActivation));
    catalogue.seed(&bundle, environment(), budgets()).await;
    catalogue.stop_seed_at(None);
    let id = kr_plugin_catalogue::RepositoryId::new("official").expect("an identifier");
    let mut official = catalogue
        .repository(&id)
        .expect("records")
        .expect("enrolled");
    official.metadata_url = generation.metadata_url();
    official.targets_url = generation.targets_url();
    catalogue
        .update_enrolment(official, false)
        .expect("the owner points it at a mirror");

    // The network moves on to a generation that no longer lists the package.
    generation
        .rewrite_with(GenerationSpec {
            generation: 2,
            package_version: "0.2.0".to_owned(),
            ..GenerationSpec::default()
        })
        .await;
    catalogue.sync(&id).await.expect("the network moved on");
    let outcome = catalogue.seed(&bundle, environment(), budgets()).await;
    assert!(outcome.installed.is_empty(), "{}", outcome.report());
    assert_eq!(outcome.skipped.len(), 1, "{}", outcome.report());
    assert!(
        !has_record(&catalogue, "seed_installed:"),
        "nothing is recorded for a skip"
    );

    // A generation lists it revoked: the release is skipped with the reason, nothing is recorded
    // and nothing is installed.
    generation
        .rewrite_with(GenerationSpec {
            generation: 3,
            edit_entry: Some(revoked),
            ..adapter_spec(3)
        })
        .await;
    catalogue
        .sync(&id)
        .await
        .expect("a generation that revokes it");
    let outcome = catalogue.seed(&bundle, environment(), budgets()).await;
    assert!(outcome.installed.is_empty(), "{}", outcome.report());
    assert_eq!(outcome.skipped.len(), 1, "{}", outcome.report());
    assert!(
        outcome.skipped[0].1.contains("revoked"),
        "{}",
        outcome.report()
    );
    assert!(installed(&catalogue).is_none());
    assert!(
        !has_record(&catalogue, "seed_installed:"),
        "nothing is recorded for a revoked release"
    );

    // A later generation lists it again, at the digest the bundle carries, and it is installed
    // from the bundle's bytes with the network unreachable.
    generation.rewrite_with(adapter_spec(4)).await;
    catalogue.sync(&id).await.expect("a later generation");
    let outcome = catalogue.seed(&bundle, environment(), budgets()).await;
    assert_eq!(outcome.installed, [plugin()], "{}", outcome.report());
    assert!(outcome.activated.is_none(), "the sync is not repeated");
}

// ---------------------------------------------------------------------------------------------
// Nothing is evicted for what cannot arrive
// ---------------------------------------------------------------------------------------------

/// A host that cannot reach its repository is told so before it has made room for a package it
/// could not fetch: what was cached and is protected by nothing is still there.
#[tokio::test]
async fn nothing_is_evicted_for_a_package_that_cannot_arrive() {
    use kr_plugin_sdk::digest::PayloadDigest;
    use kr_protocol::scalars::U64;

    let home = tempfile::tempdir().expect("a temporary directory");
    // A release the index lists and the bundle does not carry: only a network could supply it, and
    // it is large enough that fetching it would mean making room.
    let mut other = support::synthetic_index(1).entries.remove(0);
    other.plugin_id = plugin();
    other.plugin_name = kr_plugin_sdk::ids::PluginName::new("example-declarative").expect("a name");
    other.version = PackageVersion::parse("9.9.9").expect("a version");
    let mut total = other.manifest_size_bytes.get();
    for payload in &mut other.payloads {
        payload.digest = PayloadDigest::of(payload.path.as_str().as_bytes());
        payload.size_bytes = U64::new(4_000);
        total += 4_000;
    }
    other.total_size_bytes = U64::new(total);
    // What the release consists of, by digest and length.
    let mut consists_of = vec![(other.manifest_digest, other.manifest_size_bytes.get())];
    consists_of.extend(
        other
            .payloads
            .iter()
            .map(|payload| (payload.digest, payload.size_bytes.get())),
    );
    let generation = Generation::build(
        home.path(),
        GenerationSpec {
            listed_only: vec![other],
            ..GenerationSpec::default()
        },
    )
    .await;
    let bundle = seed_bundle(&generation);
    // What the seed caches for the bundled package, measured on a catalogue of its own.
    let measured_home = tempfile::tempdir().expect("a temporary directory");
    let mut measured = offline(measured_home.path());
    measured.seed(&bundle, environment(), budgets()).await;
    let measured_id = kr_plugin_catalogue::RepositoryId::new("official").expect("an identifier");
    let seeded_bytes: u64 = measured
        .store(&measured_id)
        .expect("a store")
        .cached_payloads()
        .expect("a readable store")
        .values()
        .sum();
    assert!(
        seeded_bytes > 0,
        "the control: the seed cached its payloads"
    );

    let mut catalogue = offline(home.path());
    let mut tight = budgets();
    // An installation counts what it stages beside what it caches, so twice what the seed caches
    // is what it needs; a little more than that leaves no room for another package.
    tight.payload_cache_bytes = U64::new(seeded_bytes * 2 + 1_000);
    let outcome = catalogue.seed(&bundle, environment(), tight).await;
    assert!(
        installed(&catalogue).is_some(),
        "the control: the bundled package was installed: {}",
        outcome.report()
    );
    let id = kr_plugin_catalogue::RepositoryId::new("official").expect("an identifier");
    let store = catalogue.store(&id).expect("a store");
    // The package is uninstalled, so what it cached is protected by nothing.
    catalogue
        .uninstall(environment(), &plugin())
        .expect("the owner uninstalls it");
    let held_before = store.cached_payloads().expect("a readable store");
    assert!(!held_before.is_empty());

    let error = catalogue
        .activate_package(
            &id,
            &plugin(),
            &PackageVersion::parse("9.9.9").expect("a version"),
            kr_plugin_catalogue::FetchReason::ExplicitInstall,
        )
        .await
        .expect_err("the repository cannot be reached");

    assert!(
        matches!(error, CatalogueError::UnavailableOffline { .. }),
        "{error}"
    );
    assert_eq!(
        store.cached_payloads().expect("a readable store"),
        held_before,
        "nothing was evicted for a package that could not arrive"
    );

    // The same with the release's files cached at the right lengths and with other contents: they
    // are not what their names say, so the release still cannot arrive and nothing is evicted.
    for (digest, length) in &consists_of {
        std::fs::write(store.payload_path(*digest), vec![0u8; *length as usize])
            .expect("a damaged file in the cache");
    }
    let held_with_damage = store.cached_payloads().expect("a readable store");
    let error = catalogue
        .activate_package(
            &id,
            &plugin(),
            &PackageVersion::parse("9.9.9").expect("a version"),
            kr_plugin_catalogue::FetchReason::ExplicitInstall,
        )
        .await
        .expect_err("the repository cannot be reached");
    assert!(
        matches!(error, CatalogueError::UnavailableOffline { .. }),
        "{error}"
    );
    assert_eq!(
        store.cached_payloads().expect("a readable store"),
        held_with_damage,
        "damaged files in the cache do not make a package look held, so nothing is evicted"
    );
}

/// A package the host carries is installed again from the host's own bytes when nothing of it is
/// cached and nothing is reachable: the bundle stays with the catalogue after the seed, so an
/// owner's reinstall is not stranded by the cache having been reclaimed.
#[tokio::test]
async fn a_bundled_package_is_installed_again_from_the_host_with_nothing_cached_or_reachable() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let bundle = seed_bundle(&adapter(home.path()).await);
    let mut catalogue = offline(home.path());
    catalogue.seed(&bundle, environment(), budgets()).await;
    let seeded = installed(&catalogue).expect("the seed installed it");
    let id = kr_plugin_catalogue::RepositoryId::new("official").expect("an identifier");
    let store = catalogue.store(&id).expect("a store");
    catalogue
        .uninstall(environment(), &plugin())
        .expect("the owner uninstalls it");
    // Nothing of the package is left but what the repository's metadata says about it.
    let _ = std::fs::remove_dir_all(store.package_dir(seeded.package_digest));
    for digest in store.cached_payloads().expect("a readable store").keys() {
        std::fs::remove_file(store.payload_path(*digest)).expect("the cache is removable");
    }
    assert!(
        store
            .cached_payloads()
            .expect("a readable store")
            .is_empty(),
        "the control: nothing is cached"
    );

    let digest = catalogue
        .activate_package(
            &id,
            &plugin(),
            &version(),
            kr_plugin_catalogue::FetchReason::ExplicitInstall,
        )
        .await
        .expect("the host's own bytes are what it installs from");

    assert_eq!(digest, seeded.package_digest);
}

// ---------------------------------------------------------------------------------------------
// The grant path
// ---------------------------------------------------------------------------------------------

/// `plugin.grant` no longer widens an installation whose release asks for a native bridge: it
/// refuses naming `plugin.install`, which is where the owner is shown the publisher's own words,
/// and narrowing stays.
#[tokio::test]
async fn a_seeded_bridge_is_granted_only_by_installing_it() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = adapter(home.path()).await;
    let bundle = seed_bundle(&generation);
    let mut catalogue = offline(home.path());
    catalogue.seed(&bundle, environment(), budgets()).await;
    let installation = installed(&catalogue).expect("installed");

    for added in [
        PluginCapability::NativeBridgeInstall,
        PluginCapability::TerminalInput,
    ] {
        let error = catalogue
            .set_grant_with(
                environment(),
                &plugin(),
                installation.package_digest,
                InstallationGrant::with([added]),
                &mut Change::new(&Owner::confirming()),
            )
            .expect_err("a widening of a bridge package is refused");
        assert!(
            matches!(error, CatalogueError::GrantRequired { .. }),
            "{error}"
        );
        assert!(error.to_string().contains("plugin.install"), "{error}");
    }
    assert!(
        installed(&catalogue)
            .expect("installed")
            .grant
            .capabilities()
            .is_empty()
    );

    // The install path takes the whole grant, with the owner's confirmation, and then a narrower
    // grant is allowed.
    let id = kr_plugin_catalogue::RepositoryId::new("official").expect("an identifier");
    let all = InstallationGrant::with([
        PluginCapability::TranscriptTail,
        PluginCapability::TerminalInput,
        PluginCapability::NativeBridgeInstall,
    ]);
    let refused = catalogue
        .install_with(
            &id,
            environment(),
            &plugin(),
            &version(),
            installation.package_digest,
            all.clone(),
            None,
            &mut Change::new(&Owner::acting()),
        )
        .await
        .expect_err("without the owner's confirmation it changes nothing");
    assert!(
        matches!(refused, CatalogueError::OwnerConfirmationRequired { .. }),
        "{refused}"
    );
    assert!(
        installed(&catalogue)
            .expect("installed")
            .grant
            .capabilities()
            .is_empty()
    );
    catalogue
        .install_with(
            &id,
            environment(),
            &plugin(),
            &version(),
            installation.package_digest,
            all,
            None,
            &mut Change::new(&Owner::confirming()),
        )
        .await
        .expect("the confirmed install grants it");
    assert_eq!(
        installed(&catalogue)
            .expect("installed")
            .grant
            .capabilities()
            .len(),
        3
    );
    catalogue
        .set_grant_with(
            environment(),
            &plugin(),
            installation.package_digest,
            InstallationGrant::with([PluginCapability::TranscriptTail]),
            &mut Change::new(&Owner::acting()),
        )
        .expect("narrowing stays");
    assert_eq!(
        installed(&catalogue)
            .expect("installed")
            .grant
            .capabilities()
            .len(),
        1
    );
    let _ = (seed_bundle_trusting, KeySet::generate);
}

// ---------------------------------------------------------------------------------------------
// What the seed guards
// ---------------------------------------------------------------------------------------------

/// The identifier of a key set's root key, as the client writes it.
fn root_key_id(keys: &KeySet) -> String {
    keys.root
        .tuf_key()
        .key_id()
        .expect("a key identifier")
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// A resume under a root this build does not trust changes nothing: the enrolment has been moved by
/// the network to a root of other keys, and a bundle of the first root, which this build trusts,
/// neither syncs nor installs.
#[tokio::test]
async fn a_resume_under_a_root_this_build_does_not_trust_changes_nothing() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = adapter(home.path()).await;
    let bundle = seed_bundle(&generation);
    let mut catalogue = offline(home.path());
    catalogue.stop_seed_at(Some(SeedPoint::AfterActivation));
    catalogue.seed(&bundle, environment(), budgets()).await;
    catalogue.stop_seed_at(None);

    // The network rotates the root to keys this build does not trust, and the owner's host follows.
    let id = kr_plugin_catalogue::RepositoryId::new("official").expect("an identifier");
    let mut official = catalogue
        .repository(&id)
        .expect("records")
        .expect("enrolled");
    official.metadata_url = generation.metadata_url();
    official.targets_url = generation.targets_url();
    catalogue
        .update_enrolment(official, false)
        .expect("the owner points it at a mirror");
    generation.rotate_root_to_v2(&KeySet::generate()).await;
    catalogue
        .sync(&id)
        .await
        .expect("the host follows the rotation");
    let moved = catalogue
        .repository(&id)
        .expect("records")
        .expect("enrolled");
    assert_ne!(moved.root, bundle.highest_root());
    let before = (
        records(&catalogue),
        catalogue.admission_revision().expect("a revision"),
    );

    let outcome = catalogue.seed(&bundle, environment(), budgets()).await;

    assert!(
        outcome
            .notes
            .iter()
            .any(|note| note.contains("did not resume")),
        "{}",
        outcome.report()
    );
    assert!(outcome.installed.is_empty() && !outcome.committed);
    assert!(
        installed(&catalogue).is_none(),
        "no install under a root this build does not trust"
    );
    assert_eq!(
        (
            records(&catalogue),
            catalogue.admission_revision().expect("a revision")
        ),
        before
    );
    assert_eq!(catalogue.repository(&id).expect("records"), Some(moved));
}

/// A root the client reaches along a chain is one this build trusts before it is kept: with a
/// first root, an intermediate root of other keys and a last root the client cannot verify, the
/// intermediate root is not kept; where this build trusts it too, it is.
#[tokio::test]
async fn an_intermediate_root_this_build_does_not_trust_is_never_kept() {
    for trusting_the_middle in [false, true] {
        let home = tempfile::tempdir().expect("a temporary directory");
        let generation = adapter(home.path()).await;
        let (second, third) = (KeySet::generate(), KeySet::generate());
        let mut trusted = vec![root_key_id(&generation.keys()), root_key_id(&third)];
        if trusting_the_middle {
            trusted.push(root_key_id(&second));
        }
        let trust = SeedTrust::named(Vec::new(), 1, Some(trusted));
        let first_bundle = seed_bundle_trusting(&generation, trust.clone());
        let mut catalogue = offline(home.path());
        catalogue.stop_seed_at(Some(SeedPoint::AfterActivation));
        catalogue
            .seed(&first_bundle, environment(), budgets())
            .await;
        catalogue.stop_seed_at(None);
        let id = kr_plugin_catalogue::RepositoryId::new("official").expect("an identifier");
        let first_root = catalogue
            .repository(&id)
            .expect("records")
            .expect("enrolled")
            .root;

        // Root 2 is signed by the first keys and its own. Root 3 names the third keys and is signed
        // only by them, so a client that trusts root 2 cannot verify it.
        generation.rotate_root_to_v2(&second).await;
        let second_root = generation.root_bytes_highest();
        generation.rotate_root_to(3, &third, &third, 3).await;
        let later = seed_bundle_trusting(&generation, trust);
        let outcome = catalogue.seed(&later, environment(), budgets()).await;

        assert!(
            outcome.failure.is_some(),
            "the last root cannot be verified: {}",
            outcome.report()
        );
        let kept = catalogue
            .repository(&id)
            .expect("records")
            .expect("enrolled")
            .root;
        let version = |root: &[u8]| {
            serde_json::from_slice::<serde_json::Value>(root).expect("a root")["signed"]["version"]
                .as_u64()
                .expect("a version")
        };
        if trusting_the_middle {
            assert_eq!(
                version(&kept),
                version(&second_root),
                "a root this build trusts is kept on the way"
            );
        } else {
            assert_eq!(
                kept, first_root,
                "an intermediate root this build does not trust is not kept"
            );
        }
    }
}

/// A root that could not start a load, because it does not verify against itself, leaves no record
/// that would hold the store.
#[tokio::test]
async fn a_root_that_cannot_start_a_load_leaves_no_record() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = adapter(home.path()).await;
    for path in [
        generation.directory().join("metadata").join("1.root.json"),
        generation.directory().join("metadata").join("root.json"),
    ] {
        let mut document: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).expect("a root")).expect("a root");
        // A signature that is not the root's own.
        let signature = document["signatures"][0]["sig"]
            .as_str()
            .expect("a signature");
        let mut flipped = signature.to_owned();
        flipped.replace_range(0..1, if flipped.starts_with('0') { "1" } else { "0" });
        document["signatures"][0]["sig"] = serde_json::json!(flipped);
        std::fs::write(&path, serde_json::to_vec(&document).expect("a root")).expect("writable");
    }
    let bundle = seed_bundle(&generation);
    let mut catalogue = offline(home.path());

    let outcome = catalogue.seed(&bundle, environment(), budgets()).await;

    assert!(outcome.failure.is_some(), "{}", outcome.report());
    assert!(!outcome.enrolled);
    assert!(catalogue.repositories().expect("records").is_empty());
    assert!(records(&catalogue).is_empty(), "no record holds the store");
}

/// The first decline commits its record and nothing else: the admission revision does not move.
#[tokio::test]
async fn the_first_decline_moves_no_admission_revision() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let other = tempfile::tempdir().expect("a temporary directory");
    let mine = adapter(other.path()).await;
    let bundle = seed_bundle(&adapter(home.path()).await);
    let mut catalogue = offline(home.path());
    catalogue
        .enrol(
            Enrolment::new(
                kr_plugin_catalogue::RepositoryId::new("official").expect("an identifier"),
                RepositoryKind::Official,
                mine.metadata_url(),
                mine.targets_url(),
                mine.root_bytes(),
                budgets(),
                CapabilityCeiling::default_ceiling(),
            )
            .expect("an enrolment"),
            true,
        )
        .expect("the owner adopts the root");
    let revision = catalogue.admission_revision().expect("a revision");

    let outcome = catalogue.seed(&bundle, environment(), budgets()).await;

    assert!(
        outcome.committed && !outcome.enrolled,
        "{}",
        outcome.report()
    );
    assert_eq!(
        catalogue.admission_revision().expect("a revision"),
        revision
    );
}

/// The seed enrols with the budgets it is given and never a full mirror, which the bundle could not
/// supply.
#[tokio::test]
async fn the_seed_enrols_without_a_mirror_whatever_budgets_say() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let bundle = seed_bundle(&adapter(home.path()).await);
    let mut catalogue = offline(home.path());
    let mut asked = budgets();
    asked.full_offline_mirror = true;
    asked.retained_generations = kr_protocol::scalars::U64::new(3);

    catalogue.seed(&bundle, environment(), asked).await;

    let id = kr_plugin_catalogue::RepositoryId::new("official").expect("an identifier");
    let official = catalogue
        .repository(&id)
        .expect("records")
        .expect("enrolled");
    assert!(!official.budgets.full_offline_mirror);
    assert_eq!(official.budgets.retained_generations.get(), 3);
    assert_eq!(official.ceiling, CapabilityCeiling::default_ceiling());
}

/// The bundle is served at the repository's own addresses, and only what it carries: a file it does
/// not have is absent in the stream, as a 404 is, and a name that leaves its directory is not
/// served.
#[tokio::test]
async fn the_bundle_is_served_at_the_repositorys_addresses_and_nowhere_else() {
    use futures::StreamExt as _;
    use tough::Transport as _;

    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = adapter(home.path()).await;
    let bundle = seed_bundle(&generation);
    let enrolment = Enrolment::new(
        kr_plugin_catalogue::RepositoryId::new("official").expect("an identifier"),
        RepositoryKind::Official,
        url::Url::parse("https://plugins.example.test/metadata").expect("an address"),
        url::Url::parse("https://plugins.example.test/targets/").expect("an address"),
        bundle.highest_root().to_vec(),
        budgets(),
        CapabilityCeiling::default_ceiling(),
    )
    .expect("an enrolment");
    let transport = kr_plugin_catalogue::transport::EmbeddedTransport::new(&bundle, &enrolment);
    let read = |address: &'static str| {
        let transport = transport.clone();
        async move {
            let mut stream = transport
                .fetch(url::Url::parse(address).expect("an address"))
                .await
                .expect("a stream");
            let mut bytes = Vec::new();
            while let Some(chunk) = stream.next().await {
                match chunk {
                    Ok(chunk) => bytes.extend_from_slice(&chunk),
                    Err(error) => return Err(error.kind()),
                }
            }
            Ok(bytes)
        }
    };

    assert_eq!(
        read("https://plugins.example.test/metadata/root.json")
            .await
            .expect("served"),
        bundle.highest_root()
    );
    assert_eq!(
        read("https://plugins.example.test/targets/index.json")
            .await
            .expect("served"),
        bundle.file("targets/index.json").expect("the index")
    );
    for address in [
        "https://plugins.example.test/metadata/9.root.json",
        "https://plugins.example.test/elsewhere/root.json",
        "https://other.example.test/metadata/root.json",
    ] {
        assert_eq!(
            read(address).await.expect_err("not served"),
            tough::TransportErrorKind::FileNotFound,
            "{address}"
        );
    }
}

// ---------------------------------------------------------------------------------------------
// The tester mark
// ---------------------------------------------------------------------------------------------

/// The format the catalogue's database records, read from the file.
fn recorded_format(home: &std::path::Path) -> i64 {
    rusqlite::Connection::open(
        home.join("catalogue")
            .join(kr_plugin_catalogue::db::DATABASE_FILE),
    )
    .expect("the database opens")
    .pragma_query_value(None, "user_version", |row| row.get(0))
    .expect("the format reads")
}

/// The seed's record of the enrolment it made: its key and its value.
fn seeded_record(catalogue: &Catalogue) -> (kr_plugin_catalogue::EnrolmentKey, String) {
    let (name, value) = records(catalogue)
        .into_iter()
        .find(|(name, _)| name.starts_with("seeded:"))
        .expect("the seed's record of its enrolment");
    let key = kr_plugin_catalogue::EnrolmentKey::parse(&name["seeded:".len()..]).expect("a key");
    (key, value)
}

/// A root the build trusts as the tester root is seeded with the mark in the enrolment's own
/// commit, at an address that nobody serves, and the same commit raises the database's format; a
/// root of another set is seeded as before, with no mark and the format it had.
#[tokio::test]
async fn the_seed_writes_the_mark_only_for_a_tester_root() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = adapter(home.path()).await;
    let bundle = seed_bundle_trusting(&generation, support::tester_trust_of(&generation));
    legacy(home.path());
    let mut catalogue = offline(home.path());
    assert_eq!(
        recorded_format(home.path()),
        2,
        "the control: a store with no mark is at the unmarked format"
    );

    let outcome = catalogue.seed(&bundle, environment(), budgets()).await;

    assert!(outcome.failure.is_none(), "{}", outcome.report());
    let (key, value) = seeded_record(&catalogue);
    assert_eq!(value, "tester");
    assert!(catalogue.is_tester_enrolment(&key).expect("records"));
    assert_eq!(
        recorded_format(home.path()),
        3,
        "the mark raises the format"
    );
    let enrolments = catalogue.repositories().expect("records");
    assert_eq!(enrolments.len(), 1);
    assert_eq!(
        enrolments[0].metadata_url.host_str(),
        Some("tester-catalogue.invalid"),
        "an address that can never resolve"
    );
    assert_eq!(
        enrolments[0].targets_url.host_str(),
        Some("tester-catalogue.invalid")
    );
    assert!(installed(&catalogue).is_some(), "the package is installed");

    // The same bundle where the build knows no tester set: not seeded, so no mark and no raise.
    let plain = tempfile::tempdir().expect("a temporary directory");
    legacy(plain.path());
    let mut unmarked = offline(plain.path());
    let release = seed_bundle_trusting(&generation, SeedTrust::named(Vec::new(), 1, None));
    let outcome = unmarked.seed(&release, environment(), budgets()).await;
    assert!(
        outcome
            .notes
            .iter()
            .any(|note| note.contains("did not seed"))
    );
    assert!(!has_record(&unmarked, "seeded:"));
    assert_eq!(recorded_format(plain.path()), 2);

    // And the development lineage, as every store has been seeded until now.
    let development = tempfile::tempdir().expect("a temporary directory");
    legacy(development.path());
    let mut seeded = offline(development.path());
    let outcome = seeded
        .seed(&seed_bundle(&generation), environment(), budgets())
        .await;
    assert!(outcome.failure.is_none(), "{}", outcome.report());
    let (key, value) = seeded_record(&seeded);
    assert_eq!(value, "1", "a seed under another root keeps today's value");
    assert!(!seeded.is_tester_enrolment(&key).expect("records"));
    assert_eq!(recorded_format(development.path()), 2);
    assert!(records(&seeded).contains(&(
        format!("seed_installed:{}", plugin()),
        "installed".to_owned()
    )));
    assert_eq!(
        seeded.repositories().expect("records")[0]
            .metadata_url
            .host_str(),
        Some("plugins.reach.kala.to"),
        "the official address, as before"
    );
}

/// A release from before the mark reads formats up to the one a store with no mark records. It
/// opens a store that holds no mark, and refuses one that holds the mark with the database's own
/// words, leaving it as it was: this build then opens that store again with every record in place.
#[tokio::test]
async fn a_release_from_before_the_mark_refuses_a_marked_store_and_changes_nothing() {
    use kr_plugin_catalogue::db::{Db, UNMARKED_SCHEMA_VERSION};
    let older = |home: &std::path::Path| {
        Db::open_as_an_older_release(&home.join("catalogue"), UNMARKED_SCHEMA_VERSION)
    };
    let scratch = tempfile::tempdir().expect("a temporary directory");
    let generation = adapter(scratch.path()).await;

    let plain = tempfile::tempdir().expect("a temporary directory");
    legacy(plain.path());
    let mut unmarked = offline(plain.path());
    let outcome = unmarked
        .seed(&seed_bundle(&generation), environment(), budgets())
        .await;
    assert!(outcome.failure.is_none(), "{}", outcome.report());
    drop(unmarked);
    assert!(
        older(plain.path()).is_ok(),
        "the control: that release opens a store that holds no mark"
    );

    let marked = tempfile::tempdir().expect("a temporary directory");
    legacy(marked.path());
    let mut catalogue = offline(marked.path());
    let bundle = seed_bundle_trusting(&generation, support::tester_trust_of(&generation));
    let outcome = catalogue.seed(&bundle, environment(), budgets()).await;
    assert!(outcome.failure.is_none(), "{}", outcome.report());
    let before = records(&catalogue);
    drop(catalogue);

    let opened = older(marked.path());
    assert!(
        opened.is_err(),
        "a release from before the mark does not open a store that holds it"
    );
    let said = opened
        .err()
        .map(|error| error.to_string())
        .unwrap_or_default();
    assert!(
        said.contains("records format 3") && said.contains("reads formats 0 to 2"),
        "the refusal names the format the store records and the formats the release reads: {said}"
    );
    assert_eq!(recorded_format(marked.path()), 3, "the format is as it was");
    let reopened = offline(marked.path());
    assert_eq!(records(&reopened), before, "every record is as it was");
    assert!(
        reopened
            .is_tester_enrolment(&seeded_record(&reopened).0)
            .expect("records")
    );
    assert!(installed(&reopened).is_some(), "the installation is kept");
}

/// A package that asks for what an agent's package asks for, the launch of a command integration
/// and the decoding and answering of an agent's approvals among it, is installed by a seed under a
/// tester root with an empty grant. None of the three is effective after the seed or after a
/// restart: the owner's confirmed install is what grants them.
#[tokio::test]
async fn a_tester_seed_grants_no_launch_and_no_approval() {
    let asked = [
        PluginCapability::ApprovalDecode,
        PluginCapability::ApprovalRespond,
        PluginCapability::CommandIntegrationLaunch,
    ];
    let mut spec = adapter_spec(1);
    spec.capabilities.extend(asked);
    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = Generation::build(home.path(), spec).await;
    let trust = support::tester_trust_of(&generation);
    let bundle = seed_bundle_trusting(&generation, trust.clone());
    let none_is_effective = |catalogue: &Catalogue, when: &str| {
        let effective = catalogue
            .effective_capabilities(environment(), &plugin())
            .expect("effective capabilities");
        for capability in asked {
            assert!(
                !effective.contains(&capability),
                "{capability} is not effective {when}"
            );
        }
        assert!(
            effective.contains(&PluginCapability::MetadataMatch),
            "the control: what the default ceiling holds is effective {when}"
        );
        assert!(
            installed(catalogue)
                .expect("installed")
                .grant
                .capabilities()
                .is_empty(),
            "the grant is empty {when}"
        );
    };

    let mut catalogue = offline(home.path());
    catalogue.trust_as(trust.clone());
    let outcome = catalogue.seed(&bundle, environment(), budgets()).await;
    assert!(outcome.failure.is_none(), "{}", outcome.report());
    assert!(
        catalogue
            .is_tester_enrolment(&seeded_record(&catalogue).0)
            .expect("records"),
        "the seed went through the tester root"
    );
    none_is_effective(&catalogue, "after the seed");
    drop(catalogue);

    let mut restarted = offline(home.path());
    restarted.trust_as(trust);
    let outcome = restarted.seed(&bundle, environment(), budgets()).await;
    assert!(outcome.failure.is_none(), "{}", outcome.report());
    none_is_effective(&restarted, "after a restart");
    let digest = generation.manifest_digest();
    assert_eq!(history(&restarted, digest), Some(UntouchedSeed));

    // The owner's confirmed install is the act that grants them, with everything else that the
    // package asks for beyond its repository's ceiling.
    let installation = installed(&restarted).expect("installed");
    let id = restarted.repositories().expect("records")[0].id.clone();
    restarted
        .install_with(
            &id,
            environment(),
            &plugin(),
            &version(),
            installation.package_digest,
            InstallationGrant::with(
                installation
                    .requested
                    .iter()
                    .map(|request| request.capability),
            ),
            None,
            &mut Change::new(&Owner::confirming()),
        )
        .await
        .expect("the confirmed install grants what the package asks for");
    let granted = installed(&restarted).expect("installed").grant;
    for capability in asked {
        assert!(granted.holds(capability), "{capability} is granted");
    }
    assert_eq!(history(&restarted, digest), None);
    restarted
        .set_grant(environment(), &plugin(), InstallationGrant::none())
        .expect("withdraw the grant");
    none_is_effective(&restarted, "after withdrawal");
    assert_eq!(history(&restarted, digest), None);
}

/// The two agents' packages, which are all that a tester catalogue carries.
const AGENT_IDS: [&str; 2] = ["kalareach/codex", "kalareach/claude-code"];

/// The packages of both agents that the committed bundle holds, cut to a bundle of two, are seeded
/// under a tester root named by the committed root's own keys: each package is installed, enabled,
/// with an empty grant, and what is effective for it is the three capabilities that the default
/// ceiling holds and that it asks for, and nothing else; the capability for an upstream action,
/// which both ask for and the ceiling does not hold, is not effective, after the seed, after a
/// restart and after the refused grants. A later grant of the launch is refused as the install's
/// rule, and the owner's confirmed install does grant it.
#[tokio::test]
async fn the_two_agents_seed_with_no_grant_named_trust() {
    let (lock, files) = support::committed_bundle_cut_to(&AGENT_IDS);
    let trust = support::tester_trust_of_files(&files, &AGENT_IDS);
    let bundle = SeedBundle::from_files(lock.as_bytes(), files, trust.clone())
        .expect("the committed bundle, cut to the two agents, is whole");
    let mut held: Vec<String> = bundle
        .packages()
        .iter()
        .map(|package| package.plugin_id.to_string())
        .collect();
    held.sort();
    let mut named: Vec<String> = AGENT_IDS.iter().map(|id| (*id).to_owned()).collect();
    named.sort();
    assert_eq!(
        held, named,
        "the bundle holds the two agents and no other package"
    );

    let agents: Vec<PluginId> = AGENT_IDS
        .iter()
        .map(|id| PluginId::new(*id).expect("a valid plugin identifier"))
        .collect();
    // The complete set that is effective for either package with an empty grant: what it asks for
    // that the default ceiling holds. It is written here and not read from the product.
    let by_the_ceiling = BTreeSet::from([
        PluginCapability::MetadataMatch,
        PluginCapability::DeclarativePresentation,
        PluginCapability::BrokerSemanticEvents,
    ]);
    let upstream = PluginCapability::UpstreamAction;
    let none_is_granted = |catalogue: &Catalogue, when: &str| {
        for agent in &agents {
            let installation = catalogue
                .installation(environment(), agent)
                .expect("readable records")
                .unwrap_or_else(|| panic!("{agent} is installed {when}"));
            assert!(installation.enabled, "{agent} is enabled {when}");
            assert!(
                installation.grant.capabilities().is_empty(),
                "the grant of {agent} is empty {when}"
            );
            let effective = catalogue
                .effective_capabilities(environment(), agent)
                .expect("effective capabilities");
            assert_eq!(
                effective, by_the_ceiling,
                "the complete set that is effective for {agent} {when}"
            );
            for capability in &effective {
                assert!(
                    capability.within_default_ceiling(),
                    "{capability} is effective for {agent} {when} and is outside the default ceiling"
                );
            }
            assert!(
                installation
                    .requested
                    .iter()
                    .any(|request| request.capability == upstream),
                "{agent} asks for {upstream}"
            );
            assert!(
                !effective.contains(&upstream),
                "{upstream} is not effective for {agent} {when}"
            );
        }
    };

    let home = tempfile::tempdir().expect("a temporary directory");
    let mut catalogue = offline(home.path());
    catalogue.trust_as(trust.clone());
    let outcome = catalogue.seed(&bundle, environment(), budgets()).await;
    assert!(outcome.failure.is_none(), "{}", outcome.report());
    assert!(
        catalogue
            .is_tester_enrolment(&seeded_record(&catalogue).0)
            .expect("records"),
        "the seed went through the tester root"
    );
    none_is_granted(&catalogue, "after the seed");
    drop(catalogue);

    let mut restarted = offline(home.path());
    restarted.trust_as(trust.clone());
    let outcome = restarted.seed(&bundle, environment(), budgets()).await;
    assert!(outcome.failure.is_none(), "{}", outcome.report());
    none_is_granted(&restarted, "after a restart");

    // Adding the launch to what a seeded installation holds is the install's, with the owner's
    // confirmation of the statement: a later grant is refused, whoever confirms it.
    for agent in &agents {
        let installation = restarted
            .installation(environment(), agent)
            .expect("readable records")
            .expect("installed");
        let error = restarted
            .set_grant_with(
                environment(),
                agent,
                installation.package_digest,
                InstallationGrant::with([PluginCapability::CommandIntegrationLaunch]),
                &mut Change::new(&Owner::confirming()),
            )
            .expect_err("a later grant of the launch is refused");
        // The refusal says why: the install's rule. The same error is given where a package does
        // not ask for the capability at all, so the detail is what tells the two apart.
        match &error {
            CatalogueError::GrantRequired {
                capability,
                requirement,
            } => {
                assert_eq!(
                    *capability,
                    PluginCapability::CommandIntegrationLaunch,
                    "{error}"
                );
                assert!(
                    requirement.starts_with(&format!(
                        "plugin.install of the installed release: {agent} asks for "
                    )),
                    "{error}"
                );
                assert!(!requirement.contains("does not request"), "{error}");
            }
            other => panic!("a later grant of the launch is refused as required, not as {other}"),
        }
    }
    none_is_granted(&restarted, "after the refused grants");

    // The positive control: the owner's confirmed install is the act that does grant the launch,
    // so the refusal above is the install's rule and not a block that nothing lifts.
    let id = restarted.repositories().expect("records")[0].id.clone();
    for agent in &agents {
        let installation = restarted
            .installation(environment(), agent)
            .expect("readable records")
            .expect("installed");
        restarted
            .install_with(
                &id,
                environment(),
                agent,
                &installation.version,
                installation.package_digest,
                InstallationGrant::with(
                    installation
                        .requested
                        .iter()
                        .map(|request| request.capability),
                ),
                None,
                &mut Change::new(&Owner::confirming()),
            )
            .await
            .unwrap_or_else(|error| panic!("the confirmed install of {agent} is made: {error}"));
        let launch = PluginCapability::CommandIntegrationLaunch;
        let after = restarted
            .installation(environment(), agent)
            .expect("readable records")
            .expect("installed");
        assert!(
            after.grant.holds(launch),
            "{launch} is granted to {agent} by the confirmed install"
        );
        assert!(
            restarted
                .effective_capabilities(environment(), agent)
                .expect("effective capabilities")
                .contains(&launch),
            "{launch} is effective for {agent} after the confirmed install"
        );
    }
}

/// The bundle that a build with the feature embeds, the tester bundle, is seeded under the trust
/// that this build commits: the tester root's own key and the pin made from the bundle's index. It
/// holds the two agents and no other package; each is installed, enabled,
/// with an empty grant, and what is effective for it is the three capabilities that the default
/// ceiling holds and that it asks for, and nothing else; the capability for an upstream action, which
/// both ask for and the ceiling does not hold, is not effective, after the seed, after a restart and
/// after the refused grants. A later grant of the launch is refused as the install's rule, and the
/// owner's confirmed install does grant it. Under a pin that names one agent, the seed installs that
/// agent and leaves the other out.
#[cfg(feature = "tester-trust")]
#[tokio::test]
async fn the_committed_tester_bundle_seeds_both_agents_with_no_grant() {
    let trust = SeedTrust::compiled();
    assert!(
        trust.tester().is_some(),
        "a build with the feature knows the tester set"
    );
    let bundle = SeedBundle::embedded().expect("the embedded tester bundle is whole");
    let mut held: Vec<String> = bundle
        .packages()
        .iter()
        .map(|package| package.plugin_id.to_string())
        .collect();
    held.sort();
    let mut named: Vec<String> = AGENT_IDS.iter().map(|id| (*id).to_owned()).collect();
    named.sort();
    assert_eq!(
        held, named,
        "the bundle holds the two agents and no other package"
    );

    let agents: Vec<PluginId> = AGENT_IDS
        .iter()
        .map(|id| PluginId::new(*id).expect("a valid plugin identifier"))
        .collect();
    // The complete set that is effective for either package with an empty grant: what it asks for
    // that the default ceiling holds. It is written here and not read from the product.
    let by_the_ceiling = BTreeSet::from([
        PluginCapability::MetadataMatch,
        PluginCapability::DeclarativePresentation,
        PluginCapability::BrokerSemanticEvents,
    ]);
    let upstream = PluginCapability::UpstreamAction;
    let none_is_granted = |catalogue: &Catalogue, when: &str| {
        for agent in &agents {
            let installation = catalogue
                .installation(environment(), agent)
                .expect("readable records")
                .unwrap_or_else(|| panic!("{agent} is installed {when}"));
            assert!(installation.enabled, "{agent} is enabled {when}");
            assert!(
                installation.grant.capabilities().is_empty(),
                "the grant of {agent} is empty {when}"
            );
            let effective = catalogue
                .effective_capabilities(environment(), agent)
                .expect("effective capabilities");
            assert_eq!(
                effective, by_the_ceiling,
                "the complete set that is effective for {agent} {when}"
            );
            for capability in &effective {
                assert!(
                    capability.within_default_ceiling(),
                    "{capability} is effective for {agent} {when} and is outside the default ceiling"
                );
            }
            assert!(
                installation
                    .requested
                    .iter()
                    .any(|request| request.capability == upstream),
                "{agent} asks for {upstream}"
            );
            assert!(
                !effective.contains(&upstream),
                "{upstream} is not effective for {agent} {when}"
            );
        }
    };

    let home = tempfile::tempdir().expect("a temporary directory");
    let mut catalogue = offline(home.path());
    catalogue.trust_as(trust.clone());
    let outcome = catalogue.seed(&bundle, environment(), budgets()).await;
    assert!(outcome.failure.is_none(), "{}", outcome.report());
    assert!(
        catalogue
            .is_tester_enrolment(&seeded_record(&catalogue).0)
            .expect("records"),
        "the seed went through the tester root"
    );
    let eligible = suggestions(&catalogue);
    assert_eq!(eligible.len(), 1);
    assert_eq!(eligible[0].offer.plugin_id.as_str(), "kalareach/codex");
    assert_eq!(
        eligible[0]
            .offer
            .grant
            .iter()
            .map(String::as_str)
            .collect::<BTreeSet<_>>(),
        BTreeSet::from([
            "upstream.action",
            "command_integration.launch",
            "approval.decode",
            "approval.respond"
        ])
    );
    none_is_granted(&catalogue, "after the seed");
    drop(catalogue);

    let mut restarted = offline(home.path());
    restarted.trust_as(trust.clone());
    let outcome = restarted.seed(&bundle, environment(), budgets()).await;
    assert!(outcome.failure.is_none(), "{}", outcome.report());
    none_is_granted(&restarted, "after a restart");

    // Adding the launch to what a seeded installation holds is the install's, with the owner's
    // confirmation of the statement: a later grant is refused, whoever confirms it.
    for agent in &agents {
        let installation = restarted
            .installation(environment(), agent)
            .expect("readable records")
            .expect("installed");
        let error = restarted
            .set_grant_with(
                environment(),
                agent,
                installation.package_digest,
                InstallationGrant::with([PluginCapability::CommandIntegrationLaunch]),
                &mut Change::new(&Owner::confirming()),
            )
            .expect_err("a later grant of the launch is refused");
        // The refusal says why: the install's rule. The same error is given where a package does
        // not ask for the capability at all, so the detail is what tells the two apart.
        match &error {
            CatalogueError::GrantRequired {
                capability,
                requirement,
            } => {
                assert_eq!(
                    *capability,
                    PluginCapability::CommandIntegrationLaunch,
                    "{error}"
                );
                assert!(
                    requirement.starts_with(&format!(
                        "plugin.install of the installed release: {agent} asks for "
                    )),
                    "{error}"
                );
                assert!(!requirement.contains("does not request"), "{error}");
            }
            other => panic!("a later grant of the launch is refused as required, not as {other}"),
        }
    }
    none_is_granted(&restarted, "after the refused grants");

    // The positive control: the owner's confirmed install is the act that does grant the launch,
    // so the refusal above is the install's rule and not a block that nothing lifts.
    let id = restarted.repositories().expect("records")[0].id.clone();
    for agent in &agents {
        let installation = restarted
            .installation(environment(), agent)
            .expect("readable records")
            .expect("installed");
        restarted
            .install_with(
                &id,
                environment(),
                agent,
                &installation.version,
                installation.package_digest,
                InstallationGrant::with(
                    installation
                        .requested
                        .iter()
                        .map(|request| request.capability),
                ),
                None,
                &mut Change::new(&Owner::confirming()),
            )
            .await
            .unwrap_or_else(|error| panic!("the confirmed install of {agent} is made: {error}"));
        let launch = PluginCapability::CommandIntegrationLaunch;
        let after = restarted
            .installation(environment(), agent)
            .expect("readable records")
            .expect("installed");
        assert!(
            after.grant.holds(launch),
            "{launch} is granted to {agent} by the confirmed install"
        );
        assert!(
            restarted
                .effective_capabilities(environment(), agent)
                .expect("effective capabilities")
                .contains(&launch),
            "{launch} is effective for {agent} after the confirmed install"
        );
    }

    // The seed takes a package only where the build's pin names it: under a pin that names one of
    // the two agents, that one is installed and the other is skipped and is not installed.
    let compiled = trust.tester().expect("the tester set");
    let kept = agents[0].clone();
    let pin = kr_plugin_catalogue::tester::TesterPin::new(
        compiled
            .pin()
            .packages()
            .iter()
            .filter(|package| package.plugin_id == kept)
            .cloned()
            .collect(),
    );
    let narrowed = SeedTrust::compiled().with_tester(kr_plugin_catalogue::tester::TesterSet::new(
        compiled.keys().to_vec(),
        compiled.threshold(),
        pin,
    ));
    let (lock, files) = support::committed_tester_bundle();
    let narrow_bundle = SeedBundle::from_files(lock.as_bytes(), files, narrowed.clone())
        .expect("the committed tester bundle is whole");
    let narrow_home = tempfile::tempdir().expect("a temporary directory");
    let mut narrow = offline(narrow_home.path());
    narrow.trust_as(narrowed);
    let outcome = narrow.seed(&narrow_bundle, environment(), budgets()).await;
    assert!(outcome.failure.is_none(), "{}", outcome.report());
    assert_eq!(
        outcome.installed,
        vec![kept.clone()],
        "only the agent that the pin names is installed"
    );
    for agent in agents.iter().filter(|agent| **agent != kept) {
        assert!(
            narrow
                .installation(environment(), agent)
                .expect("readable records")
                .is_none(),
            "{agent} is not installed under a pin that does not name it"
        );
    }
}

/// A build without the feature compiles no tester key, so the tester bundle that the repository
/// commits is not trusted: seeded under the trust this build commits, nothing is committed, no
/// repository is enrolled, no record is written and neither agent is installed.
#[cfg(not(feature = "tester-trust"))]
#[tokio::test]
async fn a_build_without_the_feature_seeds_nothing_from_the_tester_bundle() {
    let (lock, files) = support::committed_tester_bundle();
    let trust = SeedTrust::compiled();
    assert!(
        trust.tester().is_none(),
        "a build without the feature knows no tester set"
    );
    let bundle = SeedBundle::from_files(lock.as_bytes(), files, trust.clone())
        .expect("the committed tester bundle is whole");
    assert_eq!(
        bundle.packages().len(),
        AGENT_IDS.len(),
        "the bundle holds the two agents"
    );

    let home = tempfile::tempdir().expect("a temporary directory");
    let mut catalogue = offline(home.path());
    catalogue.trust_as(trust.clone());
    let outcome = catalogue.seed(&bundle, environment(), budgets()).await;
    assert!(
        outcome.failure.is_none(),
        "a bundle this build does not trust is declined, and it is no failure"
    );
    assert!(!outcome.committed, "nothing is committed");
    assert!(
        outcome.installed.is_empty(),
        "no package of the tester bundle is installed"
    );
    assert!(
        outcome
            .notes
            .iter()
            .any(|note| note.starts_with("did not seed: ")),
        "the seed says that it did not seed"
    );
    assert!(
        catalogue.repositories().expect("records").is_empty(),
        "no repository is enrolled"
    );
    assert!(records(&catalogue).is_empty(), "no seed record is written");
    for id in AGENT_IDS {
        let agent = PluginId::new(id).expect("a valid plugin identifier");
        assert!(
            catalogue
                .installation(environment(), &agent)
                .expect("readable records")
                .is_none(),
            "{agent} is not installed"
        );
    }
}

/// A package that asks for what an agent's does of the approval and the terminal, and for no
/// native bridge and no launch: the owner's confirmation is then asked for what it holds beyond its
/// repository's ceiling and for nothing that every release has to confirm again.
fn agent_spec(generation: u64) -> GenerationSpec {
    let mut spec = adapter_spec(generation);
    spec.capabilities
        .retain(|capability| *capability != PluginCapability::NativeBridgeInstall);
    spec
}

/// What admission says of the releases of the environment, with these ones held by a worker.
fn release_states(catalogue: &Catalogue, live: &[LiveRelease]) -> Vec<ReleaseState> {
    catalogue
        .admission_plan(environment(), live, &this_host())
        .expect("a plan")
        .releases()
        .to_vec()
}

/// What admission says of the one release that came through `origin`.
fn state_of(states: &[ReleaseState], origin: &ReleaseOrigin) -> ReleaseState {
    let found: Vec<&ReleaseState> = states
        .iter()
        .filter(|state| &state.origin == origin)
        .collect();
    assert_eq!(found.len(), 1, "one state for the release of {origin:?}");
    found[0].clone()
}

/// A release that a worker holds, as the installation describes it.
fn live_release(installation: &Installation) -> LiveRelease {
    LiveRelease {
        plugin_id: installation.plugin_id.clone(),
        publisher_id: installation.publisher_id.clone(),
        version: installation.version.clone(),
        package_digest: installation.package_digest,
        origin: ReleaseOrigin::of(installation),
    }
}

/// A cut that carries a new tester root moves a store seeded under the old one: the old enrolment's
/// installation is disabled and keeps its grants, then the enrolment and the seed's records of it
/// go, then the new root is enrolled and nothing is granted under it. The run is stopped after each
/// step and started again: each restart finds the store where the step left it and goes on.
///
/// Nothing of the old root is honoured after the change. Enabling its installation, which needs no
/// confirmation, gives an empty cap and an end at the next boundary, with the new set and with
/// none; an install from the new root asks every grant again, though the old installation held
/// them; the owner's confirmed install and an enable bring the agent back; and the old root's
/// release, which a worker still holds, keeps an empty cap while the record of its origin stays,
/// which is exactly as long as a release of it does.
#[tokio::test]
async fn a_change_of_tester_root_disables_removes_and_never_carries_a_grant() {
    let first_directory = tempfile::tempdir().expect("a temporary directory");
    let second_directory = tempfile::tempdir().expect("a temporary directory");
    let first = Generation::build(first_directory.path(), agent_spec(1)).await;
    let second = Generation::build(second_directory.path(), agent_spec(1)).await;
    let first_trust = support::tester_trust_of(&first);
    let second_trust = support::tester_trust_of(&second);
    let old_bundle = seed_bundle_trusting(&first, first_trust.clone());
    let new_bundle = seed_bundle_trusting(&second, second_trust.clone());
    let home = tempfile::tempdir().expect("a temporary directory");

    // A store seeded under the first root, whose agent the owner confirmed with grants.
    let mut catalogue = offline(home.path());
    catalogue.trust_as(first_trust);
    let outcome = catalogue.seed(&old_bundle, environment(), budgets()).await;
    assert!(outcome.failure.is_none(), "{}", outcome.report());
    let (old_key, _) = seeded_record(&catalogue);
    let installation = installed(&catalogue).expect("installed");
    let id = catalogue.repositories().expect("records")[0].id.clone();
    let granted = [
        PluginCapability::TranscriptTail,
        PluginCapability::TerminalInput,
    ];
    catalogue
        .install_with(
            &id,
            environment(),
            &plugin(),
            &version(),
            installation.package_digest,
            InstallationGrant::with(granted),
            None,
            &mut Change::new(&Owner::confirming()),
        )
        .await
        .expect("the confirmed install grants it");
    assert_eq!(
        installed(&catalogue)
            .expect("installed")
            .grant
            .capabilities()
            .len(),
        granted.len()
    );
    let before = catalogue.admission_revision().expect("a revision");
    drop(catalogue);

    // First start of the new cut: stopped after the old installation is disabled. A worker's
    // binding is reported live through the broker once a test says so.
    let broker = Arc::new(support::HoldingBroker::default());
    let restart = |stop: Option<SeedPoint>| {
        let mut catalogue = Catalogue::open_environment(
            &home.path().join("catalogue"),
            Arc::clone(&broker) as Arc<dyn BrokerBridge>,
            local(),
            environment(),
            home.path(),
        )
        .expect("a catalogue");
        catalogue.set_fetches_network(false);
        catalogue.trust_as(second_trust.clone());
        catalogue.stop_seed_at(stop);
        catalogue
    };
    let mut catalogue = restart(Some(SeedPoint::AfterTesterRootDisabled));
    let outcome = catalogue.seed(&new_bundle, environment(), budgets()).await;
    assert!(outcome.failure.is_some(), "the run was stopped");
    let disabled = installed(&catalogue).expect("never deleted");
    assert!(!disabled.enabled, "disabled");
    assert_eq!(
        disabled.grant.capabilities().len(),
        granted.len(),
        "its grants are kept"
    );
    assert!(
        catalogue.is_tester_enrolment(&old_key).expect("records"),
        "the enrolment is still there and still marked"
    );
    let after_disabling = catalogue.admission_revision().expect("a revision");
    assert!(after_disabling > before, "the revision rose");
    drop(catalogue);

    // Second start, stopped at the same place: the first step finds nothing left to change.
    let mut catalogue = restart(Some(SeedPoint::AfterTesterRootDisabled));
    let outcome = catalogue.seed(&new_bundle, environment(), budgets()).await;
    assert!(outcome.failure.is_some(), "the run was stopped");
    assert_eq!(
        catalogue.admission_revision().expect("a revision"),
        after_disabling,
        "the first step changed nothing the second time"
    );
    drop(catalogue);

    // Third start: the second step runs, and the run stops again.
    let mut catalogue = restart(Some(SeedPoint::AfterTesterRootRemoved));
    let outcome = catalogue.seed(&new_bundle, environment(), budgets()).await;
    assert!(outcome.failure.is_some(), "the run was stopped");
    assert!(catalogue.repositories().expect("records").is_empty());
    for prefix in ["seeded:", "seed_provenance:", "seed_installed:"] {
        assert!(!has_record(&catalogue, prefix), "{prefix} records go");
    }
    let kept = installed(&catalogue).expect("never deleted");
    assert!(!kept.enabled);
    assert_eq!(
        kept.grant.capabilities().len(),
        granted.len(),
        "its grants are kept"
    );
    assert_eq!(kept.enrolment, old_key, "and still name the old enrolment");
    assert!(
        has_record(&catalogue, "tester_left:"),
        "the old key keeps its tester origin while an installation of it stays"
    );
    drop(catalogue);

    // Fourth start: the new root is enrolled, and the old installation is left as it is.
    let mut catalogue = restart(None);
    let outcome = catalogue.seed(&new_bundle, environment(), budgets()).await;
    assert!(outcome.failure.is_none(), "{}", outcome.report());
    let (new_key, value) = seeded_record(&catalogue);
    assert_ne!(new_key, old_key);
    assert_eq!(recorded_format(home.path()), 4);
    assert_eq!(history(&catalogue, second.manifest_digest()), None);
    assert_eq!(value, "tester");
    assert!(
        !has_record(&catalogue, "removed:"),
        "root replacement is not an owner removal"
    );
    assert_eq!(
        catalogue.repositories().expect("records")[0].root,
        new_bundle.highest_root()
    );
    assert_eq!(outcome.left, [plugin()], "the old installation is left");
    let stayed = installed(&catalogue).expect("never deleted");
    assert!(!stayed.enabled);
    assert_eq!(stayed.enrolment, old_key, "no installation of the new root");
    assert_eq!(stayed.grant.capabilities().len(), granted.len());
    assert_eq!(
        catalogue
            .installations()
            .expect("records")
            .iter()
            .filter(|held| held.enrolment == new_key)
            .count(),
        0,
        "nothing is granted under the new root"
    );

    // And once settled a start changes nothing.
    let revision = catalogue.admission_revision().expect("a revision");
    drop(catalogue);
    let mut catalogue = restart(None);
    let outcome = catalogue.seed(&new_bundle, environment(), budgets()).await;
    assert!(outcome.failure.is_none(), "{}", outcome.report());
    assert!(!outcome.committed, "{}", outcome.report());
    assert_eq!(
        catalogue.admission_revision().expect("a revision"),
        revision
    );

    // Nothing of the old root is honoured. Its installation still holds its grants, and the key of
    // its enrolment keeps its tester origin, so enabling the installation, which needs no
    // confirmation, gives an empty cap and an end at the next boundary, with the new set and with
    // none.
    let old_origin = ReleaseOrigin::of(&installation);
    catalogue
        .set_enabled(environment(), &plugin(), true)
        .await
        .expect("the old installation can be enabled");
    let enabled = installed(&catalogue).expect("never deleted");
    assert!(enabled.enabled, "the control: it is enabled");
    assert_eq!(
        enabled.grant.capabilities().len(),
        granted.len(),
        "the control: it still holds its grants"
    );
    for (trust, build) in [
        (second_trust.clone(), "with the new set"),
        (SeedTrust::named(Vec::new(), 1, None), "with no set"),
    ] {
        catalogue.trust_as(trust);
        let state = state_of(&release_states(&catalogue, &[]), &old_origin);
        assert!(
            state.grant_cap.is_empty(),
            "an empty cap {build}: {state:?}"
        );
        assert!(
            state.ends_at_next_boundary,
            "an end at the next boundary {build}"
        );
    }
    catalogue.trust_as(second_trust.clone());
    catalogue
        .set_enabled(environment(), &plugin(), false)
        .await
        .expect("the old installation is disabled again");

    // The owner's confirmed install from the new root and an enable bring the agent back; the old
    // root's release, which a worker still holds, keeps an empty cap and an end at the next
    // boundary.
    broker.hold(vec![live_release(&installation)]);
    let new_id = catalogue.repositories().expect("records")[0].id.clone();
    let new_digest = catalogue
        .index(&new_id)
        .expect("an activated generation")
        .find(&plugin(), &version())
        .expect("the package")
        .manifest_digest;
    // An install from the new root asks every grant again, though the old installation held them.
    let asked = catalogue
        .install_with(
            &new_id,
            environment(),
            &plugin(),
            &version(),
            new_digest,
            InstallationGrant::with(granted),
            None,
            &mut Change::new(&Owner::acting()),
        )
        .await;
    assert!(
        matches!(asked, Err(CatalogueError::OwnerConfirmationRequired { .. })),
        "a grant the old installation held is asked again: {asked:?}"
    );
    assert_eq!(
        installed(&catalogue).expect("installed").enrolment,
        old_key,
        "nothing was installed"
    );
    catalogue
        .install_with(
            &new_id,
            environment(),
            &plugin(),
            &version(),
            new_digest,
            InstallationGrant::with(granted),
            None,
            &mut Change::new(&Owner::confirming()),
        )
        .await
        .expect("the owner's confirmed install from the new root");
    let replacement = installed(&catalogue).expect("installed");
    assert_eq!(replacement.enrolment, new_key);
    assert!(
        !replacement.enabled,
        "the old installation's disabled state is copied: the agent needs an enable"
    );
    let new_origin = ReleaseOrigin::of(&replacement);
    let held = [live_release(&installation)];
    let states = release_states(&catalogue, &held);
    assert_eq!(states.len(), 2, "the installed release and the held one");
    assert!(state_of(&states, &new_origin).ends_at_next_boundary);
    catalogue
        .set_enabled(environment(), &plugin(), true)
        .await
        .expect("the new installation is enabled");
    let states = release_states(&catalogue, &held);
    let back = state_of(&states, &new_origin);
    assert!(!back.ends_at_next_boundary, "the agent is back");
    for capability in granted {
        assert!(
            back.grant_cap.contains(&capability),
            "{capability} is held again by the owner's confirmed grant"
        );
    }
    let old = state_of(&states, &old_origin);
    assert!(
        old.grant_cap.is_empty(),
        "nothing of the old root is admitted: {old:?}"
    );
    assert!(old.ends_at_next_boundary, "its binding ends");
    assert!(
        has_record(&catalogue, "tester_left:"),
        "the old key keeps its tester origin while a worker holds its release"
    );

    // Once no installation and no release of the old key remains, its record goes.
    broker.hold(Vec::new());
    catalogue
        .set_enabled(environment(), &plugin(), true)
        .await
        .expect("the new installation is enabled again");
    assert!(
        !has_record(&catalogue, "tester_left:"),
        "the record of the old key's origin goes with its last release"
    );
    catalogue
        .remove_repository(&new_id)
        .expect("owner removes the replacement");
    let after = catalogue
        .admissions(environment(), &[], &this_host())
        .expect("admissions");
    assert_eq!(
        after.not_admitted[0].reason,
        kr_plugin_catalogue::NotAdmittedReason::TesterRepositoryRemoved
    );
    assert!(after.releases[0].grant_cap.is_empty() && after.releases[0].ends_at_next_boundary);
}

/// A build without the feature trusts no tester root: nothing compiled here names one. A build
/// with the feature compiles the tester set, which `the_compiled_set_holds_the_root_role_key_alone`
/// shows.
#[cfg(not(feature = "tester-trust"))]
#[test]
fn a_build_compiles_no_tester_key() {
    assert!(SeedTrust::compiled().tester().is_none());
}

fn old_connection(home: &std::path::Path) -> rusqlite::Connection {
    let connection = rusqlite::Connection::open(
        home.join("catalogue")
            .join(kr_plugin_catalogue::db::DATABASE_FILE),
    )
    .expect("the old writer opens");
    connection
        .busy_timeout(std::time::Duration::from_secs(2))
        .expect("bounded wait");
    connection
}

fn history(
    catalogue: &Catalogue,
    digest: PayloadDigest,
) -> Option<kr_plugin_catalogue::db::SetupHistory> {
    catalogue
        .setup_history(
            environment(),
            &plugin(),
            &seeded_record(catalogue).0,
            digest,
        )
        .expect("catalogue reads")
}

#[tokio::test]
async fn setup_history_follows_only_the_first_seed_commit() {
    let home = tempfile::tempdir().expect("a directory");
    let generation = adapter(home.path()).await;
    let bundle = seed_bundle(&generation);
    let digest = generation.manifest_digest();
    let mut catalogue = offline(home.path());
    catalogue.stop_seed_at(Some(SeedPoint::AfterActivation));
    let outcome = catalogue.seed(&bundle, environment(), budgets()).await;
    assert!(outcome.failure.is_some());
    assert_eq!(recorded_format(home.path()), 4);
    assert_eq!(history(&catalogue, digest), Some(NeverInstalled));
    let key = seeded_record(&catalogue).0;
    let other = EnvironmentId::new(Uuid::from_bytes([1; 16]));
    let different = kr_plugin_catalogue::EnrolmentKey::generate().expect("a key");
    let other_plugin = PluginId::new("example/other").expect("a plugin");
    let check_identity = |catalogue: &Catalogue| {
        for (env, id, source, hash) in [
            (other, plugin(), &key, digest),
            (environment(), other_plugin.clone(), &key, digest),
            (environment(), plugin(), &different, digest),
            (
                environment(),
                plugin(),
                &key,
                PayloadDigest::of(b"another release"),
            ),
        ] {
            assert_eq!(
                catalogue
                    .setup_history(env, &id, source, hash)
                    .expect("records"),
                None
            );
        }
    };
    check_identity(&catalogue);
    drop(catalogue);
    assert!(
        kr_plugin_catalogue::db::Db::open_as_an_older_release(&home.path().join("catalogue"), 3)
            .is_err()
    );
    let mut catalogue = offline(home.path());
    let writer = old_connection(home.path());
    catalogue.stop_seed_at(Some(SeedPoint::BeforeInstallCommit));
    let aborted = catalogue.seed(&bundle, environment(), budgets()).await;
    assert!(aborted.installed.is_empty());
    assert!(installed(&catalogue).is_none());
    assert_eq!(history(&catalogue, digest), Some(NeverInstalled));
    catalogue.stop_seed_at(None);
    let outcome = catalogue.seed(&bundle, environment(), budgets()).await;
    assert_eq!(outcome.installed, [plugin()], "{}", outcome.report());
    assert_eq!(history(&catalogue, digest), Some(UntouchedSeed));
    check_identity(&catalogue);
    drop(catalogue);
    let mut catalogue = offline(home.path());
    assert_eq!(history(&catalogue, digest), Some(UntouchedSeed));
    writer
        .execute_batch(
            "CREATE TEMP TABLE other AS SELECT * FROM installations;
        UPDATE other SET environment_id='01010101-0101-0101-0101-010101010101';
        INSERT INTO installations SELECT * FROM other",
        )
        .expect("another environment");
    assert_eq!(history(&catalogue, digest), Some(UntouchedSeed));
    check_identity(&catalogue);
    catalogue
        .set_enabled(environment(), &plugin(), false)
        .await
        .expect("disable");
    catalogue
        .set_enabled(environment(), &plugin(), true)
        .await
        .expect("enable");
    catalogue.seed(&bundle, environment(), budgets()).await;
    assert_eq!(history(&catalogue, digest), None);
}

#[tokio::test]
async fn setup_history_requires_creation_without_a_gap() {
    enum Gap {
        Legacy,
        Cleared,
        Restored,
    }

    let scratch = tempfile::tempdir().expect("a directory");
    let generation = adapter(scratch.path()).await;
    let bundle = seed_bundle(&generation);
    for gap in [Gap::Legacy, Gap::Cleared, Gap::Restored] {
        let home = tempfile::tempdir().expect("a directory");
        let existing = matches!(gap, Gap::Legacy);
        if existing {
            legacy(home.path());
        }
        let mut catalogue = offline(home.path());
        match gap {
            Gap::Legacy => {}
            Gap::Cleared => old_connection(home.path())
                .execute_batch("INSERT INTO settings VALUES ('old','1'); DELETE FROM settings")
                .expect("clear the settings"),
            Gap::Restored => {
                // Only the other connection's commit distinguishes this store from a fresh one.
                let observer = old_connection(home.path());
                let version = || {
                    observer
                        .pragma_query_value(None, "data_version", |row| row.get::<_, i64>(0))
                        .expect("version")
                };
                let settings = || {
                    observer
                        .prepare("SELECT name, value FROM settings ORDER BY name")
                        .expect("settings")
                        .query_map([], |row| {
                            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                        })
                        .expect("query")
                        .collect::<rusqlite::Result<Vec<_>>>()
                        .expect("read settings")
                };
                let before = settings();
                assert!(before.contains(&("setup:pending".to_owned(), environment().to_string())));
                assert!(has_checkpoint(home.path()));
                let original = version();
                old_connection(home.path())
                    .execute_batch(
                        "INSERT INTO settings VALUES ('old','1'); DELETE FROM settings WHERE name='old'",
                    )
                    .expect("restore the original settings");
                assert_ne!(version(), original);
                assert_eq!(settings(), before);
            }
        }
        let outcome = catalogue.seed(&bundle, environment(), budgets()).await;
        assert_eq!(outcome.installed, [plugin()], "{}", outcome.report());
        assert_eq!(recorded_format(home.path()), if existing { 2 } else { 4 });
        assert_eq!(history(&catalogue, generation.manifest_digest()), None);
        catalogue
            .set_enabled(environment(), &plugin(), false)
            .await
            .expect("management still works");
    }
}

#[tokio::test]
async fn setup_history_survives_rollback_but_no_owner_reversal() {
    let scratch = tempfile::tempdir().expect("a directory");
    let generation = adapter(scratch.path()).await;
    let digest = generation.manifest_digest();
    let bundle = seed_bundle(&generation);
    for sql in [
        "UPDATE installations SET enabled=0; UPDATE installations SET enabled=1",
        "UPDATE installations SET plugin_id='another/id'",
        "UPDATE installations SET pinned=1; UPDATE installations SET pinned=0",
        "UPDATE installations SET granted='[1]'; UPDATE installations SET granted='[]'",
        "UPDATE installations SET package_digest='changed'; UPDATE installations SET package_digest=(SELECT package_digest FROM original)",
        "UPDATE enrolments SET root=root",
        "UPDATE enrolments SET pinned_generation=1; UPDATE enrolments SET pinned_generation=NULL",
        "INSERT OR REPLACE INTO enrolments SELECT * FROM enrolments",
        "INSERT OR REPLACE INTO installations SELECT * FROM original",
        "DELETE FROM installations",
        "DELETE FROM enrolments",
    ] {
        let home = tempfile::tempdir().expect("a directory");
        let mut catalogue = offline(home.path());
        let writer = old_connection(home.path());
        writer
            .pragma_update(None, "foreign_keys", false)
            .expect("old writer");
        writer
            .pragma_update(None, "recursive_triggers", false)
            .expect("replacement skips delete triggers");
        let mut statement = writer
            .prepare("UPDATE installations SET enabled=0")
            .expect("prepare before the upgrade");
        let outcome = catalogue.seed(&bundle, environment(), budgets()).await;
        assert_eq!(outcome.installed, [plugin()], "{}", outcome.report());
        assert_eq!(history(&catalogue, digest), Some(UntouchedSeed));
        writer
            .execute_batch(
                "CREATE TEMP TABLE original AS SELECT * FROM installations; BEGIN IMMEDIATE",
            )
            .expect("writer starts");
        assert_eq!(statement.execute([]).expect("old statement"), 1);
        let rival = old_connection(home.path());
        rival
            .busy_timeout(std::time::Duration::ZERO)
            .expect("no wait");
        let blocked = rival
            .execute_batch("DELETE FROM installations")
            .expect_err("one writer");
        assert_eq!(
            blocked.sqlite_error_code(),
            Some(rusqlite::ErrorCode::DatabaseBusy)
        );
        let count = || {
            writer
                .query_row("SELECT count(*) FROM settings WHERE name GLOB 'setup:decision:*' AND value GLOB '1:*'
                    AND (SELECT value FROM settings WHERE name='setup:origin') <> 'retired'", [], |row| {
                    row.get::<_, i64>(0)
                })
                .expect("evidence count")
        };
        assert_eq!(count(), 0);
        assert!(installed(&catalogue).expect("snapshot").enabled);
        writer.execute_batch("ROLLBACK").expect("abort");
        assert_eq!(count(), 1);
        writer.execute_batch(sql).expect("owner writes");
        assert_eq!(count(), 0, "{sql}");
        drop(catalogue);
        let mut catalogue = offline(home.path());
        catalogue.seed(&bundle, environment(), budgets()).await;
        assert_eq!(history(&catalogue, digest), None, "{sql}");
    }
}

#[tokio::test]
async fn setup_history_rejects_damaged_evidence_without_blocking_management() {
    let scratch = tempfile::tempdir().expect("a directory");
    let generation = adapter(scratch.path()).await;
    let bundle = seed_bundle(&generation);
    for sql in [
        "UPDATE setup_history SET seeded=0",
        "UPDATE setup_history SET seeded=7",
        "UPDATE setup_history SET package_digest='bad'",
        "DELETE FROM setup_history",
        "DROP TRIGGER setup_delete",
        "DROP TRIGGER setup_update; CREATE TRIGGER setup_update AFTER UPDATE ON installations BEGIN SELECT 1; END;
         UPDATE installations SET enabled=0; UPDATE installations SET enabled=1",
        "DROP TABLE setup_history",
        "DROP TABLE setup_history; CREATE TABLE setup_history(wrong TEXT)",
        "ALTER TABLE setup_history RENAME TO copy;
         CREATE TABLE setup_history AS SELECT * FROM copy UNION ALL SELECT * FROM copy",
        "DELETE FROM settings WHERE name GLOB 'setup:decision:*'",
        "UPDATE settings SET value='left' WHERE name GLOB 'seed_installed:*'",
        "PRAGMA user_version=3",
    ] {
        let home = tempfile::tempdir().expect("a directory");
        let mut catalogue = offline(home.path());
        catalogue.seed(&bundle, environment(), budgets()).await;
        let digest = generation.manifest_digest();
        assert_eq!(history(&catalogue, digest), Some(UntouchedSeed));
        old_connection(home.path())
            .execute_batch(sql)
            .expect("damage one record");
        assert_eq!(history(&catalogue, digest), None, "{sql}");
        catalogue
            .pin_package(environment(), &plugin(), Some(digest))
            .expect("pin");
        catalogue
            .pin_package(environment(), &plugin(), None)
            .expect("unpin");
        catalogue
            .uninstall(environment(), &plugin())
            .expect("remove");
        assert_eq!(history(&catalogue, digest), None);
    }
}

#[tokio::test]
async fn setup_history_checks_the_installation_against_the_record() {
    let scratch = tempfile::tempdir().expect("a directory");
    let generation = adapter(scratch.path()).await;
    let bundle = seed_bundle(&generation);
    let digest = generation.manifest_digest();
    let mut catalogue = offline(scratch.path());
    catalogue.seed(&bundle, environment(), budgets()).await;
    let writer = old_connection(scratch.path());
    writer
        .execute_batch(
            "CREATE TEMP TABLE snapshot AS SELECT * FROM installations;
         CREATE TEMP TABLE saved AS SELECT * FROM setup_history;
         CREATE TEMP TABLE control AS SELECT * FROM settings WHERE name GLOB 'setup:*'",
        )
        .expect("save the record");
    for sql in [
        "UPDATE installations SET enabled=0",
        "UPDATE installations SET pinned=1",
        "UPDATE installations SET granted='[1]'",
        "UPDATE installations SET repository_id='different'",
        "UPDATE installations SET enrolment_key='different'",
        "UPDATE installations SET package_digest='different'",
        "DELETE FROM installations",
        "UPDATE enrolments SET pinned_generation=1",
    ] {
        assert_eq!(history(&catalogue, digest), Some(UntouchedSeed));
        writer
            .execute_batch("BEGIN IMMEDIATE")
            .expect("hold the catalogue");
        writer.execute_batch(sql).expect("change one field");
        writer
            .execute_batch(
                "INSERT OR REPLACE INTO setup_history SELECT * FROM saved;
            INSERT OR REPLACE INTO settings SELECT * FROM control; COMMIT",
            )
            .expect("stale record");
        assert_eq!(history(&catalogue, digest), None, "{sql}");
        writer
            .execute_batch(
                "DELETE FROM installations;
            INSERT INTO installations SELECT * FROM snapshot;
            UPDATE enrolments SET pinned_generation=NULL;
            INSERT OR REPLACE INTO setup_history SELECT * FROM saved;
            INSERT OR REPLACE INTO settings SELECT * FROM control",
            )
            .expect("restore the control");
    }
}

#[tokio::test]
async fn setup_history_never_returns_after_removal_even_if_the_marker_is_lost() {
    let home = tempfile::tempdir().expect("a directory");
    let generation = adapter(home.path()).await;
    let bundle = seed_bundle(&generation);
    let digest = generation.manifest_digest();
    let mut catalogue = offline(home.path());
    catalogue.seed(&bundle, environment(), budgets()).await;
    assert_eq!(history(&catalogue, digest), Some(UntouchedSeed));
    drop(catalogue);
    let result = Catalogue::open(&home.path().join("catalogue"), local());
    assert!(
        matches!(result, Err(ref error) if error.to_string().contains("environment identity")),
        "{result:?}"
    );
    let mut shared = offline(home.path());
    shared.uninstall(environment(), &plugin()).expect("remove");
    drop(shared);
    assert_eq!(recorded_format(home.path()), 4);
    let writer = old_connection(home.path());
    // A shared writer of an earlier release left the environment-specific marker.
    writer
        .execute(
            "INSERT INTO settings VALUES (?1,'left')",
            [format!("seed_installed:{}:{}", environment(), plugin())],
        )
        .expect("shared marker");
    assert_eq!(
        writer
            .execute(
                "DELETE FROM settings WHERE name = ?1",
                [format!("seed_installed:{}", plugin())],
            )
            .expect("lose the marker"),
        1
    );
    let mut catalogue = offline(home.path());
    assert!(records(&catalogue).contains(&(
        format!("seed_installed:{}:{}", environment(), plugin()),
        "left".to_owned()
    )));
    let outcome = catalogue.seed(&bundle, environment(), budgets()).await;
    assert!(outcome.failure.is_none(), "{}", outcome.report());
    assert!(outcome.installed.is_empty(), "{}", outcome.report());
    assert!(installed(&catalogue).is_none());
    assert_eq!(history(&catalogue, digest), None);
}

#[tokio::test]
async fn an_empty_file_is_not_an_environment_witness() {
    let scratch = tempfile::tempdir().expect("a directory");
    let generation = adapter(scratch.path()).await;
    let bundle = seed_bundle(&generation);
    for kind in [
        "no identity",
        "another identity",
        "removed before format zero",
        "old format",
    ] {
        let home = tempfile::tempdir().expect("a directory");
        let root = home.path().join("catalogue");
        if kind == "removed before format zero" {
            let mut old = Catalogue::open(&root, local()).expect("legacy");
            old.set_fetches_network(false);
            old.seed(&bundle, environment(), budgets()).await;
            old.uninstall(environment(), &plugin()).expect("remove");
            drop(old);
            old_connection(home.path())
                .execute_batch(
                    "DELETE FROM settings; DELETE FROM enrolments;
                DELETE FROM retired_releases; PRAGMA user_version=0",
                )
                .expect("an unstamped catalogue");
        } else if kind == "old format" {
            std::fs::create_dir_all(&root).expect("catalogue directory");
            old_connection(home.path())
                .execute_batch("PRAGMA user_version=2")
                .expect("version");
        }
        if kind != "no identity" {
            allocate(
                home.path(),
                if kind == "another identity" {
                    EnvironmentId::new(Uuid::from_bytes([7; 16]))
                } else {
                    environment()
                },
            );
        }
        let mut catalogue = Catalogue::open_environment(
            &root,
            Arc::new(kr_plugin_catalogue::UnboundBroker),
            local(),
            environment(),
            home.path(),
        )
        .expect("opens");
        catalogue.set_fetches_network(false);
        let outcome = catalogue.seed(&bundle, environment(), budgets()).await;
        assert!(outcome.failure.is_none(), "{kind}: {}", outcome.report());
        assert_eq!(recorded_format(home.path()), 2, "{kind}");
        assert_eq!(
            history(&catalogue, generation.manifest_digest()),
            None,
            "{kind}"
        );
    }
}

#[tokio::test]
async fn older_writers_cannot_restore_history_by_restoring_a_version() {
    let scratch = tempfile::tempdir().expect("a directory");
    let generation = adapter(scratch.path()).await;
    let bundle = seed_bundle(&generation);
    for actual_mark in [false, true] {
        let home = tempfile::tempdir().expect("directory");
        let mut catalogue = offline(home.path());
        let old = old_connection(home.path());
        catalogue.seed(&bundle, environment(), budgets()).await;
        assert_eq!(
            history(&catalogue, generation.manifest_digest()),
            Some(UntouchedSeed)
        );
        if actual_mark {
            old.execute_batch(
                "BEGIN IMMEDIATE;
              INSERT INTO settings VALUES ('seeded:older','tester')
              ON CONFLICT(name) DO UPDATE SET value=excluded.value;
              PRAGMA user_version=3; COMMIT;
              DELETE FROM settings WHERE name='seeded:older'; PRAGMA user_version=4",
            )
            .expect("old tester writer");
        } else {
            old.execute_batch("PRAGMA user_version=3")
                .expect("downgrade");
        }
        drop(catalogue);
        let mut reopened = offline(home.path());
        assert_eq!(recorded_format(home.path()), 4);
        old.execute_batch("PRAGMA user_version=4")
            .expect("restore the number");
        assert_eq!(history(&reopened, generation.manifest_digest()), None);
        reopened
            .uninstall(environment(), &plugin())
            .expect("management still works");
    }
}

#[tokio::test]
async fn an_enrolment_conflict_retires_both_destinations_only_on_success() {
    let scratch = tempfile::tempdir().expect("directory");
    let generation = adapter(scratch.path()).await;
    let bundle = seed_bundle(&generation);
    for conflict in [
        "UPDATE OR REPLACE enrolments SET repository_id='official' WHERE repository_id='other'",
        "UPDATE OR REPLACE enrolments SET enrolment_key=(SELECT value FROM settings WHERE name='setup:key') WHERE repository_id='other'",
        "UPDATE OR REPLACE enrolments SET repository_id='official',enrolment_key=(SELECT value FROM settings WHERE name='setup:key') WHERE repository_id='other'",
        "INSERT OR REPLACE INTO enrolments SELECT 'replacement','official',kind,metadata_url,targets_url,root,budgets,ceiling,NULL,NULL,0 FROM enrolments WHERE repository_id='other'",
        "INSERT OR REPLACE INTO enrolments SELECT (SELECT value FROM settings WHERE name='setup:key'),'third',kind,metadata_url,targets_url,root,budgets,ceiling,NULL,NULL,0 FROM enrolments WHERE repository_id='other'",
    ] {
        let home = tempfile::tempdir().expect("directory");
        let mut catalogue = offline(home.path());
        catalogue.seed(&bundle, environment(), budgets()).await;
        let writer = old_connection(home.path());
        writer.execute_batch("PRAGMA recursive_triggers=OFF; PRAGMA foreign_keys=OFF;
            CREATE TEMP TABLE original AS SELECT * FROM enrolments;
            INSERT INTO enrolments SELECT 'other-key','other',kind,metadata_url,targets_url,root,budgets,ceiling,NULL,NULL,0 FROM original;
            INSERT OR IGNORE INTO enrolments SELECT * FROM original;
            UPDATE OR IGNORE enrolments SET repository_id='official' WHERE repository_id='other';
            INSERT INTO enrolments SELECT * FROM original WHERE true ON CONFLICT DO NOTHING;
            UPDATE enrolments SET active_generation=active_generation WHERE repository_id='other'").expect("unrelated writes");
        assert!(
            writer
                .execute("INSERT INTO enrolments SELECT * FROM original", [])
                .is_err()
        );
        assert_eq!(
            history(&catalogue, generation.manifest_digest()),
            Some(UntouchedSeed)
        );
        writer.execute_batch(conflict).expect("replace");
        let retired: String = writer
            .query_row(
                "SELECT value FROM settings WHERE name='setup:origin'",
                [],
                |row| row.get(0),
            )
            .expect("decision");
        assert_eq!(retired, "retired", "{conflict}");
        assert_eq!(history(&catalogue, generation.manifest_digest()), None);
    }
}

#[tokio::test]
async fn a_decision_outlives_restoration_of_the_history_row() {
    let scratch = tempfile::tempdir().expect("directory");
    let generation = adapter(scratch.path()).await;
    let bundle = seed_bundle(&generation);
    for never in [true, false] {
        let home = tempfile::tempdir().expect("directory");
        let mut catalogue = offline(home.path());
        if never {
            catalogue.stop_seed_at(Some(SeedPoint::AfterActivation));
        }
        catalogue.seed(&bundle, environment(), budgets()).await;
        let writer = old_connection(home.path());
        writer
            .execute_batch("CREATE TEMP TABLE stale AS SELECT * FROM setup_history")
            .expect("save row");
        catalogue.stop_seed_at(None);
        catalogue.seed(&bundle, environment(), budgets()).await;
        if never {
            catalogue
                .uninstall(environment(), &plugin())
                .expect("remove");
            writer
                .execute_batch("DELETE FROM settings WHERE name GLOB 'seed_installed:*'")
                .expect("lose marker");
        } else {
            catalogue
                .pin_package(environment(), &plugin(), Some(generation.manifest_digest()))
                .expect("pin");
            catalogue
                .pin_package(environment(), &plugin(), None)
                .expect("unpin");
        }
        writer
            .execute_batch("INSERT OR REPLACE INTO setup_history SELECT * FROM stale")
            .expect("stale restore");
        if never {
            catalogue.seed(&bundle, environment(), budgets()).await;
        }
        assert_eq!(history(&catalogue, generation.manifest_digest()), None);
    }
}

fn metadata_only(generation: &Generation) -> SeedBundle {
    let (lock, mut files) = seed_files(generation);
    let mut lock: serde_json::Value = serde_json::from_str(&lock).expect("lock");
    lock["packages"] = serde_json::json!([]);
    files.retain(|name, _| !name.starts_with("targets/packages/"));
    SeedBundle::from_files(
        lock.to_string().as_bytes(),
        files,
        seed_bundle(generation).trust().clone(),
    )
    .expect("metadata alone")
}

#[tokio::test]
async fn later_packages_and_releases_require_continuous_tracking() {
    let scratch = tempfile::tempdir().expect("directory");
    let generation = adapter(scratch.path()).await;
    let empty = metadata_only(&generation);
    let bundle = seed_bundle(&generation);
    let mut tracked = Vec::new();
    for first in [&empty, &bundle] {
        let home = tempfile::tempdir().expect("directory");
        let mut catalogue = offline(home.path());
        catalogue.stop_seed_at(Some(SeedPoint::AfterActivation));
        let stopped = catalogue.seed(first, environment(), budgets()).await;
        assert!(
            stopped.enrolled && stopped.activated.is_some(),
            "{}",
            stopped.report()
        );
        tracked.push(home);
    }
    generation
        .rewrite_with(GenerationSpec {
            package_version: "0.2.0".to_owned(),
            ..adapter_spec(2)
        })
        .await;
    let later = seed_bundle(&generation);
    let next = later.packages()[0].manifest.digest;
    assert_ne!(next, generation.manifest_digest());
    for home in tracked {
        let mut catalogue = offline(home.path());
        let outcome = catalogue.seed(&later, environment(), budgets()).await;
        assert_eq!(outcome.installed, [plugin()], "{}", outcome.report());
        assert_eq!(history(&catalogue, next), Some(UntouchedSeed));
        assert_eq!(history(&catalogue, generation.manifest_digest()), None);
    }
}

#[tokio::test]
async fn a_changed_tester_root_retires_an_untouched_seed() {
    let home = tempfile::tempdir().expect("directory");
    let scratch = tempfile::tempdir().expect("directory");
    let first = adapter(home.path()).await;
    let second = adapter(scratch.path()).await;
    let mut catalogue = offline(home.path());
    let first_bundle = seed_bundle_trusting(&first, support::tester_trust_of(&first));
    let second_bundle = seed_bundle_trusting(&second, support::tester_trust_of(&second));
    catalogue.trust_as(first_bundle.trust().clone());
    catalogue
        .seed(&first_bundle, environment(), budgets())
        .await;
    assert_eq!(
        history(&catalogue, first.manifest_digest()),
        Some(UntouchedSeed)
    );
    catalogue.trust_as(second_bundle.trust().clone());
    catalogue.stop_seed_at(Some(SeedPoint::AfterTesterRootDisabled));
    let stopped = catalogue
        .seed(&second_bundle, environment(), budgets())
        .await;
    assert!(stopped.failure.is_some());
    assert_eq!(history(&catalogue, first.manifest_digest()), None);
    catalogue.stop_seed_at(None);
    catalogue
        .seed(&second_bundle, environment(), budgets())
        .await;
    assert_eq!(history(&catalogue, second.manifest_digest()), None);
}

#[tokio::test]
async fn tester_lineage_alone_cannot_grant_standing_or_prevent_removal() {
    let scratch = tempfile::tempdir().expect("directory");
    let generation = Generation::build(scratch.path(), agent_spec(1)).await;
    let bundle = seed_bundle_trusting(&generation, support::tester_trust_of(&generation));
    for damage in [
        "DELETE FROM settings WHERE name GLOB 'seeded:*'",
        "UPDATE settings SET value='1' WHERE name GLOB 'seeded:*'",
        "UPDATE settings SET value=X'ff' WHERE name GLOB 'seeded:*'",
    ] {
        let home = tempfile::tempdir().expect("directory");
        let mut catalogue = offline(home.path());
        catalogue.trust_as(bundle.trust().clone());
        catalogue.seed(&bundle, environment(), budgets()).await;
        let installation = installed(&catalogue).expect("installed");
        let id = &installation.repository;
        let live = live_release(&installation);
        assert!(catalogue.honours_enrolment(id).expect("control"));
        assert!(
            !catalogue
                .settle_tester_standing(&Owner::acting())
                .expect("no change")
        );
        let before = catalogue.admission_revision().expect("revision");
        let writer = old_connection(home.path());
        assert_eq!(writer.execute(damage, []).expect("damage"), 1);
        let settled = catalogue.settle_tester_standing(&Owner::acting());
        assert!(matches!(settled, Ok(true)), "{damage}: {settled:?}");
        assert!(catalogue.admission_revision().expect("revision") > before);
        for trust in [
            bundle.trust().clone(),
            SeedTrust::named(Vec::new(), 1, None),
        ] {
            catalogue.trust_as(trust);
            assert!(!catalogue.honours_enrolment(id).expect("standing"));
            assert!(
                catalogue
                    .is_tester_enrolment(&installation.enrolment)
                    .expect("origin")
            );
            let state = state_of(
                &release_states(&catalogue, std::slice::from_ref(&live)),
                &live.origin,
            );
            assert!(
                state.grant_cap.is_empty() && state.ends_at_next_boundary,
                "{state:?}"
            );
            assert!(matches!(
                catalogue.sync(id).await,
                Err(CatalogueError::Untrusted { .. })
            ));
        }
        catalogue
            .set_enabled(environment(), &plugin(), false)
            .await
            .expect("disable");
        catalogue
            .uninstall(environment(), &plugin())
            .expect("uninstall");
        catalogue.remove_repository(id).expect("remove");
    }
}

#[tokio::test]
async fn malformed_decisions_do_not_stop_the_ordinary_seed() {
    let home = tempfile::tempdir().expect("directory");
    let generation = adapter(home.path()).await;
    let bundle = seed_bundle(&generation);
    let mut catalogue = offline(home.path());
    catalogue.stop_seed_at(Some(SeedPoint::AfterActivation));
    catalogue.seed(&bundle, environment(), budgets()).await;
    let digest = generation.manifest_digest();
    assert_eq!(history(&catalogue, digest), Some(NeverInstalled));
    assert_eq!(
        old_connection(home.path())
            .execute(
                "UPDATE settings SET value=X'ff' WHERE name GLOB 'setup:decision:*'",
                []
            )
            .expect("damage"),
        1
    );
    catalogue.stop_seed_at(None);
    let outcome = catalogue.seed(&bundle, environment(), budgets()).await;
    assert_eq!(outcome.installed, [plugin()], "{}", outcome.report());
    assert_eq!(history(&catalogue, digest), None);
}

#[tokio::test]
async fn an_unmarked_catalogue_must_exclude_every_tester_origin() {
    let home = tempfile::tempdir().expect("directory");
    let generation = adapter(home.path()).await;
    let mut catalogue = offline(home.path());
    catalogue
        .seed(&seed_bundle(&generation), environment(), budgets())
        .await;
    catalogue.trust_as(SeedTrust::named(Vec::new(), 1, None));
    assert!(catalogue.holds_no_tester_standing().expect("records"));
    let writer = old_connection(home.path());
    for name in ["tester_left:removed", "seeded:unknown"] {
        writer
            .execute("INSERT INTO settings VALUES (?1,'unknown')", [name])
            .expect("uncertain origin");
        assert!(!catalogue.holds_no_tester_standing().expect("records"));
        writer
            .execute("DELETE FROM settings WHERE name=?1", [name])
            .expect("restore");
    }
    writer
        .execute_batch("DELETE FROM settings WHERE name='setup:lineage'")
        .expect("missing lineage");
    assert!(!catalogue.holds_no_tester_standing().expect("records"));
}

#[tokio::test]
async fn normal_sync_preserves_only_the_installed_release() {
    let home = tempfile::tempdir().expect("directory");
    let generation = adapter(home.path()).await;
    let mut catalogue = offline(home.path());
    let bundle = seed_bundle(&generation);
    catalogue.seed(&bundle, environment(), budgets()).await;
    let original = generation.manifest_digest();
    generation
        .rewrite_with(GenerationSpec {
            package_version: "0.2.0".to_owned(),
            ..adapter_spec(2)
        })
        .await;
    let later = seed_bundle(&generation);
    let outcome = catalogue.seed(&later, environment(), budgets()).await;
    assert_eq!(
        outcome.activated,
        Some(later.generation()),
        "{}",
        outcome.report()
    );
    assert!(outcome.installed.is_empty());
    assert_eq!(history(&catalogue, original), Some(UntouchedSeed));
    assert_eq!(
        history(&catalogue, later.packages()[0].manifest.digest),
        None
    );
}

#[tokio::test]
async fn damaged_history_cannot_block_a_write_before_the_next_read() {
    let home = tempfile::tempdir().expect("directory");
    let generation = adapter(home.path()).await;
    let mut catalogue = offline(home.path());
    catalogue
        .seed(&seed_bundle(&generation), environment(), budgets())
        .await;
    let writer = old_connection(home.path());
    writer.execute_batch("DROP TRIGGER setup_update;
        CREATE TRIGGER setup_update AFTER UPDATE ON installations BEGIN DELETE FROM setup_history; END;
        DROP TABLE setup_history").expect("old broken dependency");
    let pinned =
        catalogue.pin_package(environment(), &plugin(), Some(generation.manifest_digest()));
    assert!(pinned.is_ok(), "{pinned:?}");
    let retired: String = writer
        .query_row(
            "SELECT value FROM settings WHERE name='setup:origin'",
            [],
            |row| row.get(0),
        )
        .expect("decision");
    assert_eq!(retired, "retired");
    drop(catalogue);
    let mut reopened = offline(home.path());
    assert_eq!(recorded_format(home.path()), 4);
    reopened
        .uninstall(environment(), &plugin())
        .expect("remove");
}

#[tokio::test]
async fn an_old_seed_writer_cannot_hide_a_change_to_the_mark() {
    let scratch = tempfile::tempdir().expect("directory");
    let generation = adapter(scratch.path()).await;
    for sql in [
        "INSERT INTO settings VALUES ('seeded:older','tester')",
        "UPDATE settings SET value='tester' WHERE name GLOB 'seeded:*'",
        "DELETE FROM settings WHERE name GLOB 'seeded:*'",
        "DELETE FROM settings WHERE name GLOB 'setup:decision:*'",
    ] {
        let home = tempfile::tempdir().expect("directory");
        let mut catalogue = offline(home.path());
        let writer = old_connection(home.path());
        catalogue
            .seed(&seed_bundle(&generation), environment(), budgets())
            .await;
        assert_eq!(
            history(&catalogue, generation.manifest_digest()),
            Some(UntouchedSeed)
        );
        writer.execute_batch(sql).expect("marker change");
        let retired: String = writer
            .query_row(
                "SELECT value FROM settings WHERE name='setup:origin'",
                [],
                |row| row.get(0),
            )
            .expect("decision");
        assert_eq!(retired, "retired", "{sql}");
    }
}

fn suggestions(catalogue: &Catalogue) -> Vec<kr_plugin_catalogue::setup::Candidate> {
    let revision = catalogue.admission_revision().expect("revision");
    catalogue
        .discovery(environment(), Some(revision))
        .expect("discovery")
        .candidates
}

#[tokio::test]
async fn setup_and_seed_honour_the_same_scoped_removal() {
    let home = tempfile::tempdir().expect("directory");
    let generation = Generation::build(home.path(), agent_spec(1)).await;
    let bundle = seed_bundle(&generation);
    let mut catalogue = offline(home.path());
    catalogue.trust_as(bundle.trust().clone());
    catalogue.stop_seed_at(Some(SeedPoint::AfterActivation));
    catalogue.seed(&bundle, environment(), budgets()).await;
    let writer = old_connection(home.path());
    let record = |id: EnvironmentId| {
        writer
            .execute(
                "INSERT INTO settings VALUES (?1, 'left')",
                [format!("seed_installed:{id}:{}", plugin())],
            )
            .expect("record a scoped removal");
    };
    record(EnvironmentId::new(Uuid::from_bytes([1; 16])));
    assert_eq!(suggestions(&catalogue).len(), 1);
    record(environment());
    assert!(suggestions(&catalogue).is_empty(), "a removal vetoes setup");

    // Introduce the package after enrolment. Deleting an existing decision
    // would itself retire the origin before the seed could check the marker.
    let empty = metadata_only(&generation);
    for (here, decision) in [
        (false, "left"),
        (true, "left"),
        (false, "installed"),
        (true, "installed"),
    ] {
        let home = tempfile::tempdir().expect("directory");
        let mut catalogue = offline(home.path());
        catalogue.trust_as(bundle.trust().clone());
        catalogue.stop_seed_at(Some(SeedPoint::AfterActivation));
        let first = catalogue.seed(&empty, environment(), budgets()).await;
        assert!(
            first.enrolled && first.activated.is_some(),
            "{}",
            first.report()
        );
        let writer = old_connection(home.path());
        let owner = if here {
            environment()
        } else {
            EnvironmentId::new(Uuid::from_bytes([1; 16]))
        };
        writer
            .execute(
                "INSERT INTO settings VALUES (?1,?2)",
                rusqlite::params![format!("seed_installed:{owner}:{}", plugin()), decision],
            )
            .expect("scoped decision");
        let count = || {
            writer
                .query_row("SELECT count(*) FROM setup_history", [], |row| {
                    row.get::<_, i64>(0)
                })
                .expect("history count")
        };
        assert_eq!(count(), 0);
        assert_eq!(
            writer
                .query_row(
                    "SELECT value FROM settings WHERE name='setup:origin'",
                    [],
                    |row| row.get::<_, String>(0)
                )
                .expect("live origin"),
            environment().to_string()
        );
        catalogue.stop_seed_at(None);
        let outcome = catalogue.seed(&bundle, environment(), budgets()).await;
        assert!(outcome.failure.is_none(), "{}", outcome.report());
        assert!(outcome.skipped.is_empty(), "{}", outcome.report());
        assert_eq!(outcome.installed.is_empty(), here, "{decision}");
        assert_eq!(recorded_format(home.path()), 4);
        assert_eq!(
            count(),
            i64::from(!here),
            "only this environment's {decision} decision prevents new history"
        );
    }
}

#[tokio::test]
async fn setup_uses_the_signed_targets_and_only_the_outstanding_grant() {
    use kr_protocol::agent_programs::SetupPrior;

    let home = tempfile::tempdir().expect("directory");
    let generation = Generation::build(home.path(), agent_spec(1)).await;
    let trust = support::tester_trust_of(&generation);
    let bundle = seed_bundle_trusting(&generation, trust.clone());
    let mut catalogue = offline(home.path());
    catalogue.trust_as(trust.clone());
    catalogue.stop_seed_at(Some(SeedPoint::AfterActivation));
    catalogue.seed(&bundle, environment(), budgets()).await;
    assert!(installed(&catalogue).is_none());
    let check = |catalogue: &Catalogue, prior| {
        let found = suggestions(catalogue);
        assert_eq!(found.len(), 1);
        let candidate = &found[0];
        assert_eq!(candidate.version, version().to_string());
        assert_eq!(
            candidate.digest,
            bundle.packages()[0].manifest.digest.to_string()
        );
        assert_eq!(candidate.offer.plugin_id, plugin());
        assert_eq!(candidate.offer.prior, prior);
        assert_eq!(candidate.offer.grant.len(), 2);
        assert!(candidate.offer.grant.contains(&"terminal.input".to_owned()));
        assert!(
            candidate
                .offer
                .grant
                .contains(&"terminal.transcript_tail".to_owned())
        );
    };
    check(&catalogue, SetupPrior::NeverInstalled);
    catalogue.stop_seed_at(None);
    catalogue.seed(&bundle, environment(), budgets()).await;
    let revision = catalogue.admission_revision().expect("revision");
    let before = records(&catalogue);
    check(&catalogue, SetupPrior::UntouchedSeed);
    assert_eq!(records(&catalogue), before);
    assert_eq!(catalogue.admission_revision().expect("revision"), revision);
    assert!(
        installed(&catalogue)
            .expect("seed")
            .grant
            .capabilities()
            .is_empty()
    );
    for stale in [
        None,
        Some(revision + 1),
        Some(revision.checked_sub(1).expect("seed revision")),
    ] {
        assert!(
            catalogue
                .discovery(environment(), stale)
                .expect("discovery")
                .candidates
                .is_empty()
        );
    }
    catalogue.trust_as(SeedTrust::named(Vec::new(), 1, None));
    assert!(suggestions(&catalogue).is_empty());
    let keys = trust.tester().expect("tester").keys().to_vec();
    catalogue.trust_as(SeedTrust::named(Vec::new(), 1, None).with_tester(
        kr_plugin_catalogue::tester::TesterSet::new(
            keys,
            1,
            kr_plugin_catalogue::tester::TesterPin::new(Vec::new()),
        ),
    ));
    assert!(suggestions(&catalogue).is_empty());
    catalogue.trust_as(trust);
    catalogue
        .set_allowed_adapters(Some(BTreeSet::new()), &Owner::acting())
        .expect("exclude");
    assert!(suggestions(&catalogue).is_empty());
    catalogue
        .set_allowed_adapters(None, &Owner::acting())
        .expect("allow");
    let limits = catalogue.limits_in_force().get();
    let mut small = limits;
    small.package.package_bytes = 1;
    catalogue.limits_in_force().put(small);
    assert!(suggestions(&catalogue).is_empty());
    catalogue.limits_in_force().put(limits);
    let writer = old_connection(home.path());
    for change in [
        "UPDATE accepted_targets SET length = length+1 WHERE target LIKE '%/plugin.json'",
        "UPDATE accepted_targets SET digest = printf('%064d',0) WHERE target LIKE 'packages/%' AND target NOT LIKE '%/plugin.json'",
        "DELETE FROM accepted_targets WHERE target='index.json'",
        "UPDATE accepted_targets SET length=length+1 WHERE target='index.json'",
        "UPDATE accepted_targets SET digest=printf('%064d',0) WHERE target='index.json'",
        "DELETE FROM accepted_targets",
    ] {
        writer
            .execute_batch("CREATE TEMP TABLE saved_targets AS SELECT * FROM accepted_targets")
            .expect("save");
        writer
            .execute_batch(change)
            .expect("damage the accepted targets");
        assert!(suggestions(&catalogue).is_empty(), "{change}");
        writer.execute_batch("DELETE FROM accepted_targets; INSERT INTO accepted_targets SELECT * FROM saved_targets; DROP TABLE saved_targets").expect("restore");
        check(&catalogue, SetupPrior::UntouchedSeed);
    }
    writer.execute_batch("CREATE TEMP TABLE original AS SELECT * FROM installations; CREATE TEMP TABLE evidence AS SELECT * FROM setup_history;
    CREATE TEMP TABLE decisions AS SELECT * FROM settings WHERE name GLOB 'setup:decision:*' ").expect("save");
    let original = installed(&catalogue).expect("seed");
    assert_eq!(original.ceiling, CapabilityCeiling::default_ceiling());
    let widen = r#"UPDATE installations SET ceiling='["terminal.input"]'"#;
    for change in [
        "UPDATE installations SET version='0.2.0'",
        "UPDATE installations SET plugin_name='different'",
        "UPDATE installations SET publisher_id='other'",
        "UPDATE installations SET requested='[]'",
        "UPDATE installations SET payloads='[]'",
        widen,
    ] {
        writer.execute_batch(change).expect("change installation");
        writer
            .execute_batch(
                "INSERT OR REPLACE INTO setup_history SELECT * FROM evidence;
            INSERT OR REPLACE INTO settings SELECT * FROM decisions",
            )
            .expect("restore proof");
        let altered = installed(&catalogue).expect("changed installation");
        assert_ne!(altered, original, "{change}");
        if change == widen {
            assert!(original.ceiling.widens(&altered.ceiling));
            assert!(altered.ceiling.permits(PluginCapability::TerminalInput));
        }
        assert_eq!(
            history(&catalogue, original.package_digest),
            Some(UntouchedSeed),
            "{change}"
        );
        assert!(suggestions(&catalogue).is_empty(), "{change}");
        writer.execute_batch("DELETE FROM installations; INSERT INTO installations SELECT * FROM original; INSERT OR REPLACE INTO setup_history SELECT * FROM evidence;
            INSERT OR REPLACE INTO settings SELECT * FROM decisions").expect("restore control");
        assert_eq!(installed(&catalogue).as_ref(), Some(&original), "{change}");
        check(&catalogue, SetupPrior::UntouchedSeed);
    }
    writer
        .execute_batch(
            "CREATE TEMP TABLE origin AS SELECT * FROM settings WHERE name='setup:origin';
        UPDATE settings SET value='1' WHERE name LIKE 'seeded:%';
        UPDATE settings SET value='1' WHERE name='setup:lineage';
        INSERT OR REPLACE INTO settings SELECT * FROM origin",
        )
        .expect("change origin");
    assert!(suggestions(&catalogue).is_empty());
    writer
        .execute_batch(
            "UPDATE settings SET value='tester' WHERE name LIKE 'seeded:%';
        UPDATE settings SET value='tester' WHERE name='setup:lineage';
        INSERT OR REPLACE INTO settings SELECT * FROM origin",
        )
        .expect("restore tester");
    check(&catalogue, SetupPrior::UntouchedSeed);
    catalogue
        .set_enabled(environment(), &plugin(), false)
        .await
        .expect("disable");
    catalogue
        .set_enabled(environment(), &plugin(), true)
        .await
        .expect("enable");
    assert!(suggestions(&catalogue).is_empty());
}

#[tokio::test]
async fn setup_excludes_native_bridge_grants() {
    let home = tempfile::tempdir().expect("directory");
    let bundle = seed_bundle(&adapter(home.path()).await);
    let mut catalogue = offline(home.path());
    catalogue.trust_as(bundle.trust().clone());
    let outcome = catalogue.seed(&bundle, environment(), budgets()).await;
    assert_eq!(outcome.installed, [plugin()]);
    assert!(suggestions(&catalogue).is_empty());
}

#[tokio::test]
async fn setup_excludes_revoked_unsupported_and_satisfied_releases() {
    use kr_plugin_sdk::matching::{Architecture, OperatingSystem, PlatformSupport};
    let mut revoked_spec = agent_spec(1);
    revoked_spec.edit_entry = Some(revoked);
    let mut unsupported = agent_spec(1);
    unsupported.platforms = Some(vec![PlatformSupport {
        os: if cfg!(windows) {
            OperatingSystem::Linux
        } else {
            OperatingSystem::Windows
        },
        architectures: vec![Architecture::X86_64],
    }]);
    let mut satisfied = agent_spec(1);
    satisfied
        .capabilities
        .retain(|cap| cap.within_default_ceiling());
    for (expected, spec) in [
        (true, agent_spec(1)),
        (false, revoked_spec),
        (false, unsupported),
        (false, satisfied),
    ] {
        let home = tempfile::tempdir().expect("directory");
        let generation = Generation::build(home.path(), spec).await;
        let bundle = seed_bundle(&generation);
        let mut catalogue = offline(home.path());
        catalogue.trust_as(bundle.trust().clone());
        let outcome = catalogue.seed(&bundle, environment(), budgets()).await;
        assert_eq!(
            outcome.activated,
            Some(bundle.generation()),
            "{}",
            outcome.report()
        );
        let candidates = suggestions(&catalogue);
        assert_eq!(candidates.len(), usize::from(expected));
        if expected {
            assert_eq!(
                candidates[0].offer.prior,
                kr_protocol::agent_programs::SetupPrior::UntouchedSeed
            );
            assert_eq!(candidates[0].offer.grant.len(), 2);
        }
    }
}

#[tokio::test]
async fn setup_checks_staging_and_cache_space_together() {
    let scratch = tempfile::tempdir().expect("repository");
    let generation = Generation::build(scratch.path(), agent_spec(1)).await;
    let bundle = seed_bundle(&generation);
    let staged: u64 = bundle.packages()[0]
        .files()
        .iter()
        .map(|file| file.size_bytes.get())
        .sum();
    let mut seen = BTreeSet::new();
    let missing: u64 = bundle.packages()[0]
        .files()
        .iter()
        .filter(|file| seen.insert(file.digest))
        .map(|file| file.size_bytes.get())
        .sum();
    for gap in [0, 1] {
        let home = tempfile::tempdir().expect("store");
        let mut catalogue = offline(home.path());
        catalogue.trust_as(bundle.trust().clone());
        catalogue.stop_seed_at(Some(SeedPoint::AfterActivation));
        let mut tight = budgets();
        tight.payload_cache_bytes = kr_protocol::scalars::U64::new(staged + missing - gap);
        let outcome = catalogue.seed(&bundle, environment(), tight).await;
        assert_eq!(
            outcome.activated,
            Some(bundle.generation()),
            "{}",
            outcome.report()
        );
        let found = suggestions(&catalogue);
        assert_eq!(found.len(), usize::from(gap == 0));
        let store = catalogue
            .store(&kr_plugin_catalogue::RepositoryId::new("official").expect("id"))
            .expect("store");
        let file = &bundle.packages()[0].manifest;
        let bytes = bundle
            .payload(file.digest, file.size_bytes.get())
            .expect("manifest");
        let cache = store.payload_path(file.digest);
        std::fs::write(&cache, bytes).expect("cache");
        assert_eq!(suggestions(&catalogue).len(), usize::from(gap == 0));
        std::fs::write(&cache, vec![0; bytes.len()]).expect("damage cached bytes");
        assert!(suggestions(&catalogue).is_empty());
        assert_eq!(
            std::fs::read(&cache).expect("unchanged cache"),
            vec![0; bytes.len()]
        );
        assert!(installed(&catalogue).is_none());
    }
}

#[tokio::test]
async fn setup_requires_the_active_generation_root_and_manifest() {
    let home = tempfile::tempdir().expect("directory");
    let generation = Generation::build(home.path(), agent_spec(1)).await;
    let bundle = seed_bundle(&generation);
    let mut catalogue = offline(home.path());
    catalogue.trust_as(bundle.trust().clone());
    catalogue.seed(&bundle, environment(), budgets()).await;
    assert_eq!(suggestions(&catalogue).len(), 1);
    let id = kr_plugin_catalogue::RepositoryId::new("official").expect("id");
    let active = catalogue.active(&id).expect("active").expect("seed");
    let store = catalogue.store(&id).expect("store");
    let mut index = store.index(&active).expect("index");
    let writer = old_connection(home.path());
    writer.execute_batch("INSERT INTO accepted_generations SELECT enrolment_key,2,index_digest,index_bytes,entries,versions FROM accepted_generations;
        INSERT INTO accepted_targets SELECT enrolment_key,2,target,digest,length,location FROM accepted_targets;
        UPDATE enrolments SET active_generation=2").expect("second generation");
    let publish = |index: &kr_plugin_sdk::catalogue::CatalogueIndex| {
        let bytes = serde_json::to_vec(index).expect("index");
        let digest = PayloadDigest::of(&bytes);
        std::fs::write(store.index_path(digest), &bytes).expect("index");
        assert_eq!(writer.execute("UPDATE accepted_generations SET index_digest=?1,index_bytes=?2 WHERE generation=2", rusqlite::params![digest.to_string(),i64::try_from(bytes.len()).expect("size")]).expect("active"),1);
        assert_eq!(writer.execute("UPDATE accepted_targets SET digest=?1,length=?2 WHERE generation=2 AND target='index.json'", rusqlite::params![digest.to_string(),i64::try_from(bytes.len()).expect("size")]).expect("index target"),1);
    };
    index.generation = kr_protocol::ids::RepositoryGeneration::new(2);
    publish(&index);
    assert_eq!(suggestions(&catalogue).len(), 1);
    let mut stale = index.clone();
    stale.generation = kr_protocol::ids::RepositoryGeneration::new(1);
    publish(&stale);
    assert!(suggestions(&catalogue).is_empty(), "wrong generation");
    let mut changed = index.clone();
    changed.entries[0].manifest_digest = PayloadDigest::of(b"another manifest");
    publish(&changed);
    assert!(suggestions(&catalogue).is_empty(), "wrong entry digest");
    publish(&index);
    assert_eq!(suggestions(&catalogue).len(), 1);
    let other = tempfile::tempdir().expect("another repository");
    let production = Generation::build(other.path(), agent_spec(1)).await;
    let trust = SeedTrust::named(
        support::root_keys(&production.root_bytes()),
        1,
        Some(support::root_keys(&generation.root_bytes())),
    );
    assert_eq!(
        trust.permit(&production.root_bytes()),
        Ok(Permitted::Production)
    );
    assert_eq!(
        trust.permit(&generation.root_bytes()),
        Ok(Permitted::Development)
    );
    catalogue.trust_as(trust);
    let set_root = |root: Vec<u8>| {
        writer
            .execute("UPDATE enrolments SET root=?1", [root])
            .expect("root");
        writer
            .execute(
                "UPDATE settings SET value=?1 WHERE name='setup:origin'",
                [environment().to_string()],
            )
            .expect("isolate the root check");
    };
    set_root(production.root_bytes());
    assert!(suggestions(&catalogue).is_empty(), "different trust class");
    set_root(generation.root_bytes());
    assert_eq!(suggestions(&catalogue).len(), 1);
    let path = store.index_path(
        catalogue
            .active(&id)
            .expect("read")
            .expect("active")
            .index_digest,
    );
    std::fs::rename(&path, path.with_extension("absent")).expect("missing index");
    let result = catalogue
        .discovery(
            environment(),
            Some(catalogue.admission_revision().expect("revision")),
        )
        .expect("list");
    assert!(result.candidates.is_empty());
    assert_eq!(
        result.evidence.failures.get(&plugin()),
        Some(&kr_protocol::error::ErrorCode::StorageUnavailable)
    );
}

#[tokio::test]
async fn setup_rejects_two_indexes_under_one_generation() {
    let home = tempfile::tempdir().expect("directory");
    let generation = Generation::build(home.path(), agent_spec(1)).await;
    let first = seed_bundle(&generation);
    let mut catalogue = offline(home.path());
    catalogue.trust_as(first.trust().clone());
    catalogue.seed(&first, environment(), budgets()).await;
    assert_eq!(suggestions(&catalogue).len(), 1);
    generation
        .rewrite_with(GenerationSpec {
            edit_entry: Some(revoked),
            ..agent_spec(1)
        })
        .await;
    let other = seed_bundle(&generation);
    assert_eq!(
        first.packages()[0].manifest.digest,
        other.packages()[0].manifest.digest
    );
    assert_ne!(first.index_digest(), other.index_digest());
    catalogue.seed(&other, environment(), budgets()).await;
    assert!(suggestions(&catalogue).is_empty());
    let source = other.file("targets/index.json").expect("raw index");
    let writer = old_connection(home.path());
    assert_eq!(
        writer
            .execute(
                "UPDATE accepted_targets SET digest=?1, length=?2 WHERE target='index.json'",
                rusqlite::params![PayloadDigest::of(source).to_string(), source.len() as i64]
            )
            .expect("hold the competing target"),
        1
    );
    assert!(suggestions(&catalogue).is_empty());
}

#[tokio::test]
async fn setup_rechecks_history_without_an_admission_change() {
    let home = tempfile::tempdir().expect("directory");
    let generation = Generation::build(home.path(), agent_spec(1)).await;
    let bundle = seed_bundle(&generation);
    let mut catalogue = offline(home.path());
    catalogue.trust_as(bundle.trust().clone());
    catalogue.seed(&bundle, environment(), budgets()).await;
    let revision = catalogue.admission_revision().expect("revision");
    let read = catalogue
        .discovery(environment(), Some(revision))
        .expect("discovery");
    assert_eq!(read.candidates.len(), 1);
    assert!(
        catalogue
            .discovery_current(environment(), &read.evidence)
            .expect("current")
    );
    let revision = catalogue
        .raise_admission_revision(&Owner::acting())
        .expect("new revision");
    assert!(
        !catalogue
            .discovery_current(environment(), &read.evidence)
            .expect("old revision")
    );
    let read = catalogue
        .discovery(environment(), Some(revision))
        .expect("fresh discovery");
    assert_eq!(read.candidates.len(), 1);
    let writer = old_connection(home.path());
    writer
        .execute_batch("DELETE FROM setup_history")
        .expect("remove proof");
    assert_eq!(catalogue.admission_revision().expect("revision"), revision);
    assert!(
        !catalogue
            .discovery_current(environment(), &read.evidence)
            .expect("stale")
    );
}

#[tokio::test]
async fn restoring_only_the_catalogue_cannot_restore_an_offer() {
    let home = tempfile::tempdir().expect("directory");
    let generation = Generation::build(home.path(), agent_spec(1)).await;
    let bundle = seed_bundle(&generation);
    let open = || {
        let mut catalogue = offline(home.path());
        catalogue.trust_as(bundle.trust().clone());
        catalogue
    };
    drop(open());
    let mut catalogue = open();
    catalogue.seed(&bundle, environment(), budgets()).await;
    assert_eq!(suggestions(&catalogue).len(), 1);
    drop(catalogue);
    let file = home
        .path()
        .join("catalogue")
        .join(kr_plugin_catalogue::db::DATABASE_FILE);
    let snapshot = home.path().join("before.sqlite");
    std::fs::copy(&file, &snapshot).expect("closed database");
    let witness = kr_ipc::paths::allocation_path(home.path(), environment());
    let before = std::fs::read(&witness).expect("checkpoint");
    let mut catalogue = open();
    catalogue.seed(&bundle, environment(), budgets()).await;
    assert_eq!(suggestions(&catalogue).len(), 1);
    assert_eq!(std::fs::read(&witness).expect("restart"), before);
    catalogue
        .set_enabled(environment(), &plugin(), false)
        .await
        .expect("disable");
    let after = std::fs::read(&witness).expect("decision");
    assert_ne!(after, before);
    drop(catalogue);
    std::fs::copy(snapshot, file).expect("restore only the database");
    let mut restored = open();
    restored.seed(&bundle, environment(), budgets()).await;
    assert!(installed(&restored).expect("original snapshot").enabled);
    assert!(suggestions(&restored).is_empty());
    restored
        .set_enabled(environment(), &plugin(), false)
        .await
        .expect("ordinary disable");
    assert!(!witness.exists(), "retire the mismatched witness");
}

#[tokio::test]
async fn discovery_requires_the_current_witness_and_intact_format_without_writing() {
    let scratch = tempfile::tempdir().expect("directory");
    let generation = Generation::build(scratch.path(), agent_spec(1)).await;
    let bundle = seed_bundle_trusting(&generation, support::tester_trust_of(&generation));
    for damage in [
        "missing",
        "partial",
        "interrupted",
        "identity",
        "trigger",
        "version",
        "checkpoint",
    ] {
        let home = tempfile::tempdir().expect("directory");
        let mut catalogue = offline(home.path());
        catalogue.trust_as(bundle.trust().clone());
        catalogue.seed(&bundle, environment(), budgets()).await;
        let revision = catalogue.admission_revision().expect("revision");
        let view = catalogue
            .discovery(environment(), Some(revision))
            .expect("discovery");
        assert_eq!(view.candidates.len(), 1);
        let writer = old_connection(home.path());
        let witness = kr_ipc::paths::allocation_path(home.path(), environment());
        match damage {
            "missing" => std::fs::remove_file(&witness).expect("lose witness"),
            "partial" => kr_ipc::paths::write_owner_only_file(&witness, b"1 ").expect("truncate"),
            "interrupted" => kr_ipc::paths::write_owner_only_file(
                &witness,
                format!("1 {} {}\n", environment(), kr_ipc::new_uuid()).as_bytes(),
            )
            .expect("advance before commit"),
            "identity" => kr_ipc::paths::write_owner_only_file(
                &home.path().join("environment-id"),
                format!("{}\n", kr_ipc::new_uuid()).as_bytes(),
            )
            .expect("replace identity"),
            "trigger" => writer
                .execute_batch("DROP TRIGGER setup_delete")
                .expect("lose trigger"),
            "version" => writer
                .execute_batch("PRAGMA user_version=3")
                .expect("old writer"),
            "checkpoint" => writer
                .execute_batch("DELETE FROM settings WHERE name='setup:checkpoint'")
                .expect("lose checkpoint"),
            _ => unreachable!(),
        }
        let version = || {
            writer
                .pragma_query_value(None, "data_version", |row| row.get::<_, i64>(0))
                .expect("version")
        };
        let old = version();
        assert!(
            !catalogue
                .discovery_current(environment(), &view.evidence)
                .expect("check"),
            "{damage}"
        );
        assert!(suggestions(&catalogue).is_empty(), "{damage}");
        assert_eq!(version(), old, "discovery must not reconcile {damage}");
        catalogue
            .set_enabled(environment(), &plugin(), false)
            .await
            .expect("disable");
        assert!(!installed(&catalogue).expect("installed").enabled);
    }
}

fn has_checkpoint(home: &std::path::Path) -> bool {
    old_connection(home)
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM settings WHERE name='setup:checkpoint')",
            [],
            |row| row.get(0),
        )
        .expect("checkpoint")
}

#[tokio::test]
async fn an_interrupted_checkpoint_does_not_stop_startup_or_seed() {
    let scratch = tempfile::tempdir().expect("directory");
    let generation = Generation::build(scratch.path(), agent_spec(1)).await;
    let bundle = seed_bundle(&generation);
    for phase in ["allocation", "enrolment", "repair"] {
        let home = tempfile::tempdir().expect("directory");
        allocate(home.path(), environment());
        if phase != "allocation" {
            let mut first = offline(home.path());
            if phase == "repair" {
                first.seed(&bundle, environment(), budgets()).await;
                old_connection(home.path())
                    .execute_batch("DROP TRIGGER setup_delete")
                    .expect("damaged history");
            }
            assert!(has_checkpoint(home.path()));
        }
        let fault = kr_flush::testing::refuse_flushes_of(home.path());
        let mut catalogue = offline(home.path());
        catalogue.trust_as(bundle.trust().clone());
        let outcome = catalogue.seed(&bundle, environment(), budgets()).await;
        drop(fault);
        assert!(outcome.failure.is_none(), "{phase}: {}", outcome.report());
        assert!(
            installed(&catalogue)
                .expect("seed")
                .grant
                .capabilities()
                .is_empty()
        );
        assert!(!has_checkpoint(home.path()), "{phase}");
        assert!(!kr_ipc::paths::allocation_path(home.path(), environment()).exists());
        assert!(suggestions(&catalogue).is_empty());
        if phase == "allocation" {
            assert_eq!(recorded_format(home.path()), 2);
        }
    }
}

#[tokio::test]
async fn an_unconfirmed_checkpoint_never_vetoes_owner_restrictions() {
    let scratch = tempfile::tempdir().expect("directory");
    let generation = Generation::build(scratch.path(), agent_spec(1)).await;
    let bundle = seed_bundle(&generation);
    for action in ["disable", "uninstall", "withdraw", "pin"] {
        let home = tempfile::tempdir().expect("directory");
        let mut catalogue = offline(home.path());
        catalogue.trust_as(bundle.trust().clone());
        catalogue.seed(&bundle, environment(), budgets()).await;
        assert_eq!(suggestions(&catalogue).len(), 1);
        if action == "withdraw" {
            catalogue
                .set_grant(
                    environment(),
                    &plugin(),
                    InstallationGrant::with([
                        PluginCapability::TerminalInput,
                        PluginCapability::TranscriptTail,
                    ]),
                )
                .expect("grant input");
        }
        let revision = catalogue.admission_revision().expect("revision");
        let fault = kr_flush::testing::refuse_flushes_of(home.path());
        match action {
            "disable" => {
                catalogue
                    .set_enabled(environment(), &plugin(), false)
                    .await
                    .expect("disable");
            }
            "uninstall" => {
                catalogue
                    .uninstall(environment(), &plugin())
                    .expect("remove");
            }
            "withdraw" => {
                catalogue
                    .set_grant(
                        environment(),
                        &plugin(),
                        InstallationGrant::with([PluginCapability::TranscriptTail]),
                    )
                    .expect("withdraw");
            }
            "pin" => {
                catalogue
                    .pin_package(environment(), &plugin(), Some(generation.manifest_digest()))
                    .expect("pin");
            }
            _ => unreachable!(),
        }
        drop(fault);
        drop(catalogue);
        assert!(!has_checkpoint(home.path()), "{action}");
        assert!(!kr_ipc::paths::allocation_path(home.path(), environment()).exists());
        let mut restarted = offline(home.path());
        restarted.trust_as(bundle.trust().clone());
        let outcome = restarted.seed(&bundle, environment(), budgets()).await;
        assert!(outcome.failure.is_none(), "{}", outcome.report());
        assert!(suggestions(&restarted).is_empty());
        if action != "pin" {
            assert!(restarted.admission_revision().expect("revision") > revision);
        }
        let item = installed(&restarted);
        match action {
            "disable" => assert!(!item.expect("disabled").enabled),
            "uninstall" => assert!(item.is_none()),
            "withdraw" => {
                let grant = item.expect("narrowed grant").grant;
                assert!(!grant.holds(PluginCapability::TerminalInput));
                assert!(grant.holds(PluginCapability::TranscriptTail));
            }
            "pin" => assert!(item.expect("pinned").pinned),
            _ => unreachable!(),
        }
    }
}

#[tokio::test]
async fn an_unreadable_witness_cannot_reactivate_the_current_store() {
    let home = tempfile::tempdir().expect("directory");
    let generation = Generation::build(home.path(), agent_spec(1)).await;
    let bundle = seed_bundle(&generation);
    let open = || {
        let mut catalogue = offline(home.path());
        catalogue.trust_as(bundle.trust().clone());
        catalogue
    };
    let mut first = open();
    first.seed(&bundle, environment(), budgets()).await;
    assert_eq!(suggestions(&first).len(), 1);
    drop(first);
    let db = home
        .path()
        .join("catalogue")
        .join(kr_plugin_catalogue::db::DATABASE_FILE);
    let snapshot = home.path().join("saved");
    std::fs::copy(&db, &snapshot).expect("closed snapshot");
    let witness = kr_ipc::paths::allocation_path(home.path(), environment());
    let saved = home.path().join("witness");
    let mut catalogue = open();
    std::fs::rename(&witness, &saved).expect("hold old witness");
    std::fs::create_dir(&witness).expect("block access");
    catalogue
        .set_enabled(environment(), &plugin(), false)
        .await
        .expect("disable");
    assert!(witness.is_dir(), "an unexpected entry must survive");
    assert!(!has_checkpoint(home.path()));
    drop(catalogue);
    std::fs::remove_dir(&witness).expect("clear fault");
    std::fs::rename(saved, &witness).expect("old witness becomes readable");
    // Neither external operation succeeded. Replacing the database before the
    // next open can still restore the original pair.
    let current = home.path().join("current");
    std::fs::copy(&db, &current).expect("disabled snapshot");
    std::fs::copy(&snapshot, &db).expect("rollback");
    let mut restored = open();
    restored.seed(&bundle, environment(), budgets()).await;
    assert_eq!(suggestions(&restored).len(), 1);
    drop(restored);
    std::fs::copy(current, &db).expect("disabled store");
    let restarted = open();
    assert!(!installed(&restarted).expect("disabled").enabled);
    assert!(!witness.exists(), "retry independent retirement");
    drop(restarted);
    std::fs::copy(snapshot, &db).expect("rollback after retirement");
    let mut restored = open();
    restored.seed(&bundle, environment(), budgets()).await;
    assert!(suggestions(&restored).is_empty());
}

#[test]
fn a_stale_allocation_cannot_claim_after_catalogue_loss() {
    let home = tempfile::tempdir().expect("directory");
    allocate(home.path(), environment());
    legacy(home.path());
    drop(offline(home.path()));
    assert!(!kr_ipc::paths::allocation_path(home.path(), environment()).exists());
    std::fs::rename(home.path().join("catalogue"), home.path().join("previous"))
        .expect("lost catalogue");
    drop(offline(home.path()));
    assert_eq!(recorded_format(home.path()), 2);
    assert!(!has_checkpoint(home.path()));
}

#[test]
fn a_missing_or_unrecognised_witness_does_not_prove_a_new_store() {
    for state in [None, Some("unrelated contents"), Some("partial")] {
        let home = tempfile::tempdir().expect("directory");
        allocate(home.path(), environment());
        let witness = kr_ipc::paths::allocation_path(home.path(), environment());
        if let Some(contents) = state {
            kr_ipc::paths::write_owner_only_file(&witness, contents.as_bytes())
                .expect("replace witness");
        } else {
            std::fs::remove_file(&witness).expect("lost witness");
        }
        drop(offline(home.path()));
        assert_eq!(recorded_format(home.path()), 2);
        assert!(!has_checkpoint(home.path()));
        if let Some(contents) = state {
            assert_eq!(
                std::fs::read_to_string(witness).expect("unknown file"),
                contents
            );
        } else {
            assert!(!witness.exists());
        }
    }
}

#[tokio::test]
async fn losing_the_seed_mark_cannot_reverse_an_owner_removal() {
    let source = tempfile::tempdir().expect("generation");
    let generation = adapter(source.path()).await;
    for bundle in [
        seed_bundle(&generation),
        seed_bundle_trusting(&generation, support::tester_trust_of(&generation)),
    ] {
        for before in [false, true] {
            let home = tempfile::tempdir().expect("directory");
            let mut catalogue = offline(home.path());
            catalogue.trust_as(bundle.trust().clone());
            catalogue.seed(&bundle, environment(), budgets()).await;
            let (key, _) = seeded_record(&catalogue);
            let id = installed(&catalogue).expect("installed").repository;
            let writer = old_connection(home.path());
            let lose = || {
                assert_eq!(
                    writer
                        .execute(
                            "DELETE FROM settings WHERE name=?1",
                            [format!("seeded:{key}")]
                        )
                        .expect("lose seed mark"),
                    1
                )
            };
            if before {
                lose();
            }
            catalogue.remove_repository(&id).expect("owner removal");
            if !before {
                lose();
            }
            assert!(records(&catalogue).contains(&(format!("removed:{key}"), "1".to_owned())));
            assert!(!has_record(&catalogue, "seed_provenance:"));
            drop(catalogue);
            let mut reopened = offline(home.path());
            reopened.trust_as(bundle.trust().clone());
            let outcome = reopened.seed(&bundle, environment(), budgets()).await;
            assert!(
                !outcome.enrolled && !outcome.committed && outcome.failure.is_none(),
                "{}",
                outcome.report()
            );
            assert!(reopened.repositories().expect("records").is_empty());
            assert_eq!(installed(&reopened).expect("retained").enrolment, key);
        }
    }
}

#[tokio::test]
async fn the_removal_reason_requires_matching_uncontradicted_tester_evidence() {
    use kr_plugin_catalogue::NotAdmittedReason;
    let source = tempfile::tempdir().expect("generation");
    let generation = adapter(source.path()).await;
    let bundle = seed_bundle_trusting(&generation, support::tester_trust_of(&generation));
    let home = tempfile::tempdir().expect("directory");
    let mut catalogue = offline(home.path());
    catalogue.trust_as(bundle.trust().clone());
    catalogue.seed(&bundle, environment(), budgets()).await;
    let installation = installed(&catalogue).expect("installed");
    let key = &installation.enrolment;
    let live = live_release(&installation);
    let reason = |catalogue: &Catalogue| {
        let answer = catalogue
            .admissions(environment(), std::slice::from_ref(&live), &this_host())
            .expect("admissions");
        assert!(answer.packages.is_empty());
        let state = state_of(&answer.releases, &live.origin);
        assert!(state.grant_cap.is_empty() && state.ends_at_next_boundary);
        assert_eq!(answer.not_admitted.len(), 1);
        answer.not_admitted[0].reason.clone()
    };
    catalogue
        .remove_repository(&installation.repository)
        .expect("remove");
    assert_eq!(
        reason(&catalogue),
        NotAdmittedReason::TesterRepositoryRemoved
    );
    catalogue.trust_as(SeedTrust::named(Vec::new(), 1, None));
    assert_eq!(
        reason(&catalogue),
        NotAdmittedReason::TesterCatalogueNotTrusted
    );
    catalogue.trust_as(SeedTrust::named(Vec::new(), 1, None).with_tester(
        kr_plugin_catalogue::tester::TesterSet::new(
            bundle.trust().tester().expect("tester").keys().to_vec(),
            1,
            kr_plugin_catalogue::tester::TesterPin::new(Vec::new()),
        ),
    ));
    assert_eq!(
        reason(&catalogue),
        NotAdmittedReason::TesterCatalogueNotTrusted,
        "unsupported identifiers must still warn"
    );
    catalogue.trust_as(bundle.trust().clone());
    catalogue
        .set_allowed_adapters(Some(BTreeSet::new()), &Owner::acting())
        .expect("block");
    assert_eq!(reason(&catalogue), NotAdmittedReason::NotAllowed);
    catalogue
        .set_allowed_adapters(None, &Owner::acting())
        .expect("allow");
    let writer = old_connection(home.path());
    writer
        .execute_batch("CREATE TEMP TABLE original AS SELECT * FROM settings")
        .expect("snapshot");
    for sql in [
        "DELETE FROM settings WHERE name GLOB 'removed:*'",
        "UPDATE settings SET value='0' WHERE name GLOB 'removed:*'",
        "UPDATE settings SET name='removed:00000000000000000000000000000000' WHERE name GLOB 'removed:*'",
        "UPDATE settings SET value='lost' WHERE name GLOB 'seeded:*'",
        "DELETE FROM settings WHERE name GLOB 'seeded:*'",
        "UPDATE settings SET value='1' WHERE name='setup:lineage'",
        "UPDATE settings SET value='damaged' WHERE name='setup:key'",
        "UPDATE settings SET value='active' WHERE name='setup:origin'",
        "DELETE FROM settings WHERE name='setup:origin'",
        "INSERT INTO settings VALUES ('setup:pending','pending')",
        "INSERT INTO settings VALUES ('seeded:00000000000000000000000000000000','tester')",
        &format!("INSERT INTO settings VALUES ('tester_left:{key}','1')"),
        &format!("INSERT INTO settings VALUES ('seed_provenance:{key}','unexpected')"),
    ] {
        writer.execute_batch(sql).expect("damage");
        assert_eq!(
            reason(&catalogue),
            NotAdmittedReason::TesterCatalogueNotTrusted,
            "{sql}"
        );
        writer
            .execute_batch("DELETE FROM settings; INSERT INTO settings SELECT * FROM original")
            .expect("restore");
        assert_eq!(
            reason(&catalogue),
            NotAdmittedReason::TesterRepositoryRemoved
        );
    }
    writer.execute("INSERT INTO enrolments VALUES (?1, 'official', 'damaged', '', '', X'00', '{}','[]',NULL,NULL,0)", [key.as_str()]).expect("unreadable enrolment");
    assert_eq!(
        reason(&catalogue),
        NotAdmittedReason::TesterCatalogueNotTrusted
    );
    writer
        .execute("DELETE FROM enrolments", [])
        .expect("restore removal");
    catalogue
        .set_enabled(environment(), &plugin(), false)
        .await
        .expect("disable");
    assert_eq!(reason(&catalogue), NotAdmittedReason::Disabled);
}

#[tokio::test]
async fn only_a_complete_no_effect_receipt_preserves_setup_history() {
    use kr_plugin_catalogue::{Claimed, ReceiptClaim, ReceiptKey, Recording};
    use kr_protocol::error::{ErrorCode, ProtocolError};
    let source = tempfile::tempdir().expect("generation");
    let generation = adapter(source.path()).await;
    let bundle = seed_bundle(&generation);
    for change in [
        "",
        "state='unknown'",
        "state='dispatching'",
        "state='applied'",
        "revision=1",
        "result=X'01'",
        "error=NULL",
        "error='{}'",
        "error=X'ff'",
        "unknown error",
        "inconsistent error",
        "actor='unrecognised'",
        "action='invalid'",
        "method='plugin.list'",
        "method='other.method'",
        "method='session.create'",
        "method_version=2",
        "digest=X'01'",
        "updated_at_ms=-1",
        "deadline_ms='invalid'",
    ] {
        let home = tempfile::tempdir().expect("directory");
        let mut catalogue = offline(home.path());
        let claim = ReceiptClaim {
            key: ReceiptKey::new(
                kr_protocol::sharing::local_actor(501).as_str(),
                kr_ipc::new_uuid().to_string(),
            ),
            digest: vec![7; 32],
            method: "catalogue.remove".into(),
            method_version: 1,
            deadline_ms: None,
        };
        assert!(matches!(
            catalogue.claim(&claim, 1).expect("claim"),
            Claimed::Fresh
        ));
        let error = ProtocolError::new(ErrorCode::ResourceUnavailable, "absent");
        let failure = Recording::new(&Owner::acting()).failure(&error);
        catalogue
            .settle_failure(&claim, &failure, 2)
            .expect("refusal");
        drop(catalogue);
        if !change.is_empty() {
            let db = old_connection(home.path());
            if matches!(change, "unknown error" | "inconsistent error") {
                let mut invalid = ProtocolError::new(ErrorCode::OutcomeUnknown, "not settled");
                if change == "inconsistent error" {
                    invalid.code = ErrorCode::PermissionDenied;
                }
                let unknown = serde_json::to_string(&invalid).expect("error");
                assert_eq!(
                    db.execute("UPDATE receipts SET error=?1", [unknown])
                        .expect("contradiction"),
                    1
                );
            } else {
                assert_eq!(
                    db.execute(&format!("UPDATE receipts SET {change}"), [])
                        .expect("damage"),
                    1
                );
            }
        }
        let mut restarted = offline(home.path());
        let outcome = restarted.seed(&bundle, environment(), budgets()).await;
        assert_eq!(
            outcome.installed,
            [plugin()],
            "{change}: {}",
            outcome.report()
        );
        assert_eq!(
            history(&restarted, generation.manifest_digest()),
            change.is_empty().then_some(UntouchedSeed),
            "{change}"
        );
    }
}

mod concurrent_seeds {
    use super::*;
    use kr_plugin_catalogue::RepositoryId;
    use std::path::Path;

    fn other_environment() -> EnvironmentId {
        EnvironmentId::new(Uuid::from_bytes([8; 16]))
    }

    // The other connection completes its own transaction while this one stays at the boundary.
    fn interleave<F: std::future::Future<Output = ()>>(
        point: SeedPoint,
        work: impl FnOnce() -> F + Send + 'static,
    ) {
        kr_plugin_catalogue::seed::interleave::once(point, move || {
            let (done, wait) = std::sync::mpsc::channel();
            let writer = std::thread::spawn(move || {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("a runtime")
                    .block_on(work());
                done.send(()).expect("the seed is waiting");
            });
            wait.recv_timeout(std::time::Duration::from_secs(60))
                .expect("second writer finished");
            writer.join().expect("second writer returned");
        });
    }

    async fn race_removal(lose_mark: bool) {
        let home = tempfile::tempdir().expect("store");
        let bundle = seed_bundle(&adapter(home.path()).await);
        let mut second = shared_store(home.path());
        let path = home.path().to_owned();
        let first_bundle = bundle.clone();
        interleave(SeedPoint::BeforeEnrolment, move || async move {
            let mut first = shared_store(&path);
            let outcome = first.seed(&first_bundle, environment(), budgets()).await;
            assert_eq!(outcome.installed, [plugin()], "{}", outcome.report());
            let held = installed(&first).expect("first installation");
            first
                .remove_repository(&held.repository)
                .expect("owner removal");
            if lose_mark {
                let db = old_connection(&path);
                assert_eq!(
                    db.execute(
                        "DELETE FROM settings WHERE name=?1",
                        [format!("seeded:{}", held.enrolment)]
                    )
                    .unwrap(),
                    1
                );
                assert_eq!(
                    db.execute(
                        "UPDATE settings SET value=X'ff' WHERE name=?1",
                        [format!("removed:{}", held.enrolment)]
                    )
                    .unwrap(),
                    1
                );
            }
        });
        let result = second.seed(&bundle, other_environment(), budgets()).await;
        assert!(
            !result.enrolled
                && !result.committed
                && result.failure.is_none()
                && !result.choices.is_empty(),
            "the stale seed must respect the completed removal: {}",
            result.report()
        );
        drop(second);
        for id in [environment(), other_environment()] {
            let mut reopened = shared_store(home.path());
            let next = reopened.seed(&bundle, id, budgets()).await;
            assert!(
                !next.committed && next.failure.is_none(),
                "{}",
                next.report()
            );
            assert!(reopened.repositories().unwrap().is_empty());
            assert!(
                reopened
                    .installation(other_environment(), &plugin())
                    .unwrap()
                    .is_none()
            );
            assert!(installed(&reopened).is_some());
        }
    }

    #[tokio::test]
    async fn a_removal_settled_before_enrolment_survives_the_other_seed() {
        race_removal(false).await;
    }

    #[tokio::test]
    async fn a_damaged_removal_without_a_mark_still_prevents_the_stale_seed() {
        race_removal(true).await;
    }

    #[tokio::test]
    async fn a_seed_that_lost_the_enrolment_race_leaves_the_winner_intact() {
        let home = tempfile::tempdir().expect("store");
        let bundle = seed_bundle(&adapter(home.path()).await);
        let mut second = shared_store(home.path());
        let first_bundle = bundle.clone();
        let path = home.path().to_owned();
        interleave(SeedPoint::BeforeEnrolment, move || async move {
            let mut first = shared_store(&path);
            assert_eq!(
                first
                    .seed(&first_bundle, environment(), budgets())
                    .await
                    .installed,
                [plugin()]
            );
        });
        let result = second.seed(&bundle, other_environment(), budgets()).await;
        assert!(
            !result.enrolled && !result.committed && result.failure.is_none(),
            "the winner already enrolled the repository: {}",
            result.report()
        );
        assert_eq!(second.repositories().unwrap().len(), 1);
        let key = installed(&second).unwrap().enrolment;
        drop(second);
        let mut reopened = shared_store(home.path());
        let next = reopened.seed(&bundle, other_environment(), budgets()).await;
        assert!(!next.enrolled && next.failure.is_none());
        assert_eq!(
            reopened
                .installation(other_environment(), &plugin())
                .unwrap()
                .unwrap()
                .enrolment,
            key
        );
    }

    async fn race_owner(declined: bool) {
        let home = tempfile::tempdir().expect("store");
        let source = adapter(home.path()).await;
        let bundle = seed_bundle(&source);
        let mut second = shared_store(home.path());
        let mirror = RepositoryId::new("mirror").unwrap();
        let owner = Enrolment::new(
            mirror.clone(),
            RepositoryKind::Mirror,
            source.metadata_url(),
            source.targets_url(),
            source.root_bytes(),
            budgets(),
            CapabilityCeiling::default_ceiling(),
        )
        .unwrap();
        let path = home.path().to_owned();
        let first_bundle = bundle.clone();
        interleave(SeedPoint::BeforeEnrolment, move || async move {
            let mut first = shared_store(&path);
            first.enrol(owner, true).expect("owner's mirror");
            if declined {
                let decline = first.seed(&first_bundle, environment(), budgets()).await;
                assert!(!decline.enrolled && decline.committed && has_record(&first, "declined:"));
                first.remove_repository(&mirror).unwrap();
            }
        });
        let result = second.seed(&bundle, other_environment(), budgets()).await;
        assert!(
            !result.enrolled && result.failure.is_none() && !result.choices.is_empty(),
            "the owner's choice must displace a stale seed: {}",
            result.report()
        );
        assert_eq!(result.committed, !declined);
        assert!(has_record(&second, "declined:"));
        drop(second);
        let mut again = shared_store(home.path());
        if !declined {
            again
                .remove_repository(&RepositoryId::new("mirror").unwrap())
                .unwrap();
        }
        let outcome = again.seed(&bundle, other_environment(), budgets()).await;
        assert!(!outcome.committed && outcome.failure.is_none());
        assert!(again.repositories().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_mirror_enrolled_before_the_seed_commit_is_the_owners_choice() {
        race_owner(false).await;
    }

    #[tokio::test]
    async fn a_decline_recorded_before_the_seed_commit_outlives_the_mirror() {
        race_owner(true).await;
    }

    async fn bundle_at(home: &Path) -> SeedBundle {
        let generation = Generation::build(home, agent_spec(1)).await;
        seed_bundle_trusting(&generation, support::tester_trust_of(&generation))
    }

    fn shared(home: &Path, bundle: &SeedBundle, broker: Arc<support::HoldingBroker>) -> Catalogue {
        let mut catalogue =
            Catalogue::with_broker(&home.join("catalogue"), broker, local()).unwrap();
        catalogue.set_fetches_network(false);
        catalogue.trust_as(bundle.trust().clone());
        catalogue
    }

    fn retired_cap(home: &Path) -> Vec<String> {
        let values: String = old_connection(home)
            .query_row(
                "SELECT cap FROM retired_releases WHERE environment_id=?1",
                [other_environment().to_string()],
                |row| row.get(0),
            )
            .unwrap();
        serde_json::from_str(&values).unwrap()
    }

    async fn race_replacement(retire: bool) {
        let home = tempfile::tempdir().unwrap();
        let old = bundle_at(&home.path().join("one")).await;
        let new = bundle_at(&home.path().join("two")).await;
        let broker = Arc::new(support::HoldingBroker::default());
        let mut first = shared(home.path(), &old, broker.clone());
        assert_eq!(
            first.seed(&old, environment(), budgets()).await.installed,
            [plugin()]
        );
        let original = installed(&first).unwrap();
        drop(first);
        let mut replacement = shared(home.path(), &new, broker.clone());
        let path = home.path().to_owned();
        let held = broker.clone();
        interleave(SeedPoint::AfterTesterRootDisabled, move || async move {
            let mut second = shared(&path, &old, held.clone());
            assert!(!installed(&second).unwrap().enabled);
            let id = other_environment();
            let result = second.seed(&old, id, budgets()).await;
            assert_eq!(result.installed, [plugin()], "{}", result.report());
            let install = second.installation(id, &plugin()).unwrap().unwrap();
            assert!(install.enabled);
            if retire {
                held.hold(vec![live_release(&install)]);
                second.uninstall(id, &plugin()).unwrap();
                assert!(
                    !retired_cap(&path).is_empty(),
                    "the intervening retirement kept a cap"
                );
            } else {
                second
                    .set_enabled(environment(), &plugin(), true)
                    .await
                    .expect("the owner enables under the old root");
            }
        });
        let changed = replacement.seed(&new, environment(), budgets()).await;
        assert!(
            changed.enrolled && changed.failure.is_none(),
            "{}",
            changed.report()
        );
        drop(replacement);
        let mut reopened = shared(home.path(), &new, broker);
        let result = reopened.seed(&new, other_environment(), budgets()).await;
        assert!(
            result.failure.is_none() && result.installed.is_empty(),
            "{}",
            result.report()
        );
        if retire {
            assert!(
                retired_cap(home.path()).is_empty(),
                "the intervening retirement must lose its cap"
            );
            assert!(
                reopened
                    .installation(other_environment(), &plugin())
                    .unwrap()
                    .is_none()
            );
            return;
        }
        let prior = reopened
            .installation(other_environment(), &plugin())
            .unwrap()
            .unwrap();
        assert!(
            !prior.enabled && !installed(&reopened).unwrap().enabled,
            "the removal commit must disable the late installation and the re-enabled one"
        );
        assert_eq!(prior.enrolment, original.enrolment);
        let before = reopened
            .admissions(other_environment(), &[live_release(&prior)], &this_host())
            .unwrap();
        assert!(before.packages.is_empty());
        assert_eq!(before.releases.len(), 1);
        assert!(
            before
                .releases
                .iter()
                .all(|r| r.ends_at_next_boundary && r.grant_cap.is_empty())
        );
        let id = other_environment();
        let confirmed = reopened
            .install_with(
                &original.repository,
                id,
                &plugin(),
                &version(),
                new.packages()[0].manifest.digest,
                InstallationGrant::with([
                    PluginCapability::TranscriptTail,
                    PluginCapability::TerminalInput,
                ]),
                None,
                &mut Change::new(&Owner::confirming()),
            )
            .await
            .unwrap();
        assert!(
            !confirmed.installation.enabled,
            "replacement still needs a separate enable"
        );
        assert_ne!(confirmed.installation.enrolment, original.enrolment);
        reopened.set_enabled(id, &plugin(), true).await.unwrap();
        assert_eq!(
            reopened
                .admissions(id, &[], &this_host())
                .unwrap()
                .packages
                .len(),
            1
        );
    }

    #[tokio::test]
    async fn the_removal_commit_disables_late_installations_before_replacement() {
        race_replacement(false).await;
    }

    #[tokio::test]
    async fn the_removal_commit_empties_an_intervening_retirement() {
        race_replacement(true).await;
    }

    #[tokio::test]
    async fn a_damaged_installation_decision_cannot_prevent_root_replacement() {
        let home = tempfile::tempdir().unwrap();
        let old = bundle_at(&home.path().join("one")).await;
        let new = bundle_at(&home.path().join("two")).await;
        let mut catalogue = offline(home.path());
        catalogue.trust_as(old.trust().clone());
        assert_eq!(
            catalogue
                .seed(&old, environment(), budgets())
                .await
                .installed,
            [plugin()]
        );
        drop(catalogue);
        let key = format!("seed_installed:{}", plugin());
        assert_eq!(
            old_connection(home.path())
                .execute("UPDATE settings SET value=X'ff' WHERE name=?1", [&key])
                .unwrap(),
            1
        );
        for _ in 0..2 {
            let mut catalogue = offline(home.path());
            catalogue.trust_as(new.trust().clone());
            let outcome = catalogue.seed(&new, environment(), budgets()).await;
            assert_eq!(
                catalogue
                    .repositories()
                    .unwrap()
                    .first()
                    .map(|r| r.root.as_slice()),
                Some(new.highest_root()),
                "malformed decision must not keep the old root"
            );
            assert!(
                outcome.failure.is_none(),
                "the retained decision must not interrupt the new seed: {}",
                outcome.report()
            );
            assert_eq!(
                catalogue
                    .active(&RepositoryId::new("official").unwrap())
                    .unwrap()
                    .unwrap()
                    .index_digest,
                new.index_digest()
            );
            assert!(outcome.installed.is_empty());
            assert!(!installed(&catalogue).unwrap().enabled);
            assert_eq!(
                old_connection(home.path())
                    .query_row(
                        "SELECT hex(value) FROM settings WHERE name=?1",
                        [&key],
                        |row| row.get::<_, String>(0)
                    )
                    .unwrap(),
                "FF",
                "the unknown decision must survive"
            );
        }
    }
}
