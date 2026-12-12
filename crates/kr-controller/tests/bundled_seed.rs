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

use kr_protocol::catalogue::{
    PluginAdmission, PluginLeftOutReason, PluginListParams, PluginListResult,
};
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
            Some(PluginAdmission::Admitted),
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
    let host = kr_ipc::testing::TempHost::create();
    let program = host.root().join("kr-controller");
    kr_ipc::testing::place_program(
        std::path::Path::new(env!("CARGO_BIN_EXE_kr-controller")),
        &program,
    );
    let first = Daemon::start(&program, &host, true);
    let (_, before) = answers(&host).await;
    let installed = before.plugins.len();
    assert!(installed > 0, "the control: the first start seeded");
    drop(first);
    // The owner removes the seeded repository while the daemon is stopped, as `catalogue.remove`
    // does: what was installed from it stays installed.
    let directory = host.environment().state_dir().join("catalogue");
    let open = || {
        kr_plugin_catalogue::Catalogue::open(
            &directory,
            std::sync::Arc::new(
                kr_plugin_catalogue::transport::RepositoryTransport::local_only(
                    "this test reads nothing",
                ),
            ),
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

    let tester = kr_plugin_catalogue::SeedTrust::compiled()
        .tester()
        .is_some();
    for old in &before.plugins {
        let kept = plugins
            .plugins
            .iter()
            .find(|entry| entry.plugin_id == old.plugin_id)
            .expect("the same package");
        assert_eq!(kept.package_digest, old.package_digest);
        assert!(kept.enabled);
        if tester {
            assert!(
                matches!(
                    &kept.admission.0,
                    Some(PluginAdmission::LeftOut {
                        reason: PluginLeftOutReason::NotAllowed,
                        detail,
                    }) if detail.contains(kr_plugin_catalogue::tester::NOT_TRUSTED)
                ),
                "removal must not restore trust: {kept:?}"
            );
        }
    }
    drop(second);

    if tester {
        // Without the exact removal record the same exclusions must raise a warning.
        let change = |value: &str| {
            let db =
                rusqlite::Connection::open(directory.join(kr_plugin_catalogue::db::DATABASE_FILE))
                    .expect("records");
            assert_eq!(
                db.execute(
                    "UPDATE settings SET value = ?1 WHERE name GLOB 'removed:*'",
                    [value]
                )
                .expect("changed the removal record"),
                1
            );
        };
        change("0");
        let damaged = Daemon::start(&program, &host, true);
        let (doctor, _) = answers(&host).await;
        let check = doctor
            .checks
            .iter()
            .find(|check| check.id() == "catalogue")
            .expect("catalogue");
        assert_eq!(
            check.status,
            DoctorStatus::Warning,
            "an invalid marker cannot hide the trust warning"
        );
        assert_eq!(
            check.detail().matches("[message withheld,").count(),
            installed
        );
        drop(damaged);
        change("1");
    }

    // A new enrolment with the old name has no generation. Its own warning stays.
    open()
        .enrol(removed, true)
        .expect("the owner enrols the repository again");
    let _third = Daemon::start(&program, &host, true);
    let (doctor, plugins) = answers(&host).await;
    let check = doctor
        .checks
        .iter()
        .find(|check| check.id() == "catalogue")
        .expect("catalogue");
    assert_eq!(
        check.status,
        DoctorStatus::Warning,
        "the new repository needs a generation"
    );
    assert_eq!(
        check.detail().matches("[message withheld,").count(),
        1,
        "only the new enrolment has a warning: {check:?}"
    );
    assert_eq!(plugins.plugins.len(), installed);
    if tester {
        for kept in &plugins.plugins {
            assert!(
                matches!(
                    &kept.admission.0,
                    Some(PluginAdmission::LeftOut {
                        reason: PluginLeftOutReason::NotAllowed,
                        ..
                    })
                ),
                "a new enrolment must not restore trust: {kept:?}"
            );
        }
    }
}
