//! The daemon binary seeds its catalogue from the generation compiled into it.
//!
//! A fresh installation has the bundled adapters' packages installed
//! with no repository enrolled and nothing fetched. A build with debug assertions trusts the
//! development lineage's root, which anybody can sign with, so its daemon seeds only when it is
//! started with `--seed` and a test that starts it and expects an empty catalogue is not changed
//! by it. A shipped build seeds always and refuses the bundle until a production root exists; the
//! release-profile case of `kr-plugin-catalogue`'s `seed` suite covers that refusal.
//!
//! The real daemon binary runs here, so the call the binary makes after `Controller::start` and
//! before it binds a client endpoint is what the cases exercise.

#![cfg(all(unix, debug_assertions))]

mod net_support;

use kr_protocol::catalogue::{PluginListParams, PluginListResult};
use kr_protocol::hostinfo::{DoctorStatus, HostDoctorResult};
use kr_protocol::method::Method;

/// The daemon binary this test launches, and the process it becomes.
struct Daemon(Option<std::process::Child>);

impl Daemon {
    /// Starts the daemon binary, copied to the internal disk, on `host`'s own directories. It is
    /// started with `--seed` when `seed` says so, and with nothing else that selects a catalogue.
    fn start(program: &std::path::Path, host: &kr_ipc::testing::TempHost, seed: bool) -> Self {
        let home = host.root().join("home");
        std::fs::create_dir_all(&home).expect("a home directory");
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(host.root().join("daemon.log"))
            .expect("opens the daemon's log");
        let mut command = std::process::Command::new(program);
        command
            .current_dir(host.root())
            .env("HOME", &home)
            .arg("--runtime-dir")
            .arg(host.root().join("r"))
            .arg("--state-dir")
            .arg(host.root().join("s"))
            .arg("--worker")
            .arg(host.root().join("no-such-worker"))
            .arg("--secret-store")
            .arg("file")
            .stdin(std::process::Stdio::null())
            .stdout(log.try_clone().expect("duplicates the log"))
            .stderr(log);
        if seed {
            command.arg("--seed");
        }
        Self(Some(command.spawn().expect("the daemon starts")))
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// A client of the daemon on `host`, once it answers at all: the client endpoint is bound after
/// the seed, so an answer is an answer after it.
async fn connected(host: &kr_ipc::testing::TempHost) -> kr_ipc::client::LocalClient {
    let endpoint = host
        .environment()
        .controller_endpoint()
        .expect("an endpoint");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
    loop {
        if let Ok(client) = kr_ipc::client::LocalClient::connect(
            &endpoint,
            kr_protocol::local::LocalClientKind::Cli,
            net_support::build(),
        )
        .await
        {
            return client;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the daemon did not answer within two minutes; its log says: {}",
            std::fs::read_to_string(host.root().join("daemon.log"))
                .unwrap_or_else(|error| format!("<unreadable: {error}>"))
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
}

/// What the daemon on `host` answers for its diagnostics and its installed plugins.
async fn answers(host: &kr_ipc::testing::TempHost) -> (HostDoctorResult, PluginListResult) {
    let mut client = connected(host).await;
    let doctor: HostDoctorResult = client
        .request(Method::HostDoctor, &())
        .await
        .expect("the call reaches the daemon")
        .expect("host.doctor is served on the local socket")
        .to_typed()
        .expect("a doctor result");
    let plugins: PluginListResult = client
        .request(
            Method::PluginList,
            &PluginListParams {
                environment_id: host.environment_id(),
            },
        )
        .await
        .expect("the call reaches the daemon")
        .expect("plugin.list is served on the local socket")
        .to_typed()
        .expect("a plugin list");
    (doctor, plugins)
}

/// KR-REQ-04.15, KR-REQ-12.01: the daemon started with `--seed` has enrolled the official
/// repository from the bundle and installed every bundled package from it, each with nothing
/// granted, and its doctor says where the generation came from; the same daemon started without
/// it has no catalogue at all.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_daemon_seeds_its_catalogue_from_the_bundle_only_when_started_with_seed() {
    // A test build of this program has the tester feature only if its command line names it.
    let bundle =
        kr_plugin_catalogue::SeedBundle::embedded().expect("the committed bundle is whole");

    let seeded = kr_ipc::testing::TempHost::create();
    let program = seeded.root().join("kr-controller");
    kr_ipc::testing::place_program(
        std::path::Path::new(env!("CARGO_BIN_EXE_kr-controller")),
        &program,
    );
    let _daemon = Daemon::start(&program, &seeded, true);
    let (doctor, plugins) = answers(&seeded).await;

    assert_eq!(plugins.plugins.len(), bundle.packages().len());
    for plugin in &plugins.plugins {
        assert_eq!(plugin.catalogue_id, "official", "{plugin:?}");
        assert!(plugin.enabled, "{plugin:?}");
        // The admissions in force let new bindings use it: a seeded package is not merely present.
        assert_eq!(
            plugin.admission.0,
            Some(kr_protocol::catalogue::PluginAdmission::Admitted),
            "{plugin:?}"
        );
    }
    let catalogue = doctor
        .checks
        .iter()
        .find(|check| check.id() == "catalogue")
        .expect("the catalogue check");
    // The doctor states a repository's name and message by class and length only, so the message
    // the host composed is checked by its length: the generation the repository activated, and
    // where the bundled one came from.
    let source = &bundle.lock().source;
    let message = format!(
        "generation {generation} activated, seeded from the bundled generation {generation} of {} \
         at commit {}",
        source.repository,
        &source.commit[..12],
        generation = source.generation.get(),
    );
    assert!(
        catalogue
            .detail()
            .contains(&format!("[message withheld, {} bytes]", message.len())),
        "{catalogue:?}"
    );
    assert_ne!(
        catalogue.status,
        DoctorStatus::NotApplicable,
        "{catalogue:?}"
    );

    let bare = kr_ipc::testing::TempHost::create();
    let program = bare.root().join("kr-controller");
    kr_ipc::testing::place_program(
        std::path::Path::new(env!("CARGO_BIN_EXE_kr-controller")),
        &program,
    );
    let _daemon = Daemon::start(&program, &bare, false);
    let (doctor, plugins) = answers(&bare).await;

    assert!(plugins.plugins.is_empty(), "{plugins:?}");
    let catalogue = doctor
        .checks
        .iter()
        .find(|check| check.id() == "catalogue")
        .expect("the catalogue check");
    assert_eq!(
        catalogue.status,
        DoctorStatus::NotApplicable,
        "{catalogue:?}"
    );
}

/// The owner's removal of the seeded repository is a supported choice, not a fault: the daemon
/// started with `--seed` again enrols nothing, installs nothing more and leaves the doctor's
/// catalogue check without a warning; what was installed from the repository stays installed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_removed_seeded_repository_is_not_enrolled_again_and_is_no_warning() {
    use kr_protocol::catalogue::{PluginAdmission, PluginLeftOutReason};

    let host = kr_ipc::testing::TempHost::create();
    let program = host.root().join("kr-controller");
    kr_ipc::testing::place_program(
        std::path::Path::new(env!("CARGO_BIN_EXE_kr-controller")),
        &program,
    );
    let first = Daemon::start(&program, &host, true);
    let (_, plugins) = answers(&host).await;
    let identities = |plugins: &PluginListResult| {
        plugins
            .plugins
            .iter()
            .map(|p| {
                (
                    p.plugin_id.clone(),
                    p.package_digest.clone(),
                    p.version.clone(),
                    p.catalogue_id.clone(),
                    p.environment_id,
                )
            })
            .collect::<Vec<_>>()
    };
    let original = identities(&plugins);
    let tester = kr_plugin_catalogue::SeedTrust::compiled()
        .tester()
        .is_some();
    let installed = plugins.plugins.len();
    assert!(installed > 0, "the control: the first start seeded");
    drop(first);
    // The owner removes the seeded repository while the daemon is stopped, as `catalogue.remove`
    // does: what was installed from it stays installed.
    let open = || {
        kr_plugin_catalogue::Catalogue::open_environment(
            &host.environment().state_dir().join("catalogue"),
            std::sync::Arc::new(kr_plugin_catalogue::UnboundBroker),
            std::sync::Arc::new(
                kr_plugin_catalogue::transport::RepositoryTransport::local_only(
                    "this test reads nothing",
                ),
            ),
            host.environment().environment_id(),
            host.environment().state_root(),
        )
        .expect("the catalogue the daemon made")
    };
    let id = kr_plugin_catalogue::RepositoryId::new("official").expect("an identifier");
    let removed = open()
        .remove_repository(&id)
        .expect("the owner removes the repository");

    let second = Daemon::start(&program, &host, true);
    let (doctor, plugins) = answers(&host).await;

    assert_eq!(plugins.plugins.len(), installed, "what was installed stays");
    assert_eq!(identities(&plugins), original);
    let file = host
        .environment()
        .state_dir()
        .join("catalogue")
        .join(kr_plugin_catalogue::db::DATABASE_FILE);
    let writer = rusqlite::Connection::open(file).expect("catalogue");
    assert_eq!(
        writer
            .query_row("SELECT count(*) FROM enrolments", [], |row| row
                .get::<_, i64>(0))
            .expect("enrolments"),
        0
    );
    for plugin in &plugins.plugins {
        assert!(plugin.enabled);
        if tester {
            assert!(
                matches!(&plugin.admission.0, Some(PluginAdmission::LeftOut { reason: PluginLeftOutReason::NotAllowed, detail })
                if detail.contains("the owner removed its tester repository") && !detail.contains(kr_plugin_catalogue::tester::NOT_TRUSTED)),
                "{plugin:?}"
            );
        } else {
            assert_eq!(plugin.admission.0, Some(PluginAdmission::Admitted));
        }
    }
    let catalogue = doctor
        .checks
        .iter()
        .find(|check| check.id() == "catalogue")
        .expect("the catalogue check");
    assert_eq!(
        catalogue.status,
        DoctorStatus::NotApplicable,
        "no repository is enrolled again and nothing is warned about: {catalogue:?}"
    );
    let notice = "The owner removed the tester repository.";
    assert_eq!(catalogue.title().contains(notice), tester, "{catalogue:?}");
    assert_eq!(catalogue.remedy(), None);
    drop(second);

    // The old installations keep their origin. Only the new enrolment lacks a generation.
    let prior = plugins;
    open().enrol(removed, true).expect("enrol again");
    let third = Daemon::start(&program, &host, true);
    let (doctor, plugins) = answers(&host).await;
    let check = doctor
        .checks
        .iter()
        .find(|check| check.id() == "catalogue")
        .expect("catalogue");
    assert_eq!(check.status, DoctorStatus::Warning);
    assert_eq!(
        check.title(),
        catalogue.title(),
        "the old removal still stands"
    );
    assert!(
        check
            .detail()
            .contains("[name withheld, 8 bytes] generation 0:")
    );
    assert_eq!(
        writer
            .query_row(
                "SELECT count(*) FROM installations i JOIN enrolments e
                 ON e.repository_id=i.repository_id WHERE e.repository_id='official'
                 AND e.active_generation IS NULL AND i.enrolment_key <> e.enrolment_key",
                [],
                |row| row.get::<_, i64>(0),
            )
            .expect("installations from the original enrolment"),
        i64::try_from(installed).expect("the package count fits in SQLite")
    );
    assert_eq!(
        check.detail().matches("[message withheld,").count(),
        1,
        "{check:?}"
    );
    assert_eq!(identities(&plugins), original);
    for (kept, before) in plugins.plugins.iter().zip(&prior.plugins) {
        assert!(kept.enabled);
        assert_eq!(
            kept.admission, before.admission,
            "the new enrolment cannot change the original admission"
        );
    }
    let advice = check.remedy().expect("the new enrolment needs attention");
    if tester {
        assert!(advice.contains("kr plugin list") && !advice.contains("install"));
        drop(third);
        open()
            .remove_repository(&id)
            .expect("remove the new enrolment");
        assert_eq!(
            writer
                .execute(
                    "UPDATE settings SET value='0' WHERE name GLOB 'removed:*'",
                    []
                )
                .expect("damage removal record"),
            1
        );
        let check_untrusted = |plugins: &PluginListResult| {
            assert_eq!(identities(plugins), original);
            for plugin in &plugins.plugins {
                assert!(matches!(
                    &plugin.admission.0,
                    Some(PluginAdmission::LeftOut {
                        reason: PluginLeftOutReason::NotAllowed, detail
                    }) if detail.contains(kr_plugin_catalogue::tester::NOT_TRUSTED)
                ));
            }
        };
        let invalid = Daemon::start(&program, &host, true);
        let (doctor, untrusted) = answers(&host).await;
        check_untrusted(&untrusted);
        let check = doctor
            .checks
            .iter()
            .find(|check| check.id() == "catalogue")
            .expect("catalogue");
        assert_eq!(check.status, DoctorStatus::Warning);
        assert!(!check.title().contains(notice));
        assert!(check.remedy().expect("advice").contains("kr plugin list"));
        assert_eq!(
            check.detail().matches("[message withheld,").count(),
            installed
        );
        drop(invalid);

        assert_eq!(
            writer
                .execute("DELETE FROM settings WHERE name GLOB 'removed:*'", [])
                .expect("lose removal record"),
            1
        );
        let damaged = Daemon::start(&program, &host, true);
        let (doctor, plugins) = answers(&host).await;
        check_untrusted(&plugins);
        let check = doctor
            .checks
            .iter()
            .find(|check| check.id() == "catalogue")
            .expect("catalogue check");
        assert_eq!(
            check.status,
            DoctorStatus::Warning,
            "unproven removal must warn"
        );
        assert!(!check.title().contains(notice));
        assert!(!check.remedy().expect("advice").contains("install"));
        assert_eq!(
            check.detail().matches("[message withheld,").count(),
            installed
        );
        drop(damaged);
        let id = &plugins.plugins[0].plugin_id;
        assert_eq!(
            writer
                .execute(
                    "UPDATE installations SET enabled=0 WHERE plugin_id=?1",
                    [id.as_str()]
                )
                .expect("disabled installation"),
            1
        );
        let _disabled = Daemon::start(&program, &host, true);
        let (doctor, plugins) = answers(&host).await;
        let disabled = plugins
            .plugins
            .iter()
            .find(|p| p.plugin_id == *id)
            .expect("disabled");
        assert!(matches!(
            disabled.admission.0,
            Some(PluginAdmission::LeftOut {
                reason: PluginLeftOutReason::Disabled,
                ..
            })
        ));
        let check = doctor
            .checks
            .iter()
            .find(|check| check.id() == "catalogue")
            .expect("check");
        assert!(!check.title().contains(notice));
        assert_eq!(
            check.detail().matches("[message withheld,").count(),
            installed - 1,
            "other exclusions still warn"
        );
        if installed > 1 {
            assert_eq!(check.status, DoctorStatus::Warning);
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_the_first_controller_can_start_package_history() {
    let host = kr_ipc::testing::TempHost::create();
    let program = host.root().join("kr-controller");
    kr_ipc::testing::place_program(
        std::path::Path::new(env!("CARGO_BIN_EXE_kr-controller")),
        &program,
    );
    let directory = host.environment().state_dir().join("catalogue");
    let file = directory.join(kr_plugin_catalogue::db::DATABASE_FILE);
    // The CLI has allocated the identity. Stop after the controller opens the store,
    // before the first trusted seed.
    let unseeded = Daemon::start(&program, &host, false);
    assert!(answers(&host).await.1.plugins.is_empty());
    drop(unseeded);
    for _ in 0..2 {
        let daemon = Daemon::start(&program, &host, true);
        let (_, plugins) = answers(&host).await;
        assert!(!plugins.plugins.is_empty());
        let db = rusqlite::Connection::open(&file).expect("catalogue");
        let version: i64 = db
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .expect("version");
        assert_eq!(version, 4);
        let count: i64 = db
            .query_row(
                "SELECT count(*) FROM setup_history h
            JOIN installations i USING(environment_id,plugin_id,enrolment_key,package_digest)
            WHERE h.seeded=1 AND environment_id=?1",
                [host.environment_id().to_string()],
                |row| row.get(0),
            )
            .expect("history");
        assert_eq!(usize::try_from(count), Ok(plugins.plugins.len()));
        drop(db);
        drop(daemon);
        let catalogue = kr_plugin_catalogue::Catalogue::open_environment(
            &directory,
            std::sync::Arc::new(kr_plugin_catalogue::UnboundBroker),
            std::sync::Arc::new(
                kr_plugin_catalogue::transport::RepositoryTransport::local_only("offline"),
            ),
            host.environment_id(),
            host.paths().state_root(),
        )
        .expect("reopen");
        let installations = catalogue.installations().expect("packages");
        assert_eq!(installations.len(), plugins.plugins.len());
        for installation in installations {
            assert_eq!(
                catalogue
                    .setup_history(
                        host.environment_id(),
                        &installation.plugin_id,
                        &installation.enrolment,
                        installation.package_digest
                    )
                    .expect("proof"),
                Some(kr_plugin_catalogue::db::SetupHistory::UntouchedSeed)
            );
        }
    }
    // Start with no seed. Admission must settle even when the bundle never runs.
    if kr_plugin_catalogue::SeedTrust::compiled()
        .tester()
        .is_some()
    {
        let writer = rusqlite::Connection::open(&file).expect("catalogue");
        assert_eq!(
            writer
                .execute(
                    "DELETE FROM settings WHERE name GLOB 'seeded:*' AND value='tester'",
                    []
                )
                .expect("remove tester mark"),
            1
        );
        writer
            .execute_batch("DROP TABLE setup_history")
            .expect("lose history");
        drop(writer);
        let daemon = Daemon::start(&program, &host, false);
        let (_, plugins) = answers(&host).await;
        assert!(!plugins.plugins.is_empty());
        for plugin in plugins.plugins {
            assert!(
                matches!(
                    plugin.admission.0,
                    Some(kr_protocol::catalogue::PluginAdmission::LeftOut {
                        reason: kr_protocol::catalogue::PluginLeftOutReason::NotAllowed,
                        ..
                    })
                ),
                "{plugin:?}"
            );
        }
        drop(daemon);
    }
    std::fs::rename(&directory, host.root().join("previous-catalogue"))
        .expect("save the first catalogue");
    let _daemon = Daemon::start(&program, &host, true);
    let (_, plugins) = answers(&host).await;
    assert!(!plugins.plugins.is_empty());
    let db = rusqlite::Connection::open(&file).expect("replacement");
    let count: i64 = db
        .query_row(
            "SELECT count(*) FROM sqlite_schema WHERE name='setup_history'",
            [],
            |row| row.get(0),
        )
        .expect("schema");
    assert_eq!(count, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_daemon_seeds_when_the_pending_witness_becomes_unreadable() {
    let host = kr_ipc::testing::TempHost::create();
    let program = host.root().join("kr-controller");
    kr_ipc::testing::place_program(
        std::path::Path::new(env!("CARGO_BIN_EXE_kr-controller")),
        &program,
    );
    let first = Daemon::start(&program, &host, false);
    assert!(answers(&host).await.1.plugins.is_empty());
    drop(first);
    let witness = kr_ipc::paths::allocation_path(host.paths().state_root(), host.environment_id());
    std::fs::rename(&witness, host.root().join("previous-witness")).expect("hold witness");
    std::fs::create_dir(&witness).expect("unreadable witness");
    let _second = Daemon::start(&program, &host, true);
    assert!(!answers(&host).await.1.plugins.is_empty());
    assert!(witness.is_dir());
    let file = host
        .environment()
        .state_dir()
        .join("catalogue")
        .join(kr_plugin_catalogue::db::DATABASE_FILE);
    let db = rusqlite::Connection::open(file).expect("catalogue");
    let empty: bool = db
        .query_row(
            "SELECT NOT EXISTS(SELECT 1 FROM settings WHERE name='setup:checkpoint')
         AND NOT EXISTS(SELECT 1 FROM installations WHERE granted <> '[]')",
            [],
            |row| row.get(0),
        )
        .expect("empty grants and retired claim");
    assert!(empty);
}
