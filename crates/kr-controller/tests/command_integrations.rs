//! The command integrations a session is launched with, filled in by the control daemon.
//!
//! A real daemon with a real catalogue: a Gemini CLI connector package, the worker's own test
//! package of that shape, published in a signed generation and installed with its integration's
//! grant confirmed, and the environment's configuration naming it or not. This process plays the
//! worker the daemon asks for, so the launch specification a worker is handed is read as it
//! arrives. The package is published for Linux and macOS, so the suite runs on Unix hosts.

#![cfg(unix)]

use std::sync::Arc;
use std::time::Duration;

use kr_controller::service::{Controller, ControllerSetup};
use kr_controller::supervision::{LaunchOutcome, WorkerLaunch, WorkerSupervisor};
use kr_crypto::store::{StoreSelection, open_store_in};
use kr_ipc::client::LocalClient;
use kr_ipc::endpoint::Listener;
use kr_ipc::verify::{ControllerIdentity, WorkerIdentity};
use kr_plugin_catalogue::transport::RepositoryTransport;
use kr_plugin_catalogue::{
    CapabilityCeiling, Catalogue, Change, Enrolment, InstallationGrant, Owner, RepositoryId,
    RepositoryKind,
};
use kr_plugin_sdk::capability::PluginCapability;
use kr_protocol::envelope::{ActionTarget, ControlFrame};
use kr_protocol::error::ErrorCode;
use kr_protocol::hello::PROTOCOL_VERSION;
use kr_protocol::identity::WorkerProfile;
use kr_protocol::ids::{ActionId, BuildId, EnvironmentId, PluginId, SessionEpoch};
use kr_protocol::local::LocalClientKind;
use kr_protocol::method::Method;
use kr_protocol::scalars::{Nullable, Uuid};
use kr_protocol::session::{
    CommandIntegration, LaunchProfile, Presentation, SessionCreateParams, ShellMode,
};
use kr_protocol::worker::WorkerLaunchSpec;
use kr_worker::broker::connectors::fixture;

/// The catalogue's own builder of signed generations.
#[allow(dead_code)]
#[path = "../../kr-plugin-catalogue/tests/support/mod.rs"]
mod generations;

#[path = "command_integrations/launch_order.rs"]
mod launch_order;

/// How long the test waits for what the daemon does by itself.
const PATIENCE: Duration = Duration::from_secs(20);

fn build() -> BuildId {
    BuildId::new("kr-test/0").expect("a build identifier")
}

fn gemini() -> PluginId {
    PluginId::new("kalareach/gemini-cli").expect("a plugin identifier")
}

fn codex() -> PluginId {
    PluginId::new("kalareach/codex").expect("a plugin identifier")
}

/// A supervisor that starts nothing and reports this process as the worker it started, so this
/// process can perform the worker's side of the rendezvous.
#[derive(Debug)]
struct RendezvousSupervisor {
    launched: std::sync::Mutex<std::sync::mpsc::Sender<WorkerLaunch>>,
}

impl WorkerSupervisor for RendezvousSupervisor {
    fn start(&self, launch: &WorkerLaunch) -> LaunchOutcome {
        let _ = self
            .launched
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .send(launch.clone());
        LaunchOutcome::Started(
            kr_ipc::identity::current_process_start_identity().expect("a process identity"),
        )
    }

    fn describe(&self) -> &'static str {
        "a supervisor that hands the rendezvous to this process"
    }
}

/// A daemon whose environment has the Gemini CLI package installed, enabled and granted.
struct Daemon {
    client_endpoint: kr_ipc::paths::Endpoint,
    rendezvous_endpoint: kr_ipc::paths::Endpoint,
    environment_id: EnvironmentId,
    launches: std::sync::mpsc::Receiver<WorkerLaunch>,
    controller: Arc<Controller>,
    /// The hash of the installed package's manifest, as the signed index pins it.
    package_digest: String,
    // Declared last: each directory is removed after every field above has let go of its files.
    _generation_home: tempfile::TempDir,
    _temp: kr_ipc::testing::TempHost,
}

/// Starts a daemon whose environment has the package installed, with its configuration turning on
/// the command integrations of `enabled`, or saying nothing of them where `enabled` is none.
async fn daemon(enabled: Option<&[&str]>) -> Daemon {
    daemon_declaring(enabled, &[]).await
}

/// Starts a daemon as [`daemon`] does, whose package's integration declares `flags`.
async fn daemon_declaring(enabled: Option<&[&str]>, flags: &[&str]) -> Daemon {
    daemon_of(
        &fixture::Shape::gemini_cli(flags),
        &gemini(),
        Install::Granted(&[
            PluginCapability::UpstreamAction,
            PluginCapability::ApprovalDecode,
            PluginCapability::ApprovalRespond,
            PluginCapability::CommandIntegrationLaunch,
        ]),
        enabled,
    )
    .await
}

/// How the package of a daemon comes to be installed.
enum Install<'a> {
    /// From a repository the owner enrolled, on the owner's confirmation, granted these capabilities.
    Granted(&'a [PluginCapability]),
    /// As `Granted`, and left disabled: the installation stands and holds its grant, and nothing
    /// switches it on.
    GrantedLeftDisabled(&'a [PluginCapability]),
    /// As `Granted`, in another environment of the same catalogue: nothing is installed in the
    /// daemon's own.
    GrantedElsewhere(&'a [PluginCapability]),
    /// By the seed of a bundled generation, which grants nothing.
    Seeded,
}

/// Starts a daemon whose environment has the package of `shape` installed and enabled as `how`
/// says, with its configuration turning on the command integrations of `enabled`.
async fn daemon_of(
    shape: &fixture::Shape,
    plugin: &PluginId,
    how: Install<'_>,
    enabled: Option<&[&str]>,
) -> Daemon {
    let temp = kr_ipc::testing::TempHost::create();
    let environment = temp.environment();
    let environment_id = temp.environment_id();
    environment.create().expect("the environment's directories");

    // The package, published in a signed generation of its own.
    let written = temp.root().join("written");
    let source = fixture::package(&written, &temp.root().join("bin").join("kr-hook"), shape)
        .expect("the package is written");
    let generation_home = tempfile::tempdir().expect("a directory on the internal disk");
    let generation = generations::Generation::build(
        generation_home.path(),
        generations::GenerationSpec {
            package: Some(source.package_dir.clone()),
            ..generations::GenerationSpec::default()
        },
    )
    .await;

    // Granted: enrolled, synchronised and installed with the capabilities named, on the owner's
    // confirmation of this exact installation. Seeded: nothing is made here, and the daemon's own
    // seed installs the package once the daemon runs.
    let elsewhere = EnvironmentId::new(Uuid::from_bytes([0x0b; 16]));
    let (granted, switched_on, installed_in) = match how {
        Install::Granted(grant) => (Some(grant), true, environment_id),
        Install::GrantedLeftDisabled(grant) => (Some(grant), false, environment_id),
        Install::GrantedElsewhere(grant) => (Some(grant), true, elsewhere),
        Install::Seeded => (None, false, environment_id),
    };
    let granted_digest = if let Some(grant) = granted {
        let mut catalogue = Catalogue::open(
            &environment.state_dir().join("catalogue"),
            Arc::new(RepositoryTransport::local_only(
                "this test reads its repository from disk",
            )),
        )
        .expect("an openable catalogue");
        let id = RepositoryId::new("development").expect("an identifier");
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
                .expect("an enrollable repository"),
                true,
            )
            .expect("the owner adopted the root");
        catalogue.sync(&id).await.expect("a generation");
        let version = kr_plugin_sdk::version::PackageVersion::parse("0.3.0").expect("a version");
        let digest = catalogue
            .index(&id)
            .expect("activated")
            .find(plugin, &version)
            .expect("the package")
            .manifest_digest;
        catalogue
            .install_with(
                &id,
                installed_in,
                plugin,
                &version,
                digest,
                InstallationGrant::with(grant.iter().copied()),
                None,
                &mut Change::new(&Owner::confirming()),
            )
            .await
            .expect("installed");
        if switched_on {
            catalogue
                .set_enabled(installed_in, plugin, true)
                .await
                .expect("enabled");
        }
        drop(catalogue);
        Some(digest)
    } else {
        None
    };

    if let Some(enabled) = enabled {
        let mut document = kr_protocol::hostinfo::configuration::ConfigurationDocument::empty();
        document.preferences.command_integrations =
            Nullable::some(enabled.iter().map(|plugin| (*plugin).to_owned()).collect());
        let path = kr_protocol::hostinfo::configuration::document_path(
            environment.state_dir(),
            environment.state_root(),
            environment_id,
        );
        std::fs::create_dir_all(path.parent().expect("a directory")).expect("its directory");
        kr_ipc::paths::write_owner_only_file(
            &path,
            kr_protocol::hostinfo::configuration::contents(&document).as_bytes(),
        )
        .expect("the configuration is written");
    }

    let secrets = environment.secrets_dir();
    let (launched, launches) = std::sync::mpsc::channel();
    let controller = Controller::start(ControllerSetup {
        paths: environment.clone(),
        environment_id,
        identity: Box::new(move || {
            let store = open_store_in(&secrets).expect("a secret store for the test environment");
            Ok(
                ControllerIdentity::open(store.store.as_ref(), environment_id, false)
                    .expect("an identity"),
            )
        }),
        secret_store: StoreSelection::File,
        boot_identity: kr_ipc::identity::boot_identity().expect("a boot identity"),
        supervisor: Box::new(RendezvousSupervisor {
            launched: std::sync::Mutex::new(launched),
        }),
        worker_program: std::path::PathBuf::from("/nonexistent/kr-worker"),
        build_id: build(),
        release: "0".to_owned(),
        shell_packages: None,
        terminal: Box::new(kr_controller::supervision::NoTerminal),
    })
    .await
    .expect("the daemon starts");
    let client_endpoint = environment.controller_endpoint().expect("an endpoint");
    tokio::spawn(
        Arc::clone(&controller)
            .serve_clients(Listener::bind(&client_endpoint).expect("binds the client endpoint")),
    );
    let rendezvous_endpoint = environment.rendezvous_endpoint().expect("an endpoint");
    tokio::spawn(Arc::clone(&controller).serve_rendezvous(
        Listener::bind(&rendezvous_endpoint).expect("binds the rendezvous endpoint"),
    ));
    let package_digest = if let Some(digest) = granted_digest {
        digest.to_string()
    } else {
        let bundle = generations::seed_bundle(&generation);
        tokio::time::timeout(
            std::time::Duration::from_secs(30),
            controller.catalogue().catalogue().lock(),
        )
        .await
        .expect("the catalogue lock")
        .trust_as(bundle.trust().clone());
        let outcome = controller.seed_catalogue(&bundle).await;
        assert!(
            outcome.failure.is_none() && outcome.installed.contains(plugin),
            "{}",
            outcome.report()
        );
        let catalogue = controller.catalogue().catalogue().lock().await;
        catalogue
            .installation(environment_id, plugin)
            .expect("the record is readable")
            .expect("installed by the seed")
            .package_digest
            .to_string()
    };
    Daemon {
        _temp: temp,
        _generation_home: generation_home,
        client_endpoint,
        rendezvous_endpoint,
        environment_id,
        launches,
        controller,
        package_digest,
    }
}

/// A create request with `launch_profile`, for an invisible session.
fn create(environment_id: EnvironmentId, launch_profile: LaunchProfile) -> SessionCreateParams {
    SessionCreateParams {
        environment_id,
        presentation: Presentation::Invisible,
        shell: Nullable::null(),
        shell_mode: ShellMode::NativeCompat,
        cwd: Nullable::some("/".to_owned()),
        dimensions: Nullable::null(),
        worker_profile: WorkerProfile::HeadlessUser,
        environment_snapshot: Vec::new(),
        palette: Nullable::null(),
        launch_profile,
        terminal: Nullable::null(),
    }
}

fn target(environment_id: EnvironmentId) -> ActionTarget {
    ActionTarget {
        environment_id,
        session_id: Nullable::null(),
        session_epoch: Nullable::null(),
        application_instance_id: Nullable::null(),
        agent_binding_revision: Nullable::null(),
    }
}

/// Creates a session through the daemon, performs the worker's side of its rendezvous, and returns
/// the launch specification the daemon hands the worker.
async fn launched(daemon: &Daemon) -> WorkerLaunchSpec {
    launched_from(
        daemon,
        create(daemon.environment_id, LaunchProfile::default()),
    )
    .await
}

/// Creates a session through the daemon from `request`, as [`launched`] does.
async fn launched_from(daemon: &Daemon, request: SessionCreateParams) -> WorkerLaunchSpec {
    handoff(daemon, request).await.0
}

/// Read the launch specification and the admissions it announces on the same connection.
async fn handoff(
    daemon: &Daemon,
    request: SessionCreateParams,
) -> (
    WorkerLaunchSpec,
    Vec<kr_protocol::admission::PluginAdmissions>,
) {
    let creating = tokio::spawn({
        let endpoint = daemon.client_endpoint.clone();
        let environment_id = daemon.environment_id;
        async move {
            let mut client = LocalClient::connect(&endpoint, LocalClientKind::Cli, build())
                .await
                .expect("connects");
            client
                .mutate(
                    Method::SessionCreate,
                    ActionId::new(kr_ipc::new_uuid()),
                    target(environment_id),
                    &request,
                )
                .await
        }
    });
    let launch = daemon
        .launches
        .recv_timeout(PATIENCE)
        .expect("the daemon asks for a worker");
    let identity = WorkerIdentity::generate(
        launch.session_id,
        SessionEpoch::V1,
        kr_ipc::identity::boot_identity().expect("a boot identity"),
        kr_ipc::identity::current_process_start_identity().expect("a process identity"),
        PROTOCOL_VERSION,
    )
    .expect("a session key");
    let connection = kr_ipc::endpoint::Connection::connect(&daemon.rendezvous_endpoint)
        .await
        .expect("connects to the rendezvous");
    let (mut reader, mut writer) =
        kr_ipc::framed::split(connection, kr_protocol::frame::StreamKind::Control);
    writer
        .write_message(&ControlFrame::Hello(kr_protocol::local::LocalHello {
            offered_versions: vec![PROTOCOL_VERSION],
            build_id: build(),
            client: LocalClientKind::Worker,
            capabilities: kr_protocol::scalars::CanonicalSet::new(),
            max_receive: kr_protocol::hello::ReceiveLimits::default(),
            origin: None,
        }))
        .await
        .expect("writes the hello");
    let acknowledgement: ControlFrame = reader.read_message().await.expect("the daemon answers");
    assert!(
        matches!(acknowledgement, ControlFrame::HelloAck(_)),
        "the daemon acknowledges the worker: {acknowledgement:?}"
    );
    writer
        .write_message(&ControlFrame::Rendezvous(
            identity
                .rendezvous(launch.reservation_id)
                .expect("a startup claim"),
        ))
        .await
        .expect("writes the startup claim");
    let specification: ControlFrame = tokio::time::timeout(PATIENCE, reader.read_message())
        .await
        .expect("the daemon answers in time")
        .expect("the daemon answers");
    let ControlFrame::LaunchSpec(specification) = specification else {
        panic!("the daemon sends a launch specification: {specification:?}");
    };
    let header = specification.plugins;
    assert!((1..=kr_protocol::limits::MAX_ADMISSION_PARTS).contains(&header.parts));
    let mut admissions = Vec::new();
    for number in 1..=header.parts {
        let message: ControlFrame = tokio::time::timeout(PATIENCE, reader.read_message())
            .await
            .expect("the announced part arrives in time")
            .expect("the part decodes");
        let ControlFrame::PluginAdmissions(part) = message else {
            panic!("expected admissions after the launch specification");
        };
        assert_eq!(part.environment_id, daemon.environment_id);
        assert_eq!(
            part.frame, header.frame,
            "the launch header names the transmitted frame"
        );
        assert_eq!((part.part, part.parts), (number, header.parts));
        admissions.push(*part);
    }
    // This process is not going on to run a session, so the create is not waited for.
    creating.abort();
    (*specification, admissions)
}

/// The entry the Gemini CLI package's integration gives a session.
fn gemini_entry(enabled: bool) -> CommandIntegration {
    CommandIntegration {
        plugin_id: gemini(),
        command: "gemini".to_owned(),
        flags: Vec::new(),
        enabled,
    }
}

/// KR-REQ-12.07: a session is launched with an entry for the installed package's integration, on,
/// because the environment's configuration turns it on: the package, its command and the flags its
/// verified manifest declares, which for Gemini CLI are none.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_12_07_a_session_gets_the_integration_its_configuration_turns_on() {
    let daemon = daemon(Some(&["kalareach/gemini-cli"])).await;
    let specification = launched(&daemon).await;
    assert_eq!(
        specification.create.launch_profile.command_integrations,
        [gemini_entry(true)]
    );
}

/// KR-REQ-12.07: an installed integration the configuration does not turn on is carried off, so an
/// invocation of its command is answered as a disabled integration and runs as typed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_12_07_an_integration_the_configuration_leaves_off_is_carried_off() {
    for enabled in [None, Some(&["kalareach/claude-code"][..])] {
        let daemon = daemon(enabled).await;
        let specification = launched(&daemon).await;
        assert_eq!(
            specification.create.launch_profile.command_integrations,
            [gemini_entry(false)],
            "{enabled:?}"
        );
    }
}

/// KR-REQ-12.07: a create request that names a command integration is refused before anything is
/// reserved or started: a session's integrations are its environment's to choose.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_12_07_a_create_request_that_names_an_integration_is_refused() {
    let daemon = daemon(Some(&["kalareach/gemini-cli"])).await;
    let mut client = LocalClient::connect(&daemon.client_endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    let refused = client
        .mutate(
            Method::SessionCreate,
            ActionId::new(kr_ipc::new_uuid()),
            target(daemon.environment_id),
            &create(
                daemon.environment_id,
                LaunchProfile {
                    command_integrations: vec![gemini_entry(true)],
                    ..LaunchProfile::default()
                },
            ),
        )
        .await
        .expect("reaches the daemon")
        .expect_err("a request names no command integration");
    assert_eq!(refused.code, ErrorCode::InvalidArgument, "{refused:?}");
    assert!(
        daemon.launches.try_recv().is_err(),
        "nothing was started for it"
    );
}

/// The daemon's diagnostics, as `kr doctor` reads them.
async fn doctor(daemon: &Daemon) -> kr_protocol::hostinfo::HostDoctorResult {
    let mut client = LocalClient::connect(&daemon.client_endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    client
        .request(Method::HostDoctor, &())
        .await
        .expect("reaches the daemon")
        .expect("the diagnostics")
        .to_typed()
        .expect("the diagnostics decode")
}

/// KR-REQ-07.45: the doctor reports the installed integration the configuration turns on: its
/// package and release, its command, its flags and its variables, and why no session created now
/// could launch through it here, which for this daemon is its worker with no launcher beside it;
/// so its command runs as typed, on the native terminal. A package the configuration names that is
/// not installed is reported too, and the check says the configuration asks for what cannot apply.
/// The executable the search path names, and the version a signed record gives it, are read by the
/// doctor's cases in the library (`catalogue::integrations`), not here.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_07_45_the_doctor_reports_each_integration_and_what_a_new_session_gets() {
    use kr_protocol::hostinfo::{
        CommandIntegrationState, CommandIntegrationUnavailable, DoctorStatus,
    };

    let daemon = daemon(Some(&["kalareach/gemini-cli", "kalareach/claude-code"])).await;
    let result = doctor(&daemon).await;
    let reported: Vec<(String, CommandIntegrationState)> = result
        .command_integrations
        .iter()
        .map(|report| (report.plugin_id.clone(), report.state))
        .collect();
    assert_eq!(
        reported,
        [
            (
                "kalareach/claude-code".to_owned(),
                CommandIntegrationState::NotInstalled
            ),
            (
                "kalareach/gemini-cli".to_owned(),
                CommandIntegrationState::On
            ),
        ]
    );
    let gemini = &result.command_integrations[1];
    assert_eq!(gemini.version.0.as_deref(), Some("0.3.0"));
    assert_eq!(gemini.command.0.as_deref(), Some("gemini"));
    assert!(gemini.flags.is_empty());
    assert_eq!(
        gemini.variables,
        [kr_protocol::session::EnvironmentVariable {
            name: "GEMINI_CLI_NO_RELAUNCH".to_owned(),
            value: "true".to_owned(),
        }]
    );
    assert_eq!(
        gemini.unavailable.0,
        Some(CommandIntegrationUnavailable::NoLauncher),
        "this daemon's worker has no launcher beside it"
    );
    assert_eq!(
        gemini.mode,
        kr_protocol::broker::IntegrationMode::NativeTerminal
    );
    let check = result
        .checks
        .iter()
        .find(|check| check.id() == "command-integrations")
        .expect("the command integrations are checked");
    assert_eq!(check.status, DoctorStatus::Warning);
    assert!(
        result.launch_probes.is_empty(),
        "no installed package declares a launch probe, so none is reported or run: {:?}",
        result.launch_probes
    );
}

/// KR-REQ-11.42: the doctor's answer carries the check of the native bridges. A host whose
/// packages have put none in place says that nothing applies, rather than leaving the row out.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_11_42_the_doctor_carries_the_check_of_the_native_bridges() {
    use kr_protocol::hostinfo::DoctorStatus;

    let daemon = daemon(None).await;
    let result = doctor(&daemon).await;
    let check = result
        .checks
        .iter()
        .find(|check| check.id() == "native-bridges")
        .expect("the native bridges are checked");
    assert_eq!(check.status, DoctorStatus::NotApplicable, "{check:?}");
}

/// KR-REQ-07.45: once the daemon holds a search path that a `kr` command reported, the doctor looks
/// for an integration's executable on that path and on no other: a program that stands only in a
/// reported directory is the one it names, and the same program standing in a directory the report
/// does not hold is not found, whatever the daemon's own `PATH` holds.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_07_45_the_doctor_looks_for_an_executable_on_the_search_path_it_was_told() {
    use std::os::unix::fs::PermissionsExt as _;

    let daemon = daemon(Some(&["kalareach/gemini-cli"])).await;
    let reported = daemon._temp.root().join("reported-bin");
    let other = daemon._temp.root().join("other-bin");
    for directory in [&reported, &other] {
        std::fs::create_dir_all(directory).expect("a directory");
    }
    let program = reported.join("gemini");
    std::fs::write(&program, [0x7f, b'E', b'L', b'F', 2, 1, 1, 0]).expect("a program");
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).expect("runnable");
    let search_path = daemon.controller.catalogue().search_path();
    let executable_named = |result: &kr_protocol::hostinfo::HostDoctorResult| {
        result
            .command_integrations
            .iter()
            .find(|report| report.plugin_id == "kalareach/gemini-cli")
            .expect("the integration is reported")
            .executable
            .0
            .clone()
    };

    search_path
        .report_at(&[reported.display().to_string()], std::time::Instant::now())
        .expect("a report within the bounds is kept");
    let named = executable_named(&doctor(&daemon).await);
    assert!(
        named
            .as_deref()
            .is_some_and(|path| path.ends_with("reported-bin/gemini")),
        "the doctor finds the program in the reported directory: {named:?}"
    );

    search_path
        .report_at(&[other.display().to_string()], std::time::Instant::now())
        .expect("a report within the bounds is kept");
    assert_eq!(
        executable_named(&doctor(&daemon).await),
        None,
        "a program in a directory the report does not hold is not found"
    );
}

/// The name of the one program the case below puts in its reported directory. No host holds a
/// program of this name on its own `PATH`, so a daemon that looked there in place of the reported
/// directory finds nothing and starts nothing.
const PROBED_PROGRAM: &str = "reported-only-agent";

/// KR-REQ-07.64: once the daemon holds a search path that a `kr` command reported, the doctor runs a
/// package's launch probe against the program that path names and against no other: a program that
/// stands only in a reported directory is the one the probe runs, and where the report does not
/// hold its directory no program is named, whatever the daemon's own `PATH` holds.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_07_64_the_doctor_runs_a_launch_probe_against_the_program_on_the_search_path_it_was_told()
 {
    use kr_protocol::hostinfo::LaunchProbeState;

    // The package's one rule names `PROBED_PROGRAM`, and the only program of that name stands in a
    // directory of the case's own, which the daemon is told of by a report before any look. A
    // daemon that looked on its own `PATH` in place of the reported one finds no such program, so
    // the case never reads that `PATH` and never starts a program of the host's.
    let mut probe = fixture::codex_probe(&["doctor", "--json"]);
    probe["mode"] = serde_json::json!("/m");
    let daemon = daemon_of(
        &fixture::Shape {
            executable: PROBED_PROGRAM,
            ..fixture::probing(probe)
        },
        &codex(),
        Install::Granted(&[
            PluginCapability::UpstreamAction,
            PluginCapability::ApprovalDecode,
            PluginCapability::ApprovalRespond,
            PluginCapability::LaunchProbe,
        ]),
        None,
    )
    .await;
    let reported = daemon._temp.root().join("probe-reported-bin");
    let other = daemon._temp.root().join("probe-other-bin");
    for directory in [&reported, &other] {
        std::fs::create_dir_all(directory).expect("a directory");
    }
    kr_ipc::testing::place_script(
        &reported.join(PROBED_PROGRAM),
        "#!/bin/sh\nprintf '%s' '{\"m\":\"elevated\"}'\nexit 1\n",
    );
    let search_path = daemon.controller.catalogue().search_path();
    let probe_of = |result: &kr_protocol::hostinfo::HostDoctorResult| {
        result
            .launch_probes
            .iter()
            .find(|report| report.plugin_id == "kalareach/codex")
            .expect("the probe is reported")
            .clone()
    };

    search_path
        .report_at(&[reported.display().to_string()], std::time::Instant::now())
        .expect("a report within the bounds is kept");
    let named = probe_of(&doctor(&daemon).await);
    assert!(
        named
            .executable
            .0
            .as_deref()
            .is_some_and(|path| path.ends_with(&format!("probe-reported-bin/{PROBED_PROGRAM}"))),
        "the probe runs the program in the reported directory: {named:?}"
    );
    // The daemon walks the folders above the program as this host's own user, up to the real root,
    // and the walk has no parameter here: on a host whose temporary folder any account can write it
    // does not vouch for the case's folder, and the probe is not read. What holds on every host:
    // the probe either read the mode the program printed or read none and says why.
    match named.state {
        LaunchProbeState::Read => {
            assert_eq!(named.mode.0.as_deref(), Some("elevated"), "{named:?}");
        }
        LaunchProbeState::NotRead => {
            assert_eq!(named.mode.0, None, "{named:?}");
            assert!(named.reason.0.is_some(), "no reason is given: {named:?}");
        }
        other => panic!("the probe came to {other:?}: {named:?}"),
    }

    search_path
        .report_at(&[other.display().to_string()], std::time::Instant::now())
        .expect("a report within the bounds is kept");
    let none = probe_of(&doctor(&daemon).await);
    assert_eq!(
        none.state,
        LaunchProbeState::NoExecutable,
        "a program in a directory the report does not hold is not run: {none:?}"
    );
    assert_eq!(none.executable.0, None, "{none:?}");
}

/// The list of agent programs, as the owner's own terminal reads it.
async fn agent_programs(
    daemon: &Daemon,
) -> kr_protocol::agent_programs::HostAgentProgramsListResult {
    let mut client = LocalClient::connect(&daemon.client_endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    client
        .request(
            Method::HostAgentProgramsList,
            &kr_protocol::agent_programs::HostAgentProgramsListParams {},
        )
        .await
        .expect("reaches the daemon")
        .expect("the list")
        .to_typed()
        .expect("the list decodes")
}

/// What the list of agent programs answers one call: the list, or the code it was refused under.
async fn agent_programs_reply(
    endpoint: kr_ipc::paths::Endpoint,
) -> Result<kr_protocol::agent_programs::HostAgentProgramsListResult, ErrorCode> {
    let mut client = LocalClient::connect(&endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    client
        .request(
            Method::HostAgentProgramsList,
            &kr_protocol::agent_programs::HostAgentProgramsListParams {},
        )
        .await
        .expect("reaches the daemon")
        .map(|answer| answer.to_typed().expect("the list decodes"))
        .map_err(|error| error.code)
}

/// KR-REQ-07.45: one look for agent programs runs at a time. While one is held on its blocking
/// thread, a second call is refused under the retryable code a busy catalogue gives, and once the
/// first has ended a third is served.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_07_45_a_second_look_for_agent_programs_is_refused_while_the_first_is_held() {
    use std::sync::atomic::{AtomicBool, Ordering};

    use kr_controller::catalogue::TestingPoint;

    let daemon = daemon(None).await;
    let (release, released) = std::sync::mpsc::channel::<()>();
    let (reached, at_the_look) = std::sync::mpsc::channel::<()>();
    let (released, reached) = (
        std::sync::Mutex::new(released),
        std::sync::Mutex::new(reached),
    );
    let held = AtomicBool::new(false);
    // Only the first look is held.
    daemon
        .controller
        .catalogue()
        .at_testing_point(move |point| {
            if point == TestingPoint::Look && !held.swap(true, Ordering::SeqCst) {
                let _ = reached
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .send(());
                let _ = released
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .recv_timeout(Duration::from_secs(60));
            }
        });

    let first = tokio::spawn(agent_programs_reply(daemon.client_endpoint.clone()));
    tokio::task::spawn_blocking(move || at_the_look.recv_timeout(Duration::from_secs(30)))
        .await
        .expect("the wait ends")
        .expect("the first look reached its thread");

    let second = agent_programs_reply(daemon.client_endpoint.clone()).await;
    assert_eq!(
        second.map(|_| ()),
        Err(ErrorCode::ResourceUnavailable),
        "a second look ran while the first was held"
    );

    release.send(()).expect("the first look is let go");
    first
        .await
        .expect("the first call ends")
        .expect("the first look is served once it is let go");
    let third = agent_programs_reply(daemon.client_endpoint.clone()).await;
    assert!(
        third.is_ok(),
        "a look after the first ended is refused: {third:?}"
    );
}

/// What a daemon whose package is installed and granted its integration holds.
const INTEGRATION_GRANT: &[PluginCapability] = &[
    PluginCapability::UpstreamAction,
    PluginCapability::ApprovalDecode,
    PluginCapability::ApprovalRespond,
    PluginCapability::CommandIntegrationLaunch,
];

fn discovery_packages() -> Vec<(fixture::Shape, PluginId)> {
    let mut packages = vec![(fixture::Shape::codex_backend_answering(), codex())];
    let bundle = kr_plugin_catalogue::SeedBundle::embedded().expect("the bundled generation");
    if bundle
        .packages()
        .iter()
        .any(|held| held.plugin_id == gemini())
    {
        packages.push((fixture::Shape::gemini_cli(&[]), gemini()));
    }
    packages
}

/// KR-REQ-07.45: the list of agent programs says each thing that stands of an installed package in a
/// member of its own: that it is installed and enabled, what the admissions say of it, whether the
/// grant its command integration needs is held, and what the integration comes to. A package the
/// seed installed holds no grant, so its integration is not granted whether or not the
/// configuration names it; a package granted its integration is off where the configuration leaves
/// it out and on where it turns it on.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_07_45_the_list_of_agent_programs_says_the_grant_and_the_integration_of_an_installed_package_apart()
 {
    use kr_protocol::agent_programs::{AgentAdmission, ProgramLookup};
    use kr_protocol::hostinfo::CommandIntegrationState;

    for (shape, id) in discovery_packages() {
        let configured = [id.as_str()];
        for (what, how, enabled, grant_held, state) in [
            (
                "seeded with no grant",
                Install::Seeded,
                Some(&configured[..]),
                false,
                CommandIntegrationState::NotGranted,
            ),
            (
                "granted and left off by the configuration",
                Install::Granted(INTEGRATION_GRANT),
                None,
                true,
                CommandIntegrationState::Off,
            ),
            (
                "granted and turned on by the configuration",
                Install::Granted(INTEGRATION_GRANT),
                Some(&configured[..]),
                true,
                CommandIntegrationState::On,
            ),
        ] {
            let daemon = daemon_of(&shape, &id, how, enabled).await;
            let answer = agent_programs(&daemon).await;
            let package = answer
                .packages
                .iter()
                .find(|package| package.plugin_id == id)
                .unwrap_or_else(|| panic!("{what}: the package is listed: {answer:?}"));
            assert!(package.installed && package.enabled, "{what}: {package:?}");
            assert_eq!(
                package.admission.0,
                Some(AgentAdmission::Admitted),
                "{what}: {package:?}"
            );
            assert_eq!(
                package.integration_grant_held, grant_held,
                "{what}: {package:?}"
            );
            assert_eq!(package.integration, state, "{what}: {package:?}");
            assert_eq!(
                answer.search_path.0, None,
                "{what}: no search path was reported: {answer:?}"
            );
            // With none reported the host cannot say a program is not there: the daemon's own search
            // path may find one, and otherwise the look is unknown.
            assert_ne!(
                package.program,
                ProgramLookup::NotFound,
                "{what}: {package:?}"
            );

            // The release this build carries of the package, which is not the installed one.
            let bundle =
                kr_plugin_catalogue::SeedBundle::embedded().expect("the bundled generation");
            let held = bundle
                .packages()
                .iter()
                .find(|held| held.plugin_id == id)
                .expect("the bundled generation holds the package");
            assert!(package.in_this_build, "{what}: {package:?}");
            assert_eq!(
                package.build_catalogue_id.0.as_deref(),
                Some(kr_plugin_catalogue::seed::OFFICIAL),
                "{what}: {package:?}"
            );
            assert_eq!(
                package.build_version.0,
                Some(held.version.to_string()),
                "{what}: {package:?}"
            );
            assert_eq!(
                package.build_package_digest.0,
                Some(held.manifest.digest.to_string()),
                "{what}: {package:?}"
            );

            // A search path that names a folder with no program in it: now the package is not found.
            let empty = daemon._temp.root().join("no-agent-programs-here");
            std::fs::create_dir_all(&empty).expect("a directory");
            daemon
                .controller
                .catalogue()
                .search_path()
                .report_at(&[empty.display().to_string()], std::time::Instant::now())
                .expect("a report within the bounds is kept");
            let reported = agent_programs(&daemon).await;
            let package = reported
                .packages
                .iter()
                .find(|package| package.plugin_id == id)
                .unwrap_or_else(|| panic!("{what}: the package is listed: {reported:?}"));
            assert!(reported.search_path.0.is_some(), "{what}: {reported:?}");
            assert_eq!(
                package.program,
                ProgramLookup::NotFound,
                "{what}: {package:?}"
            );
        }
    }
}

/// KR-REQ-07.45: the list holds the installations of this daemon's own environment. A package that
/// the catalogue holds installed, enabled and granted in another environment is not installed here:
/// its row is the build's release of it, with no installation, no grant and no state of one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_07_45_the_list_of_agent_programs_holds_only_the_installations_of_this_environment()
{
    use kr_protocol::hostinfo::CommandIntegrationState;

    for (shape, id) in discovery_packages() {
        let configured = [id.as_str()];
        let daemon = daemon_of(
            &shape,
            &id,
            Install::GrantedElsewhere(INTEGRATION_GRANT),
            Some(&configured[..]),
        )
        .await;
        let answer = agent_programs(&daemon).await;
        let package = answer
            .packages
            .iter()
            .find(|package| package.plugin_id == id)
            .unwrap_or_else(|| panic!("the package is listed: {answer:?}"));
        assert!(
            !package.installed && !package.enabled && package.in_this_build,
            "an installation of another environment is listed as this one's: {package:?}"
        );
        assert!(!package.integration_grant_held, "{package:?}");
        assert_eq!(
            package.integration,
            CommandIntegrationState::NotInstalled,
            "{package:?}"
        );
    }
}

/// The revision of the configuration document that this daemon's registry records as accepted.
fn accepted_revision(daemon: &Daemon) -> u64 {
    let environment = daemon._temp.environment();
    kr_controller::registry::Registry::open(
        environment.registry_database(),
        environment.environment_id(),
    )
    .expect("the registry of the daemon")
    .accepted_configuration()
    .expect("the accepted record")
    .revision
}

/// KR-REQ-07.45: the list of agent programs reads what is in force and puts nothing into force. A
/// configuration document edited by hand since the daemon accepted its own is not accepted by a
/// list: the integration still reads as the document in force says, and the revision that the
/// registry records as accepted is the one it was.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_07_45_the_list_of_agent_programs_puts_no_edited_document_into_force() {
    use kr_protocol::hostinfo::CommandIntegrationState;
    use kr_protocol::hostinfo::configuration::{ConfigurationDocument, contents, document_path};

    let daemon = daemon_of(
        &fixture::Shape::gemini_cli(&[]),
        &gemini(),
        Install::Granted(INTEGRATION_GRANT),
        Some(&["kalareach/gemini-cli"][..]),
    )
    .await;
    let accepted = accepted_revision(&daemon);

    // Edited by hand under a revision of its own, to leave the integration out.
    let environment = daemon._temp.environment();
    let mut edited = ConfigurationDocument::empty();
    edited.revision = accepted + 7;
    edited.preferences.command_integrations = Nullable::some(Vec::new());
    std::fs::write(
        document_path(
            environment.state_dir(),
            environment.state_root(),
            daemon.environment_id,
        ),
        contents(&edited),
    )
    .expect("the document is edited");

    let answer = agent_programs(&daemon).await;
    let package = answer
        .packages
        .iter()
        .find(|package| package.plugin_id == gemini())
        .unwrap_or_else(|| panic!("the package is listed: {answer:?}"));
    assert_eq!(
        package.integration,
        CommandIntegrationState::On,
        "the list put the edited document into force: {package:?}"
    );
    assert_eq!(
        accepted_revision(&daemon),
        accepted,
        "the list recorded the edited document as accepted"
    );
}

/// KR-REQ-07.45: the list looks for an installed package by the rules of the release the
/// installation holds, whatever the admissions say of it. An installation that is left disabled and
/// whose own rule names `own-rules-gemini` is not found by a program called `gemini`, which the
/// compiled release's rule names, standing in a reported directory; and where the installation's
/// stored manifest is gone the look is unknown, and the compiled release's rule is not used in its
/// place.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_07_45_the_list_of_agent_programs_looks_for_an_installed_release_by_its_own_rules() {
    use kr_protocol::agent_programs::{AgentProgram, ProgramLookup};

    // The package contract has the integration's command be the executable name of one of the
    // package's rules, so the package's one rule and its integration's command change together.
    let mut shape = fixture::Shape {
        executable: "own-rules-gemini",
        ..fixture::Shape::gemini_cli(&[])
    };
    shape
        .integration
        .as_mut()
        .expect("the shape declares an integration")["command"] =
        serde_json::json!(shape.executable);
    let daemon = daemon_of(
        &shape,
        &gemini(),
        Install::GrantedLeftDisabled(INTEGRATION_GRANT),
        None,
    )
    .await;
    let reported = daemon._temp.root().join("own-rules-bin");
    std::fs::create_dir_all(&reported).expect("a directory");
    kr_ipc::testing::place_script(&reported.join("gemini"), "#!/bin/sh\nexit 0\n");
    daemon
        .controller
        .catalogue()
        .search_path()
        .report_at(&[reported.display().to_string()], std::time::Instant::now())
        .expect("a report within the bounds is kept");
    let row_of =
        |answer: kr_protocol::agent_programs::HostAgentProgramsListResult| -> AgentProgram {
            let mut rows: Vec<AgentProgram> = answer
                .packages
                .into_iter()
                .filter(|package| package.plugin_id == gemini())
                .collect();
            assert_eq!(rows.len(), 1, "one row stands for the package: {rows:?}");
            rows.remove(0)
        };

    let own = row_of(agent_programs(&daemon).await);
    assert!(
        own.installed && !own.enabled,
        "the installation stands and is disabled: {own:?}"
    );
    assert_eq!(
        own.program,
        ProgramLookup::NotFound,
        "the program that only the compiled release's rule names was taken for the installed one: {own:?}"
    );

    // The installation's stored manifest is gone: its rules cannot be read.
    {
        let catalogue = daemon.controller.catalogue().catalogue().lock().await;
        let installation = catalogue
            .installation(daemon.environment_id, &gemini())
            .expect("the record is readable")
            .expect("the package is installed");
        let manifest = catalogue
            .store_of(&installation)
            .package_dir(installation.package_digest)
            .join(kr_plugin_sdk::package::MANIFEST_FILE);
        std::fs::remove_file(&manifest).expect("the stored manifest is removed");
    }
    let unread = row_of(agent_programs(&daemon).await);
    assert!(unread.installed, "{unread:?}");
    assert_eq!(
        unread.program,
        ProgramLookup::Unknown,
        "the compiled release's rules were used for an installation whose own cannot be read: {unread:?}"
    );
}

/// One long flag: an owner is shown what the integration does whole, and that is at most
/// `MAX_STATEMENT_CHARS` characters, the flag and the rest of the statement together, so a flag
/// this long takes most of it.
fn largest_flags() -> Vec<String> {
    vec![format!(
        "--{}",
        "x".repeat(kr_plugin_sdk::integration::MAX_STATEMENT_CHARS - 400)
    )]
}

/// KR-REQ-12.07: a session whose integrations its launch specification cannot carry beside the
/// person's own create request is launched without them rather than not at all, and the doctor's
/// catalogue check names the session and every integration it was launched without.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_12_07_a_launch_without_room_for_an_integration_is_named_for_the_doctor() {
    // The create request below takes the whole control frame but about two kilobytes, which an
    // integration with a flag of the length used here (about four kilobytes with its rest) does
    // not fit in.
    const FILLERS: usize = 255;
    const LAST_FILLER: usize = 19_000;
    let flags = largest_flags();
    let flags: Vec<&str> = flags.iter().map(String::as_str).collect();
    let daemon = daemon_declaring(Some(&["kalareach/gemini-cli"]), &flags).await;
    let mut request = create(daemon.environment_id, LaunchProfile::default());
    // A session whose creator sends its environment is one its creator is shown.
    request.presentation = Presentation::Attach;
    request.environment_snapshot = (0..FILLERS)
        .map(|index| kr_protocol::session::EnvironmentVariable {
            name: format!("FILLER_{index}"),
            value: "x".repeat(4_000),
        })
        .collect();
    request
        .environment_snapshot
        .push(kr_protocol::session::EnvironmentVariable {
            name: "FILLER_LAST".to_owned(),
            value: "x".repeat(LAST_FILLER),
        });
    let specification = launched_from(&daemon, request).await;
    assert!(
        specification
            .create
            .launch_profile
            .command_integrations
            .is_empty(),
        "the integration did not fit"
    );
    let warnings = daemon.controller.catalogue_warnings().await;
    assert!(
        warnings.iter().any(|warning| {
            warning.contains(&specification.session_id.to_string())
                && warning.contains("kalareach/gemini-cli")
        }),
        "{warnings:?}"
    );
}

/// KR-REQ-12.07: the owner is asked to confirm a release that declares a command integration
/// against the host's exact reading of it, taken from the release's signed manifest: the command,
/// every flag the host adds and the application server's whole argument vector, with the words
/// that say when the declaration applies. The digest the owner's device checks covers it. The
/// control is a grant that does not hold the integration, which has no such reading and a digest
/// of its own.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_12_07_the_owner_confirms_an_integration_with_its_servers_arguments_in_view() {
    use kr_protocol::catalogue::PluginInstallParams;
    use kr_protocol::confirmation::{
        COMMAND_INTEGRATION_NOTICE, ConfirmationDisplay, ConfirmationSubject,
        INTEGRATION_STATEMENT_LABEL, PluginInstallPlan, install_notices,
    };
    let daemon = daemon_of(
        &fixture::Shape::codex_backend(),
        &codex(),
        Install::Granted(&[PluginCapability::CommandIntegrationLaunch]),
        None,
    )
    .await;
    let resolve = |grant: &[&str]| {
        let daemon = &daemon;
        let subject = ConfirmationSubject::PluginInstall(Box::new(PluginInstallParams {
            environment_id: daemon.environment_id,
            catalogue_id: "development".to_owned(),
            plugin_id: codex(),
            version: "0.3.0".to_owned(),
            package_digest: daemon.package_digest.clone(),
            grant: grant.iter().map(|name| (*name).to_owned()).collect(),
            owner_confirmation: Nullable::null(),
        }));
        async move {
            daemon
                .controller
                .catalogue()
                .resolve_confirmation(&subject)
                .await
                .expect("the daemon describes the installation")
        }
    };

    let launch = resolve(&["command_integration.launch"]).await;
    let ConfirmationDisplay::PluginInstall {
        grant,
        grant_statement,
        ..
    } = &launch.display
    else {
        panic!("an installation is shown as one: {:?}", launch.display);
    };
    let statement = grant_statement
        .0
        .as_deref()
        .expect("the owner is shown what the integration does");
    let own_words =
        "Starts the Codex app server as the session's backend and points the terminal at it.";
    assert!(
        statement.starts_with(&format!("{own_words} {INTEGRATION_STATEMENT_LABEL}")),
        "the integration's own words are the publisher's, and the host's reading follows its \
         label: {statement}"
    );
    for shown in [
        "\"codex\"",
        "\"--remote\" \"{gateway}\"",
        "\"app-server\" \"--listen\" \"stdio://\"",
        "\"resume\" or \"fork\"",
        "any other invocation runs as typed",
    ] {
        assert!(statement.contains(shown), "{shown}: {statement}");
    }
    assert_eq!(install_notices(grant), [COMMAND_INTEGRATION_NOTICE]);
    assert_eq!(
        COMMAND_INTEGRATION_NOTICE,
        "This package changes how a command you run in a KalaReach session starts, with the \
         arguments and environment variables it declares. The publisher's own words, if it \
         gives any, come before the host's exact reading.",
        "the notice of a release that declares an integration"
    );
    // The device builds the digest from what it is shown, and it is the one the host asks to be
    // confirmed.
    let shown = PluginInstallPlan::of_display(&launch.display).expect("a display of a plan");
    assert_eq!(shown.action_digest().expect("a digest"), launch.digest);

    let bare = resolve(&[]).await;
    let ConfirmationDisplay::PluginInstall {
        grant_statement, ..
    } = &bare.display
    else {
        panic!("an installation is shown as one: {:?}", bare.display);
    };
    assert_eq!(
        grant_statement.0, None,
        "no integration is granted, none is read"
    );
    assert_ne!(bare.digest, launch.digest);
}
