//! The removal notice proves an owner decision even when the original pin is no longer available.

use super::*;
use kr_plugin_catalogue::{
    EnrolmentKey,
    NotAdmittedReason::{TesterCatalogueNotTrusted, TesterRepositoryRemoved},
};
use rusqlite::Connection;

async fn seed(catalogue: &mut Catalogue, path: &std::path::Path) {
    let generation = Generation::build(path, agent_spec(1)).await;
    let bundle = seed_bundle_trusting(&generation, support::tester_trust_of(&generation));
    catalogue.trust_as(bundle.trust().clone());
    let outcome = catalogue.seed(&bundle, environment(), budgets()).await;
    assert!(outcome.failure.is_none(), "{}", outcome.report());
}

fn check(catalogue: &Catalogue, removed: bool, case: &str) {
    let revision = catalogue.admission_revision().expect("revision");
    let live = live_release(&installed(catalogue).expect("installation"));
    let answer = catalogue
        .admissions(environment(), &[live], &this_host())
        .expect("admissions");
    assert_eq!(answer.revision, revision);
    assert!(answer.packages.is_empty() && answer.withheld.is_empty());
    assert_eq!(answer.releases.len(), 1);
    let state = &answer.releases[0];
    assert!(
        state.ends_at_next_boundary && state.grant_cap.is_empty() && state.revocation.is_none()
    );
    assert_eq!(answer.not_admitted.len(), 1);
    let left = &answer.not_admitted[0];
    assert_eq!(
        left.reason,
        if removed {
            TesterRepositoryRemoved
        } else {
            TesterCatalogueNotTrusted
        },
        "wrong removal notice: {case}"
    );
    assert!(
        !left
            .detail()
            .contains(kr_plugin_catalogue::tester::INSTALL_AGAIN)
    );
}

async fn removed(home: &std::path::Path) -> (Catalogue, Connection) {
    let mut cat = offline(home);
    seed(&mut cat, &home.join("first")).await;
    let installation = installed(&cat).expect("installation");
    cat.remove_repository(&installation.repository)
        .expect("remove");
    check(&cat, true, "original");
    (cat, old_connection(home))
}

#[tokio::test]
async fn a_second_removal_cannot_explain_the_first() {
    let home = tempfile::tempdir().expect("directory");
    let (cat, db) = removed(home.path()).await;
    let key = EnrolmentKey::generate().expect("another key");
    db.execute(
        "INSERT INTO settings VALUES (?1,'1')",
        [format!("removed:{key}")],
    )
    .expect("other removal");
    check(&cat, false, "second removal");
}

#[tokio::test]
async fn history_free_removal_requires_absent_setup_state() {
    let home = tempfile::tempdir().expect("directory");
    legacy(home.path());
    let (cat, db) = removed(home.path()).await;
    assert_eq!(recorded_format(home.path()), 3);
    db.execute("INSERT INTO settings VALUES ('setup:origin','retired')", [])
        .expect("orphaned retirement");
    check(&cat, false, "orphaned retirement");
    db.execute_batch(
        "DELETE FROM settings WHERE name='setup:origin'; CREATE TABLE setup_history (other TEXT)",
    )
    .expect("orphaned table");
    check(&cat, false, "orphaned table");
}

#[tokio::test]
async fn the_retired_key_must_agree_with_every_history_row() {
    let home = tempfile::tempdir().expect("directory");
    let (cat, db) = removed(home.path()).await;
    let other = EnrolmentKey::generate().expect("another key");
    let key = official_key(&cat);
    db.execute(
        "UPDATE settings SET value=?1 WHERE name='setup:key'",
        [other.as_str()],
    )
    .expect("move valid key");
    check(&cat, false, "different original key");
    db.execute(
        "UPDATE settings SET value=?1 WHERE name='setup:key'",
        [key.as_str()],
    )
    .expect("restore");
    check(&cat, true, "restored");
    db.execute_batch("DELETE FROM settings WHERE name IN ('setup:key','setup:lineage')")
        .expect("lose lineage");
    check(&cat, false, "missing lineage");
}

fn official_key(cat: &Catalogue) -> EnrolmentKey {
    installed(cat).expect("installation").enrolment
}

#[tokio::test]
async fn retired_history_rejects_invalid_rows_and_orphaned_decisions() {
    let home = tempfile::tempdir().expect("directory");
    let (cat, db) = removed(home.path()).await;
    db.execute_batch(
        "CREATE TEMP TABLE saved AS SELECT * FROM setup_history;
        CREATE TEMP TABLE original AS SELECT * FROM settings",
    )
    .expect("records");
    for (case, sql) in [
        (
            "wrong environment",
            "UPDATE setup_history SET environment_id='00000000-0000-4000-8000-000000000001'",
        ),
        (
            "invalid plugin",
            "UPDATE setup_history SET plugin_id='invalid'",
        ),
        (
            "invalid digest",
            "UPDATE setup_history SET package_digest='invalid'",
        ),
        ("invalid state", "UPDATE setup_history SET seeded=2"),
        ("inconsistent state", "UPDATE setup_history SET seeded=0"),
        (
            "another key",
            "UPDATE setup_history SET enrolment_key='0123456789abcdef0123456789abcdef'",
        ),
        (
            "extra row",
            "INSERT INTO setup_history SELECT environment_id,'kalareach/another',enrolment_key,package_digest,seeded FROM setup_history",
        ),
        (
            "missing decision",
            "DELETE FROM settings WHERE name GLOB 'setup:decision:*'",
        ),
        (
            "bad decision",
            "UPDATE settings SET value=X'ff' WHERE name GLOB 'setup:decision:*'",
        ),
        ("orphaned decision", "DELETE FROM setup_history"),
        ("missing key", "DELETE FROM settings WHERE name='setup:key'"),
        (
            "missing lineage",
            "DELETE FROM settings WHERE name='setup:lineage'",
        ),
        (
            "missing origin",
            "DELETE FROM settings WHERE name='setup:origin'",
        ),
    ] {
        db.execute_batch(sql).expect("damage");
        check(&cat, false, case);
        db.execute_batch(
            "DELETE FROM setup_history; INSERT INTO setup_history SELECT * FROM saved;
            DELETE FROM settings; INSERT INTO settings SELECT * FROM original",
        )
        .expect("restore");
        check(&cat, true, "restored");
    }
    db.execute_batch(
        "DELETE FROM setup_history; DELETE FROM settings WHERE name GLOB 'setup:decision:*'",
    )
    .expect("empty history");
    check(&cat, true, "direct key with empty history");
    db.execute(
        "UPDATE settings SET value='0123456789abcdef0123456789abcdef' WHERE name='setup:key'",
        [],
    )
    .expect("uncorroborated key");
    check(&cat, false, "empty replacement history");
}

#[tokio::test]
async fn the_history_table_must_have_its_recorded_definition() {
    let home = tempfile::tempdir().expect("directory");
    let (cat, db) = removed(home.path()).await;
    db.execute_batch(
        "ALTER TABLE setup_history RENAME TO saved;
        CREATE TABLE setup_history AS SELECT * FROM saved",
    )
    .expect("substitute table");
    check(&cat, false, "substitute table");
    db.execute_batch("DROP TABLE setup_history")
        .expect("lost table");
    check(&cat, false, "missing table");
}

#[tokio::test]
async fn a_replacement_needs_the_original_marker_until_the_last_reference_is_collected() {
    let home = tempfile::tempdir().expect("directory");
    allocate(home.path(), environment());
    let broker = Arc::new(support::HoldingBroker::default());
    let mut cat = Catalogue::open_environment(
        &home.path().join("catalogue"),
        Arc::clone(&broker) as Arc<dyn BrokerBridge>,
        local(),
        environment(),
        home.path(),
    )
    .expect("catalogue");
    cat.set_fetches_network(false);
    seed(&mut cat, &home.path().join("first")).await;
    let first = installed(&cat).expect("original");
    let original = &first.enrolment;
    broker.hold(vec![live_release(&first)]);
    seed(&mut cat, &home.path().join("next")).await;
    let next = seeded_record(&cat).0;
    assert_ne!(&next, original);
    cat.install_with(
        &first.repository,
        environment(),
        &plugin(),
        &version(),
        first.package_digest,
        InstallationGrant::with([
            PluginCapability::TranscriptTail,
            PluginCapability::TerminalInput,
        ]),
        None,
        &mut Change::new(&Owner::confirming()),
    )
    .await
    .expect("confirmed replacement");
    cat.set_enabled(environment(), &plugin(), true)
        .await
        .expect("enabled");
    assert_eq!(official_key(&cat), next);
    cat.remove_repository(&first.repository)
        .expect("remove replacement");
    let db = old_connection(home.path());
    let marker = format!("tester_left:{original}");
    check(&cat, true, "held old release");
    let origin = format!("tester_origin:{original}");
    assert_eq!(
        db.execute("UPDATE settings SET value=X'ff' WHERE name=?1", [&origin])
            .expect("damage"),
        1,
        "missing retained origin"
    );
    check(&cat, false, "corrupt original origin");
    db.execute("UPDATE settings SET value='1' WHERE name=?1", [&origin])
        .expect("restore");
    check(&cat, true, "restored original origin");
    assert_eq!(
        db.execute("DELETE FROM settings WHERE name=?1", [&marker])
            .expect("lose marker"),
        1
    );
    check(&cat, false, "missing old marker");
    db.execute("INSERT INTO settings VALUES (?1,'1')", [&marker])
        .expect("restore marker");
    check(&cat, true, "restored old marker");
    db.execute_batch(
        "CREATE TEMP TABLE saved AS SELECT * FROM setup_history; DELETE FROM setup_history",
    )
    .expect("empty history");
    check(&cat, true, "old marker and retained release");
    db.execute_batch("INSERT INTO setup_history SELECT * FROM saved")
        .expect("restore history");
    broker.hold(Vec::new());
    cat.set_enabled(environment(), &plugin(), true)
        .await
        .expect("collect");
    assert!(!has_record(&cat, "tester_left:"));
    assert!(!has_record(&cat, &origin), "retired release no longer held");
    assert!(
        has_record(&cat, &format!("tester_origin:{next}")),
        "current installation lost its origin"
    );
    check(&cat, true, "collected marker and original history");
    let decision = format!("setup:decision:{}:{}", environment(), plugin());
    let stale = format!("1:{}", first.package_digest);
    assert_eq!(
        db.execute(
            "UPDATE settings SET value=?1 WHERE name=?2 AND value='changed'",
            [&stale, &decision]
        )
        .expect("restore stale decision"),
        1
    );
    check(&cat, false, "stale decision for the old repository");
    db.execute(
        "UPDATE settings SET value='changed' WHERE name=?1",
        [&decision],
    )
    .expect("restore replacement");
    check(&cat, true, "replacement restored");
    db.execute("INSERT INTO enrolments VALUES (?1, 'other', 'damaged', '', '', X'00', '{}','[]',NULL,NULL,0)",[original.as_str()]).expect("old enrolment");
    check(&cat, false, "old enrolment still exists");
    db.execute("DELETE FROM enrolments", []).expect("restore");
    db.execute("DELETE FROM setup_history", [])
        .expect("lose history");
    check(&cat, false, "no evidence of the old key");
}

#[tokio::test]
async fn a_never_installed_decision_cannot_explain_a_retained_installation() {
    let home = tempfile::tempdir().expect("directory");
    let (cat, db) = removed(home.path()).await;
    db.execute_batch(
        "UPDATE setup_history SET seeded=0;
         UPDATE settings SET value='0:' || (SELECT package_digest FROM setup_history)
         WHERE name GLOB 'setup:decision:*'",
    )
    .expect("stale decision");
    check(&cat, false, "never installed but still present");
    db.execute_batch(
        "UPDATE setup_history SET seeded=1;
         UPDATE settings SET value='1:' || (SELECT package_digest FROM setup_history)
         WHERE name GLOB 'setup:decision:*'",
    )
    .expect("restore");
    check(&cat, true, "untouched installation restored");
}

#[tokio::test]
async fn a_different_digest_cannot_prove_an_untouched_installation() {
    let home = tempfile::tempdir().expect("directory");
    let (cat, db) = removed(home.path()).await;
    db.execute(
        "UPDATE setup_history SET package_digest=?1",
        [PayloadDigest::of(b"other").to_string()],
    )
    .expect("change digest");
    db.execute_batch(
        "UPDATE settings SET value='1:' || (SELECT package_digest FROM setup_history)
         WHERE name GLOB 'setup:decision:*'",
    )
    .expect("matching stale decision");
    check(&cat, false, "different retained digest");
    db.execute_batch("UPDATE settings SET value='changed' WHERE name GLOB 'setup:decision:*'")
        .expect("record change");
    check(&cat, true, "changed installation");
}

#[tokio::test]
async fn a_binary_seed_decision_does_not_block_a_new_generation() {
    let home = tempfile::tempdir().expect("directory");
    let mut cat = offline(home.path());
    let generation = Generation::build(home.path(), agent_spec(1)).await;
    let trust = support::tester_trust_of(&generation);
    let first = seed_bundle_trusting(&generation, trust.clone());
    cat.trust_as(trust.clone());
    let outcome = cat.seed(&first, environment(), budgets()).await;
    assert_eq!(outcome.installed, [plugin()], "{}", outcome.report());
    let original = installed(&cat).expect("installation");
    assert_eq!(history(&cat, original.package_digest), Some(UntouchedSeed));
    drop(cat);

    let db = old_connection(home.path());
    let name = format!("seed_installed:{}", plugin());
    assert_eq!(
        db.execute("UPDATE settings SET value=X'FF' WHERE name=?1", [&name])
            .expect("damage"),
        1
    );
    generation.rewrite_with(agent_spec(2)).await;
    let next = seed_bundle_trusting(&generation, trust.clone());
    assert_eq!(
        support::root_keys(first.highest_root()),
        support::root_keys(next.highest_root())
    );
    for first_start in [true, false] {
        let mut cat = offline(home.path());
        cat.trust_as(trust.clone());
        let result = cat.seed(&next, environment(), budgets()).await;
        assert!(
            result.failure.is_none(),
            "binary decision blocked the next generation: {}",
            result.report()
        );
        assert_eq!(result.activated, first_start.then_some(next.generation()));
        assert_eq!(
            cat.active(&original.repository)
                .expect("records")
                .expect("active")
                .index_digest,
            next.index_digest()
        );
        assert!(result.installed.is_empty());
        assert_eq!(installed(&cat).as_ref(), Some(&original));
        assert_eq!(
            db.query_row(
                "SELECT hex(value) FROM settings WHERE name=?1",
                [&name],
                |row| row.get::<_, String>(0)
            )
            .expect("opaque decision"),
            "FF"
        );
        assert_eq!(
            cat.setup_history(
                environment(),
                &plugin(),
                &original.enrolment,
                original.package_digest
            )
            .expect("history"),
            None
        );
    }
}
