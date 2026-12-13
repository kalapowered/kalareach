//! A removed seed cannot become an owner's enrolment when its mark is lost.

use std::path::Path;

use kr_plugin_catalogue::{EnrolmentKey, UnboundBroker};
use rusqlite::Connection;

use super::*;

fn open(home: &Path) -> Catalogue {
    let mut catalogue = Catalogue::open_environment(
        &home.join("catalogue"),
        Arc::new(UnboundBroker),
        Arc::new(RepositoryTransport::local_only("offline")),
        environment(),
        home,
    )
    .expect("open the environment catalogue");
    catalogue.set_fetches_network(false);
    catalogue
}

fn allocate(home: &Path) {
    let id = environment();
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

async fn seed(catalogue: &mut Catalogue, source: &Path) -> SeedTrust {
    let generation = Generation::build(
        source,
        GenerationSpec {
            capabilities: ASKED.to_vec(),
            ..GenerationSpec::default()
        },
    )
    .await;
    let trust = tester_trust_of(&generation);
    catalogue.trust_as(trust.clone());
    let outcome = catalogue
        .seed(
            &seed_bundle_trusting(&generation, trust.clone()),
            environment(),
            RepositoryBudgets::defaults(),
        )
        .await;
    assert!(outcome.failure.is_none(), "{}", outcome.report());
    trust
}

#[derive(Clone, Copy)]
enum Store {
    Legacy,
    Tracked,
    Replacement,
}

async fn removed(home: &Path, store: Store) -> (Connection, Installation, SeedTrust) {
    if matches!(store, Store::Legacy) {
        drop(offline(home));
    }
    allocate(home);
    let mut catalogue = open(home);
    let mut trust = seed(&mut catalogue, &home.join("first")).await;
    let original = official_key(&catalogue);
    if matches!(store, Store::Replacement) {
        trust = seed(&mut catalogue, &home.join("second")).await;
    }
    let official = RepositoryId::new("official").expect("id");
    let digest = manifest_digest(&catalogue, &official);
    catalogue
        .install_with(
            &official,
            environment(),
            &plugin(),
            &version(),
            digest,
            grant_of(&[
                PluginCapability::TerminalStream,
                PluginCapability::UpstreamAction,
            ]),
            None,
            &mut Change::new(&Owner::confirming()),
        )
        .await
        .expect("confirmed installation");
    catalogue
        .set_enabled(environment(), &plugin(), true)
        .await
        .expect("enable");
    let installation = catalogue
        .installation(environment(), &plugin())
        .expect("records")
        .expect("installed");
    assert_eq!(
        installation.enrolment != original,
        matches!(store, Store::Replacement)
    );
    let before = catalogue
        .admissions(environment(), &[], &this_host())
        .expect("control");
    assert_eq!(before.packages.len(), 1);
    assert_eq!(before.releases[0].grant_cap, BTreeSet::from(ASKED));
    catalogue
        .remove_repository(&official)
        .expect("owner removal");
    let db = Connection::open(
        catalogue
            .root()
            .join(kr_plugin_catalogue::db::DATABASE_FILE),
    )
    .expect("database");
    let key = &installation.enrolment;
    assert_eq!(
        db.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
            .expect("format"),
        if matches!(store, Store::Legacy) { 3 } else { 4 }
    );
    assert_eq!(setting(&db, &format!("removed:{key}")), "1");
    assert_eq!(setting(&db, &format!("seeded:{key}")), "tester");
    if !matches!(store, Store::Legacy) {
        assert_eq!(setting(&db, "setup:key"), original.as_str());
    }
    (db, installation, trust)
}

fn setting(db: &Connection, name: &str) -> String {
    db.query_row("SELECT value FROM settings WHERE name=?1", [name], |row| {
        row.get(0)
    })
    .expect("setting")
}

fn check_refusal(catalogue: &Catalogue, installation: &Installation) {
    let live = [held_release(installation), earlier_release(installation)];
    let answer = catalogue
        .admissions(environment(), &live, &this_host())
        .expect("admissions");
    assert!(
        answer.packages.is_empty(),
        "removed seed admitted a package"
    );
    assert_eq!(answer.releases.len(), 2);
    for held in &live {
        let state = state_of(&answer.releases, &key_of_release(held)).expect("release");
        assert!(state.ends_at_next_boundary && state.grant_cap.is_empty());
        assert!(state.revocation.is_none());
    }
    assert_eq!(answer.not_admitted.len(), 1);
    let refusal = &answer.not_admitted[0];
    assert_eq!(refusal.reason, NotAdmittedReason::TesterCatalogueNotTrusted);
    assert!(refusal.detail().contains(tester::NOT_TRUSTED));
    assert!(
        catalogue
            .is_tester_enrolment(&installation.enrolment)
            .expect("origin")
    );
    assert_eq!(
        catalogue.standing(installation, None),
        Some(NotAdmittedReason::TesterCatalogueNotTrusted)
    );
}

async fn check_missing_mark(store: Store) {
    for moved in [false, true] {
        let home = tempfile::tempdir().expect("directory");
        let (db, installation, trust) = removed(home.path(), store).await;
        let key = &installation.enrolment;
        let mark = format!("seeded:{key}");
        if moved {
            let other = EnrolmentKey::generate().expect("another key");
            assert_eq!(
                db.execute(
                    "UPDATE settings SET name=?2 WHERE name=?1",
                    [mark, format!("seeded:{other}")]
                )
                .expect("move"),
                1
            );
        } else {
            assert_eq!(
                db.execute("DELETE FROM settings WHERE name=?1", [mark])
                    .expect("lose"),
                1
            );
        }
        for build in [no_tester_set(), trust] {
            let mut catalogue = open(home.path());
            catalogue.trust_as(build);
            check_refusal(&catalogue, &installation);
        }
    }
}

#[tokio::test]
async fn a_removed_seed_without_its_mark_stays_excluded_in_format_three() {
    check_missing_mark(Store::Legacy).await;
}

#[tokio::test]
async fn a_removed_seed_without_its_mark_stays_excluded_after_root_replacement() {
    check_missing_mark(Store::Replacement).await;
}

#[tokio::test]
async fn a_removed_seed_with_its_original_lineage_stays_excluded() {
    check_missing_mark(Store::Tracked).await;
}

#[tokio::test]
async fn standing_includes_the_removed_key_even_when_the_mark_moves() {
    let home = tempfile::tempdir().expect("directory");
    let (db, installation, trust) = removed(home.path(), Store::Legacy).await;
    let key = installation.enrolment;
    let other = EnrolmentKey::generate().expect("another key");
    assert_eq!(
        db.execute(
            "UPDATE settings SET name=?2 WHERE name=?1",
            [format!("seeded:{key}"), format!("seeded:{other}")]
        )
        .expect("move"),
        1
    );
    let mut catalogue = open(home.path());
    catalogue.trust_as(trust);
    let initial = catalogue.admission_revision().expect("revision");
    assert!(
        catalogue
            .settle_tester_standing(&Owner::acting())
            .expect("settle")
    );
    let mut keys = [key.to_string(), other.to_string()];
    keys.sort();
    assert_eq!(
        setting(&db, "tester_standing"),
        keys.join(","),
        "standing lost the removed key"
    );
    catalogue.trust_as(no_tester_set());
    assert!(
        !catalogue
            .settle_tester_standing(&Owner::acting())
            .expect("unchanged")
    );
    assert_eq!(
        catalogue.admission_revision().expect("revision"),
        initial + 1
    );
}

#[tokio::test]
async fn an_unreadable_removal_can_deny_but_cannot_silence_the_warning() {
    let home = tempfile::tempdir().expect("directory");
    let (db, installation, trust) = removed(home.path(), Store::Legacy).await;
    let key = &installation.enrolment;
    db.execute_batch(
        "DELETE FROM settings WHERE name GLOB 'seeded:*';
        UPDATE settings SET value=X'FF' WHERE name GLOB 'removed:*';
        INSERT INTO settings VALUES ('removed:not-a-key',X'FE');",
    )
    .expect("damage");
    let mut catalogue = open(home.path());
    catalogue.trust_as(trust);
    check_refusal(&catalogue, &installation);
    assert!(
        catalogue
            .settle_tester_standing(&Owner::acting())
            .expect("settle without decoding removal values")
    );
    assert_eq!(setting(&db, "tester_standing"), key.as_str());
    catalogue
        .uninstall(environment(), &plugin())
        .expect("owner can still uninstall");
}

#[tokio::test]
async fn a_removed_development_seed_keeps_its_recorded_cap() {
    // Use the same signed generation in two stores. Only the seed writes a mark.
    let owner_home = tempfile::tempdir().expect("owner directory");
    let (mut owner, generation, repository) = owners_synchronised(owner_home.path()).await;
    let owned = install_from(&mut owner, &repository)
        .await
        .expect("owner install");
    owner
        .set_enabled(environment(), &plugin(), true)
        .await
        .expect("enable");

    let home = tempfile::tempdir().expect("directory");
    let bundle = seed_bundle(&generation);
    let mut catalogue = offline(home.path());
    catalogue.trust_as(bundle.trust().clone());
    let outcome = catalogue
        .seed(&bundle, environment(), RepositoryBudgets::defaults())
        .await;
    assert!(outcome.failure.is_none(), "{}", outcome.report());
    assert_eq!(outcome.installed, [plugin()]);
    let installed = catalogue
        .installation(environment(), &plugin())
        .expect("records")
        .expect("installed");
    assert_eq!(installed.package_digest, owned.package_digest);
    assert!(
        !catalogue
            .is_tester_enrolment(&installed.enrolment)
            .expect("origin")
    );

    let before = states(&catalogue, &[]);
    assert_eq!(before.len(), 1);
    assert_eq!(
        before[0].grant_cap,
        BTreeSet::from([
            PluginCapability::MetadataMatch,
            PluginCapability::DeclarativePresentation,
            PluginCapability::BrokerSemanticEvents,
        ])
    );
    assert!(!before[0].ends_at_next_boundary);
    let owner_before = states(&owner, &[]);
    assert_eq!(owner_before.len(), 1);
    assert_eq!(owner_before[0].grant_cap, before[0].grant_cap);
    assert!(!owner_before[0].ends_at_next_boundary);

    // A tester build does not trust this generated development root. While
    // it is enrolled the owner and seed must therefore have different standing.
    let compiled = SeedTrust::compiled();
    assert_eq!(compiled.tester().is_some(), cfg!(feature = "tester-trust"));
    let builds = [no_tester_set(), another_tester_set(), compiled];
    for build in &builds {
        owner.trust_as(build.clone());
        assert_eq!(states(&owner, &[]), owner_before);
        catalogue.trust_as(build.clone());
        if build.tester().is_some() {
            let rejected = catalogue
                .admissions(environment(), &[], &this_host())
                .expect("admissions");
            assert!(rejected.packages.is_empty());
            assert_eq!(rejected.not_admitted.len(), 1);
            assert_eq!(
                rejected.not_admitted[0].reason,
                NotAdmittedReason::TesterCatalogueNotTrusted
            );
            assert_eq!(rejected.releases.len(), 1);
            assert!(
                rejected.releases[0].grant_cap.is_empty()
                    && rejected.releases[0].ends_at_next_boundary
            );
        } else {
            assert_eq!(states(&catalogue, &[]), before);
        }
    }

    catalogue.trust_as(no_tester_set());
    catalogue
        .remove_repository(&installed.repository)
        .expect("removed");
    owner.remove_repository(&repository).expect("owner removal");
    drop(catalogue);
    drop(owner);
    for build in builds {
        let mut owner = offline(owner_home.path());
        owner.trust_as(build.clone());
        assert_eq!(states(&owner, &[]), owner_before);
        let mut catalogue = offline(home.path());
        catalogue.trust_as(build);
        assert_eq!(
            states(&catalogue, &[]),
            before,
            "the development removal changed the cap"
        );
        assert!(
            !catalogue
                .settle_tester_standing(&Owner::acting())
                .expect("settle")
        );
    }
}
