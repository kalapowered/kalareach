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
use kr_protocol::envelope::{ActionTarget, ControlFrame, ParamsValue};
use kr_protocol::error::{ErrorCode, ProtocolError};
use kr_protocol::hello::PROTOCOL_VERSION;
use kr_protocol::identity::WorkerProfile;
use kr_protocol::ids::{ActionId, BuildId, EnvironmentId, PluginId, SessionEpoch};
use kr_protocol::local::LocalClientKind;
use kr_protocol::method::Method;
use kr_protocol::scalars::Nullable;
use kr_protocol::session::{
    CommandIntegration, LaunchProfile, Presentation, SessionCreateParams, ShellMode,
};
use kr_protocol::worker::WorkerLaunchSpec;
use kr_worker::broker::connectors::fixture;

/// The catalogue's own builder of signed generations.
#[allow(dead_code)]
#[path = "../../kr-plugin-catalogue/tests/support/mod.rs"]
mod generations;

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
    _generation_home: tempfile::TempDir,
    client_endpoint: kr_ipc::paths::Endpoint,
    rendezvous_endpoint: kr_ipc::paths::Endpoint,
    environment_id: EnvironmentId,
    launches: std::sync::mpsc::Receiver<WorkerLaunch>,
    controller: Arc<Controller>,
    /// The hash of the installed package's manifest, as the signed index pins it.
    package_digest: String,
    // Declared last: the directory is removed after every field above has let go of its files.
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
        &[
            PluginCapability::UpstreamAction,
            PluginCapability::ApprovalDecode,
            PluginCapability::ApprovalRespond,
            PluginCapability::CommandIntegrationLaunch,
        ],
        enabled,
    )
    .await
}

/// Starts a daemon whose environment has the package of `shape` installed, enabled and granted
/// `grant`, with its configuration turning on the command integrations of `enabled`.
async fn daemon_of(
    shape: &fixture::Shape,
    plugin: &PluginId,
    grant: &[PluginCapability],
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

    // Enrolled, synchronised and installed with every capability it asks for, the integration's
    // among them, on the owner's confirmation of this exact installation.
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
            environment_id,
            plugin,
            &version,
            digest,
            InstallationGrant::with(grant.iter().copied()),
            None,
            &mut Change::new(&Owner::confirming()),
        )
        .await
        .expect("installed");
    catalogue
        .set_enabled(environment_id, plugin, true)
        .await
        .expect("enabled");
    drop(catalogue);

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
    Daemon {
        _temp: temp,
        _generation_home: generation_home,
        client_endpoint,
        rendezvous_endpoint,
        environment_id,
        launches,
        controller,
        package_digest: digest.to_string(),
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
    let (creating, _session_id, mut reader, _writer) = claimed_from(daemon, request).await;
    let specification: ControlFrame = tokio::time::timeout(PATIENCE, reader.read_message())
        .await
        .expect("the daemon answers in time")
        .expect("the daemon answers");
    let ControlFrame::LaunchSpec(specification) = specification else {
        panic!("the daemon sends a launch specification: {specification:?}");
    };
    // This process is not going on to run a session, so the create is not waited for.
    creating.abort();
    *specification
}

/// Creates a session through the daemon from `request` and makes the startup claim of the worker
/// it asks for, as this process: the answer to the claim is left to the caller. Returns the
/// create's task, the session, and the two halves of the worker's connection.
async fn claimed_from(
    daemon: &Daemon,
    request: SessionCreateParams,
) -> (
    tokio::task::JoinHandle<Result<ParamsValue, ProtocolError>>,
    kr_protocol::ids::SessionId,
    kr_ipc::framed::FrameReader,
    kr_ipc::framed::FrameWriter,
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
                .unwrap_or_else(|error| {
                    Err(ProtocolError::new(
                        ErrorCode::OutcomeUnknown,
                        format!("the daemon did not answer: {error}"),
                    ))
                })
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
    (creating, launch.session_id, reader, writer)
}

/// KR-REQ-12.07: a launch specification that does not fit one control frame even without its
/// integrations is refused, and the refusal names no integration: the notes that say a session was
/// launched without some are posted for a session that was launched, and this one was not. The
/// controls are launches of the same daemon that fit: the configuration turns an integration on
/// for them, and a package read that times out gives its note.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_12_07_a_refused_specification_posts_no_note_of_the_integrations_it_left_out() {
    let flags = largest_flags();
    let flags: Vec<&str> = flags.iter().map(String::as_str).collect();
    let daemon = daemon_declaring(Some(&["kalareach/gemini-cli"]), &flags).await;
    let note_of_a_read_that_timed_out = "could not be read from its admissions in time";

    // Two refused launches come first, so that a note a refusal posts is not the same as the last
    // one posted and left out as a repeat: in the first the integration is turned on and is left
    // out by the fit, and in the second the package read times out and the specification has none.
    for read_times_out in [false, true] {
        if read_times_out {
            daemon.controller.time_out_the_next_package_read();
        }
        daemon.controller.pad_the_next_specification(2 << 20);
        let (creating, session_id, mut reader, _writer) = claimed_from(
            &daemon,
            create(daemon.environment_id, LaunchProfile::default()),
        )
        .await;
        let answered = tokio::time::timeout(PATIENCE, reader.read_message::<ControlFrame>())
            .await
            .expect("the daemon answers in time");
        assert!(
            answered.is_err(),
            "the worker is sent no specification: {answered:?}"
        );
        let told = tokio::time::timeout(PATIENCE, creating)
            .await
            .expect("the create is told in time")
            .expect("the create's task ends")
            .expect_err("the create is told its launch was refused");
        assert_eq!(told.code, ErrorCode::ResourceUnavailable, "{told:?}");
        let warnings = daemon.controller.catalogue_warnings().await;
        assert!(
            warnings
                .iter()
                .all(|warning| !warning.contains(&session_id.to_string())),
            "no integration is named for a refused session: {warnings:?}"
        );
        assert!(
            warnings
                .iter()
                .all(|warning| !warning.contains(note_of_a_read_that_timed_out)),
            "the read's note is not posted for a refused session: {warnings:?}"
        );
    }

    // The controls: the configuration turns an integration on for a session that is launched, and
    // a package read that times out is named for the doctor.
    let specification = launched(&daemon).await;
    assert!(
        !specification
            .create
            .launch_profile
            .command_integrations
            .is_empty(),
        "the configuration turns an integration on for this session"
    );
    daemon.controller.time_out_the_next_package_read();
    let specification = launched(&daemon).await;
    let warnings = daemon.controller.catalogue_warnings().await;
    assert!(
        warnings
            .iter()
            .any(|warning| warning.contains(note_of_a_read_that_timed_out)),
        "a session whose read timed out is named for the doctor: {warnings:?}, for {}",
        specification.session_id
    );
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
        &[PluginCapability::CommandIntegrationLaunch],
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
