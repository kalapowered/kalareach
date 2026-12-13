//! Check the specification and admissions the worker receives before its shell starts.

use std::sync::Mutex;

use kr_controller::catalogue::{TestingPoint, admissions::Snapshot};
use kr_protocol::admission::{LiveRelease, PluginAdmissions};

use super::*;

async fn snapshot(daemon: &Daemon, live: &[LiveRelease]) -> Snapshot {
    daemon
        .controller
        .catalogue()
        .snapshot_within(live, tokio::time::Instant::now() + PATIENCE)
        .await
        .expect("the catalogue answers")
}

async fn lose_index(daemon: &Daemon, plugin: &PluginId) {
    let catalogue = daemon.controller.catalogue().catalogue().lock().await;
    let installation = catalogue
        .installation(daemon.environment_id, plugin)
        .expect("the record is readable")
        .expect("installed");
    let store = catalogue.store_of(&installation);
    let documents = store.index_documents().expect("index documents");
    assert_eq!(documents.len(), 1);
    for digest in documents.into_keys() {
        std::fs::remove_file(store.index_path(digest)).expect("the index was present");
    }
}

/// Only the first visit stops. A competing snapshot can reach the same point.
async fn launch_while(
    daemon: &Daemon,
    at: TestingPoint,
    change: impl Future<Output = ()>,
) -> (WorkerLaunchSpec, PluginAdmissions) {
    let (entered, waiting) = tokio::sync::oneshot::channel();
    let (release, held) = std::sync::mpsc::channel();
    let pause = Mutex::new(Some((entered, held)));
    daemon
        .controller
        .catalogue()
        .at_testing_point(move |point| {
            if point == at {
                let stop = pause.lock().expect("the pause").take();
                if let Some((entered, held)) = stop {
                    let _ = entered.send(());
                    let _ = held.recv_timeout(PATIENCE);
                }
            }
        });
    let request = create(daemon.environment_id, LaunchProfile::default());
    let ((spec, mut parts), ()) = tokio::join!(handoff(daemon, request), async {
        tokio::time::timeout(PATIENCE, waiting)
            .await
            .expect("the launch reaches the pause in time")
            .expect("the launch reaches the pause");
        change.await;
        release.send(()).expect("the launch is still waiting");
    });
    assert_eq!(parts.len(), 1);
    (spec, parts.pop().expect("one part"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_current_launch_keeps_the_connector_and_its_integration() {
    let daemon = daemon(Some(&["kalareach/gemini-cli"])).await;
    let (spec, part) = launch_while(&daemon, TestingPoint::LaunchReserved, async {
        assert!(!snapshot(&daemon, &[]).await.is_partial());
    })
    .await;
    assert_eq!(part.frame, spec.plugins.frame);
    assert_eq!(part.packages.len(), 1, "the readable connector was lost");
    assert_eq!(part.packages[0].plugin_id, gemini());
    assert_eq!(
        spec.create.launch_profile.command_integrations,
        [gemini_entry(true)],
        "the readable connector lost its integration"
    );
    assert_eq!(part.frame.round.get(), 1);
    let notes = daemon.controller.catalogue_warnings().await;
    assert!(
        !notes
            .iter()
            .any(|note| note.contains("changed before launch"))
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_superseded_launch_sends_neither_the_connector_nor_its_integration() {
    let daemon = daemon(Some(&["kalareach/gemini-cli"])).await;
    let whole = snapshot(&daemon, &[]).await;
    let package = &whole.packages[0];
    assert_eq!(package.plugin_id, gemini());
    // A different live set forces a read even though the whole snapshot is cached.
    let live = LiveRelease {
        plugin_id: package.plugin_id.clone(),
        publisher_id: package.publisher_id.clone(),
        version: package.version.clone(),
        package_digest: package.package_digest,
        origin: package.origin.clone(),
    };
    let (spec, part) = launch_while(&daemon, TestingPoint::LaunchReserved, async {
        lose_index(&daemon, &gemini()).await;
        let partial = snapshot(&daemon, &[live]).await;
        assert!(partial.is_partial() && partial.packages.is_empty());
        assert_eq!(partial.revision, whole.revision);
        assert!(partial.epoch > whole.epoch);
    })
    .await;
    assert!(
        part.packages.is_empty() && part.releases.is_empty(),
        "obsolete admissions reached the worker"
    );
    assert!(
        spec.create.launch_profile.command_integrations.is_empty(),
        "obsolete command integration reached the worker"
    );
    assert_eq!(
        part.frame, spec.plugins.frame,
        "the launch header names the transmitted frame"
    );
    assert_eq!(part.frame.revision.get(), whole.revision);
    assert_eq!(part.frame.round.get(), 2, "expected a replacement frame");
    let notes = daemon.controller.catalogue_warnings().await;
    let expected = format!(
        "session {}: the admissions changed before launch. The session starts without command integrations",
        spec.session_id
    );
    assert!(
        notes.contains(&expected),
        "missing launch warning: {notes:?}"
    );
}

/// A second publisher lets one index fail while the connector's own index stays readable.
async fn install_other(daemon: &Daemon) -> PluginId {
    use kr_plugin_sdk::package::{MANIFEST_FILE, PRESENTATION_FILE};

    let home = tempfile::tempdir().expect("a generation directory");
    let package = home.path().join("package");
    std::fs::create_dir(&package).expect("a package directory");
    let presentation = kr_plugin_sdk::example::example_presentation_json();
    let mut manifest = kr_plugin_sdk::example::example_manifest_for(presentation.as_bytes());
    manifest.publisher_id =
        kr_plugin_sdk::ids::PublisherId::new("example-vendor").expect("publisher");
    let plugin = PluginId::new("example-vendor/example-declarative").expect("plugin");
    std::fs::write(package.join(PRESENTATION_FILE), presentation).expect("presentation");
    std::fs::write(
        package.join(MANIFEST_FILE),
        serde_json::to_vec(&manifest).expect("manifest"),
    )
    .expect("written");
    let generation = generations::Generation::build(
        &home.path().join("other"),
        generations::GenerationSpec {
            package: Some(package),
            ..Default::default()
        },
    )
    .await;
    let id = RepositoryId::new("other").expect("repository");
    let mut catalogue = daemon.controller.catalogue().catalogue().lock().await;
    catalogue
        .enrol(
            Enrolment::new(
                id.clone(),
                RepositoryKind::Local,
                generations::directory_url(&generation.metadata_dir()),
                generations::directory_url(&generation.targets_dir()),
                generation.root_bytes(),
                kr_plugin_sdk::limits::RepositoryBudgets::defaults(),
                CapabilityCeiling::default_ceiling(),
            )
            .expect("enrolment"),
            true,
        )
        .expect("enrolled");
    catalogue.sync(&id).await.expect("synced");
    let digest = catalogue
        .index(&id)
        .expect("index")
        .find(&plugin, &manifest.version)
        .expect("package")
        .manifest_digest;
    catalogue
        .install(
            &id,
            daemon.environment_id,
            &plugin,
            &manifest.version,
            digest,
            InstallationGrant::none(),
        )
        .await
        .expect("installed");
    catalogue
        .set_enabled(daemon.environment_id, &plugin, true)
        .await
        .expect("enabled");
    plugin
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn equivalent_partial_reads_keep_the_readable_integration() {
    let daemon = daemon(Some(&["kalareach/gemini-cli"])).await;
    let other = install_other(&daemon).await;
    lose_index(&daemon, &other).await;
    let (spec, part) = launch_while(&daemon, TestingPoint::Recorded, async {
        let partial = snapshot(&daemon, &[]).await;
        assert!(partial.is_partial());
        assert_eq!(partial.packages[0].plugin_id, gemini());
    })
    .await;
    assert_eq!(part.frame, spec.plugins.frame);
    assert_eq!(part.packages.len(), 1);
    assert_eq!(part.packages[0].plugin_id, gemini());
    assert_eq!(
        spec.create.launch_profile.command_integrations,
        [gemini_entry(true)]
    );
}

async fn disable(daemon: &Daemon, before: u64) {
    let mut catalogue = daemon.controller.catalogue().catalogue().lock().await;
    catalogue
        .set_enabled(daemon.environment_id, &gemini(), false)
        .await
        .expect("disabled");
    assert_eq!(
        catalogue.admission_revision().expect("revision"),
        before + 1
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn disable_without_a_new_snapshot_invalidates_the_launch() {
    let daemon = daemon(Some(&["kalareach/gemini-cli"])).await;
    let before = snapshot(&daemon, &[]).await;
    assert_eq!(before.packages[0].plugin_id, gemini());
    let (spec, part) = launch_while(
        &daemon,
        TestingPoint::LaunchReserved,
        disable(&daemon, before.revision),
    )
    .await;
    assert!(
        part.packages.is_empty() && part.releases.is_empty(),
        "unpublished disable left a candidate"
    );
    assert!(
        spec.create.launch_profile.command_integrations.is_empty(),
        "unpublished disable left an integration"
    );
    assert_eq!(part.frame, spec.plugins.frame);
    assert_eq!(
        part.frame.revision.get(),
        before.revision + 1,
        "the replacement omitted the new revision"
    );
    assert_eq!(part.frame.round.get(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn disable_with_a_new_whole_snapshot_invalidates_the_launch() {
    let daemon = daemon(Some(&["kalareach/gemini-cli"])).await;
    let before = snapshot(&daemon, &[]).await;
    assert_eq!(before.packages[0].plugin_id, gemini());
    let (spec, part) = launch_while(&daemon, TestingPoint::LaunchReserved, async {
        disable(&daemon, before.revision).await;
        let after = snapshot(&daemon, &[]).await;
        assert!(!after.is_partial() && after.packages.is_empty());
        assert_eq!(after.revision, before.revision + 1);
    })
    .await;
    assert!(
        spec.create.launch_profile.command_integrations.is_empty(),
        "published disable left an integration"
    );
    assert!(
        part.packages.is_empty() && part.releases.is_empty(),
        "published disable left a candidate"
    );
    assert_eq!(part.frame, spec.plugins.frame);
    assert_eq!(
        part.frame.revision.get(),
        before.revision + 1,
        "the replacement omitted the new revision"
    );
    assert_eq!(part.frame.round.get(), 2);
}

async fn enable_privacy(daemon: &Daemon) -> kr_protocol::privacy::PrivacyReport {
    LocalClient::connect(&daemon.client_endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects")
        .mutate(
            Method::PrivacySet,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(daemon.environment_id),
            &kr_protocol::privacy::PrivacySetParams { enabled: true },
        )
        .await
        .expect("reaches daemon")
        .expect("privacy enabled")
        .to_typed()
        .expect("report")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_privacy_change_during_launch_keeps_current_integrations_and_owes_cleanup() {
    let daemon = daemon(Some(&["kalareach/gemini-cli"])).await;
    let mut report = None;
    let (spec, part) = launch_while(&daemon, TestingPoint::LaunchReserved, async {
        report = Some(enable_privacy(&daemon).await);
    })
    .await;
    let on = report.expect("the change completed");
    assert!(spec.privacy.enabled, "launch missed the privacy change");
    assert_eq!(spec.privacy.generation, on.generation);
    assert!(
        on.sessions
            .iter()
            .any(|owed| owed.session_id == spec.session_id)
    );
    assert_eq!(part.frame, spec.plugins.frame);
    assert_eq!(part.packages[0].plugin_id, gemini());
    assert_eq!(
        spec.create.launch_profile.command_integrations,
        [gemini_entry(true)]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_busy_catalogue_allows_a_private_launch_without_integrations() {
    let daemon = daemon(Some(&["kalareach/gemini-cli"])).await;
    let mut held = None;
    let mut began = None;
    let (spec, part) = launch_while(&daemon, TestingPoint::LaunchReserved, async {
        let on = enable_privacy(&daemon).await;
        assert!(on.enabled && on.generation.get() == 1);
        held = Some(daemon.controller.catalogue().catalogue().lock().await);
        began = Some(std::time::Instant::now());
        // When integration reads use up the budget, a held catalogue cannot supply a revision.
        let refusal = daemon
            .controller
            .catalogue()
            .admission_revision_within(tokio::time::Instant::now())
            .await
            .expect_err("the catalogue is still held");
        assert_eq!(
            refusal.code,
            kr_protocol::error::ErrorCode::ResourceUnavailable
        );
    })
    .await;
    drop(held);
    assert!(
        began.expect("lock acquired").elapsed() < Duration::from_secs(3),
        "the launch waited for another exchange"
    );
    assert!(
        part.packages.is_empty() && part.releases.is_empty(),
        "busy catalogue supplied unverified admissions"
    );
    assert!(
        spec.create.launch_profile.command_integrations.is_empty(),
        "busy catalogue supplied an integration"
    );
    assert_eq!(part.frame, spec.plugins.frame);
    assert!(
        spec.privacy.enabled,
        "unverified launch missed the privacy change"
    );
    assert_eq!(spec.privacy.generation.get(), 1);
    let notes = daemon.controller.catalogue_warnings().await;
    assert!(
        notes
            .iter()
            .any(|note| note.contains(&spec.session_id.to_string())
                && note.contains("could not confirm")),
        "missing verification warning: {notes:?}"
    );
}
