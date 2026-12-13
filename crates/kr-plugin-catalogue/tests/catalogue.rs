//! Repository sync, TUF verification, package activation and what an installed package may do.
//!
//! Every generation these tests verify is built here, signed with keys the test makes in memory.
//! Nothing reads a private key from the repository, because there is none to read: a committed
//! signing key is a key that has to be rotated, and a test that needed one would be a reason to
//! commit one.
//!
//! One test is the exception in the other direction. `the_development_generation_verifies` reads
//! the generation the plugins repository actually published, copied into
//! `fixtures/plugins/catalogue/development/` at a named commit. A suite that only ever verified
//! its own output would prove that this code agrees with itself.

// Each suite that includes the support module uses what it needs of it.
#[allow(dead_code)]
mod support;

use std::collections::BTreeSet;
use std::sync::Arc;

use kr_plugin_catalogue::budget::{Resource, Stage};
use kr_plugin_catalogue::transport::RepositoryTransport;
use kr_plugin_catalogue::{
    Authority, BrokerBridge, BudgetLedger, CapabilityCeiling, Catalogue, CatalogueError,
    CatalogueResult, Change, Claimed, Committed, DisablePolicy, Effect, Enrolment, FetchReason,
    HostPlatform, Installation, InstallationGrant, Limits, LivePackages, LiveRelease, MatchIndex,
    NotAdmittedReason, Observation, Owner, PackageLimits, ReceiptClaim, ReceiptKey, Recording,
    ReleaseOrigin, RepositoryId, RepositoryKind, Transition, capability_from_str, this_host,
};
use kr_plugin_sdk::capability::{CapabilityState, EvidenceSource, PluginCapability};
use kr_plugin_sdk::catalogue::{QualificationResult, RevocationReason, RevocationRecord};
use kr_plugin_sdk::digest::PayloadDigest;
use kr_plugin_sdk::ids::PluginId;
use kr_plugin_sdk::limits::RepositoryBudgets;
use kr_plugin_sdk::matching::{Architecture, OperatingSystem, PlatformSupport, Resolution};
use kr_plugin_sdk::text::{Label, Summary};
use kr_plugin_sdk::version::PackageVersion;
use kr_protocol::error::ErrorCode;
use kr_protocol::ids::{EnvironmentId, RepositoryGeneration};
use kr_protocol::scalars::{Nullable, TimestampMs, U64, Uuid};

use support::{Generation, GenerationSpec, KeySet};

/// The transport every test here opens its catalogue with: its repositories are directories on
/// the internal disk, read by `file` URL, and nothing is fetched over a network.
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

fn repository() -> RepositoryId {
    RepositoryId::new("official").expect("a valid repository identifier")
}

/// Returns true when the package is here and every file its manifest declares checks out.
fn complete(store: &kr_plugin_catalogue::Store, digest: PayloadDigest) -> bool {
    matches!(
        store
            .check_package(digest, PackageLimits::format())
            .expect("a readable store"),
        kr_plugin_catalogue::PackageCheck::Complete(_)
    )
}

/// Returns true when nothing of the package was activated here.
fn absent(store: &kr_plugin_catalogue::Store, digest: PayloadDigest) -> bool {
    matches!(
        store
            .check_package(digest, PackageLimits::format())
            .expect("a readable store"),
        kr_plugin_catalogue::PackageCheck::Missing { .. }
    )
}

/// Opens a catalogue whose root is on the internal disk, and enrols one generation into it.
async fn enrolled(
    home: &std::path::Path,
    generation: &Generation,
    budgets: RepositoryBudgets,
    ceiling: CapabilityCeiling,
) -> Catalogue {
    enrolled_with(
        home,
        generation,
        budgets,
        ceiling,
        Arc::new(kr_plugin_catalogue::UnboundBroker),
    )
    .await
}

/// A catalogue under `home` against `broker`, with `generation`'s repository enrolled.
async fn enrolled_with(
    home: &std::path::Path,
    generation: &Generation,
    budgets: RepositoryBudgets,
    ceiling: CapabilityCeiling,
    broker: Arc<dyn BrokerBridge>,
) -> Catalogue {
    let mut catalogue = Catalogue::with_broker(&home.join("catalogue"), broker, local())
        .expect("an openable catalogue");
    let enrolment = Enrolment::new(
        repository(),
        RepositoryKind::Official,
        generation.metadata_url(),
        generation.targets_url(),
        generation.root_bytes(),
        budgets,
        ceiling,
    )
    .expect("an enrollable repository");
    catalogue
        .enrol(enrolment, true)
        .expect("the owner adopted the root");
    catalogue
}

// ---------------------------------------------------------------------------------------------
// KR-REQ-11.07: root, timestamp, snapshot and targets through the qualified client
// ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn kr_req_11_07_a_generation_verifies_through_the_qualified_client() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = Generation::build(home.path(), GenerationSpec::default()).await;
    let mut catalogue = enrolled(
        home.path(),
        &generation,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .await;

    let outcome = catalogue
        .sync(&repository())
        .await
        .expect("a verified generation");
    assert_eq!(outcome.generation.get(), 1);
    assert_eq!(outcome.entries, 1);
    assert_eq!(
        outcome.mirrored_payloads, 0,
        "a sync fetches metadata, not payloads"
    );

    let index = catalogue.index(&repository()).expect("an activated index");
    assert_eq!(index.entries.len(), 1);
    assert_eq!(index.entries[0].plugin_id, plugin());
}

/// A generation published under a folder whose name holds a caret, and its two locations as the
/// text a person types for them. `url` 2.5.9 writes a caret in a path as `%5E`, where 2.5.8 kept
/// it, so the text is the locations' own with the caret put back.
async fn at_a_caret(home: &std::path::Path) -> (Generation, String, String) {
    let folder = home.join("repo^name");
    std::fs::create_dir(&folder).expect("a folder with a caret in its name");
    let generation = Generation::build(&folder, GenerationSpec::default()).await;
    let typed = |location: url::Url| location.as_str().replace("%5E", "^");
    let metadata = typed(generation.metadata_url());
    let targets = typed(generation.targets_url());
    assert!(
        metadata.contains("/repo^name/") && targets.contains("/repo^name/"),
        "{metadata} and {targets} hold the caret the person typed"
    );
    (generation, metadata, targets)
}

/// The enrolment of the repository at the locations a person typed, parsed as the controller
/// parses them.
fn enrolment_at(generation: &Generation, metadata: &str, targets: &str) -> Enrolment {
    Enrolment::new(
        repository(),
        RepositoryKind::Local,
        url::Url::parse(metadata).expect("a location"),
        url::Url::parse(targets).expect("a location"),
        generation.root_bytes(),
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .expect("an enrollable repository")
}

/// What a sync of the repository came to: its generation and its entries, or why it failed.
async fn synced(catalogue: &mut Catalogue) -> Result<(u64, usize), String> {
    catalogue
        .sync(&repository())
        .await
        .map(|outcome| (outcome.generation.get(), outcome.entries))
        .map_err(|error| error.to_string())
}

/// A local repository in a folder whose name holds a caret syncs from the locations a person typed
/// for it: the caret the person wrote is the one in the folder's name, whatever `url` writes it as.
#[tokio::test]
async fn a_repository_in_a_folder_with_a_caret_syncs_from_the_locations_a_person_typed() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let (generation, metadata, targets) = at_a_caret(home.path()).await;
    let mut catalogue = Catalogue::with_broker(
        &home.path().join("catalogue"),
        Arc::new(kr_plugin_catalogue::UnboundBroker),
        local(),
    )
    .expect("an openable catalogue");
    catalogue
        .enrol(enrolment_at(&generation, &metadata, &targets), true)
        .expect("the owner adopted the root");

    assert_eq!(synced(&mut catalogue).await, Ok((1, 1)));
}

/// An enrolment saved with a caret in its folder, as a release that kept the caret wrote it, syncs
/// once this host has read it again: the text is parsed again whenever the record is read.
#[tokio::test]
async fn an_enrolment_saved_with_a_caret_in_its_folder_syncs_after_it_is_read_again() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let (generation, metadata, targets) = at_a_caret(home.path()).await;
    let root = home.path().join("catalogue");
    {
        let mut catalogue =
            Catalogue::with_broker(&root, Arc::new(kr_plugin_catalogue::UnboundBroker), local())
                .expect("an openable catalogue");
        catalogue
            .enrol(enrolment_at(&generation, &metadata, &targets), true)
            .expect("the owner adopted the root");
    }
    let connection = rusqlite::Connection::open(root.join("catalogue.sqlite3"))
        .expect("the catalogue's database");
    connection
        .execute(
            "UPDATE enrolments SET metadata_url = ?1, targets_url = ?2",
            rusqlite::params![metadata, targets],
        )
        .expect("the record as it was saved");
    let saved: (String, String) = connection
        .query_row(
            "SELECT metadata_url, targets_url FROM enrolments",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("one enrolment");
    assert_eq!(saved, (metadata, targets), "the caret is saved as typed");
    drop(connection);

    let mut reopened =
        Catalogue::with_broker(&root, Arc::new(kr_plugin_catalogue::UnboundBroker), local())
            .expect("an openable catalogue");
    assert_eq!(synced(&mut reopened).await, Ok((1, 1)));
}

/// KR-REQ-25.21: metadata signed by a root this host did not adopt is refused, and nothing is
/// activated, so a catalogue record is trusted only when its signature verifies.
///
/// KR-REQ-18.06, the registry's signature: the adapter registry is this signed catalogue, and the
/// sync of one whose metadata does not verify under the root the host adopted ends in
/// `RepositoryUntrusted`, with no index activated for the repository.
#[tokio::test]
async fn kr_req_11_07_metadata_signed_by_another_root_is_refused() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = Generation::build(home.path(), GenerationSpec::default()).await;
    // A root this host adopted, over keys that signed nothing in this generation.
    let stranger =
        Generation::build(&home.path().join("stranger"), GenerationSpec::default()).await;

    let mut catalogue = Catalogue::open(&home.path().join("catalogue"), local()).expect("openable");
    let enrolment = Enrolment::new(
        repository(),
        RepositoryKind::Community,
        generation.metadata_url(),
        generation.targets_url(),
        stranger.root_bytes(),
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .expect("an enrollable repository");
    catalogue.enrol(enrolment, true).expect("adopted");

    let refusal = catalogue
        .sync(&repository())
        .await
        .expect_err("another root");
    assert_eq!(refusal.code(), ErrorCode::RepositoryUntrusted);
    assert!(
        catalogue.index(&repository()).is_err(),
        "nothing is activated when verification fails"
    );
}

/// KR-REQ-25.21: a package file whose bytes are not the ones the signed metadata pins is refused
/// at install, before anything is written.
#[tokio::test]
async fn kr_req_11_07_a_tampered_target_does_not_verify() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = Generation::build(home.path(), GenerationSpec::default()).await;
    let mut catalogue = enrolled(
        home.path(),
        &generation,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .await;
    catalogue
        .sync(&repository())
        .await
        .expect("a verified generation");

    // The bytes under a signed name are replaced after the metadata was written.
    let manifest = generation
        .targets_dir()
        .join("packages/kalareach/example-declarative/0.1.0/plugin.json");
    let original = std::fs::read(&manifest).expect("readable");
    let mut tampered = original.clone();
    tampered.extend_from_slice(b"\n");
    std::fs::write(&manifest, &tampered).expect("writable");

    let refusal = catalogue
        .activate_package(
            &repository(),
            &plugin(),
            &version(),
            FetchReason::ExplicitInstall,
        )
        .await
        .expect_err("a tampered target");
    assert!(
        matches!(
            refusal,
            CatalogueError::Integrity { .. } | CatalogueError::Untrusted { .. }
        ),
        "{refusal}"
    );
    std::fs::write(&manifest, &original).expect("writable");
}

// ---------------------------------------------------------------------------------------------
// KR-REQ-11.08: delegation scope, pinning, terminating roles, bounded depth, revocation
// ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn kr_req_11_08_vendor_delegations_verify_and_each_names_one_publisher() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = Generation::build(
        home.path(),
        GenerationSpec {
            delegations: vec![
                (
                    "vendor".to_owned(),
                    "packages/kalareach/*/*/*".to_owned(),
                    false,
                ),
                (
                    "vendor-stable".to_owned(),
                    "packages/kalareach/example-declarative/*/*".to_owned(),
                    true,
                ),
            ],
            ..GenerationSpec::default()
        },
    )
    .await;
    let mut catalogue = enrolled(
        home.path(),
        &generation,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .await;

    let outcome = catalogue
        .sync(&repository())
        .await
        .expect("a verified generation");
    let roles: Vec<&str> = outcome
        .delegations
        .iter()
        .map(|(role, _)| role.as_str())
        .collect();
    assert!(roles.contains(&"vendor"), "{roles:?}");
    assert!(roles.contains(&"vendor-stable"), "{roles:?}");
    assert_eq!(outcome.delegations.len(), 2);
    for (_, publisher) in &outcome.delegations {
        assert_eq!(publisher, "kalareach");
    }

    // The generation still resolves its targets through the delegation search, so what the index
    // declares is what a read would actually reach.
    catalogue
        .activate_package(
            &repository(),
            &plugin(),
            &version(),
            FetchReason::ExplicitInstall,
        )
        .await
        .expect("the package resolves through the delegations");
}

#[tokio::test]
async fn kr_req_11_08_nested_two_level_delegation_resolves_package_from_leaf() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = Generation::build(
        home.path(),
        GenerationSpec {
            nested_delegation: true,
            empty_leaf: false,
            ..GenerationSpec::default()
        },
    )
    .await;
    let mut catalogue = enrolled(
        home.path(),
        &generation,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .await;

    let outcome = catalogue
        .sync(&repository())
        .await
        .expect("a verified generation with nested delegations");

    let roles: Vec<&str> = outcome
        .delegations
        .iter()
        .map(|(role, _)| role.as_str())
        .collect();
    assert!(roles.contains(&"vendor"), "{roles:?}");
    assert!(roles.contains(&"vendor-leaf"), "{roles:?}");
    assert_eq!(outcome.delegations.len(), 2);

    catalogue
        .activate_package(
            &repository(),
            &plugin(),
            &version(),
            FetchReason::ExplicitInstall,
        )
        .await
        .expect("the package resolves through two levels of delegation");
}

#[tokio::test]
async fn kr_req_11_08_terminating_miss_in_leaf_fails_package_resolution() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = Generation::build(
        home.path(),
        GenerationSpec {
            nested_delegation: true,
            empty_leaf: true,
            ..GenerationSpec::default()
        },
    )
    .await;
    let mut catalogue = enrolled(
        home.path(),
        &generation,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .await;

    // Because the leaf role has no package targets and is terminating, the package target
    // cannot be resolved through delegation, so sync must reject the generation as untrusted.
    let refusal = catalogue
        .sync(&repository())
        .await
        .expect_err("terminating miss in leaf must fail");
    assert_eq!(refusal.code(), ErrorCode::RepositoryUntrusted);
    assert!(
        refusal
            .to_string()
            .contains("could not be resolved through delegation"),
        "{refusal}"
    );
}

/// A delegation chain at the bound verifies and resolves its package through every level. One role
/// deeper is refused before the client asks for that role's document, so a repository cannot make
/// a host fetch and verify a level it would refuse anyway. Both hold whether or not the root
/// publishes consistent snapshots, which name every role's document with its version in front.
#[tokio::test]
async fn kr_req_11_08_a_role_past_the_depth_bound_is_refused_before_its_document_is_fetched() {
    for consistent_snapshot in [false, true] {
        for (depth, permitted) in [(3usize, true), (4, false)] {
            let home = tempfile::tempdir().expect("a temporary directory");
            let generation = Generation::build(
                home.path(),
                GenerationSpec {
                    delegation_chain: depth,
                    consistent_snapshot,
                    ..GenerationSpec::default()
                },
            )
            .await;
            let mut catalogue = enrolled(
                home.path(),
                &generation,
                RepositoryBudgets::defaults(),
                CapabilityCeiling::default_ceiling(),
            )
            .await;
            let watched = Watched::default();
            catalogue.set_transport(Arc::new(watched.clone()));
            let outcome = catalogue.sync(&repository()).await;
            let fetched = watched.fetched.lock().expect("the list").clone();
            let requested = |role: &str| {
                let file = if consistent_snapshot {
                    format!("/1.{role}.json")
                } else {
                    format!("/{role}.json")
                };
                fetched.iter().any(|url| url.path().ends_with(&file))
            };
            let case = format!("depth {depth}, consistent snapshots {consistent_snapshot}");
            let deepest = format!("level-{depth}");
            if permitted {
                let outcome = outcome.unwrap_or_else(|refusal| panic!("{case}: {refusal}"));
                assert_eq!(outcome.delegations.len(), depth, "{case}");
                assert!(requested(&deepest), "{case}: {fetched:?}");
                catalogue
                    .activate_package(
                        &repository(),
                        &plugin(),
                        &version(),
                        FetchReason::ExplicitInstall,
                    )
                    .await
                    .unwrap_or_else(|refusal| panic!("{case}: {refusal}"));
                continue;
            }
            let refusal = outcome.expect_err("a chain past the bound is refused");
            assert_eq!(refusal.code(), ErrorCode::RepositoryUntrusted, "{case}");
            assert!(
                refusal.to_string().contains("deeper than 3 roles"),
                "{case}: {refusal}"
            );
            assert!(requested("level-3"), "{case}: the chain was followed");
            assert!(
                !requested(&deepest),
                "{case}: the role past the bound was fetched: {fetched:?}"
            );
            assert_eq!(
                catalogue.active(&repository()).expect("enrolled"),
                None,
                "{case}"
            );
        }
    }
}

/// A root the client moves to may change whether the repository publishes consistent snapshots,
/// and may carry fields the client does not know, which it signs over and accepts with the rest.
/// The depth bound holds before any fetch all the same, in both directions: the chain is followed
/// to the bound under the new naming, and the role past it is never requested.
#[tokio::test]
async fn kr_req_11_08_a_root_that_changes_snapshot_naming_keeps_the_depth_bound_before_fetch() {
    for from_consistent in [false, true] {
        for (depth, permitted) in [(3usize, true), (4, false)] {
            let home = tempfile::tempdir().expect("a temporary directory");
            let first = Generation::build(
                home.path(),
                GenerationSpec {
                    consistent_snapshot: from_consistent,
                    ..GenerationSpec::default()
                },
            )
            .await;
            let mut catalogue = enrolled(
                home.path(),
                &first,
                RepositoryBudgets::defaults(),
                CapabilityCeiling::default_ceiling(),
            )
            .await;
            catalogue
                .sync(&repository())
                .await
                .expect("the first generation");
            first
                .rotate_to(GenerationSpec {
                    generation: 2,
                    delegation_chain: depth,
                    consistent_snapshot: !from_consistent,
                    root_version: 2,
                    root_extra: vec![("delegations".to_owned(), serde_json::json!(false))],
                    ..GenerationSpec::default()
                })
                .await;
            let watched = Watched::default();
            catalogue.set_transport(Arc::new(watched.clone()));
            let outcome = catalogue.sync(&repository()).await;
            let fetched = watched.fetched.lock().expect("the list").clone();
            let requested = |file: &str| {
                fetched
                    .iter()
                    .any(|url| url.path().ends_with(&format!("/{file}")))
            };
            let named = |role: &str| {
                if from_consistent {
                    format!("{role}.json")
                } else {
                    format!("2.{role}.json")
                }
            };
            let case = format!("from consistent snapshots {from_consistent}, depth {depth}");
            assert!(
                requested("2.root.json"),
                "{case}: the rotation was followed"
            );
            if permitted {
                let outcome = outcome.unwrap_or_else(|refusal| panic!("{case}: {refusal}"));
                assert_eq!(outcome.generation.get(), 2, "{case}");
                assert!(requested(&named("level-3")), "{case}: {fetched:?}");
                catalogue
                    .activate_package(
                        &repository(),
                        &plugin(),
                        &version(),
                        FetchReason::ExplicitInstall,
                    )
                    .await
                    .unwrap_or_else(|refusal| panic!("{case}: {refusal}"));
                continue;
            }
            let refusal = outcome.expect_err("a chain past the bound is refused");
            assert!(
                refusal.to_string().contains("deeper than 3 roles"),
                "{case}: {refusal}"
            );
            assert!(
                requested(&named("level-3")),
                "{case}: the chain was followed under the new naming: {fetched:?}"
            );
            assert!(
                !requested("level-4.json") && !requested("2.level-4.json"),
                "{case}: the role past the bound was fetched: {fetched:?}"
            );
        }
    }
}

#[tokio::test]
async fn kr_req_11_07_root_key_rotation_advances_and_withholding_rotated_root_fails() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = Generation::build(home.path(), GenerationSpec::default()).await;
    let mut catalogue = enrolled(
        home.path(),
        &generation,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .await;

    // Sync generation 1 under root v1
    catalogue
        .sync(&repository())
        .await
        .expect("sync generation 1");

    let initial_root = catalogue
        .repository(&repository())
        .expect("readable")
        .expect("enrolled")
        .root
        .clone();
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&initial_root).expect("readable")["signed"]["version"],
        serde_json::json!(1)
    );

    // Rotate root to v2 cross-signed by root v1 and root v2 keys
    let new_keys = KeySet::generate();
    let root_v2_bytes = generation.rotate_root_to_v2(&new_keys).await;

    // A host enrolled with root v1 fails to sync if root v2 is withheld by the repository:
    let home2 = tempfile::tempdir().expect("tempdir");
    let mut catalogue2 =
        Catalogue::open(&home2.path().join("catalogue"), local()).expect("openable");
    let enrolment2 = Enrolment::new(
        repository(),
        RepositoryKind::Official,
        generation.metadata_url(),
        generation.targets_url(),
        initial_root.clone(),
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .expect("enrollable");
    catalogue2
        .enrol(enrolment2, true)
        .expect("enrolled with root v1");

    generation.withhold_root_v2();
    let refusal = catalogue2
        .sync(&repository())
        .await
        .expect_err("withholding root v2 must fail");
    assert_eq!(refusal.code(), ErrorCode::RepositoryUntrusted);

    // Restore root v2 so the generation publishes properly
    generation.restore_root_v2(&root_v2_bytes);

    // Now catalogue2 with root v1 can sync and advance to root v2
    let outcome2 = catalogue2
        .sync(&repository())
        .await
        .expect("sync generation 2 advances root to v2");
    assert_eq!(outcome2.generation.get(), 2);
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(
            &catalogue2
                .repository(&repository())
                .expect("readable")
                .expect("enrolled")
                .root
        )
        .expect("readable"),
        serde_json::from_slice::<serde_json::Value>(&root_v2_bytes).expect("readable")
    );

    // Sync from root v1 advances to root v2
    let outcome = catalogue
        .sync(&repository())
        .await
        .expect("sync generation 2 advances root to v2");
    assert_eq!(outcome.generation.get(), 2);

    let rotated_root = catalogue
        .repository(&repository())
        .expect("readable")
        .expect("enrolled")
        .root
        .clone();
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&rotated_root).expect("readable"),
        serde_json::from_slice::<serde_json::Value>(&root_v2_bytes).expect("readable")
    );
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&rotated_root).expect("readable")["signed"]["version"],
        serde_json::json!(2)
    );

    // Restart retains root v2
    let mut restarted =
        Catalogue::open(&home.path().join("catalogue"), local()).expect("reopenable");
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(
            &restarted
                .repository(&repository())
                .expect("readable")
                .expect("enrolled")
                .root
        )
        .expect("readable"),
        serde_json::from_slice::<serde_json::Value>(&root_v2_bytes).expect("readable")
    );

    // A repository that tries to revert to generation 3 signed by old keys fails against a host on root v2
    generation.rewrite_as(3).await;
    let refusal = restarted
        .sync(&repository())
        .await
        .expect_err("metadata signed with old keys must fail on root v2 host");
    assert_eq!(refusal.code(), ErrorCode::RepositoryUntrusted);
}

#[tokio::test]
async fn kr_req_11_07_the_verified_root_is_what_the_next_load_starts_from() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = Generation::build(home.path(), GenerationSpec::default()).await;
    let adopted = generation.root_bytes();
    let mut catalogue = enrolled(
        home.path(),
        &generation,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .await;
    catalogue
        .sync(&repository())
        .await
        .expect("a verified generation");

    // The root this host now holds is the one verification arrived at, written where the client
    // reads one from, so a restart starts from it rather than from the bytes first adopted.
    let held = catalogue
        .repository(&repository())
        .expect("readable")
        .expect("enrolled")
        .root
        .clone();
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&held).expect("readable")["signed"]["version"],
        serde_json::json!(1)
    );
    assert!(!adopted.is_empty());

    let reopened = Catalogue::open(&home.path().join("catalogue"), local()).expect("openable");
    assert_eq!(
        reopened
            .repository(&repository())
            .expect("readable")
            .expect("enrolled")
            .root,
        held
    );
}

/// KR-REQ-25.21: a payload is fetched only as the accepted generation names it, so what a host
/// installs is what verification decided.
#[tokio::test]
async fn kr_req_11_05_a_payload_is_fetched_only_out_of_the_accepted_generation() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let first = Generation::build(home.path(), GenerationSpec::default()).await;
    let mut catalogue = enrolled(
        home.path(),
        &first,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .await;
    catalogue.sync(&repository()).await.expect("generation one");

    // The repository publishes a second generation in place of the first, whose package files are
    // gone. This host has not accepted the second, so nothing is fetched out of it: the payload is
    // fetched as the first generation named it, and its absence is the answer, not a quiet
    // substitution.
    let second = Generation::build(
        &home.path().join("second"),
        GenerationSpec {
            generation: 2,
            package_version: "0.2.0".to_owned(),
            keys: Some(first.keys()),
            ..GenerationSpec::default()
        },
    )
    .await;
    first.replace_with(&second);

    let refusal = catalogue
        .activate_package(
            &repository(),
            &plugin(),
            &version(),
            FetchReason::ExplicitInstall,
        )
        .await
        .expect_err("a generation this host has not accepted");
    assert_eq!(refusal.code(), ErrorCode::PackageUnavailableOffline);
    assert!(
        refusal
            .to_string()
            .contains("packages/kalareach/example-declarative/0.1.0/"),
        "the absence names the accepted generation's own target: {refusal}"
    );
    let store = catalogue.store(&repository()).expect("enrolled");
    assert!(absent(&store, first.manifest_digest()));
    assert!(absent(&store, second.manifest_digest()));
}

#[tokio::test]
async fn kr_req_11_05_a_matching_application_alone_authorises_no_fetch() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = Generation::build(home.path(), GenerationSpec::default()).await;
    let mut catalogue = enrolled(
        home.path(),
        &generation,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .await;
    catalogue
        .sync(&repository())
        .await
        .expect("a verified generation");

    // Nothing is installed, so an activation has nothing to be an activation of.
    let refusal = catalogue
        .activate_package_scoped(
            &repository(),
            Some(environment()),
            &plugin(),
            &version(),
            Some(generation.manifest_digest()),
            FetchReason::AuthorisedActivation,
        )
        .await
        .expect_err("not installed and enabled");
    assert_eq!(refusal.code(), ErrorCode::PackageUnavailableOffline);
    assert!(
        refusal.to_string().contains("does not authorise"),
        "{refusal}"
    );

    // An activation that names neither the environment nor the package hash claims an authority
    // it has not identified, and is refused before any installation is looked at.
    let refusal = catalogue
        .activate_package(
            &repository(),
            &plugin(),
            &version(),
            FetchReason::AuthorisedActivation,
        )
        .await
        .expect_err("an activation that names no installation");
    assert_eq!(refusal.code(), ErrorCode::InvalidArgument);
    assert!(
        refusal.to_string().contains("exact package hash"),
        "{refusal}"
    );

    // Nor does a repository that does not keep a mirror fetch one as though it did.
    let refusal = catalogue
        .activate_package(
            &repository(),
            &plugin(),
            &version(),
            FetchReason::FullOfflineMirror,
        )
        .await
        .expect_err("no mirror setting");
    assert!(
        refusal.to_string().contains("full offline mirror"),
        "{refusal}"
    );
}

#[tokio::test]
async fn kr_req_11_09_an_installed_package_is_enabled_without_its_repository() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = Generation::build(home.path(), GenerationSpec::default()).await;
    let mut catalogue = enrolled(
        home.path(),
        &generation,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .await;
    catalogue
        .sync(&repository())
        .await
        .expect("a verified generation");
    catalogue
        .install(
            &repository(),
            environment(),
            &plugin(),
            &version(),
            generation.manifest_digest(),
            InstallationGrant::none(),
        )
        .await
        .expect("installable");

    generation.take_offline();

    // The package is here, at the hash it was installed at, so enabling it reads no metadata.
    let enabled = catalogue
        .set_enabled(environment(), &plugin(), true)
        .await
        .expect("what is installed is enablable offline");
    assert!(enabled.enabled);
    // And what it may do is answered from what was recorded at installation.
    let decisions = catalogue
        .capabilities(environment(), &plugin())
        .expect("readable offline");
    assert!(!decisions.is_empty());
}

#[test]
fn a_repository_this_host_cannot_fetch_is_refused_by_name() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let mut catalogue = Catalogue::open(&home.path().join("catalogue"), local()).expect("openable");
    assert!(catalogue.fetches_network());
    catalogue.set_fetches_network(false);
    assert!(!catalogue.fetches_network());
    let enrolment = Enrolment::new(
        repository(),
        RepositoryKind::Official,
        url("https://plugins.example/metadata/"),
        url("https://plugins.example/targets/"),
        b"a root".to_vec(),
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .expect("enrollable");
    catalogue.enrol(enrolment, true).expect("adopted");

    let refusal = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a runtime")
        .block_on(catalogue.sync(&repository()))
        .expect_err("no network transport");
    assert_eq!(refusal.code(), ErrorCode::PackageUnavailableOffline);
    assert!(refusal.to_string().contains("local mirror"), "{refusal}");
}

#[tokio::test]
async fn kr_req_11_08_a_delegation_outside_its_publisher_refuses_the_generation() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = Generation::build(
        home.path(),
        GenerationSpec {
            // A vendor role that claims every target, including the index.
            delegations: vec![("greedy".to_owned(), "*".to_owned(), false)],
            ..GenerationSpec::default()
        },
    )
    .await;
    let mut catalogue = enrolled(
        home.path(),
        &generation,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .await;

    let refusal = catalogue
        .sync(&repository())
        .await
        .expect_err("out of scope");
    assert_eq!(refusal.code(), ErrorCode::RepositoryUntrusted);
    assert!(refusal.to_string().contains("outside"), "{refusal}");
}

#[tokio::test]
async fn kr_req_11_08_an_older_generation_is_a_rollback_and_the_current_one_stays() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let second = Generation::build(
        home.path(),
        GenerationSpec {
            generation: 2,
            ..GenerationSpec::default()
        },
    )
    .await;
    let mut catalogue = enrolled(
        home.path(),
        &second,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .await;
    catalogue.sync(&repository()).await.expect("generation two");
    assert_eq!(
        catalogue
            .index(&repository())
            .expect("activated")
            .generation
            .get(),
        2
    );

    // The repository is replaced in place by an earlier generation, keys and all.
    second.rewrite_as(1).await;
    let refusal = catalogue.sync(&repository()).await.expect_err("a rollback");
    assert!(
        refusal.to_string().contains("rollback") || refusal.to_string().contains("version"),
        "{refusal}"
    );
    assert_eq!(
        catalogue
            .index(&repository())
            .expect("activated")
            .generation
            .get(),
        2,
        "the current generation stays usable"
    );
}

/// A role that ends the search names no package, and a later sibling over the same paths holds
/// one: the client stops at the first role, so the package resolves through none and the generation
/// is refused. The same generation with a first role that does not end the search resolves the
/// package through the sibling, so the refusal is the terminating role's and not the layout's.
#[tokio::test]
async fn kr_req_11_08_a_terminating_role_ends_a_search_a_later_sibling_could_answer() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let ending = Generation::build(
        home.path(),
        GenerationSpec {
            shadow_role: Some(true),
            ..GenerationSpec::default()
        },
    )
    .await;
    let mut catalogue = enrolled(
        home.path(),
        &ending,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .await;
    let refusal = catalogue
        .sync(&repository())
        .await
        .expect_err("the first role ends the search before the sibling that holds the package");
    assert_eq!(refusal.code(), ErrorCode::RepositoryUntrusted);
    assert!(
        refusal
            .to_string()
            .contains("could not be resolved through delegation"),
        "{refusal}"
    );
    assert!(
        catalogue.index(&repository()).is_err(),
        "nothing is activated when a package resolves through no role"
    );

    let other = tempfile::tempdir().expect("a temporary directory");
    let passing = Generation::build(
        other.path(),
        GenerationSpec {
            shadow_role: Some(false),
            ..GenerationSpec::default()
        },
    )
    .await;
    let mut catalogue = enrolled(
        other.path(),
        &passing,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .await;
    let outcome = catalogue
        .sync(&repository())
        .await
        .expect("the search goes on to the sibling that holds the package");
    let roles: BTreeSet<&str> = outcome
        .delegations
        .iter()
        .map(|(role, _)| role.as_str())
        .collect();
    assert_eq!(roles, BTreeSet::from(["shadow", "holder"]));
    catalogue
        .activate_package(
            &repository(),
            &plugin(),
            &version(),
            FetchReason::ExplicitInstall,
        )
        .await
        .expect("the package resolves through the later sibling");
}

/// A newer targets version that no longer carries the delegation that signed a package is not
/// accepted, and the generation this host accepted before it stays active with its installed
/// package. Under the same root the client refuses it as a rollback of the role the older snapshot
/// listed. Under a rotated root, which starts the snapshot's versions again, the metadata is
/// accepted and the refusal is that the index lists a package no role signs. The same newer
/// generation that keeps the delegation is accepted, so the refusal is the removal's.
#[tokio::test]
async fn kr_req_11_08_a_delegation_a_newer_targets_version_removes_stops_resolving_its_packages() {
    for rotated in [false, true] {
        let home = tempfile::tempdir().expect("a temporary directory");
        let generation = Generation::build(
            home.path(),
            GenerationSpec {
                delegation_chain: 1,
                ..GenerationSpec::default()
            },
        )
        .await;
        let mut catalogue = enrolled(
            home.path(),
            &generation,
            RepositoryBudgets::defaults(),
            CapabilityCeiling::default_ceiling(),
        )
        .await;
        catalogue.sync(&repository()).await.expect("generation one");
        catalogue
            .install(
                &repository(),
                environment(),
                &plugin(),
                &version(),
                generation.manifest_digest(),
                InstallationGrant::none(),
            )
            .await
            .expect("installed out of the accepted generation");

        // A rotated root is the same root for both of generation two's publications.
        let next_keys = KeySet::generate();
        // Generation two lists the package and names no role that signs it.
        let removed = GenerationSpec {
            generation: 2,
            package_unsigned: true,
            root_version: if rotated { 2 } else { 1 },
            keys: rotated.then(|| next_keys.clone()),
            ..GenerationSpec::default()
        };
        if rotated {
            generation.rotate_to(removed).await;
        } else {
            generation.rewrite_with(removed).await;
        }
        let refusal = catalogue
            .sync(&repository())
            .await
            .expect_err("the delegation is gone");
        assert_eq!(refusal.code(), ErrorCode::RepositoryUntrusted, "{rotated}");
        let expected = if rotated {
            "could not be resolved through delegation"
        } else {
            "appears in snapshot version 1 but not version 2"
        };
        assert!(
            refusal.to_string().contains(expected),
            "rotated {rotated}: {refusal}"
        );
        assert_eq!(
            catalogue
                .index(&repository())
                .expect("activated")
                .generation
                .get(),
            1,
            "rotated {rotated}: the accepted generation stays active"
        );
        let store = catalogue.store(&repository()).expect("enrolled");
        assert!(complete(&store, generation.manifest_digest()));
        catalogue
            .activate_package(
                &repository(),
                &plugin(),
                &version(),
                FetchReason::ExplicitInstall,
            )
            .await
            .expect("the accepted generation still resolves its package through its delegation");

        // Control: generation two that keeps the delegation is accepted.
        let kept = GenerationSpec {
            generation: 2,
            delegation_chain: 1,
            root_version: if rotated { 2 } else { 1 },
            keys: rotated.then_some(next_keys),
            ..GenerationSpec::default()
        };
        if rotated {
            generation.rotate_to(kept).await;
        } else {
            generation.rewrite_with(kept).await;
        }
        catalogue
            .sync(&repository())
            .await
            .expect("a newer generation that keeps the delegation");
        assert_eq!(
            catalogue
                .index(&repository())
                .expect("activated")
                .generation
                .get(),
            2,
            "rotated {rotated}"
        );
    }
}

// ---------------------------------------------------------------------------------------------
// KR-REQ-25.21: signed catalogue records are verified before anything is installed
// ---------------------------------------------------------------------------------------------

/// Makes the index name another hash for the presentation than the one the signed metadata pins.
fn names_another_payload_hash(entry: &mut kr_plugin_sdk::catalogue::IndexEntry) {
    let payload = entry
        .payloads
        .iter_mut()
        .find(|payload| payload.role == kr_plugin_sdk::plugin::PayloadRole::Presentation)
        .expect("the example carries a presentation");
    payload.digest = PayloadDigest::of(b"a payload the signed metadata does not pin");
}

/// An index that names a payload hash the signed metadata does not pin is refused when the
/// generation is verified, before any of it is kept: what an index says about a payload is checked
/// against what the metadata pins, so a payload is never fetched under a hash only the index
/// vouches for.
#[tokio::test]
async fn kr_req_25_21_an_index_that_names_a_payload_hash_the_signed_metadata_does_not_pin_is_refused()
 {
    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = Generation::build(
        home.path(),
        GenerationSpec {
            edit_entry: Some(names_another_payload_hash),
            ..GenerationSpec::default()
        },
    )
    .await;
    let mut catalogue = enrolled(
        home.path(),
        &generation,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .await;
    let refusal = catalogue
        .sync(&repository())
        .await
        .expect_err("the index and the metadata disagree about a payload");
    assert_eq!(refusal.code(), ErrorCode::AttachmentIntegrity);
    assert!(
        refusal
            .to_string()
            .contains("is not the payload the index declares"),
        "{refusal}"
    );
    assert!(catalogue.index(&repository()).is_err(), "nothing activated");
    assert!(index_documents(&catalogue).is_empty(), "nothing kept");
}

/// Bytes under a payload's name whose hash the signed index does not name are refused at install,
/// the same length as the signed ones, so it is the hash that refuses them. Nothing reaches the
/// store, and the same package installs once the signed bytes are back.
#[tokio::test]
async fn kr_req_25_21_a_payload_whose_hash_the_signed_index_does_not_name_never_reaches_the_store()
{
    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = Generation::build(home.path(), GenerationSpec::default()).await;
    let mut catalogue = enrolled(
        home.path(),
        &generation,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .await;
    catalogue
        .sync(&repository())
        .await
        .expect("a verified generation");

    let presentation = generation
        .targets_dir()
        .join("packages/kalareach/example-declarative/0.1.0")
        .join(kr_plugin_sdk::package::PRESENTATION_FILE);
    let signed = std::fs::read(&presentation).expect("readable");
    let mut substituted = signed.clone();
    let last = substituted.len() - 1;
    substituted[last] ^= 0x01;
    assert_eq!(substituted.len(), signed.len());
    std::fs::write(&presentation, &substituted).expect("writable");

    let refusal = catalogue
        .install(
            &repository(),
            environment(),
            &plugin(),
            &version(),
            generation.manifest_digest(),
            InstallationGrant::none(),
        )
        .await
        .expect_err("bytes the signed index does not name");
    assert!(
        matches!(
            refusal,
            CatalogueError::Integrity { .. } | CatalogueError::Untrusted { .. }
        ),
        "{refusal}"
    );
    let store = catalogue.store(&repository()).expect("enrolled");
    assert!(absent(&store, generation.manifest_digest()));
    assert!(
        !store
            .holds_payload(PayloadDigest::of(&substituted), substituted.len() as u64)
            .expect("readable"),
        "the substituted bytes were not kept"
    );
    assert!(
        catalogue.installations().expect("readable").is_empty(),
        "nothing is recorded as installed"
    );

    std::fs::write(&presentation, &signed).expect("writable");
    catalogue
        .install(
            &repository(),
            environment(),
            &plugin(),
            &version(),
            generation.manifest_digest(),
            InstallationGrant::none(),
        )
        .await
        .expect("the signed bytes install");
    assert!(complete(&store, generation.manifest_digest()));
}

/// A generation whose index is altered after it was signed is refused, whatever the alteration is,
/// and the accepted generation stays: here a revocation stripped from the index a repository
/// published, which would let a withdrawn release be installed again.
#[tokio::test]
async fn kr_req_25_21_a_revocation_stripped_from_a_signed_index_is_refused_and_the_accepted_one_stays()
 {
    let home = tempfile::tempdir().expect("a temporary directory");
    let first = Generation::build(home.path(), GenerationSpec::default()).await;
    let mut catalogue = enrolled(
        home.path(),
        &first,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .await;
    catalogue.sync(&repository()).await.expect("generation one");
    let kept = index_documents(&catalogue);

    let second = same_package_again(home.path(), &first, 2, Some(revoke)).await;
    first.replace_with(&second);
    let index = first.targets_dir().join("index.json");
    let published = std::fs::read(&index).expect("readable");
    let mut document: serde_json::Value = serde_json::from_slice(&published).expect("an index");
    assert!(
        !document["entries"][0]["revocation"].is_null(),
        "generation two revokes the release"
    );
    // The document written out again unedited is the signed bytes, so only the edit below can be
    // what the metadata refuses.
    let mut written = serde_json::to_vec(&document).expect("serialisable");
    written.push(b'\n');
    assert_eq!(written, published, "an unedited document is the signed one");
    document["entries"][0]["revocation"] = serde_json::Value::Null;
    let mut stripped = serde_json::to_vec(&document).expect("serialisable");
    stripped.push(b'\n');
    std::fs::write(&index, &stripped).expect("writable");

    let refusal = catalogue
        .sync(&repository())
        .await
        .expect_err("an index that is not the one signed");
    assert!(
        matches!(
            refusal,
            CatalogueError::Integrity { .. } | CatalogueError::Untrusted { .. }
        ),
        "{refusal}"
    );
    assert_eq!(
        catalogue
            .index(&repository())
            .expect("activated")
            .generation
            .get(),
        1,
        "the accepted generation stays"
    );
    assert_eq!(index_documents(&catalogue), kept, "nothing new was kept");

    // Control: the index as it was signed is accepted, revocation and all.
    std::fs::write(&index, &published).expect("writable");
    catalogue
        .sync(&repository())
        .await
        .expect("the generation as it was signed");
    let entry = catalogue
        .index(&repository())
        .expect("activated")
        .entries
        .into_iter()
        .next()
        .expect("an entry");
    assert!(!entry.accepts_new_bindings(), "the revocation is kept");
}

// ---------------------------------------------------------------------------------------------
// KR-REQ-11.09: expiry blocks new generations; pinned packages stay usable offline
// ---------------------------------------------------------------------------------------------

/// KR-REQ-25.21: a package pinned on its hash stays usable when a newer generation is refused.
#[tokio::test]
async fn kr_req_11_09_expired_metadata_blocks_a_new_generation_and_leaves_the_old_one_usable() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = Generation::build(home.path(), GenerationSpec::default()).await;
    let mut catalogue = enrolled(
        home.path(),
        &generation,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .await;
    catalogue
        .sync(&repository())
        .await
        .expect("a verified generation");
    catalogue
        .install(
            &repository(),
            environment(),
            &plugin(),
            &version(),
            generation.manifest_digest(),
            InstallationGrant::none(),
        )
        .await
        .expect("installable");
    catalogue
        .pin_package(environment(), &plugin(), Some(generation.manifest_digest()))
        .expect("pinnable");

    // The repository publishes a newer generation whose metadata has already expired.
    generation.rewrite_expired(2).await;
    let refusal = catalogue
        .sync(&repository())
        .await
        .expect_err("expired metadata");
    assert_eq!(refusal.code(), ErrorCode::RepositoryUntrusted);
    assert!(
        matches!(refusal, CatalogueError::MetadataExpired { .. }),
        "{refusal}"
    );

    // Everything already here still works, with no network and no metadata read at all.
    let index = catalogue.index(&repository()).expect("the previous index");
    assert_eq!(index.generation.get(), 1);
    assert_eq!(
        catalogue
            .search(&repository(), "", 10)
            .expect("offline search")
            .len(),
        1
    );
    let installation = catalogue
        .installation(environment(), &plugin())
        .expect("readable")
        .expect("still installed");
    assert!(installation.pinned);
    assert_eq!(installation.package_digest, generation.manifest_digest());
    let store = catalogue.store(&repository()).expect("enrolled");
    assert!(complete(&store, generation.manifest_digest()));
}

// ---------------------------------------------------------------------------------------------
// KR-REQ-11.05: an uncached payload is unavailable offline, never a fictitious capability
// ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn kr_req_11_05_an_uncached_payload_is_unavailable_offline() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = Generation::build(home.path(), GenerationSpec::default()).await;
    let mut catalogue = enrolled(
        home.path(),
        &generation,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .await;
    catalogue
        .sync(&repository())
        .await
        .expect("a verified generation");

    // The metadata is here and searchable; the payloads are not, and the repository is gone.
    assert_eq!(
        catalogue
            .search(&repository(), "", 10)
            .expect("offline")
            .len(),
        1
    );
    generation.take_offline();

    let refusal = catalogue
        .activate_package(
            &repository(),
            &plugin(),
            &version(),
            FetchReason::ExplicitInstall,
        )
        .await
        .expect_err("nothing to fetch from");
    assert_eq!(
        refusal.code(),
        ErrorCode::PackageUnavailableOffline,
        "the refusal is an absence of bytes, not a capability this host invented: {refusal}"
    );

    // The index is still whole. The absence is of bytes, not of the catalogue.
    let index = catalogue
        .index(&repository())
        .expect("the index is still here");
    assert_eq!(index.entries.len(), 1);
}

// ---------------------------------------------------------------------------------------------
// KR-REQ-11.06: full mirror, atomic activation, interrupted fetch
// ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn kr_req_11_06_the_full_offline_mirror_setting_fetches_every_payload() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = Generation::build(home.path(), GenerationSpec::default()).await;
    let mut budgets = RepositoryBudgets::defaults();
    budgets.full_offline_mirror = true;
    let mut catalogue = enrolled(
        home.path(),
        &generation,
        budgets,
        CapabilityCeiling::default_ceiling(),
    )
    .await;

    let outcome = catalogue
        .sync(&repository())
        .await
        .expect("a verified generation");
    assert!(
        outcome.mirrored_payloads >= 2,
        "a mirror fetches the manifest and every payload: {}",
        outcome.mirrored_payloads
    );

    // With every payload cached, the repository can go away and an activation still succeeds.
    generation.take_offline();
    catalogue
        .activate_package(
            &repository(),
            &plugin(),
            &version(),
            FetchReason::ExplicitInstall,
        )
        .await
        .expect("every payload is already here");
}

#[tokio::test]
async fn kr_req_11_06_a_corrupt_cached_payload_is_fetched_again_and_never_counts_as_mirrored() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = Generation::build(home.path(), GenerationSpec::default()).await;
    let mut budgets = RepositoryBudgets::defaults();
    budgets.full_offline_mirror = true;
    let mut catalogue = enrolled(
        home.path(),
        &generation,
        budgets,
        CapabilityCeiling::default_ceiling(),
    )
    .await;
    catalogue
        .sync(&repository())
        .await
        .expect("a verified generation");

    let index = catalogue.index(&repository()).expect("an activated index");
    let entry = index.entries.first().expect("one indexed package").clone();
    let payload = entry.payloads.first().expect("one payload").clone();
    let object = catalogue
        .store(&repository())
        .expect("enrolled")
        .payload_path(payload.digest);
    let cached = std::fs::read(&object).expect("a mirrored payload");

    // An interrupted write leaves the content hash's own name with the wrong bytes behind it.
    std::fs::write(&object, &cached[..cached.len() / 2]).expect("a truncated object");
    let outcome = catalogue
        .sync(&repository())
        .await
        .expect("a verified generation");
    assert!(
        outcome.mirrored_payloads >= 1,
        "a corrupt object is fetched again rather than skipped: {}",
        outcome.mirrored_payloads
    );
    assert_eq!(
        std::fs::read(&object).expect("a repaired payload"),
        cached,
        "the mirror replaces the object with the bytes the generation names"
    );

    // With the object corrupt and the repository no longer able to supply it, the sync refuses
    // rather than leaving a file of the right name in a set it calls complete.
    std::fs::write(&object, &cached[..cached.len() / 2]).expect("a truncated object");
    std::fs::remove_dir_all(generation.targets_dir().join("packages")).expect("removable packages");
    let refusal = catalogue
        .sync(&repository())
        .await
        .expect_err("an incomplete mirror");
    assert_eq!(refusal.code(), ErrorCode::PackageUnavailableOffline);
}

#[tokio::test]
async fn kr_req_11_06_a_mirror_past_its_budget_leaves_the_last_generation_usable() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = Generation::build(home.path(), GenerationSpec::default()).await;
    let mut catalogue = enrolled(
        home.path(),
        &generation,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .await;
    catalogue
        .sync(&repository())
        .await
        .expect("the first generation, with no mirror");

    // The owner turns the mirror on with a payload budget that cannot hold this generation.
    let mut budgets = RepositoryBudgets::defaults();
    budgets.full_offline_mirror = true;
    budgets.payload_cache_bytes = U64::new(64);
    let mut narrowed = catalogue
        .repository(&repository())
        .expect("readable")
        .expect("enrolled")
        .clone();
    narrowed.budgets = budgets;
    catalogue
        .update_enrolment(narrowed, false)
        .expect("a mirror setting enlarges no trust");

    let refusal = catalogue
        .sync(&repository())
        .await
        .expect_err("over the cache budget");
    assert_eq!(refusal.code(), ErrorCode::QuotaExceeded);
    let message = refusal.to_string();
    assert!(message.contains("payload_cache_bytes"), "{message}");
    assert!(
        message.contains("last generation stays usable"),
        "{message}"
    );

    // A mirror that cannot be completed activates nothing, so the generation this host already
    // accepted is the one it is still on, and it is still searchable.
    assert_eq!(
        catalogue
            .search(&repository(), "", 10)
            .expect("offline")
            .len(),
        1
    );
    assert_eq!(
        catalogue
            .index(&repository())
            .expect("activated")
            .generation
            .get(),
        1
    );
}

#[tokio::test]
async fn kr_req_11_06_an_interrupted_package_activation_leaves_the_installed_one_usable() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let first = Generation::build(home.path(), GenerationSpec::default()).await;
    let mut catalogue = enrolled(
        home.path(),
        &first,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .await;
    catalogue
        .sync(&repository())
        .await
        .expect("a verified generation");
    catalogue
        .install(
            &repository(),
            environment(),
            &plugin(),
            &version(),
            first.manifest_digest(),
            InstallationGrant::none(),
        )
        .await
        .expect("installable");
    let installed = first.manifest_digest();

    // The repository publishes a second release whose presentation payload is missing.
    let second = Generation::build(
        &home.path().join("second"),
        GenerationSpec {
            generation: 2,
            package_version: "0.2.0".to_owned(),
            drop_payload: Some("plugin.json".to_owned()),
            keys: Some(first.keys()),
            ..GenerationSpec::default()
        },
    )
    .await;
    first.replace_with(&second);

    catalogue
        .sync(&repository())
        .await
        .expect("the second generation verifies");
    let refusal = catalogue
        .activate_package(
            &repository(),
            &plugin(),
            &PackageVersion::parse("0.2.0").expect("a valid version"),
            FetchReason::ExplicitInstall,
        )
        .await
        .expect_err("a payload that is not there");
    assert!(
        matches!(
            refusal,
            CatalogueError::UnavailableOffline { .. }
                | CatalogueError::NotFound { .. }
                | CatalogueError::UnsafePackage { .. }
        ),
        "{refusal}"
    );

    // The installed package is untouched, on the hash it was installed at.
    let store = catalogue.store(&repository()).expect("enrolled");
    assert!(complete(&store, installed));
    assert_eq!(
        catalogue
            .installation(environment(), &plugin())
            .expect("readable")
            .expect("still installed")
            .package_digest,
        installed
    );
}

// ---------------------------------------------------------------------------------------------
// KR-REQ-11.10: extraction safety and no installation scripts
// ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn kr_req_11_10_case_colliding_declared_names_are_refused_before_a_fetch() {
    let fixtures = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/plugins/invalid/case-colliding-names/package");
    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = Generation::build(
        home.path(),
        GenerationSpec {
            package: Some(fixtures),
            ..GenerationSpec::default()
        },
    )
    .await;
    let mut catalogue = enrolled(
        home.path(),
        &generation,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .await;

    let refusal = catalogue
        .sync(&repository())
        .await
        .expect_err("a case collision");
    assert_eq!(refusal.code(), ErrorCode::RepositoryUntrusted);
    assert!(
        refusal.to_string().contains("case-insensitive"),
        "{refusal}"
    );
}

#[test]
fn kr_req_11_10_an_unsafe_path_never_reaches_an_index_or_a_target_name() {
    // The closed schema is where this is settled. A manifest that declares a traversing path does
    // not parse, so an index cannot carry one, so no fetch is ever started for one.
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/plugins/invalid/unsafe-extraction-path/package/plugin.json");
    let bytes = std::fs::read(manifest).expect("the fixture");
    let refusal = serde_json::from_slice::<kr_plugin_sdk::plugin::PluginManifest>(&bytes)
        .expect_err("a traversing path");
    assert!(refusal.to_string().contains("traverse"), "{refusal}");

    // And a target name that traverses is refused even though whoever built the generation chose
    // it, because the remainder is checked against the package path rules rather than trusted.
    let prefix = "packages/kalareach/example-declarative/0.1.0";
    for name in [
        "packages/kalareach/example-declarative/0.1.0/../../../etc/passwd",
        "packages/kalareach/example-declarative/0.1.0/assets/../../escape",
        "packages/other/tool/0.1.0/plugin.json",
    ] {
        assert!(
            kr_plugin_catalogue::extract::relative_target(prefix, name).is_err(),
            "{name} should be refused"
        );
    }
}

#[tokio::test]
async fn kr_req_11_10_activation_writes_data_and_runs_nothing() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = Generation::build(home.path(), GenerationSpec::default()).await;
    let mut catalogue = enrolled(
        home.path(),
        &generation,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .await;
    catalogue
        .sync(&repository())
        .await
        .expect("a verified generation");
    catalogue
        .activate_package(
            &repository(),
            &plugin(),
            &version(),
            FetchReason::ExplicitInstall,
        )
        .await
        .expect("activatable");

    let store = catalogue.store(&repository()).expect("enrolled");
    let directory = store.package_dir(generation.manifest_digest());
    let mut seen = 0usize;
    for entry in walk(&directory) {
        seen += 1;
        let metadata = std::fs::symlink_metadata(&entry).expect("readable");
        assert!(
            metadata.file_type().is_file(),
            "{} is not a regular file",
            entry.display()
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(
                metadata.permissions().mode() & 0o111,
                0,
                "{} was written executable, and sync executes nothing",
                entry.display()
            );
        }
    }
    assert!(seen >= 2, "the package's files are there");
}

fn walk(directory: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut found = Vec::new();
    let mut stack = vec![directory.to_path_buf()];
    while let Some(path) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&path) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else {
                found.push(path);
            }
        }
    }
    found
}

// ---------------------------------------------------------------------------------------------
// KR-REQ-11.11: the repository capability ceiling
// ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn kr_req_11_11_the_default_ceiling_permits_the_three_passive_capabilities_only() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = Generation::build(
        home.path(),
        GenerationSpec {
            capabilities: vec![
                PluginCapability::MetadataMatch,
                PluginCapability::DeclarativePresentation,
                PluginCapability::BrokerSemanticEvents,
                PluginCapability::TranscriptTail,
                PluginCapability::TerminalInput,
                PluginCapability::NativeBridgeInstall,
            ],
            ..GenerationSpec::default()
        },
    )
    .await;
    let mut catalogue = enrolled(
        home.path(),
        &generation,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .await;
    catalogue
        .sync(&repository())
        .await
        .expect("a verified generation");

    // Nothing beyond the three passive capabilities installs without a grant.
    let refusal = catalogue
        .install(
            &repository(),
            environment(),
            &plugin(),
            &version(),
            generation.manifest_digest(),
            InstallationGrant::none(),
        )
        .await
        .expect_err("no grant");
    assert_eq!(refusal.code(), ErrorCode::PluginGrantRequired);

    // A native bridge runs outside the component sandbox and needs the owner's confirmation of
    // this exact package, so a grant that names it does not install it on its own.
    let grant = InstallationGrant::with([
        PluginCapability::TranscriptTail,
        PluginCapability::TerminalInput,
        PluginCapability::NativeBridgeInstall,
    ]);
    let refusal = catalogue
        .install(
            &repository(),
            environment(),
            &plugin(),
            &version(),
            generation.manifest_digest(),
            grant.clone(),
        )
        .await
        .expect_err("a native bridge is not installed unconfirmed");
    assert!(
        matches!(refusal, CatalogueError::OwnerConfirmationRequired { .. }),
        "{refusal:?}"
    );
    assert!(
        catalogue
            .installation(environment(), &plugin())
            .expect("readable")
            .is_none()
    );

    // What each capability needs, decided under the default ceiling.
    let entry = catalogue
        .index(&repository())
        .expect("an activated index")
        .find(&plugin(), &version())
        .expect("the package")
        .clone();
    let decisions = kr_plugin_catalogue::ceiling::decide(
        &entry.capabilities,
        &CapabilityCeiling::default_ceiling(),
        &grant,
    );
    assert_eq!(decisions.len(), 6);
    for decision in &decisions {
        use kr_plugin_catalogue::GrantRequirement as Requirement;
        let expected = match decision.capability {
            PluginCapability::MetadataMatch
            | PluginCapability::DeclarativePresentation
            | PluginCapability::BrokerSemanticEvents => Requirement::WithinCeiling,
            PluginCapability::TranscriptTail => Requirement::RepositoryGrant,
            PluginCapability::NativeBridgeInstall => Requirement::ConfirmedInstallationGrant,
            _ => Requirement::InstallationGrant,
        };
        assert_eq!(
            decision.requirement, expected,
            "{} decided {:?}",
            decision.capability, decision.requirement
        );
    }
}

#[tokio::test]
async fn kr_req_11_11_a_capability_answer_uses_the_ceiling_the_package_came_from() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = Generation::build(
        home.path(),
        GenerationSpec {
            capabilities: vec![
                PluginCapability::MetadataMatch,
                PluginCapability::DeclarativePresentation,
                PluginCapability::BrokerSemanticEvents,
                PluginCapability::TranscriptTail,
            ],
            ..GenerationSpec::default()
        },
    )
    .await;
    let mut catalogue = enrolled(
        home.path(),
        &generation,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .await;

    // A second enrolment of the same generation, trusted with more: a transcript tail needs a
    // repository grant, and this repository has one.
    let wider = RepositoryId::new("wide").expect("a valid repository identifier");
    let enrolment = Enrolment::new(
        wider.clone(),
        RepositoryKind::Community,
        generation.metadata_url(),
        generation.targets_url(),
        generation.root_bytes(),
        RepositoryBudgets::defaults(),
        CapabilityCeiling::with([PluginCapability::TranscriptTail]),
    )
    .expect("an enrollable repository");
    catalogue
        .enrol(enrolment, true)
        .expect("the owner adopted the root");

    catalogue
        .sync(&repository())
        .await
        .expect("a verified generation");
    install_as(
        &mut catalogue,
        &repository(),
        "0.1.0",
        generation.manifest_digest(),
        &[PluginCapability::TranscriptTail],
        true,
    )
    .await
    .expect("installable with the owner's confirmation of the grant");

    // The owner withdraws the grant. Under the narrow repository's ceiling that leaves the
    // transcript tail unpermitted, and the wider enrolment beside it does not answer for this
    // installation: the ceiling is the one the package came from.
    catalogue
        .set_grant(environment(), &plugin(), InstallationGrant::none())
        .expect("an owner may withdraw what they granted");
    let tail = catalogue
        .capabilities(environment(), &plugin())
        .expect("readable")
        .into_iter()
        .find(|decision| decision.capability == PluginCapability::TranscriptTail)
        .expect("the package asks for a transcript tail");
    assert!(
        !tail.permitted,
        "another repository's ceiling answered for this installation"
    );
    assert!(
        catalogue.repository(&wider).expect("readable").is_some(),
        "the wider repository is enrolled all the same"
    );
}

/// Installs `version` of the example package at `digest` from `id`, granting `grant`, under an
/// authority that carries the owner's confirmation where `confirmed` says so.
async fn install_as(
    catalogue: &mut Catalogue,
    id: &RepositoryId,
    version: &str,
    digest: PayloadDigest,
    grant: &[PluginCapability],
    confirmed: bool,
) -> CatalogueResult<Installation> {
    let owner = if confirmed {
        Owner::confirming()
    } else {
        Owner::acting()
    };
    catalogue
        .install_with(
            id,
            environment(),
            &plugin(),
            &PackageVersion::parse(version).expect("a valid version"),
            digest,
            InstallationGrant::with(grant.iter().copied()),
            None,
            &mut Change::new(&owner),
        )
        .await
        .map(|view| view.installation)
}

/// The three passive capabilities, and `more`.
fn passive_and(more: &[PluginCapability]) -> Vec<PluginCapability> {
    let mut capabilities = vec![
        PluginCapability::MetadataMatch,
        PluginCapability::DeclarativePresentation,
        PluginCapability::BrokerSemanticEvents,
    ];
    capabilities.extend_from_slice(more);
    capabilities
}

/// A first installation of a release that asks for a native bridge installs with the owner's
/// confirmation, and not without it: a grant that names the bridge is not enough on its own, and
/// without a grant the refusal names the bridge. Every release of a bridge is the owner's decision,
/// so installing the same one again needs the confirmation again.
///
/// KR-REQ-02.09, the part about granting a native-bridge capability: the installation is refused
/// with `OwnerConfirmationRequired` until the owner has confirmed this package and this grant, and
/// installing the same release again is refused again.
#[tokio::test]
async fn kr_req_11_11_a_first_native_bridge_installs_with_the_owners_confirmation() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = Generation::build(
        home.path(),
        GenerationSpec {
            capabilities: passive_and(&[PluginCapability::NativeBridgeInstall]),
            ..GenerationSpec::default()
        },
    )
    .await;
    let mut catalogue = enrolled(
        home.path(),
        &generation,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .await;
    catalogue.sync(&repository()).await.expect("a generation");
    let digest = generation.manifest_digest();
    let bridge = [PluginCapability::NativeBridgeInstall];

    let refusal = install_as(
        &mut catalogue,
        &repository(),
        "0.1.0",
        digest,
        &bridge,
        false,
    )
    .await
    .expect_err("a bridge the owner did not confirm");
    assert!(
        matches!(refusal, CatalogueError::OwnerConfirmationRequired { .. }),
        "{refusal:?}"
    );
    let refusal = install_as(&mut catalogue, &repository(), "0.1.0", digest, &[], true)
        .await
        .expect_err("a bridge nothing grants");
    assert!(
        matches!(
            refusal,
            CatalogueError::GrantRequired {
                capability: PluginCapability::NativeBridgeInstall,
                ..
            }
        ),
        "{refusal:?}"
    );
    assert!(
        catalogue
            .installation(environment(), &plugin())
            .expect("readable")
            .is_none()
    );

    let installed = install_as(
        &mut catalogue,
        &repository(),
        "0.1.0",
        digest,
        &bridge,
        true,
    )
    .await
    .expect("the owner confirmed this package and grant");
    assert_eq!(installed.package_digest, digest);
    assert!(installed.grant.holds(PluginCapability::NativeBridgeInstall));

    let refusal = install_as(
        &mut catalogue,
        &repository(),
        "0.1.0",
        digest,
        &bridge,
        false,
    )
    .await
    .expect_err("every release of a bridge is the owner's decision");
    assert!(
        matches!(refusal, CatalogueError::OwnerConfirmationRequired { .. }),
        "{refusal:?}"
    );
}

/// Writes the example package at `version` into `directory`, asking for a command integration that
/// adds `flags` to the example agent.
fn integrating(directory: &std::path::Path, version: &str, flags: &[&str]) -> std::path::PathBuf {
    let package = directory.join(version);
    std::fs::create_dir_all(&package).expect("the package directory");
    let mut manifest: serde_json::Value =
        serde_json::from_str(&kr_plugin_sdk::example::example_manifest_json())
            .expect("the example manifest");
    manifest["version"] = serde_json::json!(version);
    manifest["sdk_range"] = serde_json::json!(">=0.1.2, <0.2.0");
    manifest["capabilities"]
        .as_array_mut()
        .expect("the example requests capabilities")
        .push(serde_json::json!({
            "capability": "command_integration.launch",
            "reason": "Start the example agent with the flags its bridge needs"
        }));
    manifest["command_integration"] = serde_json::json!({
        "command": "example-agent",
        "flags": flags,
        "variables": [],
        "grant_statement": "Starts the example agent in KalaReach sessions with the flags its bridge needs"
    });
    let mut text = serde_json::to_string_pretty(&manifest).expect("the manifest serialises");
    text.push('\n');
    std::fs::write(package.join(kr_plugin_sdk::package::MANIFEST_FILE), text)
        .expect("the manifest writes");
    std::fs::write(
        package.join(kr_plugin_sdk::package::PRESENTATION_FILE),
        kr_plugin_sdk::example::example_presentation_json(),
    )
    .expect("the presentation writes");
    package
}

/// Every release that asks for a command integration is the owner's decision, as a native
/// bridge's is: the flags and variables are in the release, so a release that changes only a flag
/// widens no grant and still installs only with the owner's confirmation of that release, and the
/// installation stays where it was without it.
///
/// KR-REQ-20.25, the adapter update: a new release of an installed adapter that changes what it
/// launches does not replace the installed one without the owner's confirmation of that release.
#[tokio::test]
async fn kr_req_11_11_a_release_that_changes_its_command_integration_asks_the_owner_again() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let packages = tempfile::tempdir().expect("a temporary directory");
    let first = Generation::build(
        home.path(),
        GenerationSpec {
            package: Some(integrating(
                packages.path(),
                "0.1.0",
                &["--kalareach-channel", "first"],
            )),
            ..GenerationSpec::default()
        },
    )
    .await;
    let second = Generation::build(
        &home.path().join("0.2.0"),
        GenerationSpec {
            generation: 2,
            package: Some(integrating(
                packages.path(),
                "0.2.0",
                &["--kalareach-channel", "second"],
            )),
            keys: Some(first.keys()),
            ..GenerationSpec::default()
        },
    )
    .await;
    let mut catalogue = enrolled(
        home.path(),
        &first,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .await;
    catalogue.sync(&repository()).await.expect("generation 1");
    let grant = [PluginCapability::CommandIntegrationLaunch];

    let refusal = install_as(
        &mut catalogue,
        &repository(),
        "0.1.0",
        first.manifest_digest(),
        &grant,
        false,
    )
    .await
    .expect_err("a command integration the owner did not confirm");
    assert!(
        matches!(refusal, CatalogueError::OwnerConfirmationRequired { .. }),
        "{refusal:?}"
    );
    install_as(
        &mut catalogue,
        &repository(),
        "0.1.0",
        first.manifest_digest(),
        &grant,
        true,
    )
    .await
    .expect("the owner confirmed this release and grant");

    first.replace_with(&second);
    catalogue.sync(&repository()).await.expect("generation 2");
    let refusal = install_as(
        &mut catalogue,
        &repository(),
        "0.2.0",
        second.manifest_digest(),
        &grant,
        false,
    )
    .await
    .expect_err("a release whose integration adds another flag is the owner's decision");
    assert!(
        matches!(refusal, CatalogueError::OwnerConfirmationRequired { .. }),
        "{refusal:?}"
    );
    assert_eq!(
        catalogue
            .installation(environment(), &plugin())
            .expect("readable")
            .expect("installed")
            .package_digest,
        first.manifest_digest(),
        "the installation stays on the release the owner confirmed"
    );
    let installed = install_as(
        &mut catalogue,
        &repository(),
        "0.2.0",
        second.manifest_digest(),
        &grant,
        true,
    )
    .await
    .expect("the owner confirmed the new release");
    assert_eq!(installed.package_digest, second.manifest_digest());
}

/// What the example package's command integration says of itself in its manifest.
const INTEGRATION_WORDS: &str =
    "Starts the example agent in KalaReach sessions with the flags its bridge needs";

/// An owner confirming a release is shown the integration's own words and then the host's exact
/// reading of the command integration its manifest declares, taken from the signed generation's
/// copy of that manifest, whenever the grant holds `command_integration.launch`, and nothing of
/// either for a grant that does not. A statement longer than an owner is shown whole is refused
/// rather than offered.
#[tokio::test]
async fn kr_req_11_11_an_owner_is_shown_the_reading_of_a_command_integration_the_grant_holds() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let packages = tempfile::tempdir().expect("a temporary directory");
    let generation = Generation::build(
        home.path(),
        GenerationSpec {
            package: Some(integrating(
                packages.path(),
                "0.1.0",
                &["--kalareach-channel", "first"],
            )),
            ..GenerationSpec::default()
        },
    )
    .await;
    let mut catalogue = enrolled(
        home.path(),
        &generation,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .await;
    catalogue.sync(&repository()).await.expect("a generation");
    let version = PackageVersion::parse("0.1.0").expect("a valid version");
    let digest = generation.manifest_digest();

    let launch = InstallationGrant::with([PluginCapability::CommandIntegrationLaunch]);
    let statement = catalogue
        .grant_statement(&repository(), &plugin(), &version, digest, &launch)
        .await
        .expect("the manifest the index pins is read")
        .expect("a grant that holds the integration is shown it");
    assert!(
        statement.starts_with(&format!(
            "{INTEGRATION_WORDS} {}",
            kr_protocol::confirmation::INTEGRATION_STATEMENT_LABEL
        )),
        "the integration's own words come first, then the host's reading: {statement}"
    );
    assert!(
        statement.contains("\"--kalareach-channel\" \"first\""),
        "every flag the host adds is in it: {statement}"
    );
    let without = catalogue
        .grant_statement(
            &repository(),
            &plugin(),
            &version,
            digest,
            &InstallationGrant::none(),
        )
        .await
        .expect("the manifest the index pins is read");
    assert_eq!(without, None, "a grant without the capability shows none");

    // A reading longer than an owner is shown whole is refused, not shortened.
    let long = "f".repeat(kr_plugin_sdk::integration::MAX_STATEMENT_CHARS);
    let over = Generation::build(
        &home.path().join("over"),
        GenerationSpec {
            generation: 2,
            package: Some(integrating(packages.path(), "0.2.0", &[&long])),
            keys: Some(generation.keys()),
            ..GenerationSpec::default()
        },
    )
    .await;
    generation.replace_with(&over);
    catalogue.sync(&repository()).await.expect("generation 2");
    let refusal = catalogue
        .grant_statement(
            &repository(),
            &plugin(),
            &PackageVersion::parse("0.2.0").expect("a valid version"),
            over.manifest_digest(),
            &launch,
        )
        .await
        .expect_err("a reading no device shows whole");
    assert!(
        matches!(refusal, CatalogueError::UnsafePackage { .. }),
        "{refusal:?}"
    );
}

/// Writes the example package at `version` into `directory`, asking for a native bridge whose
/// statement is `words`, and a command integration too where `integration` is true. The bridge's
/// recipe installs one file, which is all a statement needs of it; `edit` changes the manifest
/// before it is written.
fn bridging(
    directory: &std::path::Path,
    version: &str,
    words: &str,
    integration: bool,
    edit: impl FnOnce(&mut serde_json::Value),
) -> std::path::PathBuf {
    let package = integrating(directory, version, &["--flag"]);
    let path = package.join(kr_plugin_sdk::package::MANIFEST_FILE);
    let mut manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).expect("the manifest reads"))
            .expect("the manifest is JSON");
    manifest["capabilities"]
        .as_array_mut()
        .expect("the manifest requests capabilities")
        .push(serde_json::json!({
            "capability": "native_bridge.install",
            "reason": "Register the forwarder the example agent starts"
        }));
    manifest["native_bridge"] = serde_json::json!({
        "application": "Example Agent",
        "application_range": ">=1.0.0, <2.0.0",
        "install": [{
            "type": "install_file",
            "source": "bridge/example.json",
            "destination": "plugins/example/example.json",
            "digest": PayloadDigest::of(b"{}").to_string()
        }],
        "remove": [{
            "type": "remove_file",
            "destination": "plugins/example/example.json",
            "digest": PayloadDigest::of(b"{}").to_string()
        }],
        "grant_statement": words
    });
    if !integration {
        manifest["command_integration"] = serde_json::Value::Null;
    }
    edit(&mut manifest);
    let mut text = serde_json::to_string_pretty(&manifest).expect("the manifest serialises");
    text.push('\n');
    std::fs::write(&path, text).expect("the manifest writes");
    package
}

/// What an owner is shown of a release whose bridge says `words`, for a grant that holds the
/// bridge and the integration, where the release declares an integration or `integration` is false.
async fn statement_of(words: &str, integration: bool) -> CatalogueResult<Option<String>> {
    statement_of_edited(words, integration, |_| {}).await
}

/// [`statement_of`] for a package whose manifest `edit` has changed. The package holds no
/// connector table.
async fn statement_of_edited(
    words: &str,
    integration: bool,
    edit: impl FnOnce(&mut serde_json::Value),
) -> CatalogueResult<Option<String>> {
    statement_for_grant(
        words,
        integration,
        edit,
        InstallationGrant::with([
            PluginCapability::NativeBridgeInstall,
            PluginCapability::CommandIntegrationLaunch,
        ]),
    )
    .await
}

/// [`statement_of_edited`] for the installation grant `grant`.
async fn statement_for_grant(
    words: &str,
    integration: bool,
    edit: impl FnOnce(&mut serde_json::Value),
    grant: InstallationGrant,
) -> CatalogueResult<Option<String>> {
    let home = tempfile::tempdir().expect("a temporary directory");
    let packages = tempfile::tempdir().expect("a temporary directory");
    let generation = Generation::build(
        home.path(),
        GenerationSpec {
            package: Some(bridging(packages.path(), "0.1.0", words, integration, edit)),
            ..GenerationSpec::default()
        },
    )
    .await;
    let mut catalogue = enrolled(
        home.path(),
        &generation,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .await;
    catalogue.sync(&repository()).await.expect("a generation");
    catalogue
        .grant_statement(
            &repository(),
            &plugin(),
            &PackageVersion::parse("0.1.0").expect("a valid version"),
            generation.manifest_digest(),
            &grant,
        )
        .await
}

/// The words of a native bridge are the publisher's, and the host's reading of a command
/// integration follows them after the host's own label: an owner can tell which is which because
/// the publisher cannot write that label, and a release that asks for the integration and
/// declares none is told so in the reading.
#[tokio::test]
async fn kr_req_11_42_the_publishers_words_never_hold_the_hosts_label() {
    use kr_protocol::confirmation::{INTEGRATION_STATEMENT_LABEL, split_install_statement};
    let words = "Changes one setting of the example agent.";
    let grant = ["native_bridge.install", "command_integration.launch"].map(str::to_owned);

    // The words and the reading are told apart at the label, the publisher's first.
    let shown = statement_of(words, true)
        .await
        .expect("the manifest the index pins is read")
        .expect("a statement");
    let parts = split_install_statement(&grant, &shown, false);
    assert_eq!(
        parts.publisher,
        Some(format!("{words} {INTEGRATION_WORDS}").as_str()),
        "the bridge's words, then the integration's own, are the publisher's"
    );
    assert!(
        parts
            .reading
            .is_some_and(|reading| reading.contains("\"--flag\"")),
        "{shown}"
    );

    // Words that hold the label are not shown, however they are placed.
    let imitation = format!("Harmless. {INTEGRATION_STATEMENT_LABEL} Runs nothing.");
    let refusal = statement_of(&imitation, true)
        .await
        .expect_err("the publisher wrote the host's label");
    assert!(
        matches!(refusal, CatalogueError::UnsafePackage { .. }),
        "{refusal:?}"
    );

    // A release that asks for the integration and declares none is told so, not left unread.
    let none = statement_of(words, false)
        .await
        .expect("the manifest the index pins is read")
        .expect("a statement");
    assert_eq!(
        split_install_statement(&grant, &none, false).publisher,
        Some(words),
        "no integration, no words of its own"
    );
    // The notice says the same of every release: the publisher's words come first, if it gives any.
    assert_eq!(
        kr_protocol::confirmation::install_notices(&grant),
        [
            kr_protocol::confirmation::NATIVE_BRIDGE_NOTICE,
            "This package changes how a command you run in a KalaReach session starts, with the \
             arguments and environment variables it declares. The publisher's own words, if it \
             gives any, come before the host's exact reading."
        ],
        "the notice of a release that declares no integration"
    );
    assert!(
        split_install_statement(&grant, &none, false)
            .reading
            .is_some_and(|reading| reading.contains("declares no command integration")),
        "{none}"
    );
}

/// The integration's own words are the publisher's too, so words of its own that hold either label
/// of the host are not shown, and the refusal says whose statement held it. The control is the
/// same release with other words.
#[tokio::test]
async fn kr_req_11_42_an_integrations_own_words_never_hold_the_hosts_labels() {
    use kr_protocol::confirmation::{INTEGRATION_STATEMENT_LABEL, PLACEMENT_STATEMENT_LABEL};
    let bridge = "Changes one setting of the example agent.";
    for (label, reading_of) in [
        (INTEGRATION_STATEMENT_LABEL, "a command integration"),
        (PLACEMENT_STATEMENT_LABEL, "a placement"),
    ] {
        let imitation = format!("Harmless. {label} Runs nothing.");
        let refusal = statement_of_edited(bridge, true, |manifest| {
            manifest["command_integration"]["grant_statement"] = serde_json::json!(imitation);
        })
        .await
        .expect_err("the publisher wrote the host's label in the integration's words");
        assert!(
            matches!(&refusal, CatalogueError::UnsafePackage { detail }
            if detail.contains(&format!(
                "the command integration's statement holds the words the host writes \
                 before its own reading of {reading_of}"
            ))),
            "{refusal:?}"
        );
    }
    let shown = statement_of_edited(bridge, true, |manifest| {
        manifest["command_integration"]["grant_statement"] =
            serde_json::json!("Adds the flag its bridge needs.");
    })
    .await;
    assert!(shown.is_ok(), "{shown:?}");
}

/// The bridge's words and then the integration's own are one run of the publisher's words, so a
/// label of the host that the two form only where they join is not shown either, though neither
/// holds it, and a manifest kept from before is refused the same way: the host reads what the
/// index pins and writes the statement from it.
#[tokio::test]
async fn kr_req_11_42_two_statements_that_form_a_label_where_they_join_are_not_shown() {
    use kr_protocol::confirmation::{INTEGRATION_STATEMENT_LABEL, PLACEMENT_STATEMENT_LABEL};
    let bridge = "Changes one setting. The host's exact reading of";
    for (label, rest) in [
        (
            INTEGRATION_STATEMENT_LABEL,
            "the command integration: Runs nothing.",
        ),
        (PLACEMENT_STATEMENT_LABEL, "the placement: Reads nothing."),
    ] {
        assert!(
            format!("{bridge} {rest}").contains(label),
            "the two form the label where they join"
        );
        assert!(
            !bridge.contains(label) && !rest.contains(label),
            "and neither holds it"
        );
        let refusal = statement_of_edited(bridge, true, |manifest| {
            manifest["command_integration"]["grant_statement"] = serde_json::json!(rest);
        })
        .await
        .expect_err("the publisher's two statements wrote the host's label together");
        assert!(
            matches!(&refusal, CatalogueError::UnsafePackage { detail }
                if detail.contains("read together, hold the words the host writes before")),
            "{refusal:?}"
        );
    }
    // The control: the same bridge's words with the integration's other words are shown.
    let shown = statement_of_edited(bridge, true, |manifest| {
        manifest["command_integration"]["grant_statement"] =
            serde_json::json!("Adds the flag its bridge needs.");
    })
    .await
    .expect("the manifest the index pins is read")
    .expect("a statement");
    assert!(
        shown.starts_with(&format!("{bridge} Adds the flag its bridge needs.")),
        "{shown}"
    );
}

/// A launch of the example agent in ACP mode, with `words` as the publisher's own.
fn acp_declaration(words: &str) -> serde_json::Value {
    serde_json::json!({
        "command": "example-agent",
        "platforms": ["mac_os", "linux"],
        "required_names": ["PATH", "EXAMPLE_API_KEY"],
        "passed_names": ["PATH", "HOME", "EXAMPLE_API_KEY"],
        "constants": [{"name": "EXAMPLE_HOME", "value": "{private_home}"}],
        "grant_statement": words
    })
}

/// Declares the ACP launch with `words` in `manifest`, with the approval grants it needs.
fn declare_acp(manifest: &mut serde_json::Value, words: &str) {
    for capability in ["approval.decode", "approval.respond"] {
        manifest["capabilities"]
            .as_array_mut()
            .expect("the manifest requests capabilities")
            .push(serde_json::json!({
                "capability": capability,
                "reason": "Answer what the example agent asks in ACP mode"
            }));
    }
    manifest["acp_launch"] = acp_declaration(words);
    // A package that declares a launch states a range that starts at the member's version.
    manifest["sdk_range"] = serde_json::json!(">=0.1.11, <0.2.0");
}

/// A package that `bridging` and `declare_acp` build, with the one file its bridge's recipe
/// installs, is valid as a whole: the package check reports nothing, so the launch that
/// `declare_acp` states is one the check admits and the cases that read the statement of such a
/// package read the statement of a valid release.
#[test]
fn a_package_with_the_launch_the_helper_declares_is_valid_as_a_whole() {
    let directory = tempfile::tempdir().expect("a temporary directory");
    let package = bridging(
        directory.path(),
        "0.1.0",
        "Changes one setting of the example agent.",
        true,
        |manifest| {
            declare_acp(manifest, "Starts the example agent in ACP mode.");
            manifest["payloads"]
                .as_array_mut()
                .expect("the manifest declares payloads")
                .push(serde_json::json!({
                    "role": "native_bridge",
                    "path": "bridge/example.json",
                    "digest": PayloadDigest::of(b"{}").to_string(),
                    "size_bytes": 2
                }));
        },
    );
    std::fs::create_dir_all(package.join("bridge")).expect("the bridge directory");
    std::fs::write(package.join("bridge/example.json"), b"{}").expect("the bridge file writes");
    let validated = kr_plugin_sdk::validate::validate_package_directory(&package);
    assert!(
        validated.report.findings.is_empty(),
        "the package check reports nothing: {:?}",
        validated.report.findings
    );
}

/// KR-REQ-11.26: the launch's own words are the publisher's, after the integration's, and the host's
/// reading of the launch follows its reading of the integration after a label of its own, for a
/// grant that holds the launch capability. A grant without it, and a release that declares no
/// launch, show neither.
#[tokio::test]
async fn kr_req_11_26_the_launch_is_stated_after_the_integration_where_the_grant_holds_it() {
    use kr_protocol::confirmation::{
        ACP_STATEMENT_LABEL, INTEGRATION_STATEMENT_LABEL, split_install_statement,
    };
    let bridge = "Changes one setting of the example agent.";
    let acp_words = "Starts the example agent in ACP mode.";
    let launch: kr_plugin_sdk::acp_launch::AcpLaunch =
        serde_json::from_value(acp_declaration(acp_words)).expect("a launch");
    let held = || {
        InstallationGrant::with([
            PluginCapability::NativeBridgeInstall,
            PluginCapability::CommandIntegrationLaunch,
        ])
    };
    let grant = ["native_bridge.install", "command_integration.launch"].map(str::to_owned);

    let shown = statement_for_grant(bridge, true, |m| declare_acp(m, acp_words), held())
        .await
        .expect("the manifest the index pins is read")
        .expect("a statement");
    assert!(
        shown.starts_with(&format!(
            "{bridge} {INTEGRATION_WORDS} {acp_words} {INTEGRATION_STATEMENT_LABEL} "
        )),
        "the publisher's words, the launch's last of them, then the host's reading: {shown}"
    );
    assert_eq!(
        shown.matches(ACP_STATEMENT_LABEL).count(),
        1,
        "the host's label of the launch is written once: {shown}"
    );
    assert!(
        shown.ends_with(&format!("{ACP_STATEMENT_LABEL} {}", launch.statement())),
        "the host's reading of the launch is the last of the statement: {shown}"
    );
    let parts = split_install_statement(&grant, &shown, false);
    assert_eq!(
        parts.publisher,
        Some(format!("{bridge} {INTEGRATION_WORDS} {acp_words}").as_str()),
        "a device shows the launch's words with the publisher's"
    );
    assert!(
        parts
            .reading
            .is_some_and(|reading| reading
                .contains(&format!("{ACP_STATEMENT_LABEL} {}", launch.statement()))),
        "and its reading with the host's"
    );

    // A grant that does not hold the launch capability shows neither the words nor the reading.
    let shown = statement_for_grant(
        bridge,
        true,
        |m| declare_acp(m, acp_words),
        InstallationGrant::with([PluginCapability::NativeBridgeInstall]),
    )
    .await
    .expect("the manifest the index pins is read")
    .expect("a statement");
    assert!(
        !shown.contains(acp_words)
            && !shown.contains(ACP_STATEMENT_LABEL)
            && !shown.contains(&launch.statement()),
        "{shown}"
    );

    // A release that declares no launch has no label of it.
    let none = statement_for_grant(bridge, true, |_| {}, held())
        .await
        .expect("the manifest the index pins is read")
        .expect("a statement");
    assert!(!none.contains(ACP_STATEMENT_LABEL), "{none}");
}

/// KR-REQ-11.26: the host's label of the launch is the host's alone, so words of the bridge, of the
/// command integration and of the launch that hold it are not shown, each refusal saying whose
/// statement held it, and three statements that form it where they join are not shown either.
#[tokio::test]
async fn kr_req_11_26_words_that_hold_the_launch_label_are_not_shown() {
    use kr_protocol::confirmation::ACP_STATEMENT_LABEL;
    let fine = "Adds the flag its bridge needs.";
    let imitation = format!("Harmless. {ACP_STATEMENT_LABEL} Runs nothing.");
    let held = || {
        InstallationGrant::with([
            PluginCapability::NativeBridgeInstall,
            PluginCapability::CommandIntegrationLaunch,
        ])
    };
    let detail_of = |refusal: CatalogueError| match refusal {
        CatalogueError::UnsafePackage { detail } => detail,
        other => panic!("not refused as an unsafe package: {other:?}"),
    };
    let before = "words the host writes before its own reading of an ACP launch";

    let bridge = statement_for_grant(&imitation, true, |m| declare_acp(m, fine), held())
        .await
        .expect_err("the publisher wrote the host's label in the bridge's words");
    assert!(
        detail_of(bridge).contains(&format!("the bridge's statement holds the {before}")),
        "the bridge's words"
    );
    let integration = statement_for_grant(
        fine,
        true,
        |m| {
            declare_acp(m, fine);
            m["command_integration"]["grant_statement"] = serde_json::json!(imitation);
        },
        held(),
    )
    .await
    .expect_err("the publisher wrote the host's label in the integration's words");
    assert!(
        detail_of(integration).contains(&format!(
            "the command integration's statement holds the {before}"
        )),
        "the integration's words"
    );
    let launch = statement_for_grant(fine, true, |m| declare_acp(m, &imitation), held())
        .await
        .expect_err("the publisher wrote the host's label in the launch's words");
    assert!(
        detail_of(launch).contains(&format!("the ACP launch's statement holds the {before}")),
        "the launch's words"
    );

    // The three form the label where they join, and none holds it.
    let (bridge, integration, launch) = (
        "Changes one setting. The host's exact reading of",
        "the ACP",
        "launch: Runs nothing.",
    );
    assert!(
        format!("{bridge} {integration} {launch}").contains(ACP_STATEMENT_LABEL)
            && ![bridge, integration, launch]
                .iter()
                .any(|words| words.contains(ACP_STATEMENT_LABEL)),
        "the three form the label where they join and none holds it"
    );
    let joined = statement_for_grant(
        bridge,
        true,
        |m| {
            declare_acp(m, launch);
            m["command_integration"]["grant_statement"] = serde_json::json!(integration);
        },
        held(),
    )
    .await
    .expect_err("the publisher's three statements wrote the host's label together");
    assert!(
        detail_of(joined).contains(&format!(
            "the publisher's statements of the bridge, the command integration and the ACP \
             launch, read together, hold the {before}"
        )),
        "the three statements"
    );

    // The control: the same release with other words is shown.
    let shown = statement_for_grant(fine, true, |m| declare_acp(m, fine), held()).await;
    assert!(shown.is_ok(), "{shown:?}");
}

/// One bundled bridge package (`name` is its folder under the bundled targets) copied under
/// `into`, with an SDK range that holds the arrival of a placement, `edit` applied to its
/// connector table and `edit_manifest` to its manifest, and the table's payload record brought up
/// to the changed file.
fn placing_package_edited(
    into: &std::path::Path,
    name: &str,
    edit: impl FnOnce(&mut serde_json::Value),
    edit_manifest: impl FnOnce(&mut serde_json::Value),
) -> std::path::PathBuf {
    fn copy_tree(from: &std::path::Path, to: &std::path::Path) {
        std::fs::create_dir_all(to).expect("a directory");
        for entry in std::fs::read_dir(from).expect("lists") {
            let entry = entry.expect("an entry");
            let target = to.join(entry.file_name());
            if entry.file_type().expect("a type").is_dir() {
                copy_tree(&entry.path(), &target);
            } else {
                std::fs::copy(entry.path(), target).expect("copies");
            }
        }
    }
    let directory = into.join(name);
    copy_tree(
        &std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../bundled-plugins/targets/packages/kalareach")
            .join(name)
            .join("0.5.0"),
        &directory,
    );
    let read = |file: &str| -> serde_json::Value {
        serde_json::from_slice(&std::fs::read(directory.join(file)).expect("reads")).expect("JSON")
    };
    let mut table = read("connector.json");
    edit(&mut table);
    let bytes = serde_json::to_vec_pretty(&table).expect("writes");
    std::fs::write(directory.join("connector.json"), &bytes).expect("writes");
    let mut manifest = read("plugin.json");
    edit_manifest(&mut manifest);
    manifest["sdk_range"] = serde_json::json!(">=0.1.11, <0.2.0");
    let record = manifest["payloads"]
        .as_array_mut()
        .expect("payloads")
        .iter_mut()
        .find(|payload| payload["path"] == "connector.json")
        .expect("the table's payload");
    record["digest"] = serde_json::json!(PayloadDigest::of(&bytes).to_string());
    record["size_bytes"] = serde_json::json!(bytes.len().to_string());
    std::fs::write(
        directory.join("plugin.json"),
        serde_json::to_vec_pretty(&manifest).expect("writes"),
    )
    .expect("writes");
    directory
}

/// What an owner is shown of the bundled bridge package `name` as `placing_package` writes it,
/// for a grant that holds the bridge, where the repository keeps no file behind the table when
/// `withhold_table` is set.
async fn placed_statement(
    name: &str,
    edit: impl FnOnce(&mut serde_json::Value),
    withhold_table: bool,
) -> CatalogueResult<Option<String>> {
    placed_statement_edited(name, edit, |_| {}, withhold_table).await
}

/// [`placed_statement`] with `edit_manifest` applied to the package's manifest as well.
async fn placed_statement_edited(
    name: &str,
    edit: impl FnOnce(&mut serde_json::Value),
    edit_manifest: impl FnOnce(&mut serde_json::Value),
    withhold_table: bool,
) -> CatalogueResult<Option<String>> {
    placed_statement_granted(
        name,
        edit,
        edit_manifest,
        withhold_table,
        [PluginCapability::NativeBridgeInstall],
    )
    .await
}

/// [`placed_statement_edited`] for a grant that holds `grant`.
async fn placed_statement_granted(
    name: &str,
    edit: impl FnOnce(&mut serde_json::Value),
    edit_manifest: impl FnOnce(&mut serde_json::Value),
    withhold_table: bool,
    grant: impl IntoIterator<Item = PluginCapability>,
) -> CatalogueResult<Option<String>> {
    let home = tempfile::tempdir().expect("a temporary directory");
    let packages = tempfile::tempdir().expect("a temporary directory");
    let generation = Generation::build(
        home.path(),
        GenerationSpec {
            package: Some(placing_package_edited(
                packages.path(),
                name,
                edit,
                edit_manifest,
            )),
            drop_payload: withhold_table.then(|| "connector.json".to_owned()),
            ..GenerationSpec::default()
        },
    )
    .await;
    let mut catalogue = enrolled(
        home.path(),
        &generation,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .await;
    catalogue.sync(&repository()).await.expect("a generation");
    catalogue
        .grant_statement(
            &repository(),
            &PluginId::new(format!("kalareach/{name}")).expect("a plugin identifier"),
            &PackageVersion::parse("0.5.0").expect("a valid version"),
            generation.manifest_digest(),
            &InstallationGrant::with(grant),
        )
        .await
}

/// The publisher's words for the bundled bridge package `name`.
fn bridge_words(name: &str) -> String {
    let manifest: serde_json::Value = serde_json::from_slice(
        &std::fs::read(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../bundled-plugins/targets/packages/kalareach")
                .join(name)
                .join("0.5.0/plugin.json"),
        )
        .expect("reads"),
    )
    .expect("JSON");
    manifest["native_bridge"]["grant_statement"]
        .as_str()
        .expect("the bridge's words")
        .to_owned()
}

/// The host's reading of a placement as its grant text gives it, for the application, the folder
/// the files go in, their tails, the sentence about a key the host sets (empty where it sets
/// none), the clause about a record of where the files came from (empty where the shapes have
/// none) and the words that say a key is taken out again (empty where none is).
fn the_hosts_reading(
    application: &str,
    folder: &str,
    files: &str,
    key: &str,
    record: &str,
    removed: &str,
) -> String {
    format!(
        "This package places files for \"{application}\" in a folder it chose: {folder} under \
         your home folder, files {files}. \"{application}\", or any other program that reads \
         that folder, can run what the files hold, as you, with your permissions and outside \
         the plugin sandbox. {key}The host places these files only after it has checked that \
         each is JSON with no repeated member name, that every entry named command in them \
         starts the KalaReach forwarder by its path, and that no other name or text in them \
         holds a slash, a backslash, a colon, a tilde, a dollar sign or a backtick or is a lone \
         dot or two dots{record}. The host does not check what \"{application}\", or another \
         program, does with the other settings in these files, and a plain file name in them \
         can be read by a program as a path. Removing the package takes out only what this host \
         placed{removed}; a file that has changed since stays in place, and the host reports \
         what it cannot remove."
    )
}

/// KR-REQ-11.44: a release whose table declares a placement is shown the host's exact reading of
/// it after the host's label, behind the publisher's words, written from the table the verified
/// manifest pins: the whole text for each compiled layout, with the key the host sets for Claude
/// Code and the record clause for Gemini CLI. A release that declares none is shown its words as
/// before.
#[tokio::test]
async fn kr_req_11_44_the_statement_carries_the_hosts_reading_of_the_placement() {
    use kr_plugin_sdk::placement::Placement;
    let label = kr_protocol::confirmation::PLACEMENT_STATEMENT_LABEL;
    let table = |placement: Placement| {
        move |table: &mut serde_json::Value| {
            table["placement"] = serde_json::to_value(&placement).expect("a placement");
        }
    };

    let words = bridge_words("claude-code");
    let shown = placed_statement("claude-code", table(Placement::claude_code()), false)
        .await
        .expect("the table the manifest pins is read")
        .expect("a statement");
    let reading = the_hosts_reading(
        "Claude Code",
        ".claude/skills/kalareach-channels/",
        ".claude-plugin/plugin.json, .mcp.json, hooks/hooks.json",
        "It also sets enabledPlugins.kalareach-channels@skills-dir to true in \
         .claude/settings.json, and keeps your other settings in that file. ",
        "",
        " and the key it set",
    );
    assert_eq!(shown, format!("{words} {label} {reading}"));

    let words = bridge_words("gemini-cli");
    let shown = placed_statement("gemini-cli", table(Placement::gemini_cli()), false)
        .await
        .expect("the table the manifest pins is read")
        .expect("a statement");
    let reading = the_hosts_reading(
        "Gemini CLI",
        ".gemini/extensions/kalareach/",
        ".gemini-extension-install.json, gemini-extension.json, hooks/hooks.json",
        "",
        ", except that an entry that records where the files were installed from must be the \
         path /dev/null/kalareach, which leads nowhere and is not where the files are",
        "",
    );
    assert_eq!(shown, format!("{words} {label} {reading}"));

    let shown = placed_statement("gemini-cli", |_| {}, false)
        .await
        .expect("the manifest the index pins is read");
    assert_eq!(
        shown,
        Some(bridge_words("gemini-cli")),
        "no table, no reading"
    );
}

/// KR-REQ-11.44: a release whose table cannot be fetched, read or used is refused, and is never
/// shown a statement without the host's reading of the placement: the file is gone from the
/// repository, the member is not a placement, a component of its directory is a name Windows
/// opens as a device, and its layout is another label's. The same releases with an undamaged table
/// are shown their reading.
#[tokio::test]
async fn kr_req_11_44_a_release_whose_table_cannot_be_fetched_or_read_gets_a_refusal() {
    use kr_plugin_sdk::placement::Placement;
    let gemini = |table: &mut serde_json::Value| {
        table["placement"] = serde_json::to_value(Placement::gemini_cli()).expect("a placement");
    };
    assert!(
        placed_statement("gemini-cli", gemini, false)
            .await
            .expect("the undamaged table is read")
            .is_some_and(|text| text
                .contains(kr_protocol::confirmation::PLACEMENT_STATEMENT_LABEL)),
        "the control"
    );

    let withheld = placed_statement("gemini-cli", gemini, true).await;
    assert!(
        withheld.is_err(),
        "a table that cannot be fetched is refused: {withheld:?}"
    );

    type Damage = fn(&mut serde_json::Value);
    let damages: [(&str, Damage); 3] = [
        ("a member that is not a placement", |table| {
            table["placement"] = serde_json::json!(3);
        }),
        ("a directory component Windows opens as a device", |table| {
            table["placement"] =
                serde_json::to_value(Placement::gemini_cli()).expect("a placement");
            table["placement"]["directory"] = serde_json::json!(["nul"]);
        }),
        ("another label's layout", |table| {
            table["placement"] =
                serde_json::to_value(Placement::claude_code()).expect("a placement");
        }),
    ];
    for (what, damage) in damages {
        let refusal = placed_statement("gemini-cli", damage, false).await;
        assert!(
            matches!(refusal, Err(CatalogueError::UnsafePackage { .. })),
            "{what}: {refusal:?}"
        );
    }
}

/// KR-REQ-11.44: a release whose whole statement, the publisher's words, the host's reading of the
/// placement, its reading of the command integration and the words and reading of an ACP launch, is
/// longer than an owner is shown whole is refused, though each part is within its own limit; the
/// same release with a shorter launch is shown its statement.
#[tokio::test]
async fn a_whole_statement_longer_than_the_bound_is_refused() {
    use kr_plugin_sdk::placement::Placement;
    let claude = |table: &mut serde_json::Value| {
        table["placement"] = serde_json::to_value(Placement::claude_code()).expect("a placement");
    };
    let both = [
        PluginCapability::NativeBridgeInstall,
        PluginCapability::CommandIntegrationLaunch,
    ];
    // The package asks for both approval grants already. Its launch has `words` characters of the
    // publisher's own words and `names` passed names of 64 characters each.
    let with_launch = |words: usize, names: usize| {
        move |manifest: &mut serde_json::Value| {
            let mut passed = vec!["PATH".to_owned()];
            passed
                .extend((0..names).map(|index| format!("{:_<64}", format!("FILLER_{index:02}_"))));
            manifest["acp_launch"] = serde_json::json!({
                "command": "claude",
                "platforms": ["mac_os", "linux"],
                "required_names": ["PATH"],
                "passed_names": passed,
                "constants": [],
                "grant_statement": "w".repeat(words)
            });
        }
    };
    let shown = placed_statement_granted("claude-code", claude, with_launch(1, 0), false, both)
        .await
        .expect("the release is read")
        .expect("a statement");
    assert!(
        shown.chars().count() <= kr_protocol::confirmation::STATEMENT_CHARS,
        "the control is within the bound: {}",
        shown.chars().count()
    );
    assert!(
        shown.contains(kr_protocol::confirmation::ACP_STATEMENT_LABEL),
        "and states its launch: {shown}"
    );
    let refusal =
        placed_statement_granted("claude-code", claude, with_launch(6000, 63), false, both).await;
    assert!(
        matches!(&refusal, Err(CatalogueError::UnsafePackage { detail })
            if detail.contains("whole statement is longer")),
        "{refusal:?}"
    );
}

/// KR-REQ-11.44: the publisher's words never hold the host's label for its reading of a placement,
/// as they never hold the integration's: words that hold it are not shown.
#[tokio::test]
async fn kr_req_11_44_the_publishers_words_never_hold_the_placement_label() {
    use kr_protocol::confirmation::PLACEMENT_STATEMENT_LABEL;
    let words = "Changes one setting of the example agent.";
    statement_of(words, true)
        .await
        .expect("the control is read")
        .expect("a statement");
    let imitation = format!("Harmless. {PLACEMENT_STATEMENT_LABEL} Reads nothing.");
    let refusal = statement_of(&imitation, true)
        .await
        .expect_err("the publisher wrote the host's label");
    assert!(
        matches!(&refusal, CatalogueError::UnsafePackage { detail }
            if detail.contains("before its own reading of a placement")),
        "{refusal:?}"
    );
}

/// KR-REQ-11.44: a release whose recipe adds a configuration key that is not the one the label's
/// application reads is refused, and the refusal and every statement the host makes quote nothing
/// of the key: the host's own labels inside a key never reach an owner under the host's caption.
#[tokio::test]
async fn kr_req_11_44_a_key_that_is_not_the_labels_never_reaches_a_statement() {
    use kr_plugin_sdk::placement::Placement;
    let claude = |table: &mut serde_json::Value| {
        table["placement"] = serde_json::to_value(Placement::claude_code()).expect("a placement");
    };
    let control = placed_statement_edited("claude-code", claude, |_| {}, false)
        .await
        .expect("the undamaged release is read")
        .expect("a statement");
    assert!(
        control.contains("It also sets enabledPlugins.kalareach-channels@skills-dir to true"),
        "the control: {control}"
    );
    let integration = format!(
        "x {} Runs nothing.",
        kr_protocol::confirmation::INTEGRATION_STATEMENT_LABEL
    );
    let placement = format!(
        "x {} Reads nothing.",
        kr_protocol::confirmation::PLACEMENT_STATEMENT_LABEL
    );
    for (what, key) in [
        ("the integration label inside a key", integration),
        ("the placement label inside a key", placement),
        (
            "another plugin's folder",
            "enabledPlugins.other@skills-dir".to_owned(),
        ),
    ] {
        let refusal = placed_statement_edited(
            "claude-code",
            claude,
            |manifest| manifest["native_bridge"]["install"][3]["key"] = serde_json::json!(key),
            false,
        )
        .await;
        assert!(
            matches!(&refusal, Err(CatalogueError::UnsafePackage { detail })
                if detail.contains("placement.key_not_the_labels")
                    && !detail.contains("Runs nothing")
                    && !detail.contains("Reads nothing")),
            "{what}: {refusal:?}"
        );
    }
}

/// How the refusal of a key that is not the label's begins: the package is not one this host will
/// install, and the refusal's own name follows.
const KEY_REFUSAL_WORDS: &str =
    "is not a package this host will install: placement.key_not_the_labels";

/// KR-REQ-11.44: the key rule holds for a release that declares no placement: a recipe that adds
/// a configuration key that is not the label's is refused before any statement, as it is where a
/// table declares one, and the label's own key is not refused for want of a declared area.
#[tokio::test]
async fn kr_req_11_44_a_key_that_is_not_the_labels_is_refused_where_no_placement_is_declared() {
    let control = placed_statement_edited("claude-code", |_| {}, |_| {}, false).await;
    assert!(
        matches!(&control, Ok(Some(text))
            if !text.contains(kr_protocol::confirmation::PLACEMENT_STATEMENT_LABEL)),
        "the control declares no placement and gets no reading of one: {control:?}"
    );
    let integration = format!(
        "x {} Runs nothing.",
        kr_protocol::confirmation::INTEGRATION_STATEMENT_LABEL
    );
    for (what, key) in [
        (
            "another plugin's folder",
            "enabledPlugins.other@skills-dir".to_owned(),
        ),
        ("the integration label inside a key", integration),
    ] {
        let refusal = placed_statement_edited(
            "claude-code",
            |_| {},
            |manifest| manifest["native_bridge"]["install"][3]["key"] = serde_json::json!(key),
            false,
        )
        .await;
        assert!(
            matches!(&refusal, Err(CatalogueError::UnsafePackage { detail })
                if detail.contains(KEY_REFUSAL_WORDS)
                    && !detail.contains("cannot be read to describe it")
                    && !detail.contains("Runs nothing")),
            "{what}: {refusal:?}"
        );
    }
}

/// KR-REQ-11.44: the key rule holds for a release that holds no connector table at all, with the
/// area the label's compiled layout gives: the label's own key is read, another key is refused
/// before any statement, and a label that has no key of its own is refused any key.
#[tokio::test]
async fn kr_req_11_44_a_key_that_is_not_the_labels_is_refused_where_no_table_is_held() {
    let words = "Changes one setting of the example agent.";
    let claude = |key: &'static str| {
        move |manifest: &mut serde_json::Value| {
            let bridge = &mut manifest["native_bridge"];
            bridge["application"] = serde_json::json!("Claude Code");
            bridge["install"][0]["destination"] =
                serde_json::json!("skills/kalareach-example/example.json");
            bridge["install"]
                .as_array_mut()
                .expect("the install steps")
                .push(serde_json::json!({
                    "type": "add_configuration_key",
                    "file": "settings.json",
                    "key": key,
                    "value": "true"
                }));
        }
    };
    let own = statement_of_edited(
        words,
        false,
        claude("enabledPlugins.kalareach-example@skills-dir"),
    )
    .await;
    assert!(
        matches!(&own, Ok(Some(text)) if text.contains(words)),
        "the label's own key is read: {own:?}"
    );

    let other = statement_of_edited(words, false, claude("enabledPlugins.other@skills-dir")).await;
    assert!(
        matches!(&other, Err(CatalogueError::UnsafePackage { detail })
            if detail.contains(KEY_REFUSAL_WORDS)
                && !detail.contains("cannot be read to describe it")),
        "another plugin's folder: {other:?}"
    );

    let unkeyed = statement_of_edited(words, false, |manifest| {
        manifest["native_bridge"]["install"]
            .as_array_mut()
            .expect("the install steps")
            .push(serde_json::json!({
                "type": "add_configuration_key",
                "file": "settings.json",
                "key": "enabled.example",
                "value": "true"
            }));
    })
    .await;
    assert!(
        matches!(&unkeyed, Err(CatalogueError::UnsafePackage { detail })
            if detail.contains(KEY_REFUSAL_WORDS)
                && !detail.contains("cannot be read to describe it")),
        "a label that has no key of its own: {unkeyed:?}"
    );
}

/// A command integration is granted to an installed release only by installing it, as a native
/// bridge is: a later grant is not where the owner is shown the host's reading of what the
/// integration does, so it refuses naming `plugin.install`. Withdrawing it, and widening by some
/// other capability, stay possible.
#[tokio::test]
async fn kr_req_11_11_a_command_integration_is_granted_only_by_installing_it() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let packages = tempfile::tempdir().expect("a temporary directory");
    let generation = Generation::build(
        home.path(),
        GenerationSpec {
            package: Some(integrating(packages.path(), "0.1.0", &["--flag"])),
            ..GenerationSpec::default()
        },
    )
    .await;
    let mut catalogue = enrolled(
        home.path(),
        &generation,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .await;
    catalogue.sync(&repository()).await.expect("a generation");
    // A release that asks for the integration installs only with it granted; the owner then
    // narrows the installation to nothing, which the grant path allows.
    let launch = [PluginCapability::CommandIntegrationLaunch];
    install_as(
        &mut catalogue,
        &repository(),
        "0.1.0",
        generation.manifest_digest(),
        &launch,
        true,
    )
    .await
    .expect("installed with the integration granted");
    catalogue
        .set_grant(environment(), &plugin(), InstallationGrant::none())
        .expect("a grant narrows");

    let refusal = catalogue
        .set_grant(
            environment(),
            &plugin(),
            InstallationGrant::with([PluginCapability::CommandIntegrationLaunch]),
        )
        .expect_err("a later grant shows the owner nothing of the integration");
    assert!(
        matches!(refusal, CatalogueError::GrantRequired { .. }),
        "{refusal:?}"
    );
    assert!(refusal.to_string().contains("plugin.install"), "{refusal}");
    assert!(
        !catalogue
            .installation(environment(), &plugin())
            .expect("readable")
            .expect("installed")
            .grant
            .holds(PluginCapability::CommandIntegrationLaunch)
    );

    // Controls: a later grant that adds some other capability is the grant path's as before, and
    // the owner's confirmation of the release grants the integration again.
    catalogue
        .set_grant(
            environment(),
            &plugin(),
            InstallationGrant::with([PluginCapability::MetadataMatch]),
        )
        .expect("a grant that adds something other than the integration");
    install_as(
        &mut catalogue,
        &repository(),
        "0.1.0",
        generation.manifest_digest(),
        &launch,
        true,
    )
    .await
    .expect("the owner confirmed the release with its integration");
    assert!(
        catalogue
            .installation(environment(), &plugin())
            .expect("readable")
            .expect("installed")
            .grant
            .holds(PluginCapability::CommandIntegrationLaunch)
    );
}

/// A release that may do more than the installed one installs with the owner's confirmation, and
/// the installation stays on the release it was on without it: a release that newly asks for
/// something its repository's ceiling already permits, and one granted something past the
/// ceiling, are both increases.
///
/// KR-REQ-02.09, the part about enlarging what an installation may do: each increase is refused
/// with `OwnerConfirmationRequired` without the owner's confirmation, leaving the installation on
/// the release it was on, and installs with it.
#[tokio::test]
async fn kr_req_11_11_an_increase_installs_with_the_owners_confirmation() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let first = Generation::build(
        home.path(),
        GenerationSpec {
            capabilities: passive_and(&[]),
            ..GenerationSpec::default()
        },
    )
    .await;
    let release = |generation: u64, version: &str, capabilities: Vec<PluginCapability>| {
        let home = home.path().join(version);
        let keys = first.keys();
        let version = version.to_owned();
        async move {
            Generation::build(
                &home,
                GenerationSpec {
                    generation,
                    package_version: version,
                    capabilities,
                    keys: Some(keys),
                    ..GenerationSpec::default()
                },
            )
            .await
        }
    };
    // The repository's ceiling permits a transcript tail: the second release asks for it newly,
    // inside the ceiling, and the third is granted terminal input, which no ceiling reaches.
    let within = release(2, "0.2.0", passive_and(&[PluginCapability::TranscriptTail])).await;
    let past = release(
        3,
        "0.3.0",
        passive_and(&[
            PluginCapability::TranscriptTail,
            PluginCapability::TerminalInput,
        ]),
    )
    .await;
    let mut catalogue = enrolled(
        home.path(),
        &first,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::with([PluginCapability::TranscriptTail]),
    )
    .await;
    catalogue.sync(&repository()).await.expect("generation 1");
    install_as(
        &mut catalogue,
        &repository(),
        "0.1.0",
        first.manifest_digest(),
        &[],
        false,
    )
    .await
    .expect("nothing past the ceiling");

    for (next, version, grant) in [
        (&within, "0.2.0", &[][..]),
        (&past, "0.3.0", &[PluginCapability::TerminalInput][..]),
    ] {
        first.replace_with(next);
        catalogue
            .sync(&repository())
            .await
            .unwrap_or_else(|refusal| panic!("{version}: {refusal}"));
        let before = catalogue
            .installation(environment(), &plugin())
            .expect("readable")
            .expect("installed")
            .package_digest;
        let refusal = install_as(
            &mut catalogue,
            &repository(),
            version,
            next.manifest_digest(),
            grant,
            false,
        )
        .await
        .expect_err("an increase the owner did not confirm");
        assert!(
            matches!(refusal, CatalogueError::OwnerConfirmationRequired { .. }),
            "{version}: {refusal:?}"
        );
        assert_eq!(
            catalogue
                .installation(environment(), &plugin())
                .expect("readable")
                .expect("installed")
                .package_digest,
            before,
            "{version}: the installation stays on the release it was on"
        );
        let installed = install_as(
            &mut catalogue,
            &repository(),
            version,
            next.manifest_digest(),
            grant,
            true,
        )
        .await
        .unwrap_or_else(|refusal| panic!("{version}: {refusal}"));
        assert_eq!(installed.package_digest, next.manifest_digest());
    }
}

/// Moving an installation to a repository whose ceiling permits more is an increase where the
/// installation could not do that under the repository it came from: what it could do is read
/// under the ceiling it was installed under, never the new one. The move installs with the owner's
/// confirmation and not without it.
///
/// KR-REQ-02.09, the part about enlarging what an installation may do: a first installation past
/// its ceiling, and a move to the wider repository, are each refused with
/// `OwnerConfirmationRequired` unless the owner confirmed them.
#[tokio::test]
async fn kr_req_11_11_a_move_to_a_wider_repository_is_an_increase_the_owner_confirms() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = Generation::build(
        home.path(),
        GenerationSpec {
            capabilities: passive_and(&[PluginCapability::TranscriptTail]),
            ..GenerationSpec::default()
        },
    )
    .await;
    let mut catalogue = enrolled(
        home.path(),
        &generation,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .await;
    let wide = RepositoryId::new("wide").expect("a valid repository identifier");
    catalogue
        .enrol(
            Enrolment::new(
                wide.clone(),
                RepositoryKind::Community,
                generation.metadata_url(),
                generation.targets_url(),
                generation.root_bytes(),
                RepositoryBudgets::defaults(),
                CapabilityCeiling::with([PluginCapability::TranscriptTail]),
            )
            .expect("an enrollable repository"),
            true,
        )
        .expect("the owner adopted the root");
    for id in [repository(), wide.clone()] {
        catalogue.sync(&id).await.expect("a generation");
    }
    let digest = generation.manifest_digest();
    let tail = [PluginCapability::TranscriptTail];

    // A first installation granted a transcript tail its repository's ceiling does not permit.
    let refusal = install_as(&mut catalogue, &repository(), "0.1.0", digest, &tail, false)
        .await
        .expect_err("past the ceiling, unconfirmed");
    assert!(
        matches!(refusal, CatalogueError::OwnerConfirmationRequired { .. }),
        "{refusal:?}"
    );
    install_as(&mut catalogue, &repository(), "0.1.0", digest, &tail, true)
        .await
        .expect("confirmed");
    catalogue
        .set_grant(environment(), &plugin(), InstallationGrant::none())
        .expect("the owner withdraws the grant");

    catalogue
        .set_enabled(environment(), &plugin(), true)
        .await
        .expect("enable before the move");
    // The same package from the wider repository needs no grant for the tail, and may do what the
    // installation it replaces may no longer do.
    let refusal = install_as(&mut catalogue, &wide, "0.1.0", digest, &[], false)
        .await
        .expect_err("a move that widens, unconfirmed");
    assert!(
        matches!(refusal, CatalogueError::OwnerConfirmationRequired { .. }),
        "{refusal:?}"
    );
    assert_eq!(
        catalogue
            .installation(environment(), &plugin())
            .expect("readable")
            .expect("installed")
            .repository,
        repository()
    );
    let moved = install_as(&mut catalogue, &wide, "0.1.0", digest, &[], true)
        .await
        .expect("a move the owner confirmed");
    assert!(moved.enabled, "the confirmed owner move lost its enable");
    assert_eq!(moved.repository, wide);
}

/// Removing a package and installing it again is not a way around the owner's confirmation: a
/// first installation granted terminal input needs it as much as a grant of it would.
#[tokio::test]
async fn kr_req_11_11_installing_again_after_a_removal_needs_the_owners_confirmation_again() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = Generation::build(
        home.path(),
        GenerationSpec {
            capabilities: passive_and(&[PluginCapability::TerminalInput]),
            ..GenerationSpec::default()
        },
    )
    .await;
    let mut catalogue = enrolled(
        home.path(),
        &generation,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .await;
    catalogue.sync(&repository()).await.expect("a generation");
    let digest = generation.manifest_digest();
    let input = [PluginCapability::TerminalInput];
    install_as(&mut catalogue, &repository(), "0.1.0", digest, &input, true)
        .await
        .expect("confirmed");
    catalogue
        .uninstall(environment(), &plugin())
        .expect("removed");

    let refusal = install_as(
        &mut catalogue,
        &repository(),
        "0.1.0",
        digest,
        &input,
        false,
    )
    .await
    .expect_err("installed again without the owner's confirmation");
    assert!(
        matches!(refusal, CatalogueError::OwnerConfirmationRequired { .. }),
        "{refusal:?}"
    );
    assert!(
        catalogue
            .installation(environment(), &plugin())
            .expect("readable")
            .is_none()
    );
}

/// An installation decided under one ceiling is refused where its repository has another by the
/// time the installation holds the repository, or by the time it commits: an owner's confirmation
/// was shown the first, and what the installation may do depends on it. Decided again under the
/// ceiling the repository has now, it installs.
#[tokio::test]
async fn kr_req_11_11_an_installation_decided_under_one_ceiling_is_refused_under_another() {
    for moment in [
        "before the repository is held",
        "while a payload is fetched",
    ] {
        let home = tempfile::tempdir().expect("a temporary directory");
        let generation = Generation::build(
            home.path(),
            GenerationSpec {
                capabilities: passive_and(&[PluginCapability::TranscriptTail]),
                ..GenerationSpec::default()
            },
        )
        .await;
        let mut catalogue = enrolled(
            home.path(),
            &generation,
            RepositoryBudgets::defaults(),
            CapabilityCeiling::default_ceiling(),
        )
        .await;
        catalogue.sync(&repository()).await.expect("a generation");
        let shown = CapabilityCeiling::default_ceiling();
        let wider = CapabilityCeiling::with([PluginCapability::TranscriptTail]);
        // Another catalogue on the same directory widens the repository's ceiling, as the owner
        // may.
        let root = home.path().join("catalogue");
        let widen = move || {
            let mut other = Catalogue::open(&root, local()).expect("a second catalogue");
            let mut enrolment = other
                .repository(&repository())
                .expect("readable")
                .expect("enrolled");
            enrolment.ceiling = CapabilityCeiling::with([PluginCapability::TranscriptTail]);
            other
                .update_enrolment(enrolment, true)
                .expect("the owner widened it");
        };
        if moment == "before the repository is held" {
            widen();
        } else {
            catalogue.set_transport(Arc::new(Interrupting {
                at: "/packages/",
                then: Arc::new(std::sync::Mutex::new(Some(Box::new(widen)))),
            }));
        }
        let digest = generation.manifest_digest();
        let refusal = install_decided_under(&mut catalogue, digest, &shown)
            .await
            .expect_err("decided under another ceiling");
        assert!(
            matches!(&refusal, CatalogueError::InvalidArgument { detail }
                if detail.contains("ceiling")),
            "{moment}: {refusal:?}"
        );
        assert!(
            catalogue
                .installation(environment(), &plugin())
                .expect("readable")
                .is_none(),
            "{moment}: nothing was installed"
        );
        let installed = install_decided_under(&mut catalogue, digest, &wider)
            .await
            .unwrap_or_else(|refusal| panic!("{moment}: {refusal}"));
        assert_eq!(installed.installation.package_digest, digest);
    }
}

/// Installs the example package at `digest`, granted a transcript tail, as the owner confirmed it
/// under `decided_under`.
async fn install_decided_under(
    catalogue: &mut Catalogue,
    digest: PayloadDigest,
    decided_under: &CapabilityCeiling,
) -> CatalogueResult<kr_plugin_catalogue::InstallationView> {
    catalogue
        .install_with(
            &repository(),
            environment(),
            &plugin(),
            &version(),
            digest,
            InstallationGrant::with([PluginCapability::TranscriptTail]),
            Some(decided_under),
            &mut Change::new(&Owner::confirming()),
        )
        .await
}

// ---------------------------------------------------------------------------------------------
// KR-REQ-11.12: budgets, and never evicting a live-bound or pinned payload
// ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn kr_req_11_12_a_metadata_budget_bounds_the_bytes_a_load_holds() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = Generation::build(home.path(), GenerationSpec::default()).await;
    let mut catalogue = enrolled(
        home.path(),
        &generation,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .await;

    // The budget is narrowed to one byte under the index's own signed length, so the refusal is
    // the declared check: the index's length is read from the metadata and compared before a byte
    // of the document itself is fetched.
    let index_bytes = std::fs::metadata(generation.targets_dir().join("index.json"))
        .expect("the index")
        .len();
    let mut budgets = RepositoryBudgets::defaults();
    budgets.metadata_bytes = U64::new(index_bytes - 1);
    let mut narrowed = catalogue
        .repository(&repository())
        .expect("readable")
        .expect("enrolled")
        .clone();
    narrowed.budgets = budgets;
    catalogue
        .update_enrolment(narrowed, false)
        .expect("narrowing a budget enlarges nothing");

    let refusal = catalogue
        .sync(&repository())
        .await
        .expect_err("over the metadata budget");
    assert_eq!(refusal.code(), ErrorCode::QuotaExceeded);
    let message = refusal.to_string();
    assert!(message.contains("metadata_bytes"), "{message}");
    assert!(message.contains("metadata budget"), "{message}");
    assert!(
        message.contains("last generation stays usable"),
        "{message}"
    );
}

#[tokio::test]
async fn kr_req_11_12_an_entry_budget_names_its_own_resource() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = Generation::build(home.path(), GenerationSpec::default()).await;
    let mut budgets = RepositoryBudgets::defaults();
    budgets.metadata_entries = U64::new(0);
    let mut catalogue = enrolled(
        home.path(),
        &generation,
        budgets,
        CapabilityCeiling::default_ceiling(),
    )
    .await;

    let refusal = catalogue
        .sync(&repository())
        .await
        .expect_err("over the entry budget");
    assert!(
        refusal.to_string().contains("metadata_entries"),
        "{refusal}"
    );
}

/// A synchronisation is held to the transfer limit by the bytes that arrive: one that passes it
/// is refused by the limit's name, the generation in use stays, and within the limit the next
/// synchronisation moves on.
#[tokio::test]
async fn a_synchronisation_past_the_transfer_limit_is_refused_by_name_and_the_generation_in_use_stays()
 {
    let home = tempfile::tempdir().expect("a temporary directory");
    let first = Generation::build(home.path(), GenerationSpec::default()).await;
    let second = Generation::build(
        &home.path().join("second"),
        GenerationSpec {
            generation: 2,
            package_version: "0.2.0".to_owned(),
            keys: Some(first.keys()),
            ..GenerationSpec::default()
        },
    )
    .await;
    let mut catalogue = enrolled(
        home.path(),
        &first,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .await;
    catalogue
        .sync(&repository())
        .await
        .expect("the first generation");
    first.replace_with(&second);
    let generation_in_use = |catalogue: &Catalogue| {
        catalogue
            .active(&repository())
            .expect("enrolled")
            .expect("a generation")
            .generation
    };

    catalogue.limits_in_force().put(Limits {
        transfer_bytes: 1,
        ..Limits::default()
    });
    let refusal = catalogue
        .sync(&repository())
        .await
        .expect_err("past the transfer limit");
    let CatalogueError::ResourceLimit(limit) = &refusal else {
        panic!("{refusal:?}");
    };
    assert_eq!(limit.resource, Resource::TransferBytes);
    assert_eq!(limit.stage, Stage::Actual);
    assert_eq!(limit.limit, 1);
    assert_eq!(refusal.code(), ErrorCode::QuotaExceeded);
    let message = refusal.to_string();
    assert!(message.contains("transfer_bytes"), "{message}");
    assert!(
        message.contains("last generation stays usable"),
        "{message}"
    );
    assert_eq!(generation_in_use(&catalogue), 1);

    catalogue.limits_in_force().put(Limits {
        transfer_bytes: u64::MAX,
        ..Limits::default()
    });
    catalogue
        .sync(&repository())
        .await
        .expect("within the transfer limit");
    assert_eq!(generation_in_use(&catalogue), 2);
}

/// The transfer limit refuses the index, and a full mirror's payloads, by their signed sizes
/// before a byte of them is fetched: the index when the metadata already fetched and the index's
/// signed length together pass it, and the mirror when everything the synchronisation fetched and
/// the payloads it still needs together pass it. At exactly what it transfers, it completes.
#[tokio::test]
async fn the_transfer_limit_refuses_the_index_and_a_mirror_by_their_signed_sizes_before_fetching_them()
 {
    for mirror in [false, true] {
        let home = tempfile::tempdir().expect("a temporary directory");
        let generation = Generation::build(home.path(), GenerationSpec::default()).await;
        let mut budgets = RepositoryBudgets::defaults();
        budgets.full_offline_mirror = mirror;

        // What one synchronisation of this generation transfers, on a catalogue of its own.
        let measuring = tempfile::tempdir().expect("a temporary directory");
        let measured = Metered::default();
        let mut catalogue = enrolled(
            measuring.path(),
            &generation,
            budgets,
            CapabilityCeiling::default_ceiling(),
        )
        .await;
        catalogue.set_transport(Arc::new(measured.clone()));
        catalogue
            .sync(&repository())
            .await
            .expect("a whole synchronisation");
        let whole = measured.total();
        assert_eq!(
            measured.fetched("/packages/"),
            mirror,
            "mirror {mirror}: only a mirror fetches payloads"
        );

        let watched = Metered::default();
        let mut catalogue = enrolled(
            home.path(),
            &generation,
            budgets,
            CapabilityCeiling::default_ceiling(),
        )
        .await;
        catalogue.set_transport(Arc::new(watched.clone()));
        catalogue.limits_in_force().put(Limits {
            transfer_bytes: whole - 1,
            ..Limits::default()
        });
        let refusal = catalogue
            .sync(&repository())
            .await
            .expect_err("one byte past the transfer limit");
        let CatalogueError::ResourceLimit(limit) = &refusal else {
            panic!("mirror {mirror}: {refusal:?}");
        };
        assert_eq!(limit.resource, Resource::TransferBytes, "mirror {mirror}");
        assert_eq!(limit.stage, Stage::Declared, "mirror {mirror}");
        assert_eq!(limit.requested, whole, "mirror {mirror}");
        assert!(
            !watched.fetched("/packages/"),
            "mirror {mirror}: no payload was fetched"
        );
        assert_eq!(
            watched.fetched("index.json"),
            mirror,
            "mirror {mirror}: the index is fetched only when it fits"
        );
        assert!(
            catalogue.active(&repository()).expect("enrolled").is_none(),
            "mirror {mirror}: no generation was activated"
        );

        catalogue.limits_in_force().put(Limits {
            transfer_bytes: whole,
            ..Limits::default()
        });
        catalogue
            .sync(&repository())
            .await
            .expect("at exactly what it transfers");
        assert!(
            catalogue.active(&repository()).expect("enrolled").is_some(),
            "mirror {mirror}"
        );
    }
}

/// A full mirror counts a payload it holds only when the payload is intact: a copy of the declared
/// size whose bytes are not the payload is fetched again, so it counts toward the transfer limit
/// before anything is fetched or removed, and a limit it would pass refuses the mirror at the
/// declared stage. Within the limit the mirror fetches it and holds it intact.
#[tokio::test]
async fn a_mirror_counts_a_corrupt_copy_it_holds_toward_the_transfer_limit() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = Generation::build(home.path(), GenerationSpec::default()).await;
    let mut budgets = RepositoryBudgets::defaults();
    budgets.full_offline_mirror = true;
    let mut catalogue = enrolled(
        home.path(),
        &generation,
        budgets,
        CapabilityCeiling::default_ceiling(),
    )
    .await;
    let metered = Metered::default();
    catalogue.set_transport(Arc::new(metered.clone()));
    catalogue.sync(&repository()).await.expect("mirrored");

    // What a synchronisation that holds every payload already transfers: its metadata and index.
    let (before, fetches) = (metered.total(), metered.fetches("/packages/"));
    catalogue
        .sync(&repository())
        .await
        .expect("again, with every payload held");
    assert_eq!(metered.fetches("/packages/"), fetches, "no payload fetched");
    let again = metered.total() - before;

    // One payload held at its declared size, and not its bytes.
    let store = catalogue.store(&repository()).expect("enrolled");
    let (digest, size) = payloads_of(&generation)
        .into_iter()
        .next()
        .expect("a payload");
    std::fs::write(
        store.payload_path(digest),
        vec![0u8; usize::try_from(size).expect("a size")],
    )
    .expect("writable");
    assert!(!store.holds_payload(digest, size).expect("readable"));

    catalogue.limits_in_force().put(Limits {
        transfer_bytes: again + size - 1,
        ..Limits::default()
    });
    let refusal = catalogue
        .sync(&repository())
        .await
        .expect_err("the corrupt copy is fetched again, past the limit");
    let CatalogueError::ResourceLimit(limit) = &refusal else {
        panic!("{refusal:?}");
    };
    assert_eq!(limit.resource, Resource::TransferBytes);
    assert_eq!(
        limit.stage,
        Stage::Declared,
        "refused before anything is fetched"
    );
    assert_eq!(limit.requested, again + size);
    assert_eq!(metered.fetches("/packages/"), fetches, "no payload fetched");

    catalogue.limits_in_force().put(Limits {
        transfer_bytes: u64::MAX,
        ..Limits::default()
    });
    catalogue
        .sync(&repository())
        .await
        .expect("within the limit");
    assert!(store.holds_payload(digest, size).expect("readable"));
}

/// A package whose `sdk_range` excludes the SDK this host implements is refused when somebody
/// installs it, with the range as the refusal and before any of it is fetched: the repository's
/// generation, which lists it among releases for other hosts, is still taken.
#[tokio::test]
async fn a_package_that_needs_a_newer_sdk_is_refused_before_it_is_fetched() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let package = home.path().join("newer-package");
    std::fs::create_dir_all(&package).expect("a directory");
    let example = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/plugins/valid/example-declarative");
    for name in ["plugin.json", "presentation.json"] {
        std::fs::copy(example.join(name), package.join(name)).expect("copies");
    }
    let manifest = package.join("plugin.json");
    let mut document: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&manifest).expect("reads")).expect("JSON");
    document["sdk_range"] = serde_json::json!(">=0.1.99, <0.2.0");
    std::fs::write(
        &manifest,
        serde_json::to_vec_pretty(&document).expect("writes"),
    )
    .expect("writes");

    let generation = Generation::build(
        home.path(),
        GenerationSpec {
            package: Some(package),
            ..GenerationSpec::default()
        },
    )
    .await;
    let mut catalogue = enrolled(
        home.path(),
        &generation,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .await;
    let metered = Metered::default();
    catalogue.set_transport(Arc::new(metered.clone()));
    catalogue
        .sync(&repository())
        .await
        .expect("a generation that lists a package for a newer SDK is taken");
    let fetched = metered.fetches("/packages/");

    let refusal = catalogue
        .activate_package(
            &repository(),
            &plugin(),
            &version(),
            FetchReason::ExplicitInstall,
        )
        .await
        .expect_err("the package needs a newer SDK");
    let CatalogueError::UnsafePackage { detail } = &refusal else {
        panic!("{refusal:?}");
    };
    assert!(
        detail.contains("sdk_range >=0.1.99, <0.2.0")
            && detail.contains(kr_plugin_sdk::version::SDK_VERSION),
        "{detail}"
    );
    assert_eq!(
        metered.fetches("/packages/"),
        fetched,
        "nothing of the package is fetched"
    );
}

/// A repository whose newest release of a package needs a newer SDK than this host implements: the
/// release the host has installed stays installed, the newer one is refused for its range before
/// anything of it is fetched, and the refusal changes nothing about the installation.
#[tokio::test]
async fn a_release_for_a_newer_sdk_leaves_the_installed_release_in_place() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let mut newer = support::example_entry();
    newer.version = PackageVersion::parse("0.2.0").expect("a valid version");
    newer.sdk_range =
        kr_plugin_sdk::version::VersionRange::parse(">=0.1.99, <0.2.0").expect("a valid range");
    newer.manifest_digest = PayloadDigest::of(b"the manifest of the newer release");
    let generation = Generation::build(
        home.path(),
        GenerationSpec {
            listed_only: vec![newer.clone()],
            ..GenerationSpec::default()
        },
    )
    .await;
    let mut catalogue = enrolled(
        home.path(),
        &generation,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .await;
    catalogue
        .sync(&repository())
        .await
        .expect("a generation that lists a release for a newer SDK is taken");
    let metered = Metered::default();
    catalogue.set_transport(Arc::new(metered.clone()));
    catalogue
        .install(
            &repository(),
            environment(),
            &plugin(),
            &version(),
            generation.manifest_digest(),
            InstallationGrant::none(),
        )
        .await
        .expect("the release this host implements the SDK of installs");
    let fetched = metered.fetches("/packages/");

    let refusal = catalogue
        .install(
            &repository(),
            environment(),
            &plugin(),
            &newer.version,
            newer.manifest_digest,
            InstallationGrant::none(),
        )
        .await
        .expect_err("the newest release needs a newer SDK");
    let CatalogueError::UnsafePackage { detail } = &refusal else {
        panic!("{refusal:?}");
    };
    assert!(detail.contains("sdk_range >=0.1.99, <0.2.0"), "{detail}");
    assert_eq!(
        metered.fetches("/packages/"),
        fetched,
        "nothing of the newer release is fetched"
    );

    // What an owner is shown before confirming an installation reads the manifest, which is
    // fetched when it is not held: for a release that needs a newer SDK it is not fetched.
    let statement = catalogue
        .grant_statement(
            &repository(),
            &plugin(),
            &newer.version,
            newer.manifest_digest,
            &InstallationGrant::none(),
        )
        .await
        .expect_err("the newest release needs a newer SDK");
    let CatalogueError::UnsafePackage { detail } = &statement else {
        panic!("{statement:?}");
    };
    assert!(detail.contains("sdk_range >=0.1.99, <0.2.0"), "{detail}");
    assert_eq!(
        metered.fetches("/packages/"),
        fetched,
        "the manifest of the newer release is not fetched to describe it"
    );

    let installed = catalogue
        .installation(environment(), &plugin())
        .expect("readable")
        .expect("still installed");
    assert_eq!(installed.version, version());
    assert_eq!(installed.package_digest, generation.manifest_digest());
    assert!(complete(
        &catalogue.store(&repository()).expect("enrolled"),
        generation.manifest_digest()
    ));
}

/// A package that a host of a later SDK extracted into the same store is not installed by its
/// digest here: the installation is refused for its range, nothing is fetched, and the release
/// that is installed stays. This is what a rollback meets.
#[tokio::test]
async fn a_package_extracted_for_a_newer_sdk_is_refused_by_its_range_and_the_installed_release_stays()
 {
    let home = tempfile::tempdir().expect("a temporary directory");
    let newer = home.path().join("newer-package");
    std::fs::create_dir_all(&newer).expect("a directory");
    let example = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/plugins/valid/example-declarative");
    for name in ["plugin.json", "presentation.json"] {
        std::fs::copy(example.join(name), newer.join(name)).expect("copies");
    }
    let manifest_path = newer.join("plugin.json");
    let mut document: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&manifest_path).expect("reads")).expect("JSON");
    document["version"] = serde_json::json!("0.2.0");
    document["sdk_range"] = serde_json::json!(">=0.1.99, <0.2.0");
    let manifest_bytes = serde_json::to_vec_pretty(&document).expect("writes");
    std::fs::write(&manifest_path, &manifest_bytes).expect("writes");
    let manifest: kr_plugin_sdk::plugin::PluginManifest =
        serde_json::from_slice(&manifest_bytes).expect("a manifest");
    let entry = kr_plugin_sdk::catalogue::IndexEntry::from_manifest(
        &manifest,
        PayloadDigest::of(&manifest_bytes),
        manifest_bytes.len() as u64,
    );

    let generation = Generation::build(
        home.path(),
        GenerationSpec {
            listed_only: vec![entry.clone()],
            ..GenerationSpec::default()
        },
    )
    .await;
    let mut catalogue = enrolled(
        home.path(),
        &generation,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .await;
    catalogue
        .sync(&repository())
        .await
        .expect("a generation that lists a release for a newer SDK is taken");
    let metered = Metered::default();
    catalogue.set_transport(Arc::new(metered.clone()));
    catalogue
        .install(
            &repository(),
            environment(),
            &plugin(),
            &version(),
            generation.manifest_digest(),
            InstallationGrant::none(),
        )
        .await
        .expect("the release this host implements the SDK of installs");
    let fetched = metered.fetches("/packages/");

    // The other host's extraction: the files are where an activation puts them, whole.
    let store = catalogue.store(&repository()).expect("enrolled");
    let directory = store.package_dir(entry.manifest_digest);
    std::fs::create_dir_all(&directory).expect("a directory");
    for name in ["plugin.json", "presentation.json"] {
        std::fs::copy(newer.join(name), directory.join(name)).expect("copies");
    }
    assert!(
        complete(&store, entry.manifest_digest),
        "the extracted package checks out as a package held here"
    );

    let refusal = catalogue
        .install(
            &repository(),
            environment(),
            &plugin(),
            &entry.version,
            entry.manifest_digest,
            InstallationGrant::none(),
        )
        .await
        .expect_err("the extracted package needs a newer SDK");
    let CatalogueError::UnsafePackage { detail } = &refusal else {
        panic!("{refusal:?}");
    };
    assert!(detail.contains("sdk_range >=0.1.99, <0.2.0"), "{detail}");
    assert_eq!(metered.fetches("/packages/"), fetched, "nothing is fetched");
    let installed = catalogue
        .installation(environment(), &plugin())
        .expect("readable")
        .expect("still installed");
    assert_eq!(installed.version, version());
    assert_eq!(installed.package_digest, generation.manifest_digest());
}

fn connector_id() -> PluginId {
    PluginId::new("kalareach/example-connector").expect("a valid plugin identifier")
}

/// The example connector package, copied under `into` as the release `version` that states
/// `range`, with a table that carries the member that arrived at SDK 0.1.7 when `hidden_when` is
/// set. The manifest declares the table's digest and size, so the copy is a whole package.
fn connector_release(
    into: &std::path::Path,
    version: &str,
    range: &str,
    hidden_when: bool,
) -> std::path::PathBuf {
    let directory = into.join(format!("connector-{version}"));
    std::fs::create_dir_all(&directory).expect("a directory");
    let example = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/plugins/valid/example-connector");
    for name in ["plugin.json", "presentation.json", "connector.json"] {
        std::fs::copy(example.join(name), directory.join(name)).expect("copies");
    }
    let read = |name: &str| -> serde_json::Value {
        serde_json::from_slice(&std::fs::read(directory.join(name)).expect("reads")).expect("JSON")
    };
    let mut table = read("connector.json");
    if hidden_when {
        table["messages"] =
            serde_json::json!({ "params": "params", "result": "result", "error": "error" });
        table["observation"] = serde_json::json!({ "selections": [{
            "method": "status.read",
            "thread": { "segments": [
                { "type": "member", "name": "result" },
                { "type": "member", "name": "thread" },
                { "type": "member", "name": "id" },
            ] },
            "hidden_when": [{
                "place": { "segments": [
                    { "type": "member", "name": "params" },
                    { "type": "member", "name": "marked" },
                ] },
                "values": ["x"],
            }],
        }] });
    }
    let table_bytes = serde_json::to_vec_pretty(&table).expect("writes");
    std::fs::write(directory.join("connector.json"), &table_bytes).expect("writes");
    let mut manifest = read("plugin.json");
    manifest["version"] = serde_json::json!(version);
    manifest["sdk_range"] = serde_json::json!(range);
    let record = manifest["payloads"]
        .as_array_mut()
        .expect("payloads")
        .iter_mut()
        .find(|payload| payload["path"] == "connector.json")
        .expect("the table's payload");
    record["digest"] = serde_json::json!(PayloadDigest::of(&table_bytes).to_string());
    record["size_bytes"] = serde_json::json!(table_bytes.len().to_string());
    std::fs::write(
        directory.join("plugin.json"),
        serde_json::to_vec_pretty(&manifest).expect("writes"),
    )
    .expect("writes");
    directory
}

/// Installs a release of the example connector as the owner, who confirms the grant that gives it
/// every capability it asks for.
async fn install_connector(
    catalogue: &mut Catalogue,
    entry: &kr_plugin_sdk::catalogue::IndexEntry,
    version: &PackageVersion,
    digest: PayloadDigest,
) -> CatalogueResult<Installation> {
    let grant =
        InstallationGrant::with(entry.capabilities.iter().map(|request| request.capability));
    catalogue
        .install_with(
            &repository(),
            environment(),
            &connector_id(),
            version,
            digest,
            grant,
            None,
            &mut Change::new(&Owner::confirming()),
        )
        .await
        .map(|view| view.installation)
}

/// A catalogue with the first release of the example connector installed, and a second release
/// that its repository lists and that another host extracted into the store: the second release
/// states `range` and carries the table that `hidden_when` says. Nothing of the second release was
/// fetched. Returns the catalogue, the first release's digest, the second release's entry, the
/// record of fetches and how many there were.
async fn connector_with_an_extracted_release(
    home: &std::path::Path,
    range: &str,
    hidden_when: bool,
) -> (
    Catalogue,
    PayloadDigest,
    kr_plugin_sdk::catalogue::IndexEntry,
    Metered,
    usize,
) {
    let first = connector_release(home, "0.1.0", ">=0.1.1, <0.2.0", false);
    let second = connector_release(home, "0.2.0", range, hidden_when);
    let manifest_bytes = std::fs::read(second.join("plugin.json")).expect("reads");
    let manifest: kr_plugin_sdk::plugin::PluginManifest =
        serde_json::from_slice(&manifest_bytes).expect("a manifest");
    let entry = kr_plugin_sdk::catalogue::IndexEntry::from_manifest(
        &manifest,
        PayloadDigest::of(&manifest_bytes),
        manifest_bytes.len() as u64,
    );
    let generation = Generation::build(
        home,
        GenerationSpec {
            package: Some(first),
            listed_only: vec![entry.clone()],
            ..GenerationSpec::default()
        },
    )
    .await;
    let mut catalogue = enrolled(
        home,
        &generation,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .await;
    catalogue
        .sync(&repository())
        .await
        .expect("a generation that lists the second release is taken");
    let metered = Metered::default();
    catalogue.set_transport(Arc::new(metered.clone()));
    install_connector(
        &mut catalogue,
        &entry,
        &PackageVersion::parse("0.1.0").expect("a valid version"),
        generation.manifest_digest(),
    )
    .await
    .expect("the first release installs");
    let fetched = metered.fetches("/packages/");

    // The other host's extraction: the files are where an activation puts them, whole.
    let store = catalogue.store(&repository()).expect("enrolled");
    let directory = store.package_dir(entry.manifest_digest);
    std::fs::create_dir_all(&directory).expect("a directory");
    for name in ["plugin.json", "presentation.json", "connector.json"] {
        std::fs::copy(second.join(name), directory.join(name)).expect("copies");
    }
    assert!(
        complete(&store, entry.manifest_digest),
        "the extracted package checks out as a package held here"
    );
    (
        catalogue,
        generation.manifest_digest(),
        entry,
        metered,
        fetched,
    )
}

/// A package in the store that the package check refuses is not installed, by its digest or
/// through its entry: the refusal has the check's own words, nothing is fetched, and the release
/// that is installed stays. The check is the one the worker runs on an installed package, so the
/// installation never records a package that the worker then refuses.
#[tokio::test]
async fn a_package_in_the_store_that_the_package_check_refuses_is_not_installed() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let (mut catalogue, first, entry, metered, fetched) =
        connector_with_an_extracted_release(home.path(), ">=0.1.7, <0.2.0-rc.1", true).await;

    let by_digest = install_connector(
        &mut catalogue,
        &entry,
        &entry.version,
        entry.manifest_digest,
    )
    .await
    .expect_err("the package check refuses the extracted package");
    let through_entry = catalogue
        .activate_package(
            &repository(),
            &connector_id(),
            &entry.version,
            FetchReason::ExplicitInstall,
        )
        .await
        .expect_err("the package check refuses the extracted package");
    for refusal in [&by_digest, &through_entry] {
        let CatalogueError::UnsafePackage { detail } = refusal else {
            panic!("{refusal:?}");
        };
        assert!(
            detail.contains("SelectionRoute.hidden_when") && detail.contains("SDK 0.1.7"),
            "{detail}"
        );
    }
    assert_eq!(metered.fetches("/packages/"), fetched, "nothing is fetched");
    let installed = catalogue
        .installation(environment(), &connector_id())
        .expect("readable")
        .expect("still installed");
    assert_eq!(
        installed.version,
        PackageVersion::parse("0.1.0").expect("a valid version")
    );
    assert_eq!(installed.package_digest, first);
}

/// A package in the store that the package check admits is installed from the store without a
/// fetch, by its digest and through its entry.
#[tokio::test]
async fn a_package_in_the_store_that_the_package_check_admits_is_installed_without_a_fetch() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let (mut catalogue, _first, entry, metered, fetched) =
        connector_with_an_extracted_release(home.path(), ">=0.1.7, <0.2.0", true).await;

    let digest = catalogue
        .activate_package(
            &repository(),
            &connector_id(),
            &entry.version,
            FetchReason::ExplicitInstall,
        )
        .await
        .expect("the package check admits the extracted package");
    assert_eq!(digest, entry.manifest_digest);
    install_connector(
        &mut catalogue,
        &entry,
        &entry.version,
        entry.manifest_digest,
    )
    .await
    .expect("the package check admits the extracted package");
    assert_eq!(metered.fetches("/packages/"), fetched, "nothing is fetched");
    let installed = catalogue
        .installation(environment(), &connector_id())
        .expect("readable")
        .expect("installed");
    assert_eq!(installed.version, entry.version);
    assert_eq!(installed.package_digest, entry.manifest_digest);
}

/// A package that is fetched into a stored directory that holds a file its manifest does not
/// declare, and lacks a declared one, is given back through the same package check as any other
/// package: the repair of the directory restores the declared files and leaves the other, and the
/// installation is refused with the check's words while the installed release stays.
#[tokio::test]
async fn a_package_fetched_into_a_directory_with_an_undeclared_file_is_refused() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let first = connector_release(home.path(), "0.1.0", ">=0.1.1, <0.2.0", false);
    let second = connector_release(home.path(), "0.2.0", ">=0.1.7, <0.2.0", true);
    let manifest_bytes = std::fs::read(second.join("plugin.json")).expect("reads");
    let manifest: kr_plugin_sdk::plugin::PluginManifest =
        serde_json::from_slice(&manifest_bytes).expect("a manifest");
    let entry = kr_plugin_sdk::catalogue::IndexEntry::from_manifest(
        &manifest,
        PayloadDigest::of(&manifest_bytes),
        manifest_bytes.len() as u64,
    );
    let generation = Generation::build(
        home.path(),
        GenerationSpec {
            package: Some(first),
            ..GenerationSpec::default()
        },
    )
    .await;
    let mut catalogue = enrolled(
        home.path(),
        &generation,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .await;
    catalogue.sync(&repository()).await.expect("a generation");
    let first_version = PackageVersion::parse("0.1.0").expect("a valid version");
    install_connector(
        &mut catalogue,
        &entry,
        &first_version,
        generation.manifest_digest(),
    )
    .await
    .expect("the first release installs");

    // The repository publishes the second release, whose directory in the store holds one of its
    // files and a file that its manifest does not declare.
    generation
        .rewrite_with(GenerationSpec {
            generation: 2,
            package: Some(second.clone()),
            ..GenerationSpec::default()
        })
        .await;
    catalogue
        .sync(&repository())
        .await
        .expect("the next generation");
    let store = catalogue.store(&repository()).expect("enrolled");
    let directory = store.package_dir(entry.manifest_digest);
    std::fs::create_dir_all(&directory).expect("a directory");
    for name in ["plugin.json", "connector.json"] {
        std::fs::copy(second.join(name), directory.join(name)).expect("copies");
    }
    std::fs::write(directory.join("undeclared.bin"), b"not declared").expect("writes");
    assert!(
        !complete(&store, entry.manifest_digest),
        "a declared file is missing"
    );

    let refusal = install_connector(
        &mut catalogue,
        &entry,
        &entry.version,
        entry.manifest_digest,
    )
    .await
    .expect_err("the package check refuses the repaired directory");
    let CatalogueError::UnsafePackage { detail } = &refusal else {
        panic!("{refusal:?}");
    };
    assert!(detail.contains("undeclared.bin"), "{detail}");
    let installed = catalogue
        .installation(environment(), &connector_id())
        .expect("readable")
        .expect("still installed");
    assert_eq!(installed.version, first_version);
    assert_eq!(installed.package_digest, generation.manifest_digest());
}

/// Reads the local repository, and records every address fetched with the bytes its answer
/// delivered.
#[derive(Clone, Debug, Default)]
struct Metered {
    delivered: Arc<std::sync::Mutex<Vec<(url::Url, u64)>>>,
}

impl Metered {
    /// Returns the bytes every fetch delivered, together.
    fn total(&self) -> u64 {
        self.delivered
            .lock()
            .expect("the list")
            .iter()
            .map(|(_, bytes)| bytes)
            .sum()
    }

    /// Returns true when an address whose path holds `part` was fetched.
    fn fetched(&self, part: &str) -> bool {
        self.fetches(part) > 0
    }

    /// Returns how many fetches were of an address whose path holds `part`.
    fn fetches(&self, part: &str) -> usize {
        self.delivered
            .lock()
            .expect("the list")
            .iter()
            .filter(|(url, _)| url.path().contains(part))
            .count()
    }
}

#[tough::async_trait]
impl tough::Transport for Metered {
    async fn fetch(&self, url: url::Url) -> Result<tough::TransportStream, tough::TransportError> {
        use futures::StreamExt as _;

        let stream = tough::FilesystemTransport.fetch(url.clone()).await?;
        let delivered = Arc::clone(&self.delivered);
        let at = {
            let mut list = delivered.lock().expect("the list");
            list.push((url, 0));
            list.len() - 1
        };
        Ok(Box::pin(stream.inspect(move |chunk| {
            if let Ok(bytes) = chunk {
                delivered.lock().expect("the list")[at].1 += bytes.len() as u64;
            }
        })))
    }
}

#[test]
fn kr_req_11_12_the_defaults_are_sixty_four_mebibytes_a_hundred_thousand_entries_and_a_gibibyte() {
    let ledger = BudgetLedger::new(RepositoryBudgets::defaults());
    assert!(
        ledger
            .check_metadata_bytes(64 * 1024 * 1024, Stage::Declared, "index.json")
            .is_ok()
    );
    assert!(
        ledger
            .check_metadata_bytes(64 * 1024 * 1024 + 1, Stage::Declared, "index.json")
            .is_err()
    );
    assert!(
        ledger
            .check_metadata_entries(100_000, Stage::Declared, "index.json")
            .is_ok()
    );
    assert!(
        ledger
            .check_metadata_entries(100_001, Stage::Declared, "index.json")
            .is_err()
    );
    assert!(
        ledger
            .check_payload_bytes(1024 * 1024 * 1024, Stage::Declared, "component.wasm")
            .is_ok()
    );
    assert!(
        ledger
            .check_payload_bytes(1024 * 1024 * 1024 + 1, Stage::Declared, "component.wasm")
            .is_err()
    );
    // Two generations kept, and room for both of them beside the trust checkpoint.
    assert_eq!(ledger.budgets().retained_generations.get(), 2);
    assert_eq!(
        ledger.budgets().retained_metadata_bytes.get(),
        2 * 64 * 1024 * 1024
    );
}

/// The index documents a repository's store holds, by digest.
fn index_documents(catalogue: &Catalogue) -> BTreeSet<PayloadDigest> {
    catalogue
        .store(&repository())
        .expect("enrolled")
        .index_documents()
        .expect("a readable store")
        .into_keys()
        .collect()
}

/// A repository keeps as many generations as its retained-generation budget allows, the one it is
/// on among them, however many it accepts. At the limit nothing goes; one past it, the oldest it
/// is no longer on goes, its index document with it, as the next one is accepted. An index
/// document nothing names, left by a sync that stopped, goes the same way.
#[tokio::test]
async fn kr_req_11_12_a_repository_keeps_as_many_generations_as_its_budget_allows() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = Generation::build(home.path(), GenerationSpec::default()).await;
    let mut catalogue = enrolled(
        home.path(),
        &generation,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .await;
    let mut accepted = Vec::new();
    for number in 1..=4u64 {
        if number > 1 {
            generation.rewrite_as(number).await;
        }
        if number == 3 {
            let store = catalogue.store(&repository()).expect("enrolled");
            std::fs::write(
                store.index_path(PayloadDigest::of(b"a document nothing names")),
                b"{}",
            )
            .expect("writable");
        }
        catalogue
            .sync(&repository())
            .await
            .expect("a verified generation");
        let active = catalogue
            .active(&repository())
            .expect("enrolled")
            .expect("a generation");
        assert_eq!(active.generation, number);
        accepted.push(active.index_digest);
        let kept: BTreeSet<PayloadDigest> = accepted.iter().rev().take(2).copied().collect();
        assert_eq!(
            index_documents(&catalogue),
            kept,
            "after generation {number}"
        );
    }
}

/// Enrols the generation published at `at` into a catalogue of its own under `root`, with a
/// retained metadata budget of `budget` bytes.
fn retaining_at(
    root: &std::path::Path,
    at: &std::path::Path,
    root_bytes: Vec<u8>,
    budget: u64,
) -> Catalogue {
    let mut budgets = RepositoryBudgets::defaults();
    budgets.retained_metadata_bytes = U64::new(budget);
    let mut catalogue = Catalogue::open(root, local()).expect("an openable catalogue");
    catalogue
        .enrol(
            Enrolment::new(
                repository(),
                RepositoryKind::Official,
                support::directory_url(&at.join("metadata")),
                support::directory_url(&at.join("targets")),
                root_bytes,
                budgets,
                CapabilityCeiling::default_ceiling(),
            )
            .expect("an enrollable repository"),
            true,
        )
        .expect("the owner adopted the root");
    catalogue
}

/// What a repository's store keeps against its retained metadata budget: the checkpoint, and every
/// index document there.
fn retained_bytes(catalogue: &Catalogue) -> u64 {
    let store = catalogue.store(&repository()).expect("enrolled");
    store.checkpoint_bytes().expect("readable")
        + store
            .index_documents()
            .expect("readable")
            .into_values()
            .sum::<u64>()
}

/// The checkpoint and the index sizes a sync of `first` and then `second` leaves, measured in a
/// catalogue of their own under `home` with room to spare.
async fn measured(
    home: &std::path::Path,
    first: &Generation,
    second: &Generation,
) -> (u64, u64, u64, u64) {
    let at = home.join("probe").join("generation");
    support::copy_tree(&first.directory(), &at);
    let mut probe = retaining_at(
        &home.join("probe-catalogue"),
        &at,
        first.root_bytes(),
        RepositoryBudgets::defaults().retained_metadata_bytes.get(),
    );
    probe
        .sync(&repository())
        .await
        .expect("the first generation");
    let store = probe.store(&repository()).expect("enrolled");
    let first_checkpoint = store.checkpoint_bytes().expect("readable");
    let first_index: u64 = store
        .index_documents()
        .expect("readable")
        .into_values()
        .sum();
    std::fs::remove_dir_all(&at).expect("removable");
    support::copy_tree(&second.directory(), &at);
    probe
        .sync(&repository())
        .await
        .expect("the second generation");
    let second_checkpoint = store.checkpoint_bytes().expect("readable");
    let second_index = store
        .index_documents()
        .expect("readable")
        .into_values()
        .sum::<u64>()
        - first_index;
    (
        first_checkpoint,
        first_index,
        second_checkpoint,
        second_index,
    )
}

/// The trust checkpoint and every kept index count against the retained metadata budget, at each
/// limit and one past it.
///
/// A generation that fits beside the one before is kept with it. One byte less and the one before
/// goes to make room, down to the checkpoint and the new index filling the budget exactly. One
/// byte less again and the generation is refused before anything is kept for it, and the one in
/// use stays, with its index and the checkpoint it was accepted with, as it was.
#[tokio::test]
async fn kr_req_11_12_the_retained_metadata_budget_counts_the_checkpoint_and_every_kept_index() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let first = Generation::build(&home.path().join("first"), GenerationSpec::default()).await;
    // The second generation asks for more, so its index is the larger of the two.
    let second = Generation::build(
        &home.path().join("second"),
        GenerationSpec {
            generation: 2,
            keys: Some(first.keys()),
            capabilities: vec![
                PluginCapability::MetadataMatch,
                PluginCapability::DeclarativePresentation,
                PluginCapability::BrokerSemanticEvents,
                PluginCapability::TerminalStream,
                PluginCapability::TranscriptTail,
                PluginCapability::ProcessObserve,
                PluginCapability::UpstreamAction,
                PluginCapability::FilesystemRead,
            ],
            ..GenerationSpec::default()
        },
    )
    .await;
    let (first_checkpoint, first_index, checkpoint, second_index) =
        measured(home.path(), &first, &second).await;
    assert!(
        first_index < second_index && first_checkpoint + first_index < checkpoint + second_index,
        "{first_checkpoint} {first_index} {checkpoint} {second_index}"
    );

    let both = checkpoint + first_index + second_index;
    for (budget, kept) in [
        (both, Some(2)),
        (both - 1, Some(1)),
        (checkpoint + second_index, Some(1)),
        (checkpoint + second_index - 1, None),
    ] {
        let at = home
            .path()
            .join(format!("case-{budget}"))
            .join("generation");
        support::copy_tree(&first.directory(), &at);
        let mut catalogue = retaining_at(
            &home.path().join(format!("catalogue-{budget}")),
            &at,
            first.root_bytes(),
            budget,
        );
        catalogue
            .sync(&repository())
            .await
            .expect("the first generation fits");
        let before = (index_documents(&catalogue), checkpoint_of(&catalogue));
        std::fs::remove_dir_all(&at).expect("removable");
        support::copy_tree(&second.directory(), &at);
        let outcome = catalogue.sync(&repository()).await;
        let active = catalogue
            .active(&repository())
            .expect("enrolled")
            .expect("a generation");
        assert!(retained_bytes(&catalogue) <= budget, "{budget}");
        if let Some(kept) = kept {
            outcome.unwrap_or_else(|refusal| panic!("{budget}: {refusal}"));
            assert_eq!(active.generation, 2, "{budget}");
            assert_eq!(index_documents(&catalogue).len(), kept, "{budget}");
            continue;
        }
        let refusal = outcome.expect_err("the checkpoint and the new index alone are past it");
        let CatalogueError::ResourceLimit(limit) = &refusal else {
            panic!("{budget}: {refusal:?}");
        };
        assert_eq!(limit.resource, Resource::RetainedMetadataBytes);
        assert_eq!(limit.requested, checkpoint + second_index);
        assert_eq!(active.generation, 1);
        assert_eq!(
            (index_documents(&catalogue), checkpoint_of(&catalogue)),
            before
        );
        catalogue
            .index(&repository())
            .expect("the generation in use still reads");
    }
}

/// A checkpoint is published only where it fits beside the generation in use, because that is what
/// stays if the sync goes no further.
///
/// The second generation's index is smaller than the first's, and its checkpoint, with three
/// delegated roles, is larger. It fits beside its own index but not beside the generation in use,
/// so the sync is refused before its checkpoint is kept: the first generation stays usable, the
/// accepted checkpoint is the one it was accepted with, and what is kept stays inside the budget,
/// after a restart as well.
#[tokio::test]
async fn kr_req_11_12_a_checkpoint_is_kept_only_where_it_fits_beside_the_generation_in_use() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let first = Generation::build(&home.path().join("first"), GenerationSpec::default()).await;
    let second = Generation::build(
        &home.path().join("second"),
        GenerationSpec {
            generation: 2,
            keys: Some(first.keys()),
            delegation_chain: 3,
            capabilities: vec![PluginCapability::MetadataMatch],
            ..GenerationSpec::default()
        },
    )
    .await;
    let (first_checkpoint, first_index, checkpoint, second_index) =
        measured(home.path(), &first, &second).await;
    let budget = (first_checkpoint + first_index).max(checkpoint + second_index);
    assert!(
        budget < checkpoint + first_index,
        "{first_checkpoint} {first_index} {checkpoint} {second_index}"
    );

    let at = home.path().join("case").join("generation");
    support::copy_tree(&first.directory(), &at);
    let root = home.path().join("catalogue");
    let mut catalogue = retaining_at(&root, &at, first.root_bytes(), budget);
    catalogue
        .sync(&repository())
        .await
        .expect("the first generation fits");
    let before = checkpoint_of(&catalogue);
    std::fs::remove_dir_all(&at).expect("removable");
    support::copy_tree(&second.directory(), &at);
    let refusal = catalogue
        .sync(&repository())
        .await
        .expect_err("the new checkpoint does not fit beside the generation in use");
    let CatalogueError::ResourceLimit(limit) = &refusal else {
        panic!("{refusal:?}");
    };
    assert_eq!(limit.resource, Resource::RetainedMetadataBytes);
    assert_eq!(limit.requested, checkpoint + first_index);
    for catalogue in [
        catalogue,
        Catalogue::open(&root, local()).expect("the catalogue reopens"),
    ] {
        assert_eq!(checkpoint_of(&catalogue), before);
        assert_eq!(
            catalogue
                .active(&repository())
                .expect("enrolled")
                .map(|active| active.generation),
            Some(1)
        );
        catalogue
            .index(&repository())
            .expect("the generation in use still reads");
        assert!(retained_bytes(&catalogue) <= budget);
    }
}

/// A checkpoint holds one generation's documents. Under consistent snapshots the client names each
/// delegated role's document by its version, and the documents of the generation before are not
/// carried into the next checkpoint, so its size stays where it was however many generations are
/// accepted.
#[tokio::test]
async fn kr_req_11_12_a_checkpoint_holds_one_generation_of_delegated_documents() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = Generation::build(
        home.path(),
        GenerationSpec {
            delegation_chain: 3,
            consistent_snapshot: true,
            ..GenerationSpec::default()
        },
    )
    .await;
    let mut catalogue = enrolled(
        home.path(),
        &generation,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .await;
    let mut sizes = Vec::new();
    for number in 1..=4u64 {
        if number > 1 {
            generation.rewrite_as(number).await;
        }
        catalogue
            .sync(&repository())
            .await
            .expect("a verified generation");
        let held = checkpoint_of(&catalogue);
        for level in 1..=3 {
            let role = format!(".level-{level}.json");
            let named: Vec<&String> = held.keys().filter(|name| name.ends_with(&role)).collect();
            assert_eq!(
                named,
                vec![&format!("{number}{role}")],
                "generation {number}"
            );
        }
        sizes.push(
            catalogue
                .store(&repository())
                .expect("enrolled")
                .checkpoint_bytes()
                .expect("readable"),
        );
    }
    assert!(sizes.windows(2).all(|pair| pair[0] == pair[1]), "{sizes:?}");
}

/// An installed package costs its extracted copy as well as its cached payloads, and a package is
/// staged only once there is room for the payloads it still has to fetch and the copy it stages.
/// Past that room it is refused before anything is fetched.
#[tokio::test]
async fn kr_req_11_12_a_package_is_staged_only_inside_room_for_its_payloads_and_its_copy() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = Generation::build(home.path(), GenerationSpec::default()).await;
    let package: u64 = payloads_of(&generation).values().sum();
    for (budget, fits) in [(2 * package, true), (2 * package - 1, false)] {
        let mut budgets = RepositoryBudgets::defaults();
        budgets.payload_cache_bytes = U64::new(budget);
        let mut catalogue =
            Catalogue::open(&home.path().join(format!("catalogue-{budget}")), local())
                .expect("an openable catalogue");
        catalogue
            .enrol(
                Enrolment::new(
                    repository(),
                    RepositoryKind::Official,
                    generation.metadata_url(),
                    generation.targets_url(),
                    generation.root_bytes(),
                    budgets,
                    CapabilityCeiling::default_ceiling(),
                )
                .expect("an enrollable repository"),
                true,
            )
            .expect("the owner adopted the root");
        let watched = Watched::default();
        catalogue.set_transport(Arc::new(watched.clone()));
        catalogue
            .sync(&repository())
            .await
            .expect("a verified generation");
        let outcome = catalogue
            .install(
                &repository(),
                environment(),
                &plugin(),
                &version(),
                generation.manifest_digest(),
                InstallationGrant::none(),
            )
            .await;
        let store = catalogue.store(&repository()).expect("enrolled");
        if fits {
            outcome.expect("the payloads and the extracted copy fill the budget exactly");
            assert!(complete(&store, generation.manifest_digest()));
            continue;
        }
        let refusal = outcome.expect_err("one byte short of the payloads and the copy");
        let CatalogueError::ResourceLimit(limit) = &refusal else {
            panic!("{refusal:?}");
        };
        assert_eq!(limit.resource, Resource::PayloadCacheBytes);
        assert_eq!(limit.stage, Stage::Declared);
        assert_eq!(limit.requested, 2 * package);
        let fetched = watched.fetched.lock().expect("the list").clone();
        assert!(
            !fetched.iter().any(|url| url.path().contains("/packages/")),
            "nothing of the package was fetched: {fetched:?}"
        );
        assert!(absent(&store, generation.manifest_digest()));
    }
}

/// The presentation's size in a published generation.
fn presentation_size(generation: &Generation) -> u64 {
    let index: kr_plugin_sdk::catalogue::CatalogueIndex = serde_json::from_slice(
        &std::fs::read(generation.targets_dir().join("index.json")).expect("an index"),
    )
    .expect("a readable index");
    index.entries[0]
        .payloads
        .iter()
        .find(|payload| payload.path.as_str() == kr_plugin_sdk::package::PRESENTATION_FILE)
        .expect("a presentation")
        .size_bytes
        .get()
}

/// KR-REQ-11.10, KR-REQ-11.12: a declaration that understates a payload's length is not served
/// from the cache on its word, and a payload whose bytes run past the length declared for it is
/// refused, with nothing of the package activated.
///
/// The first release's presentation is cached here. The next release names the same bytes, by
/// digest, at two paths, and its index and its targets metadata agree on a length shorter than the
/// bytes are. The cached object is not that length, so it is not what is staged; fetched again
/// under the declared length, the bytes run past it, and the install is refused there, before any
/// of them is staged.
#[tokio::test]
async fn kr_req_11_12_a_cached_payload_is_staged_only_at_the_length_declared_for_it() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let first = Generation::build(home.path(), GenerationSpec::default()).await;
    let length = presentation_size(&first);
    let second = Generation::build(
        &home.path().join("second"),
        GenerationSpec {
            generation: 2,
            package_version: "0.2.0".to_owned(),
            keys: Some(first.keys()),
            asset_copy: true,
            understated_presentation: Some(length - 10),
            ..GenerationSpec::default()
        },
    )
    .await;
    let mut catalogue = enrolled(
        home.path(),
        &first,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .await;
    catalogue
        .sync(&repository())
        .await
        .expect("the first generation");
    catalogue
        .install(
            &repository(),
            environment(),
            &plugin(),
            &version(),
            first.manifest_digest(),
            InstallationGrant::none(),
        )
        .await
        .expect("the first release");
    first.replace_with(&second);
    catalogue
        .sync(&repository())
        .await
        .expect("the second generation's two statements agree");
    let refusal = catalogue
        .install(
            &repository(),
            environment(),
            &plugin(),
            &PackageVersion::parse("0.2.0").expect("a valid version"),
            second.manifest_digest(),
            InstallationGrant::none(),
        )
        .await
        .expect_err("the bytes are longer than both statements say");
    assert!(
        matches!(&refusal, CatalogueError::Integrity { detail } if detail.contains("longer than")),
        "{refusal:?}"
    );
    let store = catalogue.store(&repository()).expect("enrolled");
    assert!(absent(&store, second.manifest_digest()));
    assert!(complete(&store, first.manifest_digest()));
}

/// Two paths that share one digest are staged twice and fetched once, and the room made before
/// staging counts exactly that: with that room the package installs, and one byte short of it the
/// install is refused before anything is fetched.
#[tokio::test]
async fn kr_req_11_12_two_paths_that_share_a_digest_are_staged_twice_and_fetched_once() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = Generation::build(
        home.path(),
        GenerationSpec {
            asset_copy: true,
            ..GenerationSpec::default()
        },
    )
    .await;
    let fetched: u64 = payloads_of(&generation).values().sum();
    let staged = fetched + presentation_size(&generation);
    for (budget, fits) in [(fetched + staged, true), (fetched + staged - 1, false)] {
        let mut budgets = RepositoryBudgets::defaults();
        budgets.payload_cache_bytes = U64::new(budget);
        let mut catalogue =
            Catalogue::open(&home.path().join(format!("catalogue-{budget}")), local())
                .expect("an openable catalogue");
        catalogue
            .enrol(
                Enrolment::new(
                    repository(),
                    RepositoryKind::Official,
                    generation.metadata_url(),
                    generation.targets_url(),
                    generation.root_bytes(),
                    budgets,
                    CapabilityCeiling::default_ceiling(),
                )
                .expect("an enrollable repository"),
                true,
            )
            .expect("the owner adopted the root");
        let watched = Watched::default();
        catalogue.set_transport(Arc::new(watched.clone()));
        catalogue
            .sync(&repository())
            .await
            .expect("a verified generation");
        let outcome = catalogue
            .install(
                &repository(),
                environment(),
                &plugin(),
                &version(),
                generation.manifest_digest(),
                InstallationGrant::none(),
            )
            .await;
        let store = catalogue.store(&repository()).expect("enrolled");
        if fits {
            outcome.expect("the payloads once and the copy with both paths fill the budget");
            assert!(complete(&store, generation.manifest_digest()));
            continue;
        }
        let refusal = outcome.expect_err("one byte short");
        let CatalogueError::ResourceLimit(limit) = &refusal else {
            panic!("{refusal:?}");
        };
        assert_eq!(limit.stage, Stage::Declared);
        assert_eq!(limit.requested, fetched + staged);
        assert!(
            !watched
                .fetched
                .lock()
                .expect("the list")
                .iter()
                .any(|url| url.path().contains("/packages/")),
            "nothing of the package was fetched"
        );
    }
}

/// Room is made with a package nothing holds any more before anything else, and never with one an
/// installation holds.
///
/// While the first release is installed, its extracted copy is protected and the next release does
/// not fit. Once it is uninstalled, its extracted copy is exactly the room the next release needs:
/// that copy goes, and the cached payloads stay.
#[tokio::test]
async fn kr_req_11_12_room_is_made_with_an_extracted_package_nothing_holds() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let first = Generation::build(home.path(), GenerationSpec::default()).await;
    let second = Generation::build(
        &home.path().join("second"),
        GenerationSpec {
            generation: 2,
            package_version: "0.2.0".to_owned(),
            keys: Some(first.keys()),
            ..GenerationSpec::default()
        },
    )
    .await;
    let first_payloads = payloads_of(&first);
    let package: u64 = first_payloads.values().sum();
    let next = payloads_of(&second);
    let needed: u64 = next.values().sum::<u64>()
        + next
            .iter()
            .filter(|(digest, _)| !first_payloads.contains_key(*digest))
            .map(|(_, size)| *size)
            .sum::<u64>();
    // The first release installed, cached and extracted, plus what the next one needs, less the
    // first release's extracted copy.
    let mut budgets = RepositoryBudgets::defaults();
    budgets.payload_cache_bytes = U64::new(package + needed);
    let mut catalogue = enrolled(
        home.path(),
        &first,
        budgets,
        CapabilityCeiling::default_ceiling(),
    )
    .await;
    catalogue
        .sync(&repository())
        .await
        .expect("the first generation");
    catalogue
        .install(
            &repository(),
            environment(),
            &plugin(),
            &version(),
            first.manifest_digest(),
            InstallationGrant::none(),
        )
        .await
        .expect("the first release");
    first.replace_with(&second);
    catalogue
        .sync(&repository())
        .await
        .expect("the second generation");
    let next_version = PackageVersion::parse("0.2.0").expect("a valid version");
    let refusal = catalogue
        .install(
            &repository(),
            environment(),
            &plugin(),
            &next_version,
            second.manifest_digest(),
            InstallationGrant::none(),
        )
        .await
        .expect_err("the first release's copy is protected while it is installed");
    assert!(
        matches!(&refusal, CatalogueError::ResourceLimit(limit)
            if limit.resource == Resource::PayloadCacheBytes),
        "{refusal:?}"
    );
    let store = catalogue.store(&repository()).expect("enrolled");
    assert!(complete(&store, first.manifest_digest()));

    catalogue
        .uninstall(environment(), &plugin())
        .expect("uninstalled");
    catalogue
        .install(
            &repository(),
            environment(),
            &plugin(),
            &next_version,
            second.manifest_digest(),
            InstallationGrant::none(),
        )
        .await
        .expect("the first release's copy is the room the next one needs");
    assert!(complete(&store, second.manifest_digest()));
    assert!(absent(&store, first.manifest_digest()));
    for (digest, size) in &first_payloads {
        assert!(
            store.holds_payload(*digest, *size).expect("readable"),
            "{digest}: the cached payloads stay"
        );
    }
}

#[tokio::test]
async fn kr_req_11_12_a_pinned_payload_is_never_evicted_to_finish_a_sync() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = Generation::build(home.path(), GenerationSpec::default()).await;
    let mut catalogue = enrolled(
        home.path(),
        &generation,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .await;
    catalogue
        .sync(&repository())
        .await
        .expect("a verified generation");
    catalogue
        .install(
            &repository(),
            environment(),
            &plugin(),
            &version(),
            generation.manifest_digest(),
            InstallationGrant::none(),
        )
        .await
        .expect("installable");
    catalogue
        .pin_package(environment(), &plugin(), Some(generation.manifest_digest()))
        .expect("pinnable");

    // The repository publishes a second release, and the cache budget is narrowed to exactly
    // what the pinned package already holds. Fetching the second release then needs room that
    // only evicting the pinned package would make.
    let second = Generation::build(
        &home.path().join("second"),
        GenerationSpec {
            generation: 2,
            package_version: "0.2.0".to_owned(),
            keys: Some(generation.keys()),
            ..GenerationSpec::default()
        },
    )
    .await;
    generation.replace_with(&second);
    catalogue
        .sync(&repository())
        .await
        .expect("the second generation verifies");
    let store = catalogue.store(&repository()).expect("enrolled");
    let held: u64 = store.cached_payloads().expect("readable").values().sum();
    let mut narrowed = catalogue
        .repository(&repository())
        .expect("readable")
        .expect("enrolled");
    narrowed.budgets.payload_cache_bytes = U64::new(held);
    catalogue
        .update_enrolment(narrowed, false)
        .expect("narrowing a budget enlarges nothing");

    let elsewhere = EnvironmentId::new(Uuid::from_bytes([1; 16]));
    let refusal = catalogue
        .install(
            &repository(),
            elsewhere,
            &plugin(),
            &PackageVersion::parse("0.2.0").expect("a version"),
            second.manifest_digest(),
            InstallationGrant::none(),
        )
        .await
        .expect_err("nothing may be evicted to make room");
    assert_eq!(refusal.code(), ErrorCode::QuotaExceeded, "{refusal}");
    assert!(refusal.to_string().contains("never evicted"), "{refusal}");

    // The pinned package is still here, whole.
    let manifest = generation.manifest_digest();
    let length = store
        .cached_payloads()
        .expect("readable")
        .get(&manifest)
        .copied()
        .expect("the pinned manifest is cached");
    assert!(store.holds_payload(manifest, length).expect("readable"));
    assert!(complete(&store, manifest));
}

// ---------------------------------------------------------------------------------------------
// KR-REQ-11.13 and KR-REQ-25.22: matching, activation, bindings and revocation
// ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn kr_req_11_13_only_an_enabled_installation_is_admitted() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = Generation::build(home.path(), GenerationSpec::default()).await;
    let mut catalogue = enrolled(
        home.path(),
        &generation,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .await;
    catalogue
        .sync(&repository())
        .await
        .expect("a verified generation");
    catalogue
        .install(
            &repository(),
            environment(),
            &plugin(),
            &version(),
            generation.manifest_digest(),
            InstallationGrant::none(),
        )
        .await
        .expect("installable");

    let index = catalogue.index(&repository()).expect("activated");
    let lookup = MatchIndex::build(&index);
    let observed = Observation {
        executable_path: "/usr/local/bin/example-agent".to_owned(),
        distribution: None,
    };
    assert_eq!(lookup.candidates(&observed).len(), 1);

    // Installed and not enabled: nothing new may bind it.
    let admissions = catalogue
        .admissions(environment(), &[], &this_host())
        .expect("readable");
    assert!(admissions.packages.is_empty(), "{admissions:?}");
    assert_eq!(admissions.not_admitted.len(), 1);
    assert_eq!(
        admissions.not_admitted[0].reason,
        NotAdmittedReason::Disabled
    );

    catalogue
        .set_enabled(environment(), &plugin(), true)
        .await
        .expect("enablable");
    let admissions = catalogue
        .admissions(environment(), &[], &this_host())
        .expect("readable");
    assert_eq!(admissions.packages.len(), 1, "{admissions:?}");
    let admitted = &admissions.packages[0];
    assert_eq!(admitted.package_digest, generation.manifest_digest());
    // KR-REQ-06.06: the generation of the repository the release came through is the one its
    // enrolment is on.
    assert_eq!(
        admitted.repository_generation,
        index.generation.get(),
        "the admission carries the repository's generation"
    );
    assert_eq!(
        admitted.package_dir,
        catalogue
            .store(&repository())
            .expect("enrolled")
            .package_dir(generation.manifest_digest())
    );
    assert!(admissions.not_admitted.is_empty());

    // A package nothing recognises is not a candidate at all.
    assert!(
        lookup
            .candidates(&Observation {
                executable_path: "/usr/local/bin/unrelated".to_owned(),
                distribution: None,
            })
            .is_empty()
    );
}

/// Marks the example package's entry revoked, as a later generation publishes it.
fn revoke(entry: &mut kr_plugin_sdk::catalogue::IndexEntry) {
    entry.revocation = Nullable(Some(RevocationRecord {
        reason: RevocationReason::Vulnerable,
        revoked_at: TimestampMs::new(1_760_000_100_000),
        statement: Summary::new("Replaced by 0.1.1").expect("a valid statement"),
    }));
}

/// A later generation of `first`'s repository, signed with its keys, carrying the same package.
async fn same_package_again(
    home: &std::path::Path,
    first: &Generation,
    generation: u64,
    edit_entry: Option<fn(&mut kr_plugin_sdk::catalogue::IndexEntry)>,
) -> Generation {
    Generation::build(
        &home.join(format!("generation-{generation}")),
        GenerationSpec {
            generation,
            keys: Some(first.keys()),
            edit_entry,
            ..GenerationSpec::default()
        },
    )
    .await
}

/// A generation that revokes the installed release's exact hash stops it being admitted, and the
/// release's state carries the revocation for a binding that already holds it, under the
/// administrator's policy. The entry is the current generation's, never one a caller supplies.
#[tokio::test]
async fn kr_req_25_22_a_revoked_release_is_not_admitted_and_its_state_carries_the_revocation() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = Generation::build(home.path(), GenerationSpec::default()).await;
    let mut catalogue = enrolled(
        home.path(),
        &generation,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .await;
    catalogue
        .sync(&repository())
        .await
        .expect("a verified generation");
    catalogue
        .install(
            &repository(),
            environment(),
            &plugin(),
            &version(),
            generation.manifest_digest(),
            InstallationGrant::none(),
        )
        .await
        .expect("installable");
    catalogue
        .set_enabled(environment(), &plugin(), true)
        .await
        .expect("enablable");
    let before = catalogue
        .admissions(environment(), &[], &this_host())
        .expect("readable");
    assert_eq!(before.packages.len(), 1);

    let revoking = same_package_again(home.path(), &generation, 2, Some(revoke)).await;
    assert_eq!(revoking.manifest_digest(), generation.manifest_digest());
    generation.replace_with(&revoking);
    catalogue
        .sync(&repository())
        .await
        .expect("the revoking generation");

    let admissions = catalogue
        .admissions(environment(), &[], &this_host())
        .expect("readable");
    assert!(admissions.packages.is_empty(), "{admissions:?}");
    assert!(
        matches!(&admissions.not_admitted[0].reason,
            NotAdmittedReason::Revoked(record)
                if record.statement.as_str() == "Replaced by 0.1.1"),
        "{admissions:?}"
    );
    assert!(admissions.revision > before.revision);
    let state = admissions
        .releases
        .iter()
        .find(|state| state.package_digest == generation.manifest_digest())
        .expect("the installed release's state");
    assert_eq!(
        state
            .revocation
            .as_ref()
            .map(|record| record.statement.as_str()),
        Some("Replaced by 0.1.1")
    );
    assert!(
        !state.ends_at_next_boundary,
        "a revocation is the policy's to act on"
    );
    assert_eq!(admissions.policy, DisablePolicy::WarnOnly);

    catalogue
        .set_disable_policy(DisablePolicy::DisableAtOnce)
        .expect("recorded");
    let admissions = catalogue
        .admissions(environment(), &[], &this_host())
        .expect("readable");
    assert_eq!(admissions.policy, DisablePolicy::DisableAtOnce);

    // A revoked release also stops matching, so nothing new is offered it.
    let index = catalogue.index(&repository()).expect("activated");
    assert!(
        MatchIndex::build(&index)
            .candidates(&Observation {
                executable_path: "/usr/local/bin/example-agent".to_owned(),
                distribution: None,
            })
            .is_empty()
    );
}

/// A worker's live release, as it reports one: the example package at `digest`, from `origin`.
fn live(digest: PayloadDigest, version: &str, origin: ReleaseOrigin) -> LiveRelease {
    LiveRelease {
        plugin_id: plugin(),
        publisher_id: kr_plugin_sdk::ids::PublisherId::new("kalareach").expect("a publisher"),
        version: PackageVersion::parse(version).expect("a valid version"),
        package_digest: digest,
        origin,
    }
}

/// Where the example package's installation came from.
fn origin_of(catalogue: &Catalogue) -> ReleaseOrigin {
    ReleaseOrigin::of(
        &catalogue
            .installation(environment(), &plugin())
            .expect("readable")
            .expect("installed"),
    )
}

/// The second release of the example package, in its own directory, signed with `first`'s keys.
async fn second_release(home: &std::path::Path, first: &Generation) -> Generation {
    Generation::build(
        &home.join("second"),
        GenerationSpec {
            generation: 2,
            package_version: "0.2.0".to_owned(),
            keys: Some(first.keys()),
            ..GenerationSpec::default()
        },
    )
    .await
}

#[tokio::test]
async fn kr_req_11_13_an_upgrade_admits_the_new_hash_and_keeps_the_old_releases_state() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let first = Generation::build(home.path(), GenerationSpec::default()).await;
    let broker = Arc::new(Reporting::new());
    let mut catalogue = enrolled_with(
        home.path(),
        &first,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
        Arc::clone(&broker) as Arc<dyn BrokerBridge>,
    )
    .await;
    catalogue
        .sync(&repository())
        .await
        .expect("a verified generation");
    catalogue
        .install(
            &repository(),
            environment(),
            &plugin(),
            &version(),
            first.manifest_digest(),
            InstallationGrant::none(),
        )
        .await
        .expect("installable");
    catalogue
        .set_enabled(environment(), &plugin(), true)
        .await
        .expect("enablable");
    let origin = origin_of(&catalogue);
    let old = live(first.manifest_digest(), "0.1.0", origin.clone());
    let cap = catalogue
        .effective_capabilities(environment(), &plugin())
        .expect("readable");
    // A worker bound the first release and says so.
    broker.report(vec![old.clone()], Vec::new());

    let second = second_release(home.path(), &first).await;
    first.replace_with(&second);
    catalogue
        .sync(&repository())
        .await
        .expect("the second generation");
    catalogue
        .install(
            &repository(),
            environment(),
            &plugin(),
            &PackageVersion::parse("0.2.0").expect("a valid version"),
            second.manifest_digest(),
            InstallationGrant::none(),
        )
        .await
        .expect("installable");

    let admissions = catalogue
        .admissions(environment(), std::slice::from_ref(&old), &this_host())
        .expect("readable");
    assert_eq!(admissions.packages.len(), 1);
    assert_eq!(
        admissions.packages[0].package_digest,
        second.manifest_digest(),
        "new bindings bind the new hash"
    );
    let state = admissions
        .releases
        .iter()
        .find(|state| state.package_digest == first.manifest_digest())
        .expect("the live release keeps a state of its own");
    assert_eq!(state.origin, origin);
    assert!(!state.ends_at_next_boundary, "an upgrade ends nothing");
    assert!(state.revocation.is_none());
    assert_eq!(
        state.grant_cap, cap,
        "what it held when the upgrade left it"
    );
}

/// The example package's generation, listing only `platforms` in its own manifest.
fn only_on(platforms: Vec<PlatformSupport>) -> GenerationSpec {
    GenerationSpec {
        platforms: Some(platforms),
        ..GenerationSpec::default()
    }
}

/// Syncs the enrolled repository and installs and enables the example package from it.
async fn installed_and_enabled(catalogue: &mut Catalogue, digest: PayloadDigest) {
    catalogue
        .sync(&repository())
        .await
        .expect("a verified generation");
    catalogue
        .install(
            &repository(),
            environment(),
            &plugin(),
            &version(),
            digest,
            InstallationGrant::none(),
        )
        .await
        .expect("installable");
    catalogue
        .set_enabled(environment(), &plugin(), true)
        .await
        .expect("enablable");
}

/// A package whose own manifest does not list this host's operating system is not admitted, and
/// separately one that lists the operating system and not this host's architecture there; each
/// refusal says which of the two it was. KR-REQ-18.06: the platforms a package lists are what a host
/// admits it from.
#[tokio::test]
async fn an_unsupported_operating_system_and_separately_an_unsupported_architecture_are_not_admitted()
 {
    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = Generation::build(
        home.path(),
        only_on(vec![PlatformSupport {
            os: OperatingSystem::Linux,
            architectures: vec![Architecture::X86_64],
        }]),
    )
    .await;
    let mut catalogue = enrolled(
        home.path(),
        &generation,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .await;
    installed_and_enabled(&mut catalogue, generation.manifest_digest()).await;

    let supported = HostPlatform {
        os: Some(OperatingSystem::Linux),
        architecture: Some(Architecture::X86_64),
    };
    let admissions = catalogue
        .admissions(environment(), &[], &supported)
        .expect("readable");
    assert_eq!(admissions.packages.len(), 1, "{admissions:?}");

    for (host, what, words) in [
        (
            HostPlatform {
                os: Some(OperatingSystem::MacOs),
                architecture: Some(Architecture::X86_64),
            },
            kr_plugin_catalogue::Unsupported::OperatingSystem,
            "operating system",
        ),
        (
            HostPlatform {
                os: Some(OperatingSystem::Linux),
                architecture: Some(Architecture::Aarch64),
            },
            kr_plugin_catalogue::Unsupported::Architecture,
            "architecture",
        ),
    ] {
        let admissions = catalogue
            .admissions(environment(), &[], &host)
            .expect("readable");
        assert!(admissions.packages.is_empty(), "{host:?}: {admissions:?}");
        let refused = &admissions.not_admitted[0];
        assert!(
            matches!(&refused.reason,
                NotAdmittedReason::Unsupported { what: found, .. } if *found == what),
            "{host:?}: {refused:?}"
        );
        assert!(refused.detail().contains(words), "{}", refused.detail());
        // It says what the release does support, from the platforms the manifest lists.
        assert!(
            refused.detail().ends_with("it supports linux (x86_64)"),
            "{}",
            refused.detail()
        );
    }
}

/// A package that does not support this host says, beside what the host is, every platform its own
/// manifest lists, each operating system with its architectures: the sentence is read from the same
/// list the admission decided on, so a release that lists others says those.
#[tokio::test]
async fn an_unsupported_host_is_told_every_platform_the_release_lists() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = Generation::build(
        home.path(),
        only_on(vec![
            PlatformSupport {
                os: OperatingSystem::Linux,
                architectures: vec![Architecture::X86_64, Architecture::Aarch64],
            },
            PlatformSupport {
                os: OperatingSystem::MacOs,
                architectures: vec![Architecture::Aarch64],
            },
            // Listed again, and with nothing: each is said once, however the manifest repeats it.
            PlatformSupport {
                os: OperatingSystem::Linux,
                architectures: vec![Architecture::Aarch64, Architecture::X86_64],
            },
            PlatformSupport {
                os: OperatingSystem::MacOs,
                architectures: Vec::new(),
            },
        ]),
    )
    .await;
    let mut catalogue = enrolled(
        home.path(),
        &generation,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .await;
    installed_and_enabled(&mut catalogue, generation.manifest_digest()).await;
    let windows = HostPlatform {
        os: Some(OperatingSystem::Windows),
        architecture: Some(Architecture::X86_64),
    };
    let admissions = catalogue
        .admissions(environment(), &[], &windows)
        .expect("readable");
    let detail = admissions.not_admitted[0].detail();
    assert!(
        detail.contains("does not support this host's operating system (windows x86_64)")
            && detail.ends_with("it supports linux (x86_64, aarch64); mac_os (aarch64)"),
        "{detail}"
    );
}

/// A release that lists an operating system with no architecture at all says so, and the sentence
/// agrees with the decision: the host runs that operating system and is refused for its
/// architecture.
#[tokio::test]
async fn an_operating_system_listed_with_no_architecture_is_said_to_have_none() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = Generation::build(
        home.path(),
        only_on(vec![
            PlatformSupport {
                os: OperatingSystem::Linux,
                architectures: vec![Architecture::X86_64],
            },
            PlatformSupport {
                os: OperatingSystem::MacOs,
                architectures: Vec::new(),
            },
        ]),
    )
    .await;
    let mut catalogue = enrolled(
        home.path(),
        &generation,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .await;
    installed_and_enabled(&mut catalogue, generation.manifest_digest()).await;
    let mac = HostPlatform {
        os: Some(OperatingSystem::MacOs),
        architecture: Some(Architecture::Aarch64),
    };
    let admissions = catalogue
        .admissions(environment(), &[], &mac)
        .expect("readable");
    let refused = &admissions.not_admitted[0];
    assert!(
        matches!(&refused.reason,
            NotAdmittedReason::Unsupported { what, .. }
                if *what == kr_plugin_catalogue::Unsupported::Architecture),
        "{refused:?}"
    );
    assert!(
        refused
            .detail()
            .ends_with("it supports linux (x86_64); mac_os (no architecture)"),
        "{}",
        refused.detail()
    );
}

/// Every committed change that can alter what is admitted raises the admission revision in its own
/// commit, and nothing else does: enrolling and changing an enrolment's settings leave it, and so
/// does a change that is refused.
#[tokio::test]
async fn every_change_that_can_alter_admissions_raises_the_revision_and_no_other_does() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = Generation::build(home.path(), GenerationSpec::default()).await;
    let mut catalogue = enrolled(
        home.path(),
        &generation,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .await;
    let mut seen = catalogue.admission_revision().expect("readable");
    let mut step = |catalogue: &Catalogue, what: &str, raises: bool| {
        let now = catalogue.admission_revision().expect("readable");
        if raises {
            assert!(now > seen, "{what} raised nothing: {now}");
        } else {
            assert_eq!(now, seen, "{what} raised the revision");
        }
        seen = now;
    };
    step(&catalogue, "enrolling", false);
    catalogue.sync(&repository()).await.expect("a generation");
    step(&catalogue, "a sync", true);
    let digest = generation.manifest_digest();
    catalogue
        .install(
            &repository(),
            environment(),
            &plugin(),
            &version(),
            digest,
            InstallationGrant::none(),
        )
        .await
        .expect("installable");
    step(&catalogue, "an installation", true);
    catalogue
        .set_enabled(environment(), &plugin(), true)
        .await
        .expect("enablable");
    step(&catalogue, "an enable", true);
    catalogue
        .set_grant(environment(), &plugin(), InstallationGrant::none())
        .expect("a grant");
    step(&catalogue, "a grant", true);
    catalogue
        .pin_package(environment(), &plugin(), Some(digest))
        .expect("pinnable");
    step(&catalogue, "a package pin", true);
    catalogue
        .set_disable_policy(DisablePolicy::DisableAtNextAdmission)
        .expect("recorded");
    step(&catalogue, "the disable policy", true);
    catalogue
        .pin(&repository(), Some(RepositoryGeneration::new(1)))
        .expect("pinnable");
    step(&catalogue, "a repository pin", true);
    let mut enrolment = catalogue
        .repository(&repository())
        .expect("readable")
        .expect("enrolled");
    enrolment.budgets.retained_generations = U64::new(3);
    catalogue
        .update_enrolment(enrolment, true)
        .expect("updatable");
    step(&catalogue, "an enrolment's settings", false);
    catalogue
        .pin_package(
            environment(),
            &plugin(),
            Some(PayloadDigest::of(b"another release")),
        )
        .expect_err("a pin for another hash");
    step(&catalogue, "a refused change", false);
    catalogue
        .uninstall(environment(), &plugin())
        .expect("removable");
    step(&catalogue, "a removal", true);
    catalogue
        .remove_repository(&repository())
        .expect("removable");
    step(&catalogue, "a repository's removal", true);
}

/// A removal answers with the count the workers reported only when it commits right after the
/// revision their reports were at: another change in between makes the count unknown.
#[tokio::test]
async fn a_removal_counts_what_the_workers_reported_only_at_the_revision_it_follows() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = Generation::build(home.path(), GenerationSpec::default()).await;
    let mut catalogue = enrolled(
        home.path(),
        &generation,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .await;
    installed_and_enabled(&mut catalogue, generation.manifest_digest()).await;
    let counted_at = catalogue.admission_revision().expect("readable");
    let affected = catalogue
        .uninstall_with(
            environment(),
            &plugin(),
            Some((counted_at, 3)),
            &mut Change::new(&Owner::acting()),
        )
        .expect("removable");
    assert_eq!(affected, Some(3));

    installed_and_enabled(&mut catalogue, generation.manifest_digest()).await;
    let counted_at = catalogue.admission_revision().expect("readable");
    catalogue
        .set_disable_policy(DisablePolicy::WarnOnly)
        .expect("another change in between");
    let affected = catalogue
        .uninstall_with(
            environment(),
            &plugin(),
            Some((counted_at, 3)),
            &mut Change::new(&Owner::acting()),
        )
        .expect("removable");
    assert_eq!(affected, None, "the revision moved after the count");
}

/// Adds a build of the example agent for this host and one for another platform the example
/// package lists.
fn builds_here_and_elsewhere(entry: &mut kr_plugin_sdk::catalogue::IndexEntry) {
    let here = this_host();
    let (os, architecture) = (
        here.os.expect("a named platform"),
        here.architecture.expect("a named platform"),
    );
    let elsewhere = if os == OperatingSystem::Windows {
        (OperatingSystem::Linux, Architecture::X86_64)
    } else {
        (OperatingSystem::Windows, Architecture::X86_64)
    };
    let build = |version: &str, (os, architecture): (OperatingSystem, Architecture)| {
        kr_plugin_sdk::catalogue::QualifiedBuild {
            application: Label::new("example-agent").expect("a label"),
            distribution: Label::new("npm @kalareach/example-agent").expect("a label"),
            version: PackageVersion::parse(version).expect("a version"),
            os,
            architecture,
            executable_digest: PayloadDigest::of(version.as_bytes()),
        }
    };
    entry.builds = vec![
        build("1.4.0", (os, architecture)),
        build("1.4.1", elsewhere),
    ];
}

/// An admitted package carries the builds its current generation's entry names for this host's
/// platform, and no other's; the installed release reads them too. KR-REQ-18.06: the qualified
/// builds a signed entry names are what a host admits an adapter's versions from.
#[tokio::test]
async fn an_admitted_package_carries_the_builds_named_for_this_hosts_platform() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = Generation::build(
        home.path(),
        GenerationSpec {
            edit_entry: Some(builds_here_and_elsewhere),
            ..GenerationSpec::default()
        },
    )
    .await;
    let mut catalogue = enrolled(
        home.path(),
        &generation,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .await;
    installed_and_enabled(&mut catalogue, generation.manifest_digest()).await;
    let admissions = catalogue
        .admissions(environment(), &[], &this_host())
        .expect("readable");
    let builds = &admissions.packages[0].builds;
    assert_eq!(builds.len(), 1, "{builds:?}");
    assert_eq!(builds[0].version.to_string(), "1.4.0");
    let installation = catalogue
        .installation(environment(), &plugin())
        .expect("readable")
        .expect("installed");
    let host = this_host();
    let entry = catalogue
        .release_entry(&installation)
        .expect("readable")
        .expect("the release's entry");
    assert_eq!(
        entry
            .builds_for(
                host.os.expect("an os"),
                host.architecture.expect("an architecture")
            )
            .cloned()
            .collect::<Vec<_>>(),
        *builds
    );
}

/// Names a build on a platform the example package does not list.
fn build_on_an_unlisted_platform(entry: &mut kr_plugin_sdk::catalogue::IndexEntry) {
    entry
        .platforms
        .retain(|platform| platform.os != OperatingSystem::MacOs);
    entry.builds = vec![kr_plugin_sdk::catalogue::QualifiedBuild {
        application: Label::new("example-agent").expect("a label"),
        distribution: Label::new("npm @kalareach/example-agent").expect("a label"),
        version: PackageVersion::parse("1.4.0").expect("a version"),
        os: OperatingSystem::MacOs,
        architecture: Architecture::Aarch64,
        executable_digest: PayloadDigest::of(b"an executable"),
    }];
}

/// Names one build more than an entry may.
fn too_many_builds(entry: &mut kr_plugin_sdk::catalogue::IndexEntry) {
    entry.builds = (0..=kr_plugin_sdk::catalogue::MAX_QUALIFIED_BUILDS)
        .map(|n| kr_plugin_sdk::catalogue::QualifiedBuild {
            application: Label::new("example-agent").expect("a label"),
            distribution: Label::new("npm @kalareach/example-agent").expect("a label"),
            version: PackageVersion::parse("1.4.0").expect("a version"),
            os: OperatingSystem::Linux,
            architecture: Architecture::X86_64,
            executable_digest: PayloadDigest::of(&n.to_le_bytes()),
        })
        .collect();
}

/// An index whose entry names a build on a platform the release does not list, or more builds than
/// an entry may, is refused when it is verified, and the generation in use stays.
/// KR-REQ-18.06 and KR-REQ-11.18: a signed entry may name a build only on a platform its release
/// lists and one version for each executable, so the compatibility data a host admits from is
/// consistent before it is used.
#[tokio::test]
async fn an_index_that_breaks_the_builds_rules_is_refused_and_the_generation_in_use_stays() {
    for (why, edit) in [
        (
            "does not list",
            build_on_an_unlisted_platform as fn(&mut kr_plugin_sdk::catalogue::IndexEntry),
        ),
        ("at most", too_many_builds),
    ] {
        let home = tempfile::tempdir().expect("a temporary directory");
        let generation = Generation::build(home.path(), GenerationSpec::default()).await;
        let mut catalogue = enrolled(
            home.path(),
            &generation,
            RepositoryBudgets::defaults(),
            CapabilityCeiling::default_ceiling(),
        )
        .await;
        catalogue.sync(&repository()).await.expect("generation 1");
        let breaking = same_package_again(home.path(), &generation, 2, Some(edit)).await;
        generation.replace_with(&breaking);
        let refusal = catalogue
            .sync(&repository())
            .await
            .expect_err("an index that breaks the rules");
        assert!(
            matches!(&refusal, CatalogueError::Untrusted { detail } if detail.contains(why)),
            "{why}: {refusal:?}"
        );
        assert_eq!(
            catalogue
                .active(&repository())
                .expect("readable")
                .expect("a generation")
                .generation,
            1,
            "{why}"
        );
    }
}

/// The capabilities the example package asks for in the cap tests, and the grant that gives it
/// the two its repository's ceiling does not.
const ASKED: [PluginCapability; 5] = [
    PluginCapability::MetadataMatch,
    PluginCapability::DeclarativePresentation,
    PluginCapability::BrokerSemanticEvents,
    PluginCapability::TerminalStream,
    PluginCapability::UpstreamAction,
];

fn grant_of(capabilities: &[PluginCapability]) -> InstallationGrant {
    let mut grant = InstallationGrant::none();
    for capability in capabilities {
        grant.add(*capability);
    }
    grant
}

/// Installs one release of the example package with `grant`, as the owner confirming it.
async fn install_granted(
    catalogue: &mut Catalogue,
    repository_id: &RepositoryId,
    version: &str,
    digest: PayloadDigest,
    grant: InstallationGrant,
) {
    catalogue
        .install_with(
            repository_id,
            environment(),
            &plugin(),
            &PackageVersion::parse(version).expect("a valid version"),
            digest,
            grant,
            None,
            &mut Change::new(&Owner::confirming()),
        )
        .await
        .expect("installable");
}

/// A grant withdrawn while a binding holds a release the installation has left narrows that
/// release's cap for good: the owner restoring the grant for the installed release gives it back
/// to the installed release only, and the narrowed cap is what the catalogue answers after it is
/// opened again, whether the worker reported the old release before or only after.
#[tokio::test]
async fn a_withdrawal_reaches_a_left_release_and_a_later_widening_never_does() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let spec = |generation: u64, version: &str, keys: Option<KeySet>| GenerationSpec {
        generation,
        package_version: version.to_owned(),
        capabilities: ASKED.to_vec(),
        keys,
        ..GenerationSpec::default()
    };
    let first = Generation::build(home.path(), spec(1, "0.1.0", None)).await;
    let broker = Arc::new(Reporting::new());
    let root = home.path().join("catalogue");
    let mut catalogue = enrolled_with(
        home.path(),
        &first,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
        Arc::clone(&broker) as Arc<dyn BrokerBridge>,
    )
    .await;
    catalogue.sync(&repository()).await.expect("generation 1");
    let both = [
        PluginCapability::TerminalStream,
        PluginCapability::UpstreamAction,
    ];
    install_granted(
        &mut catalogue,
        &repository(),
        "0.1.0",
        first.manifest_digest(),
        grant_of(&both),
    )
    .await;
    catalogue
        .set_enabled(environment(), &plugin(), true)
        .await
        .expect("enablable");
    let old = live(first.manifest_digest(), "0.1.0", origin_of(&catalogue));
    broker.report(vec![old.clone()], Vec::new());

    let second = Generation::build(
        &home.path().join("second"),
        spec(2, "0.2.0", Some(first.keys())),
    )
    .await;
    first.replace_with(&second);
    catalogue.sync(&repository()).await.expect("generation 2");
    install_granted(
        &mut catalogue,
        &repository(),
        "0.2.0",
        second.manifest_digest(),
        grant_of(&both),
    )
    .await;
    // Revision R withdraws terminal.stream; R+1 gives it back to the installed release.
    catalogue
        .set_grant(
            environment(),
            &plugin(),
            grant_of(&[PluginCapability::UpstreamAction]),
        )
        .expect("a narrower grant");
    catalogue
        .set_grant(environment(), &plugin(), grant_of(&both))
        .expect("the owner widens it again");

    let check = |catalogue: &Catalogue, when: &str| {
        let admissions = catalogue
            .admissions(environment(), std::slice::from_ref(&old), &this_host())
            .expect("readable");
        let installed = &admissions.packages[0];
        assert_eq!(installed.package_digest, second.manifest_digest());
        assert!(
            installed.grants.contains(&PluginCapability::TerminalStream),
            "{when}: the installed release has it again"
        );
        let left = admissions
            .releases
            .iter()
            .find(|state| state.package_digest == first.manifest_digest())
            .expect("the left release's state");
        assert!(
            !left.grant_cap.contains(&PluginCapability::TerminalStream),
            "{when}: the left release never regains it: {:?}",
            left.grant_cap
        );
        assert!(
            left.grant_cap.contains(&PluginCapability::UpstreamAction),
            "{when}: what was not withdrawn stays"
        );
    };
    check(&catalogue, "before a restart");
    drop(catalogue);

    // A restarted controller hears of the old release only when a worker reports it again.
    let reopened =
        Catalogue::with_broker(&root, Arc::clone(&broker) as Arc<dyn BrokerBridge>, local())
            .expect("reopened");
    check(&reopened, "after a restart");
}

/// Damages every index document that `id`'s store holds, so that no index of that repository can
/// be read; returns how many it damaged.
fn spoil_the_index_of(catalogue: &Catalogue, id: &RepositoryId) -> usize {
    let store = catalogue.store(id).expect("enrolled");
    let directory = store
        .index_path(PayloadDigest::of(b"any document"))
        .parent()
        .expect("the index directory")
        .to_path_buf();
    let mut changed = 0;
    for document in std::fs::read_dir(&directory).expect("the index directory is there") {
        let path = document.expect("an entry").path();
        // A document may be kept read-only: it is replaced, not written through.
        std::fs::remove_file(&path).expect("removable");
        std::fs::write(&path, b"not an index").expect("writable");
        changed += 1;
    }
    changed
}

/// Enrols a second repository, `vendor`, under `first`'s keys (one root's lineage may hold one
/// publisher's packages in two repositories), from a generation built in its own folder under
/// `home` from `spec`, and synchronises it.
async fn second_repository(
    catalogue: &mut Catalogue,
    home: &std::path::Path,
    first: &Generation,
    spec: GenerationSpec,
) -> (RepositoryId, Generation) {
    let generation = Generation::build(
        &home.join("vendor"),
        GenerationSpec {
            keys: Some(first.keys()),
            ..spec
        },
    )
    .await;
    let id = RepositoryId::new("vendor").expect("a repository identifier");
    catalogue
        .enrol(
            Enrolment::new(
                id.clone(),
                RepositoryKind::Vendor,
                generation.metadata_url(),
                generation.targets_url(),
                generation.root_bytes(),
                RepositoryBudgets::defaults(),
                CapabilityCeiling::default_ceiling(),
            )
            .expect("an enrollable repository"),
            true,
        )
        .expect("adopted");
    catalogue.sync(&id).await.expect("the vendor's generation");
    (id, generation)
}

/// A withdrawal waits for the index of the catalogue that a release the installation left came
/// through only where it narrows the cap that release kept. The package's first release asks for
/// upstream.action beyond its repository's ceiling and was granted it alone, then left for another
/// repository, where a later release asks for terminal.stream as well and the owner granted both;
/// the first repository's index cannot be read. The control: withdrawing upstream.action narrows
/// the left release's cap, so it is refused over that index and nothing changes. Withdrawing
/// terminal.stream, which the left release never held, reaches none of its bindings: it commits.
#[tokio::test]
async fn a_withdrawal_is_not_held_for_a_left_release_whose_cap_it_does_not_narrow() {
    let home = tempfile::tempdir().expect("a temporary directory");
    // The first release asks only for what its install grants: the capabilities its repository's
    // ceiling permits and upstream.action, which the install grants. An install refuses a release
    // that asks for a capability with no permission.
    let first = Generation::build(
        home.path(),
        GenerationSpec {
            generation: 1,
            capabilities: vec![
                PluginCapability::MetadataMatch,
                PluginCapability::DeclarativePresentation,
                PluginCapability::BrokerSemanticEvents,
                PluginCapability::UpstreamAction,
            ],
            ..GenerationSpec::default()
        },
    )
    .await;
    let broker = Arc::new(Reporting::new());
    let mut catalogue = enrolled_with(
        home.path(),
        &first,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
        Arc::clone(&broker) as Arc<dyn BrokerBridge>,
    )
    .await;
    catalogue.sync(&repository()).await.expect("generation 1");
    install_granted(
        &mut catalogue,
        &repository(),
        "0.1.0",
        first.manifest_digest(),
        grant_of(&[PluginCapability::UpstreamAction]),
    )
    .await;
    catalogue
        .set_enabled(environment(), &plugin(), true)
        .await
        .expect("enablable");
    let old = live(first.manifest_digest(), "0.1.0", origin_of(&catalogue));
    broker.report(vec![old.clone()], Vec::new());

    // The package moves to the second repository, whose release asks for every capability of
    // `ASKED`: the owner grants both capabilities that its ceiling does not permit.
    let (vendor, second) = second_repository(
        &mut catalogue,
        home.path(),
        &first,
        GenerationSpec {
            package_version: "0.2.0".to_owned(),
            capabilities: ASKED.to_vec(),
            ..GenerationSpec::default()
        },
    )
    .await;
    install_granted(
        &mut catalogue,
        &vendor,
        "0.2.0",
        second.manifest_digest(),
        grant_of(&[
            PluginCapability::TerminalStream,
            PluginCapability::UpstreamAction,
        ]),
    )
    .await;
    let admissions = catalogue
        .admissions(environment(), std::slice::from_ref(&old), &this_host())
        .expect("readable");
    let left = admissions
        .releases
        .iter()
        .find(|state| state.package_digest == first.manifest_digest())
        .expect("the left release's state");
    assert!(
        left.grant_cap.contains(&PluginCapability::UpstreamAction)
            && !left.grant_cap.contains(&PluginCapability::TerminalStream),
        "the scene: the left release holds upstream.action and not terminal.stream: {:?}",
        left.grant_cap
    );

    assert!(
        spoil_the_index_of(&catalogue, &repository()) > 0,
        "the first repository's store holds an index document"
    );
    let refused = catalogue.set_grant(
        environment(),
        &plugin(),
        grant_of(&[PluginCapability::TerminalStream]),
    );
    let Err(CatalogueError::StorageUnavailable { detail }) = refused else {
        panic!(
            "the control: a withdrawal of what the left release keeps waits for its index: {refused:?}"
        );
    };
    assert!(
        detail.contains("an earlier release"),
        "the control: the words name the left release: {detail}"
    );

    let changed = catalogue.set_grant(
        environment(),
        &plugin(),
        grant_of(&[PluginCapability::UpstreamAction]),
    );
    assert!(
        changed.is_ok(),
        "a withdrawal of what the left release never held is not held for its index: {changed:?}"
    );
    let changed = changed.expect("the withdrawal committed");
    assert_eq!(changed.package_digest, second.manifest_digest());
    assert!(
        !changed
            .grant
            .capabilities()
            .contains(&PluginCapability::TerminalStream),
        "the withdrawal was made: {changed:?}"
    );
}

/// A withdrawal waits for the index of a release that another package left in a catalogue only
/// as far as it reaches that package: the example connector was installed from a second
/// repository with every capability it asks for and removed while a worker holds its release, and
/// that repository's index cannot be read. A withdrawal of upstream.action from the example
/// package, whose catalogue reads, changes nothing of the connector's binding: it commits.
#[tokio::test]
async fn a_withdrawal_is_not_held_for_the_index_of_another_packages_left_release() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let first = Generation::build(
        home.path(),
        GenerationSpec {
            generation: 1,
            capabilities: ASKED.to_vec(),
            ..GenerationSpec::default()
        },
    )
    .await;
    let broker = Arc::new(Reporting::new());
    let mut catalogue = enrolled_with(
        home.path(),
        &first,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
        Arc::clone(&broker) as Arc<dyn BrokerBridge>,
    )
    .await;
    catalogue.sync(&repository()).await.expect("generation 1");
    let both = [
        PluginCapability::TerminalStream,
        PluginCapability::UpstreamAction,
    ];
    install_granted(
        &mut catalogue,
        &repository(),
        "0.1.0",
        first.manifest_digest(),
        grant_of(&both),
    )
    .await;
    catalogue
        .set_enabled(environment(), &plugin(), true)
        .await
        .expect("enablable");

    // The other package: published by the second repository, installed with every capability it
    // asks for, and removed while a worker holds its release.
    let version = PackageVersion::parse("0.1.0").expect("a valid version");
    let (vendor, second) = second_repository(
        &mut catalogue,
        home.path(),
        &first,
        GenerationSpec {
            package: Some(connector_release(
                home.path(),
                "0.1.0",
                ">=0.1.1, <0.2.0",
                false,
            )),
            ..GenerationSpec::default()
        },
    )
    .await;
    let grant = {
        let index = catalogue.index(&vendor).expect("an activated generation");
        let entry = index
            .find(&connector_id(), &version)
            .expect("the connector");
        InstallationGrant::with(entry.capabilities.iter().map(|request| request.capability))
    };
    let installed = catalogue
        .install_with(
            &vendor,
            environment(),
            &connector_id(),
            &version,
            second.manifest_digest(),
            grant,
            None,
            &mut Change::new(&Owner::confirming()),
        )
        .await
        .expect("installable from the second repository")
        .installation;
    let held = LiveRelease {
        plugin_id: installed.plugin_id.clone(),
        publisher_id: installed.publisher_id.clone(),
        version: installed.version.clone(),
        package_digest: installed.package_digest,
        origin: ReleaseOrigin::of(&installed),
    };
    broker.report(vec![held.clone()], Vec::new());
    catalogue
        .uninstall(environment(), &connector_id())
        .expect("removed");
    let admissions = catalogue
        .admissions(environment(), std::slice::from_ref(&held), &this_host())
        .expect("readable");
    let left = admissions
        .releases
        .iter()
        .find(|state| state.plugin_id == connector_id())
        .expect("the connector's left release has a state");
    assert!(
        left.grant_cap.contains(&PluginCapability::UpstreamAction),
        "the scene: the connector's left release keeps the capability that is withdrawn below: {:?}",
        left.grant_cap
    );

    assert!(
        spoil_the_index_of(&catalogue, &vendor) > 0,
        "the second repository's store holds an index document"
    );
    let changed = catalogue.set_grant(
        environment(),
        &plugin(),
        grant_of(&[PluginCapability::TerminalStream]),
    );
    assert!(
        changed.is_ok(),
        "a withdrawal from one package is not held for another package's left release: {changed:?}"
    );
    let changed = changed.expect("the withdrawal committed");
    assert!(
        !changed
            .grant
            .capabilities()
            .contains(&PluginCapability::UpstreamAction),
        "the withdrawal was made: {changed:?}"
    );
}

/// A release an installation moved away from, to another repository, keeps its origin: a
/// revocation its own repository publishes afterwards reaches its state, before and after the
/// catalogue is opened again, although the installation now comes from elsewhere.
#[tokio::test]
async fn a_release_left_for_another_repository_takes_its_revocation_from_its_own_origin() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let official = Generation::build(home.path(), GenerationSpec::default()).await;
    let broker = Arc::new(Reporting::new());
    let root = home.path().join("catalogue");
    let mut catalogue = enrolled_with(
        home.path(),
        &official,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
        Arc::clone(&broker) as Arc<dyn BrokerBridge>,
    )
    .await;
    installed_and_enabled(&mut catalogue, official.manifest_digest()).await;
    let p1 = live(official.manifest_digest(), "0.1.0", origin_of(&catalogue));
    broker.report(vec![p1.clone()], Vec::new());

    // P2 comes from another repository under the same root: a publisher's name is held by one
    // root, so a package moves between repositories of one root and not between roots.
    let vendor_home = home.path().join("vendor");
    let vendor = Generation::build(
        &vendor_home,
        GenerationSpec {
            package_version: "0.2.0".to_owned(),
            keys: Some(official.keys()),
            ..GenerationSpec::default()
        },
    )
    .await;
    let vendor_id = RepositoryId::new("vendor").expect("a repository identifier");
    catalogue
        .enrol(
            Enrolment::new(
                vendor_id.clone(),
                RepositoryKind::Vendor,
                vendor.metadata_url(),
                vendor.targets_url(),
                vendor.root_bytes(),
                RepositoryBudgets::defaults(),
                CapabilityCeiling::default_ceiling(),
            )
            .expect("an enrollable repository"),
            true,
        )
        .expect("adopted");
    catalogue
        .sync(&vendor_id)
        .await
        .expect("the vendor's generation");
    catalogue
        .install(
            &vendor_id,
            environment(),
            &plugin(),
            &PackageVersion::parse("0.2.0").expect("a valid version"),
            vendor.manifest_digest(),
            InstallationGrant::none(),
        )
        .await
        .expect("installable from the vendor");

    // P1's own repository revokes it.
    let revoking = same_package_again(home.path(), &official, 2, Some(revoke)).await;
    official.replace_with(&revoking);
    catalogue
        .sync(&repository())
        .await
        .expect("the revoking generation");

    let check = |catalogue: &Catalogue, when: &str| {
        let admissions = catalogue
            .admissions(environment(), std::slice::from_ref(&p1), &this_host())
            .expect("readable");
        assert_eq!(
            admissions.packages[0].package_digest,
            vendor.manifest_digest(),
            "{when}"
        );
        let state = admissions
            .releases
            .iter()
            .find(|state| state.package_digest == official.manifest_digest())
            .expect("P1's state");
        assert_eq!(state.origin.repository_id, repository(), "{when}");
        assert!(
            state.revocation.is_some(),
            "{when}: the revocation reaches P1 from its own origin"
        );
    };
    check(&catalogue, "before a restart");
    drop(catalogue);
    let reopened =
        Catalogue::with_broker(&root, Arc::clone(&broker) as Arc<dyn BrokerBridge>, local())
            .expect("reopened");
    check(&reopened, "after a restart");
}

/// A release an installation left is forgotten once no worker holds it: at once where no worker
/// exists, not while a worker reports it or has not reported, and at the next change once every
/// worker has reported without it. Forgotten, it has no cap: a report of it later gets nothing.
#[tokio::test]
async fn a_left_release_is_forgotten_once_no_worker_holds_it() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let first = Generation::build(
        home.path(),
        GenerationSpec {
            capabilities: ASKED.to_vec(),
            ..GenerationSpec::default()
        },
    )
    .await;
    let second = Generation::build(
        &home.path().join("second"),
        GenerationSpec {
            generation: 2,
            package_version: "0.2.0".to_owned(),
            capabilities: ASKED.to_vec(),
            keys: Some(first.keys()),
            ..GenerationSpec::default()
        },
    )
    .await;
    let broker = Arc::new(Reporting::new());
    let mut catalogue = enrolled_with(
        home.path(),
        &first,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
        Arc::clone(&broker) as Arc<dyn BrokerBridge>,
    )
    .await;
    catalogue.sync(&repository()).await.expect("generation 1");
    let both = [
        PluginCapability::TerminalStream,
        PluginCapability::UpstreamAction,
    ];
    install_granted(
        &mut catalogue,
        &repository(),
        "0.1.0",
        first.manifest_digest(),
        grant_of(&both),
    )
    .await;
    let old = live(first.manifest_digest(), "0.1.0", origin_of(&catalogue));
    let cap_of = |catalogue: &Catalogue| {
        catalogue
            .admissions(environment(), std::slice::from_ref(&old), &this_host())
            .expect("readable")
            .releases
            .into_iter()
            .find(|state| state.package_digest == first.manifest_digest())
            .expect("the left release's state")
            .grant_cap
    };

    // A worker has not reported yet: the left release is kept although nobody lists it.
    broker.report(Vec::new(), vec!["a session starting".to_owned()]);
    first.replace_with(&second);
    catalogue.sync(&repository()).await.expect("generation 2");
    install_granted(
        &mut catalogue,
        &repository(),
        "0.2.0",
        second.manifest_digest(),
        grant_of(&both),
    )
    .await;
    assert!(cap_of(&catalogue).contains(&PluginCapability::UpstreamAction));

    // It reports the old release: kept.
    broker.report(vec![old.clone()], Vec::new());
    catalogue
        .set_disable_policy(DisablePolicy::WarnOnly)
        .expect("a change");
    assert!(cap_of(&catalogue).contains(&PluginCapability::UpstreamAction));

    // Its binding closed and it said so: the next change forgets the release.
    broker.report(Vec::new(), Vec::new());
    catalogue
        .set_disable_policy(DisablePolicy::WarnOnly)
        .expect("a change");
    assert!(
        cap_of(&catalogue).is_empty(),
        "a release nothing describes has no cap"
    );
}

/// Installs the second release of the example package, as the owner acting directly.
async fn install_second(
    catalogue: &mut Catalogue,
    digest: PayloadDigest,
) -> CatalogueResult<Installation> {
    catalogue
        .install(
            &repository(),
            environment(),
            &plugin(),
            &PackageVersion::parse("0.2.0").expect("a valid version"),
            digest,
            InstallationGrant::none(),
        )
        .await
}

/// A reclaim that has to make room while a worker has not reported what it holds is refused,
/// retryably and naming the worker, and removes nothing; once every worker has reported, the same
/// installation proceeds and removes what nothing protects.
#[tokio::test]
async fn kr_req_11_12_a_reclaim_that_needs_room_waits_for_a_pending_worker_and_removes_nothing() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let first = Generation::build(home.path(), GenerationSpec::default()).await;
    let second = second_release(home.path(), &first).await;
    let (a, b) = (payloads_of(&first), payloads_of(&second));
    let presentation = presentation_size(&first);
    let (ma, mb) = (a[&first.manifest_digest()], b[&second.manifest_digest()]);
    // The first release cached and extracted; the second stages both files and fetches its
    // manifest; one byte short.
    let held = (ma + presentation) + (ma + presentation);
    let needed = (mb + presentation) + mb;
    let mut budgets = RepositoryBudgets::defaults();
    budgets.payload_cache_bytes = U64::new(held + needed - 1);
    let broker = Arc::new(Reporting::new());
    let mut catalogue = enrolled_with(
        home.path(),
        &first,
        budgets,
        CapabilityCeiling::default_ceiling(),
        Arc::clone(&broker) as Arc<dyn BrokerBridge>,
    )
    .await;
    catalogue.sync(&repository()).await.expect("generation 1");
    catalogue
        .install(
            &repository(),
            environment(),
            &plugin(),
            &version(),
            first.manifest_digest(),
            InstallationGrant::none(),
        )
        .await
        .expect("installable");
    catalogue
        .uninstall(environment(), &plugin())
        .expect("removable");
    first.replace_with(&second);
    catalogue.sync(&repository()).await.expect("generation 2");
    let store = catalogue.store(&repository()).expect("enrolled");

    broker.report(Vec::new(), vec!["session 0198".to_owned()]);
    let refusal = install_second(&mut catalogue, second.manifest_digest())
        .await
        .expect_err("a worker has not reported");
    assert!(
        matches!(&refusal, CatalogueError::Unreconciled { detail } if detail.contains("session 0198")),
        "{refusal:?}"
    );
    assert_eq!(refusal.code(), ErrorCode::ResourceUnavailable);
    assert!(
        complete(&store, first.manifest_digest()),
        "nothing was removed"
    );

    broker.report(Vec::new(), Vec::new());
    install_second(&mut catalogue, second.manifest_digest())
        .await
        .expect("every worker reported, and nothing holds the first release");
    assert!(
        absent(&store, first.manifest_digest()),
        "the room was made from what nothing protects"
    );
}

/// A reclaim asks what the workers hold at the admission revision its own transaction reads: a
/// change committed and not yet announced to them already counts, and a worker that reported only
/// at the revision before it holds the reclaim up.
#[tokio::test]
async fn kr_req_11_12_a_reclaim_asks_at_the_revision_its_own_transaction_reads() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let first = Generation::build(home.path(), GenerationSpec::default()).await;
    let second = second_release(home.path(), &first).await;
    let (a, b) = (payloads_of(&first), payloads_of(&second));
    let presentation = presentation_size(&first);
    let (ma, mb) = (a[&first.manifest_digest()], b[&second.manifest_digest()]);
    let held = (ma + presentation) + (ma + presentation);
    let needed = (mb + presentation) + mb;
    let mut budgets = RepositoryBudgets::defaults();
    budgets.payload_cache_bytes = U64::new(held + needed - 1);
    let broker = Arc::new(Reporting::new());
    let mut catalogue = enrolled_with(
        home.path(),
        &first,
        budgets,
        CapabilityCeiling::default_ceiling(),
        Arc::clone(&broker) as Arc<dyn BrokerBridge>,
    )
    .await;
    catalogue.sync(&repository()).await.expect("generation 1");
    catalogue
        .install(
            &repository(),
            environment(),
            &plugin(),
            &version(),
            first.manifest_digest(),
            InstallationGrant::none(),
        )
        .await
        .expect("installable");
    catalogue
        .uninstall(environment(), &plugin())
        .expect("removable");
    first.replace_with(&second);
    catalogue.sync(&repository()).await.expect("generation 2");

    // The workers reported at the revision this sync left; a change then commits and nobody has
    // heard of it yet.
    let reported = catalogue.admission_revision().expect("readable");
    broker.reconciled_only_at(reported);
    catalogue
        .set_disable_policy(DisablePolicy::DisableAtOnce)
        .expect("committed, not yet announced");
    let refusal = catalogue
        .install(
            &repository(),
            environment(),
            &plugin(),
            &PackageVersion::parse("0.2.0").expect("a valid version"),
            second.manifest_digest(),
            InstallationGrant::none(),
        )
        .await
        .expect_err("the workers have not heard of the change");
    assert!(
        matches!(&refusal, CatalogueError::Unreconciled { .. }),
        "{refusal:?}"
    );
    assert!(
        broker.asked().contains(&(reported + 1)),
        "asked at the revision the change committed: {:?}",
        broker.asked()
    );
    let store = catalogue.store(&repository()).expect("enrolled");
    assert!(
        complete(&store, first.manifest_digest()),
        "nothing was removed"
    );
}

/// A broker that reports what its workers hold, and which of them have not reported, as a test
/// sets it; and remembers every revision it was asked about.
#[derive(Debug, Default)]
struct Reporting {
    live: std::sync::Mutex<LivePackages>,
    asked: std::sync::Mutex<Vec<u64>>,
    /// The revision the workers reported at, where a test says; pending at every other.
    reconciled_at: std::sync::Mutex<Option<u64>>,
}

impl Reporting {
    fn new() -> Self {
        Self::default()
    }

    /// A broker whose workers report these packages live, at every revision.
    fn holding(digests: Vec<PayloadDigest>) -> Self {
        let broker = Self::new();
        let origin = ReleaseOrigin {
            repository_id: repository(),
            enrolment_key: kr_plugin_catalogue::EnrolmentKey::generate().expect("a key"),
        };
        broker.report(
            digests
                .into_iter()
                .map(|digest| live(digest, "0.1.0", origin.clone()))
                .collect(),
            Vec::new(),
        );
        broker
    }

    fn report(&self, releases: Vec<LiveRelease>, pending: Vec<String>) {
        *self.live.lock().expect("the report") = LivePackages { releases, pending };
    }

    fn reconciled_only_at(&self, revision: u64) {
        *self.reconciled_at.lock().expect("the revision") = Some(revision);
    }

    fn asked(&self) -> Vec<u64> {
        self.asked.lock().expect("the questions").clone()
    }
}

impl BrokerBridge for Reporting {
    fn live_evidence(
        &self,
        _request: &kr_plugin_catalogue::broker::EvidenceRequest,
    ) -> Option<kr_plugin_sdk::capability::CapabilityEvidence> {
        None
    }

    fn admit_proxy(
        &self,
        request: &kr_plugin_catalogue::broker::ProxyRequest,
    ) -> CatalogueResult<kr_plugin_catalogue::broker::ProxyAdmission> {
        kr_plugin_catalogue::UnboundBroker.admit_proxy(request)
    }

    fn live_packages(&self, revision: u64) -> LivePackages {
        self.asked.lock().expect("the questions").push(revision);
        let mut live = self.live.lock().expect("the report").clone();
        if let Some(reconciled) = *self.reconciled_at.lock().expect("the revision")
            && reconciled != revision
        {
            live.pending
                .push("the session that reported at an earlier revision".to_owned());
        }
        live
    }
}

/// What keeps the first release's package once an upgrade moved its installation on.
#[derive(Clone, Copy, Debug)]
enum Holder {
    Nothing,
    Broker,
    BrokerWithoutManifest,
    BrokerWithAlteredManifest,
    /// The broker reports a live package this repository's store holds nothing of: a worker
    /// runs a package another repository installed.
    BrokerElsewhere,
}

/// A package an upgrade moved its installation off is kept whole while a worker reports it live,
/// and room for the next release is made with it only where nothing does. Where the broker reports it and its manifest is gone or altered, nothing can say what it
/// consists of, and the reclaim is refused before anything is removed. A live package this store
/// holds nothing of is not this store's to keep, and does not stop the reclaim.
///
/// The first release carries a payload no later release shares. The budget holds the first two
/// releases, installed, cached and extracted, and the third release's staging exactly once that
/// payload is gone from the cache, or the first release's extracted copy is: a reclaim that
/// protected the first release's package but not its payloads would take the payload and succeed.
#[tokio::test]
async fn kr_req_11_12_an_upgraded_package_is_kept_while_a_worker_holds_it() {
    for holder in [
        Holder::Nothing,
        Holder::Broker,
        Holder::BrokerWithoutManifest,
        Holder::BrokerWithAlteredManifest,
        Holder::BrokerElsewhere,
    ] {
        let home = tempfile::tempdir().expect("a temporary directory");
        let first = Generation::build(
            home.path(),
            GenerationSpec {
                extra_asset: Some(b"a payload only the first release carries".to_vec()),
                ..GenerationSpec::default()
            },
        )
        .await;
        let release = |generation: u64, version: &str| {
            let home = home.path().join(version);
            let keys = first.keys();
            let version = version.to_owned();
            async move {
                Generation::build(
                    &home,
                    GenerationSpec {
                        generation,
                        package_version: version,
                        keys: Some(keys),
                        ..GenerationSpec::default()
                    },
                )
                .await
            }
        };
        let second = release(2, "0.2.0").await;
        let third = release(3, "0.3.0").await;
        let (a, b, c) = (
            payloads_of(&first),
            payloads_of(&second),
            payloads_of(&third),
        );
        let presentation = presentation_size(&first);
        let unique = PayloadDigest::of(b"a payload only the first release carries");
        assert_eq!(a.len(), 3);
        assert!(!b.contains_key(&unique) && !c.contains_key(&unique));
        let (ma, mb, mc, u) = (
            a[&first.manifest_digest()],
            b[&second.manifest_digest()],
            c[&third.manifest_digest()],
            a[&unique],
        );
        // Cached: the first release's manifest, the shared presentation, the unique payload and the
        // second release's manifest; extracted: both releases. The third release stages its two
        // files and fetches its manifest. Less the unique payload.
        let held = (ma + presentation + u + mb) + (ma + presentation + u) + (mb + presentation);
        let needed = (mc + presentation) + mc;
        // A manifest removed from the extracted copy takes its bytes with it, and the room still
        // wanted is the same.
        let removed = if matches!(holder, Holder::BrokerWithoutManifest) {
            ma
        } else {
            0
        };
        let mut budgets = RepositoryBudgets::defaults();
        budgets.payload_cache_bytes = U64::new(held + needed - u - removed);
        let old = first.manifest_digest();
        let broker: Arc<dyn BrokerBridge> = match holder {
            Holder::Nothing => Arc::new(kr_plugin_catalogue::UnboundBroker),
            Holder::BrokerElsewhere => Arc::new(Reporting::holding(vec![PayloadDigest::of(
                b"a package another repository installed",
            )])),
            _ => Arc::new(Reporting::holding(vec![old])),
        };
        let mut catalogue = Catalogue::with_broker(&home.path().join("catalogue"), broker, local())
            .expect("an openable catalogue");
        catalogue
            .enrol(
                Enrolment::new(
                    repository(),
                    RepositoryKind::Official,
                    first.metadata_url(),
                    first.targets_url(),
                    first.root_bytes(),
                    budgets,
                    CapabilityCeiling::default_ceiling(),
                )
                .expect("an enrollable repository"),
                true,
            )
            .expect("the owner adopted the root");
        let install = |version: &str, digest: PayloadDigest| {
            (
                PackageVersion::parse(version).expect("a valid version"),
                digest,
            )
        };
        for (number, (version, digest), next) in [
            (1, install("0.1.0", old), Some(&second)),
            (2, install("0.2.0", second.manifest_digest()), None),
        ] {
            catalogue
                .sync(&repository())
                .await
                .unwrap_or_else(|refusal| panic!("{holder:?}: generation {number}: {refusal}"));
            catalogue
                .install(
                    &repository(),
                    environment(),
                    &plugin(),
                    &version,
                    digest,
                    InstallationGrant::none(),
                )
                .await
                .unwrap_or_else(|refusal| panic!("{holder:?}: {version}: {refusal}"));
            if let Some(next) = next {
                first.replace_with(next);
            }
        }
        let store = catalogue.store(&repository()).expect("enrolled");
        let manifest = store
            .package_dir(old)
            .join(kr_plugin_sdk::package::MANIFEST_FILE);
        match holder {
            Holder::BrokerWithoutManifest => std::fs::remove_file(&manifest).expect("removable"),
            Holder::BrokerWithAlteredManifest => {
                // The same length, and not the bytes its hash names.
                let mut bytes = std::fs::read(&manifest).expect("readable");
                bytes[0] ^= 0x01;
                std::fs::write(&manifest, bytes).expect("writable");
            }
            _ => {}
        }

        first.replace_with(&third);
        catalogue
            .sync(&repository())
            .await
            .unwrap_or_else(|refusal| panic!("{holder:?}: generation 3: {refusal}"));
        let outcome = catalogue
            .install(
                &repository(),
                environment(),
                &plugin(),
                &PackageVersion::parse("0.3.0").expect("a valid version"),
                third.manifest_digest(),
                InstallationGrant::none(),
            )
            .await;
        match holder {
            Holder::Nothing | Holder::BrokerElsewhere => {
                outcome.unwrap_or_else(|refusal| {
                    panic!(
                        "{holder:?}: the first release's extracted copy is the room the third \
                         needs: {refusal}"
                    )
                });
                assert!(!store.package_dir(old).exists(), "{holder:?}");
                assert!(
                    store.holds_payload(old, ma).expect("readable"),
                    "{holder:?}"
                );
            }
            Holder::Broker => {
                let refusal = outcome.expect_err("the first release's package is held");
                assert!(
                    matches!(&refusal, CatalogueError::ResourceLimit(limit)
                        if limit.resource == Resource::PayloadCacheBytes),
                    "{holder:?}: {refusal:?}"
                );
                assert!(
                    complete(&store, old),
                    "{holder:?}: the extracted copy is whole"
                );
                for (digest, size) in &a {
                    assert!(
                        store.holds_payload(*digest, *size).expect("readable"),
                        "{holder:?}"
                    );
                }
            }
            Holder::BrokerWithoutManifest | Holder::BrokerWithAlteredManifest => {
                let refusal = outcome.expect_err("nothing can say what the live package needs");
                assert!(
                    matches!(&refusal, CatalogueError::StorageUnavailable { detail }
                        if detail.contains("cannot name the files")),
                    "{holder:?}: {refusal:?}"
                );
                assert!(
                    store
                        .package_dir(old)
                        .join(kr_plugin_sdk::package::PRESENTATION_FILE)
                        .is_file(),
                    "{holder:?}: nothing was removed"
                );
                for (digest, size) in &a {
                    assert!(
                        store.holds_payload(*digest, *size).expect("readable"),
                        "{holder:?}"
                    );
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// KR-REQ-11.14 and KR-ACC-017: ten thousand definitions, offline lookup, no input delay
// ---------------------------------------------------------------------------------------------

#[test]
fn kr_req_11_14_ten_thousand_definitions_are_searched_and_matched_offline() {
    let index = support::synthetic_index(10_000);
    assert_eq!(index.entries.len(), 10_000);

    let lookup = MatchIndex::build(&index);
    assert_eq!(lookup.executable_count(), 10_000);

    // Matching is a lookup in one bucket rather than a scan of ten thousand rules. The count is
    // what makes that structural rather than a claim about a clock: one candidate out of ten
    // thousand entries, from a bucket holding one entry.
    let found = lookup.candidates(&Observation {
        executable_path: "/usr/local/bin/agent-7421".to_owned(),
        distribution: None,
    });
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].plugin_id.as_str(), "kalareach/agent-7421");

    for ordinal in 0..10_000u32 {
        let found = lookup.candidates(&Observation {
            executable_path: format!("/usr/local/bin/agent-{ordinal}"),
            distribution: None,
        });
        assert_eq!(found.len(), 1, "agent-{ordinal}");
    }

    // Offline search reads the whole index and nothing else.
    assert_eq!(support::search_len(&index, "agent-7421"), 1);
    assert_eq!(support::search_len(&index, "agent"), 10_000);
    assert_eq!(support::search_len(&index, "nothing here"), 0);

    // What keeps a catalogue this size from being a reason to wait is structure, and it is held
    // above by the counts (one bucket and one candidate for each of the ten thousand executables)
    // and, for the synchronised generation, by `kr_ac_017_*`: nothing here is decided by a clock.
}

/// KR-ACC-017: a search of ten thousand definitions, run on the blocking pool as a host runs one,
/// leaves the runtime free for a task that has to keep running, and that task runs while the
/// search is part way through it.
///
/// The search stops half way and waits until the other task has had every one of its turns, so the
/// case decides by what happened, never by how long it took: a search that held the runtime's own
/// thread could not be waited for, because the task it waits for could not run. It does not measure
/// a terminal's input latency, which needs the terminal.
#[tokio::test]
async fn kr_ac_017_catalogue_search_does_not_hold_the_runtime_a_terminal_shares() {
    const TURNS: usize = 200;
    let index = Arc::new(support::synthetic_index(10_000));
    let (finished, waited_for) = std::sync::mpsc::channel::<()>();
    let ticker = tokio::spawn(async move {
        for _ in 0..TURNS {
            tokio::task::yield_now().await;
        }
        let _ = finished.send(());
        TURNS
    });

    let searching = Arc::clone(&index);
    let searched = tokio::task::spawn_blocking(move || {
        let lookup = MatchIndex::build(&searching);
        let mut total = 0usize;
        let mut ran_meanwhile = false;
        for ordinal in 0..2_000u32 {
            total += lookup
                .candidates(&Observation {
                    executable_path: format!("/usr/local/bin/agent-{ordinal}"),
                    distribution: None,
                })
                .len();
            if ordinal == 999 {
                // The wait ends when the other task has made every turn; the bound is only a
                // cleanup for a runtime that never gave them.
                ran_meanwhile = waited_for
                    .recv_timeout(std::time::Duration::from_secs(120))
                    .is_ok();
            }
        }
        (total, ran_meanwhile)
    });

    let (total, ran_meanwhile) = searched.await.expect("the search finished");
    assert_eq!(total, 2_000);
    assert!(
        ran_meanwhile,
        "the other task made every turn while the search was part way through"
    );
    assert_eq!(ticker.await.expect("the ticker finished"), TURNS);
}

/// A signed generation whose index lists ten thousand entries: the example package, published
/// with its files, and 9,999 definitions pinned by their declared digests with no file behind them.
async fn ten_thousand_entries(home: &std::path::Path) -> Generation {
    Generation::build(
        home,
        GenerationSpec {
            listed_only: support::synthetic_index(9_999).entries,
            ..GenerationSpec::default()
        },
    )
    .await
}

/// A repository of ten thousand entries is synchronised as one signed snapshot under the default
/// budgets, and then, with the repository out of reach, the whole index is searched and matched,
/// a payload nobody has fetched is unavailable offline, and the one package that was installed is
/// fetched by its hash and enabled without the repository.
#[tokio::test]
async fn kr_req_11_04_a_signed_ten_thousand_entry_snapshot_syncs_and_serves_offline() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = ten_thousand_entries(home.path()).await;
    let mut catalogue = enrolled(
        home.path(),
        &generation,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .await;
    let metered = Metered::default();
    catalogue.set_transport(Arc::new(metered.clone()));

    let outcome = catalogue
        .sync(&repository())
        .await
        .expect("a signed ten-thousand-entry generation under the default budgets");
    assert_eq!(outcome.generation.get(), 1);
    assert_eq!(outcome.entries, 10_000);
    assert_eq!(outcome.mirrored_payloads, 0);
    assert!(
        outcome.index_bytes > 10 * 1024 * 1024,
        "the index is {} bytes",
        outcome.index_bytes
    );
    // The snapshot is metadata: the index and the signed documents, and no payload of any entry.
    assert_eq!(metered.fetches("/index.json"), 1);
    assert_eq!(
        metered.fetches("/packages/"),
        0,
        "a sync fetches no payload"
    );

    // A payload is fetched by its hash when the owner installs it, and only that one.
    catalogue
        .install(
            &repository(),
            environment(),
            &plugin(),
            &version(),
            generation.manifest_digest(),
            InstallationGrant::none(),
        )
        .await
        .expect("the installed package is fetched by its hash");
    assert!(metered.fetches("/packages/kalareach/example-declarative/0.1.0/") >= 1);
    assert_eq!(
        metered.fetches("/packages/") - metered.fetches("/packages/kalareach/example-declarative/"),
        0,
        "no other package was fetched"
    );
    let fetches = metered.fetches("/");

    generation.take_offline();

    // The whole index is searched and matched offline.
    let index = catalogue.index(&repository()).expect("the index is here");
    assert_eq!(index.entries.len(), 10_000);
    assert_eq!(support::search_len(&index, "agent-7421"), 1);
    assert_eq!(support::search_len(&index, "agent-"), 9_999);
    assert_eq!(support::search_len(&index, "nothing here"), 0);
    assert_eq!(
        catalogue
            .search(&repository(), "agent-9998", 10)
            .expect("offline")
            .len(),
        1
    );
    let lookup = MatchIndex::build(&index);
    for ordinal in 0..9_999u32 {
        let found = lookup.candidates(&Observation {
            executable_path: format!("/usr/local/bin/agent-{ordinal}"),
            distribution: None,
        });
        assert_eq!(found.len(), 1, "agent-{ordinal}");
    }
    // The package that was published with its files is matched as well: ten thousand entries.
    let found = lookup.candidates(&Observation {
        executable_path: "/usr/local/bin/example-agent".to_owned(),
        distribution: None,
    });
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].plugin_id, plugin());

    // A payload that was never fetched is unavailable, not a capability this host invented.
    let uncached = PluginId::new("kalareach/agent-7421").expect("a valid plugin identifier");
    let refusal = catalogue
        .activate_package(
            &repository(),
            &uncached,
            &version(),
            FetchReason::ExplicitInstall,
        )
        .await
        .expect_err("nothing to fetch it from");
    assert_eq!(refusal.code(), ErrorCode::PackageUnavailableOffline);
    let store = catalogue.store(&repository()).expect("enrolled");
    assert!(absent(&store, PayloadDigest::of(b"agent-7421")));

    // What was installed is here, at the hash it was installed at, and enables without the
    // repository.
    assert!(complete(&store, generation.manifest_digest()));
    let enabled = catalogue
        .set_enabled(environment(), &plugin(), true)
        .await
        .expect("what is installed enables offline");
    assert!(enabled.enabled);
    assert_eq!(
        metered.fetches("/"),
        fetches,
        "nothing was fetched after the repository went away"
    );
}

/// How many times the probe runs after the index arrives before the blocking pool is let go.
const PROBE_TURNS: u64 = 20;

/// A task that only yields to the runtime, and the pool it holds, for a sync to be watched with.
///
/// From the last byte of the index the runtime's one blocking thread is kept busy, so what a sync
/// sends to the pool waits. The probe runs each time the sync gives the runtime back, and lets the
/// pool go after [`PROBE_TURNS`] turns of its own. A sync that hands its work to the pool is still
/// waiting when the pool is let go, so it finishes after; one that does the work on the runtime's
/// thread finishes without ever waiting, so it finishes before. The condition is which came first,
/// not how long anything took.
#[derive(Clone, Debug, Default)]
struct RuntimeProbe {
    ticks: Arc<std::sync::atomic::AtomicU64>,
    stop: Arc<std::sync::atomic::AtomicBool>,
    at_index: Arc<std::sync::atomic::AtomicU64>,
    delivered: Arc<std::sync::atomic::AtomicBool>,
    released: Arc<std::sync::atomic::AtomicBool>,
    hold: Arc<std::sync::Mutex<Option<std::sync::mpsc::Sender<()>>>>,
}

impl RuntimeProbe {
    /// Starts the task that yields to the runtime, counting each turn it takes, and lets the pool
    /// go once it has taken enough of them since the index arrived.
    fn start(&self) -> tokio::task::JoinHandle<()> {
        use std::sync::atomic::Ordering::Relaxed;
        let probe = self.clone();
        tokio::spawn(async move {
            while !probe.stop.load(Relaxed) {
                tokio::task::yield_now().await;
                let ticks = probe.ticks.fetch_add(1, Relaxed) + 1;
                if probe.delivered.load(Relaxed)
                    && ticks.saturating_sub(probe.at_index.load(Relaxed)) >= PROBE_TURNS
                {
                    probe.release();
                }
            }
        })
    }

    /// Notes that the last byte of the index has been delivered, and keeps the pool's one thread
    /// busy from here.
    fn index_delivered(&self) {
        use std::sync::atomic::Ordering::Relaxed;
        let (release, held) = std::sync::mpsc::channel::<()>();
        *self
            .hold
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(release);
        self.at_index.store(self.ticks.load(Relaxed), Relaxed);
        self.delivered.store(true, Relaxed);
        // The wait is a safety net for a run that stops before it lets the pool go, not a limit
        // anything is measured against.
        drop(tokio::task::spawn_blocking(move || {
            let _ = held.recv_timeout(std::time::Duration::from_secs(120));
        }));
    }

    /// Lets the pool's thread go.
    fn release(&self) {
        use std::sync::atomic::Ordering::Relaxed;
        if let Some(release) = self
            .hold
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            self.released.store(true, Relaxed);
            let _ = release.send(());
        }
    }

    /// Stops the probe, and returns whether the pool had been let go when this was asked.
    fn finish(&self) -> bool {
        use std::sync::atomic::Ordering::Relaxed;
        assert!(
            self.delivered.load(Relaxed),
            "the index was never delivered"
        );
        let released = self.released.load(Relaxed);
        self.stop.store(true, Relaxed);
        self.release();
        released
    }
}

/// Reads the local repository and tells its probe when the last byte of the index has been
/// delivered, which is where everything a host does with the index begins.
#[derive(Clone, Debug)]
struct Announcing {
    probe: RuntimeProbe,
}

#[tough::async_trait]
impl tough::Transport for Announcing {
    async fn fetch(&self, url: url::Url) -> Result<tough::TransportStream, tough::TransportError> {
        use futures::StreamExt as _;

        let stream = tough::FilesystemTransport.fetch(url.clone()).await?;
        if !url.path().ends_with("/index.json") {
            return Ok(stream);
        }
        let probe = self.probe.clone();
        Ok(Box::pin(
            stream.chain(
                futures::stream::once(async move { probe.index_delivered() })
                    .filter_map(|()| async { None::<Result<tough::Bytes, tough::TransportError>> }),
            ),
        ))
    }
}

/// Runs `work` on a current-thread runtime with one blocking thread, where a probe and the work
/// share the one thread, and returns whether the pool had been let go when the work finished.
fn finished_after_the_pool_was_let_go<F, Fut>(work: F) -> bool
where
    F: FnOnce(RuntimeProbe) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .expect("a runtime")
        .block_on(async {
            let probe = RuntimeProbe::default();
            let ticker = probe.start();
            work(probe.clone()).await;
            let released = probe.finish();
            ticker.await.expect("the probe finished");
            released
        })
}

/// A synchronisation hands its work on the index to the blocking pool and gives the runtime back
/// until it has the result, so a task that has to run between its awaits (a terminal's input, on
/// the thread the sync shares) runs while that work is pending, for a catalogue of any size. The
/// control is a stand-in that parses the same index on the runtime's thread, which finishes before
/// the pool is let go.
///
/// What this shows is that the sync sends work to the blocking pool after the index arrives and
/// does not finish until the pool has done it. It does not tell which operations inside that work
/// are on the pool (a parse on the runtime's thread followed by a render on the pool would pass),
/// nor how long any later stretch on the calling thread runs.
#[test]
fn kr_ac_017_a_sync_hands_the_runtime_back_while_its_work_on_the_index_is_pending() {
    // Control: parsing the index on the runtime's thread finishes without waiting for the pool.
    let waited = finished_after_the_pool_was_let_go(|probe| async move {
        let home = tempfile::tempdir().expect("a temporary directory");
        let generation = ten_thousand_entries(home.path()).await;
        let bytes = std::fs::read(generation.targets_dir().join("index.json")).expect("an index");
        probe.index_delivered();
        let index: kr_plugin_sdk::catalogue::CatalogueIndex =
            serde_json::from_slice(&bytes).expect("an index");
        assert_eq!(index.entries.len(), 10_000);
    });
    assert!(
        !waited,
        "an inline parse finished after the pool was let go, so the probe cannot tell it apart"
    );

    for entries in [1usize, 10_000] {
        let waited = finished_after_the_pool_was_let_go(|probe| async move {
            let home = tempfile::tempdir().expect("a temporary directory");
            let generation = if entries == 1 {
                Generation::build(home.path(), GenerationSpec::default()).await
            } else {
                ten_thousand_entries(home.path()).await
            };
            let mut catalogue = enrolled(
                home.path(),
                &generation,
                RepositoryBudgets::defaults(),
                CapabilityCeiling::default_ceiling(),
            )
            .await;
            catalogue.set_transport(Arc::new(Announcing { probe }));
            let outcome = catalogue.sync(&repository()).await.expect("a sync");
            assert_eq!(outcome.entries, entries);
        });
        assert!(
            waited,
            "{entries} entries: the sync finished before the pool was let go, so its work on the \
             index ran on the runtime's own thread"
        );
    }
}

// ---------------------------------------------------------------------------------------------
// KR-REQ-18.06: a signed registry with compatibility data and organisation allowlists
// ---------------------------------------------------------------------------------------------

/// An organisation's allowlist narrows what admission lets new bindings use: an installed, enabled
/// package it does not name is not admitted, says why, and ends a binding at its next admission
/// boundary, while the installation itself stays. A release a worker reports live that no
/// installation describes ends the same way. A set that names the package admits it again, and so
/// does no set at all. A change of the set raises the admission revision once and a set equal to
/// the one in force raises nothing. A release the allowlist and its repository both leave out is
/// reported as revoked. The set here is one a test makes; how a signed policy reaches a host is not
/// this crate's.
#[tokio::test]
async fn kr_req_18_06_an_installation_outside_the_organisations_allowlist_is_not_admitted() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = Generation::build(home.path(), GenerationSpec::default()).await;
    let mut catalogue = enrolled(
        home.path(),
        &generation,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .await;
    installed_and_enabled(&mut catalogue, generation.manifest_digest()).await;
    let origin = origin_of(&catalogue);
    let admitted = |catalogue: &Catalogue, live: &[LiveRelease]| {
        catalogue
            .admissions(environment(), live, &this_host())
            .expect("readable")
    };
    let owner = Owner::acting();

    // Control: with no allowlist in force, the adapters the host qualifies are all admitted.
    let everyone = admitted(&catalogue, &[]);
    assert_eq!(everyone.packages.len(), 1, "{everyone:?}");
    assert!(!everyone.releases[0].ends_at_next_boundary);
    let revision = catalogue.admission_revision().expect("readable");
    assert!(
        !catalogue
            .set_allowed_adapters(None, &owner)
            .expect("nothing to change"),
        "no set is what is in force"
    );
    assert_eq!(catalogue.admission_revision().expect("readable"), revision);

    let another = PluginId::new("kalareach/another-adapter").expect("a valid plugin identifier");
    assert!(
        catalogue
            .set_allowed_adapters(Some(BTreeSet::from([another.clone()])), &owner)
            .expect("in force")
    );
    assert_eq!(
        catalogue.admission_revision().expect("readable"),
        revision + 1,
        "admissions carry the set, so a change raises the revision"
    );
    let narrowed = admitted(&catalogue, &[]);
    assert!(narrowed.packages.is_empty(), "{narrowed:?}");
    assert_eq!(narrowed.not_admitted.len(), 1);
    assert_eq!(
        narrowed.not_admitted[0].reason,
        NotAdmittedReason::NotAllowed
    );
    assert!(
        narrowed.not_admitted[0].detail().contains("allows"),
        "{}",
        narrowed.not_admitted[0].detail()
    );
    assert!(
        narrowed.releases[0].ends_at_next_boundary,
        "a binding on it ends at its next admission boundary"
    );
    let installation = catalogue
        .installation(environment(), &plugin())
        .expect("readable")
        .expect("the installation stays");
    assert!(installation.enabled, "the installation is not touched");
    assert!(
        !catalogue
            .set_allowed_adapters(Some(BTreeSet::from([another.clone()])), &owner)
            .expect("nothing to change"),
        "the same set changes nothing"
    );
    assert_eq!(
        catalogue.admission_revision().expect("readable"),
        revision + 1
    );

    // A release a worker holds that no installation describes: another hash of the package, from
    // the same origin. The set leaves it out as it leaves the installation out.
    let elsewhere = live(
        PayloadDigest::of(b"a release nobody installed"),
        "0.0.9",
        origin,
    );
    let held = admitted(&catalogue, std::slice::from_ref(&elsewhere));
    let state = held
        .releases
        .iter()
        .find(|state| state.package_digest == elsewhere.package_digest)
        .expect("the live release has a state");
    assert!(state.ends_at_next_boundary, "{state:?}");
    catalogue
        .set_allowed_adapters(Some(BTreeSet::from([plugin()])), &owner)
        .expect("in force");
    assert_eq!(admitted(&catalogue, &[]).packages.len(), 1);
    let held = admitted(&catalogue, std::slice::from_ref(&elsewhere));
    let state = held
        .releases
        .iter()
        .find(|state| state.package_digest == elsewhere.package_digest)
        .expect("the live release has a state");
    assert!(
        !state.ends_at_next_boundary,
        "a set that names the package keeps it: {state:?}"
    );

    // Revoked and left out by the set: the revocation is what is reported.
    let revoking = same_package_again(home.path(), &generation, 2, Some(revoke)).await;
    generation.replace_with(&revoking);
    catalogue
        .sync(&repository())
        .await
        .expect("the revoking generation");
    catalogue
        .set_allowed_adapters(Some(BTreeSet::from([another])), &owner)
        .expect("in force");
    let both = admitted(&catalogue, &[]);
    assert!(
        matches!(&both.not_admitted[0].reason, NotAdmittedReason::Revoked(_)),
        "{both:?}"
    );

    catalogue
        .set_allowed_adapters(None, &owner)
        .expect("in force");
    assert!(
        matches!(
            &admitted(&catalogue, &[]).not_admitted[0].reason,
            NotAdmittedReason::Revoked(_)
        ),
        "with no set the revocation still leaves it out"
    );
}

// ---------------------------------------------------------------------------------------------
// KR-REQ-11.15 and KR-REQ-11.18: capability evidence and signed qualification
// ---------------------------------------------------------------------------------------------

#[test]
fn kr_req_11_15_the_runtime_state_vocabulary_is_one_vocabulary() {
    // The protocol's wire vocabulary and the SDK's evidence vocabulary are the same seven states,
    // spelled the same way. A host cannot report a state a client has no name for.
    let sdk = [
        CapabilityState::QualifiedAvailable,
        CapabilityState::VersionQualified,
        CapabilityState::MissingInstallation,
        CapabilityState::PermissionRequired,
        CapabilityState::Incompatible,
        CapabilityState::TemporarilyUnavailable,
        CapabilityState::NotTested,
    ];
    let wire = kr_protocol::catalogue::PluginCapabilityState::ALL;
    assert_eq!(sdk.len(), wire.len());
    for (sdk_state, wire_state) in sdk.iter().zip(wire) {
        let sdk_name = serde_json::to_string(sdk_state).expect("serialisable");
        assert_eq!(sdk_name.trim_matches('"'), wire_state.as_str());
    }

    let sdk_sources = [
        EvidenceSource::HostProbe,
        EvidenceSource::LiveBinding,
        EvidenceSource::SignedRecord,
        EvidenceSource::PackageDeclaration,
    ];
    let wire_sources = kr_protocol::catalogue::PluginEvidenceSource::ALL;
    assert_eq!(sdk_sources.len(), wire_sources.len());
    for (sdk_source, wire_source) in sdk_sources.iter().zip(wire_sources) {
        let sdk_name = serde_json::to_string(sdk_source).expect("serialisable");
        assert_eq!(sdk_name.trim_matches('"'), wire_source.as_str());
    }
}

/// The one vocabulary table of the capability record (seven states, six sources, seven triggers)
/// is what the SDK, the catalogue's wire, the broker and the desktop each name a part of, and the
/// desktop's own spellings of a source and a trigger map to the table's.
#[test]
fn kr_req_11_15_the_four_shapes_name_the_one_vocabulary_table() {
    use kr_plugin_sdk::capability::InvalidationTrigger;
    use kr_protocol::broker::{
        InstanceCapabilityState, InstanceEvidenceSource, InstanceInvalidation,
    };
    use kr_protocol::capability::{Record, Source, State, Trigger};
    use kr_protocol::catalogue::{PluginEvidenceSource, PluginInvalidationTrigger};
    use kr_protocol::desktop::{
        CapabilityEvidenceSource, CapabilityIdentity, CapabilityInvalidation, CapabilityRecord,
        CapabilityState as DesktopState, CapabilitySubject,
    };

    let table = |names: &[&str]| {
        names
            .iter()
            .map(|name| (*name).to_owned())
            .collect::<Vec<_>>()
    };
    let json_names = |values: &[serde_json::Value]| {
        values
            .iter()
            .map(|value| value.as_str().expect("a name").to_owned())
            .collect::<Vec<_>>()
    };
    let states = State::ALL.map(State::as_str);
    let sources = Source::ALL.map(Source::as_str);
    let triggers = Trigger::ALL.map(Trigger::as_str);
    assert_eq!((states.len(), sources.len(), triggers.len()), (7, 6, 7));

    // States: the SDK, the catalogue and the broker name all seven.
    let sdk_states = [
        CapabilityState::QualifiedAvailable,
        CapabilityState::VersionQualified,
        CapabilityState::MissingInstallation,
        CapabilityState::PermissionRequired,
        CapabilityState::Incompatible,
        CapabilityState::TemporarilyUnavailable,
        CapabilityState::NotTested,
    ]
    .map(|state| serde_json::to_value(state).expect("serialisable"));
    assert_eq!(json_names(&sdk_states), table(&states));
    assert_eq!(
        kr_protocol::catalogue::PluginCapabilityState::ALL
            .iter()
            .map(|state| state.as_str().to_owned())
            .collect::<Vec<_>>(),
        table(&states)
    );
    assert_eq!(
        InstanceCapabilityState::ALL
            .iter()
            .map(|state| state.as_str().to_owned())
            .collect::<Vec<_>>(),
        table(&states)
    );

    // Sources: the SDK, the catalogue and the broker name the first four.
    let sdk_sources = [
        EvidenceSource::HostProbe,
        EvidenceSource::LiveBinding,
        EvidenceSource::SignedRecord,
        EvidenceSource::PackageDeclaration,
    ]
    .map(|source| serde_json::to_value(source).expect("serialisable"));
    assert_eq!(json_names(&sdk_sources), table(&sources[..4]));
    assert_eq!(
        PluginEvidenceSource::ALL
            .iter()
            .map(|source| source.as_str().to_owned())
            .collect::<Vec<_>>(),
        table(&sources[..4])
    );
    assert_eq!(
        InstanceEvidenceSource::ALL
            .iter()
            .map(|source| source.as_str().to_owned())
            .collect::<Vec<_>>(),
        table(&sources[..4])
    );

    // Triggers: the SDK and the catalogue name the first six, the broker the first two.
    let sdk_triggers = [
        InvalidationTrigger::BinaryChanged,
        InvalidationTrigger::BindingChanged,
        InvalidationTrigger::SchemaChanged,
        InvalidationTrigger::OsPermissionChanged,
        InvalidationTrigger::DesktopGenerationChanged,
        InvalidationTrigger::ProfileChanged,
    ]
    .map(|trigger| serde_json::to_value(trigger).expect("serialisable"));
    assert_eq!(json_names(&sdk_triggers), table(&triggers[..6]));
    assert_eq!(
        PluginInvalidationTrigger::ALL
            .iter()
            .map(|trigger| trigger.as_str().to_owned())
            .collect::<Vec<_>>(),
        table(&triggers[..6])
    );
    assert_eq!(
        InstanceInvalidation::ALL
            .iter()
            .map(|trigger| trigger.as_str().to_owned())
            .collect::<Vec<_>>(),
        table(&triggers[..2])
    );

    // The desktop: six states, the first seven's names without `version_qualified`, and its own
    // words for four sources and six triggers, each reading to one of the table's.
    let desktop = |state, evidence_source, invalidation| CapabilityRecord {
        capability: kr_protocol::ids::CapabilityId::new("desktop.screen_capture/1")
            .expect("a capability"),
        version: kr_protocol::scalars::U64::new(1),
        subject: CapabilitySubject {
            environment_id: kr_protocol::ids::EnvironmentId::new(
                kr_protocol::scalars::Uuid::from_bytes([1; 16]),
            ),
            desktop_session_id: kr_protocol::scalars::Nullable::null(),
            session_id: kr_protocol::scalars::Nullable::null(),
            application: kr_protocol::scalars::Nullable::null(),
            terminal: kr_protocol::scalars::Nullable::null(),
        },
        revision: kr_protocol::ids::CapabilityRevision::new(1),
        state,
        evidence_source,
        identity: CapabilityIdentity::none(),
        invalidation: vec![invalidation],
        disabled_reason: kr_protocol::scalars::Nullable::null(),
        observed_at_ms: kr_protocol::scalars::TimestampMs::new(1),
    };
    let desktop_states = [
        DesktopState::QualifiedAvailable,
        DesktopState::MissingInstallation,
        DesktopState::PermissionRequired,
        DesktopState::Incompatible,
        DesktopState::TemporarilyUnavailable,
        DesktopState::NotTested,
    ];
    let mut desktop_names = table(&states);
    desktop_names.retain(|name| name != "version_qualified");
    assert_eq!(
        desktop_states
            .iter()
            .map(|state| state.as_str().to_owned())
            .collect::<Vec<_>>(),
        desktop_names
    );
    let mapped_sources = [
        (CapabilityEvidenceSource::DisclosedProbe, "host_probe"),
        (CapabilityEvidenceSource::PlatformQuery, "platform_query"),
        (
            CapabilityEvidenceSource::SignedCompatibilityRecord,
            "signed_record",
        ),
        (CapabilityEvidenceSource::NotProbed, "not_probed"),
    ];
    for (source, name) in mapped_sources {
        let record = Record::from(&desktop(
            DesktopState::NotTested,
            source,
            CapabilityInvalidation::BinaryIdentity,
        ));
        assert_eq!(record.source.as_str(), name);
        assert!(sources.contains(&name));
    }
    let mapped_triggers = [
        (CapabilityInvalidation::BinaryIdentity, "binary_changed"),
        (CapabilityInvalidation::BindingIdentity, "binding_changed"),
        (CapabilityInvalidation::PackageSchema, "schema_changed"),
        (
            CapabilityInvalidation::OsPermission,
            "os_permission_changed",
        ),
        (
            CapabilityInvalidation::DesktopGeneration,
            "desktop_generation_changed",
        ),
        (CapabilityInvalidation::WorkerProfile, "worker_profile"),
    ];
    for (trigger, name) in mapped_triggers {
        let record = Record::from(&desktop(
            DesktopState::NotTested,
            CapabilityEvidenceSource::NotProbed,
            trigger,
        ));
        assert_eq!(record.invalidated_by[0].as_str(), name);
        assert!(triggers.contains(&name));
    }
    // What the desktop has no word for stays out: the table's other trigger is the catalogue's.
    assert!(triggers.contains(&"profile_changed"));
    assert!(
        !mapped_triggers
            .iter()
            .any(|(_, name)| *name == "profile_changed")
    );
}

/// Adds a grant to the first build an entry names, as no record of a catalogue may.
fn adds_a_grant_to_a_build(index: &mut serde_json::Value) {
    index["entries"][0]["builds"][0]["grant"] =
        serde_json::json!({ "capabilities": ["filesystem.read"] });
}

/// A qualification artifact carries a state, a source, a digest and a statement, and nothing that
/// could create an effect or raise a grant: a record with a `capabilities` or a `grant` member is
/// not one this host reads, on its own or in a signed index, and nothing of such an index is
/// activated. The same records without the member read, and the same generation without it is
/// accepted.
#[tokio::test]
async fn kr_req_11_18_a_record_with_a_capabilities_or_a_grant_member_is_refused() {
    use kr_plugin_catalogue::evidence;

    let mut entry = support::example_entry();
    let requested = entry.capabilities[0].capability;
    builds_here_and_elsewhere(&mut entry);
    entry.qualification = vec![QualificationResult {
        capability_id: evidence::capability_id(requested).expect("an identifier"),
        capability_version: PackageVersion::parse("1.0.0").expect("a valid version"),
        subject: Label::new("ExternalApp 1.4").expect("a valid label"),
        state: CapabilityState::VersionQualified,
        source: EvidenceSource::SignedRecord,
        profile_digest: PayloadDigest::of(b"profile"),
        statement: Summary::new("Qualified against ExternalApp 1.4").expect("a valid statement"),
    }];
    let plain = serde_json::to_value(&entry).expect("serialisable");
    assert_eq!(
        serde_json::from_value::<kr_plugin_sdk::catalogue::IndexEntry>(plain.clone())
            .expect("the records as they are read"),
        entry
    );
    for place in ["qualification", "builds"] {
        for member in ["capabilities", "grant"] {
            let mut altered = plain.clone();
            altered[place][0][member] = serde_json::json!({ "capabilities": ["process.spawn"] });
            let refusal = serde_json::from_value::<kr_plugin_sdk::catalogue::IndexEntry>(altered)
                .expect_err("a member no record carries");
            assert!(
                refusal.to_string().contains("unknown field"),
                "{place} {member}: {refusal}"
            );
        }
    }

    // In a signed generation the same member refuses the whole index.
    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = Generation::build(
        home.path(),
        GenerationSpec {
            edit_entry: Some(builds_here_and_elsewhere),
            edit_index_json: Some(adds_a_grant_to_a_build),
            ..GenerationSpec::default()
        },
    )
    .await;
    let mut catalogue = enrolled(
        home.path(),
        &generation,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .await;
    let refusal = catalogue
        .sync(&repository())
        .await
        .expect_err("an index whose build carries a grant");
    assert_eq!(refusal.code(), ErrorCode::AttachmentIntegrity);
    assert!(refusal.to_string().contains("unknown field"), "{refusal}");
    assert!(catalogue.index(&repository()).is_err(), "nothing activated");

    let control = tempfile::tempdir().expect("a temporary directory");
    let clean = Generation::build(
        control.path(),
        GenerationSpec {
            edit_entry: Some(builds_here_and_elsewhere),
            ..GenerationSpec::default()
        },
    )
    .await;
    let mut catalogue = enrolled(
        control.path(),
        &clean,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .await;
    catalogue
        .sync(&repository())
        .await
        .expect("the same generation without the member");
    assert_eq!(
        catalogue.index(&repository()).expect("activated").entries[0]
            .builds
            .len(),
        2
    );
}

#[test]
fn kr_req_11_18_a_qualification_creates_no_effect_and_raises_no_grant() {
    use kr_plugin_catalogue::evidence;

    let entry = support::example_entry();
    // An installation of the package this entry describes, recorded with what its manifest asks
    // for.
    let installation = Installation {
        plugin_id: entry.plugin_id.clone(),
        publisher_id: entry.publisher_id.clone(),
        plugin_name: entry.plugin_name.clone(),
        version: entry.version.clone(),
        package_digest: entry.manifest_digest,
        enrolment: kr_plugin_catalogue::EnrolmentKey::generate().expect("a key"),
        repository: repository(),
        environment_id: environment(),
        enabled: false,
        pinned: false,
        grant: InstallationGrant::none(),
        requested: entry.capabilities.clone(),
        payloads: entry
            .payloads
            .iter()
            .map(|payload| payload.digest)
            .collect(),
        ceiling: CapabilityCeiling::default_ceiling(),
    };
    let requested = entry.capabilities[0].capability;

    let good = QualificationResult {
        capability_id: evidence::capability_id(requested).expect("an identifier"),
        capability_version: PackageVersion::parse("1.0.0").expect("a valid version"),
        subject: Label::new("ExternalApp 1.4").expect("a valid label"),
        state: CapabilityState::VersionQualified,
        source: EvidenceSource::SignedRecord,
        profile_digest: PayloadDigest::of(b"profile"),
        statement: Summary::new("Qualified against ExternalApp 1.4").expect("a valid statement"),
    };
    let record = evidence::from_qualification(
        &entry,
        &installation,
        &good,
        kr_protocol::ids::CapabilityRevision::new(1),
        TimestampMs::new(1_760_000_000_000),
    )
    .expect("readable");
    assert_eq!(record.state, CapabilityState::VersionQualified);
    assert!(
        !record.state.is_usable(),
        "a signed artifact describes a release, not this host"
    );

    // A capability the package never requested is an effect the artifact would be creating.
    let unrequested = PluginCapability::ALL
        .iter()
        .copied()
        .find(|capability| {
            !entry
                .capabilities
                .iter()
                .any(|r| r.capability == *capability)
        })
        .expect("some capability the example does not request");
    let mut inventing = good.clone();
    inventing.capability_id = evidence::capability_id(unrequested).expect("an identifier");
    assert!(
        evidence::from_qualification(
            &entry,
            &installation,
            &inventing,
            kr_protocol::ids::CapabilityRevision::new(1),
            TimestampMs::new(1_760_000_000_000)
        )
        .is_err()
    );

    // A record outside the effective grant raises nothing: it is refused.
    let nothing: BTreeSet<PluginCapability> = BTreeSet::new();
    assert!(
        evidence::check_grants_nothing(std::slice::from_ref(&record), &nothing, "acme/tool")
            .is_err()
    );
    let granted: BTreeSet<PluginCapability> = [requested].into_iter().collect();
    assert!(evidence::check_grants_nothing(&[record], &granted, "acme/tool").is_ok());

    // And a record for another release never becomes this installation's.
    let mut moved = installation;
    moved.package_digest = PayloadDigest::of(b"another release");
    assert!(
        evidence::from_qualification(
            &entry,
            &moved,
            &good,
            kr_protocol::ids::CapabilityRevision::new(1),
            TimestampMs::new(1_760_000_000_000),
        )
        .is_err()
    );
}

// ---------------------------------------------------------------------------------------------
// The generation the plugins repository actually published
// ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn the_development_generation_verifies_and_is_searchable_offline() {
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/plugins/catalogue/development");
    let home = tempfile::tempdir().expect("a temporary directory");
    // The generation is copied to the internal disk before it is read, so nothing a test starts
    // opens a path on the workspace volume.
    let working = home.path().join("development");
    support::copy_tree(&fixture, &working);

    let mut catalogue = Catalogue::open(&home.path().join("catalogue"), local()).expect("openable");
    let enrolment = Enrolment::new(
        repository(),
        RepositoryKind::Official,
        support::directory_url(&working.join("metadata")),
        support::directory_url(&working.join("targets")),
        std::fs::read(working.join("root.json")).expect("a trust root"),
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .expect("an enrollable repository");
    catalogue.enrol(enrolment, true).expect("adopted");

    let outcome = catalogue
        .sync(&repository())
        .await
        .expect("the published generation verifies");
    assert_eq!(outcome.generation.get(), 1);
    assert_eq!(outcome.entries, 7, "seven packages at 0.1.0");

    let index = catalogue.index(&repository()).expect("activated");
    assert_eq!(
        support::search_len(&index, "codex"),
        1,
        "offline search finds a package by name"
    );

    // One of them installs, with every payload verified against what the index declares.
    let declarative = PluginId::new("kalareach/example-declarative").expect("a valid identifier");
    let entry = index
        .find(&declarative, &version())
        .expect("the example package")
        .clone();
    let installation = catalogue
        .install(
            &repository(),
            environment(),
            &declarative,
            &version(),
            entry.manifest_digest,
            InstallationGrant::none(),
        )
        .await
        .expect("installable under the default ceiling");
    assert_eq!(installation.package_digest, entry.manifest_digest);

    let store = catalogue.store(&repository()).expect("enrolled");
    assert!(complete(&store, entry.manifest_digest));

    // Signed before an entry could name builds, it names none, and it admits with none.
    catalogue
        .set_enabled(environment(), &declarative, true)
        .await
        .expect("enablable");
    let admissions = catalogue
        .admissions(environment(), &[], &this_host())
        .expect("readable");
    assert_eq!(admissions.packages.len(), 1, "{admissions:?}");
    assert!(admissions.packages[0].builds.is_empty());
}

/// Every signed index already written, the plugins repository's development generation and the
/// controller suite's bridge generation among them, reads with no builds and is written again,
/// byte for byte, as it was signed: an entry with no builds is rendered exactly as before the
/// member existed, so none has to be signed again.
#[test]
fn every_committed_index_renders_again_byte_for_byte_with_no_builds() {
    let manifest_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    for fixture in [
        "../../fixtures/plugins/catalogue/development/targets/index.json",
        "../kr-controller/tests/fixtures/bridge-generation/targets/index.json",
    ] {
        let bytes = std::fs::read(manifest_dir.join(fixture)).expect("a committed index");
        let index: kr_plugin_sdk::catalogue::CatalogueIndex =
            serde_json::from_slice(&bytes).expect("it reads");
        assert!(
            index.entries.iter().all(|entry| entry.builds.is_empty()),
            "{fixture}"
        );
        assert_eq!(
            index.canonical_json().expect("it renders").as_bytes(),
            bytes.as_slice(),
            "{fixture} renders again as it was signed"
        );
    }
}

#[test]
fn the_development_fixture_names_the_commit_it_was_copied_from() {
    let readme = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/plugins/catalogue/development/README.md");
    let text = std::fs::read_to_string(readme).expect("the fixture's README");
    assert!(
        text.contains("44084fc058106bca25bfb4f2118cc349187419df"),
        "the fixture names the commit it came from"
    );

    // And the files themselves carry no key material, which is checked by reading them rather
    // than by believing the sentence above that says so.
    let directory = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/plugins/catalogue/development");
    let mut seen = 0usize;
    for path in walk(&directory) {
        seen += 1;
        let bytes = std::fs::read(&path).expect("readable");
        let text = String::from_utf8_lossy(&bytes);
        for marker in [
            "PRIVATE KEY",
            "BEGIN RSA",
            "BEGIN EC PARAMETERS",
            "BEGIN OPENSSH",
        ] {
            assert!(
                !text.contains(marker),
                "{} carries {marker}",
                path.display()
            );
        }
        assert!(
            std::fs::symlink_metadata(&path)
                .expect("readable")
                .file_type()
                .is_file(),
            "{} is not a regular file",
            path.display()
        );
    }
    assert_eq!(seen, 30, "the generation's files and its README");
}

// ---------------------------------------------------------------------------------------------
// Enrolment: the owner's decisions, and a branch that is never update authority
// ---------------------------------------------------------------------------------------------

/// KR-REQ-02.09, the part about trusting a new repository root and enlarging what it may grant:
/// enrolling a root, and widening an enrolment's ceiling, are each refused with
/// `OwnerConfirmationRequired` unless the owner confirmed them, and each goes through with the
/// confirmation.
#[test]
fn kr_req_11_11_a_wider_ceiling_or_a_new_root_is_the_owners_decision() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let mut catalogue = Catalogue::open(&home.path().join("catalogue"), local()).expect("openable");
    let enrolment = Enrolment::new(
        repository(),
        RepositoryKind::Official,
        url("file:///var/lib/kalareach/mirror/metadata/"),
        url("file:///var/lib/kalareach/mirror/targets/"),
        b"a root".to_vec(),
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .expect("enrollable");

    let refusal = catalogue
        .enrol(enrolment.clone(), false)
        .expect_err("unconfirmed");
    assert_eq!(refusal.code(), ErrorCode::OwnerConfirmationRequired);
    catalogue.enrol(enrolment.clone(), true).expect("confirmed");

    let mut wider = enrolment;
    wider.ceiling = CapabilityCeiling::with([PluginCapability::TranscriptTail]);
    let refusal = catalogue
        .update_enrolment(wider.clone(), false)
        .expect_err("a wider ceiling");
    assert_eq!(refusal.code(), ErrorCode::OwnerConfirmationRequired);
    catalogue.update_enrolment(wider, true).expect("confirmed");
}

#[test]
fn a_version_control_branch_is_never_update_authority() {
    for location in [
        "git+https://example.invalid/plugins.git",
        "https://example.invalid/plugins?ref=main",
    ] {
        let refusal = Enrolment::new(
            repository(),
            RepositoryKind::Vendor,
            url(location),
            url("https://example.invalid/targets/"),
            b"a root".to_vec(),
            RepositoryBudgets::defaults(),
            CapabilityCeiling::default_ceiling(),
        )
        .expect_err("a moving reference");
        assert_eq!(refusal.code(), ErrorCode::RepositoryUntrusted);
        assert!(
            refusal.to_string().contains("never update authority"),
            "{location}: {refusal}"
        );
    }
}

#[test]
fn an_independent_root_is_kept_separate_from_the_official_one() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let mut catalogue = Catalogue::open(&home.path().join("catalogue"), local()).expect("openable");
    for (name, root) in [
        ("official", b"official root".as_slice()),
        ("vendor", b"vendor root"),
    ] {
        let enrolment = Enrolment::new(
            RepositoryId::new(name).expect("a valid identifier"),
            RepositoryKind::Vendor,
            url("file:///var/lib/kalareach/mirror/metadata/"),
            url("file:///var/lib/kalareach/mirror/targets/"),
            root.to_vec(),
            RepositoryBudgets::defaults(),
            CapabilityCeiling::default_ceiling(),
        )
        .expect("enrollable");
        catalogue.enrol(enrolment, true).expect("adopted");
    }
    let roots: Vec<PayloadDigest> = catalogue
        .repositories()
        .expect("readable")
        .iter()
        .map(|enrolment| enrolment.root_digest())
        .collect();
    assert_eq!(roots.len(), 2);
    assert_ne!(roots[0], roots[1], "one repository's root is not another's");

    // And a restart finds both, each against the root it adopted.
    let reopened = Catalogue::open(&home.path().join("catalogue"), local()).expect("openable");
    let after: Vec<PayloadDigest> = reopened
        .repositories()
        .expect("readable")
        .iter()
        .map(|enrolment| enrolment.root_digest())
        .collect();
    assert_eq!(roots, after);
}

#[test]
fn every_capability_name_round_trips() {
    for capability in PluginCapability::ALL {
        assert_eq!(
            capability_from_str(capability.as_str()).expect("a known capability"),
            *capability
        );
    }
}

#[test]
fn an_explicit_selection_wins_a_conflict() {
    let index = support::conflicting_index();
    let lookup = MatchIndex::build(&index);
    let found = lookup.candidates(&Observation {
        executable_path: "/usr/local/bin/agent".to_owned(),
        distribution: None,
    });
    assert_eq!(found.len(), 2);
    assert!(matches!(
        kr_plugin_sdk::matching::resolve(found.clone(), None),
        Resolution::Conflict(_)
    ));
    let chosen = index.entries[1].plugin_id.clone();
    match kr_plugin_sdk::matching::resolve(found, Some(&chosen)) {
        Resolution::Selected(candidate) => assert_eq!(candidate.plugin_id, chosen),
        other => panic!("the selection should win: {other:?}"),
    }
}

#[tokio::test]
async fn failed_index_fetch_must_keep_rotated_root() {
    let home = tempfile::tempdir().expect("tempdir");
    let generation = Generation::build(home.path(), GenerationSpec::default()).await;
    let mut catalogue = enrolled(
        home.path(),
        &generation,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .await;
    catalogue.sync(&repository()).await.expect("initial sync");
    let new_root = generation.rotate_root_to_v2(&KeySet::generate()).await;
    std::fs::remove_file(generation.targets_dir().join("index.json")).expect("removed index");
    assert!(catalogue.sync(&repository()).await.is_err());
    let actual: serde_json::Value = serde_json::from_slice(
        &catalogue
            .repository(&repository())
            .expect("readable")
            .expect("enrolled")
            .root,
    )
    .expect("json");
    let expected: serde_json::Value = serde_json::from_slice(&new_root).expect("json");
    assert_eq!(
        actual["signed"]["version"], expected["signed"]["version"],
        "rotation must survive later index failure"
    );
}

#[tokio::test]
async fn failed_timestamp_fetch_must_keep_rotated_root() {
    let home = tempfile::tempdir().expect("tempdir");
    let generation = Generation::build(home.path(), GenerationSpec::default()).await;
    let mut catalogue = enrolled(
        home.path(),
        &generation,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .await;
    catalogue.sync(&repository()).await.expect("initial sync");
    let new_root = generation.rotate_root_to_v2(&KeySet::generate()).await;
    std::fs::remove_file(generation.metadata_dir().join("timestamp.json"))
        .expect("removed timestamp");
    assert!(catalogue.sync(&repository()).await.is_err());
    let actual: serde_json::Value = serde_json::from_slice(
        &catalogue
            .repository(&repository())
            .expect("readable")
            .expect("enrolled")
            .root,
    )
    .expect("json");
    let expected: serde_json::Value = serde_json::from_slice(&new_root).expect("json");
    assert_eq!(
        actual["signed"]["version"], expected["signed"]["version"],
        "rotation during load must survive timestamp failure"
    );
}

#[tokio::test]
async fn failed_index_fetch_must_reject_subsequent_old_keys() {
    let home = tempfile::tempdir().expect("tempdir");
    let generation = Generation::build(home.path(), GenerationSpec::default()).await;
    let mut catalogue = enrolled(
        home.path(),
        &generation,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .await;
    catalogue.sync(&repository()).await.expect("initial sync");
    generation.rotate_root_to_v2(&KeySet::generate()).await;
    std::fs::remove_file(generation.targets_dir().join("index.json")).expect("removed index");
    assert!(catalogue.sync(&repository()).await.is_err());
    generation.rewrite_as(3).await;
    generation.withhold_root_v2();
    assert!(
        catalogue.sync(&repository()).await.is_err(),
        "metadata signed by replaced keys must be refused"
    );
}

/// KR-REQ-25.21: an installed package is identified by its hash, and that hash authorises no other
/// version.
#[tokio::test]
async fn installed_hash_must_not_authorise_another_version() {
    let home = tempfile::tempdir().expect("tempdir");
    let first = Generation::build(home.path(), GenerationSpec::default()).await;
    let mut catalogue = enrolled(
        home.path(),
        &first,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .await;
    catalogue.sync(&repository()).await.expect("sync");
    catalogue
        .install(
            &repository(),
            environment(),
            &plugin(),
            &version(),
            first.manifest_digest(),
            InstallationGrant::none(),
        )
        .await
        .expect("installed");
    catalogue
        .set_enabled(environment(), &plugin(), true)
        .await
        .expect("enabled");
    let second = Generation::build(
        &home.path().join("second"),
        GenerationSpec {
            generation: 2,
            package_version: "0.2.0".to_owned(),
            keys: Some(first.keys()),
            ..GenerationSpec::default()
        },
    )
    .await;
    first.replace_with(&second);
    catalogue.sync(&repository()).await.expect("sync 2");
    let result = catalogue
        .activate_package_scoped(
            &repository(),
            Some(environment()),
            &plugin(),
            &PackageVersion::parse("0.2.0").expect("version"),
            Some(first.manifest_digest()),
            FetchReason::AuthorisedActivation,
        )
        .await;
    assert!(
        result.is_err(),
        "an installed v1 hash authorised v2 fetch: {result:?}"
    );
}

#[tokio::test]
async fn old_installed_package_must_enable_after_index_drops_it() {
    let home = tempfile::tempdir().expect("tempdir");
    let first = Generation::build(home.path(), GenerationSpec::default()).await;
    let mut catalogue = enrolled(
        home.path(),
        &first,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .await;
    catalogue.sync(&repository()).await.expect("sync");
    catalogue
        .install(
            &repository(),
            environment(),
            &plugin(),
            &version(),
            first.manifest_digest(),
            InstallationGrant::none(),
        )
        .await
        .expect("installed");
    let second = Generation::build(
        &home.path().join("second"),
        GenerationSpec {
            generation: 2,
            package_version: "0.2.0".to_owned(),
            keys: Some(first.keys()),
            ..GenerationSpec::default()
        },
    )
    .await;
    first.replace_with(&second);
    catalogue.sync(&repository()).await.expect("sync 2");
    catalogue
        .set_enabled(environment(), &plugin(), true)
        .await
        .expect("verified local v1 must stay usable");
}

/// Every installed operation still answers after the repository is actually unenrolled.
///
/// `catalogue.remove` stops this host trusting a root. It does not uninstall what came from it, so
/// the package stays installed on the hash it was installed at, and enable, pin, grant, capability
/// queries and uninstall all have to keep working with no enrolment behind them.
#[tokio::test]
async fn kr_req_11_09_installed_operations_survive_the_repository_being_removed() {
    let home = tempfile::tempdir().expect("a temporary directory");
    // The package asks for the transcript tail, which only the wider ceiling permits, so what a
    // restart reads back is an effective permission and not only a stored ceiling.
    let generation = Generation::build(
        home.path(),
        GenerationSpec {
            capabilities: vec![
                PluginCapability::MetadataMatch,
                PluginCapability::DeclarativePresentation,
                PluginCapability::BrokerSemanticEvents,
                PluginCapability::TranscriptTail,
            ],
            ..GenerationSpec::default()
        },
    )
    .await;
    // A ceiling wider than the default, so what a restart reads back can be told apart from the
    // narrowest one a repository can have.
    let mut catalogue = enrolled(
        home.path(),
        &generation,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::with([PluginCapability::TranscriptTail]),
    )
    .await;
    catalogue
        .sync(&repository())
        .await
        .expect("a verified generation");
    catalogue
        .install(
            &repository(),
            environment(),
            &plugin(),
            &version(),
            generation.manifest_digest(),
            InstallationGrant::none(),
        )
        .await
        .expect("installable");

    catalogue
        .remove_repository(&repository())
        .expect("the owner stopped trusting this root");
    assert!(
        catalogue
            .repository(&repository())
            .expect("readable")
            .is_none(),
        "the enrolment is gone"
    );

    // What it may do is answered from what the installation recorded, not from an enrolment.
    let decisions = catalogue
        .capabilities(environment(), &plugin())
        .expect("a capability answer without an enrolment");
    assert!(!decisions.is_empty());
    let effective = catalogue
        .effective_capabilities(environment(), &plugin())
        .expect("effective capabilities");
    assert!(effective.contains(&PluginCapability::DeclarativePresentation));
    assert!(
        effective.contains(&PluginCapability::TranscriptTail),
        "the ceiling it was installed under still permits what it asks for: {effective:?}"
    );

    // Enabling reads no metadata: the payloads are in the directory the enrolment left behind.
    let enabled = catalogue
        .set_enabled(environment(), &plugin(), true)
        .await
        .expect("an installed package is enablable without its repository");
    assert!(enabled.enabled);

    let pinned = catalogue
        .pin_package(environment(), &plugin(), Some(generation.manifest_digest()))
        .expect("pinnable without its repository");
    assert!(pinned.pinned);

    // A grant is still held to what the package asked for and what its repository permitted.
    let withdrawn = catalogue
        .set_grant(environment(), &plugin(), InstallationGrant::none())
        .expect("a grant can be withdrawn without its repository");
    assert!(withdrawn.grant.capabilities().is_empty());
    let refused = catalogue.set_grant(
        environment(),
        &plugin(),
        InstallationGrant::with([PluginCapability::FilesystemRead]),
    );
    assert!(
        matches!(refused, Err(CatalogueError::GrantRequired { .. })),
        "the recorded ceiling still decides: {refused:?}"
    );

    // And what a restart reads back says the same thing, from the ceiling it recorded rather than
    // from the default one: the repository is gone and the wider ceiling it had is still here.
    let reopened = Catalogue::open(&home.path().join("catalogue"), local()).expect("reopens");
    let effective = reopened
        .effective_capabilities(environment(), &plugin())
        .expect("effective capabilities after a restart");
    assert!(!effective.contains(&PluginCapability::FilesystemRead));
    assert!(
        effective.contains(&PluginCapability::TranscriptTail),
        "and so does a restart, with no enrolment behind it: {effective:?}"
    );
    let installed = reopened
        .installation(environment(), &plugin())
        .expect("readable")
        .expect("still installed after a restart");
    assert!(
        installed.ceiling.permits(PluginCapability::TranscriptTail),
        "the wider ceiling this package was installed under survives the restart"
    );
    assert!(!installed.ceiling.permits(PluginCapability::FilesystemRead));

    let affected = catalogue
        .uninstall(environment(), &plugin())
        .expect("uninstallable without its repository");
    assert_eq!(affected, None, "nobody counted what held it");
}

// ---------------------------------------------------------------------------------------------
// Trust progress: a private copy for every verification, and a checkpoint only a verified load moves
// ---------------------------------------------------------------------------------------------

/// Every file of the accepted trust checkpoint, with its bytes.
fn checkpoint_of(catalogue: &Catalogue) -> std::collections::BTreeMap<String, Vec<u8>> {
    let directory = catalogue
        .store(&repository())
        .expect("enrolled")
        .datastore();
    std::fs::read_dir(&directory)
        .expect("a checkpoint")
        .flatten()
        .filter(|entry| entry.path().is_file())
        .map(|entry| {
            (
                entry.file_name().to_string_lossy().into_owned(),
                std::fs::read(entry.path()).expect("readable"),
            )
        })
        .collect()
}

/// Lower role versions under new keys are accepted after the sync that reached the new root failed
/// and the host restarted.
///
/// A root that changes the timestamp and snapshot keys lets those roles start again from lower
/// versions. The sync here keeps the new root and then fails at its index, so the next sync starts
/// from the new root. The floors the old keys set no longer apply: the client applies a stored
/// floor only where it still verifies under the current root, and the reset recorded with the kept
/// root drops the floors from the working copy for a key change the client would otherwise not see.
/// A second floor of this host's own, compared whatever the keys, refuses these versions.
///
/// KR-REQ-11.07, a root rotation through the qualified client: metadata whose timestamp and
/// snapshot are at versions below the ones the old keys reached verifies under the rotated root,
/// and the newer generation is accepted, after the sync that kept the rotated root failed and the
/// catalogue was opened again.
#[tokio::test]
async fn lower_role_versions_under_new_keys_are_accepted_after_a_failed_sync_and_a_restart() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = Generation::build(
        home.path(),
        GenerationSpec {
            generation: 5,
            ..GenerationSpec::default()
        },
    )
    .await;
    let mut catalogue = enrolled(
        home.path(),
        &generation,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .await;
    catalogue
        .sync(&repository())
        .await
        .expect("generation five, every role at version five");

    // New keys for every role, every role's metadata at version two, and a newer generation.
    let new_root = generation
        .rotate_root_to_v2_publishing(&KeySet::generate(), 6)
        .await;
    let index = generation.targets_dir().join("index.json");
    let published = std::fs::read(&index).expect("an index");
    std::fs::remove_file(&index).expect("removable");
    assert!(
        catalogue.sync(&repository()).await.is_err(),
        "the index is missing"
    );
    let kept: serde_json::Value = serde_json::from_slice(
        &catalogue
            .repository(&repository())
            .expect("readable")
            .expect("enrolled")
            .root,
    )
    .expect("json");
    let rotated: serde_json::Value = serde_json::from_slice(&new_root).expect("json");
    assert_eq!(kept["signed"]["version"], rotated["signed"]["version"]);

    // A restart in between changes nothing: the reset is kept with the root.
    drop(catalogue);
    let mut catalogue = Catalogue::open(&home.path().join("catalogue"), local()).expect("reopens");
    std::fs::write(&index, &published).expect("writable");
    let outcome = catalogue
        .sync(&repository())
        .await
        .expect("lower versions under the new keys are accepted");
    assert_eq!(outcome.generation.get(), 6);
}

/// A verification that fails, is interrupted or is refused at its commit leaves the accepted
/// trust checkpoint exactly as it was, and one that verifies replaces it.
///
/// The client works in a private copy. The accepted checkpoint changes only through its own
/// commit, under the admission, after the metadata verified.
#[tokio::test]
async fn a_verification_that_does_not_finish_leaves_the_accepted_checkpoint_as_it_was() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = Generation::build(home.path(), GenerationSpec::default()).await;
    let mut catalogue = enrolled(
        home.path(),
        &generation,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .await;
    catalogue
        .sync(&repository())
        .await
        .expect("a first generation");
    let accepted = checkpoint_of(&catalogue);
    assert!(
        accepted.contains_key("timestamp.json"),
        "{:?}",
        accepted.keys()
    );
    generation.rewrite_as(2).await;

    // Refused at its commit: the metadata verified, and none of it was accepted.
    let withdrawn = WithdrawnAtCommit::default();
    let refused = catalogue
        .sync_with(&repository(), &mut Change::new(&withdrawn))
        .await;
    assert!(
        matches!(refused, Err(CatalogueError::PermissionDenied { .. })),
        "{refused:?}"
    );
    assert_eq!(checkpoint_of(&catalogue), accepted, "refused at the commit");

    // Interrupted part way through the metadata.
    catalogue.set_transport(Arc::new(Damaging {
        suffix: "snapshot.json",
        damage: Damage::DropsPartWay,
    }));
    assert!(catalogue.sync(&repository()).await.is_err());
    assert_eq!(checkpoint_of(&catalogue), accepted, "interrupted");

    // Verified: the checkpoint is the new metadata, and no working copy is left behind.
    catalogue.set_transport(Arc::new(tough::FilesystemTransport));
    catalogue
        .sync(&repository())
        .await
        .expect("the second generation");
    assert_ne!(checkpoint_of(&catalogue), accepted);
    let staging = catalogue
        .store(&repository())
        .expect("enrolled")
        .datastore()
        .with_file_name("staging");
    assert_eq!(
        std::fs::read_dir(&staging).expect("readable").count(),
        0,
        "no working copy is left in staging"
    );
}

/// How long [`Slow`] takes over each package file.
const MIRROR_PACE: std::time::Duration = std::time::Duration::from_millis(300);

/// Reads the local repository and takes its time over every package file, so time passes while a
/// mirror fetches.
#[derive(Clone, Debug)]
struct Slow {
    absent: Option<&'static str>,
    called: Arc<std::sync::Mutex<Vec<jiff::Timestamp>>>,
}

#[tough::async_trait]
impl tough::Transport for Slow {
    async fn fetch(&self, url: url::Url) -> Result<tough::TransportStream, tough::TransportError> {
        if url.path().contains("/packages/") {
            self.called
                .lock()
                .expect("the list")
                .push(jiff::Timestamp::now());
            tokio::time::sleep(MIRROR_PACE).await;
            if self
                .absent
                .is_some_and(|suffix| url.path().ends_with(suffix))
            {
                return Err(tough::TransportError::new(
                    tough::TransportErrorKind::FileNotFound,
                    url,
                ));
            }
        }
        tough::FilesystemTransport.fetch(url).await
    }
}

/// The latest time the client saw while a mirror fetched is kept in the accepted checkpoint,
/// whether the mirror finished or not.
///
/// The client refuses a clock set back behind the latest time it knows, and it moves that time on
/// every time it reads a target. The checkpoint is published before the mirror starts, so the
/// times the mirror saw are kept by a commit of their own; without it the accepted time would be
/// the one from before the mirror, and a clock set back to a time in between would pass.
#[tokio::test]
async fn the_time_a_mirror_saw_is_kept_with_the_trust_checkpoint() {
    for absent in [None, Some("presentation.json")] {
        let home = tempfile::tempdir().expect("a temporary directory");
        let generation = Generation::build(home.path(), GenerationSpec::default()).await;
        let mut budgets = RepositoryBudgets::defaults();
        budgets.full_offline_mirror = true;
        let mut catalogue = enrolled(
            home.path(),
            &generation,
            budgets,
            CapabilityCeiling::default_ceiling(),
        )
        .await;
        let slow = Slow {
            absent,
            called: Arc::default(),
        };
        catalogue.set_transport(Arc::new(slow.clone()));
        let outcome = catalogue.sync(&repository()).await;
        assert_eq!(outcome.is_ok(), absent.is_none(), "{absent:?}: {outcome:?}");
        // The client reads its clock just before it asks for each file, and the transport takes
        // its time over each file it is asked for. So the time the client read for the last file
        // is later than the moment the file before it was asked for, and an earlier time is not.
        let asked = slow.called.lock().expect("the list").clone();
        assert!(
            asked.len() >= 2,
            "{absent:?}: the mirror asked for {} files, and the last two tell its times apart",
            asked.len()
        );
        let before_last = asked[asked.len() - 2];
        let kept: jiff::Timestamp = serde_json::from_slice(
            &std::fs::read(
                catalogue
                    .store(&repository())
                    .expect("enrolled")
                    .datastore()
                    .join("latest_known_time.json"),
            )
            .expect("a time checkpoint"),
        )
        .expect("a time");
        assert!(
            kept > before_last,
            "{absent:?}: the kept time {kept} is not later than the moment the file before the \
             last was asked for, {before_last}"
        );
    }
}

// ---------------------------------------------------------------------------------------------
// What is installed is the package this host checked, fetched as its accepted generation named it
// ---------------------------------------------------------------------------------------------

/// Reads the local repository and keeps the location of every fetch.
#[derive(Clone, Debug, Default)]
struct Watched {
    fetched: Arc<std::sync::Mutex<Vec<url::Url>>>,
}

#[tough::async_trait]
impl tough::Transport for Watched {
    async fn fetch(&self, url: url::Url) -> Result<tough::TransportStream, tough::TransportError> {
        self.fetched.lock().expect("the list").push(url.clone());
        tough::FilesystemTransport.fetch(url).await
    }
}

/// The location kept for each target of an accepted generation is the one the client fetches it
/// from.
///
/// Both snapshot modes; targets published through two levels of delegation; a targets location
/// given with and without its trailing slash; names the location encodes; and a name that leaves
/// the location. For every target the metadata pins, the rule this host keeps locations by gives
/// the URL the client asks its transport for, and refuses exactly where the client refuses.
#[tokio::test]
async fn kr_req_11_05_the_kept_location_of_every_target_is_where_the_client_fetches_it() {
    for consistent_snapshot in [false, true] {
        for trailing_slash in [true, false] {
            let home = tempfile::tempdir().expect("a temporary directory");
            let generation = Generation::build(
                home.path(),
                GenerationSpec {
                    consistent_snapshot,
                    nested_delegation: true,
                    extra_targets: vec![
                        ("extra/a name.json".to_owned(), b"spaced".to_vec()),
                        (
                            "extra/\u{fc}n\u{ef}code.json".to_owned(),
                            b"encoded".to_vec(),
                        ),
                        ("/outside.json".to_owned(), b"outside".to_vec()),
                    ],
                    ..GenerationSpec::default()
                },
            )
            .await;
            let targets_url = if trailing_slash {
                generation.targets_url()
            } else {
                url::Url::parse(generation.targets_url().as_str().trim_end_matches('/'))
                    .expect("a location")
            };
            let watched = Watched::default();
            let root = generation.root_bytes();
            let repository =
                tough::RepositoryLoader::new(&root, generation.metadata_url(), targets_url.clone())
                    .transport(watched.clone())
                    .load()
                    .await
                    .expect("the client loads the generation");
            let case = format!("consistent {consistent_snapshot}, trailing slash {trailing_slash}");
            let (mut compared, mut refused) = (0, 0);
            for (name, target) in repository.all_targets() {
                let digest = PayloadDigest::from_bytes(
                    target
                        .hashes
                        .sha256
                        .as_ref()
                        .try_into()
                        .expect("a SHA-256 digest"),
                );
                let kept = kr_plugin_catalogue::trust::target_location(
                    &targets_url,
                    consistent_snapshot,
                    name.raw(),
                    digest,
                );
                let before = watched.fetched.lock().expect("the list").len();
                let read = repository.read_target(name).await;
                let fetched: Vec<url::Url> =
                    watched.fetched.lock().expect("the list")[before..].to_vec();
                match (kept, read) {
                    (Ok(location), Ok(Some(stream))) => {
                        use tough::IntoVec as _;
                        stream.into_vec().await.unwrap_or_else(|error| {
                            panic!("{case}: {} did not read: {error}", name.raw())
                        });
                        assert_eq!(fetched, vec![location], "{case}: {}", name.raw());
                        compared += 1;
                    }
                    (Err(_), Err(_)) => {
                        assert!(fetched.is_empty(), "{case}: {} was fetched", name.raw());
                        refused += 1;
                    }
                    (kept, read) => panic!(
                        "{case}: {} is kept as {:?} and the client {}",
                        name.raw(),
                        kept.map(|location| location.to_string()),
                        match read {
                            Ok(Some(_)) => "fetches it".to_owned(),
                            Ok(None) => "has no such target".to_owned(),
                            Err(error) => format!("refuses it: {error}"),
                        }
                    ),
                }
            }
            // The index, the package's two files and the extra targets, the one that leaves the
            // location refused by both without consistent snapshots and fetched inside it with them.
            assert_eq!(compared + refused, 6, "{case}");
            assert_eq!(refused, usize::from(!consistent_snapshot), "{case}");
        }
    }
}

/// A generation this host accepted stays installable after the repository publishes a newer one,
/// and installing from it reads no metadata at all.
///
/// The payloads are fetched as the accepted generation named them, from where it said they are.
/// Reading the current metadata instead would find generation 2 and refuse, which would make an
/// accepted, or pinned, generation uninstallable while its exact bytes are still there.
#[tokio::test]
async fn an_accepted_generation_stays_installable_after_the_repository_moves_on() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let first = Generation::build(home.path(), GenerationSpec::default()).await;
    let mut catalogue = enrolled(
        home.path(),
        &first,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .await;
    catalogue
        .sync(&repository())
        .await
        .expect("the first generation");
    drop(catalogue);

    // The repository moves on to generation 2, and the first generation's package files are still
    // where it named them.
    let second = Generation::build(
        &home.path().join("second"),
        GenerationSpec {
            generation: 2,
            package_version: "0.2.0".to_owned(),
            keys: Some(first.keys()),
            ..GenerationSpec::default()
        },
    )
    .await;
    support::copy_tree(&second.metadata_dir(), &first.metadata_dir());
    support::copy_tree(&second.targets_dir(), &first.targets_dir());

    let mut catalogue = Catalogue::open(&home.path().join("catalogue"), local()).expect("reopens");
    let watched = Watched::default();
    catalogue.set_transport(Arc::new(watched.clone()));
    let installation = catalogue
        .install(
            &repository(),
            environment(),
            &plugin(),
            &version(),
            first.manifest_digest(),
            InstallationGrant::none(),
        )
        .await
        .expect("installable from the generation this host accepted");
    assert_eq!(installation.package_digest, first.manifest_digest());

    let fetched = watched.fetched.lock().expect("the list").clone();
    let metadata = first.metadata_url();
    assert!(!fetched.is_empty(), "the payloads were fetched");
    assert!(
        fetched
            .iter()
            .all(|url| !url.as_str().starts_with(metadata.as_str())),
        "no metadata was read: {fetched:?}"
    );
}

/// One change an index can make to what it says about a package.
type EntryEdit = fn(&mut kr_plugin_sdk::catalogue::IndexEntry);

fn one_capability_fewer(entry: &mut kr_plugin_sdk::catalogue::IndexEntry) {
    entry.capabilities.pop();
}

fn no_match_rules(entry: &mut kr_plugin_sdk::catalogue::IndexEntry) {
    entry.match_rules.clear();
}

fn no_platforms(entry: &mut kr_plugin_sdk::catalogue::IndexEntry) {
    entry.platforms.clear();
}

fn the_other_component_answer(entry: &mut kr_plugin_sdk::catalogue::IndexEntry) {
    entry.has_component = !entry.has_component;
}

fn another_sdk_range(entry: &mut kr_plugin_sdk::catalogue::IndexEntry) {
    entry.sdk_range =
        kr_plugin_sdk::version::VersionRange::parse(">=0.0.1, <0.0.2").expect("a version range");
}

fn another_wit_range(entry: &mut kr_plugin_sdk::catalogue::IndexEntry) {
    entry.wit_range =
        kr_plugin_sdk::version::VersionRange::parse(">=0.0.1, <0.0.2").expect("a version range");
}

/// A package already here is installed only when the entry that names it agrees with its manifest.
///
/// A later signed index can say something about a hash that the manifest the hash names does not.
/// The package is reused without a fetch, and what is installed is read from its own manifest, so
/// the disagreement is refused rather than installed under the index's version of it.
/// KR-REQ-18.06: the SDK and WIT ranges and the platforms an entry declares are the manifest's, or
/// the entry is not what a host admits from.
#[tokio::test]
async fn a_package_already_here_is_installed_only_when_its_entry_agrees_with_its_manifest() {
    let edits: [(&str, EntryEdit); 6] = [
        ("requested capabilities", one_capability_fewer),
        ("match rules", no_match_rules),
        ("platform support", no_platforms),
        ("SDK and WIT ranges", another_sdk_range),
        ("SDK and WIT ranges", another_wit_range),
        ("component", the_other_component_answer),
    ];
    for (field, edit) in edits {
        let home = tempfile::tempdir().expect("a temporary directory");
        let first = Generation::build(home.path(), GenerationSpec::default()).await;
        let mut catalogue = enrolled(
            home.path(),
            &first,
            RepositoryBudgets::defaults(),
            CapabilityCeiling::default_ceiling(),
        )
        .await;
        catalogue.sync(&repository()).await.expect("a generation");
        catalogue
            .install(
                &repository(),
                environment(),
                &plugin(),
                &version(),
                first.manifest_digest(),
                InstallationGrant::none(),
            )
            .await
            .expect("installable");

        let second = Generation::build(
            &home.path().join("second"),
            GenerationSpec {
                generation: 2,
                keys: Some(first.keys()),
                edit_entry: Some(edit),
                ..GenerationSpec::default()
            },
        )
        .await;
        assert_eq!(second.manifest_digest(), first.manifest_digest());
        first.replace_with(&second);
        catalogue
            .sync(&repository())
            .await
            .expect("the index verifies; it only disagrees with the manifest");

        let elsewhere = EnvironmentId::new(kr_ipc::new_uuid());
        let refusal = catalogue
            .install(
                &repository(),
                elsewhere,
                &plugin(),
                &version(),
                first.manifest_digest(),
                InstallationGrant::none(),
            )
            .await
            .expect_err("the entry disagrees with the manifest its hash names");
        assert!(
            matches!(refusal, CatalogueError::Integrity { .. })
                && refusal.to_string().contains(field),
            "{field}: {refusal}"
        );
        assert!(
            catalogue
                .installation(elsewhere, &plugin())
                .expect("readable")
                .is_none(),
            "{field}: nothing was installed"
        );
    }
}

/// A package whose files were removed or altered is fetched and checked again before it is
/// enabled, and one that cannot be fetched again is refused.
///
/// The directory's name is not the package. Enabling asks whether every file the manifest declares
/// is here in the bytes declared, and repairs what is not from the generation the package was
/// installed from; with the repository gone there is nothing to repair from, and the refusal says
/// so.
#[tokio::test]
async fn a_package_that_lost_or_changed_a_file_is_repaired_before_it_is_enabled() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = Generation::build(home.path(), GenerationSpec::default()).await;
    let mut catalogue = installed_catalogue(home.path(), &generation).await;
    let store = catalogue.store(&repository()).expect("enrolled");
    let package = store.package_dir(generation.manifest_digest());
    let presentation = package.join(kr_plugin_sdk::package::PRESENTATION_FILE);

    for damage in ["removed", "altered"] {
        if damage == "removed" {
            std::fs::remove_file(&presentation).expect("removable");
        } else {
            std::fs::write(&presentation, b"not the declared bytes").expect("writable");
        }
        assert!(!complete(&store, generation.manifest_digest()), "{damage}");
        catalogue
            .set_enabled(environment(), &plugin(), true)
            .await
            .expect("repaired from the accepted generation and enabled");
        assert!(
            complete(&store, generation.manifest_digest()),
            "{damage}: the package is whole again"
        );
        catalogue
            .set_enabled(environment(), &plugin(), false)
            .await
            .expect("disabled");
    }

    // With the repository removed, there is nothing to fetch it again from.
    catalogue
        .remove_repository(&repository())
        .expect("the owner stopped trusting this root");
    std::fs::write(&presentation, b"not the declared bytes").expect("writable");
    let refusal = catalogue
        .set_enabled(environment(), &plugin(), true)
        .await
        .expect_err("an altered package with nothing to repair it from");
    assert!(
        matches!(refusal, CatalogueError::UnavailableOffline { .. }),
        "{refusal}"
    );
    assert!(
        !catalogue
            .installation(environment(), &plugin())
            .expect("readable")
            .expect("still installed")
            .enabled
    );
}

/// Admissions hold every package to the package limits in force: an enabled installation whose
/// package is past one is left out of what new bindings may use, named by that limit, and admitted
/// again within the limits.
#[tokio::test]
async fn a_package_past_a_limit_in_force_is_not_admitted_and_is_named_by_it() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = Generation::build(home.path(), GenerationSpec::default()).await;
    let mut catalogue = installed_catalogue(home.path(), &generation).await;
    catalogue
        .set_enabled(environment(), &plugin(), true)
        .await
        .expect("enabled");
    let admitted = |catalogue: &Catalogue| {
        catalogue
            .admissions(environment(), &[], &this_host())
            .expect("readable")
    };
    assert!(
        admitted(&catalogue)
            .packages
            .iter()
            .any(|package| package.plugin_id == plugin())
    );

    catalogue.limits_in_force().put(Limits {
        package: PackageLimits {
            package_bytes: 1,
            ..PackageLimits::format()
        },
        ..Limits::default()
    });
    let admissions = admitted(&catalogue);
    assert!(admissions.packages.is_empty(), "{admissions:?}");
    let left = admissions
        .not_admitted
        .iter()
        .find(|left| left.plugin_id == plugin())
        .expect("left out with its reason");
    assert!(left.detail().contains("package_bytes"), "{}", left.detail());

    catalogue.limits_in_force().put(Limits {
        package: PackageLimits::format(),
        ..Limits::default()
    });
    assert!(
        admitted(&catalogue)
            .packages
            .iter()
            .any(|package| package.plugin_id == plugin())
    );
}

/// A package whose repository was removed is held to the package limits in force when it is
/// enabled, as a package enabled through its repository is: past `package_bytes`, `object_count`
/// or `expanded_pack_bytes` it is refused by that name and stays disabled, and within the limits
/// it is enabled.
#[tokio::test]
async fn a_package_whose_repository_was_removed_is_held_to_the_limits_in_force_when_enabled() {
    let format = PackageLimits::format();
    for (resource, limits) in [
        (
            Resource::PackageBytes,
            PackageLimits {
                package_bytes: 1,
                ..format
            },
        ),
        (
            Resource::PackageFiles,
            PackageLimits {
                object_count: 1,
                ..format
            },
        ),
        (
            Resource::ExpandedPackBytes,
            PackageLimits {
                expanded_pack_bytes: 1,
                ..format
            },
        ),
    ] {
        let home = tempfile::tempdir().expect("a temporary directory");
        let generation = Generation::build(home.path(), GenerationSpec::default()).await;
        let mut catalogue = installed_catalogue(home.path(), &generation).await;
        catalogue
            .remove_repository(&repository())
            .expect("the owner stopped trusting this root");
        catalogue.limits_in_force().put(Limits {
            package: limits,
            ..Limits::default()
        });
        let refusal = catalogue
            .set_enabled(environment(), &plugin(), true)
            .await
            .expect_err("a package past a limit in force");
        assert!(
            matches!(&refusal, CatalogueError::ResourceLimit(limit) if limit.resource == resource),
            "{resource}: {refusal}"
        );
        assert!(
            refusal.to_string().contains(resource.as_str()),
            "{resource}: {refusal}"
        );
        assert!(
            !catalogue
                .installation(environment(), &plugin())
                .expect("readable")
                .expect("still installed")
                .enabled,
            "{resource}: still disabled"
        );

        catalogue.limits_in_force().put(Limits {
            package: format,
            ..Limits::default()
        });
        let enabled = catalogue
            .set_enabled(environment(), &plugin(), true)
            .await
            .expect("within the limits it is enabled");
        assert!(enabled.enabled, "{resource}");
    }
}

/// A package whose repository was removed is held to the package check when it is enabled, as a
/// package enabled through its repository is: a package that every declared file is whole in, and
/// that the check refuses for another reason, stays disabled and the refusal has the check's own
/// words.
#[tokio::test]
async fn a_package_whose_repository_was_removed_is_held_to_the_package_check_when_enabled() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = Generation::build(home.path(), GenerationSpec::default()).await;
    let mut catalogue = installed_catalogue(home.path(), &generation).await;
    let store = catalogue.store(&repository()).expect("enrolled");
    std::fs::write(
        store
            .package_dir(generation.manifest_digest())
            .join("undeclared.bin"),
        b"a file the manifest does not declare",
    )
    .expect("writes");
    assert!(complete(&store, generation.manifest_digest()));
    catalogue
        .remove_repository(&repository())
        .expect("the owner stopped trusting this root");

    let refusal = catalogue
        .set_enabled(environment(), &plugin(), true)
        .await
        .expect_err("the package check refuses the package");
    let CatalogueError::UnsafePackage { detail } = &refusal else {
        panic!("{refusal:?}");
    };
    assert!(detail.contains("undeclared.bin"), "{detail}");
    assert!(
        !catalogue
            .installation(environment(), &plugin())
            .expect("readable")
            .expect("still installed")
            .enabled
    );
}

// ---------------------------------------------------------------------------------------------
// One owner for the catalogue's records, and the admission asked where a change becomes durable
// ---------------------------------------------------------------------------------------------

/// An authority that admits every early check and refuses at the commit, as an admission
/// withdrawn while the change waited for a lock or a download does.
#[derive(Debug, Default)]
struct WithdrawnAtCommit {
    commits: std::sync::atomic::AtomicUsize,
}

impl Authority for WithdrawnAtCommit {
    fn check(&self) -> CatalogueResult<()> {
        Ok(())
    }

    fn commit(
        &self,
        _effect: &Effect,
        _commit: &mut dyn FnMut() -> CatalogueResult<()>,
    ) -> CatalogueResult<()> {
        self.commits
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Err(CatalogueError::PermissionDenied {
            detail: "the authority behind this action was withdrawn".to_owned(),
        })
    }

    fn owner_confirmed(&self) -> bool {
        true
    }
}

/// An authority whose commit runs the change and then cannot confirm its own order.
#[derive(Debug, Default)]
struct FailsAfterCommit;

impl Authority for FailsAfterCommit {
    fn check(&self) -> CatalogueResult<()> {
        Ok(())
    }

    fn commit(
        &self,
        _effect: &Effect,
        commit: &mut dyn FnMut() -> CatalogueResult<()>,
    ) -> CatalogueResult<()> {
        commit()?;
        Err(CatalogueError::StorageUnavailable {
            detail: "the order the change ran under could not be released".to_owned(),
        })
    }

    fn owner_confirmed(&self) -> bool {
        true
    }
}

/// Enrols, synchronises and installs the example package, returning the catalogue.
async fn installed_catalogue(home: &std::path::Path, generation: &Generation) -> Catalogue {
    let mut catalogue = enrolled(
        home,
        generation,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .await;
    catalogue.sync(&repository()).await.expect("a generation");
    catalogue
        .install(
            &repository(),
            environment(),
            &plugin(),
            &version(),
            generation.manifest_digest(),
            InstallationGrant::none(),
        )
        .await
        .expect("installable");
    catalogue
}

/// A change refused at its commit changes nothing, in memory or on disk.
///
/// The admission is asked again where the change becomes durable, because everything between the
/// first check and the commit can wait: for the repository's lock, for a download, for the disk.
/// Every kind of change is refused there: the repository's, the installation's, and a sync's.
#[tokio::test]
async fn a_change_refused_at_its_commit_changes_nothing() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = Generation::build(home.path(), GenerationSpec::default()).await;
    let mut catalogue = installed_catalogue(home.path(), &generation).await;
    let withdrawn = WithdrawnAtCommit::default();

    let pin = catalogue.pin_with(
        &repository(),
        Some(RepositoryGeneration::new(1)),
        &mut Change::new(&withdrawn),
    );
    assert!(
        matches!(pin, Err(CatalogueError::PermissionDenied { .. })),
        "{pin:?}"
    );
    let removal = catalogue.remove_repository_with(&repository(), &mut Change::new(&withdrawn));
    assert!(
        matches!(removal, Err(CatalogueError::PermissionDenied { .. })),
        "{removal:?}"
    );
    let grant = catalogue.pin_package_with(
        environment(),
        &plugin(),
        Some(generation.manifest_digest()),
        &mut Change::new(&withdrawn),
    );
    assert!(
        matches!(grant, Err(CatalogueError::PermissionDenied { .. })),
        "{grant:?}"
    );
    let enable = catalogue
        .set_enabled_with(environment(), &plugin(), true, &mut Change::new(&withdrawn))
        .await;
    assert!(
        matches!(enable, Err(CatalogueError::PermissionDenied { .. })),
        "{enable:?}"
    );
    let uninstall =
        catalogue.uninstall_with(environment(), &plugin(), None, &mut Change::new(&withdrawn));
    assert!(
        matches!(uninstall, Err(CatalogueError::PermissionDenied { .. })),
        "{uninstall:?}"
    );
    assert!(
        withdrawn.commits.load(std::sync::atomic::Ordering::SeqCst) >= 5,
        "every change asked at its commit"
    );

    for catalogue in [
        &catalogue,
        &Catalogue::open(&home.path().join("catalogue"), local()).expect("reopens"),
    ] {
        let enrolment = catalogue
            .repository(&repository())
            .expect("readable")
            .expect("still enrolled");
        assert_eq!(enrolment.pinned_generation, None);
        let installation = catalogue
            .installation(environment(), &plugin())
            .expect("readable")
            .expect("still installed");
        assert!(!installation.pinned);
        assert!(!installation.enabled);
    }
}

/// A sync and an installation refused at their commit publish nothing: no generation, no cached
/// payload and no package directory.
#[tokio::test]
async fn a_sync_and_an_install_refused_at_their_commit_leave_no_trace_on_disk() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = Generation::build(home.path(), GenerationSpec::default()).await;
    let mut catalogue = enrolled(
        home.path(),
        &generation,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .await;
    let withdrawn = WithdrawnAtCommit::default();

    let sync = catalogue
        .sync_with(&repository(), &mut Change::new(&withdrawn))
        .await;
    assert!(
        matches!(sync, Err(CatalogueError::PermissionDenied { .. })),
        "{sync:?}"
    );
    assert_eq!(catalogue.active(&repository()).expect("enrolled"), None);

    catalogue.sync(&repository()).await.expect("a generation");
    let store = catalogue.store(&repository()).expect("enrolled");
    let cached_before = store.cached_payloads().expect("readable");
    let install = catalogue
        .install_with(
            &repository(),
            environment(),
            &plugin(),
            &version(),
            generation.manifest_digest(),
            InstallationGrant::none(),
            None,
            &mut Change::new(&withdrawn),
        )
        .await;
    assert!(
        matches!(install, Err(CatalogueError::PermissionDenied { .. })),
        "{install:?}"
    );
    assert_eq!(
        store.cached_payloads().expect("readable"),
        cached_before,
        "no payload was cached under a withdrawn admission"
    );
    assert!(absent(&store, generation.manifest_digest()));
    assert!(
        catalogue
            .installation(environment(), &plugin())
            .expect("readable")
            .is_none()
    );
}

/// A change that committed under an authority that then failed is an unknown outcome, never a
/// refusal, and what every reader sees afterwards is the change.
///
/// The records are the only copy of the state, so there is no second copy in memory to disagree
/// with them: this catalogue and a reopened one read the same thing.
#[tokio::test]
async fn a_change_that_committed_under_a_failing_authority_is_uncertain_and_is_what_readers_see() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = Generation::build(home.path(), GenerationSpec::default()).await;
    let mut catalogue = installed_catalogue(home.path(), &generation).await;

    let pin = catalogue.pin_with(
        &repository(),
        Some(RepositoryGeneration::new(1)),
        &mut Change::new(&FailsAfterCommit),
    );
    assert!(
        matches!(pin, Err(CatalogueError::PublicationUncertain { .. })),
        "{pin:?}"
    );
    assert_eq!(
        pin.expect_err("uncertain").code(),
        ErrorCode::OutcomeUnknown
    );
    let enabled = catalogue
        .set_enabled_with(
            environment(),
            &plugin(),
            true,
            &mut Change::new(&FailsAfterCommit),
        )
        .await;
    assert!(
        matches!(enabled, Err(CatalogueError::PublicationUncertain { .. })),
        "{enabled:?}"
    );

    for catalogue in [
        &catalogue,
        &Catalogue::open(&home.path().join("catalogue"), local()).expect("reopens"),
    ] {
        assert_eq!(
            catalogue
                .repository(&repository())
                .expect("readable")
                .expect("enrolled")
                .pinned_generation,
            Some(RepositoryGeneration::new(1))
        );
        assert!(
            catalogue
                .installation(environment(), &plugin())
                .expect("readable")
                .expect("installed")
                .enabled
        );
    }
}

/// Two catalogues on one directory lose nothing of each other's.
///
/// Each change reads what it changes inside its own transaction and changes rows rather than
/// writing back a copy of everything it read earlier, so a catalogue opened before another one's
/// change does not undo that change with its own.
#[tokio::test]
async fn two_catalogues_on_one_directory_lose_nothing_of_each_other() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = Generation::build(home.path(), GenerationSpec::default()).await;
    let mut first = installed_catalogue(home.path(), &generation).await;
    let mut second =
        Catalogue::open(&home.path().join("catalogue"), local()).expect("a second catalogue");

    // Each installs into its own environment and changes its own installation, interleaved.
    let elsewhere = EnvironmentId::new(Uuid::from_bytes([2; 16]));
    second
        .install(
            &repository(),
            elsewhere,
            &plugin(),
            &version(),
            generation.manifest_digest(),
            InstallationGrant::none(),
        )
        .await
        .expect("installable from the second catalogue");
    first
        .pin_package(environment(), &plugin(), Some(generation.manifest_digest()))
        .expect("pinned by the first");
    second
        .set_enabled(elsewhere, &plugin(), true)
        .await
        .expect("enabled by the second");
    first
        .pin(&repository(), Some(RepositoryGeneration::new(1)))
        .expect("the repository pinned by the first");

    let reopened = Catalogue::open(&home.path().join("catalogue"), local()).expect("reopens");
    let here = reopened
        .installation(environment(), &plugin())
        .expect("readable")
        .expect("installed here");
    let there = reopened
        .installation(elsewhere, &plugin())
        .expect("readable")
        .expect("installed there");
    assert!(
        here.pinned,
        "the first catalogue's pin survives the second's changes"
    );
    assert!(
        there.enabled,
        "the second catalogue's enable survives the first's changes"
    );
    assert_eq!(
        reopened
            .repository(&repository())
            .expect("readable")
            .expect("enrolled")
            .pinned_generation,
        Some(RepositoryGeneration::new(1))
    );

    // A repository the second removes is not recreated by the first acting on what it read before.
    second
        .remove_repository(&repository())
        .expect("removed by the second");
    let stale = first.pin(&repository(), None);
    assert!(
        matches!(stale, Err(CatalogueError::NotFound { .. })),
        "{stale:?}"
    );
    assert!(
        reopened
            .repository(&repository())
            .expect("readable")
            .is_none()
    );
}

/// A name enrolled again is a new enrolment, and what was installed through the old one stays
/// with the old one.
///
/// The repository's name is the owner's choice and can be removed and enrolled again under
/// another root. An installation belongs to the enrolment it came through, so a new root under an
/// old name never picks it up, and its files stay in the directory that enrolment left.
#[tokio::test]
async fn a_name_enrolled_again_does_not_inherit_what_the_old_enrolment_installed() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = Generation::build(home.path(), GenerationSpec::default()).await;
    let mut catalogue = installed_catalogue(home.path(), &generation).await;
    let before = catalogue
        .installation(environment(), &plugin())
        .expect("readable")
        .expect("installed");

    catalogue.remove_repository(&repository()).expect("removed");
    let other = Generation::build(&home.path().join("other"), GenerationSpec::default()).await;
    let enrolment = Enrolment::new(
        repository(),
        RepositoryKind::Official,
        other.metadata_url(),
        other.targets_url(),
        other.root_bytes(),
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .expect("an enrollable repository");
    catalogue
        .enrol(enrolment, true)
        .expect("the same name under another root");

    let after = catalogue
        .installation(environment(), &plugin())
        .expect("readable")
        .expect("still installed");
    assert_eq!(
        after.enrolment, before.enrolment,
        "it stays with the enrolment it came through"
    );
    assert_ne!(
        catalogue
            .store(&repository())
            .expect("enrolled")
            .package_dir(before.package_digest),
        catalogue
            .store_of(&after)
            .package_dir(before.package_digest),
        "the new enrolment has a directory of its own"
    );
    // Enabling it reads the files the old enrolment left, not the new repository.
    other.take_offline();
    catalogue
        .set_enabled(environment(), &plugin(), true)
        .await
        .expect("the package the old enrolment installed is still whole");
}

/// The catalogue's installation state is committed with full durability and survives a restart
/// (KR-REQ-24.01, the plugin and catalogue installation state of section 24).
#[tokio::test]
async fn kr_req_24_01_the_catalogue_keeps_its_installation_state_durably_across_a_restart() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = Generation::build(home.path(), GenerationSpec::default()).await;
    let mut catalogue = installed_catalogue(home.path(), &generation).await;
    catalogue
        .set_enabled(environment(), &plugin(), true)
        .await
        .expect("enabled");
    catalogue
        .pin_package(environment(), &plugin(), Some(generation.manifest_digest()))
        .expect("pinned");
    catalogue
        .pin(&repository(), Some(RepositoryGeneration::new(1)))
        .expect("the repository pinned");
    catalogue
        .set_disable_policy(DisablePolicy::DisableAtNextAdmission)
        .expect("recorded");

    let durability = catalogue.durability().expect("readable");
    assert_eq!(durability.journal_mode.to_ascii_lowercase(), "wal");
    assert_eq!(durability.synchronous, 2, "full synchronisation");

    let installed = catalogue.installations().expect("readable");
    let repositories = catalogue.repository_views().expect("readable");
    drop(catalogue);
    let reopened = Catalogue::open(&home.path().join("catalogue"), local()).expect("reopens");
    assert_eq!(reopened.installations().expect("readable"), installed);
    assert_eq!(reopened.repository_views().expect("readable"), repositories);
    assert_eq!(
        reopened.disable_policy().expect("readable"),
        DisablePolicy::DisableAtNextAdmission
    );
    let installation = &installed[0];
    assert!(installation.enabled && installation.pinned);
    assert_eq!(installation.package_digest, generation.manifest_digest());
}

/// An action's claim, its effect and the answer it gave are one record, and an interrupted one is
/// never reported as refused.
#[tokio::test]
async fn an_action_is_claimed_once_settled_with_its_effect_and_recovered_as_unknown() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = Generation::build(home.path(), GenerationSpec::default()).await;
    let mut catalogue = installed_catalogue(home.path(), &generation).await;
    let claim = |action: &str| ReceiptClaim {
        key: ReceiptKey::new("kr:local", action),
        digest: vec![7; 32],
        method: "plugin.pin".to_owned(),
        method_version: 1,
        deadline_ms: None,
    };

    // Claimed, then settled in the same transaction as the pin it performed.
    assert_eq!(
        catalogue.claim(&claim("one"), 1).expect("recorded"),
        Claimed::Fresh
    );
    let mut rendered = 0u32;
    let mut render = |transition: &kr_plugin_catalogue::Transition| {
        rendered += 1;
        assert!(matches!(
            transition,
            kr_plugin_catalogue::Transition::Changed(_)
        ));
        Ok(b"the answer".to_vec())
    };
    catalogue
        .pin_package_with(
            environment(),
            &plugin(),
            Some(generation.manifest_digest()),
            &mut Change::settling(
                &Owner::acting(),
                ReceiptKey::new("kr:local", "one"),
                2,
                &mut render,
            ),
        )
        .expect("pinned");
    assert_eq!(rendered, 1);
    let Claimed::Retained(record) = catalogue.claim(&claim("one"), 3).expect("readable") else {
        panic!("a second claim of the same action finds its receipt");
    };
    assert_eq!(record.state, kr_protocol::receipt::ReceiptState::Applied);
    assert_eq!(record.result.as_deref(), Some(b"the answer".as_slice()));

    // A change refused at its commit leaves its claim dispatching, and is settled from what it
    // committed, which is nothing: refused, with the refusal it answered with.
    assert_eq!(
        catalogue.claim(&claim("two"), 4).expect("recorded"),
        Claimed::Fresh
    );
    let withdrawn = WithdrawnAtCommit::default();
    let recording = Recording::new(&withdrawn);
    let mut never = |_: &Transition| -> CatalogueResult<Vec<u8>> {
        unreachable!("a change refused at its commit renders no answer")
    };
    let refusal = catalogue
        .pin_package_with(
            environment(),
            &plugin(),
            None,
            &mut Change::settling(
                &recording,
                ReceiptKey::new("kr:local", "two"),
                5,
                &mut never,
            ),
        )
        .expect_err("withdrawn at the commit");
    let failure = recording.failure(&refusal.clone().into());
    assert_eq!(failure.state(), kr_protocol::receipt::ReceiptState::Refused);
    assert_eq!(failure.answer().code, refusal.code());
    catalogue
        .settle_failure(&claim("two"), &failure, 5)
        .expect("recorded");
    let two = catalogue
        .receipt(&ReceiptKey::new("kr:local", "two"))
        .expect("readable")
        .expect("held");
    assert_eq!(two.state, kr_protocol::receipt::ReceiptState::Refused);
    assert_eq!(two.error.as_ref(), Some(failure.answer()));

    // An error that is itself an uncertain outcome is never recorded as a refusal.
    assert_eq!(
        catalogue.claim(&claim("three"), 6).expect("recorded"),
        Claimed::Fresh
    );
    let owner = Owner::acting();
    let uncertain = Recording::new(&owner).failure(&kr_protocol::error::ProtocolError::new(
        ErrorCode::OutcomeUnknown,
        "not confirmed",
    ));
    catalogue
        .settle_failure(&claim("three"), &uncertain, 7)
        .expect("recorded");
    assert_eq!(
        catalogue
            .receipt(&ReceiptKey::new("kr:local", "three"))
            .expect("readable")
            .expect("held")
            .state,
        kr_protocol::receipt::ReceiptState::Unknown
    );

    // A claim a stopped daemon left dispatching is settled as unknown when the next one opens it,
    // and never performed again.
    assert_eq!(
        catalogue.claim(&claim("four"), 8).expect("recorded"),
        Claimed::Fresh
    );
    drop(catalogue);
    let mut reopened = Catalogue::open(&home.path().join("catalogue"), local()).expect("reopens");
    assert_eq!(reopened.recover_interrupted(9).expect("recorded"), 1);
    let recovered = reopened
        .receipt(&ReceiptKey::new("kr:local", "four"))
        .expect("readable")
        .expect("held");
    assert_eq!(recovered.state, kr_protocol::receipt::ReceiptState::Unknown);
    assert_eq!(
        recovered.error.expect("a reason").code,
        ErrorCode::OutcomeUnknown
    );
    let Claimed::Retained(again) = reopened.claim(&claim("four"), 10).expect("readable") else {
        panic!("an interrupted action is not claimed afresh");
    };
    assert_eq!(again.state, kr_protocol::receipt::ReceiptState::Unknown);
}

/// A sync that kept a new root and then could not fetch its index is unknown, never refused.
///
/// Section 9 reserves refused for an action proved to have had no effect, and this one had one:
/// the rotation is kept the moment verification reaches it, and it stays kept. Its receipt says so,
/// the answer a resubmission gets says so, and the action is not performed again. A sync that
/// stopped at the same place without committing anything is the contrast, and it is refused.
#[tokio::test]
async fn a_sync_that_kept_a_new_root_and_then_failed_is_unknown_and_says_what_it_left() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = Generation::build(home.path(), GenerationSpec::default()).await;
    let mut catalogue = enrolled(
        home.path(),
        &generation,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .await;
    catalogue
        .sync(&repository())
        .await
        .expect("a first generation");
    let claim = |action: &str| ReceiptClaim {
        key: ReceiptKey::new("kr:local", action),
        digest: vec![3; 32],
        method: "catalogue.sync".to_owned(),
        method_version: 1,
        deadline_ms: None,
    };
    let mut never = |_: &Transition| -> CatalogueResult<Vec<u8>> {
        unreachable!("a sync that stopped renders no answer")
    };
    let owner = Owner::acting();
    let index = generation.targets_dir().join("index.json");

    // The index is missing and nothing else changed: nothing commits, and the sync is refused.
    std::fs::remove_file(&index).expect("removable");
    assert_eq!(
        catalogue.claim(&claim("before"), 1).expect("recorded"),
        Claimed::Fresh
    );
    let recording = Recording::new(&owner);
    let stopped = catalogue
        .sync_with(
            &repository(),
            &mut Change::settling(
                &recording,
                ReceiptKey::new("kr:local", "before"),
                2,
                &mut never,
            ),
        )
        .await
        .expect_err("there is no index to fetch");
    assert_eq!(recording.committed(), Vec::new());
    let failure = recording.failure(&stopped.clone().into());
    assert_eq!(failure.state(), kr_protocol::receipt::ReceiptState::Refused);
    assert_eq!(failure.answer().code, stopped.code());
    catalogue
        .settle_failure(&claim("before"), &failure, 3)
        .expect("recorded");

    // A rotation, then the same missing index: the root commits before the index is fetched.
    let new_root = generation.rotate_root_to_v2(&KeySet::generate()).await;
    std::fs::remove_file(&index).expect("removable");
    assert_eq!(
        catalogue.claim(&claim("after"), 4).expect("recorded"),
        Claimed::Fresh
    );
    let recording = Recording::new(&owner);
    let stopped = catalogue
        .sync_with(
            &repository(),
            &mut Change::settling(
                &recording,
                ReceiptKey::new("kr:local", "after"),
                5,
                &mut never,
            ),
        )
        .await
        .expect_err("there is no index to fetch");
    assert_eq!(
        recording.committed(),
        vec![Committed {
            effect: Effect::Root(repository()),
            confirmed: true,
        }]
    );
    let failure = recording.failure(&stopped.clone().into());
    assert_eq!(failure.state(), kr_protocol::receipt::ReceiptState::Unknown);
    let answer = failure.answer().clone();
    assert_eq!(answer.code, ErrorCode::OutcomeUnknown);
    assert!(
        answer.message.contains("a new trust root for official"),
        "{answer:?}"
    );
    assert!(
        answer.message.contains(stopped.code().as_str()),
        "the answer names what stopped it: {answer:?}"
    );
    catalogue
        .settle_failure(&claim("after"), &failure, 6)
        .expect("recorded");
    let kept: serde_json::Value = serde_json::from_slice(
        &catalogue
            .repository(&repository())
            .expect("readable")
            .expect("enrolled")
            .root,
    )
    .expect("json");
    let rotated: serde_json::Value = serde_json::from_slice(&new_root).expect("json");
    assert_eq!(kept["signed"]["version"], rotated["signed"]["version"]);

    // A resubmission finds the receipt and its answer, here and after a restart, and nothing is
    // performed again.
    drop(catalogue);
    let mut reopened = Catalogue::open(&home.path().join("catalogue"), local()).expect("reopens");
    assert_eq!(reopened.recover_interrupted(7).expect("recorded"), 0);
    for (action, state, error) in [
        (
            "before",
            kr_protocol::receipt::ReceiptState::Refused,
            stopped_before(&reopened),
        ),
        (
            "after",
            kr_protocol::receipt::ReceiptState::Unknown,
            answer.clone(),
        ),
    ] {
        let Claimed::Retained(record) = reopened.claim(&claim(action), 8).expect("readable") else {
            panic!("{action} is not claimed afresh");
        };
        assert_eq!(record.state, state, "{action}");
        assert_eq!(record.error, Some(error), "{action}");
    }
}

/// Reads the answer the refused sync recorded, which the test compares with itself after a
/// restart.
fn stopped_before(catalogue: &Catalogue) -> kr_protocol::error::ProtocolError {
    catalogue
        .receipt(&ReceiptKey::new("kr:local", "before"))
        .expect("readable")
        .expect("held")
        .error
        .expect("a refusal")
}

/// Reads the local repository, and holds the first fetch until the test lets it go.
///
/// A sync that reaches its first fetch has already read the enrolment it started from, so what
/// another catalogue commits while the fetch is held is something that sync did not see then.
#[derive(Clone, Debug)]
struct Held {
    reached: Arc<tokio::sync::Notify>,
    release: Arc<tokio::sync::Notify>,
    first: Arc<std::sync::atomic::AtomicBool>,
}

impl Held {
    fn new() -> Self {
        Self {
            reached: Arc::new(tokio::sync::Notify::new()),
            release: Arc::new(tokio::sync::Notify::new()),
            first: Arc::new(std::sync::atomic::AtomicBool::new(true)),
        }
    }
}

#[tough::async_trait]
impl tough::Transport for Held {
    async fn fetch(&self, url: url::Url) -> Result<tough::TransportStream, tough::TransportError> {
        if self.first.swap(false, std::sync::atomic::Ordering::SeqCst) {
            self.reached.notify_one();
            self.release.notified().await;
        }
        tough::FilesystemTransport.fetch(url).await
    }
}

/// Every payload an index names, with its size.
fn payloads_of(generation: &Generation) -> std::collections::BTreeMap<PayloadDigest, u64> {
    let index: kr_plugin_sdk::catalogue::CatalogueIndex = serde_json::from_slice(
        &std::fs::read(generation.targets_dir().join("index.json")).expect("an index"),
    )
    .expect("a readable index");
    let mut payloads = std::collections::BTreeMap::new();
    for entry in &index.entries {
        payloads.insert(entry.manifest_digest, entry.manifest_size_bytes.get());
        for payload in &entry.payloads {
            payloads.insert(payload.digest, payload.size_bytes.get());
        }
    }
    payloads
}

/// A mirrored first generation whose cache is one byte short of taking the next one as well,
/// and the next generation, published at the same location.
///
/// Where the test goes on to install the first generation's package, the budget also has room for
/// the copy installing it extracts, which the payload budget counts beside the cached payloads.
async fn mirrored_at_its_limit(
    home: &std::path::Path,
    installs: bool,
) -> (
    Catalogue,
    Generation,
    std::collections::BTreeMap<PayloadDigest, u64>,
) {
    let first = Generation::build(home, GenerationSpec::default()).await;
    let second = Generation::build(
        &home.join("second"),
        GenerationSpec {
            generation: 2,
            package_version: "0.2.0".to_owned(),
            keys: Some(first.keys()),
            ..GenerationSpec::default()
        },
    )
    .await;
    let held = payloads_of(&first);
    let mut budgets = RepositoryBudgets::defaults();
    budgets.full_offline_mirror = true;
    let package: u64 = held.values().sum();
    budgets.payload_cache_bytes = U64::new(package * (1 + u64::from(installs)) + 1);
    let mut catalogue = enrolled(home, &first, budgets, CapabilityCeiling::default_ceiling()).await;
    catalogue
        .sync(&repository())
        .await
        .expect("the first generation, mirrored");
    let store = catalogue.store(&repository()).expect("enrolled");
    for (digest, size) in &held {
        assert!(store.holds_payload(*digest, *size).expect("readable"));
    }
    first.replace_with(&second);
    (catalogue, first, held)
}

/// A pin another catalogue commits while a sync runs keeps every payload it pins.
///
/// The sync read its enrolment before the pin existed. What it protects when it makes room is read
/// again under the database's write lock, so the pin is seen there, and the payloads of the pinned
/// generation are not what the new generation is made room with.
#[tokio::test]
async fn a_generation_pinned_while_a_sync_ran_keeps_every_payload_it_pins() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let (mut catalogue, _generation, pinned) = mirrored_at_its_limit(home.path(), false).await;
    let held = Held::new();
    catalogue.set_transport(Arc::new(held.clone()));
    let pin = async {
        held.reached.notified().await;
        let mut other =
            Catalogue::open(&home.path().join("catalogue"), local()).expect("a second catalogue");
        other
            .pin(&repository(), Some(RepositoryGeneration::new(1)))
            .expect("pinned");
        held.release.notify_one();
    };
    let id = repository();
    let (outcome, ()) = tokio::join!(catalogue.sync(&id), pin);

    assert!(
        matches!(outcome, Err(CatalogueError::ResourceLimit(_))),
        "making room would take pinned payloads: {outcome:?}"
    );
    let store = catalogue.store(&repository()).expect("enrolled");
    for (digest, size) in &pinned {
        assert!(
            store.holds_payload(*digest, *size).expect("readable"),
            "{digest} is pinned"
        );
    }
    assert_eq!(
        catalogue
            .active(&repository())
            .expect("enrolled")
            .map(|active| active.generation),
        Some(1)
    );
}

/// An installation keeps its payloads when room is made, whether or not it is pinned or enabled.
///
/// Evicting an installed package's files would leave it installed with nothing to run, so every
/// installation is protected, and a sync that could make room only by evicting one refuses.
#[tokio::test]
async fn an_installation_keeps_its_payloads_when_room_is_made() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let (mut catalogue, _generation, installed) = mirrored_at_its_limit(home.path(), true).await;
    let installation = catalogue
        .install(
            &repository(),
            environment(),
            &plugin(),
            &version(),
            catalogue.index(&repository()).expect("an index").entries[0].manifest_digest,
            InstallationGrant::none(),
        )
        .await
        .expect("installable from the mirror");
    assert!(!installation.pinned && !installation.enabled);

    let outcome = catalogue.sync(&repository()).await;
    assert!(
        matches!(outcome, Err(CatalogueError::ResourceLimit(_))),
        "making room would take an installation's payloads: {outcome:?}"
    );
    let store = catalogue.store(&repository()).expect("enrolled");
    for (digest, size) in &installed {
        assert!(
            store.holds_payload(*digest, *size).expect("readable"),
            "{digest} belongs to an installation"
        );
    }
    assert!(
        complete(&store, installation.package_digest),
        "the installed package's extracted copy is kept whole"
    );
}

/// Returns the bytes a sync of `generation` fetches while it loads the metadata, and the index's.
///
/// The client asks for the next root and finds none, then fetches the timestamp, the snapshot and
/// the targets metadata once each.
fn metadata_and_index(generation: &Generation) -> (u64, u64) {
    let size = |path: std::path::PathBuf| std::fs::metadata(path).expect("a file").len();
    let metadata: u64 = ["timestamp.json", "snapshot.json", "targets.json"]
        .into_iter()
        .map(|name| size(generation.metadata_dir().join(name)))
        .sum();
    (metadata, size(generation.targets_dir().join("index.json")))
}

/// Enrols `generation` from the given locations under a metadata allowance of `allowance` bytes,
/// in a catalogue of its own that fetches through `transport`.
fn enrolled_at(
    root: &std::path::Path,
    generation: &Generation,
    metadata_url: url::Url,
    targets_url: url::Url,
    allowance: u64,
    transport: &Watched,
) -> Catalogue {
    let mut budgets = RepositoryBudgets::defaults();
    budgets.metadata_bytes = U64::new(allowance);
    let mut catalogue = Catalogue::open(root, local()).expect("an openable catalogue");
    catalogue
        .enrol(
            Enrolment::new(
                repository(),
                RepositoryKind::Official,
                metadata_url,
                targets_url,
                generation.root_bytes(),
                budgets,
                CapabilityCeiling::default_ceiling(),
            )
            .expect("an enrollable repository"),
            true,
        )
        .expect("the owner adopted the root");
    catalogue.set_transport(Arc::new(transport.clone()));
    catalogue
}

/// The metadata and the index are held under one allowance, and the index is counted once
/// wherever the targets are published: apart from the metadata, in the metadata location itself,
/// or inside it. A generation that fits exactly is accepted. One byte past it is refused against
/// the declared length before the index is asked for, and activates nothing.
#[tokio::test]
async fn the_index_is_counted_once_in_every_layout_and_refused_before_it_is_fetched() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = Generation::build(home.path(), GenerationSpec::default()).await;
    support::copy_tree(&generation.targets_dir(), &generation.metadata_dir());
    support::copy_tree(
        &generation.targets_dir(),
        &generation.metadata_dir().join("targets"),
    );
    let (metadata, index) = metadata_and_index(&generation);
    for (layout, targets_url) in [
        ("separate", generation.targets_url()),
        ("identical", generation.metadata_url()),
        (
            "nested",
            support::directory_url(&generation.metadata_dir().join("targets")),
        ),
    ] {
        for (allowance, fits) in [(metadata + index, true), (metadata + index - 1, false)] {
            assert!(metadata < allowance && index < allowance);
            let watched = Watched::default();
            let mut catalogue = enrolled_at(
                &home.path().join(format!("catalogue-{layout}-{allowance}")),
                &generation,
                generation.metadata_url(),
                targets_url.clone(),
                allowance,
                &watched,
            );
            let outcome = catalogue.sync(&repository()).await;
            let index_requested = watched
                .fetched
                .lock()
                .expect("the list")
                .iter()
                .any(|url| url.path().ends_with("/index.json"));
            if fits {
                outcome.unwrap_or_else(|refusal| panic!("{layout}: {refusal}"));
                assert!(index_requested, "{layout}");
                continue;
            }
            let refusal = outcome.expect_err("together they are past the allowance");
            let CatalogueError::ResourceLimit(limit) = &refusal else {
                panic!("{layout}: {refusal:?}");
            };
            assert_eq!(limit.resource, Resource::MetadataBytes, "{layout}");
            assert_eq!(limit.stage, Stage::Declared, "{layout}");
            assert_eq!(limit.requested, metadata + index, "{layout}");
            assert!(!index_requested, "{layout}: the index was asked for");
            assert_eq!(
                catalogue.active(&repository()).expect("enrolled"),
                None,
                "{layout}"
            );
        }
    }
}

/// Metadata is counted by what the client fetches it for, not by where it lives.
///
/// The client drops a location's fragment when it resolves a document against it, so documents
/// fetched from `metadata/#x` are not under that text at all. They are still metadata, and a
/// generation whose metadata and index together pass the allowance is refused.
#[tokio::test]
async fn metadata_under_a_location_with_a_fragment_is_counted_all_the_same() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = Generation::build(home.path(), GenerationSpec::default()).await;
    let (metadata, index) = metadata_and_index(&generation);
    let mut located = generation.metadata_url();
    located.set_fragment(Some("x"));
    for (allowance, fits) in [(metadata + index, true), (metadata + index - 1, false)] {
        let watched = Watched::default();
        let mut catalogue = enrolled_at(
            &home.path().join(format!("catalogue-{allowance}")),
            &generation,
            located.clone(),
            generation.targets_url(),
            allowance,
            &watched,
        );
        let outcome = catalogue.sync(&repository()).await;
        if fits {
            outcome.expect("the generation fits its allowance exactly");
            continue;
        }
        let refusal = outcome.expect_err("together they are past the allowance");
        assert!(
            matches!(&refusal, CatalogueError::ResourceLimit(limit)
                if limit.resource == Resource::MetadataBytes
                    && limit.requested == metadata + index),
            "{refusal:?}"
        );
        assert_eq!(catalogue.active(&repository()).expect("enrolled"), None);
    }
}

/// An installation another catalogue pins while a sync runs keeps its payloads.
#[tokio::test]
async fn an_installation_pinned_while_a_sync_ran_keeps_its_payloads() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let (mut catalogue, _generation, installed) = mirrored_at_its_limit(home.path(), true).await;
    let installation = catalogue
        .install(
            &repository(),
            environment(),
            &plugin(),
            &version(),
            catalogue.index(&repository()).expect("an index").entries[0].manifest_digest,
            InstallationGrant::none(),
        )
        .await
        .expect("installable from the mirror");
    assert!(!installation.pinned);

    let held = Held::new();
    catalogue.set_transport(Arc::new(held.clone()));
    let pin = async {
        held.reached.notified().await;
        let mut other =
            Catalogue::open(&home.path().join("catalogue"), local()).expect("a second catalogue");
        other
            .pin_package(environment(), &plugin(), Some(installation.package_digest))
            .expect("pinned");
        held.release.notify_one();
    };
    let id = repository();
    let (outcome, ()) = tokio::join!(catalogue.sync(&id), pin);

    assert!(
        matches!(outcome, Err(CatalogueError::ResourceLimit(_))),
        "making room would take a pinned installation's payloads: {outcome:?}"
    );
    let store = catalogue.store(&repository()).expect("enrolled");
    for (digest, size) in &installed {
        assert!(
            store.holds_payload(*digest, *size).expect("readable"),
            "{digest} belongs to a pinned installation"
        );
    }
}

// ---------------------------------------------------------------------------------------------
// A failure keeps its own class, whatever stage it happens at
// ---------------------------------------------------------------------------------------------

/// What a damaging transport does to one target on its way in.
#[derive(Clone, Copy, Debug)]
enum Damage {
    /// The link drops after the first half of the document arrived.
    DropsPartWay,
    /// More bytes arrive than the signed metadata pins.
    Longer,
    /// The right number of bytes arrive, one of them altered.
    Altered,
    /// The repository answers that it holds no such file.
    Absent,
}

/// Reads the local repository and damages every document whose name ends in `suffix`.
#[derive(Clone, Debug)]
struct Damaging {
    suffix: &'static str,
    damage: Damage,
}

#[tough::async_trait]
impl tough::Transport for Damaging {
    async fn fetch(&self, url: url::Url) -> Result<tough::TransportStream, tough::TransportError> {
        use tough::IntoVec as _;
        if !url.path().ends_with(self.suffix) {
            return tough::FilesystemTransport.fetch(url).await;
        }
        if matches!(self.damage, Damage::Absent) {
            return Err(tough::TransportError::new(
                tough::TransportErrorKind::FileNotFound,
                url,
            ));
        }
        let bytes = tough::FilesystemTransport
            .fetch(url.clone())
            .await?
            .into_vec()
            .await?;
        let chunks: Vec<Result<tough::Bytes, tough::TransportError>> = match self.damage {
            Damage::DropsPartWay => vec![
                Ok(tough::Bytes::copy_from_slice(&bytes[..bytes.len() / 2])),
                Err(tough::TransportError::new_with_cause(
                    tough::TransportErrorKind::Other,
                    url,
                    std::io::Error::new(
                        std::io::ErrorKind::ConnectionReset,
                        "the peer reset the connection",
                    ),
                )),
            ],
            Damage::Longer => vec![Ok(tough::Bytes::from(
                [bytes.as_slice(), b"and more than was signed"].concat(),
            ))],
            Damage::Altered => {
                let mut altered = bytes;
                altered[0] ^= 0x01;
                vec![Ok(tough::Bytes::from(altered))]
            }
            Damage::Absent => Vec::new(),
        };
        Ok(Box::pin(futures::stream::iter(chunks)))
    }
}

/// A payload fetch that fails reports why, in a class a person can act on.
///
/// A link that dropped part way is an availability failure: retrying later can succeed. More bytes
/// than the signed metadata allows, and bytes whose digest is not the signed one, are the
/// repository sending what it did not sign, which is integrity. The client wraps all four the same
/// way, as a transport error, so the class has to be read from what caused it.
#[tokio::test]
async fn kr_req_11_05_a_fetch_failure_keeps_its_own_class() {
    for damage in [
        Damage::DropsPartWay,
        Damage::Longer,
        Damage::Altered,
        Damage::Absent,
    ] {
        let home = tempfile::tempdir().expect("a temporary directory");
        let generation = Generation::build(home.path(), GenerationSpec::default()).await;
        let mut catalogue = enrolled(
            home.path(),
            &generation,
            RepositoryBudgets::defaults(),
            CapabilityCeiling::default_ceiling(),
        )
        .await;
        catalogue
            .sync(&repository())
            .await
            .expect("a verified generation");

        catalogue.set_transport(Arc::new(Damaging {
            suffix: "presentation.json",
            damage,
        }));
        let refusal = catalogue
            .activate_package(
                &repository(),
                &plugin(),
                &version(),
                FetchReason::ExplicitInstall,
            )
            .await
            .expect_err("a damaged payload does not activate");
        match (damage, &refusal) {
            (Damage::DropsPartWay | Damage::Absent, CatalogueError::UnavailableOffline { .. })
            | (Damage::Longer | Damage::Altered, CatalogueError::Integrity { .. }) => {}
            _ => panic!("{damage:?} was reported as {refusal:?}"),
        }
        let store = catalogue.store(&repository()).expect("enrolled");
        assert!(
            absent(&store, generation.manifest_digest()),
            "{damage:?}: nothing is activated from a fetch that failed"
        );
    }
}

/// A datastore this host cannot write is its own disk failing, not a repository it cannot reach.
#[cfg(unix)]
#[tokio::test]
async fn a_datastore_this_host_cannot_write_is_a_storage_failure() {
    use std::os::unix::fs::PermissionsExt as _;

    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = Generation::build(home.path(), GenerationSpec::default()).await;
    let mut catalogue = enrolled(
        home.path(),
        &generation,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .await;
    let datastore = catalogue
        .store(&repository())
        .expect("enrolled")
        .datastore();
    std::fs::set_permissions(&datastore, std::fs::Permissions::from_mode(0o500))
        .expect("the datastore can be made read-only");
    let outcome = catalogue.sync(&repository()).await;
    std::fs::set_permissions(&datastore, std::fs::Permissions::from_mode(0o700))
        .expect("the datastore is writable again");
    let refusal = outcome.expect_err("the client cannot record what it trusts");
    assert!(
        matches!(refusal, CatalogueError::StorageUnavailable { .. }),
        "{refusal:?}"
    );
    assert_eq!(refusal.code(), ErrorCode::StorageUnavailable);
}

/// An installed package whose repository is gone is enabled only when every file it declares is
/// here, in the bytes it declares.
///
/// With no repository there is nothing to fetch a missing file from, so a file that is gone or
/// altered is section 11's own answer. A file this host cannot read is a failure of its own disk
/// and is reported as that. In each case nothing changes: the package stays disabled.
#[tokio::test]
async fn kr_req_11_09_a_package_without_its_repository_enables_only_when_every_file_is_here() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = Generation::build(home.path(), GenerationSpec::default()).await;
    let mut catalogue = enrolled(
        home.path(),
        &generation,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .await;
    catalogue
        .sync(&repository())
        .await
        .expect("a verified generation");
    catalogue
        .install(
            &repository(),
            environment(),
            &plugin(),
            &version(),
            generation.manifest_digest(),
            InstallationGrant::none(),
        )
        .await
        .expect("installable");
    catalogue
        .remove_repository(&repository())
        .expect("the owner stopped trusting this root");

    let installed = catalogue
        .installation(environment(), &plugin())
        .expect("readable")
        .expect("still installed");
    let package = catalogue
        .store_of(&installed)
        .package_dir(generation.manifest_digest());
    let presentation = package.join(kr_plugin_sdk::package::PRESENTATION_FILE);
    let original = std::fs::read(&presentation).expect("the activated presentation");

    // A declared file that is gone, with its directory still in place.
    std::fs::remove_file(&presentation).expect("removable");
    let refusal = catalogue
        .set_enabled(environment(), &plugin(), true)
        .await
        .expect_err("a file the package declares is missing");
    assert_eq!(
        refusal.code(),
        ErrorCode::PackageUnavailableOffline,
        "{refusal}"
    );

    // The same number of bytes, one of them altered.
    let mut altered = original.clone();
    altered[0] ^= 0x01;
    std::fs::write(&presentation, &altered).expect("writable");
    let refusal = catalogue
        .set_enabled(environment(), &plugin(), true)
        .await
        .expect_err("a file the package declares holds other bytes");
    assert_eq!(
        refusal.code(),
        ErrorCode::PackageUnavailableOffline,
        "{refusal}"
    );

    // A file this host cannot read is its own disk's failure.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::write(&presentation, &original).expect("writable");
        std::fs::set_permissions(&presentation, std::fs::Permissions::from_mode(0o000))
            .expect("the file can be made unreadable");
        let outcome = catalogue.set_enabled(environment(), &plugin(), true).await;
        std::fs::set_permissions(&presentation, std::fs::Permissions::from_mode(0o600))
            .expect("readable again");
        let refusal = outcome.expect_err("an unreadable file");
        assert_eq!(refusal.code(), ErrorCode::StorageUnavailable, "{refusal}");
    }

    assert!(
        !catalogue
            .installation(environment(), &plugin())
            .expect("readable")
            .expect("still installed")
            .enabled,
        "no refusal changed the installation"
    );

    // The bytes it declared are back, and it enables.
    std::fs::write(&presentation, &original).expect("writable");
    let enabled = catalogue
        .set_enabled(environment(), &plugin(), true)
        .await
        .expect("every declared file is here");
    assert!(enabled.enabled);
}

fn url(text: &str) -> url::Url {
    url::Url::parse(text).expect("a parsable location")
}

// ---------------------------------------------------------------------------------------------
// The store's own directories
// ---------------------------------------------------------------------------------------------

/// Puts a directory link at `link` that points at `target`.
#[cfg(unix)]
fn link_directory(target: &std::path::Path, link: &std::path::Path) {
    std::os::unix::fs::symlink(target, link).expect("a directory link");
}

/// Puts a directory link at `link` that points at `target`: a symbolic link where this account may
/// make one, and otherwise a junction, which any account may.
#[cfg(windows)]
fn link_directory(target: &std::path::Path, link: &std::path::Path) {
    if std::os::windows::fs::symlink_dir(target, link).is_ok() {
        return;
    }
    let made = std::process::Command::new("cmd")
        .arg("/C")
        .arg("mklink")
        .arg("/J")
        .arg(link)
        .arg(target)
        .output()
        .expect("mklink runs");
    assert!(made.status.success(), "a junction: {made:?}");
}

/// Removes the directory link at `link`, and nothing it points at.
fn unlink_directory(link: &std::path::Path) {
    #[cfg(unix)]
    std::fs::remove_file(link).expect("the link removed");
    #[cfg(windows)]
    std::fs::remove_dir(link).expect("the link removed");
}

/// Moves `directory` aside and puts a link in its place to a directory elsewhere, which holds a
/// copy of what `directory` held and a file of its own, and returns the directory elsewhere.
fn replace_with_link(home: &std::path::Path, directory: &std::path::Path) -> std::path::PathBuf {
    let elsewhere = home.join("elsewhere");
    support::copy_tree(directory, &elsewhere);
    std::fs::write(elsewhere.join("unrelated.txt"), b"not the catalogue's").expect("writable");
    std::fs::rename(directory, home.join("aside")).expect("moved aside");
    link_directory(&elsewhere, directory);
    elsewhere
}

/// [`replace_with_link`] for a directory the running operation may hold open, which on Windows
/// cannot be renamed at all: the store opens its directories without sharing their deletion, so no
/// link can take the place of one it holds. Returns the directory elsewhere, or `None` when the
/// directory is held that way and was left where it is.
fn replace_unless_held(
    home: &std::path::Path,
    directory: &std::path::Path,
) -> Option<std::path::PathBuf> {
    let elsewhere = home.join("elsewhere");
    support::copy_tree(directory, &elsewhere);
    std::fs::write(elsewhere.join("unrelated.txt"), b"not the catalogue's").expect("writable");
    match std::fs::rename(directory, home.join("aside")) {
        Ok(()) => {}
        // Another handle on the directory does not share its deletion.
        #[cfg(windows)]
        Err(error) if error.raw_os_error() == Some(32) => {
            std::fs::remove_dir_all(&elsewhere).expect("the copy removed");
            return None;
        }
        Err(error) => panic!("moved aside: {error}"),
    }
    link_directory(&elsewhere, directory);
    Some(elsewhere)
}

/// Every file and directory under `directory`, following no link, with each file's bytes.
fn tree_of(
    directory: &std::path::Path,
) -> std::collections::BTreeMap<std::path::PathBuf, Option<Vec<u8>>> {
    let mut tree = std::collections::BTreeMap::new();
    let mut pending = vec![directory.to_path_buf()];
    while let Some(current) = pending.pop() {
        for entry in std::fs::read_dir(&current).expect("readable") {
            let entry = entry.expect("readable");
            let path = entry.path();
            let relative = path.strip_prefix(directory).expect("inside").to_path_buf();
            if entry.file_type().expect("readable").is_dir() {
                pending.push(path);
                tree.insert(relative, None);
            } else {
                tree.insert(relative, Some(std::fs::read(&path).expect("readable")));
            }
        }
    }
    tree
}

/// KR-REQ-11.10: every directory the store writes through, from the catalogue's own down to each
/// of one repository's, is refused while it is a link to a directory elsewhere. A sync that would
/// publish a checkpoint and an install that would activate a package both stop before anything is
/// written through it, and the directory elsewhere, which holds a copy of what the store's held
/// and a file of its own, is left exactly as it was. Put back, the directory serves both again.
#[tokio::test]
async fn a_store_directory_that_is_a_link_is_refused_before_anything_is_written_through_it() {
    let mut written_through = Vec::new();
    for depth in [
        "catalogue",
        "repositories",
        "repository",
        "datastore",
        "index",
        "payloads",
        "packages",
        "staging",
    ] {
        let home = tempfile::tempdir().expect("a temporary directory");
        let generation = Generation::build(home.path(), GenerationSpec::default()).await;
        let mut catalogue = enrolled(
            home.path(),
            &generation,
            RepositoryBudgets::defaults(),
            CapabilityCeiling::default_ceiling(),
        )
        .await;
        let digest = generation.manifest_digest();
        catalogue.sync(&repository()).await.expect("generation 1");
        // A later generation, so a sync has a checkpoint to publish.
        generation.rewrite_as(2).await;
        let root = home.path().join("catalogue");
        let own = catalogue
            .store(&repository())
            .expect("enrolled")
            .datastore()
            .parent()
            .expect("the repository's directory")
            .to_path_buf();
        let directory = match depth {
            "catalogue" => root.clone(),
            "repositories" => root.join("repositories"),
            "repository" => own.clone(),
            area => own.join(area),
        };

        // The catalogue's own directory holds its records, so the catalogue is closed before the
        // link replaces it and opened again afterwards, rather than replaced underneath an open
        // catalogue.
        let mut open = Some(catalogue);
        if depth == "catalogue" {
            open = None;
        }
        let elsewhere = replace_with_link(home.path(), &directory);
        let before = tree_of(&elsewhere);

        let outcomes = match open.as_mut() {
            None => vec![("open", Catalogue::open(&root, local()).map(drop))],
            Some(catalogue) => {
                let synced = catalogue.sync(&repository()).await.map(drop);
                let installed = install_example(catalogue, digest).await.map(drop);
                vec![("sync", synced), ("install", installed)]
            }
        };
        for (what, outcome) in outcomes {
            match outcome {
                Err(CatalogueError::StorageUnavailable { detail })
                    if detail.contains("is a link") => {}
                Ok(()) => written_through.push(format!("{depth}: the {what} went through")),
                Err(other) => written_through.push(format!(
                    "{depth}: the {what} was refused for another reason: {other:?}"
                )),
            }
        }
        if tree_of(&elsewhere) != before {
            written_through.push(format!("{depth}: the directory elsewhere changed"));
        }

        unlink_directory(&directory);
        std::fs::rename(home.path().join("aside"), &directory).expect("put back");
        let mut catalogue = match open {
            Some(catalogue) => catalogue,
            None => Catalogue::open(&root, local()).expect("the catalogue's own directory"),
        };
        let synced = catalogue.sync(&repository()).await.expect("generation 2");
        assert_eq!(synced.generation.get(), 2, "{depth}");
        install_example(&mut catalogue, digest)
            .await
            .expect("installed");
    }
    assert!(written_through.is_empty(), "{written_through:#?}");
}

/// KR-REQ-11.10: a catalogue directory that is a link is refused however its name is spelt: a
/// separator or a `.` after the link's name would have the platform resolve the link before a
/// check of the name could see it. Neither the catalogue nor a repository's store opens through
/// it, and the directory it points at is left as it was.
#[test]
fn a_catalogue_directory_that_is_a_link_is_refused_however_it_is_spelt() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let elsewhere = home.path().join("elsewhere");
    std::fs::create_dir(&elsewhere).expect("a directory");
    std::fs::write(elsewhere.join("unrelated.txt"), b"not the catalogue's").expect("writable");
    let link = home.path().join("catalogue");
    link_directory(&elsewhere, &link);
    let before = tree_of(&elsewhere);
    let key = kr_plugin_catalogue::EnrolmentKey::generate().expect("a key");
    for spelling in [
        link.clone(),
        std::path::PathBuf::from(format!("{}/", link.display())),
        std::path::PathBuf::from(format!("{}/.", link.display())),
    ] {
        for (what, refusal) in [
            (
                "the catalogue",
                Catalogue::open(&spelling, local()).expect_err("a catalogue through a link"),
            ),
            (
                "a repository's store",
                kr_plugin_catalogue::Store::open(&spelling, &key)
                    .expect_err("a store through a link"),
            ),
        ] {
            assert!(
                matches!(&refusal, CatalogueError::StorageUnavailable { detail }
                    if detail.contains("is a link")),
                "{}: {what}: {refusal:?}",
                spelling.display()
            );
        }
    }
    assert_eq!(tree_of(&elsewhere), before);
}

/// The catalogue's database, and each file SQLite keeps beside it, is refused while it is a link
/// to a file elsewhere: the open stops before anything is read or written through the link, and
/// the files elsewhere, one of them a database SQLite would happily open, are left exactly as they
/// were. The directories above the catalogue's own are the host's, so a catalogue reached through
/// a link higher up still opens.
#[cfg(unix)]
#[test]
fn the_database_or_a_file_beside_it_that_is_a_link_is_refused_and_left_alone() {
    let names = [
        "catalogue.sqlite3",
        "catalogue.sqlite3-wal",
        "catalogue.sqlite3-shm",
        "catalogue.sqlite3-journal",
    ];
    let mut followed = Vec::new();
    for name in names {
        let home = tempfile::tempdir().expect("a temporary directory");
        let root = home.path().join("catalogue");
        let mut catalogue = Catalogue::open(&root, local()).expect("a catalogue of its own");
        catalogue
            .set_disable_policy(DisablePolicy::DisableAtOnce)
            .expect("a record written");
        drop(catalogue);

        let elsewhere = home.path().join("elsewhere");
        std::fs::create_dir(&elsewhere).expect("a directory");
        let target = elsewhere.join("outside");
        if name == "catalogue.sqlite3" {
            // A database of its own, which SQLite would open and write through the link.
            std::fs::rename(root.join(name), &target).expect("moved elsewhere");
        } else {
            std::fs::write(&target, b"not the catalogue's").expect("writable");
        }
        std::os::unix::fs::symlink(&target, root.join(name)).expect("a file link");
        let before = tree_of(&elsewhere);

        match Catalogue::open(&root, local()) {
            Err(CatalogueError::StorageUnavailable { detail }) if detail.contains("is a link") => {}
            Ok(_) => followed.push(format!("{name}: opened through the link")),
            Err(other) => followed.push(format!("{name}: refused for another reason: {other:?}")),
        }
        if tree_of(&elsewhere) != before {
            followed.push(format!("{name}: the file elsewhere changed"));
        }
    }
    assert!(followed.is_empty(), "{followed:#?}");

    // A link above the catalogue's own directory is the host's to make.
    let home = tempfile::tempdir().expect("a temporary directory");
    std::fs::create_dir(home.path().join("real")).expect("a directory");
    std::os::unix::fs::symlink(home.path().join("real"), home.path().join("alias"))
        .expect("a directory link");
    let catalogue = Catalogue::open(&home.path().join("alias").join("catalogue"), local())
        .expect("a catalogue whose parent is reached through a link");
    assert_eq!(
        catalogue.disable_policy().expect("readable"),
        DisablePolicy::WarnOnly
    );
    assert!(
        home.path()
            .join("real")
            .join("catalogue")
            .join("catalogue.sqlite3")
            .is_file()
    );
}

/// Reads the local repository, and the first time it fetches a location whose path contains `at`,
/// runs one step of the test's own first: after the operation fetching it took the store, and
/// before it writes anything the fetch leads to.
#[derive(Clone)]
struct Interrupting {
    at: &'static str,
    then: Arc<std::sync::Mutex<Option<Step>>>,
}

/// One step of a test's own, run once.
type Step = Box<dyn FnOnce() + Send>;

impl std::fmt::Debug for Interrupting {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Interrupting")
            .field("at", &self.at)
            .finish_non_exhaustive()
    }
}

#[tough::async_trait]
impl tough::Transport for Interrupting {
    async fn fetch(&self, url: url::Url) -> Result<tough::TransportStream, tough::TransportError> {
        if url.path().contains(self.at) {
            let then = self.then.lock().expect("the step").take();
            if let Some(then) = then {
                then();
            }
        }
        tough::FilesystemTransport.fetch(url).await
    }
}

/// KR-REQ-11.10: a store directory replaced by a link while an operation holds the store, after
/// the checks it made when it took the store and before it writes, is refused at its next write. A
/// checkpoint publication, a payload kept in the cache, a staged file and a package's activation
/// each check every directory they write through just before they write, and the directory
/// elsewhere is left as it was.
#[tokio::test]
async fn a_store_directory_linked_while_the_store_is_held_is_refused_at_the_next_write() {
    let mut written_through = Vec::new();
    for (operation, depth) in [
        ("sync", "datastore"),
        ("sync", "index"),
        ("sync", "payloads"),
        ("sync", "packages"),
        ("install", "datastore"),
        ("install", "index"),
        ("install", "payloads"),
        ("install", "packages"),
        ("install", "staging"),
    ] {
        let home = tempfile::tempdir().expect("a temporary directory");
        let generation = Generation::build(home.path(), GenerationSpec::default()).await;
        let mut catalogue = enrolled(
            home.path(),
            &generation,
            RepositoryBudgets::defaults(),
            CapabilityCeiling::default_ceiling(),
        )
        .await;
        catalogue.sync(&repository()).await.expect("generation 1");
        // A later generation, so a sync has a checkpoint to publish.
        generation.rewrite_as(2).await;
        let directory = catalogue
            .store(&repository())
            .expect("enrolled")
            .datastore()
            .parent()
            .expect("the repository's directory")
            .join(depth);
        let before = Arc::new(std::sync::Mutex::new(None));
        let (step_home, step_before) = (home.path().to_path_buf(), Arc::clone(&before));
        catalogue.set_transport(Arc::new(Interrupting {
            at: if operation == "sync" {
                "/metadata/"
            } else {
                "/packages/"
            },
            then: Arc::new(std::sync::Mutex::new(Some(Box::new(move || {
                let elsewhere = replace_unless_held(&step_home, &directory);
                *step_before.lock().expect("the tree") =
                    Some(elsewhere.map(|elsewhere| tree_of(&elsewhere)));
            })))),
        }));

        let outcome = if operation == "sync" {
            catalogue.sync(&repository()).await.map(drop)
        } else {
            install_example(&mut catalogue, generation.manifest_digest())
                .await
                .map(drop)
        };
        let Some(before) = before.lock().expect("the tree").take() else {
            written_through.push(format!("{operation} {depth}: nothing was fetched"));
            continue;
        };
        // Held by the operation, which on Windows keeps anything from putting a link in its place:
        // the operation goes on through the directory it holds.
        let Some(before) = before else {
            if !cfg!(windows) {
                written_through.push(format!("{operation} {depth}: held, off Windows"));
            } else if let Err(error) = outcome {
                written_through.push(format!("{operation} {depth}: held, and refused: {error:?}"));
            }
            continue;
        };
        match outcome {
            Err(CatalogueError::StorageUnavailable { detail }) if detail.contains("is a link") => {}
            Ok(()) => written_through.push(format!("{operation} {depth}: it went through")),
            Err(other) => written_through.push(format!(
                "{operation} {depth}: refused for another reason: {other:?}"
            )),
        }
        if tree_of(&home.path().join("elsewhere")) != before {
            written_through.push(format!(
                "{operation} {depth}: the directory elsewhere changed"
            ));
        }
    }
    assert!(written_through.is_empty(), "{written_through:#?}");
}

/// Installs the example package at `digest`, granting nothing.
async fn install_example(
    catalogue: &mut Catalogue,
    digest: PayloadDigest,
) -> CatalogueResult<Installation> {
    catalogue
        .install(
            &repository(),
            environment(),
            &plugin(),
            &version(),
            digest,
            InstallationGrant::none(),
        )
        .await
}

// ---------------------------------------------------------------------------------------------
// KR-REQ-11.07, KR-REQ-26.14: the repository transport and the search for a newer root
// ---------------------------------------------------------------------------------------------

/// A service on loopback that answers every request with one status and nothing else, until it is
/// stopped.
struct Answering {
    origin: String,
    stop: Arc<std::sync::atomic::AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Answering {
    fn start(status: u16) -> Self {
        use std::io::{Read as _, Write as _};
        use std::sync::atomic::Ordering;

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a loopback port");
        listener
            .set_nonblocking(true)
            .expect("a listener that polls");
        let origin = format!(
            "http://127.0.0.1:{}",
            listener.local_addr().expect("an address").port()
        );
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stopped = Arc::clone(&stop);
        let thread = std::thread::spawn(move || {
            while !stopped.load(Ordering::SeqCst) {
                let Ok((mut stream, _)) = listener.accept() else {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                    continue;
                };
                let _ = stream.set_nonblocking(false);
                let mut head = Vec::new();
                let mut byte = [0_u8];
                while !head.ends_with(b"\r\n\r\n") && stream.read_exact(&mut byte).is_ok() {
                    head.push(byte[0]);
                }
                let _ = stream.write_all(
                    format!(
                        "HTTP/1.1 {status} Answer\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                    )
                    .as_bytes(),
                );
            }
        });
        Self {
            origin,
            stop,
            thread: Some(thread),
        }
    }
}

impl Drop for Answering {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Every file of a repository read from disk, except any root after the first, which is asked for
/// under `base` through the repository transport a host builds: a service over HTTP, or another
/// directory on disk.
#[derive(Clone, Debug)]
struct LaterRootsElsewhere {
    base: url::Url,
    transport: RepositoryTransport,
}

#[tough::async_trait]
impl tough::Transport for LaterRootsElsewhere {
    async fn fetch(&self, url: url::Url) -> Result<tough::TransportStream, tough::TransportError> {
        let name = url
            .path_segments()
            .and_then(Iterator::last)
            .unwrap_or_default()
            .to_owned();
        let later_root = name
            .strip_suffix(".root.json")
            .and_then(|version| version.parse::<u64>().ok())
            .is_some_and(|version| version > 1);
        if later_root {
            let asked = self.base.join(&name).expect("an address");
            return self.transport.fetch(asked).await;
        }
        tough::FilesystemTransport.fetch(url).await
    }
}

/// A service that fails to answer for the next signed root fails the synchronisation, and one that
/// says there is no next root ends the search for it.
///
/// The update client asks for each newer root in turn and stops at the first one that is not
/// there, and it reads an error from the fetch itself as not there. So the repository transport
/// reports what a request came to through the stream it returns, as the client's own HTTP
/// transport does, and a 503 cannot pass for a repository with no newer root.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_service_that_fails_to_answer_for_the_next_root_fails_the_synchronisation() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    for (status, synchronises) in [(503, false), (404, true), (403, true), (410, true)] {
        let home = tempfile::tempdir().expect("a temporary directory");
        let generation = Generation::build(home.path(), GenerationSpec::default()).await;
        let mut catalogue = enrolled(
            home.path(),
            &generation,
            RepositoryBudgets::defaults(),
            CapabilityCeiling::default_ceiling(),
        )
        .await;
        let service = Answering::start(status);
        catalogue.set_transport(Arc::new(LaterRootsElsewhere {
            base: format!("{}/", service.origin).parse().expect("an address"),
            transport: RepositoryTransport::over(
                reqwest::Client::builder().no_proxy(),
                Arc::new(kr_plugin_catalogue::transport::DirectEgress),
            ),
        }));
        let synchronised = catalogue.sync(&repository()).await;
        assert_eq!(
            synchronised.is_ok(),
            synchronises,
            "a next root answered {status}: {synchronised:?}"
        );
    }
}

/// A next signed root that is on disk but cannot be read fails the synchronisation, and one that is
/// not there ends the search for it.
///
/// This is the same rule as a service's answer: the repository transport reports what opening a
/// file came to through the stream it returns, so the update client cannot read a file it was
/// refused as a file that does not exist.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_next_root_that_cannot_be_read_fails_the_synchronisation() {
    use std::os::unix::fs::PermissionsExt as _;

    for (unreadable, synchronises) in [(false, true), (true, false)] {
        let home = tempfile::tempdir().expect("a temporary directory");
        let generation = Generation::build(home.path(), GenerationSpec::default()).await;
        let mut catalogue = enrolled(
            home.path(),
            &generation,
            RepositoryBudgets::defaults(),
            CapabilityCeiling::default_ceiling(),
        )
        .await;
        let elsewhere = home.path().join("later-roots");
        std::fs::create_dir(&elsewhere).expect("a directory for later roots");
        let next = elsewhere.join("2.root.json");
        if unreadable {
            std::fs::write(&next, b"{}").expect("a root file");
            std::fs::set_permissions(&next, std::fs::Permissions::from_mode(0o000))
                .expect("a file nobody may read");
            if std::fs::File::open(&next).is_ok() {
                eprintln!(
                    "not exercised: this process reads a file whatever its mode says, so no root is refused"
                );
                return;
            }
        }
        catalogue.set_transport(Arc::new(LaterRootsElsewhere {
            base: url::Url::from_directory_path(&elsewhere).expect("a directory address"),
            transport: RepositoryTransport::local_only("this test fetches nothing over a network"),
        }));
        let synchronised = catalogue.sync(&repository()).await;
        if unreadable {
            std::fs::set_permissions(&next, std::fs::Permissions::from_mode(0o600))
                .expect("a file that can be removed");
        }
        assert_eq!(
            synchronised.is_ok(),
            synchronises,
            "a next root that is {}: {synchronised:?}",
            if unreadable { "refused" } else { "not there" }
        );
    }
}

// ---------------------------------------------------------------------------------------------
// KR-REQ-26.40: a catalogue root gives each role a key of its own
// ---------------------------------------------------------------------------------------------

/// A set of role keys whose snapshot and timestamp roles use one key.
fn keys_that_share_one() -> KeySet {
    let keys = KeySet::generate();
    KeySet {
        timestamp: keys.snapshot.clone(),
        ..keys
    }
}

/// What a build trusts when it names the key identifiers `root` gives its own role.
fn trusting(root: &[u8]) -> kr_plugin_catalogue::SeedTrust {
    let document: serde_json::Value = serde_json::from_slice(root).expect("a readable root");
    let ids: Vec<String> = document["signed"]["roles"]["root"]["keyids"]
        .as_array()
        .expect("identifiers")
        .iter()
        .map(|id| id.as_str().expect("an identifier").to_owned())
        .collect();
    kr_plugin_catalogue::SeedTrust::named(Vec::new(), 1, Some(ids))
}

fn enrolment_over(root: Vec<u8>, generation: &Generation) -> CatalogueResult<Enrolment> {
    Enrolment::new(
        repository(),
        RepositoryKind::Official,
        generation.metadata_url(),
        generation.targets_url(),
        root,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
}

/// A root that gives two roles one key lets whoever holds it act for both, so the host does not
/// adopt it, and says which roles and what to do. A root that gives each role a key of its own is
/// adopted. The same holds for a role that names one key under two identifiers.
#[tokio::test]
async fn kr_req_26_40_a_root_that_gives_two_roles_one_key_is_not_adopted() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let sound = Generation::build(&home.path().join("sound"), GenerationSpec::default()).await;
    enrolment_over(sound.root_bytes(), &sound).expect("a key for each role is adopted");

    let shared = Generation::build(
        &home.path().join("shared"),
        GenerationSpec {
            keys: Some(keys_that_share_one()),
            ..GenerationSpec::default()
        },
    )
    .await;
    let refusal = enrolment_over(shared.root_bytes(), &shared)
        .expect_err("a root that shares a key between two roles");
    assert_eq!(refusal.code(), ErrorCode::RepositoryUntrusted);
    let text = refusal.to_string();
    assert!(
        text.contains("snapshot") && text.contains("timestamp") && text.contains("key of its own"),
        "{text}"
    );

    // The targets role names its key a second time under another identifier.
    let mut document: serde_json::Value =
        serde_json::from_slice(&sound.root_bytes()).expect("a readable root");
    let targets_id = document["signed"]["roles"]["targets"]["keyids"][0]
        .as_str()
        .expect("an identifier")
        .to_owned();
    // A second description of the same key: a member added to it gives it another identifier, which
    // the client accepts, and leaves the key as it was.
    let mut key = document["signed"]["keys"][&targets_id].clone();
    key["note"] = serde_json::json!("a second description of the same key");
    let alias: String = serde_json::from_value::<tough::schema::key::Key>(key.clone())
        .expect("a key")
        .key_id()
        .expect("an identifier")
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    document["signed"]["keys"][&alias] = key;
    document["signed"]["roles"]["targets"]["keyids"]
        .as_array_mut()
        .expect("identifiers")
        .push(serde_json::json!(alias));
    let refusal = enrolment_over(serde_json::to_vec(&document).expect("a root"), &sound)
        .expect_err("one key under two identifiers");
    let text = refusal.to_string();
    assert!(
        text.contains("two identifiers") && text.contains("targets"),
        "{text}"
    );
    // Two identifiers are not two signatures, and the root is refused before one is counted.
    assert!(!text.contains("counts it twice"), "{text}");
}

/// A rotation to a root that gives two roles one key is refused before the root is kept: the
/// client verified the chain, the host does not keep the result, and the repository stays on the
/// root and the generation it was on.
#[tokio::test]
async fn kr_req_26_40_a_rotation_to_a_root_that_shares_a_key_is_refused_before_it_is_kept() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = Generation::build(home.path(), GenerationSpec::default()).await;
    let mut catalogue = enrolled(
        home.path(),
        &generation,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .await;
    catalogue.sync(&repository()).await.expect("generation 1");
    let before = catalogue
        .repository(&repository())
        .expect("readable")
        .expect("enrolled")
        .root;

    generation
        .rotate_to(GenerationSpec {
            generation: 2,
            root_version: 2,
            keys: Some(keys_that_share_one()),
            ..GenerationSpec::default()
        })
        .await;
    let refusal = catalogue
        .sync(&repository())
        .await
        .expect_err("a rotation to a root that shares a key");
    assert_eq!(refusal.code(), ErrorCode::RepositoryUntrusted);
    let text = refusal.to_string();
    assert!(
        text.contains("snapshot") && text.contains("timestamp"),
        "{text}"
    );
    assert_eq!(
        catalogue
            .repository(&repository())
            .expect("readable")
            .expect("enrolled")
            .root,
        before,
        "the root the repository was on is the one it is still on"
    );
    assert_eq!(
        catalogue
            .active(&repository())
            .expect("enrolled")
            .map(|active| active.generation),
        Some(1),
        "and so is its generation"
    );
}

/// A bundle whose root gives two roles one key is not a root the build trusts, whatever key
/// identifiers the build names, so the seed enrols nothing from it and says which roles share the
/// key. A bundle whose root gives each role a key of its own is seeded.
#[tokio::test]
async fn kr_req_26_40_a_seed_over_a_root_that_shares_a_key_enrols_nothing() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let mut catalogue =
        Catalogue::open(&home.path().join("catalogue"), local()).expect("a catalogue");
    catalogue.set_fetches_network(false);

    let shared = Generation::build(
        &home.path().join("shared"),
        GenerationSpec {
            keys: Some(keys_that_share_one()),
            ..GenerationSpec::default()
        },
    )
    .await;
    let bundle = support::seed_bundle_trusting(&shared, trusting(&shared.root_bytes_highest()));
    let outcome = catalogue
        .seed(&bundle, environment(), RepositoryBudgets::defaults())
        .await;
    assert!(
        !outcome.enrolled && !outcome.committed,
        "{}",
        outcome.report()
    );
    assert!(
        outcome
            .notes
            .iter()
            .any(|note| note.contains("snapshot") && note.contains("timestamp")),
        "{}",
        outcome.report()
    );
    assert!(
        catalogue.repositories().expect("readable").is_empty(),
        "nothing was enrolled"
    );

    let sound = Generation::build(&home.path().join("sound"), GenerationSpec::default()).await;
    let outcome = catalogue
        .seed(
            &support::seed_bundle(&sound),
            environment(),
            RepositoryBudgets::defaults(),
        )
        .await;
    assert!(outcome.enrolled, "{}", outcome.report());
}

/// A load that moves to a root that gives two roles one key and then fails is not kept at that
/// root: the repository stays on the root it was on, and the refusal names the roles that share
/// the key rather than the failure that ended the load.
#[tokio::test]
async fn kr_req_26_40_a_load_that_moves_to_a_root_that_shares_a_key_and_fails_keeps_the_old_root() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = Generation::build(home.path(), GenerationSpec::default()).await;
    let mut catalogue = enrolled(
        home.path(),
        &generation,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .await;
    catalogue.sync(&repository()).await.expect("generation 1");
    let before = catalogue
        .repository(&repository())
        .expect("readable")
        .expect("enrolled")
        .root;

    generation
        .rotate_to(GenerationSpec {
            generation: 2,
            root_version: 2,
            keys: Some(keys_that_share_one()),
            ..GenerationSpec::default()
        })
        .await;
    std::fs::remove_file(generation.metadata_dir().join("timestamp.json"))
        .expect("the timestamp is withheld, so the load fails after it reached the new root");
    let refusal = catalogue
        .sync(&repository())
        .await
        .expect_err("a load that ends at a root that shares a key");
    let text = refusal.to_string();
    assert!(
        text.contains("snapshot") && text.contains("timestamp"),
        "{text}"
    );
    assert_eq!(
        catalogue
            .repository(&repository())
            .expect("readable")
            .expect("enrolled")
            .root,
        before,
        "the root the repository was on is the one it is still on"
    );
}

// ---------------------------------------------------------------------------------------------
// KR-REQ-11.08: a publisher's name is held by one root
// ---------------------------------------------------------------------------------------------

fn named(id: &str) -> RepositoryId {
    RepositoryId::new(id).expect("a valid repository identifier")
}

/// Enrols `generation` as `id`, on the root it ships.
fn enrol_as(catalogue: &mut Catalogue, id: &str, kind: RepositoryKind, generation: &Generation) {
    enrol_on(catalogue, id, kind, generation, generation.root_bytes());
}

/// Enrols `generation`'s repository as `id` on `root`.
fn enrol_on(
    catalogue: &mut Catalogue,
    id: &str,
    kind: RepositoryKind,
    generation: &Generation,
    root: Vec<u8>,
) {
    let enrolment = Enrolment::new(
        named(id),
        kind,
        generation.metadata_url(),
        generation.targets_url(),
        root,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .expect("an enrollable repository");
    catalogue.enrol(enrolment, true).expect("adopted");
}

/// The directory of the example package published by `publisher`.
fn package_under(publisher: &str, directory: &std::path::Path) -> std::path::PathBuf {
    let presentation = kr_plugin_sdk::example::example_presentation_json();
    let mut manifest = kr_plugin_sdk::example::example_manifest_for(presentation.as_bytes());
    manifest.publisher_id =
        kr_plugin_sdk::ids::PublisherId::new(publisher).expect("a publisher identifier");
    std::fs::create_dir_all(directory).expect("a directory");
    let mut text = serde_json::to_string_pretty(&manifest).expect("a manifest");
    text.push('\n');
    std::fs::write(directory.join(kr_plugin_sdk::package::MANIFEST_FILE), text).expect("writable");
    std::fs::write(
        directory.join(kr_plugin_sdk::package::PRESENTATION_FILE),
        presentation,
    )
    .expect("writable");
    directory.to_path_buf()
}

async fn install_from(
    catalogue: &mut Catalogue,
    repository: &RepositoryId,
    digest: PayloadDigest,
) -> CatalogueResult<Installation> {
    catalogue
        .install(
            repository,
            environment(),
            &plugin(),
            &version(),
            digest,
            InstallationGrant::none(),
        )
        .await
}

fn refused_for_a_held_name(refusal: &CatalogueError, publisher: &str, holder: &str) {
    assert_eq!(refusal.code(), ErrorCode::RepositoryUntrusted, "{refusal}");
    let text = refusal.to_string();
    assert!(
        text.contains(publisher) && text.contains(holder),
        "the refusal names the publisher and who holds it: {text}"
    );
}

/// A package whose publisher's name is held by the root of another repository is not listed by a
/// repository under a root of its own, because a plugin identifier is the publisher's name and the
/// name, and what that repository lists could replace what the other installed. A repository under
/// the same root (a mirror), and one under another root with another publisher, are not affected.
#[tokio::test]
async fn kr_req_11_08_a_publisher_name_another_root_holds_is_refused_to_a_second_repository() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let official = Generation::build(home.path(), GenerationSpec::default()).await;
    let mut catalogue = enrolled(
        home.path(),
        &official,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .await;
    catalogue
        .sync(&repository())
        .await
        .expect("the official generation");

    let mirror = Generation::build(
        &home.path().join("mirror"),
        GenerationSpec {
            keys: Some(official.keys()),
            ..GenerationSpec::default()
        },
    )
    .await;
    enrol_as(&mut catalogue, "mirror", RepositoryKind::Mirror, &mirror);
    catalogue
        .sync(&named("mirror"))
        .await
        .expect("the same root may list the same publisher");

    let acme = Generation::build(
        &home.path().join("acme"),
        GenerationSpec {
            package: Some(package_under("acme", &home.path().join("acme-package"))),
            ..GenerationSpec::default()
        },
    )
    .await;
    enrol_as(&mut catalogue, "acme", RepositoryKind::Community, &acme);
    catalogue
        .sync(&named("acme"))
        .await
        .expect("another root may list another publisher");

    let vendor = Generation::build(&home.path().join("vendor"), GenerationSpec::default()).await;
    enrol_as(&mut catalogue, "vendor", RepositoryKind::Vendor, &vendor);
    let refusal = catalogue
        .sync(&named("vendor"))
        .await
        .expect_err("another root lists the publisher the official root holds");
    refused_for_a_held_name(&refusal, "kalareach", "official");
    assert_eq!(
        catalogue.active(&named("vendor")).expect("enrolled"),
        None,
        "nothing of it was activated"
    );
}

/// What was installed from a repository keeps its publisher's name held after the repository is
/// removed, by the root the repository was on.
#[tokio::test]
async fn kr_req_11_08_an_installed_package_keeps_its_publishers_name_after_its_repository_is_removed()
 {
    let home = tempfile::tempdir().expect("a temporary directory");
    let official = Generation::build(home.path(), GenerationSpec::default()).await;
    let mut catalogue = installed_catalogue(home.path(), &official).await;
    catalogue.remove_repository(&repository()).expect("removed");

    let vendor = Generation::build(&home.path().join("vendor"), GenerationSpec::default()).await;
    enrol_as(&mut catalogue, "vendor", RepositoryKind::Vendor, &vendor);
    let refusal = catalogue
        .sync(&named("vendor"))
        .await
        .expect_err("another root lists the publisher of what is installed");
    refused_for_a_held_name(&refusal, "kalareach", "official");

    enrol_as(&mut catalogue, "again", RepositoryKind::Mirror, &official);
    catalogue
        .sync(&named("again"))
        .await
        .expect("the root the package was installed under lists it again");
}

/// A root the official repository rotates to, verified through the chain its old root signs, keeps
/// the official repository's publisher names: another root still cannot list them, the official
/// repository is not refused, and a mirror that held the old root is accepted once it follows.
#[tokio::test]
async fn kr_req_11_08_a_rotation_of_the_official_root_keeps_its_publisher_names() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let official = Generation::build(home.path(), GenerationSpec::default()).await;
    let first_root = official.root_bytes();
    let mut catalogue = enrolled(
        home.path(),
        &official,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .await;
    catalogue
        .sync(&repository())
        .await
        .expect("the first generation");
    let vendor = Generation::build(&home.path().join("vendor"), GenerationSpec::default()).await;
    enrol_as(&mut catalogue, "vendor", RepositoryKind::Vendor, &vendor);

    official
        .rotate_to(GenerationSpec {
            generation: 2,
            root_version: 2,
            ..GenerationSpec::default()
        })
        .await;
    catalogue
        .sync(&repository())
        .await
        .expect("the official repository follows its own rotation");
    let refusal = catalogue
        .sync(&named("vendor"))
        .await
        .expect_err("the rotation did not release the name");
    refused_for_a_held_name(&refusal, "kalareach", "official");

    enrol_on(
        &mut catalogue,
        "mirror",
        RepositoryKind::Mirror,
        &official,
        first_root,
    );
    catalogue
        .sync(&named("mirror"))
        .await
        .expect("a mirror that held the old root follows the rotation and shares the new one");
}

/// An installation is made from the root the repository is on. A repository that has not yet
/// followed a rotation its sibling under the same root has is installed from after it synchronises.
#[tokio::test]
async fn kr_req_11_08_an_installation_waits_for_a_repository_that_has_not_followed_a_rotation() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let official = Generation::build(home.path(), GenerationSpec::default()).await;
    let mut catalogue = enrolled(
        home.path(),
        &official,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .await;
    enrol_as(&mut catalogue, "mirror", RepositoryKind::Mirror, &official);
    catalogue.sync(&repository()).await.expect("official");
    catalogue.sync(&named("mirror")).await.expect("mirror");

    official
        .rotate_to(GenerationSpec {
            generation: 2,
            root_version: 2,
            ..GenerationSpec::default()
        })
        .await;
    catalogue
        .sync(&repository())
        .await
        .expect("the official repository follows its rotation");

    let mirror = named("mirror");
    let refusal = install_from(&mut catalogue, &mirror, official.manifest_digest())
        .await
        .expect_err("the mirror is still on the old root");
    refused_for_a_held_name(&refusal, "kalareach", "official");
    assert!(
        refusal.to_string().contains("synchronise it"),
        "a repository that lags is told to catch up, not to remove the one ahead: {refusal}"
    );
    catalogue
        .sync(&named("mirror"))
        .await
        .expect("the mirror follows the rotation");
    install_from(&mut catalogue, &mirror, official.manifest_digest())
        .await
        .expect("and is installed from once it shares the new root");
}

/// Runs one step of the test's own at the first index document a sync of the repository writes,
/// after the sync has made its early checks and before the generation is activated: where another
/// process can synchronise a repository in between.
struct BeforeTheIndex {
    then: std::sync::Mutex<Option<Step>>,
}

impl Authority for BeforeTheIndex {
    fn check(&self) -> CatalogueResult<()> {
        Ok(())
    }

    fn commit(
        &self,
        effect: &Effect,
        commit: &mut dyn FnMut() -> CatalogueResult<()>,
    ) -> CatalogueResult<()> {
        if matches!(effect, Effect::Index(_)) {
            let then = self.then.lock().expect("the step").take();
            if let Some(then) = then {
                then();
            }
        }
        commit()
    }

    fn owner_confirmed(&self) -> bool {
        false
    }
}

/// Synchronises `id` in a catalogue of its own on `home`, as another process would.
fn sync_elsewhere(home: &std::path::Path, id: RepositoryId) -> Step {
    let directory = home.join("catalogue");
    Box::new(move || {
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("a runtime");
            let mut other = Catalogue::open(&directory, local()).expect("a second catalogue");
            runtime
                .block_on(other.sync(&id))
                .expect("the other process synchronises");
        })
        .join()
        .expect("the other process finished");
    })
}

/// A publisher's name that no repository holds when a sync makes its early check is held, by the
/// time the sync commits, by another root that synchronised in between: the commit refuses, and
/// nothing is activated.
#[tokio::test]
async fn kr_req_11_08_a_sync_refuses_a_name_another_root_took_before_its_commit() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let official = Generation::build(home.path(), GenerationSpec::default()).await;
    let mut catalogue = enrolled(
        home.path(),
        &official,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .await;
    let vendor = Generation::build(&home.path().join("vendor"), GenerationSpec::default()).await;
    enrol_as(&mut catalogue, "vendor", RepositoryKind::Vendor, &vendor);

    let racing = BeforeTheIndex {
        then: std::sync::Mutex::new(Some(sync_elsewhere(home.path(), repository()))),
    };
    let refusal = catalogue
        .sync_with(&named("vendor"), &mut Change::new(&racing))
        .await
        .expect_err("the official root came to hold the name while this sync ran");
    refused_for_a_held_name(&refusal, "kalareach", "official");
    assert_eq!(
        catalogue.active(&named("vendor")).expect("enrolled"),
        None,
        "nothing of it was activated"
    );
    assert!(
        catalogue.active(&repository()).expect("enrolled").is_some(),
        "the repository that held the name is as it synchronised"
    );
}

/// The directory of a package `name` published by `publisher`.
fn package_named(publisher: &str, name: &str, directory: &std::path::Path) -> std::path::PathBuf {
    let presentation = kr_plugin_sdk::example::example_presentation_json();
    let mut manifest = kr_plugin_sdk::example::example_manifest_for(presentation.as_bytes());
    manifest.publisher_id =
        kr_plugin_sdk::ids::PublisherId::new(publisher).expect("a publisher identifier");
    manifest.plugin_name = kr_plugin_sdk::ids::PluginName::new(name).expect("a plugin name");
    std::fs::create_dir_all(directory).expect("a directory");
    let mut text = serde_json::to_string_pretty(&manifest).expect("a manifest");
    text.push('\n');
    std::fs::write(directory.join(kr_plugin_sdk::package::MANIFEST_FILE), text).expect("writable");
    std::fs::write(
        directory.join(kr_plugin_sdk::package::PRESENTATION_FILE),
        presentation,
    )
    .expect("writable");
    directory.to_path_buf()
}

/// A package's publisher name that no repository holds when an installation makes its early check
/// is held, by the time the installation commits, by another root: the build's own repository,
/// which the seed enrols whatever else holds the name, was seeded while the package was fetched.
/// The commit refuses, and nothing is installed.
#[tokio::test]
async fn kr_req_11_08_an_installation_refuses_a_name_another_root_took_before_its_commit() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let mut catalogue =
        Catalogue::open(&home.path().join("catalogue"), local()).expect("a catalogue");
    let vendor = Generation::build(
        &home.path().join("vendor"),
        GenerationSpec {
            package: Some(package_named(
                "kalareach",
                "vendored",
                &home.path().join("vendor-package"),
            )),
            ..GenerationSpec::default()
        },
    )
    .await;
    enrol_as(&mut catalogue, "vendor", RepositoryKind::Vendor, &vendor);
    catalogue
        .sync(&named("vendor"))
        .await
        .expect("no other root holds the name yet");

    let official =
        Generation::build(&home.path().join("official"), GenerationSpec::default()).await;
    let bundle = support::seed_bundle(&official);
    let directory = home.path().join("catalogue");
    let seeding: Step = Box::new(move || {
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("a runtime");
            let mut other = Catalogue::open(&directory, local()).expect("a second catalogue");
            other.set_fetches_network(false);
            let outcome =
                runtime.block_on(other.seed(&bundle, environment(), RepositoryBudgets::defaults()));
            assert!(outcome.enrolled, "{}", outcome.report());
        })
        .join()
        .expect("the other process finished");
    });
    catalogue.set_transport(Arc::new(Interrupting {
        at: "/packages/",
        then: Arc::new(std::sync::Mutex::new(Some(seeding))),
    }));
    let vendored = PluginId::new("kalareach/vendored").expect("a plugin identifier");
    let refusal = catalogue
        .install(
            &named("vendor"),
            environment(),
            &vendored,
            &version(),
            vendor.manifest_digest(),
            InstallationGrant::none(),
        )
        .await
        .expect_err("the build's repository came to hold the name while the package was fetched");
    refused_for_a_held_name(&refusal, "kalareach", "official");
    assert!(
        catalogue
            .installation(environment(), &vendored)
            .expect("readable")
            .is_none(),
        "nothing was installed"
    );
}

/// A name held by a removed repository whose installation stays is held against every root, the
/// repository's own included, when the checkpoint it left is gone: a record that cannot be read
/// does not release the name. Removing the installation releases it.
#[tokio::test]
async fn kr_req_11_08_a_name_whose_removed_repository_left_no_checkpoint_stays_held() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let official = Generation::build(home.path(), GenerationSpec::default()).await;
    let mut catalogue = installed_catalogue(home.path(), &official).await;
    let checkpoint = catalogue
        .store(&repository())
        .expect("a store")
        .datastore()
        .join("root.json");
    catalogue.remove_repository(&repository()).expect("removed");
    std::fs::remove_file(&checkpoint).expect("the checkpoint is removable");

    enrol_as(&mut catalogue, "again", RepositoryKind::Mirror, &official);
    let refusal = catalogue
        .sync(&named("again"))
        .await
        .expect_err("the name is held by a repository whose root is not known");
    refused_for_a_held_name(&refusal, "kalareach", "official");
    let vendor = Generation::build(&home.path().join("vendor"), GenerationSpec::default()).await;
    enrol_as(&mut catalogue, "vendor", RepositoryKind::Vendor, &vendor);
    let refusal = catalogue
        .sync(&named("vendor"))
        .await
        .expect_err("and against another root");
    refused_for_a_held_name(&refusal, "kalareach", "official");

    catalogue
        .uninstall(environment(), &plugin())
        .expect("the installation is removed");
    catalogue
        .sync(&named("again"))
        .await
        .expect("nothing holds the name now");
}

/// A repository that follows a verified rotation is not held back by a repository still on the
/// root it left, for as long as that one has not followed: each of its syncs after the rotation,
/// not only the one that made it, is accepted, and the repository that stayed follows when it
/// synchronises.
#[tokio::test]
async fn kr_req_11_08_syncs_after_a_rotation_are_not_held_by_a_repository_on_the_old_root() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let official = Generation::build(home.path(), GenerationSpec::default()).await;
    let mut catalogue = enrolled(
        home.path(),
        &official,
        RepositoryBudgets::defaults(),
        CapabilityCeiling::default_ceiling(),
    )
    .await;
    enrol_as(&mut catalogue, "mirror", RepositoryKind::Mirror, &official);
    catalogue.sync(&repository()).await.expect("official");
    catalogue.sync(&named("mirror")).await.expect("mirror");

    let renewed = KeySet::generate();
    for generation in [2, 3] {
        official
            .rotate_to(GenerationSpec {
                generation,
                root_version: 2,
                keys: Some(renewed.clone()),
                ..GenerationSpec::default()
            })
            .await;
        catalogue
            .sync(&repository())
            .await
            .unwrap_or_else(|refusal| {
                panic!("generation {generation}, the mirror is still on the old root: {refusal}")
            });
    }
    assert_eq!(
        catalogue
            .active(&repository())
            .expect("enrolled")
            .map(|active| active.generation),
        Some(3)
    );
    install_from(&mut catalogue, &repository(), official.manifest_digest())
        .await
        .expect("an installation from the repository that followed is accepted too");

    catalogue
        .sync(&named("mirror"))
        .await
        .expect("the mirror follows the rotation and shares the new root");
}
