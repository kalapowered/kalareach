//! The tester catalogue: what a build that does not honour its mark leaves out, what is refused
//! for it, and that every rule is inert where no mark stands.
//!
//! The generations are signed in memory, as the rest of the suite's are. The tester set is given
//! by the named-trust form: nothing compiled here names a tester key.

// Each suite that includes the support module uses what it needs of it.
#[allow(dead_code)]
mod support;

use std::sync::Arc;

use kr_plugin_catalogue::tester::{self, TesterPin, TesterSet};
use kr_plugin_catalogue::transport::RepositoryTransport;
use kr_plugin_catalogue::{
    CapabilityCeiling, Catalogue, CatalogueError, Enrolment, Installation, LiveRelease,
    NotAdmittedReason, ReleaseOrigin, ReleaseState, RepositoryId, RepositoryKind, SeedTrust,
    this_host,
};
use kr_plugin_sdk::capability::PluginCapability;
use kr_plugin_sdk::digest::PayloadDigest;
use kr_plugin_sdk::ids::PluginId;
use kr_plugin_sdk::limits::RepositoryBudgets;
use kr_protocol::ids::EnvironmentId;
use kr_protocol::scalars::Uuid;

use support::{Generation, GenerationSpec, seed_bundle, seed_bundle_trusting, tester_trust_of};

fn environment() -> EnvironmentId {
    EnvironmentId::new(Uuid::NIL)
}

fn plugin() -> PluginId {
    PluginId::new("kalareach/example-declarative").expect("a valid plugin identifier")
}

fn offline(home: &std::path::Path) -> Catalogue {
    let transport = Arc::new(RepositoryTransport::local_only(
        "a test reads its repositories from disk",
    ));
    let mut catalogue = Catalogue::open(&home.join("catalogue"), transport).expect("a catalogue");
    catalogue.set_fetches_network(false);
    catalogue
}

async fn adapter(home: &std::path::Path) -> Generation {
    Generation::build(
        home,
        GenerationSpec {
            generation: 1,
            capabilities: vec![
                PluginCapability::MetadataMatch,
                PluginCapability::DeclarativePresentation,
                PluginCapability::BrokerSemanticEvents,
            ],
            ..GenerationSpec::default()
        },
    )
    .await
}

fn no_tester_set() -> SeedTrust {
    SeedTrust::named(Vec::new(), 1, None)
}

fn another_tester_set() -> SeedTrust {
    no_tester_set().with_tester(TesterSet::new(
        vec!["not-this-roots-key".to_owned()],
        1,
        TesterPin::new(Vec::new()),
    ))
}

/// A store seeded under a tester root, read by a build that knows that tester set.
async fn tester_store(home: &std::path::Path) -> (Catalogue, Generation, Installation) {
    let generation = adapter(home).await;
    let trust = tester_trust_of(&generation.root_bytes_highest());
    let mut catalogue = offline(home);
    catalogue.trust_as(trust.clone());
    let outcome = catalogue
        .seed(
            &seed_bundle_trusting(&generation, trust),
            environment(),
            RepositoryBudgets::defaults(),
        )
        .await;
    assert!(outcome.failure.is_none(), "{}", outcome.report());
    let installation = catalogue
        .installation(environment(), &plugin())
        .expect("records")
        .expect("the seed installed the package");
    (catalogue, generation, installation)
}

/// A release of the installation's enrolment that a worker still holds and no installation
/// describes any more.
fn earlier_release(installation: &Installation) -> LiveRelease {
    LiveRelease {
        plugin_id: installation.plugin_id.clone(),
        publisher_id: installation.publisher_id.clone(),
        version: installation.version.clone(),
        package_digest: PayloadDigest::of(b"an earlier release"),
        origin: ReleaseOrigin::of(installation),
    }
}

fn states(catalogue: &Catalogue, live: &[LiveRelease]) -> Vec<ReleaseState> {
    catalogue
        .admission_plan(environment(), live, &this_host())
        .expect("a plan")
        .releases()
        .to_vec()
}

/// A build that does not honour the mark gives every release of the enrolment, the installed one
/// and one a binding still holds, an empty cap and an end at the next boundary, and leaves the
/// package out with the reason. The control: a build that knows the tester set gives the caps.
#[tokio::test]
async fn a_build_without_the_tester_set_leaves_every_release_of_a_tester_enrolment_out() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let (mut catalogue, generation, installation) = tester_store(home.path()).await;
    let live = [earlier_release(&installation)];

    let honoured = states(&catalogue, &live);
    assert_eq!(honoured.len(), 2);
    assert!(honoured.iter().all(|state| !state.ends_at_next_boundary));
    assert!(
        honoured
            .iter()
            .any(|state| state.grant_cap.contains(&PluginCapability::MetadataMatch)),
        "the control: the installed release holds its grants"
    );

    // The same store, read by a build with no tester set, before any seed has run.
    catalogue.trust_as(no_tester_set());
    let left_out = states(&catalogue, &live);
    assert_eq!(left_out.len(), 2);
    for state in &left_out {
        assert!(state.grant_cap.is_empty(), "an empty cap: {state:?}");
        assert!(state.ends_at_next_boundary, "an end at the next boundary");
    }
    let admissions = catalogue
        .admissions(environment(), &live, &this_host())
        .expect("admissions");
    assert!(admissions.packages.is_empty());
    assert!(admissions.not_admitted.iter().any(|left| left.reason
        == NotAdmittedReason::TesterCatalogueNotTrusted
        && left.detail().contains(tester::NOT_TRUSTED)));
    assert!(catalogue.standing(&installation, None).is_some());

    // A tester build whose set does not name this root leaves it out too.
    catalogue.trust_as(another_tester_set());
    assert!(states(&catalogue, &live)[0].ends_at_next_boundary);
    drop(generation);
}

/// In a build WITH a tester set, an enrolment the development seed made, whose root the build does
/// not trust, is left out; the same store read by a build with no tester set is as it was.
#[tokio::test]
async fn a_tester_build_leaves_a_development_seeded_store_out() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = adapter(home.path()).await;
    let mut catalogue = offline(home.path());
    let outcome = catalogue
        .seed(
            &seed_bundle(&generation),
            environment(),
            RepositoryBudgets::defaults(),
        )
        .await;
    assert!(outcome.failure.is_none(), "{}", outcome.report());
    let installation = catalogue
        .installation(environment(), &plugin())
        .expect("records")
        .expect("installed");

    catalogue.trust_as(no_tester_set());
    let before = states(&catalogue, &[]);
    assert!(
        before[0]
            .grant_cap
            .contains(&PluginCapability::MetadataMatch)
    );
    assert!(!before[0].ends_at_next_boundary);
    assert!(catalogue.standing(&installation, None).is_none());

    catalogue.trust_as(another_tester_set());
    let after = states(&catalogue, &[]);
    assert!(after[0].grant_cap.is_empty());
    assert!(after[0].ends_at_next_boundary);
}

/// The revision follows what the build honours: it rises once when the standing changes, a worker
/// that outlived the daemon is sent the admissions again, and it stays where nothing changed.
#[tokio::test]
async fn the_admission_revision_rises_once_when_the_standing_changes() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let (mut catalogue, _generation, _installation) = tester_store(home.path()).await;
    let owner = kr_plugin_catalogue::Owner::acting();
    let revision = catalogue.admission_revision().expect("a revision");

    assert!(!catalogue.settle_tester_standing(&owner).expect("settles"));
    assert_eq!(catalogue.admission_revision().expect("revision"), revision);

    catalogue.trust_as(no_tester_set());
    assert!(catalogue.settle_tester_standing(&owner).expect("settles"));
    assert_eq!(
        catalogue.admission_revision().expect("revision"),
        revision + 1
    );
    assert!(!catalogue.settle_tester_standing(&owner).expect("settles"));
    assert_eq!(
        catalogue.admission_revision().expect("revision"),
        revision + 1,
        "the same standing moves nothing"
    );

    // The build that honours the mark again: the revision follows that too.
    let generation_root = catalogue.repositories().expect("records")[0].root.clone();
    catalogue.trust_as(tester_trust_of(&generation_root));
    assert!(catalogue.settle_tester_standing(&owner).expect("settles"));
    assert_eq!(
        catalogue.admission_revision().expect("revision"),
        revision + 2
    );
}

/// A repository sync of an enrolment with the mark is refused inside the sync, before
/// reachability is asked, with the words that say why; so is the sync of a second enrolment whose
/// root names a key of the tester set, which carries no mark.
#[tokio::test]
async fn a_tester_enrolment_is_never_synchronised() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let (mut catalogue, generation, _installation) = tester_store(home.path()).await;
    let official = RepositoryId::new("official").expect("an identifier");
    let refused = catalogue.sync(&official).await.expect_err("refused");
    assert!(
        matches!(&refused, CatalogueError::Untrusted { detail } if detail.contains(tester::REFUSAL)),
        "{refused}"
    );

    let second = RepositoryId::new("second").expect("an identifier");
    catalogue
        .enrol(
            Enrolment::new(
                second.clone(),
                RepositoryKind::Community,
                url::Url::parse("https://example.invalid/metadata/").expect("an address"),
                url::Url::parse("https://example.invalid/targets/").expect("an address"),
                generation.root_bytes_highest(),
                RepositoryBudgets::defaults(),
                CapabilityCeiling::default_ceiling(),
            )
            .expect("an enrolment"),
            true,
        )
        .expect("the owner's own enrolment");
    let refused = catalogue.sync(&second).await.expect_err("refused");
    assert!(
        matches!(&refused, CatalogueError::Untrusted { detail } if detail.contains(tester::REFUSAL)),
        "{refused}"
    );
}

/// Where no mark stands, nothing of these rules acts: an empty store, an owner's own enrolment
/// (one named `official` too) and a store the development seed made show no change of standing, no
/// refusal of a sync, and the caps they had.
#[tokio::test]
async fn every_rule_is_inert_where_no_mark_stands() {
    let owner = kr_plugin_catalogue::Owner::acting();

    // An empty store.
    let empty = tempfile::tempdir().expect("a temporary directory");
    let mut catalogue = offline(empty.path());
    catalogue.trust_as(another_tester_set());
    let revision = catalogue.admission_revision().expect("revision");
    assert!(!catalogue.settle_tester_standing(&owner).expect("settles"));
    assert_eq!(catalogue.admission_revision().expect("revision"), revision);

    // The owner's own enrolments of a root, one of them named official, under a build with a set.
    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = adapter(home.path()).await;
    let mut catalogue = offline(home.path());
    catalogue.trust_as(another_tester_set());
    for name in ["official", "hand-made"] {
        let id = RepositoryId::new(name).expect("an identifier");
        catalogue
            .enrol(
                Enrolment::new(
                    id.clone(),
                    RepositoryKind::Official,
                    url::Url::parse("https://example.invalid/metadata/").expect("an address"),
                    url::Url::parse("https://example.invalid/targets/").expect("an address"),
                    generation.root_bytes_highest(),
                    RepositoryBudgets::defaults(),
                    CapabilityCeiling::default_ceiling(),
                )
                .expect("an enrolment"),
                true,
            )
            .expect("the owner's own enrolment");
        let outcome = catalogue.sync(&id).await.expect_err("this host is offline");
        assert!(
            !outcome.to_string().contains(tester::REFUSAL),
            "the sync is refused for reachability, as before: {outcome}"
        );
    }
    let revision = catalogue.admission_revision().expect("revision");
    assert!(!catalogue.settle_tester_standing(&owner).expect("settles"));
    assert_eq!(catalogue.admission_revision().expect("revision"), revision);

    // A store the development seed made, read by a build with no tester set.
    let seeded = tempfile::tempdir().expect("a temporary directory");
    let generation = adapter(seeded.path()).await;
    let mut catalogue = offline(seeded.path());
    catalogue.trust_as(no_tester_set());
    let outcome = catalogue
        .seed(
            &seed_bundle(&generation),
            environment(),
            RepositoryBudgets::defaults(),
        )
        .await;
    assert!(outcome.failure.is_none(), "{}", outcome.report());
    assert!(!catalogue.settle_tester_standing(&owner).expect("settles"));
    let states = states(&catalogue, &[]);
    assert!(
        states[0]
            .grant_cap
            .contains(&PluginCapability::MetadataMatch)
    );
    assert!(!states[0].ends_at_next_boundary);
}
