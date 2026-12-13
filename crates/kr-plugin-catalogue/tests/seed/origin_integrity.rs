use super::*;
use kr_plugin_catalogue::{
    Authority, CatalogueResult, Effect, EnrolmentKey, NotAdmittedReason, RepositoryId,
    tester::{TesterPin, TesterSet},
};
use kr_plugin_sdk::catalogue::QualifiedBuild;
use kr_plugin_sdk::matching::{Architecture, OperatingSystem};
use kr_plugin_sdk::text::Label;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};

fn ordinary() -> SeedTrust {
    SeedTrust::named(Vec::new(), 1, None)
}

async fn bundle(home: &Path) -> SeedBundle {
    let generation = Generation::build(home, agent_spec(1)).await;
    seed_bundle_trusting(&generation, support::tester_trust_of(&generation))
}

async fn apply(catalogue: &mut Catalogue, bundle: &SeedBundle) {
    catalogue.trust_as(bundle.trust().clone());
    let outcome = catalogue.seed(bundle, environment(), budgets()).await;
    assert!(outcome.failure.is_none(), "{}", outcome.report());
    assert!(outcome.enrolled && outcome.activated.is_some());
}

async fn confirmed(catalogue: &mut Catalogue) -> Installation {
    let id = RepositoryId::new("official").expect("id");
    let digest = catalogue
        .index(&id)
        .expect("index")
        .find(&plugin(), &version())
        .expect("entry")
        .manifest_digest;
    catalogue
        .install_with(
            &id,
            environment(),
            &plugin(),
            &version(),
            digest,
            requested_grant(),
            None,
            &mut Change::new(&Owner::confirming()),
        )
        .await
        .expect("install");
    let held = catalogue
        .set_enabled(environment(), &plugin(), true)
        .await
        .expect("enable");
    let answer = catalogue
        .admissions(environment(), &[], &this_host())
        .expect("control");
    assert_eq!(answer.packages.len(), 1);
    assert!(
        answer.releases[0]
            .grant_cap
            .contains(&PluginCapability::TranscriptTail)
    );
    held
}

fn excluded(catalogue: &Catalogue, held: &Installation) {
    let answer = catalogue
        .admissions(environment(), &[live_release(held)], &this_host())
        .expect("admission");
    assert!(
        answer.packages.is_empty(),
        "ambiguous origin admitted a package"
    );
    let state = state_of(&answer.releases, &ReleaseOrigin::of(held));
    assert!(state.grant_cap.is_empty() && state.ends_at_next_boundary);
    assert_eq!(answer.not_admitted.len(), 1);
    assert_eq!(
        answer.not_admitted[0].reason,
        NotAdmittedReason::TesterCatalogueNotTrusted
    );
}

async fn started(home: &Path, replacement: bool, source: &SeedBundle) -> Catalogue {
    if !replacement {
        legacy(home);
    }
    let mut catalogue = offline(home);
    if replacement {
        apply(&mut catalogue, &bundle(&home.join("first")).await).await;
    }
    apply(&mut catalogue, source).await;
    assert_eq!(recorded_format(home), if replacement { 4 } else { 3 });
    catalogue
}

#[tokio::test]
async fn provenance_denies_owner_access_before_removal() {
    for replacement in [false, true] {
        let home = tempfile::tempdir().expect("store");
        let source = bundle(home.path()).await;
        let mut catalogue = started(home.path(), replacement, &source).await;
        let held = confirmed(&mut catalogue).await;
        let db = old_connection(home.path());
        assert_eq!(
            db.execute("DELETE FROM settings WHERE name GLOB 'seeded:*'", [])
                .expect("lose mark"),
            1
        );
        for trust in [ordinary(), source.trust().clone()] {
            catalogue.trust_as(trust);
            excluded(&catalogue, &held);
            catalogue
                .settle_tester_standing(&Owner::acting())
                .expect("settle");
            let keys: String = db
                .query_row(
                    "SELECT value FROM settings WHERE name='tester_standing'",
                    [],
                    |row| row.get(0),
                )
                .expect("standing");
            assert!(
                keys.split(',').any(|key| key == held.enrolment.as_str()),
                "standing omitted provenance"
            );
        }
    }
}

#[tokio::test]
async fn removal_keeps_the_choice_when_only_provenance_survives() {
    for replacement in [false, true] {
        let home = tempfile::tempdir().expect("store");
        let source = bundle(home.path()).await;
        let mut catalogue = started(home.path(), replacement, &source).await;
        let held = confirmed(&mut catalogue).await;
        let db = old_connection(home.path());
        assert_eq!(
            db.execute("DELETE FROM settings WHERE name GLOB 'seeded:*'", [])
                .expect("lose mark"),
            1
        );
        catalogue
            .remove_repository(&held.repository)
            .expect("remove");
        drop(catalogue);
        for trust in [ordinary(), source.trust().clone()] {
            let mut reopened = offline(home.path());
            reopened.trust_as(trust);
            assert!(
                has_record(&reopened, &format!("removed:{}", held.enrolment)),
                "removal lost the choice"
            );
            assert!(!has_record(&reopened, "seed_provenance:"));
            excluded(&reopened, &held);
            let outcome = reopened.seed(&source, environment(), budgets()).await;
            assert!(
                outcome.failure.is_none() && !outcome.committed,
                "{}",
                outcome.report()
            );
            assert!(reopened.repositories().expect("repositories").is_empty());
        }
    }
}

#[tokio::test]
async fn a_moved_mark_cannot_remove_an_owner_repository() {
    for (name, kind) in [
        ("mirror", RepositoryKind::Mirror),
        ("official", RepositoryKind::Official),
    ] {
        let home = tempfile::tempdir().expect("store");
        let source = bundle(&home.path().join("tester")).await;
        let mut catalogue = started(home.path(), false, &source).await;
        let old = installed(&catalogue).expect("installation");
        catalogue
            .uninstall(environment(), &plugin())
            .expect("uninstall");
        catalogue
            .remove_repository(&old.repository)
            .expect("remove");
        let mine = Generation::build(home.path(), agent_spec(1)).await;
        let id = RepositoryId::new(name).expect("id");
        catalogue
            .enrol(
                Enrolment::new(
                    id.clone(),
                    kind,
                    mine.metadata_url(),
                    mine.targets_url(),
                    mine.root_bytes(),
                    budgets(),
                    CapabilityCeiling::default_ceiling(),
                )
                .expect("repository"),
                true,
            )
            .expect("enrol");
        catalogue.sync(&id).await.expect("sync");
        catalogue
            .install_with(
                &id,
                environment(),
                &plugin(),
                &version(),
                mine.manifest_digest(),
                requested_grant(),
                None,
                &mut Change::new(&Owner::confirming()),
            )
            .await
            .expect("install");
        let held = catalogue
            .set_enabled(environment(), &plugin(), true)
            .await
            .expect("enable");
        let repositories = catalogue.repository_views().expect("repositories");
        let db = old_connection(home.path());
        assert_eq!(
            db.execute(
                "UPDATE settings SET name=?1 WHERE name GLOB 'seeded:*'",
                [format!("seeded:{}", held.enrolment)]
            )
            .expect("move"),
            1
        );
        let outcome = catalogue.seed(&source, environment(), budgets()).await;
        drop(catalogue);
        let reopened = offline(home.path());
        assert_eq!(
            reopened.repository_views().expect("records"),
            repositories,
            "moved mark changed an owner repository"
        );
        assert_eq!(installed(&reopened), Some(held));
        assert!(
            !outcome.committed && !outcome.notes.is_empty(),
            "{}",
            outcome.report()
        );
    }
}

#[tokio::test]
async fn a_conflict_between_commits_stops_root_removal() {
    let home = tempfile::tempdir().expect("store");
    let mut catalogue = offline(home.path());
    apply(&mut catalogue, &bundle(home.path()).await).await;
    let repositories = catalogue.repository_views().expect("repositories");
    let next = bundle(&home.path().join("next")).await;
    let db = old_connection(home.path());
    kr_plugin_catalogue::seed::interleave::once(SeedPoint::AfterTesterRootDisabled, move || {
        let other = EnrolmentKey::generate().expect("key");
        db.execute(
            "INSERT INTO settings VALUES (?1,'1')",
            [format!("removed:{other}")],
        )
        .expect("conflict");
    });
    catalogue.trust_as(next.trust().clone());
    let outcome = catalogue.seed(&next, environment(), budgets()).await;
    assert_eq!(
        catalogue.repository_views().expect("records"),
        repositories,
        "the second commit ignored a conflict"
    );
    assert!(!installed(&catalogue).expect("held").enabled);
    assert!(outcome.failure.is_some() || !outcome.notes.is_empty());
}

async fn false_development_mark(install: bool) {
    for replacement in [false, true] {
        let home = tempfile::tempdir().expect("store");
        let generation = Generation::build(
            home.path(),
            GenerationSpec {
                builds: vec![QualifiedBuild {
                    application: Label::new("Example").expect("label"),
                    distribution: Label::new("stable").expect("label"),
                    version: version(),
                    os: OperatingSystem::Linux,
                    architecture: Architecture::X86_64,
                    executable_digest: PayloadDigest::of(b"original"),
                }],
                ..agent_spec(1)
            },
        )
        .await;
        let source = seed_bundle_trusting(&generation, support::tester_trust_of(&generation));
        let mut catalogue = started(home.path(), replacement, &source).await;
        let held = confirmed(&mut catalogue).await;
        let mut pin = generation.pin().packages().to_vec();
        pin[0].builds[0].executable_digest = PayloadDigest::of(b"changed");
        let trust = ordinary().with_tester(TesterSet::new(
            support::root_keys(source.highest_root()),
            1,
            TesterPin::new(pin),
        ));
        let db = old_connection(home.path());
        for value in ["1", "development"] {
            assert_eq!(
                db.execute(
                    "UPDATE settings SET value=?1 WHERE name GLOB 'seeded:*'",
                    [value]
                )
                .expect("false mark"),
                1
            );
            catalogue.trust_as(trust.clone());
            if install {
                let result = catalogue
                    .install_with(
                        &held.repository,
                        environment(),
                        &plugin(),
                        &version(),
                        held.package_digest,
                        held.grant.clone(),
                        None,
                        &mut Change::new(&Owner::confirming()),
                    )
                    .await;
                assert!(
                    matches!(result, Err(CatalogueError::Untrusted { .. })),
                    "false mark allowed installation"
                );
            } else {
                excluded(&catalogue, &held);
                catalogue.trust_as(ordinary());
                excluded(&catalogue, &held);
            }
        }
    }
}

#[tokio::test]
async fn a_false_development_mark_cannot_bypass_admission() {
    false_development_mark(false).await;
}

#[tokio::test]
async fn a_false_development_mark_cannot_bypass_installation() {
    false_development_mark(true).await;
}

#[tokio::test]
async fn an_unreadable_old_origin_still_restricts_the_release() {
    let home = tempfile::tempdir().expect("store");
    let mut catalogue = offline(home.path());
    apply(&mut catalogue, &bundle(home.path()).await).await;
    let held = confirmed(&mut catalogue).await;
    let next = bundle(&home.path().join("next")).await;
    apply(&mut catalogue, &next).await;
    catalogue
        .set_enabled(environment(), &plugin(), true)
        .await
        .expect("enable old release");
    drop(catalogue);
    let db = old_connection(home.path());
    assert_eq!(
        db.execute(
            "UPDATE settings SET value=X'FF' WHERE name GLOB 'tester_left:*'",
            []
        )
        .expect("damage"),
        1
    );
    for trust in [ordinary(), next.trust().clone()] {
        let mut reopened = offline(home.path());
        reopened.trust_as(trust);
        let settled = reopened.settle_tester_standing(&Owner::acting());
        assert!(settled.is_ok(), "binary marker prevented settlement");
        excluded(&reopened, &held);
    }
    offline(home.path())
        .uninstall(environment(), &plugin())
        .expect("uninstall despite binary marker");
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM settings WHERE name GLOB 'tester_left:*'",
            [],
            |row| row.get::<_, u32>(0)
        )
        .expect("collection"),
        0
    );
}

#[tokio::test]
async fn missing_marks_rule_out_start_after_failed_settlement() {
    for old in [true, false] {
        let home = tempfile::tempdir().expect("store");
        if old {
            legacy(home.path());
        }
        let mut catalogue = offline(home.path());
        catalogue.trust_as(ordinary());
        let outcome = catalogue
            .seed(
                &seed_bundle(&adapter(home.path()).await),
                environment(),
                budgets(),
            )
            .await;
        assert!(outcome.failure.is_none(), "{}", outcome.report());
        assert_eq!(recorded_format(home.path()), if old { 2 } else { 4 });
        assert!(catalogue.holds_no_tester_standing().expect("control"));
        let db = old_connection(home.path());
        let key = EnrolmentKey::generate().expect("key");
        db.execute(
            "INSERT INTO settings VALUES (?1,'1')",
            [format!("removed:{key}")],
        )
        .expect("orphan");
        assert!(
            !catalogue.holds_no_tester_standing().expect("records"),
            "failed settlement could leave old grants"
        );
    }
}

// The second check runs after the caller selected the installation and before
// the cached package is read. Another writer replaces it at the same digest.
struct Replacement<'a> {
    home: &'a Path,
    next: EnrolmentKey,
    checks: AtomicUsize,
}

impl Authority for Replacement<'_> {
    fn check(&self) -> CatalogueResult<()> {
        if self.checks.fetch_add(1, Ordering::SeqCst) == 1 {
            let db = old_connection(self.home);
            assert_eq!(
                db.execute(
                    "UPDATE installations SET enrolment_key=?1 WHERE enabled=0",
                    [self.next.as_str()]
                )
                .expect("replace"),
                1
            );
        }
        Ok(())
    }

    fn commit(
        &self,
        _: &Effect,
        commit: &mut dyn FnMut() -> CatalogueResult<()>,
    ) -> CatalogueResult<()> {
        commit()
    }

    fn owner_confirmed(&self) -> bool {
        false
    }
}

#[tokio::test]
async fn an_enable_cannot_cross_enrolments_at_the_same_digest() {
    let home = tempfile::tempdir().expect("store");
    let mut catalogue = offline(home.path());
    apply(&mut catalogue, &bundle(home.path()).await).await;
    let held = catalogue
        .set_enabled(environment(), &plugin(), false)
        .await
        .expect("disable");
    let replacement = Replacement {
        home: home.path(),
        next: EnrolmentKey::generate().expect("key"),
        checks: AtomicUsize::new(0),
    };
    let result = catalogue
        .set_enabled_with(
            environment(),
            &plugin(),
            true,
            &mut Change::new(&replacement),
        )
        .await;
    let current = installed(&catalogue).expect("replaced");
    assert_eq!(held.package_digest, current.package_digest);
    assert_eq!(current.enrolment, replacement.next);
    assert!(!current.enabled, "an old enable crossed enrolments");
    assert!(matches!(
        result,
        Err(CatalogueError::InvalidArgument { .. })
    ));
}

fn requested_grant() -> InstallationGrant {
    InstallationGrant::with([
        PluginCapability::TranscriptTail,
        PluginCapability::TerminalInput,
    ])
}

async fn check_replacement_enable(lose_marker: bool) {
    let home = tempfile::tempdir().expect("directory");
    let mut catalogue = offline(home.path());
    apply(&mut catalogue, &bundle(home.path()).await).await;
    let old = confirmed(&mut catalogue).await;
    let next = bundle(&home.path().join("next")).await;
    apply(&mut catalogue, &next).await;
    assert_eq!(recorded_format(home.path()), 4);
    assert!(!installed(&catalogue).expect("retained").enabled);
    drop(catalogue);

    let db = old_connection(home.path());
    let marker = format!("tester_left:{}", old.enrolment);
    if lose_marker {
        assert_eq!(
            db.execute(
                "DELETE FROM settings WHERE name=?1 AND value='1'",
                [&marker]
            )
            .expect("lose the old marker"),
            1
        );
    }
    let original: String = db
        .query_row(
            "SELECT value FROM settings WHERE name='setup:key' AND EXISTS
             (SELECT 1 FROM settings WHERE name='setup:lineage' AND value='tester')",
            [],
            |row| row.get(0),
        )
        .expect("original tester lineage");
    assert_eq!(original, old.enrolment.as_str());

    let mut catalogue = offline(home.path());
    catalogue.trust_as(next.trust().clone());
    // A fresh catalogue needs the release bytes as well as its trust settings.
    let restart = catalogue.seed(&next, environment(), budgets()).await;
    assert!(restart.failure.is_none(), "{}", restart.report());
    assert!(!restart.committed, "restart changed the records");
    let retained = catalogue
        .set_enabled(environment(), &plugin(), true)
        .await
        .expect("enable the retained copy");
    assert!(retained.enabled && retained.enrolment == old.enrolment);
    excluded(&catalogue, &retained);
    let present: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM settings WHERE name=?1)",
            [&marker],
            |row| row.get(0),
        )
        .expect("old marker");
    assert_eq!(present, !lose_marker);

    let id = RepositoryId::new("official").expect("id");
    let digest = catalogue
        .index(&id)
        .expect("index")
        .find(&plugin(), &version())
        .expect("entry")
        .manifest_digest;
    catalogue
        .install_with(
            &id,
            environment(),
            &plugin(),
            &version(),
            digest,
            requested_grant(),
            None,
            &mut Change::new(&Owner::confirming()),
        )
        .await
        .expect("confirm installation from the replacement root");
    let replacement = installed(&catalogue).expect("replacement");
    assert_ne!(replacement.enrolment, old.enrolment);
    assert!(
        !replacement.enabled,
        "a replacement inherited the retained copy's enable"
    );
    assert!(
        catalogue
            .admissions(environment(), &[], &this_host())
            .expect("disabled")
            .packages
            .is_empty()
    );
    catalogue
        .set_enabled(environment(), &plugin(), true)
        .await
        .expect("enable replacement");
    assert_eq!(
        catalogue
            .admissions(environment(), &[], &this_host())
            .expect("enabled")
            .packages
            .len(),
        1
    );
}

#[tokio::test]
async fn a_replacement_needs_its_own_enable_when_the_old_marker_is_missing() {
    check_replacement_enable(true).await;
}

#[tokio::test]
async fn a_replacement_needs_its_own_enable_when_the_old_marker_survives() {
    check_replacement_enable(false).await;
}

async fn replace_without_old_records(confirm: bool) {
    let home = tempfile::tempdir().expect("store");
    legacy(home.path());
    allocate(home.path(), environment());
    let broker = Arc::new(support::HoldingBroker::default());
    let mut catalogue = Catalogue::open_environment(
        &home.path().join("catalogue"),
        Arc::clone(&broker) as Arc<dyn BrokerBridge>,
        local(),
        environment(),
        home.path(),
    )
    .expect("catalogue");
    catalogue.set_fetches_network(false);
    apply(&mut catalogue, &bundle(home.path()).await).await;
    let old = confirmed(&mut catalogue).await;
    broker.hold(vec![live_release(&old)]);
    apply(&mut catalogue, &bundle(&home.path().join("next")).await).await;
    assert_eq!(recorded_format(home.path()), 3);
    let next = seeded_record(&catalogue).0;
    assert_ne!(next, old.enrolment);
    let retained = catalogue
        .set_enabled(environment(), &plugin(), true)
        .await
        .expect("enable retained release");
    assert!(retained.enabled && retained.enrolment == old.enrolment);

    // When the old key loses all evidence, the new tester key still differs.
    let db = old_connection(home.path());
    assert_eq!(
        db.execute(
            "DELETE FROM settings WHERE name=?1",
            [format!("tester_left:{}", old.enrolment)]
        )
        .expect("remove old marker"),
        1
    );
    db.execute(
        "DELETE FROM settings WHERE name=?1",
        [format!("tester_origin:{}", old.enrolment)],
    )
    .expect("remove independent evidence");
    assert!(
        !catalogue
            .is_tester_enrolment(&old.enrolment)
            .expect("old key")
    );
    assert!(catalogue.is_tester_enrolment(&next).expect("new key"));
    let owner = if confirm {
        Owner::confirming()
    } else {
        Owner::acting()
    };
    let result = catalogue
        .install_with(
            &old.repository,
            environment(),
            &plugin(),
            &version(),
            old.package_digest,
            requested_grant(),
            None,
            &mut Change::new(&owner),
        )
        .await;
    if !confirm {
        assert!(
            matches!(
                result,
                Err(CatalogueError::OwnerConfirmationRequired { .. })
            ),
            "a different tester key used an old grant"
        );
        assert_eq!(
            installed(&catalogue).expect("unchanged").enrolment,
            old.enrolment
        );
        return;
    }
    let replacement = result.expect("confirmed replacement").installation;
    assert_eq!(replacement.enrolment, next);
    assert!(
        !replacement.enabled,
        "a different tester key inherited enablement"
    );
    catalogue
        .set_enabled(environment(), &plugin(), true)
        .await
        .expect("enable the replacement");
    let states = release_states(&catalogue, &[live_release(&old)]);
    assert!(
        state_of(&states, &ReleaseOrigin::of(&old))
            .grant_cap
            .is_empty(),
        "a departed key kept its cap"
    );
    assert!(!state_of(&states, &ReleaseOrigin::of(&replacement)).ends_at_next_boundary);
}

#[tokio::test]
async fn a_new_tester_key_requires_confirmation_without_old_records() {
    replace_without_old_records(false).await;
}

#[tokio::test]
async fn a_new_tester_key_requires_an_enable_without_old_records() {
    replace_without_old_records(true).await;
}

#[tokio::test]
async fn losing_the_rotation_marker_keeps_an_old_tester_key_excluded() {
    for format in [3, 4] {
        let home = tempfile::tempdir().expect("store");
        if format == 3 {
            legacy(home.path());
        }
        let mut catalogue = offline(home.path());
        apply(&mut catalogue, &bundle(home.path()).await).await;
        let old = confirmed(&mut catalogue).await;
        let next = bundle(&home.path().join("next")).await;
        apply(&mut catalogue, &next).await;
        let retained = catalogue
            .set_enabled(environment(), &plugin(), true)
            .await
            .expect("enable old copy");
        assert_eq!(old.enrolment, retained.enrolment);
        let db = old_connection(home.path());
        assert_eq!(
            db.execute(
                "DELETE FROM settings WHERE name=?1",
                [format!("tester_left:{}", old.enrolment)]
            )
            .expect("lose rotation marker"),
            1
        );
        db.execute("DELETE FROM settings WHERE name='setup:key'", [])
            .expect("lose original key");
        for trust in [ordinary(), next.trust().clone()] {
            catalogue.trust_as(trust);
            excluded(&catalogue, &retained);
        }
        assert_eq!(
            db.execute(
                "UPDATE settings SET value=X'ff' WHERE name=?1",
                [format!("tester_origin:{}", old.enrolment)]
            )
            .expect("damage origin"),
            1
        );
        excluded(&catalogue, &retained);
        catalogue
            .uninstall(environment(), &plugin())
            .expect("remove old copy");
        assert_eq!(
            db.query_row(
                "SELECT COUNT(*) FROM settings WHERE name GLOB 'tester_origin:*'",
                [],
                |row| row.get::<_, u32>(0)
            )
            .expect("records"),
            0
        );
    }
}

#[tokio::test]
async fn a_departure_on_an_enrolled_key_blocks_admission_and_replacement() {
    let home = tempfile::tempdir().expect("store");
    let mut catalogue = offline(home.path());
    apply(&mut catalogue, &bundle(home.path()).await).await;
    let old = confirmed(&mut catalogue).await;
    let db = old_connection(home.path());
    db.execute(
        "INSERT INTO settings VALUES (?1, X'ff')",
        [format!("tester_origin:{}", old.enrolment)],
    )
    .expect("contradiction");
    excluded(&catalogue, &old);
    assert!(
        !catalogue
            .is_updated_by_the_seed(&old.repository)
            .expect("standing")
    );
    let next = bundle(&home.path().join("next")).await;
    catalogue.trust_as(next.trust().clone());
    let outcome = catalogue.seed(&next, environment(), budgets()).await;
    assert!(
        !outcome.committed && !outcome.enrolled,
        "negative evidence permitted rotation"
    );
    assert_eq!(seeded_record(&catalogue).0, old.enrolment);
    assert!(installed(&catalogue).expect("unchanged").enabled);
}

#[tokio::test]
async fn a_failed_origin_write_rolls_back_the_repository_deletion() {
    for rotation in [false, true] {
        let home = tempfile::tempdir().expect("store");
        legacy(home.path());
        let mut catalogue = offline(home.path());
        apply(&mut catalogue, &bundle(home.path()).await).await;
        let old = confirmed(&mut catalogue).await;
        let db = old_connection(home.path());
        db.execute_batch(
            "CREATE TRIGGER reject_evidence BEFORE INSERT ON settings
            WHEN NEW.name GLOB 'tester_origin:*' BEGIN SELECT RAISE(ABORT,'blocked origin'); END;",
        )
        .expect("block origin");
        if rotation {
            let next = bundle(&home.path().join("next")).await;
            catalogue.trust_as(next.trust().clone());
            let outcome = catalogue.seed(&next, environment(), budgets()).await;
            assert!(
                outcome.failure.is_some(),
                "rotation committed without origin"
            );
        } else {
            assert!(
                catalogue.remove_repository(&old.repository).is_err(),
                "removal committed without origin"
            );
        }
        assert_eq!(catalogue.repositories().expect("records").len(), 1);
        assert_eq!(seeded_record(&catalogue).0, old.enrolment);
        assert!(!has_record(&catalogue, "removed:") && !has_record(&catalogue, "tester_left:"));
    }
}

#[tokio::test]
async fn a_single_departure_record_cannot_resume_an_interrupted_rotation() {
    for missing in ["tester_left", "tester_origin"] {
        let home = tempfile::tempdir().expect("store");
        legacy(home.path());
        let mut catalogue = offline(home.path());
        apply(&mut catalogue, &bundle(home.path()).await).await;
        let old = confirmed(&mut catalogue).await;
        let next = bundle(&home.path().join("next")).await;
        catalogue.trust_as(next.trust().clone());
        catalogue.stop_seed_at(Some(SeedPoint::AfterTesterRootRemoved));
        let stopped = catalogue.seed(&next, environment(), budgets()).await;
        assert!(stopped.failure.is_some() && catalogue.repositories().expect("records").is_empty());
        drop(catalogue);
        let db = old_connection(home.path());
        let name = format!("{missing}:{}", old.enrolment);
        assert_eq!(
            db.execute("DELETE FROM settings WHERE name=?1", [&name])
                .expect("lose record"),
            1
        );
        let mut catalogue = offline(home.path());
        catalogue.trust_as(next.trust().clone());
        let refused = catalogue.seed(&next, environment(), budgets()).await;
        assert!(
            !refused.enrolled && catalogue.repositories().expect("records").is_empty(),
            "one marker resumed a rotation"
        );
        db.execute("INSERT INTO settings VALUES (?1,'1')", [&name])
            .expect("restore");
        apply(&mut catalogue, &next).await;
        assert_ne!(seeded_record(&catalogue).0, old.enrolment);
    }
}
