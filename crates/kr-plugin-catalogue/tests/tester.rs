//! The tester catalogue: what a build that does not honour its mark leaves out, what is refused
//! for it, and that every rule is inert where no mark stands.
//!
//! The generations are signed in memory, as the rest of the suite's are. The tester set is given
//! by the named-trust form: nothing compiled here names a tester key.

// Each suite that includes the support module uses what it needs of it.
#[allow(dead_code)]
mod support;

#[path = "tester/removed_origin.rs"]
mod removed_origin;

use std::collections::BTreeSet;
use std::sync::Arc;

use kr_plugin_catalogue::tester::{self, TesterPin, TesterSet};
use kr_plugin_catalogue::transport::RepositoryTransport;
use kr_plugin_catalogue::{
    BrokerBridge, CapabilityCeiling, Catalogue, CatalogueError, Change, Enrolment, Installation,
    InstallationGrant, LiveRelease, NotAdmittedReason, Owner, ReleaseOrigin, ReleaseState,
    RepositoryId, RepositoryKind, SeedTrust, this_host,
};
use kr_plugin_sdk::capability::PluginCapability;
use kr_plugin_sdk::catalogue::{CatalogueIndex, QualifiedBuild};
use kr_plugin_sdk::digest::PayloadDigest;
use kr_plugin_sdk::ids::PluginId;
use kr_plugin_sdk::limits::RepositoryBudgets;
use kr_plugin_sdk::matching::{Architecture, OperatingSystem};
use kr_plugin_sdk::text::Label;
use kr_plugin_sdk::version::PackageVersion;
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
    let trust = tester_trust_of(&generation);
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
    // The release the build's pin holds stands. The earlier one that a binding holds is not the
    // pin's release, so even where the enrolment is honoured it ends at the next boundary.
    let installed = honoured
        .iter()
        .find(|state| state.package_digest == installation.package_digest)
        .expect("the installed release");
    assert!(
        !installed.ends_at_next_boundary,
        "the control: the installed release stands"
    );
    assert!(
        installed
            .grant_cap
            .contains(&PluginCapability::MetadataMatch),
        "the control: the installed release holds its grants"
    );

    let official = RepositoryId::new("official").expect("an identifier");
    assert!(
        catalogue.honours_enrolment(&official).expect("records"),
        "the control: a build that knows the set honours the enrolment"
    );

    // The same store, read by a build with no tester set, before any seed has run.
    catalogue.trust_as(no_tester_set());
    assert!(
        !catalogue.honours_enrolment(&official).expect("records"),
        "the doctor reads this to say once that the build does not trust the catalogue"
    );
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

/// Only the owner's removal of this exact enrolment explains the refusal.
#[tokio::test]
async fn a_tester_removal_needs_consistent_evidence_in_the_admission_snapshot() {
    let home = tempfile::tempdir().expect("a directory");
    let (mut catalogue, generation, installed) = tester_store(home.path()).await;
    let key = &installed.enrolment;
    let db = rusqlite::Connection::open(
        catalogue
            .root()
            .join(kr_plugin_catalogue::db::DATABASE_FILE),
    )
    .expect("records");
    let removal = format!("removed:{key}");
    let record = |name: &str, value: &str| {
        db.execute(
            "INSERT OR REPLACE INTO settings (name, value) VALUES (?1, ?2)",
            [name, value],
        )
        .expect("recorded");
    };
    let forget = |name: &str| {
        assert_eq!(
            db.execute("DELETE FROM settings WHERE name = ?1", [name])
                .expect("deleted"),
            1
        );
    };
    let check = |catalogue: &Catalogue, reason: NotAdmittedReason| {
        let admissions = catalogue
            .admissions(environment(), &[], &this_host())
            .expect("admissions");
        assert!(admissions.packages.is_empty());
        assert_eq!(admissions.not_admitted.len(), 1);
        assert_eq!(admissions.not_admitted[0].reason, reason);
        assert_eq!(
            admissions.not_admitted[0]
                .detail()
                .contains(tester::NOT_TRUSTED),
            reason == NotAdmittedReason::TesterCatalogueNotTrusted
        );
        assert_eq!(admissions.releases.len(), 1);
        assert!(admissions.releases[0].ends_at_next_boundary);
        assert!(admissions.releases[0].grant_cap.is_empty());
    };

    // An untrusted enrolment still exists. A planted record cannot excuse it,
    // even if the database cannot decode the enrolment.
    catalogue.trust_as(no_tester_set());
    record(&removal, "1");
    forget(&format!("seed_provenance:{key}"));
    check(&catalogue, NotAdmittedReason::TesterCatalogueNotTrusted);
    db.execute("UPDATE enrolments SET kind = 'damaged'", [])
        .expect("corrupt");
    check(&catalogue, NotAdmittedReason::TesterCatalogueNotTrusted);
    db.execute("UPDATE enrolments SET kind = 'official'", [])
        .expect("restored");
    forget(&removal);
    catalogue
        .remove_repository(&installed.repository)
        .expect("removed");
    check(&catalogue, NotAdmittedReason::TesterCatalogueNotTrusted);
    catalogue.trust_as(tester_trust_of(&generation));
    check(&catalogue, NotAdmittedReason::TesterRepositoryRemoved);

    let before = catalogue
        .admission_plan(environment(), &[], &this_host())
        .expect("a plan");
    forget(&removal);
    let other = format!(
        "removed:{}",
        kr_plugin_catalogue::EnrolmentKey::generate().expect("a key")
    );
    assert_ne!(other, removal);
    record(&other, "1");
    check(&catalogue, NotAdmittedReason::TesterCatalogueNotTrusted);
    assert_eq!(
        before.complete().expect("completed").not_admitted[0].reason,
        NotAdmittedReason::TesterRepositoryRemoved,
        "the plan keeps its own evidence"
    );
    // Two removals contradict each other. Restore the original alone before
    // testing each damaged value.
    record(&removal, "1");
    check(&catalogue, NotAdmittedReason::TesterCatalogueNotTrusted);
    forget(&other);
    check(&catalogue, NotAdmittedReason::TesterRepositoryRemoved);

    record(&removal, "0");
    check(&catalogue, NotAdmittedReason::TesterCatalogueNotTrusted);
    db.execute(
        "UPDATE settings SET value = X'FF' WHERE name = ?1",
        [&removal],
    )
    .expect("unreadable value");
    check(&catalogue, NotAdmittedReason::TesterCatalogueNotTrusted);
    record(&removal, "1");
    check(&catalogue, NotAdmittedReason::TesterRepositoryRemoved);
    for name in [
        format!("tester_left:{key}"),
        format!("seed_provenance:{key}"),
    ] {
        record(&name, "1");
        check(&catalogue, NotAdmittedReason::TesterCatalogueNotTrusted);
        forget(&name);
        check(&catalogue, NotAdmittedReason::TesterRepositoryRemoved);
    }
    db.pragma_update(None, "user_version", 2)
        .expect("wrong version");
    check(&catalogue, NotAdmittedReason::TesterCatalogueNotTrusted);
    db.pragma_update(
        None,
        "user_version",
        kr_plugin_catalogue::db::MARKED_SCHEMA_VERSION,
    )
    .expect("restored");
    check(&catalogue, NotAdmittedReason::TesterRepositoryRemoved);
    catalogue
        .set_allowed_adapters(Some(BTreeSet::new()), &Owner::acting())
        .expect("denied by policy");
    check(&catalogue, NotAdmittedReason::NotAllowed);
}

/// Overwrites every index document an enrolment's store holds with bytes that are no index, or
/// removes them, and returns how many it changed.
fn spoil_the_index_of(catalogue: &Catalogue, id: &RepositoryId, remove: bool) -> usize {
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
        if !remove {
            std::fs::write(&path, b"not an index").expect("writable");
        }
        changed += 1;
    }
    changed
}

/// A release of an enrolment this build does not honour gets its empty cap and its end whatever
/// state the index of its enrolment is in: a damaged index and a missing one leave the plan whole
/// for it, so the round that takes the grant away is sent. The control: a build that honours the
/// enrolment sends the recorded cap for the pinned release while its index cannot be read.
/// The enrolment's own record, damaged as well, stops no plan in a build with no tester set or in
/// one that has the set.
#[tokio::test]
async fn a_release_not_honoured_is_ended_whatever_state_its_index_is_in() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let (mut catalogue, generation, installation) = tester_store(home.path()).await;
    let live = [earlier_release(&installation)];
    let official = RepositoryId::new("official").expect("an identifier");

    for remove in [false, true] {
        assert!(
            spoil_the_index_of(&catalogue, &official, remove) > 0,
            "the store holds an index document"
        );
        catalogue.trust_as(tester_trust_of(&generation));
        let held_back = catalogue
            .admission_plan(environment(), &live, &this_host())
            .expect("the control: an honoured enrolment's unreadable index stops no plan");
        assert_eq!(
            held_back.withheld().len(),
            2,
            "the control: the installed release and the live one are held back"
        );
        assert_eq!(held_back.releases().len(), 2);
        let installed = state_of(
            held_back.releases(),
            &key_of_release(&held_release(&installation)),
        )
        .expect("the installed release");
        assert!(!installed.ends_at_next_boundary && installed.revocation.is_none());
        assert!(
            installed
                .grant_cap
                .contains(&PluginCapability::MetadataMatch)
        );
        let ended =
            state_of(held_back.releases(), &key_of_release(&live[0])).expect("the earlier release");
        assert_eq!(ended.package_digest, live[0].package_digest);
        assert!(
            ended.grant_cap.is_empty() && ended.ends_at_next_boundary && ended.revocation.is_none(),
            "the control: the earlier release gets the empty cap and the end: {ended:?}"
        );

        catalogue.trust_as(no_tester_set());
        let plan = catalogue.admission_plan(environment(), &live, &this_host());
        assert!(
            plan.is_ok(),
            "an unreadable index of an enrolment not honoured stops no plan: {:?}",
            plan.as_ref().err()
        );
        let releases = plan.expect("a plan").releases().to_vec();
        assert_eq!(releases.len(), 2, "the installed release and the live one");
        for state in &releases {
            assert!(state.grant_cap.is_empty(), "an empty cap: {state:?}");
            assert!(state.ends_at_next_boundary, "an end at the next boundary");
        }
    }

    // The record of the enrolment is one this build cannot read as well. A build with no tester set
    // reads none for a tester enrolment, whatever it holds, and a build with the set does not
    // honour a tester enrolment whose record it cannot read: each still makes the plan, with the
    // empty cap and the end, and the settle at the daemon's start goes on in the build with no set.
    drop(catalogue);
    let connection =
        rusqlite::Connection::open(home.path().join("catalogue").join("catalogue.sqlite3"))
            .expect("the records open");
    connection
        .busy_timeout(std::time::Duration::from_secs(30))
        .expect("a bound on the wait for the records");
    connection
        .execute("UPDATE enrolments SET kind = 'not a kind'", [])
        .expect("a record this build cannot read");
    drop(connection);
    let mut catalogue = offline(home.path());
    for (build, trust) in [
        ("with no tester set", no_tester_set()),
        ("with the tester set", tester_trust_of(&generation)),
    ] {
        catalogue.trust_as(trust);
        let plan = catalogue.admission_plan(environment(), &live, &this_host());
        assert!(
            plan.is_ok(),
            "a build {build} makes the plan over a tester enrolment's unreadable record: {:?}",
            plan.as_ref().err()
        );
        let releases = plan.expect("a plan").releases().to_vec();
        assert_eq!(
            releases.len(),
            2,
            "{build}: the installed release and the live one"
        );
        for state in &releases {
            assert!(
                state.grant_cap.is_empty(),
                "{build}: an empty cap: {state:?}"
            );
            assert!(
                state.ends_at_next_boundary,
                "{build}: an end at the next boundary"
            );
        }
    }
    catalogue.trust_as(no_tester_set());
    let settled = catalogue.settle_tester_standing(&kr_plugin_catalogue::Owner::acting());
    assert!(
        settled.is_ok(),
        "the settle reads no record of a tester enrolment in a build with no set: {settled:?}"
    );
}

/// A change of an installation's grant is refused, with the words of the index, where the index of
/// an enrolment this build honours cannot be read. For an enrolment this build does not honour its
/// release has the empty cap and the end whatever the index says, so no index is read for it and
/// the change is not refused over one.
#[tokio::test]
async fn a_grant_change_of_an_enrolment_not_honoured_is_not_refused_over_its_index() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let (mut catalogue, generation, installation) = tester_store(home.path()).await;
    let official = RepositoryId::new("official").expect("an identifier");
    assert!(
        spoil_the_index_of(&catalogue, &official, false) > 0,
        "the store holds an index document"
    );

    catalogue.trust_as(tester_trust_of(&generation));
    let refused = catalogue.set_grant(
        environment(),
        &plugin(),
        kr_plugin_catalogue::InstallationGrant::none(),
    );
    let Err(CatalogueError::StorageUnavailable { detail }) = refused else {
        panic!(
            "the control: a build that honours the enrolment refuses over its index: {refused:?}"
        );
    };
    assert!(
        detail.contains("cannot be read now") && detail.contains("official"),
        "the control: the words name the index and its catalogue: {detail}"
    );

    catalogue.trust_as(no_tester_set());
    let changed = catalogue.set_grant(
        environment(),
        &plugin(),
        kr_plugin_catalogue::InstallationGrant::none(),
    );
    assert!(
        changed.is_ok(),
        "a build that does not honour the enrolment does not refuse over its index: {changed:?}"
    );
    let changed = changed.expect("the grant change committed");
    assert_eq!(changed.package_digest, installation.package_digest);
}

/// What the generation's package asks for in the cases that change a grant: the last two need a
/// grant to be effective.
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

/// The package after a move from the tester catalogue `official` to the owner's own
/// `hand-made`, with both capabilities granted at each: a worker still holds the tester
/// catalogue's release, so the release the installation left keeps a cap that holds them. The
/// build honours the tester catalogue, and its index reads.
struct Moved {
    held: LiveRelease,
    catalogue: Catalogue,
    official: RepositoryId,
    _generations: [Generation; 2],
}

async fn moved_with_grants(home: &std::path::Path) -> Moved {
    let both = [
        PluginCapability::TerminalStream,
        PluginCapability::UpstreamAction,
    ];
    let generation = Generation::build(
        home,
        GenerationSpec {
            generation: 1,
            capabilities: ASKED.to_vec(),
            ..GenerationSpec::default()
        },
    )
    .await;
    let trust = tester_trust_of(&generation);
    let broker = Arc::new(support::HoldingBroker::default());
    let mut catalogue = Catalogue::with_broker(
        &home.join("catalogue"),
        Arc::clone(&broker) as Arc<dyn BrokerBridge>,
        Arc::new(RepositoryTransport::local_only(
            "a test reads its repositories from disk",
        )),
    )
    .expect("a catalogue");
    catalogue.set_fetches_network(false);
    catalogue.trust_as(trust.clone());
    let outcome = catalogue
        .seed(
            &seed_bundle_trusting(&generation, trust),
            environment(),
            RepositoryBudgets::defaults(),
        )
        .await;
    assert!(outcome.failure.is_none(), "{}", outcome.report());
    let official = RepositoryId::new("official").expect("an identifier");

    // The owner installs the package from the tester catalogue with both capabilities granted, and
    // a worker holds that release.
    catalogue
        .uninstall(environment(), &plugin())
        .expect("uninstalled");
    let digest = manifest_digest(&catalogue, &official);
    let from_official = catalogue
        .install_with(
            &official,
            environment(),
            &plugin(),
            &version(),
            digest,
            grant_of(&both),
            None,
            &mut Change::new(&Owner::confirming()),
        )
        .await
        .expect("installed from the tester catalogue")
        .installation;
    catalogue
        .set_enabled(environment(), &plugin(), true)
        .await
        .expect("enabled");
    broker.hold(vec![held_release(&from_official)]);

    // The package moves to the owner's own catalogue, under a later root that the tester root's keys
    // signed over (one lineage), with both capabilities granted again.
    let owners = Generation::build(
        &home.join("owners"),
        GenerationSpec {
            generation: 1,
            capabilities: ASKED.to_vec(),
            keys: None,
            root_version: 2,
            previous_keys: Some(generation.keys()),
            ..GenerationSpec::default()
        },
    )
    .await;
    let hand_made = RepositoryId::new("hand-made").expect("an identifier");
    catalogue
        .enrol(
            Enrolment::new(
                hand_made.clone(),
                RepositoryKind::Vendor,
                owners.metadata_url(),
                owners.targets_url(),
                owners.root_bytes(),
                RepositoryBudgets::defaults(),
                CapabilityCeiling::default_ceiling(),
            )
            .expect("an enrolment"),
            true,
        )
        .expect("the owner's own enrolment");
    catalogue
        .sync(&hand_made)
        .await
        .expect("a verified generation");
    let digest = manifest_digest(&catalogue, &hand_made);
    catalogue
        .install_with(
            &hand_made,
            environment(),
            &plugin(),
            &version(),
            digest,
            grant_of(&both),
            None,
            &mut Change::new(&Owner::confirming()),
        )
        .await
        .expect("installed from the owner's enrolment");
    Moved {
        held: held_release(&from_official),
        catalogue,
        official,
        _generations: [generation, owners],
    }
}

/// A withdrawal waits for the index of the tester catalogue a package moved away from only where
/// this build honours that catalogue. The control: a build that knows the tester set refuses the
/// withdrawal of upstream.action over the unreadable index, with words that name the release the
/// installation left. A build that does not honour the catalogue keeps that release's cap empty and
/// ends it whatever the index says, so the withdrawal reaches none of its bindings and commits.
#[tokio::test]
async fn a_withdrawal_is_not_held_for_the_index_of_a_left_release_of_an_enrolment_not_honoured() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let mut moved = moved_with_grants(home.path()).await;
    assert!(
        spoil_the_index_of(&moved.catalogue, &moved.official, false) > 0,
        "the tester catalogue's store holds an index document"
    );

    let refused = moved.catalogue.set_grant(
        environment(),
        &plugin(),
        grant_of(&[PluginCapability::TerminalStream]),
    );
    let Err(CatalogueError::StorageUnavailable { detail }) = refused else {
        panic!("the control: a build that honours the catalogue waits for its index: {refused:?}");
    };
    assert!(
        detail.contains("an earlier release"),
        "the control: the words name the release the installation left: {detail}"
    );

    moved.catalogue.trust_as(no_tester_set());
    let changed = moved.catalogue.set_grant(
        environment(),
        &plugin(),
        grant_of(&[PluginCapability::TerminalStream]),
    );
    assert!(
        changed.is_ok(),
        "a withdrawal is not held for the index of a catalogue this build does not honour: {changed:?}"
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

/// A start of a newer build replaces a repository's generation only where the seed manages the
/// repository and nothing pins it. The control: the repository the seed made under the tester root.
/// A pin to a generation makes the seed skip the newer bundle, and an enrolment the owner made
/// whose root names a key of the tester set is the tester catalogue's, whose sync is refused, but
/// is not the seed's: an update repairs neither.
#[tokio::test]
async fn an_update_of_the_host_repairs_only_a_repository_the_seed_manages_and_nothing_pins() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let (mut catalogue, generation, _installation) = tester_store(home.path()).await;
    let official = RepositoryId::new("official").expect("an identifier");
    assert!(
        catalogue
            .is_the_tester_catalogue(&official)
            .expect("records")
    );
    assert!(
        catalogue
            .is_updated_by_the_seed(&official)
            .expect("records"),
        "the control: the seed manages the repository and nothing pins it"
    );

    // The owner enrols the same root under a name of their own: the tester catalogue by its root,
    // and the owner's by its record.
    let mine = RepositoryId::new("mine").expect("an identifier");
    catalogue
        .enrol(
            Enrolment::new(
                mine.clone(),
                RepositoryKind::Vendor,
                generation.metadata_url(),
                generation.targets_url(),
                generation.root_bytes(),
                RepositoryBudgets::defaults(),
                CapabilityCeiling::default_ceiling(),
            )
            .expect("an enrolment"),
            true,
        )
        .expect("the owner enrols the root");
    assert!(
        catalogue.is_the_tester_catalogue(&mine).expect("records"),
        "a root that names a key of the tester set is the tester catalogue's"
    );
    assert!(
        !catalogue.is_updated_by_the_seed(&mine).expect("records"),
        "the seed did not make it, so an update of the host leaves it as it is"
    );

    // The owner pins the generation in use: a change of an enrolment keeps the pin it has, and the
    // pin is made by the command that pins.
    let in_use = catalogue
        .repository_views()
        .expect("readable")
        .into_iter()
        .find(|view| view.enrolment.id == official)
        .and_then(|view| view.active)
        .expect("the seed activated a generation");
    catalogue
        .pin(
            &official,
            Some(kr_protocol::ids::RepositoryGeneration::new(
                in_use.generation,
            )),
        )
        .expect("the owner pinned it");
    assert!(
        catalogue
            .is_the_tester_catalogue(&official)
            .expect("records")
    );
    assert!(
        !catalogue
            .is_updated_by_the_seed(&official)
            .expect("records"),
        "a pin makes the seed skip a newer bundle"
    );
}

/// The key a release's state and its holding back go under.
fn key_of_release(release: &LiveRelease) -> (PluginId, PayloadDigest, ReleaseOrigin) {
    (
        release.plugin_id.clone(),
        release.package_digest,
        release.origin.clone(),
    )
}

/// The release an installation is, as a worker would report it held.
fn held_release(installation: &Installation) -> LiveRelease {
    LiveRelease {
        package_digest: installation.package_digest,
        ..earlier_release(installation)
    }
}

/// Whether `releases` holds a state for the release under `key`.
fn state_of<'a>(
    releases: &'a [ReleaseState],
    key: &(PluginId, PayloadDigest, ReleaseOrigin),
) -> Option<&'a ReleaseState> {
    releases.iter().find(|state| {
        (
            state.plugin_id.clone(),
            state.package_digest,
            state.origin.clone(),
        ) == *key
    })
}

/// A catalogue of the tester set's own, reopened with a broker that reports `held` live: a release
/// that an installation leaves while it is held keeps the cap that was recorded for it.
async fn tester_store_holding(
    home: &std::path::Path,
) -> (
    Catalogue,
    Generation,
    Installation,
    Arc<support::HoldingBroker>,
) {
    let (catalogue, generation, installation) = tester_store(home).await;
    drop(catalogue);
    let broker = Arc::new(support::HoldingBroker::default());
    let mut catalogue = Catalogue::with_broker(
        &home.join("catalogue"),
        Arc::clone(&broker) as Arc<dyn BrokerBridge>,
        Arc::new(RepositoryTransport::local_only(
            "a test reads its repositories from disk",
        )),
    )
    .expect("a catalogue");
    catalogue.set_fetches_network(false);
    catalogue.trust_as(tester_trust_of(&generation));
    (catalogue, generation, installation, broker)
}

/// What an index document held, to put it back.
type Documents = Vec<(std::path::PathBuf, Vec<u8>)>;

/// Every index document an enrolment's store holds.
fn index_documents_of(catalogue: &Catalogue, id: &RepositoryId) -> Documents {
    let store = catalogue.store(id).expect("enrolled");
    let directory = store
        .index_path(PayloadDigest::of(b"any document"))
        .parent()
        .expect("the index directory")
        .to_path_buf();
    std::fs::read_dir(&directory)
        .expect("the index directory is there")
        .map(|document| {
            let path = document.expect("an entry").path();
            let bytes = std::fs::read(&path).expect("readable");
            (path, bytes)
        })
        .collect()
}

/// Puts the documents back, as a repair of the files does: no record changes.
fn repair(documents: &Documents) {
    for (path, bytes) in documents {
        let _ = std::fs::remove_file(path);
        std::fs::write(path, bytes).expect("writable");
    }
}

/// Two enrolments that this build honours, each holding one release of the package: `official`,
/// the tester catalogue, and `hand-made`, the owner's own under a root of its own.
struct Mixed {
    catalogue: Catalogue,
    official: RepositoryId,
    /// What is installed now.
    installed: Installation,
    /// The release of the other enrolment, which a worker still holds.
    held: LiveRelease,
    _generations: [Generation; 2],
}

impl Mixed {
    /// The key of the release that comes through `official`.
    fn official_key(&self) -> (PluginId, PayloadDigest, ReleaseOrigin) {
        if self.installed.repository == self.official {
            key_of_release(&held_release(&self.installed))
        } else {
            key_of_release(&self.held)
        }
    }

    /// The key of the release that comes through `hand-made`.
    fn owners_key(&self) -> (PluginId, PayloadDigest, ReleaseOrigin) {
        if self.installed.repository == self.official {
            key_of_release(&self.held)
        } else {
            key_of_release(&held_release(&self.installed))
        }
    }
}

/// Builds the two enrolments, with the package installed from `official` where
/// `installed_from_official` and from `hand-made` otherwise, and the other's release held live.
/// The installation is enabled: an install leaves a package disabled, and a disabled installation
/// is a release the host's own records end, which these cases must not rest on.
async fn mixed_store(home: &std::path::Path, installed_from_official: bool) -> Mixed {
    let (mut catalogue, generation, from_official, broker) = tester_store_holding(home).await;
    let official = RepositoryId::new("official").expect("an identifier");
    if !installed_from_official {
        // The release of `official` is the one that stays held when the package moves away.
        broker.hold(vec![held_release(&from_official)]);
    }
    catalogue
        .uninstall(environment(), &plugin())
        .expect("uninstalled");
    let owners = Generation::build(
        &home.join("owners"),
        GenerationSpec {
            generation: 1,
            capabilities: vec![
                PluginCapability::MetadataMatch,
                PluginCapability::DeclarativePresentation,
                PluginCapability::BrokerSemanticEvents,
            ],
            // A root that names a key of the tester set is the tester catalogue's, and its sync is
            // refused: this root names keys of its own. The tester catalogue holds the package's
            // publisher, which no other root may hold: this root is a later one that the tester
            // root's keys signed over, as a rotation is, so it is the same lineage.
            keys: None,
            root_version: 2,
            previous_keys: Some(generation.keys()),
            ..GenerationSpec::default()
        },
    )
    .await;
    let hand_made = RepositoryId::new("hand-made").expect("an identifier");
    catalogue
        .enrol(
            Enrolment::new(
                hand_made.clone(),
                RepositoryKind::Vendor,
                owners.metadata_url(),
                owners.targets_url(),
                owners.root_bytes(),
                RepositoryBudgets::defaults(),
                CapabilityCeiling::default_ceiling(),
            )
            .expect("an enrolment"),
            true,
        )
        .expect("the owner's own enrolment");
    catalogue
        .sync(&hand_made)
        .await
        .expect("a verified generation");
    let from_owners = install_from(&mut catalogue, &hand_made)
        .await
        .expect("installed from the owner's enrolment");
    let (installed, held) = if installed_from_official {
        broker.hold(vec![held_release(&from_owners)]);
        catalogue
            .uninstall(environment(), &plugin())
            .expect("uninstalled");
        install_from(&mut catalogue, &official)
            .await
            .expect("installed from the tester catalogue");
        let again = catalogue
            .set_enabled(environment(), &plugin(), true)
            .await
            .expect("enabled");
        (again, held_release(&from_owners))
    } else {
        let enabled = catalogue
            .set_enabled(environment(), &plugin(), true)
            .await
            .expect("enabled");
        (enabled, held_release(&from_official))
    };
    Mixed {
        catalogue,
        official,
        installed,
        held,
        _generations: [generation, owners],
    }
}

/// An enrolment whose index cannot be read holds back only the releases that index would decide:
/// the readable enrolment's release is planned whole, the other gets a cap and no package, and
/// the plan says which catalogue could not be read. Both orders, a damaged index and a missing one;
/// and the files put back, with no record changed, make the plan whole again.
#[tokio::test]
async fn an_unreadable_index_holds_back_only_the_releases_it_decides() {
    for installed_from_official in [true, false] {
        for remove in [false, true] {
            let home = tempfile::tempdir().expect("a temporary directory");
            let mixed = mixed_store(home.path(), installed_from_official).await;
            let live = [mixed.held.clone()];
            let (official_key, owners_key) = (mixed.official_key(), mixed.owners_key());
            let catalogue = &mixed.catalogue;
            let case =
                format!("installed from official {installed_from_official}, removed {remove}");

            let whole = catalogue
                .admission_plan(environment(), &live, &this_host())
                .expect("a plan");
            assert!(
                whole.withheld().is_empty() && whole.unread().is_empty(),
                "the control, {case}: nothing is held back while both indexes read"
            );
            assert!(
                state_of(whole.releases(), &official_key).is_some()
                    && state_of(whole.releases(), &owners_key).is_some(),
                "the control, {case}: each release has a state"
            );
            let revision = catalogue.admission_revision().expect("records");

            let documents = index_documents_of(catalogue, &mixed.official);
            assert!(spoil_the_index_of(catalogue, &mixed.official, remove) > 0);
            let plan = catalogue
                .admission_plan(environment(), &live, &this_host())
                .unwrap_or_else(|error| {
                    panic!("{case}: an unreadable index stops no plan: {error}")
                });
            assert_eq!(plan.unread().len(), 1, "{case}: {:?}", plan.unread());
            assert_eq!(plan.unread()[0].repository, mixed.official, "{case}");
            assert_eq!(
                plan.withheld().iter().cloned().collect::<Vec<_>>(),
                vec![official_key.clone()],
                "{case}: only the release the unreadable index would decide"
            );
            assert_eq!(
                state_of(plan.releases(), &official_key),
                state_of(whole.releases(), &official_key),
                "{case}: the cap survives the loss of the index"
            );
            let owners_state =
                state_of(plan.releases(), &owners_key).expect("the readable enrolment is planned");
            assert!(owners_state.revocation.is_none(), "{case}");

            let admissions = catalogue
                .admissions(environment(), &live, &this_host())
                .expect("admissions");
            if installed_from_official {
                assert!(admissions.packages.is_empty(), "{case}: no package of it");
                let [left] = admissions.not_admitted.as_slice() else {
                    panic!("{case}: {:?}", admissions.not_admitted);
                };
                assert!(
                    matches!(left.reason, NotAdmittedReason::IndexUnreadable(_)),
                    "{case}: {:?}",
                    left.reason
                );
                let words = left.detail();
                assert!(words.contains("cannot be read"), "{words}");
                assert!(words.contains("official"), "{words}");
                assert!(
                    words.contains("is not whole in this host's store"),
                    "{words}"
                );
            } else {
                assert_eq!(admissions.packages.len(), 1, "{case}: the readable package");
                assert!(admissions.not_admitted.is_empty(), "{case}");
            }
            assert_eq!(admissions.withheld, *plan.withheld(), "{case}");
            assert_eq!(admissions.unread, plan.unread(), "{case}");

            // The files are put back and no record moved: the next plan is whole, at the same
            // revision, and nothing is held back.
            repair(&documents);
            let repaired = catalogue
                .admission_plan(environment(), &live, &this_host())
                .expect("a plan");
            assert!(
                repaired.withheld().is_empty() && repaired.unread().is_empty(),
                "{case}: {:?}",
                repaired.unread()
            );
            assert_eq!(repaired.revision(), revision, "{case}: no new revision");
            assert!(
                state_of(repaired.releases(), &official_key).is_some(),
                "{case}: the state returns with the index"
            );
        }
    }
}

/// What the doctor advises for an index that cannot be read is true. A repository sync of the
/// owner's own enrolment writes the damaged index document of the generation it holds again, and
/// the plan that follows holds back none of that enrolment's releases. The tester catalogue refuses
/// a repository sync, so its
/// damaged document stays damaged and its release stays held back: no command of this build
/// repairs it.
#[tokio::test]
async fn a_repository_sync_repairs_a_damaged_index_document_of_an_enrolment_that_allows_one() {
    let home = tempfile::tempdir().expect("a temporary directory");
    // The package is installed from the owner's enrolment; the tester catalogue's release is held.
    let mut mixed = mixed_store(home.path(), false).await;
    let hand_made = RepositoryId::new("hand-made").expect("an identifier");
    let live = [mixed.held.clone()];
    let (official_key, owners_key) = (mixed.official_key(), mixed.owners_key());

    assert!(spoil_the_index_of(&mixed.catalogue, &hand_made, false) > 0);
    assert!(spoil_the_index_of(&mixed.catalogue, &mixed.official, false) > 0);
    let plan = mixed
        .catalogue
        .admission_plan(environment(), &live, &this_host())
        .expect("a plan");
    let mut unread: Vec<_> = plan.unread().iter().map(|read| &read.repository).collect();
    unread.sort();
    assert_eq!(
        unread,
        [&hand_made, &mixed.official],
        "the control: both indexes are held back"
    );

    mixed
        .catalogue
        .sync(&hand_made)
        .await
        .expect("a repository sync of the owner's enrolment");
    let refused = mixed
        .catalogue
        .sync(&mixed.official)
        .await
        .expect_err("a repository sync of the tester catalogue is refused");
    assert!(
        matches!(&refused, CatalogueError::Untrusted { detail } if detail.contains(tester::REFUSAL)),
        "{refused}"
    );

    let after = mixed
        .catalogue
        .admission_plan(environment(), &live, &this_host())
        .expect("a plan");
    assert_eq!(
        after.unread().len(),
        1,
        "only the tester catalogue's index is still held back: {:?}",
        after.unread()
    );
    assert_eq!(after.unread()[0].repository, mixed.official);
    assert!(
        state_of(after.releases(), &owners_key).is_some(),
        "the sync made the owner's release whole again"
    );
    assert!(
        after.withheld().contains(&official_key)
            && state_of(after.releases(), &official_key).is_some(),
        "the tester catalogue's release still has only a cap"
    );
}

/// While an enrolment's index cannot be read, a release of it that the host's own records end is
/// sent as the empty cap and the end and nothing else: a disable, the allowlist's exclusion (of an
/// installation, and of a release a binding holds that no installation of this enrolment
/// describes), and a removal that a binding still holds. The caps of the control are not empty, so
/// the end that goes out is not the state a whole plan makes.
#[tokio::test]
async fn a_release_the_records_end_gets_the_empty_cap_and_the_end_while_its_index_is_unreadable() {
    let ended = |plan: &kr_plugin_catalogue::AdmissionPlan,
                 key: &(PluginId, PayloadDigest, ReleaseOrigin)| {
        let sent = state_of(plan.releases(), key);
        assert!(sent.is_some(), "the end is sent: {:?}", plan.releases());
        let state = sent.expect("asserted above");
        assert!(state.revocation.is_none(), "{state:?}");
        assert!(state.grant_cap.is_empty(), "an empty cap: {state:?}");
        assert!(state.ends_at_next_boundary, "the end: {state:?}");
        assert_eq!(
            plan.releases().len(),
            1,
            "nothing else: {:?}",
            plan.releases()
        );
    };

    // A disable.
    let home = tempfile::tempdir().expect("a temporary directory");
    let (mut catalogue, _generation, installation) = tester_store(home.path()).await;
    let official = RepositoryId::new("official").expect("an identifier");
    catalogue
        .set_enabled(environment(), &plugin(), false)
        .await
        .expect("disabled");
    let key = key_of_release(&held_release(&installation));
    assert!(spoil_the_index_of(&catalogue, &official, false) > 0);
    let plan = catalogue
        .admission_plan(environment(), &[], &this_host())
        .expect("a plan");
    assert!(plan.withheld().contains(&key));
    ended(&plan, &key);
    assert!(matches!(
        catalogue
            .admissions(environment(), &[], &this_host())
            .expect("admissions")
            .not_admitted[0]
            .reason,
        NotAdmittedReason::Disabled
    ));

    // The allowlist's exclusion.
    let home = tempfile::tempdir().expect("a temporary directory");
    let (mut catalogue, _generation, installation) = tester_store(home.path()).await;
    let another = PluginId::new("kalareach/another-adapter").expect("a valid plugin identifier");
    catalogue
        .set_allowed_adapters(Some(BTreeSet::from([another])), &Owner::acting())
        .expect("in force");
    assert!(spoil_the_index_of(&catalogue, &official, false) > 0);
    let plan = catalogue
        .admission_plan(environment(), &[], &this_host())
        .expect("a plan");
    let key = key_of_release(&held_release(&installation));
    assert!(plan.withheld().contains(&key));
    ended(&plan, &key);
    assert!(matches!(
        catalogue
            .admissions(environment(), &[], &this_host())
            .expect("admissions")
            .not_admitted[0]
            .reason,
        NotAdmittedReason::NotAllowed
    ));

    // A removal while a binding holds the release: its retirement recorded a cap that is not
    // empty, and the end that goes out is the empty one.
    let home = tempfile::tempdir().expect("a temporary directory");
    let (mut catalogue, _generation, installation, broker) =
        tester_store_holding(home.path()).await;
    let release = held_release(&installation);
    broker.hold(vec![release.clone()]);
    catalogue
        .uninstall(environment(), &plugin())
        .expect("uninstalled");
    let live = [release.clone()];
    let whole = states(&catalogue, &live);
    assert!(
        whole[0]
            .grant_cap
            .contains(&PluginCapability::MetadataMatch),
        "the control: the retirement recorded a cap that is not empty: {whole:?}"
    );
    assert!(spoil_the_index_of(&catalogue, &official, false) > 0);
    let plan = catalogue
        .admission_plan(environment(), &live, &this_host())
        .expect("a plan");
    let key = key_of_release(&release);
    assert!(plan.withheld().contains(&key));
    ended(&plan, &key);

    // The allowlist's exclusion of a release a binding holds while another enrolment's
    // installation of the package stands: the release has no installation of its own, and the
    // end that goes out for it is the empty one, whatever its retirement recorded.
    let home = tempfile::tempdir().expect("a temporary directory");
    let mut mixed = mixed_store(home.path(), false).await;
    let live = [mixed.held.clone()];
    let held_key = mixed.official_key();
    let another = PluginId::new("kalareach/another-adapter").expect("a valid plugin identifier");
    mixed
        .catalogue
        .set_allowed_adapters(Some(BTreeSet::from([another])), &Owner::acting())
        .expect("in force");
    let whole = states(&mixed.catalogue, &live);
    let retired = state_of(&whole, &held_key).expect("the control: a state");
    assert!(
        retired.grant_cap.contains(&PluginCapability::MetadataMatch),
        "the control: the retirement recorded a cap that is not empty: {retired:?}"
    );
    assert!(spoil_the_index_of(&mixed.catalogue, &mixed.official, false) > 0);
    let plan = mixed
        .catalogue
        .admission_plan(environment(), &live, &this_host())
        .expect("a plan");
    assert!(plan.withheld().contains(&held_key));
    let sent = state_of(plan.releases(), &held_key);
    assert!(
        sent.is_some(),
        "the allowlist's exclusion ends a release a binding holds: {:?}",
        plan.releases()
    );
    let state = sent.expect("asserted above");
    assert!(state.revocation.is_none(), "{state:?}");
    assert!(state.grant_cap.is_empty(), "an empty cap: {state:?}");
    assert!(state.ends_at_next_boundary, "the end: {state:?}");
}

/// The list of what is installed does not fail because one index cannot be read: the installation
/// that comes through that enrolment is listed with no revocation and with words that name the
/// cause, and the installation of the readable enrolment is listed as it was. Both orders.
#[tokio::test]
async fn the_views_list_an_installation_whose_index_cannot_be_read_without_a_state() {
    for installed_from_official in [true, false] {
        let home = tempfile::tempdir().expect("a temporary directory");
        let mixed = mixed_store(home.path(), installed_from_official).await;
        let whole = mixed
            .catalogue
            .installation_views(environment())
            .expect("listed");
        assert_eq!(whole.len(), 1, "{whole:?}");
        assert!(
            whole[0].index_unreadable.is_none(),
            "the control: {whole:?}"
        );

        assert!(spoil_the_index_of(&mixed.catalogue, &mixed.official, false) > 0);
        let views = mixed
            .catalogue
            .installation_views(environment())
            .expect("listed whatever state an index is in");
        assert_eq!(views.len(), 1, "{views:?}");
        if installed_from_official {
            let detail = views[0].index_unreadable.as_deref().expect("says why");
            assert!(
                detail.contains("official") && detail.contains("cannot be read"),
                "{detail}"
            );
            assert!(!views[0].revoked, "no state: {:?}", views[0]);
        } else {
            assert!(
                views[0].index_unreadable.is_none(),
                "the readable enrolment's installation is listed as before: {views:?}"
            );
        }
    }
}

/// An installation that is not enabled, of an enrolment whose index reads, beside a release that
/// another enrolment's unreadable index holds back: the first is left out as disabled with no
/// package and has the state it has when every index reads, and the second gets the empty cap and
/// the end. The border of what the host's own records may end while an index cannot be read.
#[tokio::test]
async fn a_disabled_installation_of_a_readable_enrolment_is_left_out_as_it_is_beside_a_withheld_release()
 {
    let home = tempfile::tempdir().expect("a temporary directory");
    let mut mixed = mixed_store(home.path(), false).await;
    mixed
        .catalogue
        .set_enabled(environment(), &plugin(), false)
        .await
        .expect("disabled");
    let live = [mixed.held.clone()];
    let (readable, withheld) = (mixed.owners_key(), mixed.official_key());
    let whole = mixed
        .catalogue
        .admission_plan(environment(), &live, &this_host())
        .expect("a plan");
    assert!(
        whole.withheld().is_empty(),
        "the control: every index reads"
    );
    assert_eq!(whole.pending().count(), 0, "the control: no package");
    let owners_state = state_of(whole.releases(), &readable)
        .expect("the installation's state")
        .clone();

    assert!(spoil_the_index_of(&mixed.catalogue, &mixed.official, false) > 0);
    let plan = mixed
        .catalogue
        .admission_plan(environment(), &live, &this_host())
        .expect("a plan");
    assert_eq!(plan.withheld().iter().collect::<Vec<_>>(), vec![&withheld]);
    assert_eq!(plan.pending().count(), 0, "no package");
    assert_eq!(
        state_of(plan.releases(), &readable),
        Some(&owners_state),
        "the readable enrolment's installation has the state it had"
    );
    let ended = state_of(plan.releases(), &withheld).expect("the end is sent");
    assert!(ended.grant_cap.is_empty(), "{ended:?}");
    assert!(ended.ends_at_next_boundary, "{ended:?}");
    assert!(ended.revocation.is_none(), "{ended:?}");
    assert!(matches!(
        mixed
            .catalogue
            .admissions(environment(), &live, &this_host())
            .expect("admissions")
            .not_admitted[0]
            .reason,
        NotAdmittedReason::Disabled
    ));
}

/// A later grant to an installation cannot restore what a withdrawal took from a retired
/// release. The two caps stay distinct even if neither index can be read.
#[tokio::test]
async fn an_unreadable_index_preserves_the_exact_cap_of_each_release_after_a_move() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let mut moved = moved_with_grants(home.path()).await;
    let live = [moved.held];
    let earlier = key_of_release(&live[0]);
    let before = states(&moved.catalogue, &live);
    assert!(
        state_of(&before, &earlier)
            .is_some_and(|state| state.grant_cap.contains(&PluginCapability::UpstreamAction))
    );
    moved
        .catalogue
        .set_grant(
            environment(),
            &plugin(),
            grant_of(&[PluginCapability::TerminalStream]),
        )
        .expect("withdrawn");
    let installed = moved
        .catalogue
        .set_grant(
            environment(),
            &plugin(),
            grant_of(&[
                PluginCapability::TerminalStream,
                PluginCapability::UpstreamAction,
            ]),
        )
        .expect("restored for the installation alone");
    let current = key_of_release(&held_release(&installed));
    let whole = states(&moved.catalogue, &live);
    assert!(
        state_of(&whole, &current)
            .is_some_and(|state| state.grant_cap.contains(&PluginCapability::UpstreamAction))
    );
    assert!(state_of(&whole, &earlier).is_some_and(|state| {
        !state.grant_cap.contains(&PluginCapability::UpstreamAction)
            && state.grant_cap.contains(&PluginCapability::TerminalStream)
    }));
    assert!(spoil_the_index_of(&moved.catalogue, &moved.official, false) > 0);
    assert!(spoil_the_index_of(&moved.catalogue, &installed.repository, true) > 0);
    let admitted = moved
        .catalogue
        .admissions(environment(), &live, &this_host())
        .expect("partial");
    assert!(admitted.packages.is_empty());
    assert_eq!(admitted.withheld, BTreeSet::from([current, earlier]));
    assert_eq!(
        admitted.releases, whole,
        "both records retain their own caps"
    );
}

/// A release whose identity the build's pin refuses (another package, version or manifest digest)
/// is ended while the index of its enrolment cannot be read, installed or held by a binding: the
/// pin decides it from the identity alone, and in a tester build no command repairs that index.
/// It is still held back. The control: a release that is the pinned one, where the pin also names a
/// build record that only the index could show, gets the recorded cap without an end.
/// The package's line says why it is left out with the index's reason in every one of these cases,
/// so that the doctor shows the index's own remedy once and no advice that cannot work (installing
/// the package again reads the same index); once the index reads again, a pin that refuses the
/// identity is the reason the package's line gives.
#[tokio::test]
async fn a_release_whose_identity_the_pin_refuses_is_ended_while_its_index_cannot_be_read() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let (mut catalogue, generation, installation) = tester_store(home.path()).await;
    let official = RepositoryId::new("official").expect("an identifier");
    let earlier = earlier_release(&installation);
    let (installed_key, earlier_key) = (
        key_of_release(&held_release(&installation)),
        key_of_release(&earlier),
    );
    let live = [earlier];
    let documents = index_documents_of(&catalogue, &official);
    assert!(
        spoil_the_index_of(&catalogue, &official, false) > 0,
        "the store holds an index document"
    );

    for (what, trust) in planted_pins(&generation) {
        // Only the build record differs: the identity is the pinned one.
        let pinned_identity = what == "a build record the entry lacks";
        catalogue.trust_as(trust);
        let plan = catalogue
            .admission_plan(environment(), &live, &this_host())
            .expect("an unreadable index stops no plan");
        assert!(
            plan.withheld().contains(&installed_key) && plan.withheld().contains(&earlier_key),
            "{what}: both releases are held back: {:?}",
            plan.withheld()
        );
        for (key, ended) in [(&installed_key, !pinned_identity), (&earlier_key, true)] {
            let state = state_of(plan.releases(), key);
            assert!(state.is_some(), "{what}: each release gets its cap");
            let state = state.expect("asserted above");
            assert_eq!(state.ends_at_next_boundary, ended, "{what}: {state:?}");
            assert_eq!(state.grant_cap.is_empty(), ended, "{what}: {state:?}");
            assert!(state.revocation.is_none(), "{what}: {state:?}");
        }
        let admissions = catalogue
            .admissions(environment(), &live, &this_host())
            .expect("admissions");
        assert!(admissions.packages.is_empty(), "{what}");
        let [left] = admissions.not_admitted.as_slice() else {
            panic!("{what}: {:?}", admissions.not_admitted);
        };
        assert!(
            matches!(left.reason, NotAdmittedReason::IndexUnreadable(_)),
            "{what}: while the index cannot be read, the reason is the index's: {:?}",
            left.reason
        );
    }

    // The index reads again: a pin that refuses the identity is the reason the package's line
    // gives, as it is where the index never failed. The pinned identity is left out of this loop:
    // its pin refuses only for a build record.
    repair(&documents);
    for (what, trust) in planted_pins(&generation) {
        if what == "a build record the entry lacks" {
            continue;
        }
        catalogue.trust_as(trust);
        let admissions = catalogue
            .admissions(environment(), &live, &this_host())
            .expect("admissions");
        let [left] = admissions.not_admitted.as_slice() else {
            panic!("{what}: {:?}", admissions.not_admitted);
        };
        assert!(
            matches!(left.reason, NotAdmittedReason::TesterPackageNotPinned(_)),
            "{what}: the index reads again, so the pin's reason shows: {:?}",
            left.reason
        );
    }
}

/// A release that a binding still holds and no installation describes any more is held to the
/// build's pin as an installed one is: one the pin does not hold keeps no cap its retirement
/// recorded. The control: the same release, where the pin holds it, keeps that cap. An earlier
/// release that a binding holds while its package is installed and enabled ends for the pin alone.
#[tokio::test]
async fn a_live_release_the_pin_does_not_hold_keeps_no_retired_cap() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let (catalogue, generation, installation) = tester_store(home.path()).await;
    drop(catalogue);
    let release = LiveRelease {
        package_digest: installation.package_digest,
        ..earlier_release(&installation)
    };
    // The owner removes the package while a binding holds it: the release is retired with the
    // cap the installation held.
    let broker = Arc::new(support::HoldingBroker::default());
    broker.hold(vec![release.clone()]);
    let mut catalogue = Catalogue::with_broker(
        &home.path().join("catalogue"),
        Arc::clone(&broker) as Arc<dyn BrokerBridge>,
        Arc::new(RepositoryTransport::local_only(
            "a test reads its repositories from disk",
        )),
    )
    .expect("a catalogue");
    catalogue.set_fetches_network(false);
    catalogue.trust_as(tester_trust_of(&generation));

    // The package is installed and enabled, and a binding still holds an earlier release of it: not
    // the release the pin holds. The earlier release ends at the next boundary for that reason
    // alone: its package is enabled and its enrolment honoured, as the installed release shows.
    let earlier = [earlier_release(&installation)];
    let replaced = states(&catalogue, &earlier);
    assert_eq!(replaced.len(), 2, "{replaced:?}");
    let current = replaced
        .iter()
        .find(|state| state.package_digest == installation.package_digest)
        .expect("the installed release");
    assert!(
        !current.ends_at_next_boundary,
        "the control: the enabled replacement stands: {current:?}"
    );
    let old = replaced
        .iter()
        .find(|state| state.package_digest != installation.package_digest)
        .expect("the earlier release");
    assert!(
        old.ends_at_next_boundary,
        "the earlier release ends because the pin does not hold it: {old:?}"
    );

    catalogue
        .uninstall(environment(), &plugin())
        .expect("uninstalled");
    let live = [release];

    let held = states(&catalogue, &live);
    assert_eq!(held.len(), 1, "{held:?}");
    assert!(
        held[0].grant_cap.contains(&PluginCapability::MetadataMatch),
        "the control: the release the pin holds keeps the cap its retirement recorded: {held:?}"
    );

    // The build's pin now names another version of the package.
    let other = tester::PinnedPackage {
        plugin_id: plugin(),
        version: PackageVersion::parse("9.9.9").expect("a version"),
        manifest_digest: installation.package_digest,
        builds: Vec::new(),
    };
    catalogue.trust_as(no_tester_set().with_tester(TesterSet::new(
        support::root_keys(&generation.root_bytes_highest()),
        1,
        TesterPin::new(vec![other]),
    )));
    let elsewhere = states(&catalogue, &live);
    assert_eq!(elsewhere.len(), 1, "{elsewhere:?}");
    assert!(
        elsewhere[0].grant_cap.is_empty(),
        "an empty cap for a release the pin does not hold: {elsewhere:?}"
    );
    assert!(elsewhere[0].ends_at_next_boundary, "{elsewhere:?}");

    // A build with no tester set does not honour the enrolment at all: the cap that the release's
    // retirement recorded, which the first read of the case shows it held, is gone as well.
    catalogue.trust_as(no_tester_set());
    let untrusted = states(&catalogue, &live);
    assert_eq!(untrusted.len(), 1, "{untrusted:?}");
    assert!(
        untrusted[0].grant_cap.is_empty(),
        "an empty cap for a release of an enrolment not honoured: {untrusted:?}"
    );
    assert!(untrusted[0].ends_at_next_boundary, "{untrusted:?}");
}

/// A catalogue over the store at `home` whose broker reports `held` as releases a binding holds,
/// so that a release an installation leaves keeps its retired row.
fn holding(home: &std::path::Path, held: Vec<LiveRelease>) -> Catalogue {
    let broker = Arc::new(support::HoldingBroker::default());
    broker.hold(held);
    let mut catalogue = Catalogue::with_broker(
        &home.join("catalogue"),
        broker as Arc<dyn BrokerBridge>,
        Arc::new(RepositoryTransport::local_only(
            "a test reads its repositories from disk",
        )),
    )
    .expect("a catalogue");
    catalogue.set_fetches_network(false);
    catalogue
}

/// A release that leaves an installation of an enrolment this build does not honour is retired
/// with no cap, whether the owner removes the package or installs it from another enrolment: read
/// afterwards by a build that honours the enrolment, the release a binding still holds keeps
/// nothing the installation was granted. The control is the removal case above, where the build
/// honours the enrolment and the retired cap stands.
#[tokio::test]
async fn a_release_left_by_an_enrolment_not_honoured_is_retired_with_no_cap() {
    // The owner removes the package while the build does not honour its enrolment.
    let home = tempfile::tempdir().expect("a temporary directory");
    let (catalogue, generation, installation) = tester_store(home.path()).await;
    drop(catalogue);
    let release = LiveRelease {
        package_digest: installation.package_digest,
        ..earlier_release(&installation)
    };
    let mut catalogue = holding(home.path(), vec![release.clone()]);
    catalogue.trust_as(no_tester_set());
    catalogue
        .uninstall(environment(), &plugin())
        .expect("uninstalled");
    catalogue.trust_as(tester_trust_of(&generation));
    let removed = states(&catalogue, std::slice::from_ref(&release));
    assert_eq!(removed.len(), 1, "{removed:?}");
    assert!(
        removed[0].grant_cap.is_empty(),
        "a removal under a build that does not honour the enrolment keeps no cap: {removed:?}"
    );

    // The owner installs the package from an enrolment of their own, over the installation of an
    // enrolment this build does not honour.
    let home = tempfile::tempdir().expect("a temporary directory");
    let (catalogue, generation, installation) = tester_store(home.path()).await;
    drop(catalogue);
    let release = LiveRelease {
        package_digest: installation.package_digest,
        ..earlier_release(&installation)
    };
    let mut catalogue = holding(home.path(), vec![release.clone()]);
    catalogue.trust_as(no_tester_set());
    let hand_made = RepositoryId::new("hand-made").expect("an identifier");
    catalogue
        .enrol(
            Enrolment::new(
                hand_made.clone(),
                RepositoryKind::Official,
                generation.metadata_url(),
                generation.targets_url(),
                generation.root_bytes(),
                RepositoryBudgets::defaults(),
                CapabilityCeiling::default_ceiling(),
            )
            .expect("an enrolment"),
            true,
        )
        .expect("the owner's own enrolment");
    catalogue
        .sync(&hand_made)
        .await
        .expect("a verified generation");
    let installed = install_from(&mut catalogue, &hand_made)
        .await
        .expect("the owner's install over an installation this build does not honour");
    assert!(
        !installed.enabled,
        "an unhonoured installation carried its enable"
    );
    catalogue.trust_as(tester_trust_of(&generation));
    let replaced = states(&catalogue, std::slice::from_ref(&release));
    let left = replaced
        .iter()
        .find(|state| state.origin == release.origin)
        .expect("the release the installation left");
    assert!(
        left.grant_cap.is_empty(),
        "an install over an installation this build does not honour keeps no cap: {replaced:?}"
    );
}

/// While the tester origin kept for an old root stands, the sweep that forgets it reads the rows of
/// the kept keys alone: an installation of another package that cannot be read, and a kept name
/// that is no key, stop no change, and the owner's removal of an unrelated package goes through.
#[tokio::test]
async fn a_row_that_cannot_be_read_stops_no_change_while_a_tester_origin_is_kept() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let (catalogue, generation, installation) = tester_store(home.path()).await;
    drop(catalogue);
    let connection =
        rusqlite::Connection::open(home.path().join("catalogue").join("catalogue.sqlite3"))
            .expect("the records open");
    connection
        .busy_timeout(std::time::Duration::from_secs(30))
        .expect("a bound on the wait for the records");
    connection
        .execute(
            "INSERT INTO settings (name, value) VALUES (?1, 'tester')",
            rusqlite::params![format!("tester_left:{}", installation.enrolment)],
        )
        .expect("a kept origin");
    connection
        .execute(
            "INSERT INTO settings (name, value) VALUES ('tester_left:not a key', 'tester')",
            [],
        )
        .expect("a kept name that is no key");
    connection
        .execute(
            "INSERT INTO installations
             SELECT environment_id, 'kalareach/another', 'not a key', repository_id, publisher_id,
                    plugin_name, version, package_digest, enabled, pinned, granted, requested,
                    payloads, ceiling
               FROM installations WHERE plugin_id = ?1",
            rusqlite::params![plugin().as_str()],
        )
        .expect("an installation that cannot be read");
    drop(connection);

    let mut catalogue = offline(home.path());
    catalogue.trust_as(tester_trust_of(&generation));
    let removed = catalogue.uninstall(environment(), &plugin());
    assert!(
        removed.is_ok(),
        "a row of another key stops no removal: {:?}",
        removed.as_ref().err()
    );
}

/// A transport that reads the local repository and, on its first fetch, writes the tester mark of
/// the enrolment `id` through a second handle on the records, as another writer would.
#[derive(Clone, Debug)]
struct MarksOnTheFirstFetch {
    database: std::path::PathBuf,
    id: RepositoryId,
    fired: Arc<std::sync::atomic::AtomicBool>,
}

#[tough::async_trait]
impl tough::Transport for MarksOnTheFirstFetch {
    async fn fetch(&self, url: url::Url) -> Result<tough::TransportStream, tough::TransportError> {
        if !self.fired.swap(true, std::sync::atomic::Ordering::SeqCst) {
            let connection = rusqlite::Connection::open(&self.database).expect("the records open");
            connection
                .busy_timeout(std::time::Duration::from_secs(30))
                .expect("a bound on the wait for the records");
            let key: String = connection
                .query_row(
                    "SELECT enrolment_key FROM enrolments WHERE repository_id = ?1",
                    rusqlite::params![self.id.to_string()],
                    |row| row.get(0),
                )
                .expect("the enrolment's key");
            connection
                .execute(
                    "INSERT INTO settings (name, value) VALUES (?1, ?2)
                     ON CONFLICT (name) DO UPDATE SET value = excluded.value",
                    rusqlite::params![format!("seeded:{key}"), tester::MARK],
                )
                .expect("the mark is written");
        }
        tough::FilesystemTransport.fetch(url).await
    }
}

/// A synchronisation that passed both refusals of its start and met the tester mark of its
/// enrolment only at its commit, written by another writer while it fetched, is refused there and
/// activates nothing. The control: the transport wrote the mark during the fetch, after the
/// refusals of the start had passed.
#[tokio::test]
async fn a_sync_whose_enrolment_is_marked_while_it_fetches_is_refused_at_its_commit() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let own = adapter(home.path()).await;
    let mut catalogue = offline(home.path());
    catalogue.trust_as(no_tester_set());
    let hand_made = RepositoryId::new("hand-made").expect("an identifier");
    catalogue
        .enrol(
            Enrolment::new(
                hand_made.clone(),
                RepositoryKind::Official,
                own.metadata_url(),
                own.targets_url(),
                own.root_bytes(),
                RepositoryBudgets::defaults(),
                CapabilityCeiling::default_ceiling(),
            )
            .expect("an enrolment"),
            true,
        )
        .expect("the owner's own enrolment");
    let fired = Arc::new(std::sync::atomic::AtomicBool::new(false));
    catalogue.set_transport(Arc::new(MarksOnTheFirstFetch {
        database: home.path().join("catalogue").join("catalogue.sqlite3"),
        id: hand_made.clone(),
        fired: Arc::clone(&fired),
    }));
    let outcome = catalogue.sync(&hand_made).await;
    assert!(
        fired.load(std::sync::atomic::Ordering::SeqCst),
        "the control: the mark was written during the fetch"
    );
    assert!(
        outcome.is_err(),
        "a sync whose enrolment was marked while it fetched is refused at its commit"
    );
    let words = outcome
        .err()
        .map(|error| error.to_string())
        .unwrap_or_default();
    assert!(words.contains(tester::REFUSAL), "{words}");
    assert!(
        catalogue.index(&hand_made).is_err(),
        "no generation was activated"
    );
}

/// The daemon's start goes on after a failed settle only where the build has no tester set and the
/// store holds no tester mark. A build that has the set, over a store at the format before the
/// mark, whose settle fails on a seed setting that does not parse, is not let go on: it answers
/// that the store can hold standing, so the start stops. The control: the same store read by a
/// build with no tester set can hold none. The controller's suite has the case of a store at the
/// marked format; the daemon's start cannot be given a tester set in a test, so this case is at the
/// catalogue.
#[tokio::test]
async fn a_build_with_a_tester_set_is_not_let_go_on_after_a_failed_settle() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = adapter(home.path()).await;
    let mut catalogue = offline(home.path());
    let connection =
        rusqlite::Connection::open(home.path().join("catalogue").join("catalogue.sqlite3"))
            .expect("the records open");
    connection
        .busy_timeout(std::time::Duration::from_secs(30))
        .expect("a bound on the wait for the records");
    connection
        .execute(
            "INSERT INTO settings (name, value) VALUES ('seeded:not a key', 'development')",
            [],
        )
        .expect("a setting this build cannot parse");
    drop(connection);
    let owner = kr_plugin_catalogue::Owner::acting();

    catalogue.trust_as(no_tester_set());
    assert!(
        catalogue.settle_tester_standing(&owner).is_err(),
        "the setting cannot be settled"
    );
    assert!(
        catalogue.holds_no_tester_standing().expect("readable"),
        "the control: a build with no tester set over a store with no mark can hold no standing"
    );

    catalogue.trust_as(tester_trust_of(&generation));
    assert!(
        catalogue.settle_tester_standing(&owner).is_err(),
        "the setting cannot be settled"
    );
    assert!(
        !catalogue.holds_no_tester_standing().expect("readable"),
        "a build with a tester set is not let go on over a store that cannot be settled"
    );
}

/// The owner's removal of a package does not wait on a read of the enrolment's record that it did
/// not make before: in a build that has a tester set, the record of an enrolment the development
/// seed made cannot be read, and the removal still goes through, with its release retired with no
/// cap. The control: before the record is damaged, the installed release holds its grants. Once
/// the record is put back, a build with no tester set, which honours the enrolment, reads the
/// retired release with an empty cap that ends at the next boundary.
#[tokio::test]
async fn the_removal_of_a_package_goes_through_where_its_enrolments_record_cannot_be_read() {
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
    assert!(
        !catalogue
            .effective_capabilities(environment(), &plugin())
            .expect("capabilities")
            .is_empty()
    );
    let intact = states(&catalogue, &[]);
    assert!(
        intact[0]
            .grant_cap
            .contains(&PluginCapability::MetadataMatch),
        "the control: the installed release holds its grants: {intact:?}"
    );
    drop(catalogue);
    let connection =
        rusqlite::Connection::open(home.path().join("catalogue").join("catalogue.sqlite3"))
            .expect("the records open");
    connection
        .busy_timeout(std::time::Duration::from_secs(30))
        .expect("a bound on the wait for the records");
    let kinds = connection
        .prepare("SELECT DISTINCT kind FROM enrolments")
        .expect("the kinds the seed recorded")
        .query_map([], |row| row.get::<_, String>(0))
        .expect("the kinds are read")
        .collect::<Result<Vec<String>, _>>()
        .expect("every kind is read");
    assert_eq!(kinds.len(), 1, "the seed made enrolments of one kind");
    connection
        .execute("UPDATE enrolments SET kind = 'not a kind'", [])
        .expect("a record this build cannot read");
    drop(connection);

    let release = LiveRelease {
        package_digest: installation.package_digest,
        ..earlier_release(&installation)
    };
    let mut catalogue = holding(home.path(), vec![release.clone()]);
    catalogue.trust_as(another_tester_set());
    let removed = catalogue.uninstall(environment(), &plugin());
    assert!(
        removed.is_ok(),
        "the removal goes through over a record it cannot read: {:?}",
        removed.as_ref().err()
    );
    assert!(
        catalogue
            .installation(environment(), &plugin())
            .expect("records")
            .is_none(),
        "the package is removed"
    );

    // The record put back, read by a build with no tester set: it honours a seeded enrolment, so
    // the release is read for the cap its retirement recorded.
    drop(catalogue);
    let connection =
        rusqlite::Connection::open(home.path().join("catalogue").join("catalogue.sqlite3"))
            .expect("the records open");
    let retired_cap = || {
        connection.query_row(
            "SELECT cap FROM retired_releases
             WHERE environment_id = ?1 AND plugin_id = ?2 AND package_digest = ?3
               AND enrolment_key = ?4 AND repository_id = ?5",
            rusqlite::params![
                installation.environment_id.to_string(),
                installation.plugin_id.as_str(),
                installation.package_digest.to_string(),
                installation.enrolment.as_str(),
                installation.repository.as_str()
            ],
            |row| row.get::<_, String>(0),
        )
    };
    let cap = retired_cap().expect("the live release retains its exact retirement");
    let grants: Vec<String> = serde_json::from_str(&cap).expect("a readable cap");
    assert!(
        grants.is_empty(),
        "the unreadable enrolment leaves no retired cap"
    );
    connection
        .busy_timeout(std::time::Duration::from_secs(30))
        .expect("a bound on the wait for the records");
    connection
        .execute(
            "UPDATE enrolments SET kind = ?1",
            rusqlite::params![kinds[0]],
        )
        .expect("the record put back");
    let mut catalogue = holding(home.path(), vec![release.clone()]);
    catalogue.trust_as(no_tester_set());
    let retired = states(&catalogue, std::slice::from_ref(&release));
    assert_eq!(retired.len(), 1, "{retired:?}");
    assert!(
        retired[0].ends_at_next_boundary,
        "the removal ends the live release"
    );
    assert!(
        retired[0].grant_cap.is_empty(),
        "a release retired where the record could not be read keeps no cap: {retired:?}"
    );
    drop(catalogue);
    let mut after = holding(home.path(), Vec::new());
    after
        .remove_repository(&installation.repository)
        .expect("the owner removes the repository");
    assert!(
        matches!(retired_cap(), Err(rusqlite::Error::QueryReturnedNoRows)),
        "the next change collects the released retirement"
    );
    assert!(states(&after, &[]).is_empty());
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
    let (mut catalogue, generation, _installation) = tester_store(home.path()).await;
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
    catalogue.trust_as(tester_trust_of(&generation));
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
                generation.metadata_url(),
                generation.targets_url(),
                generation.root_bytes_highest(),
                RepositoryBudgets::defaults(),
                CapabilityCeiling::default_ceiling(),
            )
            .expect("an enrolment"),
            true,
        )
        .expect("the owner's own enrolment");
    let attempt = catalogue.sync(&second).await;
    assert!(
        attempt.is_err(),
        "a second enrolment of a tester root is not synchronised"
    );
    let refused = attempt.expect_err("refused");
    assert!(
        matches!(&refused, CatalogueError::Untrusted { detail } if detail.contains(tester::REFUSAL)),
        "{refused}"
    );

    // The control: its addresses are the generation's own, which this host reads from disk, so
    // the same enrolment synchronises where the build has no tester set. The refusal above is the
    // rule's, not an unreachable host's.
    catalogue.trust_as(no_tester_set());
    let synchronised = catalogue.sync(&second).await;
    assert!(
        synchronised.is_ok(),
        "the same enrolment synchronises where no tester set stands: {:?}",
        synchronised.as_ref().err()
    );
}

/// A repository that an owner enrolled offers a successor root, signed over by the one the owner
/// holds, that names a key of the tester set this build knows: the sync is refused with the
/// tester words, and the root the host holds and the generation it follows stay as they were. The
/// control: before that root is offered the same enrolment synchronises.
#[tokio::test]
async fn a_successor_root_naming_a_tester_key_is_never_followed_from_a_repository() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = adapter(home.path()).await;
    let first_root = generation.root_bytes();
    let id = RepositoryId::new("hand-made").expect("an identifier");
    let mut catalogue = offline(home.path());
    catalogue.trust_as(no_tester_set());
    catalogue
        .enrol(
            Enrolment::new(
                id.clone(),
                RepositoryKind::Community,
                generation.metadata_url(),
                generation.targets_url(),
                first_root.clone(),
                RepositoryBudgets::defaults(),
                CapabilityCeiling::default_ceiling(),
            )
            .expect("an enrolment"),
            true,
        )
        .expect("the owner's own enrolment");
    let synchronised = catalogue.sync(&id).await;
    assert!(
        synchronised.is_ok(),
        "the control: the owner's enrolment synchronises: {:?}",
        synchronised.as_ref().err()
    );
    let followed = catalogue
        .active(&id)
        .expect("enrolled")
        .map(|active| active.generation);
    assert!(followed.is_some(), "a generation is followed");

    // The repository now offers a root, signed over by the first, that names the tester set's key.
    let successor = generation
        .rotate_root_to_v2(&support::KeySet::generate())
        .await;
    catalogue.trust_as(no_tester_set().with_tester(TesterSet::new(
        support::root_keys(&successor),
        1,
        TesterPin::new(Vec::new()),
    )));
    let refused = catalogue.sync(&id).await.expect_err("refused");
    assert!(
        matches!(
            &refused,
            CatalogueError::Untrusted { detail }
                if detail.contains("a root that names a tester key") && detail.contains(tester::REFUSAL)
        ),
        "{refused}"
    );
    assert_eq!(
        catalogue.repositories().expect("records")[0].root,
        first_root,
        "the root the host holds is the one it held"
    );
    assert_eq!(
        catalogue
            .active(&id)
            .expect("enrolled")
            .map(|active| active.generation),
        followed,
        "the generation it follows is the one it followed"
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

    // The same store where the record of its enrolment is one this build cannot read: a build with
    // no tester set reads no enrolment record to honour a seeded one, so the settle at the
    // daemon's start goes on and changes nothing, as it did before the mark.
    drop(catalogue);
    let connection =
        rusqlite::Connection::open(seeded.path().join("catalogue").join("catalogue.sqlite3"))
            .expect("the records open");
    connection
        .execute("UPDATE enrolments SET kind = 'not a kind'", [])
        .expect("a record this build cannot read");
    drop(connection);
    let mut catalogue = offline(seeded.path());
    catalogue.trust_as(no_tester_set());
    let revision = catalogue.admission_revision().expect("revision");
    let settled = catalogue.settle_tester_standing(&owner);
    assert!(
        matches!(settled, Ok(false)),
        "the settle goes on over a record it has no need to read: {settled:?}"
    );
    assert_eq!(catalogue.admission_revision().expect("revision"), revision);
}

/// What the records say of the enrolments and of the one package's installation: the enrolments by
/// name and root keys, and whether the installation is enabled and what it is granted.
fn recorded(catalogue: &Catalogue) -> (Vec<String>, Option<(bool, String)>) {
    let enrolments = catalogue
        .repositories()
        .expect("records")
        .iter()
        .map(|held| format!("{} {:?}", held.id, held.root_key_ids().expect("keys")))
        .collect();
    let installation = catalogue
        .installation(environment(), &plugin())
        .expect("records")
        .map(|installation| (installation.enabled, format!("{:?}", installation.grant)));
    (enrolments, installation)
}

/// Where no mark stands, the seed's change of root and the pin act on nothing, even in a build that
/// knows a tester set and is given a tester bundle: an owner's enrolment named `official` that
/// holds an installation of the owner's own, which the pin does not name, is as it was before the
/// seed and still holds its caps; a store the development seed made, read by a build with no tester
/// set, is left as it is by a seed of its own bundle; a seed of a tester bundle over an empty store
/// removes and disables nothing and says nothing of a change of root.
#[tokio::test]
async fn the_seed_the_change_of_root_and_the_pin_are_inert_where_no_mark_stands() {
    // An empty store: nothing to disable or remove.
    let empty = tempfile::tempdir().expect("a temporary directory");
    let generation = adapter(empty.path()).await;
    let trust = tester_trust_of(&generation);
    let mut catalogue = offline(empty.path());
    catalogue.trust_as(trust.clone());
    let outcome = catalogue
        .seed(
            &seed_bundle_trusting(&generation, trust),
            environment(),
            RepositoryBudgets::defaults(),
        )
        .await;
    assert!(outcome.failure.is_none(), "{}", outcome.report());
    assert!(
        outcome
            .notes
            .iter()
            .all(|note| !note.contains("changed its root")),
        "{}",
        outcome.report()
    );

    // The owner's own enrolment named official, with an installation the pin does not name, read by
    // a build that knows another tester set and seeds a tester bundle.
    let owners = tempfile::tempdir().expect("a temporary directory");
    let own = adapter(owners.path()).await;
    let mut catalogue = offline(owners.path());
    let official = RepositoryId::new("official").expect("an identifier");
    catalogue
        .enrol(
            Enrolment::new(
                official.clone(),
                RepositoryKind::Official,
                own.metadata_url(),
                own.targets_url(),
                own.root_bytes(),
                RepositoryBudgets::defaults(),
                CapabilityCeiling::default_ceiling(),
            )
            .expect("an enrolment"),
            true,
        )
        .expect("the owner's own enrolment");
    catalogue
        .sync(&official)
        .await
        .expect("a verified generation");
    let other = tempfile::tempdir().expect("a temporary directory");
    let tester = adapter(other.path()).await;
    let planted = trusting_a_pin_edited_by(&tester, |packages| {
        packages[0].manifest_digest = PayloadDigest::of(b"a package the pin names");
    });
    catalogue.trust_as(planted.clone());
    let digest = catalogue
        .index(&official)
        .expect("an activated index")
        .find(&plugin(), &version())
        .expect("the package")
        .manifest_digest;
    catalogue
        .install(
            &official,
            environment(),
            &plugin(),
            &version(),
            digest,
            kr_plugin_catalogue::InstallationGrant::none(),
        )
        .await
        .expect("the pin holds nothing of the owner's own enrolment");
    catalogue
        .set_enabled(environment(), &plugin(), true)
        .await
        .expect("enabled");
    let before = recorded(&catalogue);
    let held = states(&catalogue, &[]);
    assert!(!held[0].ends_at_next_boundary, "{held:?}");
    assert!(
        held[0].grant_cap.contains(&PluginCapability::MetadataMatch),
        "the control: the owner's installation holds its caps beside a pin that names another package"
    );
    let outcome = catalogue
        .seed(
            &seed_bundle_trusting(&tester, planted),
            environment(),
            RepositoryBudgets::defaults(),
        )
        .await;
    assert!(
        outcome
            .notes
            .iter()
            .all(|note| !note.contains("changed its root")),
        "{}",
        outcome.report()
    );
    assert!(!outcome.enrolled, "{}", outcome.report());
    assert_eq!(recorded(&catalogue), before);
    let after = states(&catalogue, &[]);
    assert!(!after[0].ends_at_next_boundary, "{after:?}");
    assert_eq!(after[0].grant_cap, held[0].grant_cap);
    assert!(
        !catalogue
            .is_tester_enrolment(&official_key(&catalogue))
            .expect("records"),
        "the owner's enrolment stays the owner's"
    );

    // A store the development seed made, read by a build with no tester set, seeded again.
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
    let before = recorded(&catalogue);
    let again = catalogue
        .seed(
            &seed_bundle(&generation),
            environment(),
            RepositoryBudgets::defaults(),
        )
        .await;
    assert!(again.failure.is_none(), "{}", again.report());
    assert!(again.notes.is_empty(), "{}", again.report());
    assert_eq!(recorded(&catalogue), before);
}

/// A store whose tester seed skipped the package, because its pin names another manifest, started
/// again by a build that holds no bundle yet and whose pin names the package: the package is in
/// the repository's index and nowhere else.
async fn skipped_then_restarted(home: &std::path::Path) -> (Catalogue, Generation) {
    let generation = adapter(home).await;
    let skipping = trusting_a_pin_edited_by(&generation, |packages| {
        packages[0].manifest_digest = PayloadDigest::of(b"another manifest");
    });
    let mut catalogue = offline(home);
    catalogue.trust_as(skipping.clone());
    let outcome = catalogue
        .seed(
            &seed_bundle_trusting(&generation, skipping),
            environment(),
            RepositoryBudgets::defaults(),
        )
        .await;
    assert!(outcome.installed.is_empty(), "{}", outcome.report());
    assert!(!outcome.skipped.is_empty(), "{}", outcome.report());
    drop(catalogue);

    let mut catalogue = offline(home);
    catalogue.trust_as(tester_trust_of(&generation));
    (catalogue, generation)
}

/// A catalogue of the owner's own, which enrolled the generation under the name `hand-made` and
/// synchronised it.
async fn owners_synchronised(home: &std::path::Path) -> (Catalogue, Generation, RepositoryId) {
    let own = adapter(home).await;
    let mut catalogue = offline(home);
    let hand_made = RepositoryId::new("hand-made").expect("an identifier");
    catalogue
        .enrol(
            Enrolment::new(
                hand_made.clone(),
                RepositoryKind::Official,
                own.metadata_url(),
                own.targets_url(),
                own.root_bytes(),
                RepositoryBudgets::defaults(),
                CapabilityCeiling::default_ceiling(),
            )
            .expect("an enrolment"),
            true,
        )
        .expect("the owner's own enrolment");
    catalogue
        .sync(&hand_made)
        .await
        .expect("a verified generation");
    (catalogue, own, hand_made)
}

/// The manifest digest that the activated generation of `id` names for the package.
fn manifest_digest(catalogue: &Catalogue, id: &RepositoryId) -> PayloadDigest {
    catalogue
        .index(id)
        .expect("an activated generation")
        .find(&plugin(), &version())
        .expect("the package")
        .manifest_digest
}

/// Installs the package from the repository `id`, at the manifest digest its generation names.
async fn install_from(
    catalogue: &mut Catalogue,
    id: &RepositoryId,
) -> Result<Installation, CatalogueError> {
    let digest = manifest_digest(catalogue, id);
    catalogue
        .install(
            id,
            environment(),
            &plugin(),
            &version(),
            digest,
            kr_plugin_catalogue::InstallationGrant::none(),
        )
        .await
}

/// A payload that this start's own bundle does not carry is never requested for a tester package:
/// after a start in which the seed skipped the package, an install of it is refused with the words
/// of the refusal before reachability is asked, and nothing is installed. The control: the same
/// generation enrolled by the owner, whose store holds no payload either, installs by fetching it.
#[tokio::test]
async fn a_payload_outside_the_release_is_never_fetched_for_a_tester_package() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let (mut catalogue, _generation) = skipped_then_restarted(home.path()).await;
    let official = RepositoryId::new("official").expect("an identifier");
    let refused = install_from(&mut catalogue, &official)
        .await
        .expect_err("a payload that nothing carries is not fetched");
    let words = refused.to_string();
    assert!(words.contains(tester::REFUSAL), "{words}");
    assert!(
        words.contains("a fetch from outside the release"),
        "{words}"
    );
    assert!(
        catalogue
            .installation(environment(), &plugin())
            .expect("records")
            .is_none(),
        "nothing was installed"
    );

    // The control: the owner's own enrolment of the same generation fetches the payload.
    let owners = tempfile::tempdir().expect("a temporary directory");
    let (mut catalogue, _own, hand_made) = owners_synchronised(owners.path()).await;
    install_from(&mut catalogue, &hand_made)
        .await
        .expect("the owner's enrolment fetches its payload as before");
}

/// Preparing an owner's confirmation of a package of the tester catalogue that the store does not
/// hold asks for no manifest from outside the release either: the statement of what a grant lets it
/// do is refused with the words of the refusal, before reachability is asked. The control: the
/// owner's own enrolment of the same generation fetches the manifest and answers.
#[tokio::test]
async fn a_manifest_outside_the_release_is_never_fetched_to_prepare_a_confirmation() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let (mut catalogue, _generation) = skipped_then_restarted(home.path()).await;
    let official = RepositoryId::new("official").expect("an identifier");
    let digest = manifest_digest(&catalogue, &official);
    let refused = catalogue
        .grant_statement(
            &official,
            &plugin(),
            &version(),
            digest,
            &kr_plugin_catalogue::InstallationGrant::none(),
        )
        .await
        .expect_err("a manifest that nothing carries is not fetched");
    let words = refused.to_string();
    assert!(words.contains(tester::REFUSAL), "{words}");
    assert!(
        words.contains("a fetch from outside the release"),
        "{words}"
    );

    // The control: the owner's own enrolment of the same generation fetches the manifest.
    let owners = tempfile::tempdir().expect("a temporary directory");
    let (mut catalogue, _own, hand_made) = owners_synchronised(owners.path()).await;
    let digest = manifest_digest(&catalogue, &hand_made);
    catalogue
        .grant_statement(
            &hand_made,
            &plugin(),
            &version(),
            digest,
            &kr_plugin_catalogue::InstallationGrant::none(),
        )
        .await
        .expect("the owner's enrolment fetches its manifest as before");
}

/// The key of the enrolment named official.
fn official_key(catalogue: &Catalogue) -> kr_plugin_catalogue::EnrolmentKey {
    catalogue
        .installation(environment(), &plugin())
        .expect("records")
        .expect("an installation")
        .enrolment
}

fn version() -> PackageVersion {
    PackageVersion::parse("0.1.0").expect("a valid version")
}

/// One build record of an agent, as a signed index names it.
fn build(tag: &str) -> QualifiedBuild {
    QualifiedBuild {
        application: Label::new("Example Agent").expect("a label"),
        distribution: Label::new(tag).expect("a label"),
        version: PackageVersion::parse("1.0.0").expect("a valid version"),
        os: OperatingSystem::Linux,
        architecture: Architecture::X86_64,
        executable_digest: PayloadDigest::of(tag.as_bytes()),
    }
}

/// What a build trusts for the generation's root, with a pin made from the generation's own pin by
/// `edit`.
fn trusting_a_pin_edited_by(
    generation: &Generation,
    edit: impl FnOnce(&mut Vec<tester::PinnedPackage>),
) -> SeedTrust {
    let mut packages = generation.pin().packages().to_vec();
    edit(&mut packages);
    no_tester_set().with_tester(TesterSet::new(
        support::root_keys(&generation.root_bytes_highest()),
        1,
        TesterPin::new(packages),
    ))
}

/// The pins that differ from the package the generation publishes, each in one respect.
fn planted_pins(generation: &Generation) -> Vec<(&'static str, SeedTrust)> {
    vec![
        (
            "another version",
            trusting_a_pin_edited_by(generation, |packages| {
                packages[0].version = PackageVersion::parse("0.2.0").expect("a valid version");
            }),
        ),
        (
            "another manifest digest",
            trusting_a_pin_edited_by(generation, |packages| {
                packages[0].manifest_digest = PayloadDigest::of(b"another manifest");
            }),
        ),
        (
            "a build record the entry lacks",
            trusting_a_pin_edited_by(generation, |packages| {
                packages[0].builds.push(build("required"));
            }),
        ),
        (
            "no package",
            trusting_a_pin_edited_by(generation, Vec::clear),
        ),
    ]
}

/// A tester package is held to the pin where the seed installs it, where an owner installs it and
/// where admission admits it: a pin that differs in the identifier, the version, the manifest
/// digest or a build record refuses it at each place, and the pin that names it whole lets it
/// through at each.
#[tokio::test]
async fn a_tester_package_is_held_to_the_pin_at_the_seed_the_install_and_admission() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let (mut catalogue, generation, installation) = tester_store(home.path()).await;
    let id = catalogue.repositories().expect("records")[0].id.clone();
    let control = states(&catalogue, &[]);
    assert!(
        control[0]
            .grant_cap
            .contains(&PluginCapability::MetadataMatch)
            && !control[0].ends_at_next_boundary,
        "the control: the pin that names the package admits it"
    );

    for (what, trust) in planted_pins(&generation) {
        // Admission: the installed release gets an empty cap and an end at the next boundary.
        catalogue.trust_as(trust.clone());
        let held = states(&catalogue, &[]);
        assert!(
            held[0].grant_cap.is_empty() && held[0].ends_at_next_boundary,
            "{what}: admission leaves the release out"
        );
        let admissions = catalogue
            .admissions(environment(), &[], &this_host())
            .expect("admissions");
        assert!(admissions.packages.is_empty(), "{what}");
        assert!(
            admissions.not_admitted.iter().any(|left| matches!(
                left.reason,
                NotAdmittedReason::TesterPackageNotPinned(_)
            ) && !left
                .detail()
                .contains(tester::INSTALL_AGAIN)),
            "{what}: the current catalogue has no permitted replacement"
        );
        // An install: refused with the pin's words, and the installation is as it was.
        let refused = catalogue
            .install_with(
                &id,
                environment(),
                &plugin(),
                &version(),
                installation.package_digest,
                kr_plugin_catalogue::InstallationGrant::none(),
                None,
                &mut kr_plugin_catalogue::Change::new(&kr_plugin_catalogue::Owner::acting()),
            )
            .await
            .expect_err("a package that differs from the pin is not installed");
        assert!(
            matches!(refused, CatalogueError::Untrusted { .. }),
            "{what}: {refused}"
        );
        assert_eq!(
            catalogue
                .installation(environment(), &plugin())
                .expect("records")
                .expect("kept")
                .package_digest,
            installation.package_digest
        );

        // The seed: a fresh store installs nothing of it, and a later start under the pin that
        // names it installs it.
        let fresh = tempfile::tempdir().expect("a temporary directory");
        let scratch = tempfile::tempdir().expect("a temporary directory");
        let other = adapter(scratch.path()).await;
        let mut seeded = offline(fresh.path());
        let planted = planted_pins(&other)
            .into_iter()
            .find(|(named, _)| *named == what)
            .map(|(_, trust)| trust)
            .expect("the same pin for the other generation");
        seeded.trust_as(planted.clone());
        let outcome = seeded
            .seed(
                &seed_bundle_trusting(&other, planted),
                environment(),
                RepositoryBudgets::defaults(),
            )
            .await;
        assert!(outcome.installed.is_empty(), "{what}: {}", outcome.report());
        assert_eq!(outcome.skipped.len(), 1, "{what}: {}", outcome.report());
        assert!(
            seeded
                .installation(environment(), &plugin())
                .expect("records")
                .is_none(),
            "{what}: nothing was installed"
        );
        let trust = tester_trust_of(&other);
        seeded.trust_as(trust.clone());
        let outcome = seeded
            .seed(
                &seed_bundle_trusting(&other, trust),
                environment(),
                RepositoryBudgets::defaults(),
            )
            .await;
        assert_eq!(
            outcome.installed,
            [plugin()],
            "{what}: {}",
            outcome.report()
        );
    }
}

/// The comparison itself: identity and manifest digest, then the build records as an unordered set
/// of whole values. An absent record and a record the pin does not hold each refuse, and the order
/// of a list changes nothing; a release no entry describes is refused as lacking its records.
#[tokio::test]
async fn the_pin_compares_the_builds_as_a_set_and_refuses_what_differs() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let (catalogue, generation, installation) = tester_store(home.path()).await;
    let id = catalogue.repositories().expect("records")[0].id.clone();
    let entry = catalogue
        .index(&id)
        .expect("an active generation")
        .find(&plugin(), &version())
        .expect("the package")
        .clone();
    let pin_with = |builds: Vec<QualifiedBuild>| {
        let mut packages = generation.pin().packages().to_vec();
        packages[0].builds = builds;
        TesterPin::new(packages)
    };
    let with_builds = |builds: Vec<QualifiedBuild>| {
        let mut entry = entry.clone();
        entry.builds = builds;
        entry
    };
    let (a, b) = (build("a"), build("b"));

    // An entry that repeats one record of the pin does not stand for the record it displaces: the
    // two lists are as long as each other, and every record the entry holds is one the pin holds.
    assert!(
        pin_with(vec![a.clone(), b.clone()])
            .check(&with_builds(vec![a.clone(), a.clone()]))
            .is_err(),
        "a repeated record is no substitute for a required one"
    );
    assert_eq!(generation.pin().check(&entry), Ok(()), "the control");
    assert_eq!(
        pin_with(vec![a.clone(), b.clone()]).check(&with_builds(vec![b.clone(), a.clone()])),
        Ok(()),
        "the order of a list decides nothing"
    );
    assert!(matches!(
        pin_with(vec![a.clone(), b.clone()]).check(&with_builds(vec![a.clone()])),
        Err(tester::PinRefusal::BuildAbsent { .. })
    ));
    assert!(matches!(
        pin_with(vec![a.clone()]).check(&with_builds(vec![a.clone(), b.clone()])),
        Err(tester::PinRefusal::BuildUnpinned { .. })
    ));
    assert!(matches!(
        pin_with(vec![a.clone()]).check(&with_builds(vec![b])),
        Err(tester::PinRefusal::BuildAbsent { .. })
    ));
    let mut moved = build("a");
    moved.executable_digest = PayloadDigest::of(b"another executable");
    assert!(matches!(
        pin_with(vec![a.clone()]).check(&with_builds(vec![moved])),
        Err(tester::PinRefusal::BuildAbsent { .. })
    ));

    // A release the current generation no longer carries cannot show its records.
    assert!(matches!(
        generation.pin().check_without_entry(
            &installation.plugin_id,
            &installation.version,
            installation.package_digest
        ),
        Err(tester::PinRefusal::BuildAbsent { .. })
    ));
    assert!(matches!(
        generation.pin().check_without_entry(
            &installation.plugin_id,
            &PackageVersion::parse("0.0.9").expect("a valid version"),
            installation.package_digest
        ),
        Err(tester::PinRefusal::Version { .. })
    ));
}

/// A pin made from an index names every package of it whole: for each entry the identifier, the
/// version, the digest of the manifest and every build record. The index here holds two distinct
/// entries, each with two records of its own. The pin so made equals the one written out by hand
/// from the two, accepts each entry, refuses an entry with one record dropped as lacking it, and
/// refuses an entry with one record added as holding what it does not pin.
#[tokio::test]
async fn a_pin_from_an_index_names_every_build() {
    let home = tempfile::tempdir().expect("a temporary directory");
    let generation = adapter(home.path()).await;
    let bytes = std::fs::read(generation.directory().join("targets").join("index.json"))
        .expect("a written index");
    let mut index: CatalogueIndex = serde_json::from_slice(&bytes).expect("a readable index");
    assert_eq!(
        index.entries.len(),
        1,
        "the generation publishes one package"
    );
    let (a, b) = (build("a"), build("b"));
    index.entries[0].builds = vec![a.clone(), b.clone()];
    let first = index.entries[0].clone();

    // A second entry that differs from the first in every part the pin holds: the identifier, the
    // version, the digest of the manifest and both records.
    let second_id = PluginId::new("kalareach/second").expect("a valid plugin identifier");
    let second_version = PackageVersion::parse("0.2.0").expect("a valid version");
    let second_digest = PayloadDigest::of(b"the manifest of the second package");
    let (c, d) = (build("c"), build("d"));
    let mut second = first.clone();
    second.plugin_id = second_id.clone();
    second.version = second_version.clone();
    second.manifest_digest = second_digest;
    second.builds = vec![c.clone(), d.clone()];
    index.entries.push(second.clone());

    let pin = TesterPin::from_index(&index);
    let by_hand = TesterPin::new(vec![
        tester::PinnedPackage {
            plugin_id: first.plugin_id.clone(),
            version: first.version.clone(),
            manifest_digest: first.manifest_digest,
            builds: vec![a, b],
        },
        tester::PinnedPackage {
            plugin_id: second_id,
            version: second_version,
            manifest_digest: second_digest,
            builds: vec![c, d],
        },
    ]);
    assert_eq!(
        pin, by_hand,
        "the pin holds the identity of both entries and both records of each"
    );

    for entry in [first, second] {
        let name = entry.plugin_id.clone();
        assert_eq!(pin.check(&entry), Ok(()), "the control: {name} itself");

        let mut dropped = entry.clone();
        dropped.builds.pop();
        assert!(
            matches!(
                pin.check(&dropped),
                Err(tester::PinRefusal::BuildAbsent { .. })
            ),
            "{name} without one of the pinned records is refused as lacking it"
        );
        let mut added = entry;
        added.builds.push(build("e"));
        assert!(
            matches!(
                pin.check(&added),
                Err(tester::PinRefusal::BuildUnpinned { .. })
            ),
            "{name} with a record the pin does not hold is refused"
        );
    }
}

/// A build with the feature compiles the tester set of the bundle that the repository commits: the
/// key of the root's own role and no key of another role, the root's own threshold, and a pin made
/// from the bundle's index, which is generation 1 with two entries: the two agents, each at the
/// version written here, with the build records written here (none for one, one for the other: a
/// Codex build for macOS on arm64).
#[cfg(feature = "tester-trust")]
#[test]
fn the_compiled_set_holds_the_root_role_key_alone() {
    let (_, files) = support::committed_tester_bundle();
    let root: serde_json::Value =
        serde_json::from_slice(&files["metadata/root.json"]).expect("a readable root");
    let keys_of = |role: &str| -> Vec<String> {
        root["signed"]["roles"][role]["keyids"]
            .as_array()
            .unwrap_or_else(|| panic!("the root names keys for the {role} role"))
            .iter()
            .map(|key| key.as_str().expect("a key identifier").to_owned())
            .collect()
    };
    let trust = SeedTrust::compiled();
    assert!(
        trust.tester().is_some(),
        "a build with the feature knows the tester set"
    );
    let set = trust.tester().expect("the tester set");
    let root_keys = keys_of("root");
    assert_eq!(root_keys.len(), 1, "the committed root names one root key");
    assert!(
        set.keys() == root_keys.as_slice(),
        "the set holds the key of the root's own role"
    );
    for role in ["targets", "snapshot", "timestamp"] {
        let others = keys_of(role);
        assert!(!others.is_empty(), "the committed root names a {role} key");
        assert!(
            others.iter().all(|key| !set.keys().contains(key)),
            "the set holds no key of the {role} role"
        );
    }
    assert_eq!(set.keys().len(), 1, "the set holds one key and no other");
    assert_eq!(
        Some(set.threshold()),
        root["signed"]["roles"]["root"]["threshold"].as_u64(),
        "the set holds the root's own threshold"
    );

    let targets: serde_json::Value =
        serde_json::from_slice(&files["metadata/targets.json"]).expect("readable targets");
    assert_eq!(
        targets["signed"]["targets"]
            .as_object()
            .map(serde_json::Map::len),
        Some(16),
        "the generation signs sixteen targets"
    );
    let index: CatalogueIndex =
        serde_json::from_slice(&files["targets/index.json"]).expect("a readable index");
    assert_eq!(index.generation.get(), 1, "the first set is generation 1");
    assert_eq!(index.entries.len(), 2, "the index lists two packages");
    assert_eq!(
        set.pin(),
        &TesterPin::from_index(&index),
        "the pin is made from the entries of the committed index"
    );

    let mut pinned: Vec<(String, String, usize)> = set
        .pin()
        .packages()
        .iter()
        .map(|package| {
            (
                package.plugin_id.to_string(),
                package.version.to_string(),
                package.builds.len(),
            )
        })
        .collect();
    pinned.sort();
    assert_eq!(
        pinned,
        vec![
            ("kalareach/claude-code".to_owned(), "0.5.0".to_owned(), 0),
            ("kalareach/codex".to_owned(), "0.4.0".to_owned(), 1),
        ],
        "the pin names the two agents and the build records of each"
    );
    let codex = set
        .pin()
        .packages()
        .iter()
        .find(|package| package.plugin_id.to_string() == "kalareach/codex")
        .expect("the pin names the Codex package");
    let native = &codex.builds[0];
    assert_eq!(native.application.as_str(), "codex");
    assert_eq!(native.os, OperatingSystem::MacOs);
    assert_eq!(native.architecture, Architecture::Aarch64);
}

#[tokio::test]
async fn removal_proves_no_match_to_a_later_tester_pin() {
    let home = tempfile::tempdir().expect("directory");
    let generation = Generation::build(
        home.path(),
        GenerationSpec {
            builds: vec![build("original")],
            ..GenerationSpec::default()
        },
    )
    .await;
    let mut catalogue = offline(home.path());
    let trust = tester_trust_of(&generation);
    catalogue.trust_as(trust.clone());
    let outcome = catalogue
        .seed(
            &seed_bundle_trusting(&generation, trust),
            environment(),
            RepositoryBudgets::defaults(),
        )
        .await;
    assert!(outcome.failure.is_none(), "{}", outcome.report());
    let installed = catalogue
        .installation(environment(), &plugin())
        .expect("records")
        .expect("installed");
    catalogue
        .remove_repository(&installed.repository)
        .expect("remove");
    let revision = catalogue.admission_revision().expect("revision");
    let mut variants = planted_pins(&generation);
    variants.push((
        "absent build",
        trusting_a_pin_edited_by(&generation, |packages| packages[0].builds.clear()),
    ));
    variants.push((
        "changed build",
        trusting_a_pin_edited_by(&generation, |packages| {
            packages[0].builds[0].executable_digest = PayloadDigest::of(b"changed")
        }),
    ));
    variants.push((
        "different ID",
        trusting_a_pin_edited_by(&generation, |packages| {
            packages[0].plugin_id = PluginId::new("kalareach/another").expect("id")
        }),
    ));
    for (case, later) in variants {
        catalogue.trust_as(later);
        let answer = catalogue
            .admissions(environment(), &[], &this_host())
            .expect("answer");
        assert!(answer.packages.is_empty() && answer.withheld.is_empty());
        assert_eq!(answer.revision, revision);
        assert_eq!(answer.releases.len(), 1);
        let state = &answer.releases[0];
        assert!(
            state.grant_cap.is_empty() && state.ends_at_next_boundary && state.revocation.is_none()
        );
        assert_eq!(answer.not_admitted.len(), 1);
        let left = &answer.not_admitted[0];
        let reason = if matches!(case, "no package" | "different ID") {
            NotAdmittedReason::TesterCatalogueNotTrusted
        } else {
            NotAdmittedReason::TesterRepositoryRemoved
        };
        assert_eq!(left.reason, reason, "removal after pin change: {case}");
        assert!(!left.detail().contains(tester::INSTALL_AGAIN));
    }
}

async fn replacement(
    home: &std::path::Path,
    revoked: bool,
) -> (Catalogue, Installation, Generation) {
    fn revoke(entry: &mut kr_plugin_sdk::catalogue::IndexEntry) {
        use kr_plugin_sdk::catalogue::{RevocationReason, RevocationRecord};
        use kr_plugin_sdk::text::Summary;
        use kr_protocol::scalars::{Nullable, TimestampMs};
        entry.revocation = Nullable(Some(RevocationRecord {
            reason: RevocationReason::Vulnerable,
            revoked_at: TimestampMs::new(1_760_000_100_000),
            statement: Summary::new("Withdrawn release").expect("statement"),
        }));
    }
    let (mut catalogue, first, original) = tester_store(home).await;
    let next = Generation::build(
        &home.join("newer"),
        GenerationSpec {
            keys: Some(first.keys()),
            generation: 2,
            package_version: "0.2.0".to_owned(),
            builds: vec![build("current")],
            capabilities: vec![
                PluginCapability::MetadataMatch,
                PluginCapability::DeclarativePresentation,
                PluginCapability::BrokerSemanticEvents,
            ],
            edit_entry: revoked.then_some(revoke),
            ..GenerationSpec::default()
        },
    )
    .await;
    let trust = tester_trust_of(&next);
    catalogue.trust_as(trust.clone());
    let source = seed_bundle_trusting(&next, trust);
    let outcome = catalogue
        .seed(&source, environment(), RepositoryBudgets::defaults())
        .await;
    assert!(outcome.failure.is_none(), "{}", outcome.report());
    assert_eq!(outcome.activated, Some(source.generation()));
    assert_ne!(original.package_digest, next.manifest_digest());
    (catalogue, original, next)
}

fn advises_install(catalogue: &Catalogue) -> bool {
    let answer = catalogue
        .admissions(environment(), &[], &this_host())
        .expect("admissions");
    assert!(answer.packages.is_empty());
    assert_eq!(answer.not_admitted.len(), 1);
    assert!(answer.releases[0].grant_cap.is_empty() && answer.releases[0].ends_at_next_boundary);
    answer.not_admitted[0]
        .detail()
        .contains(tester::INSTALL_AGAIN)
}

#[tokio::test]
async fn the_active_generation_must_offer_the_whole_replacement_build() {
    let home = tempfile::tempdir().expect("store");
    let (mut catalogue, _, next) = replacement(home.path(), false).await;
    catalogue.trust_as(trusting_a_pin_edited_by(&next, |packages| {
        packages[0].builds[0].executable_digest = PayloadDigest::of(b"different");
    }));
    assert!(
        !advises_install(&catalogue),
        "replacement has the wrong build"
    );
}

#[tokio::test]
async fn a_revoked_replacement_is_no_remedy() {
    let home = tempfile::tempdir().expect("store");
    let (catalogue, _, _) = replacement(home.path(), true).await;
    assert!(!advises_install(&catalogue), "revoked replacement");
}

#[tokio::test]
async fn an_installation_pin_blocks_replacement_advice() {
    let home = tempfile::tempdir().expect("store");
    let (mut catalogue, original, _) = replacement(home.path(), false).await;
    catalogue
        .pin_package(environment(), &plugin(), Some(original.package_digest))
        .expect("pin");
    assert!(
        !advises_install(&catalogue),
        "installation pin forbids replacement"
    );
}

#[tokio::test]
async fn policy_denial_takes_precedence_over_a_replacement() {
    let home = tempfile::tempdir().expect("store");
    let (mut catalogue, _, _) = replacement(home.path(), false).await;
    catalogue
        .set_allowed_adapters(Some(BTreeSet::new()), &Owner::acting())
        .expect("deny");
    assert!(
        !advises_install(&catalogue),
        "the policy excludes the replacement"
    );
    let answer = catalogue
        .admissions(environment(), &[], &this_host())
        .expect("admissions");
    assert_eq!(answer.not_admitted[0].reason, NotAdmittedReason::NotAllowed);
}

#[tokio::test]
async fn the_recommended_replacement_installs_and_is_admitted() {
    let home = tempfile::tempdir().expect("store");
    let (mut catalogue, original, next) = replacement(home.path(), false).await;
    assert!(
        advises_install(&catalogue),
        "a permitted replacement is available"
    );
    catalogue
        .install(
            &original.repository,
            environment(),
            &plugin(),
            &PackageVersion::parse("0.2.0").expect("version"),
            next.manifest_digest(),
            InstallationGrant::none(),
        )
        .await
        .expect("install");
    let answer = catalogue
        .admissions(environment(), &[], &this_host())
        .expect("admissions");
    assert_eq!(answer.packages.len(), 1);
    assert!(answer.not_admitted.is_empty());
}

#[tokio::test]
async fn a_held_generation_cannot_supply_a_later_release() {
    let home = tempfile::tempdir().expect("store");
    let (mut catalogue, first, original) = tester_store(home.path()).await;
    let next = Generation::build(
        &home.path().join("newer"),
        GenerationSpec {
            keys: Some(first.keys()),
            generation: 2,
            package_version: "0.2.0".to_owned(),
            ..GenerationSpec::default()
        },
    )
    .await;
    let trust = tester_trust_of(&next);
    catalogue.trust_as(trust.clone());
    let source = seed_bundle_trusting(&next, trust);
    catalogue
        .pin(
            &original.repository,
            Some(kr_protocol::ids::RepositoryGeneration::new(1)),
        )
        .expect("hold generation");
    let outcome = catalogue
        .seed(&source, environment(), RepositoryBudgets::defaults())
        .await;
    assert!(
        outcome.failure.is_none() && outcome.activated.is_none(),
        "{}",
        outcome.report()
    );
    assert!(
        !advises_install(&catalogue),
        "the active generation lacks the release"
    );
}
