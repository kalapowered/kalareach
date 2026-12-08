//! The whole network path, with real processes and a real connection.
//!
//! A control daemon on the network, a worker it started, a real shell in a real pseudo-terminal,
//! and a device that pairs over iroh and then does what a device does: attaches, subscribes to the
//! session's output from a cursor, takes the input lease, types, loses its connection, reconnects
//! and resumes from where its content had reached. Then the two things that must hold when
//! authority changes underneath it: a revoked device is fenced before it is served again, and the
//! remote path ending takes neither the worker nor a local attachment with it.
//!
//! Every path here is on the internal disk: the worker is copied there before it is started, and
//! the host gives it a working directory of its own there rather than letting it inherit this
//! process's. A process a service manager launches is its own identity to the operating system,
//! and one that reaches a removable volume asks the person sitting at the machine for permission;
//! a test suite must never do that, so every create checks what the kernel actually gave the
//! process it started.
//!
//! The session this drives is a POSIX shell in a pseudo-terminal, signalled by process group and
//! read from the process table on Unix. On Windows the daemon starts each worker through the
//! environment's scheduled task, as the shipping daemon does, and the shell is the POSIX shell Git
//! for Windows installs; the cases that read a process's working directory or signal a group are
//! Unix cases.

#[allow(dead_code)]
#[path = "net_support/pairing.rs"]
mod pairing_calls;
#[allow(dead_code)]
#[path = "net_support/typing.rs"]
mod typing;

use typing::Typing;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::time::Duration;

use iroh::{Endpoint, EndpointAddr};
use kr_client::cursors::{Restoration, RestorationStep};
use kr_client::ipc::IpcTransport;
use kr_client::session::Session;
use kr_controller::registry::Registry;
use kr_controller::service::net::devices::DeviceRecord;
use kr_controller::service::net::{self, Network, NetworkSetup};
use kr_controller::service::{Clocks, Controller, ControllerSetup, WallClock};
#[cfg(not(windows))]
use kr_controller::supervision::DetachedSupervisor;
use kr_crypto::connect::PairedPeer;
use kr_crypto::keys::DeviceKeys;
use kr_crypto::store::{MemoryStore, StoreSelection, open_store_in};
use kr_ipc::client::LocalClient;
use kr_ipc::endpoint::Listener;
use kr_ipc::testing::started_environment::StartedEnvironment;
use kr_ipc::verify::ControllerIdentity;
use kr_pairing::direct::CandidateIdentity;
use kr_protocol::attachment::{
    AttachMode, AttachmentCapability, SessionAttachParams, SessionAttachResult,
};
use kr_protocol::confirmation::ConfirmationSubject;
use kr_protocol::envelope::{ActionTarget, ParamsValue};
use kr_protocol::error::ErrorCode;
use kr_protocol::grant::{
    EnvironmentSelector, GrantExpiry, HistoryScope, OrganisationRequirement, SessionSelector,
};
use kr_protocol::hostinfo::configuration::Change;
use kr_protocol::ids::{
    ActionId, AttachmentId, BuildId, DeviceId, DeviceKeyRevision, EnvironmentId, SessionId,
    StreamId,
};
use kr_protocol::input::{
    InputAcquireParams, InputAcquireResult, InputContent, InputWriteParams, InputWriteResult,
};
use kr_protocol::invitation::InviteGrantKind;
use kr_protocol::local::LocalClientKind;
use kr_protocol::method::Method;
use kr_protocol::organisation::{
    MembershipPresentParams, MembershipPresentResult, OrganisationEnrolParams,
    OrganisationEnrolResult,
};
use kr_protocol::pairing::{DeviceName, DevicePlatform, ProposedGrant};
use kr_protocol::preauth::{PairStatusParams, PairStatusResult};
use kr_protocol::recovery::{EventStream, EventsSubscribeResult, OutputEvent};
use kr_protocol::rights::ActionRight;
use kr_protocol::scalars::{CanonicalSet, DurationMs, Nullable, U64, Uuid};
use kr_protocol::session::{
    Presentation, SessionCloseParams, SessionCreateParams, SessionCreateResult, SessionReadParams,
    SessionReadResult, SessionState, ShellMode,
};
use kr_transport::clock::ManualClock;
use kr_transport::config::EndpointConfig;
use kr_transport::handshake::LocalIdentity;

mod organisation_support;
mod teardown;

/// How long a test waits for something the machine has to do before it calls it a failure.
const PATIENCE: Duration = Duration::from_secs(30);

/// Runs one whole step inside [`PATIENCE`], and fails the case naming the step when the bound runs
/// out. A request to the host or the worker has no timer of its own, so a step that is a request
/// goes through here: a peer that holds its connection open and never answers would otherwise hold
/// the case for good.
async fn within_patience<T>(step: &str, work: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(PATIENCE, work)
        .await
        .unwrap_or_else(|_| panic!("waited {PATIENCE:?} for {step}"))
}

/// What the shell prints when it has actually run what was typed.
///
/// The command's own text does not contain it, so a terminal that merely echoed the keystrokes
/// cannot satisfy an assertion about it: what passes is the shell having executed the command.
const MARKER: &str = "kalareach-ran";

/// The command that produces it.
const MARKER_COMMAND: &str = "printf 'kala%s-ran\n' reach\n";

/// What a second command prints, and the command that prints it.
///
/// The resume below is only worth checking from a position the session actually reached, and a
/// client that has applied nothing but the *first* chunk of a stream holds position zero honestly.
/// So something is produced, waited for and applied before the position that travels is taken: the
/// first command's bytes are then behind the second command's chunk, and the cursor the client
/// carries is a resume rather than a restart.
///
/// What this replaced was an accident of the host. On the machine this suite was written on,
/// `/bin/sh` printed a diagnostic of its own before any device subscribed, so the subscription
/// opened above zero and every later chunk began above zero with it; on the build box the same
/// `/bin/sh` printed nothing, the subscription opened at zero, and the one chunk that carried the
/// marker began there too. Whatever a host's shell says at startup, the position below is now one
/// this test put there.
const SECOND_MARKER: &str = "kalareach-again";

/// The command that produces it.
const SECOND_MARKER_COMMAND: &str = "printf 'kala%s-again\n' reach\n";

/// What a third command prints, and the command that prints it.
const THIRD_MARKER: &str = "kalareach-lastly";

/// The command that produces it.
const THIRD_MARKER_COMMAND: &str = "printf 'kala%s-lastly\n' reach\n";

/// The last word a session writes, and the command that writes it.
///
/// Nothing follows it. The word has no newline, and the command ends by replacing the shell with
/// `cat`, which writes nothing until it is given input. A shell that is still there may print
/// something between two commands even when it has no prompt (a switch of the terminal's mode, for
/// one), and that would be a later frame for a device that had read the word. With the shell gone
/// there is none, so a device that has read the word has read everything the session produced and
/// the subscription is quiet from then on. That is the Unix form, in which the process replaces the
/// shell in place; a Windows pseudo-console writes sequences of its own, and the case is not run
/// there.
const SETTLED: &str = "kalareach-settled";

/// The command that produces it.
const SETTLED_COMMAND: &str = "printf 'kala%s-settled' reach; exec cat\n";

/// Output the session writes before a device is paired, and what is typed to write it. Its marker
/// never appears in the command's own echo.
const BEFORE_MARKER: &str = "kalareach-before";
const BEFORE_COMMAND: &str = "printf 'kala%s-before\n' reach\n";

/// Output the session writes after the pairing, and what is typed to write it.
const AFTER_MARKER: &str = "kalareach-after";
const AFTER_COMMAND: &str = "printf 'kala%s-after\n' reach\n";

/// A host tree on the internal disk, with the worker beside it.
struct Host {
    /// The environment's scheduled task, through which a Windows daemon here starts each worker.
    /// Declared after the tree, so it is removed once the tree has ended what was started.
    #[cfg(windows)]
    task: kr_controller::supervision::windows::testing::TestTask,
    worker: PathBuf,
    environment_id: EnvironmentId,
    // Declared last: the directory is removed after every field above has let go of its files.
    /// The host tree, which ends every worker its daemon started before it goes, and is kept
    /// instead when one of them cannot be established as ended.
    temp: teardown::Tree,
}

impl Host {
    /// Builds a host, with a copy of the worker this suite launches beside it.
    ///
    /// The suite starts a real worker process, and the only place a test can look for it is beside
    /// its own binary; a build that has not produced one fails here and says so
    /// ([`worker_program`]).
    fn create() -> Self {
        let worker_build = worker_program();
        let temp = teardown::Tree::create();
        let environment_id = temp.environment_id();
        let worker = temp.root().join("kr-worker");
        // Started once here, where nothing is timed, so the operating system's check of a new
        // executable is not paid inside a create's rendezvous.
        kr_ipc::testing::place_and_start_once(&worker_build, &worker, &["--version"]);
        #[cfg(windows)]
        let task = kr_controller::supervision::windows::testing::TestTask::register(
            &temp.environment(),
            &kr_controller::supervision::windows::testing::built_binary("kr-controller")
                .unwrap_or_else(|missing| panic!("{missing}")),
        )
        .unwrap_or_else(|failure| panic!("the environment's task: {failure}"));
        Self {
            temp,
            #[cfg(windows)]
            task,
            worker,
            environment_id,
        }
    }

    /// The supervisor this host's daemon starts workers through.
    ///
    /// On Windows, the one the shipping daemon chooses: the environment's scheduled task, whose
    /// starter creates each worker outside the jobs a test run holds its daemon in. Elsewhere, a
    /// detached process of the daemon's own.
    fn platform_supervisor(&self) -> Box<dyn kr_controller::supervision::WorkerSupervisor> {
        #[cfg(windows)]
        {
            self.task.product_supervisor(&self.paths())
        }
        #[cfg(not(windows))]
        {
            Box::new(DetachedSupervisor::new())
        }
    }

    fn paths(&self) -> kr_ipc::paths::EnvironmentPaths {
        self.tree().environment()
    }

    fn tree(&self) -> &kr_ipc::testing::TempHost {
        &self.temp
    }

    /// Starts the daemon and puts it on the network with the endpoint configuration given.
    async fn start(&self, endpoint: EndpointConfig, owner: &DeviceKeys) -> RunningDaemon {
        self.start_on(endpoint, owner, None).await
    }

    /// Starts the daemon as [`Self::start`] does, on the clocks a test moves by hand.
    async fn start_on_clocks(
        &self,
        endpoint: EndpointConfig,
        owner: &DeviceKeys,
        clocks: Clocks,
    ) -> RunningDaemon {
        self.start_on(endpoint, owner, Some(clocks)).await
    }

    async fn start_on(
        &self,
        endpoint: EndpointConfig,
        owner: &DeviceKeys,
        clocks: Option<Clocks>,
    ) -> RunningDaemon {
        // The owner device dials from an endpoint configured like the host's own.
        let endpoint_for_owner = endpoint.clone();
        let environment = self.paths();
        let environment_id = self.environment_id;
        let secrets = environment.secrets_dir();
        let setup = ControllerSetup {
            paths: environment.clone(),
            environment_id,
            identity: Box::new(move || {
                let store = open_store_in(&secrets).expect("a secret store");
                Ok(
                    ControllerIdentity::open(store.store.as_ref(), environment_id, false)
                        .expect("an identity"),
                )
            }),
            secret_store: StoreSelection::File,
            boot_identity: kr_ipc::identity::boot_identity().expect("a boot identity"),
            supervisor: self.temp.supervisor(self.platform_supervisor()),
            worker_program: self.worker.clone(),
            build_id: build(),
            release: "0".to_owned(),
            shell_packages: None,
            terminal: Box::new(kr_controller::supervision::NoTerminal),
        };
        let controller = match clocks {
            Some(clocks) => Controller::start_on_clocks(setup, clocks).await,
            None => Controller::start(setup).await,
        }
        .expect("the daemon starts");
        // Its sessions run a login shell: they are given a home inside the tree, not the person's.
        controller
            .set_host_environment(StartedEnvironment::within(self.temp.root()).host_variables());
        let rendezvous = Listener::bind(&environment.rendezvous_endpoint().expect("an endpoint"))
            .expect("binds the rendezvous");
        let clients = Listener::bind(&environment.controller_endpoint().expect("an endpoint"))
            .expect("binds the client endpoint");
        let serving = vec![
            tokio::spawn(Arc::clone(&controller).serve_rendezvous(rendezvous)),
            tokio::spawn(Arc::clone(&controller).serve_clients(clients)),
        ];
        // The network is registered here rather than from the environment, because this test gives
        // the endpoint a configuration of its own. Its device keys live in memory and go with it.
        let network = net::register(
            &controller,
            NetworkSetup {
                settings: kr_controller::service::net::config::NetworkSettings {
                    endpoint,
                    ..kr_controller::service::net::config::NetworkSettings::default()
                },
                secrets: Arc::new(MemoryStore::new()),
                rendezvous: None,
            },
        )
        .await
        .expect("the daemon joins the network");
        let daemon = RunningDaemon {
            controller,
            network,
            serving,
        };
        bootstrap_owner(&daemon, &endpoint_for_owner, owner).await;
        daemon
    }

    async fn client(&self) -> LocalClient {
        LocalClient::connect(
            &self.paths().controller_endpoint().expect("an endpoint"),
            LocalClientKind::Cli,
            build(),
        )
        .await
        .expect("connects to the daemon")
    }
}

/// Returns the worker binary beside this test's own.
///
/// # Panics
///
/// Panics when the build has not produced one. A suite that skipped instead would report a pass
/// for something it never ran, which is worse than a failure: this is why every test here is
/// `#[ignore]`d and run by `scripts/end-to-end.sh`, which builds the worker first.
fn worker_program() -> PathBuf {
    let mut directory = std::env::current_exe().expect("the test binary");
    directory.pop();
    if directory.file_name().is_some_and(|name| name == "deps") {
        directory.pop();
    }
    let worker = directory.join(if cfg!(windows) {
        "kr-worker.exe"
    } else {
        "kr-worker"
    });
    assert!(
        worker.is_file(),
        "this suite launches a worker process and there is none at {}; build it with \
         `cargo build -p kr-worker` or run `scripts/end-to-end.sh`, which does",
        worker.display()
    );
    worker
}

struct RunningDaemon {
    controller: Arc<Controller>,
    network: Network,
    serving: Vec<tokio::task::JoinHandle<kr_controller::Result<()>>>,
}

impl RunningDaemon {
    /// Returns the environment this daemon serves.
    fn environment_id(&self) -> EnvironmentId {
        self.controller.paths().environment_id()
    }

    /// Connects the owner's own client on this daemon's local socket.
    async fn client(&self) -> LocalClient {
        LocalClient::connect(
            &self
                .controller
                .paths()
                .controller_endpoint()
                .expect("an endpoint"),
            LocalClientKind::Cli,
            build(),
        )
        .await
        .expect("connects to the daemon")
    }

    async fn stop(self) {
        for task in &self.serving {
            task.abort();
        }
        for task in self.serving {
            let _ = task.await;
        }
        self.network.shutdown().await;
        drop(self.controller);
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn build() -> BuildId {
    BuildId::new("kr-test/0").expect("a build identifier")
}

fn loopback() -> EndpointConfig {
    EndpointConfig {
        bind_addr: Some("127.0.0.1:0".parse().expect("a loopback address")),
        ..EndpointConfig::default()
    }
}

/// A shell that stays open, so its output is observable and it does not exit. It works in `root`,
/// the host's tree, and has the home folder that tree holds.
fn create_params(environment_id: EnvironmentId, root: &Path) -> SessionCreateParams {
    SessionCreateParams {
        environment_id,
        presentation: Presentation::Attach,
        shell: Nullable::some(kr_worker::testing::posix_shell()),
        shell_mode: ShellMode::NativeCompat,
        cwd: Nullable::some(root.display().to_string()),
        dimensions: Nullable::null(),
        worker_profile: kr_protocol::identity::WorkerProfile::HeadlessUser,
        palette: Nullable::null(),
        environment_snapshot: vec![
            kr_protocol::session::EnvironmentVariable {
                name: "PATH".to_owned(),
                value: "/usr/bin:/bin".to_owned(),
            },
            kr_protocol::session::EnvironmentVariable {
                name: "PS1".to_owned(),
                value: String::new(),
            },
        ]
        .into_iter()
        .chain(StartedEnvironment::within(root).snapshot_home())
        .collect(),
        launch_profile: kr_protocol::session::LaunchProfile::default(),
        terminal: Nullable::null(),
    }
}

async fn create(client: &mut LocalClient, host: &Host) -> SessionCreateResult {
    let created: SessionCreateResult = client
        .mutate(
            Method::SessionCreate,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(host.environment_id),
            &create_params(host.environment_id, host.tree().root()),
        )
        .await
        .expect("the call reaches the daemon")
        .map(|value| value.to_typed().expect("decodes"))
        .unwrap_or_else(|error| panic!("the create failed: {error}"));
    runs_where_the_host_put_it(host, created.session.session_id);
    created
}

/// Returns the working directory the operating system gave a running process.
///
/// Read from the process table rather than from anything this test arranged: what is being checked
/// is what the process actually got, and a launch that quietly inherited a directory looks exactly
/// like one that was given the right one until the kernel is asked. Linux and macOS answer that for
/// another process, and a refusal to answer fails here. Windows is not asked: the check is about a
/// removable volume a worker must not hold open, which the Windows hosts do not have.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn working_directory_of(pid: u32) -> PathBuf {
    #[cfg(target_os = "linux")]
    {
        std::fs::read_link(format!("/proc/{pid}/cwd")).unwrap_or_else(|error| {
            panic!("the working directory of process {pid} could not be read: {error}")
        })
    }
    #[cfg(target_os = "macos")]
    {
        let output = std::process::Command::new("/usr/sbin/lsof")
            .args(["-a", "-d", "cwd", "-p", &pid.to_string(), "-Fn"])
            .output()
            .unwrap_or_else(|error| panic!("the process table could not be read: {error}"));
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .find_map(|line| line.strip_prefix('n').map(PathBuf::from))
            .unwrap_or_else(|| {
                panic!("the process table named no working directory for process {pid}")
            })
    }
}

/// Asserts that the worker this host started runs in the directory the host gave it.
///
/// A worker is deliberately not a child of the process that asked for it, so it inherits nothing
/// worth having: a directory inherited from the daemon belongs to whoever started the daemon, and
/// on this machine that is a build tree on a removable volume. A process holding one open is a
/// volume the person at the machine cannot eject and, on macOS, a permission prompt for every
/// rebuilt binary.
fn runs_where_the_host_put_it(host: &Host, session_id: SessionId) {
    let registry = Registry::open(host.paths().registry_database(), host.environment_id)
        .expect("opens the registry");
    let worker = registry
        .workers()
        .expect("reads the worker records")
        .into_iter()
        .find(|worker| worker.session_id == session_id)
        .expect("the created session has a worker record");
    let pid = u32::try_from(worker.process_identity.pid.get()).expect("a process identifier");
    let expected = std::fs::canonicalize(host.paths().worker_dir(session_id))
        .expect("the worker's own directory exists");
    // Checked whatever the process table can be asked: the directory the host configured and the
    // binary it started are both outside the workspace, which may be on a removable volume.
    let workspace = workspace_root();
    assert!(
        !expected.starts_with(&workspace),
        "no process this suite starts has a working directory inside the workspace: {}",
        expected.display()
    );
    assert!(
        !host.worker.starts_with(&workspace),
        "and the binary it started is not inside it either: {}",
        host.worker.display()
    );
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        let actual = working_directory_of(pid);
        assert_eq!(
            std::fs::canonicalize(&actual).unwrap_or(actual),
            expected,
            "the worker runs in the directory the host configured"
        );
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let _ = pid;
}

/// Returns the socket the host gave the worker of `session_id`: the endpoint its paths derive from
/// the worker's display number in the registry.
fn workers_socket(host: &Host, session_id: SessionId) -> String {
    let registry = Registry::open(host.paths().registry_database(), host.environment_id)
        .expect("opens the registry");
    let worker = registry
        .workers()
        .expect("reads the worker records")
        .into_iter()
        .find(|worker| worker.session_id == session_id)
        .expect("the created session has a worker record");
    host.paths()
        .worker_endpoint(worker.display_number)
        .expect("the worker's socket path fits the platform")
        .as_text()
}

/// Returns the workspace this test was built from.
fn workspace_root() -> PathBuf {
    let mut root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    // `<workspace>/crates/<crate>`.
    root.pop();
    root.pop();
    std::fs::canonicalize(&root).unwrap_or(root)
}

/// What a device the host has never seen looks like.
struct Device {
    keys: DeviceKeys,
    endpoint: Endpoint,
    identity: Arc<LocalIdentity>,
}

impl Device {
    async fn create(config: &EndpointConfig) -> Self {
        Self::with_keys(config, DeviceKeys::generate().expect("device keys")).await
    }

    /// Creates an unpaired device holding `keys`.
    async fn with_keys(config: &EndpointConfig, keys: DeviceKeys) -> Self {
        let endpoint = kr_transport::endpoint::bind_dialer(config, &keys.transport)
            .await
            .expect("a dialling endpoint");
        // The identity a device presents before it is paired carries the identifier it will be
        // given; the host assigns the record's own identity when it commits the pairing, and the
        // device learns it from the status.
        let device_id = DeviceId::new(kr_ipc::new_uuid());
        let identity = Arc::new(LocalIdentity::new(
            device_id,
            DeviceKeyRevision::new(1),
            *keys.transport.public(),
            keys.authorisation.clone(),
            build(),
        ));
        Self {
            keys,
            endpoint,
            identity,
        }
    }

    /// Returns this device as a candidate for an invitation.
    fn candidate(&self) -> pairing_calls::Candidate<'_> {
        pairing_calls::Candidate {
            endpoint: &self.endpoint,
            identity: &self.identity,
            keys: &self.keys,
            declared: self.candidate_identity(),
        }
    }

    fn candidate_identity(&self) -> CandidateIdentity {
        CandidateIdentity {
            keys: self.keys.public_keys(),
            device_key_revision: DeviceKeyRevision::new(1),
            device_name: DeviceName::new("A test phone").expect("a name"),
            platform: DevicePlatform::Android,
            endpoint_id: *self.keys.transport.public(),
        }
    }

    /// Returns the identity this device presents once the host has given it a record.
    fn paired_identity(&self, device_id: DeviceId) -> Arc<LocalIdentity> {
        Arc::new(LocalIdentity::new(
            device_id,
            DeviceKeyRevision::new(1),
            *self.keys.transport.public(),
            self.keys.authorisation.clone(),
            build(),
        ))
    }
}

fn proposal() -> ProposedGrant {
    ProposedGrant {
        parent_grant_id: Nullable::null(),
        environment_selector: EnvironmentSelector::Any,
        session_selector: SessionSelector::Any,
        actions: [
            ActionRight::SessionView,
            ActionRight::TerminalInput,
            ActionRight::SessionCreate,
            ActionRight::SessionClose,
        ]
        .into_iter()
        .collect(),
        history: HistoryScope {
            lower_bound_ms: Nullable::null(),
            include_live_screen: true,
            named_questions: CanonicalSet::new(),
            named_approvals: CanonicalSet::new(),
        },
        // A session invitation expires: persistent access is what owner pairing is for.
        expiry: GrantExpiry::At {
            expires_at_ms: kr_protocol::scalars::TimestampMs::new(
                kr_ipc::now_ms().get().saturating_add(24 * 60 * 60 * 1000),
            ),
        },
        organisation: Nullable::null(),
    }
}

/// Pairs `owner` as the host's first owner device, through the initial bootstrap.
///
/// The owner's own client does it over the host's local socket, as a person's first pairing does;
/// every later confirmation in these suites is that owner device's.
async fn bootstrap_owner(daemon: &RunningDaemon, config: &EndpointConfig, owner: &DeviceKeys) {
    let device = Device::with_keys(config, owner.clone()).await;
    let ceremony = DeviceKeys::generate().expect("a ceremony key");
    let signer = pairing_calls::Signer::Bootstrap(&ceremony.authorisation);
    let mut client = daemon.client().await;
    let environment = daemon.environment_id();
    let invited = pairing_calls::invite_direct(
        environment,
        &mut client,
        InviteGrantKind::PersonalOwner,
        &kr_pairing::grants::personal_owner_grant(),
        &signer,
    )
    .await
    .expect("the host issues its first owner's invitation");
    let (connection, _candidate, _value) =
        pairing_calls::redeem(&device.candidate(), &invited).await;
    let confirmed =
        pairing_calls::confirm_candidate(environment, &mut client, invited.invitation_id, &signer)
            .await
            .expect("the first owner is confirmed");
    assert!(confirmed.event.first_owner);
    connection.close(0u32.into(), b"paired");
}

/// Runs a complete direct pairing, and returns the record the host committed.
///
/// The owner half is the owner device's: issuing an invitation and approving a candidate each
/// need a fresh owner confirmation, which that device signs after its own ceremony and the owner's
/// local client relays. The daemon checks each against the paired owner device and spends it once.
async fn pair(daemon: &RunningDaemon, device: &Device, owner: &DeviceKeys) -> DeviceRecord {
    pair_with(daemon, device, owner, proposal()).await
}

/// Runs a complete direct pairing under an exact proposed grant.
async fn pair_with(
    daemon: &RunningDaemon,
    device: &Device,
    owner: &DeviceKeys,
    proposal: ProposedGrant,
) -> DeviceRecord {
    let mut client = daemon.client().await;
    let invited = invite(daemon, &mut client, owner, &proposal).await;
    redeem(daemon, &mut client, device, owner, &invited).await
}

/// Issues a direct invitation under an exact proposed grant, on the owner device's confirmation.
async fn invite(
    daemon: &RunningDaemon,
    client: &mut LocalClient,
    owner: &DeviceKeys,
    proposal: &ProposedGrant,
) -> kr_protocol::invitation::PairInviteResult {
    pairing_calls::invite_direct(
        daemon.environment_id(),
        client,
        InviteGrantKind::SessionInvitation,
        proposal,
        &pairing_calls::Signer::OwnerDevice(owner),
    )
    .await
    .expect("an invitation")
}

/// Redeems a direct invitation as the candidate that scanned it, and has the owner device approve
/// the candidate, and returns the record the host committed.
async fn redeem(
    daemon: &RunningDaemon,
    client: &mut LocalClient,
    device: &Device,
    owner: &DeviceKeys,
    invited: &kr_protocol::invitation::PairInviteResult,
) -> DeviceRecord {
    let signer = pairing_calls::Signer::OwnerDevice(owner);
    let environment = daemon.environment_id();
    let (connection, mut candidate, verification_value) =
        pairing_calls::redeem(&device.candidate(), invited).await;
    assert_eq!(verification_value.len(), 8);

    // The owner approves exactly what both devices displayed.
    let status = pairing_calls::owner_status(client, invited.invitation_id)
        .await
        .expect("the owner's view");
    let shown = status
        .owner
        .0
        .and_then(|view| view.candidate.0)
        .expect("a candidate the owner is shown");
    assert_eq!(
        shown.verification_value, verification_value,
        "both devices show one value"
    );
    let confirmed =
        pairing_calls::confirm_candidate(environment, client, invited.invitation_id, &signer)
            .await
            .expect("the pairing commits");

    // And the candidate learns it happened through the surface it is already on.
    let status: PairStatusResult = candidate
        .call(
            Method::PairStatus,
            &PairStatusParams {
                invitation_id: invited.invitation_id,
            },
        )
        .await
        .expect("the host answers the candidate");
    assert!(
        matches!(
            status.status,
            kr_protocol::pairing::PairStatus::Committed { device_id, .. }
                if device_id == confirmed.device_id
        ),
        "the candidate is told which device it became: {:?}",
        status.status
    );
    connection.close(0u32.into(), b"paired");
    // The identity it became is the one derived from its invitation and its authorisation key, so
    // the device connects under the identity it computed.
    assert_eq!(
        confirmed.device_id,
        kr_pairing::identity::committed_device_id(
            invited.invitation_id,
            &device.keys.public_keys().authorisation,
        )
        .expect("an identity"),
        "the device was committed under the identity derived for it"
    );
    daemon
        .network
        .devices()
        .record_for_device(confirmed.device_id)
        .expect("readable")
        .expect("the device's record")
}

/// Connects a paired device and starts one session over it.
async fn connect(daemon: &RunningDaemon, device: &Device, record: &DeviceRecord) -> Session {
    let host_record = PairedPeer {
        device_id: daemon.network.pairing().identity().device_id,
        device_key_revision: DeviceKeyRevision::new(1),
        authorisation: daemon.network.pairing().identity().keys.authorisation,
        endpoint_id: daemon.network.endpoint_id(),
    };
    let mut addr = EndpointAddr::new(
        iroh::PublicKey::from_bytes(daemon.network.endpoint_id().as_bytes())
            .expect("a usable endpoint identity"),
    );
    for socket in daemon.network.bound_sockets() {
        addr = addr.with_ip_addr(socket);
    }
    let transport = pairing_calls::connect_until_answered(
        &device.endpoint,
        addr,
        &device.paired_identity(record.device_id),
        &host_record,
    )
    .await
    .expect("the paired device connects");
    Session::start(Arc::new(transport)).expect("a session")
}

fn output_stream() -> StreamId {
    StreamId::new("session.output").expect("a stream identifier")
}

/// What one device holds on a session: the attachment it watches with, and the one it types on.
struct Attached {
    /// The attachment whose output this device follows, and whose cursor it carries.
    watching: AttachmentId,
    /// The attachment that takes the input lease.
    typing: AttachmentId,
    /// What the subscription on `watching` returned.
    subscribed: EventsSubscribeResult,
}

/// Attaches twice, subscribes the watching attachment from a cursor, and returns both.
///
/// Watching and typing are separate attachments because the two are sent different kinds of
/// chunk, and they count differently. A projected attachment is sent a rendering of the screen at
/// the cursor it names, so that cursor is the position applying the chunk reaches. The holder of
/// the input lease is *additionally* sent the application's own replies, which are a span of the
/// stream and carry the position their bytes begin at. Keeping the roles apart is what makes every
/// chunk this test applies one whose own cursor is the position it reached, which is what the
/// restoration later resumes from.
async fn attach(
    session: &Session,
    environment_id: EnvironmentId,
    session_id: SessionId,
) -> Attached {
    let watching = attach_one(
        session,
        environment_id,
        session_id,
        &[AttachmentCapability::ObserveTerminal],
    )
    .await;
    let typing = attach_one(
        session,
        environment_id,
        session_id,
        &[
            AttachmentCapability::ObserveTerminal,
            AttachmentCapability::Input,
        ],
    )
    .await;

    // Section 8's order: subscribe from the cursor first, then install what it returns. The
    // subscription is opened before the events it queues are read, and the events themselves are
    // what the restoration installs, so nothing here pretends to have installed a snapshot it was
    // never given.
    let mut restoration = Restoration::start(output_stream(), &session.cursors().await);
    let params = restoration
        .subscribe_params(session_id, watching, &[EventStream::Output])
        .expect("the stream is waiting to subscribe");
    let subscribed = session
        .subscribe_events(&params)
        .await
        .expect("the subscription succeeds");
    restoration.subscribed().expect("the order is kept");
    Attached {
        watching,
        typing,
        subscribed,
    }
}

/// Attaches once with the capabilities asked for.
async fn attach_one(
    session: &Session,
    environment_id: EnvironmentId,
    session_id: SessionId,
    requested: &[AttachmentCapability],
) -> AttachmentId {
    let attached: SessionAttachResult = session
        .mutate(
            Method::SessionAttach,
            ActionTarget {
                environment_id,
                session_id: Nullable::some(session_id),
                session_epoch: Nullable::some(kr_protocol::ids::SessionEpoch::V1),
                application_instance_id: Nullable::null(),
                agent_binding_revision: Nullable::null(),
            },
            None,
            &ParamsValue::empty(),
            &SessionAttachParams {
                session_id,
                mode: AttachMode::Semantic,
                claim_geometry: false,
                dimensions: Nullable::null(),
                terminal_profile_id: Nullable::null(),
                requested: requested.iter().copied().collect(),
            },
            DurationMs::new(120_000),
        )
        .await
        .expect("the attach is settled")
        .to_typed()
        .expect("an attachment");
    attached.attachment.attachment_id
}

/// Reads the session's output until `wanted` appears, applying everything it takes as it goes.
///
/// This is what installing a restoration and following the stream looks like from a client: every
/// event is folded into the client's state and its content position moves with it, so the position
/// a later reconnect resumes from is one a consumer actually reached.
async fn observe(
    session: &Session,
    events: &mut tokio::sync::broadcast::Receiver<kr_protocol::envelope::Notification>,
    wanted: &str,
) -> String {
    let deadline = tokio::time::Instant::now() + PATIENCE;
    let mut seen = String::new();
    while tokio::time::Instant::now() < deadline {
        let Ok(Ok(notification)) =
            tokio::time::timeout(Duration::from_secs(5), events.recv()).await
        else {
            continue;
        };
        if notification.event_type.as_str() != "session.output" {
            continue;
        }
        let event: OutputEvent = notification.payload.to_typed().expect("an output event");
        seen.push_str(&String::from_utf8_lossy(event.bytes.as_slice()));
        // The event's own cursor, never a position derived from how many bytes it carried. One
        // event type carries two things: a span of the stream, whose cursor is where its bytes
        // begin, and a rendering of the canonical screen, whose cursor is the state it describes.
        // A length added to the first would be right and added to the second would claim a
        // position the session never produced, so this test adds it to neither and holds the
        // start of the last chunk it applied. That is a position it has certainly reached, and
        // what a reconnect from it is given is the screen as it stands at the host's cursor, not
        // those bytes over again.
        session
            .applied_content(&output_stream(), event.cursor)
            .await;
        session
            .applied(&output_stream(), notification.sequence)
            .await;
        if seen.contains(wanted) {
            return seen;
        }
    }
    panic!("the session's output never carried {wanted:?}: {seen:?}");
}

/// Reads the session's output until `wanted` appears, applying none of it.
///
/// Being handed bytes and having consumed them are two different things, and only the second moves
/// the content position a reconnect resumes from. A test that has to know the session produced
/// something, and must still be a client that never applied it, waits here: the events are read
/// off the connection and nothing is folded into the client's state.
async fn received_without_applying(
    events: &mut tokio::sync::broadcast::Receiver<kr_protocol::envelope::Notification>,
    wanted: &str,
) -> String {
    let deadline = tokio::time::Instant::now() + PATIENCE;
    let mut seen = String::new();
    while tokio::time::Instant::now() < deadline {
        let Ok(Ok(notification)) =
            tokio::time::timeout(Duration::from_secs(5), events.recv()).await
        else {
            continue;
        };
        if notification.event_type.as_str() != "session.output" {
            continue;
        }
        let event: OutputEvent = notification.payload.to_typed().expect("an output event");
        seen.push_str(&String::from_utf8_lossy(event.bytes.as_slice()));
        if seen.contains(wanted) {
            return seen;
        }
    }
    panic!("the session's output never carried {wanted:?}: {seen:?}");
}

/// Takes the input lease, types `text` on the attachment's input lane, and waits for [`MARKER`] to
/// come back as output.
async fn type_and_observe(
    session: &Session,
    input: &mut Typing,
    environment_id: EnvironmentId,
    session_id: SessionId,
    attachment_id: AttachmentId,
    text: &str,
) -> String {
    type_and_wait_for(
        session,
        input,
        environment_id,
        session_id,
        attachment_id,
        text,
        MARKER,
    )
    .await
}

/// Takes the input lease, types `text` on the attachment's input lane, and waits for `wanted` to
/// come back as output.
async fn type_and_wait_for(
    session: &Session,
    input: &mut Typing,
    environment_id: EnvironmentId,
    session_id: SessionId,
    attachment_id: AttachmentId,
    text: &str,
    wanted: &str,
) -> String {
    let acquired: InputAcquireResult = within_patience(
        "the host to settle the input lease",
        session.mutate(
            Method::InputAcquire,
            ActionTarget {
                environment_id,
                session_id: Nullable::some(session_id),
                session_epoch: Nullable::some(kr_protocol::ids::SessionEpoch::V1),
                application_instance_id: Nullable::null(),
                agent_binding_revision: Nullable::null(),
            },
            None,
            &ParamsValue::empty(),
            &InputAcquireParams {
                session_id,
                attachment_id,
                expected_epoch: Nullable::null(),
            },
            DurationMs::new(120_000),
        ),
    )
    .await
    .expect("the lease is settled")
    .to_typed()
    .expect("a lease");
    let mut events = session.events();
    // A lease starts its ordered stream at zero: the lane begins the lease's epoch with the
    // first frame, and the output the caller waits for is what shows the bytes reached the
    // application.
    input
        .type_bytes(acquired.lease.epoch, text.as_bytes())
        .await
        .expect("the input is accepted");
    observe(session, &mut events, wanted).await
}

/// Types `text` into the session as the person at this machine does, on the worker's own socket,
/// and returns the cursor after the output that carries `wanted`, as the owner reads it.
///
/// The connection that typed stays open until the output has come back: a worker discards the
/// input a closed connection has not delivered.
async fn the_owner_types_until(
    endpoint: &kr_ipc::paths::Endpoint,
    environment_id: EnvironmentId,
    session_id: SessionId,
    text: &str,
    wanted: &str,
) -> u64 {
    let mut client = LocalClient::connect(endpoint, LocalClientKind::Cli, build())
        .await
        .expect("the local client reaches the worker");
    let target = ActionTarget {
        environment_id,
        session_id: Nullable::some(session_id),
        session_epoch: Nullable::some(kr_protocol::ids::SessionEpoch::V1),
        application_instance_id: Nullable::null(),
        agent_binding_revision: Nullable::null(),
    };
    let attached: SessionAttachResult = client
        .mutate(
            Method::SessionAttach,
            ActionId::new(kr_ipc::new_uuid()),
            target.clone(),
            &SessionAttachParams {
                session_id,
                mode: AttachMode::Terminal,
                claim_geometry: false,
                dimensions: Nullable::some(kr_protocol::session::Dimensions {
                    rows: U64::new(24),
                    columns: U64::new(80),
                }),
                terminal_profile_id: Nullable::some("xterm-256color".to_owned()),
                requested: [
                    AttachmentCapability::ObserveTerminal,
                    AttachmentCapability::Input,
                ]
                .into_iter()
                .collect(),
            },
        )
        .await
        .expect("the call reaches the worker")
        .expect("the attachment is admitted")
        .to_typed()
        .expect("an attachment");
    let attachment_id = attached.attachment.attachment_id;
    let acquired: InputAcquireResult = client
        .mutate(
            Method::InputAcquire,
            ActionId::new(kr_ipc::new_uuid()),
            target,
            &InputAcquireParams {
                session_id,
                attachment_id,
                expected_epoch: Nullable::null(),
            },
        )
        .await
        .expect("the call reaches the worker")
        .expect("the lease is acquired")
        .to_typed()
        .expect("a lease");
    client
        .request(
            Method::InputWrite,
            &InputWriteParams {
                session_id,
                attachment_id,
                epoch: acquired.lease.epoch,
                sequence: kr_protocol::ids::InputSequence::new(0),
                input: InputContent::Bytes {
                    bytes: kr_protocol::scalars::Bytes::new(text.as_bytes().to_vec()),
                },
            },
        )
        .await
        .expect("the call reaches the worker")
        .expect("the owner's input reaches the terminal");
    // Each read is a round trip to the worker, which is what spaces them: the loop waits for the
    // output and for nothing else, and ends at a deadline if it never comes.
    let deadline = tokio::time::Instant::now() + PATIENCE;
    loop {
        let page = the_owners_page(&mut client, session_id).await;
        if String::from_utf8_lossy(page.bytes.as_slice()).contains(wanted) {
            return page.next_cursor.get();
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the session's retained output never carried {wanted:?}"
        );
        tokio::task::yield_now().await;
    }
}

/// The session's retained output from the start, as the owner reads it on the worker's own socket.
async fn the_owners_page(
    client: &mut LocalClient,
    session_id: SessionId,
) -> kr_protocol::recovery::HistoryPageResult {
    client
        .request(
            Method::HistoryPage,
            &kr_protocol::recovery::HistoryPageParams {
                session_id,
                from_cursor: U64::ZERO,
                max_bytes: U64::new(64 * 1024),
            },
        )
        .await
        .expect("the call reaches the worker")
        .expect("the owner is served the page")
        .to_typed()
        .expect("decodes")
}

/// Closes a session and waits for the daemon to record that its worker has gone.
///
/// A worker is deliberately not a child of whatever created it, so a test that only asked for a
/// close and walked away would leave a process running until the machine was restarted. The
/// acceptance says `closing`; this waits for the record.
async fn close_session(client: &mut LocalClient, host: &Host, session_id: SessionId) {
    let _ = client
        .mutate(
            Method::SessionClose,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget {
                environment_id: host.environment_id,
                session_id: Nullable::some(session_id),
                session_epoch: Nullable::some(kr_protocol::ids::SessionEpoch::V1),
                application_instance_id: Nullable::null(),
                agent_binding_revision: Nullable::null(),
            },
            &SessionCloseParams { session_id },
        )
        .await
        .expect("the call reaches the daemon");
    let deadline = tokio::time::Instant::now() + PATIENCE;
    while tokio::time::Instant::now() < deadline {
        let listed: kr_protocol::session::SessionListResult = client
            .request(
                Method::SessionList,
                &kr_protocol::session::SessionListParams {
                    environment_id: Nullable::null(),
                    include_closed: true,
                },
            )
            .await
            .expect("the call reaches the daemon")
            .expect("the list succeeds")
            .to_typed()
            .expect("decodes");
        if listed.sessions.iter().any(|summary| {
            summary.session_id == session_id && summary.state == SessionState::Closed
        }) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("the session did not finish closing");
}

// Ignored by default: this suite starts real processes, and the binary it launches is built by
// `scripts/end-to-end.sh`, which runs it with `--include-ignored`. A suite that skipped itself
// silently when that binary was absent would report a pass for something it never ran.
/// KR-REQ-17.12: direct iroh connections and local pairing need no KalaReach account. Neither the
/// host nor the device configures an account, a relay, discovery or any managed service, and the
/// device still pairs by the host's invitation and runs a live session over direct iroh.
#[ignore = "launches a worker process; run through scripts/end-to-end.sh"]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_paired_device_attaches_subscribes_types_and_resumes_from_its_cursor() {
    // KR-REQ-01.07: a device pairs with the host and uses a live session over iroh with no
    // KalaReach account configured, and no relay, discovery or managed service either: both
    // endpoints are loopback iroh endpoints and nothing else.
    let host = Host::create();
    let owner = DeviceKeys::generate().expect("owner keys");
    let daemon = host.start(loopback(), &owner).await;
    let mut local = host.client().await;
    let created = create(&mut local, &host).await;
    let session_id = created.session.session_id;

    let device = Device::create(&loopback()).await;
    let record = pair(&daemon, &device, &owner).await;
    let session = connect(&daemon, &device, &record).await;

    // A controller-served read over the network, before anything is attached.
    let read: SessionReadResult = session
        .read(Method::SessionRead, &SessionReadParams { session_id })
        .await
        .expect("the device reads the session");
    assert_eq!(read.session.state, SessionState::Live);

    let attached = attach(&session, host.environment_id, session_id).await;
    assert!(
        attached.subscribed.gap.as_ref().is_none(),
        "a fresh subscription has no gap in its history"
    );
    let mut input = Typing::open(&session, host.environment_id, session_id, attached.typing)
        .await
        .expect("the input lane opens");
    let seen = type_and_observe(
        &session,
        &mut input,
        host.environment_id,
        session_id,
        attached.typing,
        MARKER_COMMAND,
    )
    .await;
    assert!(seen.contains(MARKER));

    // A second command, waited for like the first, on the lease the first one took. It is what
    // puts the first command's bytes behind the position the client carries below, whatever this
    // host's shell printed before any of this started.
    let mut events = session.events();
    input
        .type_bytes(
            kr_protocol::ids::InputLeaseEpoch::new(1),
            SECOND_MARKER_COMMAND.as_bytes(),
        )
        .await
        .expect("the second command is accepted");
    let seen = observe(&session, &mut events, SECOND_MARKER).await;
    assert!(seen.contains(SECOND_MARKER));

    // Something is typed that the device will *not* apply, and then its connection is lost. What
    // matters below is that the device never applied it, so the restoration has to bring it.
    let away = "printf 'while%s-away\n' -it\n";
    input
        .type_bytes(kr_protocol::ids::InputLeaseEpoch::new(1), away.as_bytes())
        .await
        .expect("the third batch is accepted");

    // The session is left to produce it, and this connection is given it without applying any of
    // it: being handed bytes is not the same as having consumed them, and what travels across a
    // reconnect is the position a consumer reached. So the position the device carries is still
    // the second command's, and everything below rests on content this test has watched arrive
    // rather than on the session having produced it by some moment after the connection went.
    let produced = received_without_applying(&mut events, "while-it-away").await;
    assert!(
        produced.contains("while-it-away"),
        "the session produced what was typed and not waited for: {produced:?}"
    );

    // The control stream is lost. What the client carries across is the content position, not the
    // previous connection's event sequences.
    let mut carried = session.cursors().await;
    carried.reconnected();
    session.close();
    drop(session);

    // A local caller reads the retained history on the worker's own endpoint and finds what was
    // typed but never waited for. That is what makes the restoration on the next connection worth
    // checking — the content exists, at a position past the one the device carried, and the device
    // has not applied it.
    let mut on_worker = LocalClient::connect(
        &kr_ipc::paths::Endpoint::from_path(
            created
                .endpoint
                .as_ref()
                .cloned()
                .expect("a live session names its worker"),
        )
        .expect("a worker endpoint"),
        LocalClientKind::Cli,
        build(),
    )
    .await
    .expect("the local client reaches the worker");
    // Page by page, each carrying on from where the last one ended, so what comes back is the
    // history once rather than the same range as many times as it was asked for.
    let mut from_cursor = U64::ZERO;
    let mut retained = String::new();
    loop {
        let page: kr_protocol::recovery::HistoryPageResult = on_worker
            .request(
                Method::HistoryPage,
                &kr_protocol::recovery::HistoryPageParams {
                    session_id,
                    from_cursor,
                    max_bytes: U64::new(256 * 1024),
                },
            )
            .await
            .expect("the call reaches the worker")
            .expect("the page is served")
            .to_typed()
            .expect("decodes");
        if page.bytes.as_slice().is_empty() {
            break;
        }
        retained.push_str(&String::from_utf8_lossy(page.bytes.as_slice()));
        from_cursor = page.next_cursor;
    }
    assert!(
        retained.contains("while-it-away"),
        "the retained history holds what the device never applied: {retained:?}"
    );

    let resumed_from = carried
        .applied_cursor(&output_stream())
        .expect("the client holds a position");
    assert!(
        resumed_from.get() > 0,
        "the position that travels is one the session reached, not the start of its stream"
    );
    assert_eq!(
        carried.received(&output_stream()),
        None,
        "the previous connection's event sequences do not travel"
    );

    // A reconnect resumes the cursors it carried, and the subscription it opens is asked to start
    // from exactly them.
    let transport = pairing_calls::connect_until_answered(
        &device.endpoint,
        host_addr_of(&daemon),
        &device.paired_identity(record.device_id),
        &host_paired_record(&daemon),
    )
    .await
    .expect("the device reconnects");
    let session = Session::resume(Arc::new(transport), carried).expect("a resumed session");
    let restoration = Restoration::start(output_stream(), &session.cursors().await);
    assert_eq!(
        restoration.step(),
        RestorationStep::SubscribeFrom(resumed_from),
        "the reconnect subscribes from the cursor it carried"
    );
    let mut events = session.events();
    let resumed = attach(&session, host.environment_id, session_id)
        .await
        .subscribed;
    assert!(
        resumed.from_cursor.get() >= resumed_from.get(),
        "a resumed subscription starts no earlier than the position the client held"
    );
    // And the screen it is drawn carries content this client never applied. That is the
    // restoration, and it is what it can claim: the client asked from the position it held and was
    // given the screen as it stands at the host's cursor, rather than the bytes from that position
    // over again. Whether the session produced that content before this connection went or after
    // is the machine's business and this test does not depend on which.
    let restored = observe(&session, &mut events, "while-it-away").await;
    assert!(
        restored.contains("while-it-away"),
        "the restoration carries content this client never applied: {restored:?}"
    );
    drop(on_worker);

    session.close();
    close_session(&mut local, &host, session_id).await;
    daemon.stop().await;
}

/// Returns the address a device dials this host at, from the endpoint's own bound sockets.
fn host_addr_of(daemon: &RunningDaemon) -> EndpointAddr {
    let mut addr = EndpointAddr::new(
        iroh::PublicKey::from_bytes(daemon.network.endpoint_id().as_bytes())
            .expect("a usable endpoint identity"),
    );
    for socket in daemon.network.bound_sockets() {
        addr = addr.with_ip_addr(socket);
    }
    addr
}

fn host_paired_record(daemon: &RunningDaemon) -> PairedPeer {
    let pairing = daemon.network.pairing();
    PairedPeer {
        device_id: pairing.identity().device_id,
        device_key_revision: DeviceKeyRevision::new(1),
        authorisation: pairing.identity().keys.authorisation,
        endpoint_id: daemon.network.endpoint_id(),
    }
}

/// Returns the direct-address hints a direct invitation carries, as the addresses a device dials.
fn hinted_addresses(payload: &kr_protocol::pairing::DirectQrPayload) -> Vec<std::net::SocketAddr> {
    payload
        .network_config
        .direct_addresses
        .iter()
        .map(|hint| {
            hint.as_str()
                .parse()
                .expect("every direct-address hint is a socket address")
        })
        .collect()
}

/// Says why `hints` are not where a device can dial this host, or nothing when they are.
///
/// They are when there is at least one, none is an unspecified address, and each is an address
/// the host's endpoint reports for itself (`own`). An unspecified address names no machine: a
/// device that dialled `0.0.0.0` or `[::]` would reach only itself.
fn undialable(
    hints: &[std::net::SocketAddr],
    own: &BTreeSet<std::net::SocketAddr>,
) -> Option<String> {
    if hints.is_empty() {
        return Some("no direct address is hinted".to_owned());
    }
    if let Some(unspecified) = hints.iter().find(|hint| hint.ip().is_unspecified()) {
        return Some(format!("{unspecified} names no machine"));
    }
    hints
        .iter()
        .find(|hint| !own.contains(*hint))
        .map(|foreign| {
            format!("{foreign} is not an address the host's endpoint reports for itself: {own:?}")
        })
}

/// KR-REQ-12.09: a paired device reaches the worker through the daemon, and the answer to its
/// interrupt carries what the worker recorded: terminal input.
#[ignore = "launches a worker process; run through scripts/end-to-end.sh"]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_devices_interrupt_answer_names_terminal_input_through_the_daemon() {
    let host = Host::create();
    let owner = DeviceKeys::generate().expect("owner keys");
    let daemon = host.start(loopback(), &owner).await;
    let mut local = host.client().await;
    let created = create(&mut local, &host).await;
    let session_id = created.session.session_id;

    let device = Device::create(&loopback()).await;
    let record = pair(&daemon, &device, &owner).await;
    let session = connect(&daemon, &device, &record).await;
    let attached = attach(&session, host.environment_id, session_id).await;
    let target = ActionTarget {
        environment_id: host.environment_id,
        session_id: Nullable::some(session_id),
        session_epoch: Nullable::some(kr_protocol::ids::SessionEpoch::V1),
        application_instance_id: Nullable::null(),
        agent_binding_revision: Nullable::null(),
    };
    let acquired: InputAcquireResult = within_patience(
        "the host to settle the input lease",
        session.mutate(
            Method::InputAcquire,
            target.clone(),
            None,
            &ParamsValue::empty(),
            &InputAcquireParams {
                session_id,
                attachment_id: attached.typing,
                expected_epoch: Nullable::null(),
            },
            DurationMs::new(120_000),
        ),
    )
    .await
    .expect("the lease is settled")
    .to_typed()
    .expect("a lease");

    let interrupted: kr_protocol::input::InputLeaseResult = within_patience(
        "the host to take the interrupt",
        session.mutate(
            Method::InputInterrupt,
            target,
            None,
            &ParamsValue::empty(),
            &kr_protocol::input::InputInterruptParams {
                session_id,
                attachment_id: attached.typing,
                epoch: acquired.lease.epoch,
                action: kr_protocol::input::InterruptAction::NativeInterrupt,
            },
            DurationMs::new(120_000),
        ),
    )
    .await
    .expect("the interrupt is taken")
    .to_typed()
    .expect("a lease result");
    assert_eq!(
        interrupted.provenance,
        Some(kr_protocol::broker::ActionProvenance::TerminalInput),
        "the device reads the interrupt's provenance as the worker recorded it"
    );

    close_session(&mut local, &host, session_id).await;
    daemon.stop().await;
}

// Ignored by default like the rest of this suite: the host fixture needs the worker binary that
// `scripts/end-to-end.sh` builds, and that script runs the suite with `--include-ignored`.
/// KR-REQ-17.45: a host's current direct addresses reach a device through the pairing exchange
/// rather than through any lookup. Neither the host nor the device selects a relay or a discovery
/// service. The invitation the host issues carries exactly the addresses its endpoint reports for
/// itself now, and a device that knows nothing but the invitation dials the host there and pairs.
#[ignore = "starts a control daemon; run through scripts/end-to-end.sh"]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pairing_invitation_carries_the_hosts_current_direct_addresses() {
    let host = Host::create();
    let owner = DeviceKeys::generate().expect("owner keys");
    let daemon = host.start(loopback(), &owner).await;

    let proposed = proposal();
    let mut client = daemon.client().await;
    let invited = invite(&daemon, &mut client, &owner, &proposed).await;
    let payload = pairing_calls::direct_payload(&invited);
    let own: BTreeSet<std::net::SocketAddr> =
        daemon.network.direct_addresses().into_iter().collect();
    assert!(
        !own.is_empty(),
        "the host's endpoint reports direct addresses"
    );
    let hinted = hinted_addresses(&payload);
    assert_eq!(undialable(&hinted, &own), None, "the hints are dialable");
    assert_eq!(
        hinted.iter().copied().collect::<BTreeSet<_>>(),
        own,
        "the invitation carries the addresses the host's endpoint reports for itself now"
    );
    let selected = &payload.network_config;
    assert!(
        selected.relay_urls.is_empty()
            && selected.pkarr_publisher_url.as_ref().is_none()
            && selected.pkarr_resolver_url.as_ref().is_none()
            && selected.dns_origin.as_ref().is_none(),
        "and nothing a device could look the host up in"
    );

    // The device dials the host at the invitation's hints and nowhere else, and the pairing
    // completes over that path.
    let device = Device::create(&loopback()).await;
    let record = redeem(&daemon, &mut client, &device, &owner, &invited).await;
    assert!(
        daemon
            .network
            .devices()
            .record_for_device(record.device_id)
            .expect("reads the device records")
            .is_some(),
        "the host recorded the device it paired with"
    );

    daemon.stop().await;
}

// Not built for macOS. The host here listens on every interface, and the devices dial it at the
// machine's own network addresses. macOS asks the person at the machine before a program first
// sends to its local network, unless it runs from Terminal, over SSH, as root or as a launchd
// daemon, and its firewall can ask about a program that accepts connections on every interface.
// A test never asks anyone for a permission; the loopback test above covers the hints there.
/// KR-REQ-17.45: a host that names no bind address listens on every interface, and the invitation
/// it issues hints the addresses its endpoint found there, never the unspecified addresses it is
/// bound to. `0.0.0.0` and `[::]` name no machine, so a device that scanned them would have no
/// direct path to the host, which is the path a direct invitation exists to offer.
#[cfg(not(target_os = "macos"))]
#[ignore = "starts a control daemon; run through scripts/end-to-end.sh"]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_host_on_every_interface_hints_the_addresses_it_found_there() {
    let host = Host::create();
    let everywhere = EndpointConfig::default();
    assert_eq!(everywhere.bind_addr, None, "the host names no bind address");
    let owner = DeviceKeys::generate().expect("owner keys");
    let daemon = host.start(everywhere.clone(), &owner).await;
    let bound = daemon.network.bound_sockets();
    assert!(
        !bound.is_empty() && bound.iter().all(|socket| socket.ip().is_unspecified()),
        "the host is bound to the unspecified addresses: {bound:?}"
    );

    let proposed = proposal();
    let mut client = daemon.client().await;
    let invited = invite(&daemon, &mut client, &owner, &proposed).await;
    let payload = pairing_calls::direct_payload(&invited);
    let own: BTreeSet<std::net::SocketAddr> =
        daemon.network.direct_addresses().into_iter().collect();
    let hinted = hinted_addresses(&payload);
    if let Some(why) = undialable(&hinted, &own) {
        panic!("the invitation hints {hinted:?}, and {why}");
    }
    // The control: the check refuses the list a host bound like this one hinted before, its bound
    // sockets, so what passed above is the hints themselves.
    assert!(
        undialable(&bound, &own).is_some(),
        "the check refuses the unspecified addresses the host is bound to"
    );

    // And a device that knows nothing but the invitation dials the host at those hints and pairs.
    let device = Device::create(&everywhere).await;
    let record = redeem(&daemon, &mut client, &device, &owner, &invited).await;
    assert!(
        daemon
            .network
            .devices()
            .record_for_device(record.device_id)
            .expect("reads the device records")
            .is_some(),
        "the host recorded the device it paired with"
    );

    daemon.stop().await;
}

// Ignored by default: this suite starts real processes, and the binary it launches is built by
// `scripts/end-to-end.sh`, which runs it with `--include-ignored`. A suite that skipped itself
// silently when that binary was absent would report a pass for something it never ran.
/// KR-REQ-27.05, revoked devices: a paired device that the owner revokes with `device.revoke`
/// while its connection is authorised and its subscription is running has the connection ended,
/// not noticed at its next request, and its record is withdrawn so that it cannot come back. The
/// worker lets go of a connection's attachments when the host lets go of its link, so the
/// session's attachment count reaching none, and the device's own session reporting the connection
/// closed, both before the device sends anything, show the connection ended on the revocation
/// alone. A connection that is not fenced keeps its attachments, because the session stays silent
/// and nothing else ends it, and fails the case at that wait; a record that is not marked fails it
/// at the reconnect.
///
/// The device has read everything the session produced before it is revoked. Were a frame still on
/// its way, the relay's own authority check would end the connection when that frame reached it,
/// and the wait could not tell that apart from the revocation's fence. The case shows that the
/// connection ends with no request from the device, and not how soon: the word step (the lease
/// request, the typed input and the read up to the word), the revoke call and the two waits after
/// the revocation are each bounded by the suite's patience, with the step named. The set-up
/// requests (create, pair, attach) and the closing of the session have no timer of their own.
#[ignore = "launches a worker process; run through scripts/end-to-end.sh"]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_revoked_device_is_fenced_before_it_is_served_again() {
    let host = Host::create();
    let owner = DeviceKeys::generate().expect("owner keys");
    let daemon = host.start(loopback(), &owner).await;
    let mut local = host.client().await;
    let created = create(&mut local, &host).await;
    let session_id = created.session.session_id;

    let device = Device::create(&loopback()).await;
    let record = pair(&daemon, &device, &owner).await;
    let session = connect(&daemon, &device, &record).await;
    let attached = attach(&session, host.environment_id, session_id).await;

    // The subscription is running and quiet: the device types a command whose output ends with a
    // word of its own and leaves no shell to write after it, and reads up to the word. Nothing is
    // on its way to the device, so no frame waits for the relay when the revocation lands.
    let mut input = Typing::open(&session, host.environment_id, session_id, attached.typing)
        .await
        .expect("the input lane opens");
    let seen = type_and_wait_for(
        &session,
        &mut input,
        host.environment_id,
        session_id,
        attached.typing,
        SETTLED_COMMAND,
        SETTLED,
    )
    .await;
    assert!(
        seen.ends_with(SETTLED),
        "the word the device waited for was not the last thing it read: {seen:?}"
    );

    // The device is revoked while its connection is authorised and its subscription is running,
    // by the owner at the machine through `device.revoke`: the call a person makes.
    let _: kr_protocol::sharing::RevocationResult = within_patience(
        "the daemon to answer the owner's device.revoke",
        local.mutate(
            Method::DeviceRevoke,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(host.environment_id),
            &kr_protocol::sharing::DeviceRevokeParams {
                device_id: record.device_id,
            },
        ),
    )
    .await
    .expect("the call reaches the daemon")
    .expect("the owner revokes the device")
    .to_typed()
    .expect("a revocation result");

    // The fence is not a recorded state the next request happens to notice: withdrawing the
    // registration takes the connection's write boundary with it and ends the connection. The
    // device has sent nothing since the revocation, so the owner's view of the session shows it
    // (both of the device's attachments are let go of), and so does the device's own: its session
    // reports the connection closed.
    waits_for_attachments(
        &mut local,
        session_id,
        0,
        "the revoked device's connection ends before it asks for anything",
    )
    .await;
    tokio::time::timeout(PATIENCE, session.closed())
        .await
        .expect(
            "the device's connection is closed by the host, not left open for its next request",
        );

    // A request after that fails at the device, which knows its connection is closed.
    let refused = session
        .read::<_, SessionReadResult>(Method::SessionRead, &SessionReadParams { session_id })
        .await
        .expect_err("a revoked device is refused");
    assert_eq!(
        refused.code(),
        ErrorCode::ResourceUnavailable,
        "the connection a revoked device held is ended rather than answered"
    );

    // And it cannot come back: its record is withdrawn, so a fresh connection is not authorised.
    let again = pairing_calls::connect_until_answered(
        &device.endpoint,
        {
            let mut addr = EndpointAddr::new(
                iroh::PublicKey::from_bytes(daemon.network.endpoint_id().as_bytes())
                    .expect("a usable endpoint identity"),
            );
            for socket in daemon.network.bound_sockets() {
                addr = addr.with_ip_addr(socket);
            }
            addr
        },
        &device.paired_identity(record.device_id),
        &host_paired_record(&daemon),
    )
    .await;
    assert!(
        again.is_err(),
        "a revoked device's endpoint has no paired record to authorise"
    );

    session.close();
    close_session(&mut local, &host, session_id).await;
    daemon.stop().await;
}

/// The rights paired devices keep when the owner withholds viewing, as the document writes them.
fn without_viewing() -> Vec<String> {
    [
        ActionRight::TerminalInput,
        ActionRight::SessionCreate,
        ActionRight::SessionClose,
    ]
    .iter()
    .map(|right| right.as_str().to_owned())
    .collect()
}

/// A device subscribed under a rights ceiling that went into force while an effect after it failed.
///
/// The accepted document withholds viewing. A wider ceiling goes into force through an edit whose
/// profile change cannot be applied, so the document this host last finished accepting is still
/// the one that withholds viewing, and a device connects and subscribes under the wider ceiling.
/// Then the fault clears.
struct SubscribedUnderAFailedWidening {
    local: LocalClient,
    session_id: SessionId,
    device: Device,
    record: DeviceRecord,
    session: Session,
}

async fn subscribed_under_a_failed_widening(
    host: &Host,
    daemon: &RunningDaemon,
    owner: &DeviceKeys,
) -> SubscribedUnderAFailedWidening {
    let mut local = host.client().await;
    let created = create(&mut local, host).await;
    let session_id = created.session.session_id;
    let device = Device::create(&loopback()).await;
    let record = pair(daemon, &device, owner).await;

    daemon
        .controller
        .apply_configuration(&Change::GrantRights(Some(without_viewing())))
        .await
        .expect("the owner withholds viewing from every paired device");

    // The capability revision is stored in a file, and a directory in its place is a write this
    // host cannot make. A profile change owes that write, so an edit carrying one is written and
    // is not in force.
    let blocked = host
        .paths()
        .state_dir()
        .join(kr_controller::service::CAPABILITY_REVISION_FILE);
    std::fs::create_dir(&blocked).expect("something in the place the revision is written to");
    let profile = match daemon.controller.default_profile().await {
        kr_protocol::identity::WorkerProfile::HeadlessUser => {
            kr_protocol::identity::WorkerProfile::DesktopBound
        }
        _ => kr_protocol::identity::WorkerProfile::HeadlessUser,
    };
    daemon
        .controller
        .apply_configuration(&Change::WorkerProfile(profile))
        .await
        .expect_err("the evidence taken under the old profile cannot be replaced");
    // The ceiling widens while that effect is still owed. The wider ceiling decides requests from
    // here on; the document this host finished accepting is still the one that withholds viewing.
    let mut with_viewing = without_viewing();
    with_viewing.push(ActionRight::SessionView.as_str().to_owned());
    let failed = daemon
        .controller
        .apply_configuration(&Change::GrantRights(Some(with_viewing)))
        .await
        .expect_err("the profile's effect still fails");
    assert!(
        failed.to_string().contains("is not in force"),
        "the caller is told the edit is not in force: {failed}"
    );

    // A device connects under the wider ceiling, and its subscription runs.
    let session = connect(daemon, &device, &record).await;
    let attached = attach(&session, host.environment_id, session_id).await;
    let mut input = Typing::open(&session, host.environment_id, session_id, attached.typing)
        .await
        .expect("the input lane opens");
    let seen = type_and_observe(
        &session,
        &mut input,
        host.environment_id,
        session_id,
        attached.typing,
        MARKER_COMMAND,
    )
    .await;
    assert!(seen.contains(MARKER));

    std::fs::remove_dir(&blocked).expect("the fault is cleared");
    SubscribedUnderAFailedWidening {
        local,
        session_id,
        device,
        record,
        session,
    }
}

/// Asserts that a device's connection has been ended rather than answered.
async fn ended(session: &Session, session_id: SessionId, why: &str) {
    let refused = session
        .read::<_, SessionReadResult>(Method::SessionRead, &SessionReadParams { session_id })
        .await
        .expect_err(why);
    assert_eq!(
        refused.code(),
        ErrorCode::ResourceUnavailable,
        "{why}: the connection is ended rather than answered: {refused}"
    );
}

/// KR-REQ-26.15: a narrowing is measured against the rights ceiling in force, not only against
/// the document this host last finished accepting.
///
/// The two part after an edit whose ceiling went into force while an effect after it failed.
/// Narrowing back to exactly what the accepted document said still withdraws viewing from the
/// device that subscribed under the wider ceiling, so its connection and subscription are fenced
/// before the narrowing is acknowledged.
#[ignore = "launches a worker process; run through scripts/end-to-end.sh"]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_narrowing_after_a_failed_widening_fences_the_subscription_the_widening_admitted() {
    let host = Host::create();
    let owner = DeviceKeys::generate().expect("owner keys");
    let daemon = host.start(loopback(), &owner).await;
    let widened = subscribed_under_a_failed_widening(&host, &daemon, &owner).await;
    let session_id = widened.session_id;

    let applied = daemon
        .controller
        .apply_configuration(&Change::GrantRights(Some(without_viewing())))
        .await
        .expect("the narrowing is acknowledged");
    assert!(
        applied.fences_dispatch,
        "withdrawing what the ceiling in force allowed owes a fence"
    );
    assert!(applied.barrier_holds);
    // Acknowledged means fenced.
    ended(
        &widened.session,
        session_id,
        "the connection admitted under the wider ceiling is fenced",
    )
    .await;
    widened.session.close();

    // A new connection is decided under the narrow ceiling.
    let session = connect(&daemon, &widened.device, &widened.record).await;
    let refused = session
        .read::<_, SessionReadResult>(Method::SessionRead, &SessionReadParams { session_id })
        .await
        .expect_err("viewing is withheld");
    assert!(
        refused
            .to_string()
            .contains("this host's configuration removes session.view"),
        "{refused}"
    );
    session.close();

    // The fence withdrew the owner's connection as well, like every connection admitted under
    // the revision it replaced, so the owner closes the session on a new one.
    drop(widened.local);
    let mut local = host.client().await;
    close_session(&mut local, &host, session_id).await;
    daemon.stop().await;
}

/// KR-REQ-26.15: a fence a narrowing owed and could not raise stays owed until one is raised.
///
/// The narrowing comes while the registry refuses the revision's write, so its debt is written and
/// the ceiling narrows, the revision cannot advance, and the edit is not acknowledged. Once the
/// write is taken again, the same document read again moves nothing, against the document
/// accepted or against the ceiling in force, and the fence it owes is raised all the same: the
/// revision advances and the subscription admitted under the wider ceiling ends.
#[ignore = "launches a worker process; run through scripts/end-to-end.sh"]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fence_a_narrowing_could_not_raise_is_raised_by_the_next_reading() {
    let host = Host::create();
    let owner = DeviceKeys::generate().expect("owner keys");
    let daemon = host.start(loopback(), &owner).await;
    let widened = subscribed_under_a_failed_widening(&host, &daemon, &owner).await;
    let session_id = widened.session_id;
    let before = daemon
        .controller
        .authority_revision()
        .await
        .expect("the revision in force");

    // The registry refuses the revision's write, as a full disk would. Every other write goes on,
    // the ceiling's debt among them, so the ceiling narrows and only its fence cannot be raised.
    // Locking the whole registry instead would stop the debt, and with it the ceiling, first.
    let blocker = rusqlite::Connection::open(host.paths().registry_database())
        .expect("a second connection to this environment's registry");
    blocker
        .execute_batch(
            "CREATE TRIGGER refuse_revision BEFORE UPDATE OF authority_revision ON environment
             BEGIN SELECT RAISE(ABORT, 'no room'); END;",
        )
        .expect("the revision's write is refused");
    let unfenced = daemon
        .controller
        .apply_configuration(&Change::GrantRights(Some(without_viewing())))
        .await
        .expect_err("a narrowing whose fence cannot be raised is not acknowledged");
    assert!(
        unfenced
            .to_string()
            .contains("dispatch could not be fenced"),
        "{unfenced}"
    );

    blocker
        .execute_batch("DROP TRIGGER refuse_revision;")
        .expect("the revision's write is taken again");
    drop(blocker);
    let effective = daemon.controller.effective_configuration().await;
    assert!(
        effective.not_in_force.0.is_none(),
        "the next reading raised the fence: {:?}",
        effective.not_in_force
    );
    let after = daemon
        .controller
        .authority_revision()
        .await
        .expect("the revision in force");
    assert!(after > before, "the revision advanced once it could");
    ended(
        &widened.session,
        session_id,
        "the connection admitted under the wider ceiling is fenced",
    )
    .await;
    widened.session.close();

    drop(widened.local);
    let mut local = host.client().await;
    close_session(&mut local, &host, session_id).await;
    daemon.stop().await;
}

/// KR-REQ-27.05, expired grants: a grant this host's clock floor has passed has expired, whatever
/// the deadline its connection anchored still says.
///
/// Another decision on this host read a wall clock past the grant's expiry, and the floor moved
/// with it. The next request the device makes finds the grant expired: the connection is ended
/// with its subscription, the expiry is written down, and the device cannot come back on another
/// connection.
#[ignore = "launches a worker process; run through scripts/end-to-end.sh"]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_grant_the_clock_floor_expired_ends_the_subscription_and_stays_expired() {
    let host = Host::create();
    let owner = DeviceKeys::generate().expect("owner keys");
    let daemon = host.start(loopback(), &owner).await;
    let mut local = host.client().await;
    let created = create(&mut local, &host).await;
    let session_id = created.session.session_id;
    let device = Device::create(&loopback()).await;
    let record = pair(&daemon, &device, &owner).await;
    let GrantExpiry::At { expires_at_ms } = record.grant.expiry else {
        panic!("a session invitation expires");
    };

    let session = connect(&daemon, &device, &record).await;
    let attached = attach(&session, host.environment_id, session_id).await;
    let mut input = Typing::open(&session, host.environment_id, session_id, attached.typing)
        .await
        .expect("the input lane opens");
    let seen = type_and_observe(
        &session,
        &mut input,
        host.environment_id,
        session_id,
        attached.typing,
        MARKER_COMMAND,
    )
    .await;
    assert!(seen.contains(MARKER));

    // The deadline this connection anchored when it was admitted is still a day away.
    daemon
        .controller
        .update_policy(|policy| policy.observe_utc(expires_at_ms.get() + 1))
        .expect("the floor moves past the grant's expiry");

    let refused = session
        .read::<_, SessionReadResult>(Method::SessionRead, &SessionReadParams { session_id })
        .await
        .expect_err("the grant has expired by the floor");
    assert_eq!(
        refused.code(),
        ErrorCode::ResourceUnavailable,
        "the connection and its subscription are ended rather than answered: {refused}"
    );
    let stored = daemon
        .controller
        .devices()
        .devices()
        .expect("reads the devices")
        .into_iter()
        .find(|stored| stored.device_id == record.device_id)
        .expect("the device's record");
    assert!(
        stored.expired_at_ms.is_some(),
        "the expiry is written where a later connection is admitted from: {stored:?}"
    );
    let again = pairing_calls::connect_until_answered(
        &device.endpoint,
        host_addr_of(&daemon),
        &device.paired_identity(record.device_id),
        &host_paired_record(&daemon),
    )
    .await;
    assert!(
        again.is_err(),
        "an expired device's endpoint has no paired record to authorise"
    );

    session.close();
    close_session(&mut local, &host, session_id).await;
    daemon.stop().await;
}

/// What the shell prints every fifth of a second once `TICKING_COMMAND` runs.
const TICK: &str = "kalareach-tick";

/// A loop in the shell's foreground, so its output keeps arriving and closing the session ends it.
/// Printed through a format string, so the echo of the command itself does not match `TICK`.
const TICKING_COMMAND: &str = "while :; do printf 'kala%s-tick\\n' reach; sleep 0.2; done\n";

/// A subscription is decided again before each batch this host writes to it, so a bounded
/// offline policy that lapses stops the output of one that is running.
///
/// The connection ends and the grant is left as it was: no expiry is written, the device connects
/// again, and the request it makes there is refused and told why.
#[ignore = "launches a worker process; run through scripts/end-to-end.sh"]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lapsed_offline_bound_stops_a_running_subscription_and_leaves_the_grant() {
    let host = Host::create();
    let owner = DeviceKeys::generate().expect("owner keys");
    let daemon = host.start(loopback(), &owner).await;
    let mut local = host.client().await;
    let created = create(&mut local, &host).await;
    let session_id = created.session.session_id;
    let device = Device::create(&loopback()).await;
    let record = pair(&daemon, &device, &owner).await;

    let session = connect(&daemon, &device, &record).await;
    let attached = attach(&session, host.environment_id, session_id).await;
    let mut input = Typing::open(&session, host.environment_id, session_id, attached.typing)
        .await
        .expect("the input lane opens");
    let seen = type_and_observe(
        &session,
        &mut input,
        host.environment_id,
        session_id,
        attached.typing,
        MARKER_COMMAND,
    )
    .await;
    assert!(seen.contains(MARKER));
    let mut events = session.events();
    input
        .type_bytes(
            kr_protocol::ids::InputLeaseEpoch::new(1),
            TICKING_COMMAND.as_bytes(),
        )
        .await
        .expect("the loop is typed");
    received_without_applying(&mut events, TICK).await;

    // The owner chooses a bounded offline policy with no synchronisation to measure from, so
    // personal remote access is outside its bound at once.
    daemon
        .controller
        .update_policy(|policy| {
            policy.set_offline_validity(Some(kr_protocol::sharing::OfflineValidityPolicy {
                maximum_offline_ms: DurationMs::new(60_000),
                last_synchronised_at_ms: Nullable::null(),
            }));
        })
        .expect("the owner's choice is recorded");

    // The next batch the loop prints is not written, and the connection goes with it. Until
    // then a request on it is refused and told why.
    let deadline = tokio::time::Instant::now() + PATIENCE;
    loop {
        let refused = session
            .read::<_, SessionReadResult>(Method::SessionRead, &SessionReadParams { session_id })
            .await
            .expect_err("nothing is served outside the offline bound");
        if refused.code() == ErrorCode::ResourceUnavailable {
            break;
        }
        assert!(
            refused
                .to_string()
                .contains("offline-validity policy has lapsed"),
            "{refused}"
        );
        assert!(
            tokio::time::Instant::now() < deadline,
            "the running subscription's output was never stopped"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    session.close();

    // Nothing about the grant ended.
    let stored = daemon
        .controller
        .devices()
        .devices()
        .expect("reads the devices")
        .into_iter()
        .find(|stored| stored.device_id == record.device_id)
        .expect("the device's record");
    assert!(
        stored.is_paired(),
        "no expiry and no revocation is written for a lapsed bound: {stored:?}"
    );
    let session = connect(&daemon, &device, &record).await;
    let refused = session
        .read::<_, SessionReadResult>(Method::SessionRead, &SessionReadParams { session_id })
        .await
        .expect_err("still outside the bound");
    assert_eq!(refused.code(), ErrorCode::PermissionDenied, "{refused}");
    assert!(
        refused
            .to_string()
            .contains("offline-validity policy has lapsed"),
        "the device is told why: {refused}"
    );
    session.close();

    close_session(&mut local, &host, session_id).await;
    daemon.stop().await;
}

/// The clocks of a daemon that a test moves by hand: a continuous clock that starts at zero, and a
/// wall clock that reads the machine's, offset by what the test has let pass.
struct Moved {
    continuous: ManualClock,
    offset: Arc<AtomicI64>,
}

impl Moved {
    fn new() -> Self {
        Self {
            continuous: ManualClock::new(),
            offset: Arc::new(AtomicI64::new(0)),
        }
    }

    /// The clocks to start a daemon on.
    fn clocks(&self) -> Clocks {
        let offset = Arc::clone(&self.offset);
        Clocks {
            continuous: Arc::new(self.continuous.clone()),
            wall: WallClock::from_fn(move || {
                kr_ipc::now_ms()
                    .get()
                    .saturating_add_signed(offset.load(Ordering::SeqCst))
            }),
        }
    }

    /// The daemon's reading of UTC, in milliseconds.
    fn now_ms(&self) -> u64 {
        kr_ipc::now_ms()
            .get()
            .saturating_add_signed(self.offset.load(Ordering::SeqCst))
    }

    /// Lets `minutes` pass on both clocks, as time does.
    fn pass(&self, minutes: u64) {
        let by = minutes * organisation_support::MINUTE_MS;
        self.continuous.advance(Duration::from_millis(by));
        self.offset
            .fetch_add(i64::try_from(by).expect("a short time"), Ordering::SeqCst);
    }
}

/// The rights of a member's grant and of each lease signed for it: the most an organisation's owner
/// role may hold that a session needs.
const MEMBER_RIGHTS: [ActionRight; 3] = [
    ActionRight::SessionView,
    ActionRight::TerminalInput,
    ActionRight::SessionClose,
];

/// Whether `error` is the host's answer, which leaves its connection up, and not the client's own
/// connection having ended.
fn answered_by_the_host(error: &kr_client::ClientError) -> bool {
    matches!(
        error,
        kr_client::ClientError::Host(_) | kr_client::ClientError::Refused { .. }
    )
}

/// Asserts that the host refused a request for want of a membership lease that has ended.
fn refused_for_the_lease(error: &kr_client::ClientError) {
    assert_eq!(error.code(), ErrorCode::PermissionDenied, "{error}");
    assert!(
        error.to_string().contains("membership lease has expired"),
        "the refusal names the lease: {error}"
    );
}

/// A host enrolled in an organisation, a running session on it, and a member's device paired
/// under a grant that answers to the organisation, on clocks the test moves.
///
/// The organisation is a stand-in that signs with real keys: it issues the leases and publishes
/// the chain, which is all the managed service does for the host. `start` presents no lease; a
/// test does, with [`Membership::present`].
struct Membership {
    daemon: RunningDaemon,
    moved: Moved,
    organisation: organisation_support::Organisation,
    account: kr_protocol::ids::AccountId,
    device: Device,
    record: DeviceRecord,
    session_id: SessionId,
    // Declared last: the directory is removed after every field above has let go of its files.
    host: Host,
}

impl Membership {
    async fn start() -> Self {
        let host = Host::create();
        let owner = DeviceKeys::generate().expect("owner keys");
        let moved = Moved::new();
        let daemon = host
            .start_on_clocks(loopback(), &owner, moved.clocks())
            .await;
        let environment_id = host.environment_id;

        // The owner enrols the host in the organisation through a confirmation, the way a person
        // does.
        let day_ms = 24 * 60 * organisation_support::MINUTE_MS;
        let organisation = organisation_support::Organisation::new(
            0x21,
            moved.now_ms().saturating_sub(2 * day_ms),
        );
        let params = OrganisationEnrolParams {
            authority: organisation.authority(moved.now_ms() - 1_000),
        };
        let mut local = host.client().await;
        pairing_calls::confirm_subject(
            environment_id,
            &mut local,
            ConfirmationSubject::EnrolOrganisation(Box::new(params.clone())),
            &pairing_calls::Signer::OwnerDevice(&owner),
        )
        .await
        .expect("the owner confirms the chain");
        let enrolled: OrganisationEnrolResult = pairing_calls::mutate_as(
            environment_id,
            &mut local,
            ActionId::new(kr_ipc::new_uuid()),
            Method::OrganisationEnrol,
            &params,
        )
        .await
        .expect("the host enrols");

        let created = create(&mut local, &host).await;
        let device = Device::create(&loopback()).await;
        let record = pair_with(
            &daemon,
            &device,
            &owner,
            ProposedGrant {
                actions: MEMBER_RIGHTS.into_iter().collect(),
                organisation: Nullable::some(OrganisationRequirement {
                    organisation_id: organisation.organisation_id,
                    policy_revision: enrolled.enrolment_revision,
                }),
                ..proposal()
            },
        )
        .await;
        Self {
            host,
            daemon,
            moved,
            organisation,
            account: organisation_support::member("ada"),
            device,
            record,
            session_id: created.session.session_id,
        }
    }

    fn environment_id(&self) -> EnvironmentId {
        self.host.environment_id
    }

    /// A connection of the member's device, with an action window of its own.
    async fn connect(&self) -> Session {
        connect(&self.daemon, &self.device, &self.record).await
    }

    /// Presents a lease the organisation signs now, on `session`, as a member's client does.
    async fn present(&self, session: &Session) -> MembershipPresentResult {
        let lease = self.organisation.lease(
            1,
            &self.account,
            *self.device.keys.authorisation.public(),
            self.moved.now_ms(),
            &MEMBER_RIGHTS,
        );
        session
            .mutate(
                Method::MembershipPresent,
                ActionTarget::environment(self.environment_id()),
                None,
                &ParamsValue::empty(),
                &MembershipPresentParams {
                    lease,
                    authority: Nullable::null(),
                },
                DurationMs::new(120_000),
            )
            .await
            .expect("the host settles the presentation")
            .to_typed()
            .expect("the answer of the method")
    }

    /// Reads the session the member's device was given a grant to.
    async fn read(&self, session: &Session) -> kr_client::Result<SessionReadResult> {
        session
            .read(
                Method::SessionRead,
                &SessionReadParams {
                    session_id: self.session_id,
                },
            )
            .await
    }

    /// Ends the session and the daemon. The owner's connection is a new one, because the clocks
    /// have moved since any it held before.
    async fn finish(self) {
        let mut local = self.host.client().await;
        close_session(&mut local, &self.host, self.session_id).await;
        self.daemon.stop().await;
    }
}

/// A loop in the shell's foreground that prints `TICK` every fifth of a second and, once the test
/// has written a file, that file's content beside it. What the test writes is then something the
/// member can be sent that was printed after the test wrote it, and not before.
///
/// Printed through format strings, so the echo of the command itself matches neither.
fn flag_loop(flag: &Path) -> String {
    format!(
        "while :; do printf 'kala%s-tick\\n' reach; if [ -f {path} ]; then \
         printf 'kala%s-flag-%s\\n' reach \"$(cat {path})\"; fi; sleep 0.2; done\n",
        path = kr_worker::testing::shell_quoted(flag)
    )
}

/// KR-REQ-17.54: a running subscription of a member's device ends when the membership lease it was
/// admitted under runs out, and nothing about the grant ends with it.
///
/// A real host, a real worker and a real shell, on a continuous clock and a wall clock the test
/// moves. A member whose grant answers to an organisation presents a lease, attaches to a session
/// and follows its output while the shell prints. The device renews at ten minutes, so the first
/// lease's end at fifteen passes with output still flowing: it is the renewal that serves it, and
/// time alone does not end anything. After the renewal's end the next batch is not written and the
/// connection goes, with the grant as it was: the device connects again, is refused for want of a
/// lease although its transport is up, and is served by the next lease it presents.
#[ignore = "launches a worker process; run through scripts/end-to-end.sh"]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_members_running_subscription_ends_with_its_lease_and_a_new_lease_serves_the_device_again()
 {
    let world = Membership::start().await;
    let environment_id = world.environment_id();
    let session_id = world.session_id;

    // The first lease serves the device, and it follows the shell's output.
    let session = world.connect().await;
    world.present(&session).await;
    let attached = attach(&session, environment_id, session_id).await;
    let mut input = Typing::open(&session, environment_id, session_id, attached.typing)
        .await
        .expect("the input lane opens");
    let seen = type_and_observe(
        &session,
        &mut input,
        environment_id,
        session_id,
        attached.typing,
        MARKER_COMMAND,
    )
    .await;
    assert!(seen.contains(MARKER));
    let mut events = session.events();
    let flag = world.host.tree().root().join("flag");
    input
        .type_bytes(
            kr_protocol::ids::InputLeaseEpoch::new(1),
            flag_loop(&flag).as_bytes(),
        )
        .await
        .expect("the loop is typed");
    received_without_applying(&mut events, TICK).await;

    // A renewal at ten minutes, on a connection of its own, carries the device past the first
    // lease's end. What the device is sent after that end proves the renewal, not the clock, is
    // what serves it.
    world.moved.pass(10);
    let renewing = world.connect().await;
    world.present(&renewing).await;
    renewing.close();
    world.moved.pass(6);
    std::fs::write(&flag, "past-the-first-lease").expect("the flag is written");
    received_without_applying(&mut events, "kalareach-flag-past-the-first-lease").await;

    // No renewal comes. The renewal's end passes, and the next batch the shell prints is not
    // written to the device. Until then a request on the connection is refused for the lease.
    world.moved.pass(10);
    std::fs::write(&flag, "after-the-last-lease").expect("the flag is written");
    // The connection's end is the condition. Each read is answered, so the loop is paced by the
    // host, and a refusal from the host is not the end: only the client's own connection ending is.
    tokio::time::timeout(PATIENCE, async {
        loop {
            match world.read(&session).await {
                Ok(_) => panic!("a read was served after the last lease ran out"),
                Err(refused) if answered_by_the_host(&refused) => {
                    refused_for_the_lease(&refused);
                    tokio::task::yield_now().await;
                }
                Err(_ended) => break,
            }
        }
    })
    .await
    .expect("the running subscription's output was never stopped");
    let mut after = String::new();
    while let Ok(notification) = events.try_recv() {
        if notification.event_type.as_str() == "session.output" {
            let event: OutputEvent = notification.payload.to_typed().expect("an output event");
            after.push_str(&String::from_utf8_lossy(event.bytes.as_slice()));
        }
    }
    assert!(
        !after.contains("kalareach-flag-after-the-last-lease"),
        "nothing printed after the lease ran out reached the device: {after:?}"
    );
    session.close();

    // The grant is as it was: no expiry and no revocation is written for a lapsed lease.
    let stored = world
        .daemon
        .controller
        .devices()
        .devices()
        .expect("reads the devices")
        .into_iter()
        .find(|stored| stored.device_id == world.record.device_id)
        .expect("the device's record");
    assert!(
        stored.is_paired() && stored.expired_at_ms.is_none(),
        "{stored:?}"
    );

    // The device connects again. Its transport is up and the host refuses it for want of a lease;
    // the next lease it presents serves it the session again.
    let again = world.connect().await;
    let refused = world.read(&again).await.expect_err("no lease is in force");
    refused_for_the_lease(&refused);
    world.present(&again).await;
    let read = world
        .read(&again)
        .await
        .expect("the session is read under the new lease");
    assert_eq!(read.session.session_id, session_id);
    again.close();

    world.finish().await;
}

/// KR-REQ-17.54: a read and a mutation sent after a membership lease has run out are refused on a
/// connection that is still up, and the same connection serves the device again once it presents
/// a new lease.
///
/// Section 17 has expired membership block further organisation-mediated reads and mutations even
/// if the transport remains connected, so the block does not wait for the transport to close. No
/// subscription is running here, so nothing but the lease decides: a real host with a real session
/// behind it, a connection opened a minute before the lease's end, and a read of the session and
/// an attach to it, which the worker serves, each answered before the end and refused after it.
#[ignore = "launches a worker process; run through scripts/end-to-end.sh"]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_members_read_and_mutation_are_refused_on_a_connection_that_stays_up_once_its_lease_ends()
{
    let world = Membership::start().await;
    let environment_id = world.environment_id();
    let session_id = world.session_id;

    let first = world.connect().await;
    world.present(&first).await;
    first.close();

    // A minute before the lease ends, on a connection opened then, the session is read and
    // attached to.
    world.moved.pass(14);
    let session = world.connect().await;
    world.read(&session).await.expect("a read under the lease");
    attach_one(
        &session,
        environment_id,
        session_id,
        &[AttachmentCapability::ObserveTerminal],
    )
    .await;

    // The lease ends. The connection and its action window are still there, and the host answers
    // both requests on it with a refusal for the lease.
    world.moved.pass(2);
    let refused = world
        .read(&session)
        .await
        .expect_err("a read after the lease ended");
    refused_for_the_lease(&refused);
    let refused = session
        .mutate(
            Method::SessionAttach,
            ActionTarget {
                environment_id,
                session_id: Nullable::some(session_id),
                session_epoch: Nullable::some(kr_protocol::ids::SessionEpoch::V1),
                application_instance_id: Nullable::null(),
                agent_binding_revision: Nullable::null(),
            },
            None,
            &ParamsValue::empty(),
            &SessionAttachParams {
                session_id,
                mode: AttachMode::Semantic,
                claim_geometry: false,
                dimensions: Nullable::null(),
                terminal_profile_id: Nullable::null(),
                requested: [AttachmentCapability::ObserveTerminal]
                    .into_iter()
                    .collect(),
            },
            DurationMs::new(120_000),
        )
        .await
        .expect_err("a mutation after the lease ended");
    refused_for_the_lease(&refused);

    // The same connection serves the device again with the next lease it presents.
    world.present(&session).await;
    world
        .read(&session)
        .await
        .expect("the connection that stayed up serves the read again");
    session.close();

    world.finish().await;
}

/// A host enrolled in an organisation and, once `make_exclusive` has run, exclusively
/// organisation-managed, with a running session whose worker the test reaches directly, as
/// `kr attach` does.
///
/// The organisation is a stand-in that signs with real keys. The clocks are the machine's own: the
/// worker reads the machine's clock, so a lease that ends is a lease of a few real seconds, and the
/// tests wait on a condition and never on a measured delay.
struct Exclusive {
    daemon: RunningDaemon,
    owner: DeviceKeys,
    organisation: organisation_support::Organisation,
    session_id: SessionId,
    display: kr_protocol::session::DisplayNumber,
    // Declared last: the directory is removed after every field above has let go of its files.
    host: Host,
}

/// How long a lease the tests present lasts. The host ends a lease five seconds early on its
/// continuous clock, so this leaves it about fifteen seconds of use.
const SHORT_LEASE_MS: u64 = 20_000;

impl Exclusive {
    async fn start() -> Self {
        let host = Host::create();
        let owner = DeviceKeys::generate().expect("owner keys");
        let daemon = host.start(loopback(), &owner).await;
        let day_ms = 24 * 60 * organisation_support::MINUTE_MS;
        let now = kr_ipc::now_ms().get();
        let organisation =
            organisation_support::Organisation::new(0x21, now.saturating_sub(2 * day_ms));
        let params = OrganisationEnrolParams {
            authority: organisation.authority(now - 1_000),
        };
        let mut local = host.client().await;
        pairing_calls::confirm_subject(
            host.environment_id,
            &mut local,
            ConfirmationSubject::EnrolOrganisation(Box::new(params.clone())),
            &pairing_calls::Signer::OwnerDevice(&owner),
        )
        .await
        .expect("the owner confirms the chain");
        let _: OrganisationEnrolResult = pairing_calls::mutate_as(
            host.environment_id,
            &mut local,
            ActionId::new(kr_ipc::new_uuid()),
            Method::OrganisationEnrol,
            &params,
        )
        .await
        .expect("the host enrols");
        let created = create(&mut local, &host).await;
        Self {
            host,
            daemon,
            owner,
            organisation,
            session_id: created.session.session_id,
            display: created.session.display_number,
        }
    }

    /// The owner makes the host exclusively organisation-managed, on an owner device's
    /// confirmation, and is answered once the barrier has run.
    async fn make_exclusive(&self) {
        self.set_exclusive(true).await;
    }

    /// The owner ends exclusive organisation management, on an owner device's confirmation.
    async fn make_open(&self) {
        self.set_exclusive(false).await;
    }

    async fn set_exclusive(&self, exclusive: bool) {
        let mut local = self.host.client().await;
        pairing_calls::confirm_subject(
            self.host.environment_id,
            &mut local,
            ConfirmationSubject::SetExclusiveManagement { exclusive },
            &pairing_calls::Signer::OwnerDevice(&self.owner),
        )
        .await
        .expect("the owner device confirms");
        let _: kr_protocol::organisation::OrganisationExclusiveSetResult =
            pairing_calls::mutate_as(
                self.host.environment_id,
                &mut local,
                ActionId::new(kr_ipc::new_uuid()),
                Method::OrganisationExclusiveSet,
                &kr_protocol::organisation::OrganisationExclusiveSetParams { exclusive },
            )
            .await
            .expect("the host takes the owner's change");
    }

    /// A new connection to the worker of `display`, as `kr attach` makes one.
    async fn worker_of(&self, display: kr_protocol::session::DisplayNumber) -> LocalClient {
        LocalClient::connect(
            &self
                .host
                .paths()
                .worker_endpoint(display)
                .expect("the worker's endpoint"),
            LocalClientKind::Cli,
            build(),
        )
        .await
        .expect("connects to the worker")
    }

    /// The owner's local connection to the daemon.
    async fn local(&self) -> LocalClient {
        self.host.client().await
    }

    /// Presents a lease that lasts `lifetime_ms`, signed for the host's own local owner.
    async fn present(&self, lifetime_ms: u64) {
        let mut local = self.local().await;
        let listed: kr_protocol::organisation::OrganisationListResult = pairing_calls::read(
            &mut local,
            Method::OrganisationList,
            &kr_protocol::organisation::OrganisationListParams::default(),
        )
        .await
        .expect("the host lists what it holds");
        let account = organisation_support::member("owner");
        let lease = self.organisation.sign(
            1,
            self.organisation.payload(
                1,
                &account,
                listed.host_device.authorisation_key,
                kr_ipc::now_ms().get(),
                lifetime_ms,
                &[ActionRight::SessionView],
            ),
        );
        let _: MembershipPresentResult = pairing_calls::mutate_as(
            self.host.environment_id,
            &mut local,
            ActionId::new(kr_ipc::new_uuid()),
            Method::MembershipPresent,
            &MembershipPresentParams {
                lease,
                authority: Nullable::null(),
            },
        )
        .await
        .expect("the host takes the lease for its local owner");
    }

    async fn finish(self) {
        let mut local = self.host.client().await;
        close_session(&mut local, &self.host, self.session_id).await;
        self.daemon.stop().await;
    }
}

/// What a worker answers to a read of its session.
async fn worker_read(
    worker: &mut LocalClient,
    session_id: SessionId,
) -> std::result::Result<ParamsValue, kr_protocol::error::ProtocolError> {
    worker
        .request(Method::SessionRead, &SessionReadParams { session_id })
        .await
        .expect("the worker answers")
}

/// Asserts that a worker refused a read because of the local owner's lease.
fn refused_for_the_owners_lease(
    answer: &std::result::Result<ParamsValue, kr_protocol::error::ProtocolError>,
) {
    let error = answer.as_ref().expect_err("the read is refused");
    assert_eq!(error.code, ErrorCode::PermissionDenied, "{error:?}");
    assert!(
        error.message.contains("exclusively organisation-managed")
            || error.message.contains("not yet told this session"),
        "the refusal names the lease: {error:?}"
    );
}

/// Waits until `check` holds, which must happen before the deadline.
async fn eventually(what: &str, mut check: impl AsyncFnMut() -> bool) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    while !check().await {
        assert!(
            tokio::time::Instant::now() < deadline,
            "it did not happen: {what}"
        );
        tokio::task::yield_now().await;
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// KR-REQ-17.54: on a host that is exclusively organisation-managed, the local owner answers to a
/// membership lease like a member, at the session's worker as at the daemon's door.
///
/// A real host, a real worker, a real shell. Making the host exclusive is answered once the worker
/// holds the bound, so the first read at the worker afterwards, on a connection made before it, is
/// refused with no wait. What recovers the host and what only ends access is served throughout.
/// A lease presented at the local socket serves both doors; its end, decided by the worker's own
/// clock, refuses the next read on the connection that stayed up; a new lease serves it again.
#[ignore = "launches a worker process; run through scripts/end-to-end.sh"]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_exclusive_host_holds_its_local_owner_to_a_lease_at_the_worker_and_at_the_daemon() {
    let world = Exclusive::start().await;
    let mut before = world.worker_of(world.display).await;
    worker_read(&mut before, world.session_id)
        .await
        .expect("a host that is not exclusive serves its local owner as it always did");

    world.make_exclusive().await;

    // The enablement was answered, so the worker holds the bound: no waiting.
    refused_for_the_owners_lease(&worker_read(&mut before, world.session_id).await);
    let mut after = world.worker_of(world.display).await;
    refused_for_the_owners_lease(&worker_read(&mut after, world.session_id).await);

    // The daemon's door holds a held method and serves what recovers the host.
    let mut local = world.local().await;
    let refused = local
        .mutate(
            Method::SessionCreate,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(world.host.environment_id),
            &create_params(world.host.environment_id, world.host.tree().root()),
        )
        .await
        .expect("the daemon answers")
        .expect_err("a held method is refused at the door");
    assert_eq!(refused.code, ErrorCode::PermissionDenied, "{refused:?}");
    assert!(
        refused.message.contains("not live") && !refused.message.contains("withheld"),
        "nothing was done, and the refusal says the lease is not live and not that a result was \
         withheld: {refused:?}"
    );
    let _: kr_protocol::hostinfo::HostInfoResult =
        pairing_calls::read(&mut local, Method::HostInfo, &())
            .await
            .expect("what only reads the host's own identity is served");
    let listed: kr_protocol::organisation::OrganisationListResult = pairing_calls::read(
        &mut local,
        Method::OrganisationList,
        &kr_protocol::organisation::OrganisationListParams::default(),
    )
    .await
    .expect("the recovery set is served");
    assert!(listed.exclusive);
    assert!(
        listed.workers_without_local_enforcement.is_empty(),
        "every worker of this host holds the bound: {:?}",
        listed.workers_without_local_enforcement
    );
    // The session's own tooling is not held: the terminal guard's probe, from outside every
    // session, is told so by the worker and not refused for the lease.
    let tooling = after
        .request(
            Method::QuestionReadOwn,
            &kr_protocol::question::QuestionReadOwnParams {
                session_id: world.session_id,
                question_id: kr_protocol::ids::QuestionId::new(kr_ipc::new_uuid()),
                caller_token: kr_protocol::question::CallerToken::new(vec![
                    0;
                    kr_protocol::question::CALLER_TOKEN_BYTES
                ]),
                wait_ms: Nullable::null(),
            },
        )
        .await
        .expect("the worker answers")
        .expect_err("a process outside every session has no question");
    assert_eq!(tooling.code, ErrorCode::NotInKrSession, "{tooling:?}");

    // A lease presented at the local socket serves both doors, and its end refuses the worker.
    world.present(SHORT_LEASE_MS).await;
    eventually("the worker serves the local owner", async || {
        worker_read(&mut before, world.session_id).await.is_ok()
    })
    .await;
    eventually(
        "the lease ends at the worker, on the same connection",
        async || {
            worker_read(&mut before, world.session_id)
                .await
                .is_err_and(|error| error.message.contains("lease has ended"))
        },
    )
    .await;
    world.present(SHORT_LEASE_MS).await;
    eventually("a new lease serves the same connection again", async || {
        worker_read(&mut before, world.session_id).await.is_ok()
    })
    .await;

    drop(local);
    world.finish().await;
}

/// KR-REQ-17.54: ending exclusive management serves the local owner again with no lease, at both
/// doors, and turning it on again closes both again.
///
/// Each change is answered once every worker holds the bound it makes, so the first read after
/// either, on a connection made before it, is answered with no wait.
#[ignore = "launches a worker process; run through scripts/end-to-end.sh"]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ending_exclusive_management_serves_the_local_owner_without_a_lease_and_turning_it_on_closes_it_again()
 {
    let world = Exclusive::start().await;
    let mut window = world.worker_of(world.display).await;
    world.make_exclusive().await;
    refused_for_the_owners_lease(&worker_read(&mut window, world.session_id).await);

    // Ending exclusive management is answered at once, and the workers are told as the host's
    // next pass reaches them, so they are waited for.
    world.make_open().await;
    eventually(
        "the connection that was refused is served with no lease",
        async || worker_read(&mut window, world.session_id).await.is_ok(),
    )
    .await;
    let mut local = world.local().await;
    let created = create(&mut local, &world.host).await;
    let mut other = world.worker_of(created.session.display_number).await;
    eventually(
        "a session made at the open host's door is served",
        async || {
            worker_read(&mut other, created.session.session_id)
                .await
                .is_ok()
        },
    )
    .await;

    world.make_exclusive().await;
    refused_for_the_owners_lease(&worker_read(&mut window, world.session_id).await);
    refused_for_the_owners_lease(&worker_read(&mut other, created.session.session_id).await);
    drop(local);
    world.make_open().await;
    let mut local = world.local().await;
    close_session(&mut local, &world.host, created.session.session_id).await;
    drop(local);
    world.finish().await;
}

/// KR-REQ-17.54: a lease the owner presents that ends sooner than the one before it ends the local
/// owner's access at the worker when the new lease does.
///
/// The host's own clocks decide it, and the worker's decide it again: nothing waits for the
/// longer lease the shorter one replaced.
#[ignore = "launches a worker process; run through scripts/end-to-end.sh"]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_shorter_renewal_ends_the_local_owners_access_at_the_worker_when_the_new_lease_does() {
    let world = Exclusive::start().await;
    let mut window = world.worker_of(world.display).await;
    world.make_exclusive().await;

    world.present(10 * SHORT_LEASE_MS).await;
    eventually("the long lease serves the worker", async || {
        worker_read(&mut window, world.session_id).await.is_ok()
    })
    .await;
    // Eight seconds is three past the host's five-second margin.
    world.present(8_000).await;
    eventually("the shorter lease ends at the worker", async || {
        worker_read(&mut window, world.session_id)
            .await
            .is_err_and(|error| error.message.contains("lease has ended"))
    })
    .await;
    world.finish().await;
}

// Ignored by default: this suite starts real processes, and the binary it launches is built by
// `scripts/end-to-end.sh`, which runs it with `--include-ignored`. A suite that skipped itself
// silently when that binary was absent would report a pass for something it never ran.
/// KR-REQ-05.02: a paired device reaches a session over the network through the control daemon,
/// and reads the same session a local client reads through the daemon's local endpoint.
///
/// KR-REQ-04.23: remote application access is kr-client's session over iroh, reading what a local
/// IPC client reads over the daemon's own socket.
#[ignore = "launches a worker process; run through scripts/end-to-end.sh"]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_session_runs_over_a_local_socket_and_over_the_network() {
    let host = Host::create();
    let owner = DeviceKeys::generate().expect("owner keys");
    let daemon = host.start(loopback(), &owner).await;
    let mut local = host.client().await;
    let created = create(&mut local, &host).await;
    let session_id = created.session.session_id;

    // The same session type over the local socket. There is no device proof: the host stamped the
    // freshness context from the caller it authenticated through peer credentials.
    let ipc = IpcTransport::connect(
        &host.paths().controller_endpoint().expect("an endpoint"),
        build(),
    )
    .await
    .expect("the local client connects");
    assert_eq!(
        ipc.context().role,
        kr_protocol::local::LocalRole::Controller,
        "the host says which of its processes answered"
    );
    assert_eq!(
        ipc.context().environment_id,
        host.environment_id,
        "and which environment it belongs to"
    );
    let over_socket = Session::start(ipc.shared()).expect("a session over the socket");
    let read: SessionReadResult = over_socket
        .read(Method::SessionRead, &SessionReadParams { session_id })
        .await
        .expect("the local client reads the session");
    assert_eq!(read.session.session_id, session_id);

    // And over iroh, against the same daemon, with nothing above the transport changed.
    let device = Device::create(&loopback()).await;
    let record = pair(&daemon, &device, &owner).await;
    let over_network = connect(&daemon, &device, &record).await;
    let remote: SessionReadResult = over_network
        .read(Method::SessionRead, &SessionReadParams { session_id })
        .await
        .expect("the paired device reads the session");
    assert_eq!(
        remote.session.session_id, read.session.session_id,
        "one session, read the same way over both transports"
    );

    over_socket.close();
    over_network.close();
    close_session(&mut local, &host, session_id).await;
    daemon.stop().await;
}

// Ignored by default: this suite starts real processes, and the binary it launches is built by
// `scripts/end-to-end.sh`, which runs it with `--include-ignored`. A suite that skipped itself
// silently when that binary was absent would report a pass for something it never ran.
#[ignore = "launches a worker process; run through scripts/end-to-end.sh"]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_remote_path_ending_takes_neither_the_worker_nor_a_local_attachment() {
    let host = Host::create();
    let owner = DeviceKeys::generate().expect("owner keys");
    let daemon = host.start(loopback(), &owner).await;
    let mut local = host.client().await;
    let created = create(&mut local, &host).await;
    let session_id = created.session.session_id;
    let worker_endpoint = kr_ipc::paths::Endpoint::from_path(
        created
            .endpoint
            .as_ref()
            .cloned()
            .expect("a live session names its worker"),
    )
    .expect("a worker endpoint");

    // A local attachment on the worker's own endpoint, which is what `kr attach` holds.
    let mut attached_locally =
        LocalClient::connect(&worker_endpoint, LocalClientKind::Cli, build())
            .await
            .expect("the local client reaches the worker");
    let local_attachment: SessionAttachResult = attached_locally
        .mutate(
            Method::SessionAttach,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget {
                environment_id: host.environment_id,
                session_id: Nullable::some(session_id),
                session_epoch: Nullable::some(kr_protocol::ids::SessionEpoch::V1),
                application_instance_id: Nullable::null(),
                agent_binding_revision: Nullable::null(),
            },
            &SessionAttachParams {
                session_id,
                mode: AttachMode::Semantic,
                claim_geometry: false,
                dimensions: Nullable::null(),
                terminal_profile_id: Nullable::null(),
                requested: [AttachmentCapability::ObserveTerminal]
                    .into_iter()
                    .collect(),
            },
        )
        .await
        .expect("the call reaches the worker")
        .expect("the local attachment is admitted")
        .to_typed()
        .expect("an attachment");

    let device = Device::create(&loopback()).await;
    let record = pair(&daemon, &device, &owner).await;
    let session = connect(&daemon, &device, &record).await;
    let _attached = attach(&session, host.environment_id, session_id).await;

    // The remote path goes: the device's endpoint is closed, which is every route it had.
    device.endpoint.close().await;
    drop(session);

    // The worker is unaffected, and so is the attachment that was never remote.
    let still_live: SessionReadResult = attached_locally
        .request(Method::SessionRead, &SessionReadParams { session_id })
        .await
        .expect("the call reaches the worker")
        .expect("the worker answers")
        .to_typed()
        .expect("decodes");
    assert_eq!(still_live.session.state, SessionState::Live);
    let attachments: kr_protocol::recovery::EventsSnapshotResult = attached_locally
        .request(
            Method::EventsSnapshot,
            &kr_protocol::recovery::EventsSnapshotParams {
                session_id,
                agent_resources_from: kr_protocol::scalars::Nullable::null(),
            },
        )
        .await
        .expect("the call reaches the worker")
        .expect("the worker answers")
        .to_typed()
        .expect("decodes");
    assert!(
        attachments
            .attachments
            .iter()
            .any(|summary| summary.attachment_id == local_attachment.attachment.attachment_id),
        "the local attachment, by identity, survived the remote path ending"
    );

    drop(attached_locally);
    close_session(&mut local, &host, session_id).await;
    daemon.stop().await;
}

/// What a relay says when it turns an endpoint away because the allowance is spent: the kind token a
/// managed relay starts that refusal with, then the words for a person.
const ALLOWANCE_SPENT: &str = "allowance_spent: the relay allowance for this period is used up";

/// What a metered relay may still forward, and what it did once it could not.
#[derive(Debug)]
struct Allowance {
    /// The count of forwarded bytes at which the allowance is spent.
    limit: AtomicU64,
    /// Set once the allowance is spent. From then on the relay admits nobody.
    spent: AtomicBool,
    /// Every endpoint the relay admitted, which is what it closes when the allowance is spent.
    admitted: std::sync::Mutex<Vec<iroh::EndpointId>>,
    /// Every endpoint it turned away because the allowance was spent.
    refused: std::sync::Mutex<Vec<iroh::EndpointId>>,
}

/// The relay's admission check, which answers from the allowance.
#[derive(Debug, Clone)]
struct AllowanceGate(Arc<Allowance>);

impl iroh_relay::server::AccessControl for AllowanceGate {
    async fn on_connect(
        &self,
        request: &iroh_relay::server::ClientRequest,
    ) -> iroh_relay::server::Access {
        let endpoint = request.endpoint_id();
        if self.0.spent.load(Ordering::SeqCst) {
            self.0
                .refused
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(endpoint);
            return iroh_relay::server::Access::Deny {
                reason: Some(ALLOWANCE_SPENT.to_owned()),
            };
        }
        self.0
            .admitted
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(endpoint);
        iroh_relay::server::Access::Allow
    }
}

/// Counts what the relay forwards, and spends the allowance when the count reaches it.
///
/// Spending it is the relay's own act, as a managed relay's is: it closes every connection it
/// admitted, and the gate turns away whoever comes back. The server goes on running throughout.
async fn meter(
    allowance: Arc<Allowance>,
    forwarded: Arc<iroh_relay::server::Metrics>,
    service: iroh_relay::server::RelayService,
) {
    loop {
        tokio::time::sleep(Duration::from_millis(20)).await;
        if forwarded.bytes_sent.get() < allowance.limit.load(Ordering::SeqCst) {
            continue;
        }
        allowance.spent.store(true, Ordering::SeqCst);
        let admitted = allowance
            .admitted
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        for endpoint in admitted {
            service.clients().disconnect(endpoint, None);
        }
        return;
    }
}

/// A relay server running in this process, with the trust anchor a client needs for it.
///
/// `iroh::test_utils::run_relay_server` discards the certificate it generated, and an endpoint that
/// cannot verify the relay's HTTPS certificate never reaches it. This spawns the same server and
/// keeps the certificate, which is also how a self-hosted deployment with a private authority
/// works: the certificate is pinned as an extra trust anchor beside the public ones.
///
/// It meters what it forwards, as a managed relay does. It forwards without limit until a test
/// gives it an allowance, and once what it has forwarded reaches that allowance it closes every
/// connection it admitted and refuses, with its reason, every endpoint that comes back.
struct LocalRelay {
    url: iroh::RelayUrl,
    ca_roots: Vec<Vec<u8>>,
    server: Option<iroh_relay::server::Server>,
    allowance: Arc<Allowance>,
    metering: tokio::task::AbortHandle,
}

impl LocalRelay {
    async fn spawn() -> Self {
        use std::net::Ipv4Addr;

        use iroh_relay::server::{
            CertConfig, QuicConfig, RelayConfig as RelayServerConfig, Server, ServerConfig,
            TlsConfig,
        };

        let (certs, server_config) =
            iroh_relay::server::testing::self_signed_tls_certs_and_config();
        let tls = TlsConfig::new(
            (Ipv4Addr::LOCALHOST, 0),
            CertConfig::Manual { server_config },
        );
        let allowance = Arc::new(Allowance {
            limit: AtomicU64::new(u64::MAX),
            spent: AtomicBool::new(false),
            admitted: std::sync::Mutex::new(Vec::new()),
            refused: std::sync::Mutex::new(Vec::new()),
        });
        let mut relay = RelayServerConfig::new((Ipv4Addr::LOCALHOST, 0));
        relay.tls = Some(tls);
        relay.key_cache_capacity = Some(1024);
        relay.access = Arc::new(AllowanceGate(Arc::clone(&allowance)));

        let mut config = ServerConfig::default();
        config.relay = Some(relay);
        config.quic = Some(QuicConfig::new((Ipv4Addr::LOCALHOST, 0)));

        let server = Server::spawn(config).await.expect("a relay server");
        let url: iroh::RelayUrl = format!("https://{}", server.https_addr().expect("configured"))
            .parse()
            .expect("a relay URL");
        let metering = tokio::spawn(meter(
            Arc::clone(&allowance),
            Arc::clone(&server.metrics().server),
            server.relay_service().expect("the server relays").clone(),
        ))
        .abort_handle();
        Self {
            url,
            ca_roots: certs.into_iter().map(|cert| cert.to_vec()).collect(),
            server: Some(server),
            allowance,
            metering,
        }
    }

    /// Leaves the relay `bytes` more to forward than it has forwarded so far.
    fn allow_only(&self, bytes: u64) {
        let forwarded = self
            .server
            .as_ref()
            .expect("the relay is running")
            .metrics()
            .server
            .bytes_sent
            .get();
        self.allowance
            .limit
            .store(forwarded.saturating_add(bytes), Ordering::SeqCst);
    }

    /// The endpoints the relay turned away because the allowance was spent.
    fn refused(&self) -> Vec<iroh::EndpointId> {
        self.allowance
            .refused
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn config(&self) -> EndpointConfig {
        EndpointConfig {
            relay_urls: vec![self.url.clone()],
            relay_ca_roots: self.ca_roots.clone(),
            bind_addr: Some("127.0.0.1:0".parse().expect("a loopback address")),
            ..EndpointConfig::default()
        }
    }

    /// The same selection, with no direct path at all.
    ///
    /// Two loopback endpoints reach each other directly whatever addresses they were given, so an
    /// endpoint that must use the relay has to have nothing else: this removes its IP transports.
    /// It is what makes stopping the relay the end of the path rather than a detail.
    fn relay_only_config(&self) -> EndpointConfig {
        EndpointConfig {
            relay_only: true,
            ..self.config()
        }
    }

    /// Takes the relay away, which is what a lease that ran out of reserved bytes does to a path.
    async fn shut_down(&mut self) {
        self.metering.abort();
        if let Some(server) = self.server.take() {
            server.shutdown().await.expect("the relay stops");
        }
    }
}

impl Drop for LocalRelay {
    fn drop(&mut self) {
        self.metering.abort();
    }
}

// Ignored by default: this suite starts real processes, and the binary it launches is built by
// `scripts/end-to-end.sh`, which runs it with `--include-ignored`. A suite that skipped itself
// silently when that binary was absent would report a pass for something it never ran.
#[ignore = "launches a worker process; run through scripts/end-to-end.sh"]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_pairs_and_attaches_through_a_relay_and_losing_it_leaves_the_session() {
    let host = Host::create();
    let mut relay = LocalRelay::spawn().await;
    let owner = DeviceKeys::generate().expect("owner keys");
    // Neither endpoint has a direct path: two loopback endpoints reach each other directly
    // whatever addresses they were given, so the relay is the only path only if there is no other
    // transport on either side.
    let daemon = host.start(relay.relay_only_config(), &owner).await;
    let mut local = host.client().await;
    let created = create(&mut local, &host).await;
    let session_id = created.session.session_id;
    let worker_endpoint = kr_ipc::paths::Endpoint::from_path(
        created
            .endpoint
            .as_ref()
            .cloned()
            .expect("a live session names its worker"),
    )
    .expect("a worker endpoint");

    // A local attachment, which is what `kr attach` holds and what must not depend on the network.
    let mut attached_locally =
        LocalClient::connect(&worker_endpoint, LocalClientKind::Cli, build())
            .await
            .expect("the local client reaches the worker");
    let local_attachment: SessionAttachResult = attached_locally
        .mutate(
            Method::SessionAttach,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget {
                environment_id: host.environment_id,
                session_id: Nullable::some(session_id),
                session_epoch: Nullable::some(kr_protocol::ids::SessionEpoch::V1),
                application_instance_id: Nullable::null(),
                agent_binding_revision: Nullable::null(),
            },
            &SessionAttachParams {
                session_id,
                mode: AttachMode::Semantic,
                claim_geometry: false,
                dimensions: Nullable::null(),
                terminal_profile_id: Nullable::null(),
                requested: [AttachmentCapability::ObserveTerminal]
                    .into_iter()
                    .collect(),
            },
        )
        .await
        .expect("the call reaches the worker")
        .expect("the local attachment is admitted")
        .to_typed()
        .expect("an attachment");

    // The device has no direct path at all: every packet it sends goes through the relay. The
    // pairing and the attachment therefore run over that path and nothing else.
    let device = Device::create(&relay.relay_only_config()).await;
    let record = pair(&daemon, &device, &owner).await;
    let mut addr = EndpointAddr::new(
        iroh::PublicKey::from_bytes(daemon.network.endpoint_id().as_bytes())
            .expect("a usable endpoint identity"),
    );
    addr = addr.with_relay_url(relay.url.clone());
    let transport = pairing_calls::connect_until_answered(
        &device.endpoint,
        addr,
        &device.paired_identity(record.device_id),
        &host_paired_record(&daemon),
    )
    .await
    .expect("the paired device connects over the relay");
    let session = Session::start(Arc::new(transport)).expect("a session");
    let attached = attach(&session, host.environment_id, session_id).await;
    let mut input = Typing::open(&session, host.environment_id, session_id, attached.typing)
        .await
        .expect("the input lane opens");
    let seen = type_and_observe(
        &session,
        &mut input,
        host.environment_id,
        session_id,
        attached.typing,
        MARKER_COMMAND,
    )
    .await;
    assert!(seen.contains(MARKER), "the relay carried the session");

    // The relay path goes. Neither endpoint has any other transport, so the relay *is* the path:
    // the server is stopped and the device's endpoint closed, which is the closing of the relay
    // path that section 17's quota disconnect is simulated by. What a real quota disconnect adds
    // is *when* the device notices — section 23's thirty-second inactivity threshold rather than
    // an immediate local close — and that is a property of the transport rather than of what this
    // checks, which is the other half: the remote path ending takes neither the worker nor the
    // local attachment with it.
    relay.shut_down().await;
    device.endpoint.close().await;
    drop(session);

    let still_live: SessionReadResult = attached_locally
        .request(Method::SessionRead, &SessionReadParams { session_id })
        .await
        .expect("the call reaches the worker")
        .expect("the worker answers")
        .to_typed()
        .expect("decodes");
    assert_eq!(
        still_live.session.state,
        SessionState::Live,
        "losing the relay path did not end the session"
    );
    let attachments: kr_protocol::recovery::EventsSnapshotResult = attached_locally
        .request(
            Method::EventsSnapshot,
            &kr_protocol::recovery::EventsSnapshotParams {
                session_id,
                agent_resources_from: kr_protocol::scalars::Nullable::null(),
            },
        )
        .await
        .expect("the call reaches the worker")
        .expect("the worker answers")
        .to_typed()
        .expect("decodes");
    assert!(
        attachments
            .attachments
            .iter()
            .any(|summary| summary.attachment_id == local_attachment.attachment.attachment_id),
        "the local attachment, by identity, is still attached"
    );

    drop(attached_locally);
    close_session(&mut local, &host, session_id).await;
    daemon.stop().await;
}

/// What is left of a metered relay's allowance when the next command starts.
const ALLOWANCE_LEFT: u64 = 32 * 1024;

/// The file the spending command waits for, named relative to the directory the session's shell
/// starts in: the host tree's root, which `create` gives every session as its working directory.
const SPENDING_BARRIER: &str = "spend-the-allowance";

/// A command that waits until the barrier file exists and then prints several times what is left
/// of the allowance.
fn spending_command() -> String {
    format!(
        "while [ ! -e {SPENDING_BARRIER} ]; do sleep 0.05; done; \
         yes kalareach-spends-the-allowance | head -n 20000\n"
    )
}

/// How long the host may take to see a connection that went quiet as ended.
///
/// Section 23's thirty-second inactivity threshold, and room on either side of it.
const DISCONNECT_PATIENCE: Duration = Duration::from_secs(90);

// Ignored by default: this suite starts real processes, and the binary it launches is built by
// `scripts/end-to-end.sh`, which runs it with `--include-ignored`. A suite that skipped itself
// silently when that binary was absent would report a pass for something it never ran.
/// KR-REQ-17.50: the terminal worker stays alive after a relay quota disconnect. A device reaches a
/// session through a relay that meters what it forwards, and the session's own output spends the
/// relay's allowance. The relay, still running, closes the path and turns the device away when it
/// comes back, telling it why. The host sees the connection end and lets go of what it held for
/// the device, and through all of it the worker process keeps running, the session stays live and
/// the local attachment stays attached.
#[ignore = "launches a worker process; run through scripts/end-to-end.sh"]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_relay_quota_disconnect_leaves_the_terminal_worker_running() {
    use iroh::Watcher as _;

    let host = Host::create();
    let relay = LocalRelay::spawn().await;
    let owner = DeviceKeys::generate().expect("owner keys");
    // Neither endpoint has a direct path, so the relay is the whole of the remote path and its
    // allowance is the path's allowance.
    let daemon = host.start(relay.relay_only_config(), &owner).await;
    let mut local = host.client().await;
    let created = create(&mut local, &host).await;
    let session_id = created.session.session_id;
    let worker_endpoint = kr_ipc::paths::Endpoint::from_path(
        created
            .endpoint
            .as_ref()
            .cloned()
            .expect("a live session names its worker"),
    )
    .expect("a worker endpoint");

    // A local attachment, which is what `kr attach` holds and what must not depend on the network.
    let mut attached_locally =
        LocalClient::connect(&worker_endpoint, LocalClientKind::Cli, build())
            .await
            .expect("the local client reaches the worker");
    let local_attachment: SessionAttachResult = attached_locally
        .mutate(
            Method::SessionAttach,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget {
                environment_id: host.environment_id,
                session_id: Nullable::some(session_id),
                session_epoch: Nullable::some(kr_protocol::ids::SessionEpoch::V1),
                application_instance_id: Nullable::null(),
                agent_binding_revision: Nullable::null(),
            },
            &SessionAttachParams {
                session_id,
                mode: AttachMode::Semantic,
                claim_geometry: false,
                dimensions: Nullable::null(),
                terminal_profile_id: Nullable::null(),
                requested: [AttachmentCapability::ObserveTerminal]
                    .into_iter()
                    .collect(),
            },
        )
        .await
        .expect("the call reaches the worker")
        .expect("the local attachment is admitted")
        .to_typed()
        .expect("an attachment");

    let device = Device::create(&relay.relay_only_config()).await;
    let record = pair(&daemon, &device, &owner).await;
    let addr = EndpointAddr::new(
        iroh::PublicKey::from_bytes(daemon.network.endpoint_id().as_bytes())
            .expect("a usable endpoint identity"),
    )
    .with_relay_url(relay.url.clone());
    let transport = pairing_calls::connect_until_answered(
        &device.endpoint,
        addr,
        &device.paired_identity(record.device_id),
        &host_paired_record(&daemon),
    )
    .await
    .expect("the paired device connects over the relay");
    let session = Session::start(Arc::new(transport)).expect("a session");
    let attached = attach(&session, host.environment_id, session_id).await;
    let mut input = Typing::open(&session, host.environment_id, session_id, attached.typing)
        .await
        .expect("the input lane opens");
    let seen = type_and_observe(
        &session,
        &mut input,
        host.environment_id,
        session_id,
        attached.typing,
        MARKER_COMMAND,
    )
    .await;
    assert!(seen.contains(MARKER), "the relay carried the session");

    // The command that spends the allowance waits at a barrier. The allowance is only limited once
    // the device holds the command's acknowledgement, because output that spent it sooner could
    // end the path before the acknowledgement came back. Then what is left of the allowance is less
    // than the command prints, and the barrier is released, so the session's own output spends it.
    let barrier = host.tree().root().join(SPENDING_BARRIER);
    input
        .type_bytes(
            kr_protocol::ids::InputLeaseEpoch::new(1),
            spending_command().as_bytes(),
        )
        .await
        .expect("the command is accepted");
    relay.allow_only(ALLOWANCE_LEFT);
    std::fs::write(&barrier, b"").expect("the barrier is released");

    // The relay refuses. It closes the path and turns the device away when it comes back, and the
    // device learns the relay's own reason from the relay. A relay that had stopped would have
    // said nothing at all: this one is running and answering.
    let deadline = tokio::time::Instant::now() + PATIENCE;
    let mut statuses = device.endpoint.home_relay_status();
    while !statuses
        .get()
        .iter()
        .any(|status| status.auth_denied_reason() == Some(ALLOWANCE_SPENT))
    {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the relay never refused the device for its allowance: {:?}",
            statuses.get()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        relay.refused().contains(&device.endpoint.id()),
        "the relay turned the device away because the allowance is spent"
    );
    assert!(relay.server.is_some(), "the relay is still running");

    // The host sees the connection end: nothing arrives on it any more, and at the inactivity
    // threshold it is over. The host then lets go of both attachments it held for the device,
    // which is the disconnect complete on the host's side.
    let deadline = tokio::time::Instant::now() + DISCONNECT_PATIENCE;
    loop {
        let snapshot: kr_protocol::recovery::EventsSnapshotResult = attached_locally
            .request(
                Method::EventsSnapshot,
                &kr_protocol::recovery::EventsSnapshotParams {
                    session_id,
                    agent_resources_from: kr_protocol::scalars::Nullable::null(),
                },
            )
            .await
            .expect("the call reaches the worker")
            .expect("the worker answers")
            .to_typed()
            .expect("decodes");
        let held: BTreeSet<AttachmentId> = snapshot
            .attachments
            .iter()
            .map(|summary| summary.attachment_id)
            .collect();
        if !held.contains(&attached.watching) && !held.contains(&attached.typing) {
            assert!(
                held.contains(&local_attachment.attachment.attachment_id),
                "the local attachment, by identity, is still attached"
            );
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the host never let go of what it held for the device"
        );
        tokio::time::sleep(Duration::from_millis(250)).await;
    }

    // The worker process that runs the terminal is still running, and the session is still live.
    let registry = Registry::open(host.paths().registry_database(), host.environment_id)
        .expect("opens the registry");
    let worker = registry
        .workers()
        .expect("reads the worker records")
        .into_iter()
        .find(|worker| worker.session_id == session_id)
        .expect("the session still has its worker");
    assert!(
        matches!(
            kr_ipc::identity::process_state(&worker.process_identity),
            kr_ipc::identity::ProcessState::Running
        ),
        "the worker process is still running"
    );
    let still_live: SessionReadResult = attached_locally
        .request(Method::SessionRead, &SessionReadParams { session_id })
        .await
        .expect("the call reaches the worker")
        .expect("the worker answers")
        .to_typed()
        .expect("decodes");
    assert_eq!(
        still_live.session.state,
        SessionState::Live,
        "a relay quota disconnect did not end the session"
    );

    drop(session);
    drop(attached_locally);
    close_session(&mut local, &host, session_id).await;
    daemon.stop().await;
}

// Ignored by default like the rest of this suite: the host fixture needs the worker binary that
// `scripts/end-to-end.sh` builds, and that script runs the suite with `--include-ignored`.
/// KR-REQ-17.40: an exhausted relay is reported as the reason a new connection fails, and it takes
/// nothing that does not need it. A host and two paired devices, one with a direct path and one
/// whose only path is the relay; then the relay's allowance is spent, and the relay closes what it
/// admitted and turns away whoever comes back. The connection already established on its direct
/// path carries on, and a new connection made with the direct addresses the invitation carried
/// succeeds. A new connection that needs the relay fails at once, as the relay's refusal: its code
/// is an exhausted allowance, it names the relay on the route and carries what the relay said, and
/// it offers what may still work, rather than looking like a host that went away.
#[ignore = "starts a control daemon; run through scripts/end-to-end.sh"]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_exhausted_relay_is_the_reported_reason_a_new_connection_fails() {
    let host = Host::create();
    let relay = LocalRelay::spawn().await;
    let owner = DeviceKeys::generate().expect("owner keys");
    // The host has its direct path and the relay.
    let daemon = host.start(relay.config(), &owner).await;
    let host_id = iroh::PublicKey::from_bytes(daemon.network.endpoint_id().as_bytes())
        .expect("a usable endpoint identity");

    // A device with a direct path, paired by an invitation whose direct addresses it keeps, and
    // connected on its direct path.
    let direct = Device::create(&relay.config()).await;
    let proposed = proposal();
    let mut client = daemon.client().await;
    let invited = invite(&daemon, &mut client, &owner, &proposed).await;
    let hints: Vec<std::net::SocketAddr> = pairing_calls::direct_payload(&invited)
        .network_config
        .direct_addresses
        .iter()
        .map(|hint| hint.as_str().parse().expect("a socket address"))
        .collect();
    assert!(!hints.is_empty(), "the invitation carries direct addresses");
    let direct_record = redeem(&daemon, &mut client, &direct, &owner, &invited).await;
    let established = connect(&daemon, &direct, &direct_record).await;

    // A device whose only path is the relay, paired over it while the allowance lasts.
    let relayed = Device::create(&relay.relay_only_config()).await;
    let relayed_record = pair(&daemon, &relayed, &owner).await;

    // The allowance is spent from here on, and the relay closes what it admitted.
    relay.allow_only(0);
    let deadline = tokio::time::Instant::now() + PATIENCE;
    while !relay.refused().contains(&relayed.endpoint.id()) {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the relay never turned the relayed device away"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // Already-established direct paths are unaffected.
    let listed: kr_protocol::session::SessionListResult = established
        .read(
            Method::SessionList,
            &kr_protocol::session::SessionListParams {
                environment_id: Nullable::null(),
                include_closed: true,
            },
        )
        .await
        .expect("the established direct connection still answers");
    assert!(listed.sessions.is_empty());

    // A new connection made with the direct addresses the invitation carried succeeds.
    let mut by_hints = EndpointAddr::new(host_id);
    for hint in &hints {
        by_hints = by_hints.with_ip_addr(*hint);
    }
    let again = pairing_calls::connect_until_answered(
        &direct.endpoint,
        by_hints,
        &direct.paired_identity(direct_record.device_id),
        &host_paired_record(&daemon),
    )
    .await
    .expect("a new connection by the invitation's direct addresses");
    drop(again);

    // A new connection that needs the relay fails, at once, and the failure says why.
    let started = tokio::time::Instant::now();
    let refused = pairing_calls::connect_until_answered(
        &relayed.endpoint,
        EndpointAddr::new(host_id).with_relay_url(relay.url.clone()),
        &relayed.paired_identity(relayed_record.device_id),
        &host_paired_record(&daemon),
    )
    .await
    .expect_err("nothing reaches the host through a relay that refuses");
    let took = started.elapsed();
    let report = refused.to_string().to_lowercase();
    assert!(
        report.contains("relay")
            && ["allowance", "exhaust", "quota", "capacity"]
                .iter()
                .any(|word| report.contains(word)),
        "the failure says the relay's allowance is spent, rather than looking like a host that \
         went away: {refused}"
    );
    let kr_client::ClientError::Transport(kr_transport::TransportError::RelayRefused(refusal)) =
        &refused
    else {
        panic!("the failure is the relay's refusal: {refused}");
    };
    assert_eq!(refusal.relay, relay.url, "the relay on the route refused");
    assert_eq!(
        refusal.kind,
        kr_transport::error::RelayRefusalKind::AllowanceSpent
    );
    assert_eq!(
        refusal.reason, "the relay allowance for this period is used up",
        "what the relay said reaches the device"
    );
    assert_eq!(
        refusal.alternatives,
        [
            kr_transport::error::RouteAlternative::AnotherRelay,
            kr_transport::error::RouteAlternative::RestoredAllowance,
        ],
        "a device whose only path is the relay is offered what a relay-only device can use"
    );
    assert_eq!(refused.code(), ErrorCode::QuotaExceeded);
    assert!(
        took < Duration::from_secs(10),
        "a device with nothing but the refusing relay is told well before the attempt's \
         30-second deadline: it took {took:?}"
    );

    drop(established);
    daemon.stop().await;
}

/// A grant that sees one session and may type in it, and claims nothing else.
fn viewer_proposal(session_selector: SessionSelector) -> ProposedGrant {
    ProposedGrant {
        parent_grant_id: Nullable::null(),
        environment_selector: EnvironmentSelector::Any,
        session_selector,
        actions: [ActionRight::SessionView, ActionRight::TerminalInput]
            .into_iter()
            .collect(),
        history: HistoryScope {
            lower_bound_ms: Nullable::null(),
            include_live_screen: true,
            named_questions: CanonicalSet::new(),
            named_approvals: CanonicalSet::new(),
        },
        expiry: GrantExpiry::At {
            expires_at_ms: kr_protocol::scalars::TimestampMs::new(
                kr_ipc::now_ms().get().saturating_add(24 * 60 * 60 * 1000),
            ),
        },
        organisation: Nullable::null(),
    }
}

// Ignored by default: this suite starts real processes, and the binary it launches is built by
// `scripts/end-to-end.sh`, which runs it with `--include-ignored`. A suite that skipped itself
// silently when that binary was absent would report a pass for something it never ran.
#[ignore = "launches a worker process; run through scripts/end-to-end.sh"]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_devices_grant_bounds_what_it_can_reach() {
    let host = Host::create();
    let owner = DeviceKeys::generate().expect("owner keys");
    let daemon = host.start(loopback(), &owner).await;
    let mut local = host.client().await;
    let created = create(&mut local, &host).await;
    let session_id = created.session.session_id;
    let worker_endpoint = kr_ipc::paths::Endpoint::from_path(
        created
            .endpoint
            .as_ref()
            .cloned()
            .expect("a live session names its worker"),
    )
    .expect("a worker endpoint");

    // A local attachment, which the remote device must not be able to reach.
    let mut attached_locally =
        LocalClient::connect(&worker_endpoint, LocalClientKind::Cli, build())
            .await
            .expect("the local client reaches the worker");
    let local_attachment: SessionAttachResult = attached_locally
        .mutate(
            Method::SessionAttach,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget {
                environment_id: host.environment_id,
                session_id: Nullable::some(session_id),
                session_epoch: Nullable::some(kr_protocol::ids::SessionEpoch::V1),
                application_instance_id: Nullable::null(),
                agent_binding_revision: Nullable::null(),
            },
            &SessionAttachParams {
                session_id,
                mode: AttachMode::Semantic,
                claim_geometry: false,
                dimensions: Nullable::null(),
                terminal_profile_id: Nullable::null(),
                requested: [AttachmentCapability::ObserveTerminal]
                    .into_iter()
                    .collect(),
            },
        )
        .await
        .expect("the call reaches the worker")
        .expect("the local attachment is admitted")
        .to_typed()
        .expect("an attachment");

    // The session writes before the device is paired, and the owner reads that.
    let before_ends = the_owner_types_until(
        &worker_endpoint,
        host.environment_id,
        session_id,
        BEFORE_COMMAND,
        BEFORE_MARKER,
    )
    .await;

    let device = Device::create(&loopback()).await;
    let record = pair_with(
        &daemon,
        &device,
        &owner,
        viewer_proposal(SessionSelector::Any),
    )
    .await;
    let session = connect(&daemon, &device, &record).await;

    // The grant carries no terminal.geometry, so a request that *claims* geometry is refused
    // before it reaches the worker. The condition on that right is the request's own.
    let claimed = session
        .mutate(
            Method::SessionAttach,
            ActionTarget {
                environment_id: host.environment_id,
                session_id: Nullable::some(session_id),
                session_epoch: Nullable::some(kr_protocol::ids::SessionEpoch::V1),
                application_instance_id: Nullable::null(),
                agent_binding_revision: Nullable::null(),
            },
            None,
            &ParamsValue::empty(),
            &SessionAttachParams {
                session_id,
                mode: AttachMode::Terminal,
                claim_geometry: true,
                dimensions: Nullable::some(kr_protocol::session::Dimensions {
                    rows: kr_protocol::scalars::U64::new(40),
                    columns: kr_protocol::scalars::U64::new(120),
                }),
                terminal_profile_id: Nullable::null(),
                requested: [
                    AttachmentCapability::ObserveTerminal,
                    AttachmentCapability::Geometry,
                ]
                .into_iter()
                .collect(),
            },
            DurationMs::new(120_000),
        )
        .await
        .expect_err("a grant with no geometry right claims no geometry");
    assert_eq!(claimed.code(), ErrorCode::PermissionDenied);

    // Retained output is served to the grant, narrowed to its lower bound, which this grant leaves
    // at its pairing. What the session wrote before then is not in the page, whatever the page
    // begins at; and where the page begins at or before the output written after the pairing, it
    // carries it.
    let after_starts = the_owners_page(&mut attached_locally, session_id)
        .await
        .next_cursor
        .get();
    the_owner_types_until(
        &worker_endpoint,
        host.environment_id,
        session_id,
        AFTER_COMMAND,
        AFTER_MARKER,
    )
    .await;
    let history = session
        .history_page(&kr_protocol::recovery::HistoryPageParams {
            session_id,
            from_cursor: U64::ZERO,
            max_bytes: U64::new(64 * 1024),
        })
        .await
        .expect("the grant reaches the output written after its pairing");
    let served = String::from_utf8_lossy(history.bytes.as_slice()).into_owned();
    assert!(
        !served.contains(BEFORE_MARKER),
        "what the session wrote before the pairing is not served: {served:?}"
    );
    assert!(
        history.from_cursor.get() >= before_ends,
        "the page begins no earlier than the pairing: {} before {before_ends}",
        history.from_cursor.get()
    );
    if history.from_cursor.get() <= after_starts {
        assert!(
            served.contains(AFTER_MARKER),
            "what the session wrote after the pairing is served: {served:?}"
        );
    }

    // An attachment identifier is not permission: the device may detach its own and nothing else.
    let attached = attach(&session, host.environment_id, session_id).await;
    let stolen = session
        .mutate(
            Method::SessionDetach,
            ActionTarget {
                environment_id: host.environment_id,
                session_id: Nullable::some(session_id),
                session_epoch: Nullable::some(kr_protocol::ids::SessionEpoch::V1),
                application_instance_id: Nullable::null(),
                agent_binding_revision: Nullable::null(),
            },
            None,
            &ParamsValue::empty(),
            &kr_protocol::attachment::SessionDetachParams {
                attachment_id: Nullable::some(local_attachment.attachment.attachment_id),
                line_token: Nullable::null(),
                after_input: None,
                fenced_report: false,
            },
            DurationMs::new(120_000),
        )
        .await
        .expect_err("a device detaches its own attachment and nothing else");
    assert_eq!(
        stolen.code(),
        ErrorCode::AmbiguousAttachment,
        "the refusal names the attachment rather than the session: {stolen}"
    );
    assert!(
        session
            .mutate(
                Method::SessionDetach,
                ActionTarget {
                    environment_id: host.environment_id,
                    session_id: Nullable::some(session_id),
                    session_epoch: Nullable::some(kr_protocol::ids::SessionEpoch::V1),
                    application_instance_id: Nullable::null(),
                    agent_binding_revision: Nullable::null(),
                },
                None,
                &ParamsValue::empty(),
                &kr_protocol::attachment::SessionDetachParams {
                    attachment_id: Nullable::some(attached.watching),
                    line_token: Nullable::null(),
                    after_input: None,
                    fenced_report: false,
                },
                DurationMs::new(120_000),
            )
            .await
            .is_ok(),
        "and its own it may detach"
    );

    session.close();
    drop(attached_locally);
    close_session(&mut local, &host, session_id).await;
    daemon.stop().await;
}

// Ignored by default: this suite starts real processes, and the binary it launches is built by
// `scripts/end-to-end.sh`, which runs it with `--include-ignored`. A suite that skipped itself
// silently when that binary was absent would report a pass for something it never ran.
#[ignore = "launches a worker process; run through scripts/end-to-end.sh"]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_listing_names_only_the_sessions_a_grant_admits() {
    let host = Host::create();
    let owner = DeviceKeys::generate().expect("owner keys");
    let daemon = host.start(loopback(), &owner).await;
    let mut local = host.client().await;
    let created = create(&mut local, &host).await;
    let session_id = created.session.session_id;

    // A grant for a session that is not this one. A listing names no session, so nothing about the
    // request says which sessions it may see; the answer is what has to be narrowed.
    let elsewhere = SessionSelector::These {
        session_ids: [SessionId::new(Uuid::from_bytes([0xab; 16]))]
            .into_iter()
            .collect(),
    };
    let device = Device::create(&loopback()).await;
    let record = pair_with(&daemon, &device, &owner, viewer_proposal(elsewhere)).await;
    let session = connect(&daemon, &device, &record).await;

    let listed: kr_protocol::session::SessionListResult = session
        .read(
            Method::SessionList,
            &kr_protocol::session::SessionListParams {
                environment_id: Nullable::null(),
                include_closed: true,
            },
        )
        .await
        .expect("the listing is served");
    assert!(
        listed.sessions.is_empty(),
        "a device is told about the sessions its grant admits and no others: {:?}",
        listed
            .sessions
            .iter()
            .map(|summary| summary.session_id)
            .collect::<Vec<_>>()
    );
    // And a session it names directly is refused rather than narrowed away.
    let refused = session
        .read::<_, SessionReadResult>(Method::SessionRead, &SessionReadParams { session_id })
        .await
        .expect_err("a session outside the grant is refused");
    assert_eq!(refused.code(), ErrorCode::PermissionDenied);

    session.close();
    close_session(&mut local, &host, session_id).await;
    daemon.stop().await;
}

/// KR-REQ-23.25, KR-REQ-23.34, in part, and KR-REQ-26.44 for the host reads.
///
/// Two doors. A session's answers are the same on both once the grant admits the subject, but for
/// what a device is held back from on purpose: the socket of the session's worker, which this case
/// shows, the name of the desktop a session is bound to, and the detail of what a closed session
/// left behind, which this session has neither of. A grant's history bound can narrow a read too
/// (the last command block), and this session has no block to narrow. The grant decides what a
/// device may ask about, and a filter on one door beyond those the host guide lists would make the
/// two ingresses disagree about what the same method means.
///
/// The host reads differ on purpose. The owner at their own machine is told whose account the
/// environment belongs to, where its directories are and the path of a worker's socket, and a
/// paired device reads the same answers with every account name, local path and platform message
/// held to its class and its length.
///
/// What this demonstrates is both halves: parity for the session reads but for the socket, and the
/// reduced form of `host.info`, `environment.list` and the session's `endpoint` for the device. The
/// two callers are what they are: the environment's owner on one side and a paired device on the
/// other, because no actor reaches this host through both doors.
// Ignored by default: this suite starts real processes, and the binary it launches is built by
// `scripts/end-to-end.sh`, which runs it with `--include-ignored`. A suite that skipped itself
// silently when that binary was absent would report a pass for something it never ran.
#[ignore = "launches a worker process; run through scripts/end-to-end.sh"]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_methods_a_grant_admits_answer_both_ingresses_but_for_what_a_device_is_held_back_from()
{
    let host = Host::create();
    let owner = DeviceKeys::generate().expect("owner keys");
    let daemon = host.start(loopback(), &owner).await;
    let mut local = host.client().await;
    let created = create(&mut local, &host).await;
    let session_id = created.session.session_id;

    // A grant whose selector admits every session, so nothing is narrowed away and any difference
    // between the two answers is a difference the ingress made.
    let device = Device::create(&loopback()).await;
    let record = pair_with(
        &daemon,
        &device,
        &owner,
        viewer_proposal(SessionSelector::Any),
    )
    .await;
    let session = connect(&daemon, &device, &record).await;

    let locally: kr_protocol::hostinfo::HostInfoResult = local
        .request(Method::HostInfo, &())
        .await
        .expect("the call reaches the daemon")
        .expect("host.info succeeds")
        .to_typed()
        .expect("decodes");
    let remotely: kr_protocol::hostinfo::HostInfoResult = session
        .read(Method::HostInfo, &())
        .await
        .expect("host.info is served to the device");
    // The same host, its counters and its identifiers; the boot's bytes and whatever the platform
    // said about a sleep assertion stay with the owner.
    assert_eq!(
        (
            remotely.environment_id,
            remotely.generation,
            remotely.protocol_version,
            remotely.session_limit,
            remotely.default_worker_profile,
        ),
        (
            locally.environment_id,
            locally.generation,
            locally.protocol_version,
            locally.session_limit,
            locally.default_worker_profile,
        ),
        "host.info names the same host on both ingresses"
    );
    assert_eq!(
        remotely.boot_identity.source, locally.boot_identity.source,
        "the device is told which facility the boot identity comes from"
    );
    assert!(
        remotely.boot_identity.value.is_empty(),
        "and none of its value"
    );
    assert!(
        remotely
            .power
            .holder
            .as_ref()
            .is_none_or(|holder| holder.starts_with("[name withheld, ")),
        "{:?}",
        remotely.power
    );

    let locally: kr_protocol::hostinfo::EnvironmentListResult = local
        .request(Method::EnvironmentList, &())
        .await
        .expect("the call reaches the daemon")
        .expect("environment.list succeeds")
        .to_typed()
        .expect("decodes");
    let remotely: kr_protocol::hostinfo::EnvironmentListResult = session
        .read(Method::EnvironmentList, &())
        .await
        .expect("environment.list is served to the device");
    // The owner is told the account and the directories; the device is told which environment
    // this is, what it runs on and how busy it is, and nothing that names the account or a path.
    let (owner, device) = (&locally.environments[0], &remotely.environments[0]);
    assert_eq!(locally.environments.len(), remotely.environments.len());
    assert_eq!(
        (
            device.environment_id,
            device.os.as_str(),
            device.arch.as_str(),
            device.live_sessions,
        ),
        (
            owner.environment_id,
            owner.os.as_str(),
            owner.arch.as_str(),
            owner.live_sessions,
        ),
    );
    assert!(owner.runtime_directory.starts_with('/'), "{owner:?}");
    assert_eq!(
        device.os_user,
        format!("[name withheld, {} bytes]", owner.os_user.len())
    );
    assert_eq!(
        device.runtime_directory,
        format!("[path withheld, {} bytes]", owner.runtime_directory.len())
    );
    assert_eq!(
        device.state_directory,
        format!("[path withheld, {} bytes]", owner.state_directory.len())
    );
    assert_eq!(
        device.label,
        format!(
            "environment {} on {}",
            kr_protocol::hostinfo::configuration::short_prefix(owner.environment_id),
            owner.os
        ),
        "the device's label is the environment's prefix and platform, and names no account"
    );

    let locally: SessionReadResult = local
        .request(Method::SessionRead, &SessionReadParams { session_id })
        .await
        .expect("the call reaches the daemon")
        .expect("session.read succeeds")
        .to_typed()
        .expect("decodes");
    let remotely: SessionReadResult = session
        .read(Method::SessionRead, &SessionReadParams { session_id })
        .await
        .expect("session.read is served to the device");
    // The worker's socket is a place on this host: the owner is told it, and a device is given the
    // withheld record of a path, as long as the owner's. The rest of the answer is the same.
    let socket = locally
        .endpoint
        .0
        .clone()
        .expect("the owner is told the socket of the session's worker");
    // The path itself is the one the host gave the worker, from the worker's display number in the
    // registry and the paths the host derives its sockets with, and the create answered with it.
    let given = workers_socket(&host, session_id);
    assert_eq!(
        socket, given,
        "the owner is told the socket the host gave the worker"
    );
    assert_eq!(
        created.endpoint.0.as_deref(),
        Some(given.as_str()),
        "and the create answered with the same socket"
    );
    // And it is the socket the worker listens on.
    #[cfg(unix)]
    std::os::unix::net::UnixStream::connect(&socket)
        .unwrap_or_else(|error| panic!("the worker listens on {socket}: {error}"));
    assert_eq!(
        remotely.endpoint.0,
        Some(kr_protocol::hostinfo::export::withheld(
            kr_protocol::hostinfo::export::ContentClass::Path,
            &socket
        )),
        "a device is given the withheld record of the worker's socket"
    );
    assert_eq!(
        SessionReadResult {
            endpoint: locally.endpoint.clone(),
            ..remotely
        },
        locally,
        "a session the grant admits reads the same on both ingresses, but for the socket"
    );

    let parameters = kr_protocol::session::SessionListParams {
        environment_id: Nullable::null(),
        include_closed: true,
    };
    let locally: kr_protocol::session::SessionListResult = local
        .request(Method::SessionList, &parameters)
        .await
        .expect("the call reaches the daemon")
        .expect("session.list succeeds")
        .to_typed()
        .expect("decodes");
    let remotely: kr_protocol::session::SessionListResult = session
        .read(Method::SessionList, &parameters)
        .await
        .expect("session.list is served to the device");
    assert_eq!(
        locally, remotely,
        "a listing a selector admits whole is the same listing on both ingresses"
    );
    assert!(
        locally
            .sessions
            .iter()
            .any(|summary| summary.session_id == session_id),
        "and it is the listing that names this session, not an empty one"
    );

    session.close();
    close_session(&mut local, &host, session_id).await;
    daemon.stop().await;
}

/// A loopback address where a managed service in an outage would be: every connection is accepted
/// and nothing is ever answered.
///
/// The thread that holds the listener and every connection it accepted is stopped and joined when
/// this goes out of scope, so the sockets close with the test that opened them.
struct ServiceInOutage {
    address: std::net::SocketAddr,
    accepted: Arc<std::sync::atomic::AtomicUsize>,
    stop: Arc<std::sync::atomic::AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl ServiceInOutage {
    fn start() -> Self {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a loopback listener");
        listener
            .set_nonblocking(true)
            .expect("a listener that can be stopped");
        let address = listener.local_addr().expect("its address");
        let accepted = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let thread = std::thread::spawn({
            let accepted = Arc::clone(&accepted);
            let stop = Arc::clone(&stop);
            move || {
                let mut held = Vec::new();
                while !stop.load(std::sync::atomic::Ordering::SeqCst) {
                    match listener.accept() {
                        Ok((connection, _)) => {
                            accepted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                            held.push(connection);
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(20));
                        }
                        Err(_) => break,
                    }
                }
                drop(held);
            }
        });
        Self {
            address,
            accepted,
            stop,
            thread: Some(thread),
        }
    }

    /// How many connections the host has opened to this service so far.
    fn reached(&self) -> usize {
        self.accepted.load(std::sync::atomic::Ordering::SeqCst)
    }
}

impl Drop for ServiceInOutage {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// KR-REQ-26.46: a control-plane outage does not stop local terminal use. The host is configured
/// with a relay and a discovery service that accept connections and never answer, and on that host
/// a session is still created on the local socket, a terminal on this machine still attaches to it,
/// and what it types still runs and comes back.
#[ignore = "launches a worker process; run through scripts/end-to-end.sh"]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_control_plane_outage_leaves_local_terminal_use_working() {
    let host = Host::create();
    let service = ServiceInOutage::start();
    let outage = service.address;
    let config = EndpointConfig {
        bind_addr: Some("127.0.0.1:0".parse().expect("a loopback address")),
        relay_urls: vec![format!("https://{outage}").parse().expect("a relay URL")],
        discovery: kr_transport::config::DiscoveryConfig {
            pkarr_publisher_url: Some(format!("http://{outage}/pkarr").parse().expect("a URL")),
            pkarr_resolver_url: Some(format!("http://{outage}/pkarr").parse().expect("a URL")),
            ..kr_transport::config::DiscoveryConfig::default()
        },
        ..EndpointConfig::default()
    };
    let owner = DeviceKeys::generate().expect("owner keys");
    let daemon = host.start(config, &owner).await;
    let mut local = host.client().await;
    let created = create(&mut local, &host).await;
    let session_id = created.session.session_id;
    let worker_endpoint = kr_ipc::paths::Endpoint::from_path(
        created
            .endpoint
            .as_ref()
            .cloned()
            .expect("a live session names its worker"),
    )
    .expect("a worker endpoint");

    // A terminal on this machine attaches on the worker's own endpoint, takes the keys and types.
    let mut terminal = LocalClient::connect(&worker_endpoint, LocalClientKind::Cli, build())
        .await
        .expect("the local terminal reaches the worker");
    let target = ActionTarget {
        environment_id: host.environment_id,
        session_id: Nullable::some(session_id),
        session_epoch: Nullable::some(kr_protocol::ids::SessionEpoch::V1),
        application_instance_id: Nullable::null(),
        agent_binding_revision: Nullable::null(),
    };
    let attached: SessionAttachResult = terminal
        .mutate(
            Method::SessionAttach,
            ActionId::new(kr_ipc::new_uuid()),
            target.clone(),
            &SessionAttachParams {
                session_id,
                mode: AttachMode::Terminal,
                claim_geometry: false,
                dimensions: Nullable::some(created.session.dimensions),
                terminal_profile_id: Nullable::some("xterm-256color".to_owned()),
                requested: [
                    AttachmentCapability::ObserveTerminal,
                    AttachmentCapability::Input,
                ]
                .into_iter()
                .collect(),
            },
        )
        .await
        .expect("the call reaches the worker")
        .expect("the local terminal attaches")
        .to_typed()
        .expect("decodes");
    let attachment_id = attached.attachment.attachment_id;
    let lease: kr_protocol::input::InputAcquireResult = terminal
        .mutate(
            Method::InputAcquire,
            ActionId::new(kr_ipc::new_uuid()),
            target,
            &kr_protocol::input::InputAcquireParams {
                session_id,
                attachment_id,
                expected_epoch: Nullable::null(),
            },
        )
        .await
        .expect("the call reaches the worker")
        .expect("the local terminal takes the keys")
        .to_typed()
        .expect("decodes");
    let _: EventsSubscribeResult = terminal
        .request(
            Method::EventsSubscribe,
            &kr_protocol::recovery::EventsSubscribeParams {
                session_id,
                attachment_id,
                streams: [EventStream::Output].into_iter().collect(),
                from_cursor: Nullable::null(),
            },
        )
        .await
        .expect("the call reaches the worker")
        .expect("the local terminal subscribes")
        .to_typed()
        .expect("decodes");
    let _: kr_protocol::input::InputWriteResult = terminal
        .request(
            Method::InputWrite,
            &kr_protocol::input::InputWriteParams {
                session_id,
                attachment_id,
                epoch: lease.lease.epoch,
                sequence: kr_protocol::ids::InputSequence::new(0),
                input: InputContent::Bytes {
                    bytes: kr_protocol::scalars::Bytes::new(
                        b"printf 'kr-%s\\n' local-use-in-an-outage\n".to_vec(),
                    ),
                },
            },
        )
        .await
        .expect("the call reaches the worker")
        .expect("the worker takes the line")
        .to_typed()
        .expect("decodes");
    let mut seen = String::new();
    let started = tokio::time::Instant::now();
    while !seen.contains("kr-local-use-in-an-outage") {
        let remaining = (started + Duration::from_secs(120))
            .saturating_duration_since(tokio::time::Instant::now());
        match tokio::time::timeout(remaining, terminal.recv()).await {
            Ok(Ok(kr_protocol::envelope::ControlFrame::Notification(notification)))
                if notification.event_type.as_str() == "session.output" =>
            {
                if let Ok(event) = notification.payload.to_typed::<OutputEvent>() {
                    seen.push_str(&String::from_utf8_lossy(event.bytes.as_slice()));
                }
            }
            Ok(Ok(_)) => {}
            Ok(Err(error)) => panic!("the local terminal's connection ended ({error}): {seen:?}"),
            Err(_) => panic!(
                "waited {:?} for the typed line's output during the outage: {seen:?}",
                started.elapsed()
            ),
        }
    }

    // The outage was real: the host did try its control plane, which answered nothing. The host
    // reaches for it in the background, so this waits for the first attempt rather than racing it.
    let started = tokio::time::Instant::now();
    while service.reached() == 0 {
        assert!(
            started.elapsed() < Duration::from_secs(120),
            "the host never tried the relay or the discovery service it was configured with"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    drop(terminal);
    close_session(&mut local, &host, session_id).await;
    daemon.stop().await;
}

/// Where the question half finds the worker it asks, and what it asks about.
const QUESTION_ENDPOINT: &str = "KR_QUESTION_TEST_ENDPOINT";
const QUESTION_ENVIRONMENT: &str = "KR_QUESTION_TEST_ENVIRONMENT";
const QUESTION_SESSION: &str = "KR_QUESTION_TEST_SESSION";

/// The name of the question half, as the test harness selects it.
const QUESTION_HALF: &str = "ask_a_question_from_inside_the_session";

/// The application half of the question test: typed into the test's session, it asks one question
/// of that session's worker as an application running inside the session, and then stays alive,
/// as an agent waiting for its answer does. It does nothing unless the question test started it.
#[test]
#[ignore = "the application half of the question test, run only inside that test's own session"]
fn ask_a_question_from_inside_the_session() {
    let (Some(endpoint), Ok(environment_id), Ok(session_id)) = (
        std::env::var_os(QUESTION_ENDPOINT),
        std::env::var(QUESTION_ENVIRONMENT),
        std::env::var(QUESTION_SESSION),
    ) else {
        return;
    };
    let environment_id: EnvironmentId = environment_id.parse().expect("an environment");
    let session_id: SessionId = session_id.parse().expect("a session");
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a runtime")
        .block_on(async move {
            let endpoint = kr_ipc::paths::Endpoint::from_path(PathBuf::from(endpoint))
                .expect("the worker's endpoint");
            let mut worker = LocalClient::connect(&endpoint, LocalClientKind::Cli, build())
                .await
                .expect("the application reaches its session's worker");
            let created: kr_protocol::question::QuestionCreateResult = worker
                .mutate(
                    Method::QuestionCreate,
                    ActionId::new(kr_ipc::new_uuid()),
                    ActionTarget {
                        environment_id,
                        session_id: Nullable::some(session_id),
                        session_epoch: Nullable::some(kr_protocol::ids::SessionEpoch::V1),
                        application_instance_id: Nullable::null(),
                        agent_binding_revision: Nullable::null(),
                    },
                    &kr_protocol::question::QuestionCreateParams {
                        session_id,
                        request_id: "push-anyway".to_owned(),
                        agent_name: Nullable::some("kr-test-agent".to_owned()),
                        context: "The build finished with two failing tests.".to_owned(),
                        question: "Push the branch anyway?".to_owned(),
                        kind: kr_protocol::question::QuestionKind::Confirm,
                        choices: Vec::new(),
                        requested_expiry_ms: Nullable::null(),
                        wait_ms: Nullable::null(),
                    },
                )
                .await
                .expect("the call reaches the worker")
                .expect("the worker creates the question")
                .to_typed()
                .expect("decodes");
            println!("kr-asked-{}", created.question.question_id);
            // The application stays alive for as long as its question should: the session's close
            // ends it.
            tokio::time::sleep(Duration::from_secs(600)).await;
        });
}

/// A grant a pairing proposes: these rights, over these sessions.
fn proposing(actions: &[ActionRight], session_selector: SessionSelector) -> ProposedGrant {
    ProposedGrant {
        parent_grant_id: Nullable::null(),
        environment_selector: EnvironmentSelector::Any,
        session_selector,
        actions: actions.iter().copied().collect(),
        history: HistoryScope {
            lower_bound_ms: Nullable::null(),
            include_live_screen: false,
            named_questions: CanonicalSet::new(),
            named_approvals: CanonicalSet::new(),
        },
        expiry: GrantExpiry::At {
            expires_at_ms: kr_protocol::scalars::TimestampMs::new(
                kr_ipc::now_ms().get().saturating_add(24 * 60 * 60 * 1000),
            ),
        },
        organisation: Nullable::null(),
    }
}

/// Asks, as the device `session` belongs to, to close the session, and returns why that was
/// refused.
async fn refused_close(
    session: &Session,
    target: ActionTarget,
    session_id: SessionId,
) -> ErrorCode {
    session
        .mutate(
            Method::SessionClose,
            target,
            None,
            &ParamsValue::empty(),
            &SessionCloseParams { session_id },
            DurationMs::new(120_000),
        )
        .await
        .expect_err("a grant without session.close does not close the session")
        .code()
}

/// Everything the host holds that says what anybody may do: every paired device's record with the
/// grant it holds, every grant the host has shared, resolved ones included, and the authority
/// revision in force.
async fn authority(
    daemon: &RunningDaemon,
    local: &mut LocalClient,
) -> (
    Vec<DeviceRecord>,
    kr_protocol::sharing::GrantListResult,
    kr_protocol::ids::AuthorityRevision,
) {
    let devices = daemon
        .network
        .devices()
        .devices()
        .expect("the device records read");
    let shared: kr_protocol::sharing::GrantListResult = local
        .request(
            Method::GrantList,
            &kr_protocol::sharing::GrantListParams {
                session_id: Nullable::null(),
                include_resolved: true,
            },
        )
        .await
        .expect("the call reaches the daemon")
        .expect("the grants list")
        .to_typed()
        .expect("decodes");
    let revision = daemon
        .controller
        .authority_revision()
        .await
        .expect("the revision");
    (devices, shared, revision)
}

/// A new session whose shell runs the question test's application half, and the question that
/// application asked, as the session's worker holds it.
///
/// The terminal the line was typed on and the reader that found the question are held beside it:
/// the application stays alive for as long as its session does, and the caller closes the session
/// once it is done with both.
struct Asked {
    created: SessionCreateResult,
    target: ActionTarget,
    question: kr_protocol::question::Question,
    terminal: LocalClient,
    reader: LocalClient,
}

/// Creates a session, types the question test's application half into its shell, and waits for
/// the question that application asks.
async fn asked_in_a_new_session(host: &Host, local: &mut LocalClient) -> Asked {
    let created = create(local, host).await;
    let session_id = created.session.session_id;
    let endpoint_path = created
        .endpoint
        .as_ref()
        .cloned()
        .expect("a live session names its worker");
    let worker_endpoint =
        kr_ipc::paths::Endpoint::from_path(endpoint_path.clone()).expect("a worker endpoint");
    let target = ActionTarget {
        environment_id: host.environment_id,
        session_id: Nullable::some(session_id),
        session_epoch: Nullable::some(kr_protocol::ids::SessionEpoch::V1),
        application_instance_id: Nullable::null(),
        agent_binding_revision: Nullable::null(),
    };

    // The application is this test's own executable, copied into the host's tree and typed into
    // the session's shell, so the worker sees it as a process inside the session.
    let application = host.tree().root().join("kr-question-application");
    kr_ipc::testing::place_program(
        &std::env::current_exe().expect("this test's own executable"),
        &application,
    );
    let mut terminal = LocalClient::connect(&worker_endpoint, LocalClientKind::Cli, build())
        .await
        .expect("a local terminal reaches the worker");
    let attached: SessionAttachResult = terminal
        .mutate(
            Method::SessionAttach,
            ActionId::new(kr_ipc::new_uuid()),
            target.clone(),
            &SessionAttachParams {
                session_id,
                mode: AttachMode::Terminal,
                claim_geometry: false,
                dimensions: Nullable::some(created.session.dimensions),
                terminal_profile_id: Nullable::some("xterm-256color".to_owned()),
                requested: [
                    AttachmentCapability::ObserveTerminal,
                    AttachmentCapability::Input,
                ]
                .into_iter()
                .collect(),
            },
        )
        .await
        .expect("the call reaches the worker")
        .expect("the local terminal attaches")
        .to_typed()
        .expect("decodes");
    let attachment_id = attached.attachment.attachment_id;
    let lease: InputAcquireResult = terminal
        .mutate(
            Method::InputAcquire,
            ActionId::new(kr_ipc::new_uuid()),
            target.clone(),
            &InputAcquireParams {
                session_id,
                attachment_id,
                expected_epoch: Nullable::null(),
            },
        )
        .await
        .expect("the call reaches the worker")
        .expect("the local terminal takes the keys")
        .to_typed()
        .expect("decodes");
    let line = format!(
        "{QUESTION_ENDPOINT}='{endpoint_path}' {QUESTION_ENVIRONMENT}='{}' \
         {QUESTION_SESSION}='{session_id}' '{}' --exact {QUESTION_HALF} --include-ignored \
         --nocapture --test-threads 1\n",
        host.environment_id,
        application.display()
    );
    let _: InputWriteResult = terminal
        .request(
            Method::InputWrite,
            &InputWriteParams {
                session_id,
                attachment_id,
                epoch: lease.lease.epoch,
                sequence: kr_protocol::ids::InputSequence::new(0),
                input: InputContent::Bytes {
                    bytes: kr_protocol::scalars::Bytes::new(line.into_bytes()),
                },
            },
        )
        .await
        .expect("the call reaches the worker")
        .expect("the worker takes the line")
        .to_typed()
        .expect("decodes");

    // The question the application asked, as the session's worker holds it.
    let mut reader = LocalClient::connect(&worker_endpoint, LocalClientKind::Cli, build())
        .await
        .expect("a local reader reaches the worker");
    let started = tokio::time::Instant::now();
    let asked = loop {
        let read: kr_protocol::question::QuestionReadResult = reader
            .request(
                Method::QuestionRead,
                &kr_protocol::question::QuestionReadParams {
                    session_id,
                    question_id: Nullable::null(),
                    include_resolved: true,
                },
            )
            .await
            .expect("the call reaches the worker")
            .expect("the questions read")
            .to_typed()
            .expect("decodes");
        if let Some(question) = read.questions.into_iter().next() {
            break question;
        }
        assert!(
            started.elapsed() < Duration::from_secs(120),
            "the application inside the session never asked its question"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert_eq!(asked.state, kr_protocol::question::QuestionState::Pending);
    Asked {
        created,
        target,
        question: asked,
        terminal,
        reader,
    }
}

/// KR-REQ-11.60, KR-REQ-11.64: a question an application inside a session asked is answered
/// from a paired device only with `question.respond` for that session. A device that may view but
/// not respond is refused, and so is one that may respond to another session and one that may
/// respond to this session over a history that begins after the question was asked; one that may
/// respond to this session and whose history reaches the question answers, and the answer it
/// stores names that device, the principal the device
/// acts under, the time and the revision it answered. The yes changes no grant: every grant the
/// host holds reads back exactly as it did before the answer, and the device that answered still
/// cannot close the session, which its grant never allowed.
#[ignore = "launches a worker process; run through scripts/end-to-end.sh"]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_question_is_answered_only_with_the_respond_right_for_its_session_and_enlarges_no_grant()
{
    let host = Host::create();
    let owner = DeviceKeys::generate().expect("owner keys");
    let daemon = host.start(loopback(), &owner).await;
    let mut local = host.client().await;
    let Asked {
        created,
        target,
        question: asked,
        terminal,
        reader,
    } = asked_in_a_new_session(&host, &mut local).await;
    let session_id = created.session.session_id;
    let answer = kr_protocol::question::QuestionAnswerParams {
        session_id,
        question_id: asked.question_id,
        expected_revision: asked.revision,
        answer: kr_protocol::question::QuestionAnswer::Decision { decided: true },
    };

    // Three devices: one that may view, one that may respond to another session, and one that may
    // respond to this one.
    let viewer = Device::create(&loopback()).await;
    let viewer_record = pair_with(
        &daemon,
        &viewer,
        &owner,
        proposing(&[ActionRight::SessionView], SessionSelector::Any),
    )
    .await;
    let elsewhere = Device::create(&loopback()).await;
    let elsewhere_record = pair_with(
        &daemon,
        &elsewhere,
        &owner,
        proposing(
            &[ActionRight::SessionView, ActionRight::QuestionRespond],
            SessionSelector::These {
                session_ids: [SessionId::new(kr_ipc::new_uuid())].into_iter().collect(),
            },
        ),
    )
    .await;
    // A grant answers a question its history reaches: this one reaches back to the start.
    let mut reaching_the_question = proposing(
        &[ActionRight::SessionView, ActionRight::QuestionRespond],
        SessionSelector::These {
            session_ids: [session_id].into_iter().collect(),
        },
    );
    reaching_the_question.history.lower_bound_ms =
        Nullable::some(kr_protocol::scalars::TimestampMs::new(0));
    let responder = Device::create(&loopback()).await;
    let responder_record = pair_with(&daemon, &responder, &owner, reaching_the_question).await;
    // And this one holds the right for this session and begins after the question was asked.
    let mut after_the_question = proposing(
        &[ActionRight::SessionView, ActionRight::QuestionRespond],
        SessionSelector::These {
            session_ids: [session_id].into_iter().collect(),
        },
    );
    after_the_question.history.lower_bound_ms = Nullable::some(
        kr_protocol::scalars::TimestampMs::new(asked.created_at_ms.get() + 60_000),
    );
    let latecomer = Device::create(&loopback()).await;
    let latecomer_record = pair_with(&daemon, &latecomer, &owner, after_the_question).await;
    let before = authority(&daemon, &mut local).await;
    // The owner's own device, paired when the host was set up, is on record beside the four.
    assert_eq!(before.0.len(), 5, "each pairing wrote its device and grant");
    let responder_grant = before
        .0
        .iter()
        .find(|record| record.device_id == responder_record.device_id)
        .map(|record| {
            record
                .grant
                .actions
                .iter()
                .copied()
                .collect::<BTreeSet<_>>()
        })
        .expect("the responder's grant");
    assert_eq!(
        responder_grant,
        BTreeSet::from([ActionRight::SessionView, ActionRight::QuestionRespond])
    );

    // Without `question.respond`, with it for another session, and with it for this session over a
    // history that begins after the question was asked: refused, and nothing changes.
    for (device, record) in [
        (&viewer, &viewer_record),
        (&elsewhere, &elsewhere_record),
        (&latecomer, &latecomer_record),
    ] {
        let session = connect(&daemon, device, record).await;
        let refused = session
            .mutate(
                Method::QuestionAnswer,
                target.clone(),
                None,
                &ParamsValue::empty(),
                &answer,
                DurationMs::new(120_000),
            )
            .await
            .expect_err("an answer without the right for this session is refused");
        assert_eq!(refused.code(), ErrorCode::PermissionDenied, "{refused}");
        session.close();
    }

    // The device that may respond to this session cannot close it, before the answer.
    let session = connect(&daemon, &responder, &responder_record).await;
    assert_eq!(
        refused_close(&session, target.clone(), session_id).await,
        ErrorCode::PermissionDenied
    );

    // It answers yes.
    let resolved: kr_protocol::question::QuestionResolveResult = session
        .mutate(
            Method::QuestionAnswer,
            target.clone(),
            None,
            &ParamsValue::empty(),
            &answer,
            DurationMs::new(120_000),
        )
        .await
        .expect("the responder answers")
        .to_typed()
        .expect("decodes");
    assert_eq!(
        resolved.state,
        kr_protocol::question::QuestionState::Answered
    );
    let record = resolved
        .question()
        .expect("the responder's grant reaches the question it answered, so it is shown it")
        .answer
        .as_ref()
        .expect("the answer is recorded");
    assert_eq!(
        record.answer,
        kr_protocol::question::QuestionAnswer::Decision { decided: true }
    );
    assert_eq!(
        record.actor_id,
        kr_transport::listener::device_principal(&responder_record.device_id),
        "the answer names the principal the answering device acts under"
    );
    assert_eq!(record.device_id.as_ref(), Some(&responder_record.device_id));
    assert_eq!(record.question_revision, asked.revision);
    assert!(
        record.answered_at_ms.get() >= asked.created_at_ms.get(),
        "the answer carries the time it was given"
    );

    // The yes enlarged nothing: every grant reads back as it did, and the responder still cannot
    // close the session.
    let after = authority(&daemon, &mut local).await;
    assert_eq!(after.0, before.0, "an answer changed a device's grant");
    assert_eq!(
        after.1, before.1,
        "an answer issued or changed a shared grant"
    );
    assert_eq!(after.2, before.2, "an answer moved the authority revision");
    assert_eq!(
        refused_close(&session, target.clone(), session_id).await,
        ErrorCode::PermissionDenied
    );

    session.close();
    drop(reader);
    drop(terminal);
    close_session(&mut local, &host, session_id).await;
    daemon.stop().await;
}

/// KR-REQ-23.32 and KR-REQ-23.39 for the paired-device ingress: a device reads, from a session's
/// own worker, the questions an application inside that session asked, as far as its grant's
/// history reaches, and its agent reads are answered by the same worker.
///
/// Three devices. The first, whose grant reaches the whole retained history, reads the question
/// at the revision the worker holds it at. The second, whose grant retains no history and names
/// no question, reads none: what a question carries is session content, and the grant's history
/// scope decides it. The third, whose grant sees another session, is refused, as it always was.
/// An agent read naming an instance the session does not hold, the snapshot and the approval
/// record included, is answered by the session's worker the way it answers the owner's own client,
/// as a subject that has gone; the third device is refused it before anything reaches the worker.
#[ignore = "launches a worker process; run through scripts/end-to-end.sh"]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_reads_the_questions_and_agent_state_of_a_session_its_grant_reaches() {
    let host = Host::create();
    let owner = DeviceKeys::generate().expect("owner keys");
    let daemon = host.start(loopback(), &owner).await;
    let mut local = host.client().await;
    let Asked {
        created,
        target: _,
        question: asked,
        terminal,
        reader,
    } = asked_in_a_new_session(&host, &mut local).await;
    let session_id = created.session.session_id;
    let questions = kr_protocol::question::QuestionReadParams {
        session_id,
        question_id: Nullable::null(),
        include_resolved: true,
    };
    let subject = kr_protocol::agent::AgentSubject {
        session_id,
        application_instance_id: kr_protocol::ids::ApplicationInstanceId::new(kr_ipc::new_uuid()),
    };

    // The whole retained history: the question, at the revision the worker holds it at.
    let mut whole = proposing(&[ActionRight::SessionView], SessionSelector::Any);
    whole.history.lower_bound_ms = Nullable::some(kr_protocol::scalars::TimestampMs::new(0));
    let reaching = Device::create(&loopback()).await;
    let reaching_record = pair_with(&daemon, &reaching, &owner, whole).await;
    let session = connect(&daemon, &reaching, &reaching_record).await;
    let read: kr_protocol::question::QuestionReadResult = session
        .read(Method::QuestionRead, &questions)
        .await
        .expect("a device whose grant reaches the question reads it");
    assert_eq!(
        read.questions
            .iter()
            .map(|question| (question.question_id, question.revision))
            .collect::<Vec<_>>(),
        vec![(asked.question_id, asked.revision)]
    );
    // The agent reads reach the session's worker, whose broker holds no such instance. The two
    // that carry history go there with the grant's scope rather than being refused on the way.
    for refusal in [
        session
            .read::<_, kr_protocol::agent::AgentCapabilitiesResult>(
                Method::AgentCapabilities,
                &kr_protocol::agent::AgentCapabilitiesParams { subject },
            )
            .await
            .expect_err("the session holds no such instance"),
        session
            .read::<_, kr_protocol::agent::AgentCommandsResult>(
                Method::AgentCommands,
                &kr_protocol::agent::AgentCommandsParams { subject },
            )
            .await
            .expect_err("the session holds no such instance"),
        session
            .read::<_, kr_protocol::agent::AgentSnapshotResult>(
                Method::AgentSnapshot,
                &kr_protocol::agent::AgentSnapshotParams {
                    subject,
                    from_node: Nullable::null(),
                },
            )
            .await
            .expect_err("the session holds no such instance"),
        session
            .read::<_, kr_protocol::agent::AgentApprovalInspectResult>(
                Method::AgentApprovalInspect,
                &kr_protocol::agent::AgentApprovalInspectParams {
                    subject,
                    resource_id: kr_protocol::ids::PendingResourceId::new(kr_ipc::new_uuid()),
                },
            )
            .await
            .expect_err("the session holds no such instance"),
    ] {
        assert_eq!(refusal.code(), ErrorCode::StaleSession, "{refusal}");
    }
    session.close();

    // No retained history and no question named: no question.
    let current = Device::create(&loopback()).await;
    let current_record = pair_with(
        &daemon,
        &current,
        &owner,
        proposing(&[ActionRight::SessionView], SessionSelector::Any),
    )
    .await;
    let session = connect(&daemon, &current, &current_record).await;
    let read: kr_protocol::question::QuestionReadResult = session
        .read(Method::QuestionRead, &questions)
        .await
        .expect("the read is answered");
    assert!(
        read.questions.is_empty(),
        "a grant that retains no history and names no question reads none: {:?}",
        read.questions
    );
    session.close();

    // Another session's grant: refused, as it always was.
    let elsewhere = Device::create(&loopback()).await;
    let elsewhere_record = pair_with(
        &daemon,
        &elsewhere,
        &owner,
        proposing(
            &[ActionRight::SessionView],
            SessionSelector::These {
                session_ids: [SessionId::new(kr_ipc::new_uuid())].into_iter().collect(),
            },
        ),
    )
    .await;
    let session = connect(&daemon, &elsewhere, &elsewhere_record).await;
    let outside = session
        .read::<_, kr_protocol::question::QuestionReadResult>(Method::QuestionRead, &questions)
        .await
        .expect_err("a session outside the grant is refused");
    assert_eq!(outside.code(), ErrorCode::PermissionDenied, "{outside}");
    let outside = session
        .read::<_, kr_protocol::agent::AgentCapabilitiesResult>(
            Method::AgentCapabilities,
            &kr_protocol::agent::AgentCapabilitiesParams { subject },
        )
        .await
        .expect_err("a subject in a session outside the grant is refused");
    assert_eq!(outside.code(), ErrorCode::PermissionDenied, "{outside}");
    session.close();

    drop(reader);
    drop(terminal);
    close_session(&mut local, &host, session_id).await;
    daemon.stop().await;
}

/// Pairs a device whose grant holds `right` alone, over every session, and connects it.
async fn device_holding(
    daemon: &RunningDaemon,
    owner: &DeviceKeys,
    right: ActionRight,
) -> (Device, Session) {
    let device = Device::create(&loopback()).await;
    let record = pair_with(
        daemon,
        &device,
        owner,
        proposing(&[right], SessionSelector::Any),
    )
    .await;
    let session = connect(daemon, &device, &record).await;
    (device, session)
}

/// The target of a mutation on one session.
fn on_session(environment_id: EnvironmentId, session_id: SessionId) -> ActionTarget {
    ActionTarget {
        environment_id,
        session_id: Nullable::some(session_id),
        session_epoch: Nullable::some(kr_protocol::ids::SessionEpoch::V1),
        application_instance_id: Nullable::null(),
        agent_binding_revision: Nullable::null(),
    }
}

// Ignored by default: this suite starts real processes, and the binary it launches is built by
// `scripts/end-to-end.sh`, which runs it with `--include-ignored`. A suite that skipped itself
// silently when that binary was absent would report a pass for something it never ran.
/// KR-REQ-23.34: each session method needs its own right, at both doors. The owner at the local
/// socket is served `session.create`, `session.read`, `session.list` and `session.close`. A paired
/// device is served each of them only under that method's own right: viewing for the read and the
/// listing, creating for the create and closing for the close. A device holding one of these
/// rights is refused every method whose right it lacks.
#[ignore = "launches a worker process; run through scripts/end-to-end.sh"]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn each_session_method_needs_its_own_right_at_both_doors() {
    let host = Host::create();
    let owner = DeviceKeys::generate().expect("owner keys");
    let daemon = host.start(loopback(), &owner).await;
    let environment_id = host.environment_id;
    let mut local = host.client().await;
    let listing = kr_protocol::session::SessionListParams {
        environment_id: Nullable::null(),
        include_closed: false,
    };

    // The owner's own door.
    let created = create(&mut local, &host).await;
    let session_id = created.session.session_id;
    let read: SessionReadResult = local
        .request(Method::SessionRead, &SessionReadParams { session_id })
        .await
        .expect("the call reaches the daemon")
        .expect("the owner reads the session")
        .to_typed()
        .expect("decodes");
    assert_eq!(read.session.session_id, session_id);
    let listed: kr_protocol::session::SessionListResult = local
        .request(Method::SessionList, &listing)
        .await
        .expect("the call reaches the daemon")
        .expect("the owner lists the sessions")
        .to_typed()
        .expect("decodes");
    assert!(
        listed
            .sessions
            .iter()
            .any(|summary| summary.session_id == session_id)
    );

    // A device for each right, holding that right alone.
    let (_viewing, viewer) = device_holding(&daemon, &owner, ActionRight::SessionView).await;
    let (_creating, creator) = device_holding(&daemon, &owner, ActionRight::SessionCreate).await;
    let (_closing, closer) = device_holding(&daemon, &owner, ActionRight::SessionClose).await;

    // Viewing is the read's and the listing's right.
    let seen: SessionReadResult = viewer
        .read(Method::SessionRead, &SessionReadParams { session_id })
        .await
        .expect("the viewer reads the session");
    assert_eq!(seen.session.session_id, session_id);
    let listed: kr_protocol::session::SessionListResult = viewer
        .read(Method::SessionList, &listing)
        .await
        .expect("the viewer lists the sessions");
    assert!(
        listed
            .sessions
            .iter()
            .any(|summary| summary.session_id == session_id)
    );
    for other in [&creator, &closer] {
        let refused = other
            .read::<_, SessionReadResult>(Method::SessionRead, &SessionReadParams { session_id })
            .await
            .expect_err("a device without viewing does not read the session");
        assert_eq!(refused.code(), ErrorCode::PermissionDenied, "{refused}");
        let refused = other
            .read::<_, kr_protocol::session::SessionListResult>(Method::SessionList, &listing)
            .await
            .expect_err("a device without viewing does not list the sessions");
        assert_eq!(refused.code(), ErrorCode::PermissionDenied, "{refused}");
    }

    // Creating is the create's right. A paired device's own environment is never the session's, so
    // its create sends none, and it names no shell: choosing the program a session starts is the
    // right to type's.
    let parameters = SessionCreateParams {
        shell: Nullable::null(),
        environment_snapshot: Vec::new(),
        ..create_params(environment_id, host.tree().root())
    };
    for other in [&viewer, &closer] {
        let refused = other
            .mutate(
                Method::SessionCreate,
                ActionTarget::environment(environment_id),
                None,
                &ParamsValue::empty(),
                &parameters,
                DurationMs::new(120_000),
            )
            .await
            .expect_err("a device without creating creates nothing");
        assert_eq!(refused.code(), ErrorCode::PermissionDenied, "{refused}");
    }
    let made: SessionCreateResult = creator
        .mutate(
            Method::SessionCreate,
            ActionTarget::environment(environment_id),
            None,
            &ParamsValue::empty(),
            &parameters,
            DurationMs::new(120_000),
        )
        .await
        .expect("the creator creates a session")
        .to_typed()
        .expect("decodes");
    let made_id = made.session.session_id;
    assert_ne!(made_id, session_id);

    // Closing is the close's right.
    for other in [&viewer, &creator] {
        assert_eq!(
            refused_close(other, on_session(environment_id, made_id), made_id).await,
            ErrorCode::PermissionDenied
        );
    }
    closer
        .mutate(
            Method::SessionClose,
            on_session(environment_id, made_id),
            None,
            &ParamsValue::empty(),
            &SessionCloseParams {
                session_id: made_id,
            },
            DurationMs::new(120_000),
        )
        .await
        .expect("the closer closes the session");
    close_session(&mut local, &host, made_id).await;

    for session in [viewer, creator, closer] {
        session.close();
    }
    close_session(&mut local, &host, session_id).await;
    daemon.stop().await;
}

/// Pairs a device whose grant holds `rights` alone, over every session, and connects it.
#[cfg(unix)]
async fn device_with(
    daemon: &RunningDaemon,
    owner: &DeviceKeys,
    rights: &[ActionRight],
) -> (Device, Session) {
    let device = Device::create(&loopback()).await;
    let record = pair_with(
        daemon,
        &device,
        owner,
        proposing(rights, SessionSelector::Any),
    )
    .await;
    let session = connect(daemon, &device, &record).await;
    (device, session)
}

/// A program of the case's own that records that it ran: a script in `folder` that writes a marker
/// file and then waits for a line from its terminal. Returns the script's path and the marker's.
#[cfg(unix)]
fn a_program_that_leaves_a_marker(folder: &Path) -> (PathBuf, PathBuf) {
    use std::os::unix::fs::PermissionsExt;

    let program = folder.join("the-case-shell");
    let marker = folder.join("the-case-marker");
    std::fs::write(
        &program,
        format!(
            "#!/bin/sh\nprintf ran > '{}'\nread line\n",
            marker.display()
        ),
    )
    .expect("the program is written");
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755))
        .expect("the program can be run");
    (program, marker)
}

/// Waits, for at most [`PATIENCE`], for `marker` to exist, and says whether it does.
#[cfg(unix)]
async fn marker_appears(marker: &Path) -> bool {
    let deadline = tokio::time::Instant::now() + PATIENCE;
    while !marker.exists() && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    marker.exists()
}

/// Asks, as the device `session` belongs to, for a session in the stock-shell mode that names
/// `shell` when there is one, and returns what the host answered.
#[cfg(unix)]
async fn device_creates(
    session: &Session,
    host: &Host,
    shell: Option<&Path>,
) -> Result<SessionCreateResult, kr_client::error::ClientError> {
    let parameters = SessionCreateParams {
        shell: Nullable(shell.map(|shell| shell.display().to_string())),
        environment_snapshot: Vec::new(),
        ..create_params(host.environment_id, host.tree().root())
    };
    let settled = session
        .mutate(
            Method::SessionCreate,
            ActionTarget::environment(host.environment_id),
            None,
            &ParamsValue::empty(),
            &parameters,
            DurationMs::new(120_000),
        )
        .await?;
    Ok(settled.to_typed().expect("decodes"))
}

/// A paired device that may create sessions and view them, and may not type in terminals, names a
/// program for a session in the stock-shell mode. The host refuses it for the right the device
/// lacks, and the program does not run.
#[cfg(unix)]
#[ignore = "launches a worker process; run through scripts/end-to-end.sh"]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_that_may_not_type_cannot_make_the_host_start_a_program_it_names() {
    let host = Host::create();
    let owner = DeviceKeys::generate().expect("owner keys");
    let daemon = host.start(loopback(), &owner).await;
    let scratch = kr_ipc::testing::PrivateTempDir::create();
    let (program, marker) = a_program_that_leaves_a_marker(scratch.path());
    let (_device, session) = device_with(
        &daemon,
        &owner,
        &[ActionRight::SessionView, ActionRight::SessionCreate],
    )
    .await;

    let refused = device_creates(&session, &host, Some(&program))
        .await
        .expect_err("a device that may not type names no shell");

    let kr_client::error::ClientError::Host(error) = &refused else {
        panic!("the host refused the create: {refused}");
    };
    assert_eq!(error.code, ErrorCode::PermissionDenied, "{error:?}");
    assert!(
        error.message.contains("right to type in terminals"),
        "{error:?}"
    );
    // A launch that went on after the answer would write the marker within the bound.
    let ran = marker_appears(&marker).await;
    session.close();
    daemon.stop().await;
    assert!(!ran, "the program the device named ran");
}

/// The control: a device that may type names the same program, and the host starts it.
#[cfg(unix)]
#[ignore = "launches a worker process; run through scripts/end-to-end.sh"]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_that_may_type_makes_the_host_start_the_program_it_names() {
    let host = Host::create();
    let owner = DeviceKeys::generate().expect("owner keys");
    let daemon = host.start(loopback(), &owner).await;
    let mut local = host.client().await;
    let scratch = kr_ipc::testing::PrivateTempDir::create();
    let (program, marker) = a_program_that_leaves_a_marker(scratch.path());
    let (_device, session) = device_with(
        &daemon,
        &owner,
        &[
            ActionRight::SessionView,
            ActionRight::SessionCreate,
            ActionRight::TerminalInput,
        ],
    )
    .await;

    let made = device_creates(&session, &host, Some(&program))
        .await
        .expect("a device that may type names a shell");

    let ran = marker_appears(&marker).await;
    close_session(&mut local, &host, made.session.session_id).await;
    assert!(ran, "the program the device named did not run");

    session.close();
    daemon.stop().await;
}

/// A device that may not type creates a session that names no shell: the session starts the host's
/// own, and the host starts nothing else.
#[cfg(unix)]
#[ignore = "launches a worker process; run through scripts/end-to-end.sh"]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_that_may_not_type_makes_the_host_start_its_own_shell() {
    let host = Host::create();
    let owner = DeviceKeys::generate().expect("owner keys");
    let daemon = host.start(loopback(), &owner).await;
    let mut local = host.client().await;
    let (_device, session) = device_with(
        &daemon,
        &owner,
        &[ActionRight::SessionView, ActionRight::SessionCreate],
    )
    .await;

    let made = device_creates(&session, &host, None)
        .await
        .expect("a device that may create sessions names no shell");

    close_session(&mut local, &host, made.session.session_id).await;
    assert_eq!(
        made.session.shell_path,
        kr_worker::default_shell::resolve(None),
        "the session starts the shell this host resolves when a request names none"
    );

    session.close();
    daemon.stop().await;
}

/// The owner's own door names a program as it always could, and the host starts it.
#[cfg(unix)]
#[ignore = "launches a worker process; run through scripts/end-to-end.sh"]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_local_door_makes_the_host_start_the_program_it_names() {
    let host = Host::create();
    let owner = DeviceKeys::generate().expect("owner keys");
    let daemon = host.start(loopback(), &owner).await;
    let mut local = host.client().await;
    let scratch = kr_ipc::testing::PrivateTempDir::create();
    let (program, marker) = a_program_that_leaves_a_marker(scratch.path());
    let parameters = SessionCreateParams {
        shell: Nullable::some(program.display().to_string()),
        ..create_params(host.environment_id, host.tree().root())
    };

    let made: SessionCreateResult = local
        .mutate(
            Method::SessionCreate,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(host.environment_id),
            &parameters,
        )
        .await
        .expect("the call reaches the daemon")
        .map(|value| value.to_typed().expect("decodes"))
        .unwrap_or_else(|error| panic!("the create failed: {error}"));

    let ran = marker_appears(&marker).await;
    close_session(&mut local, &host, made.session.session_id).await;
    assert!(ran, "the program the owner named did not run");

    daemon.stop().await;
}

/// Reads a session's retained history on its worker's own endpoint, from the start.
async fn retained_history(created: &SessionCreateResult) -> String {
    let mut on_worker = LocalClient::connect(
        &kr_ipc::paths::Endpoint::from_path(
            created
                .endpoint
                .as_ref()
                .cloned()
                .expect("a live session names its worker"),
        )
        .expect("a worker endpoint"),
        LocalClientKind::Cli,
        build(),
    )
    .await
    .expect("the local client reaches the worker");
    let mut from_cursor = U64::ZERO;
    let mut retained = String::new();
    loop {
        let page: kr_protocol::recovery::HistoryPageResult = on_worker
            .request(
                Method::HistoryPage,
                &kr_protocol::recovery::HistoryPageParams {
                    session_id: created.session.session_id,
                    from_cursor,
                    max_bytes: U64::new(256 * 1024),
                },
            )
            .await
            .expect("the call reaches the worker")
            .expect("the page is served")
            .to_typed()
            .expect("decodes");
        if page.bytes.as_slice().is_empty() {
            return retained;
        }
        retained.push_str(&String::from_utf8_lossy(page.bytes.as_slice()));
        from_cursor = page.next_cursor;
    }
}

/// Takes the input lease on `attachment_id`.
async fn acquire(
    session: &Session,
    environment_id: EnvironmentId,
    session_id: SessionId,
    attachment_id: AttachmentId,
) -> InputAcquireResult {
    session
        .mutate(
            Method::InputAcquire,
            on_session(environment_id, session_id),
            None,
            &ParamsValue::empty(),
            &InputAcquireParams {
                session_id,
                attachment_id,
                expected_epoch: Nullable::null(),
            },
            DurationMs::new(120_000),
        )
        .await
        .expect("the lease is settled")
        .to_typed()
        .expect("a lease")
}

// Ignored by default: this suite starts real processes, and the binary it launches is built by
// `scripts/end-to-end.sh`, which runs it with `--include-ignored`. A suite that skipped itself
// silently when that binary was absent would report a pass for something it never ran.
/// KR-REQ-09.20: a client's reconnect acquires a new input stream identity, and the keystrokes the
/// old stream carried are never replayed: what was left unacknowledged is dropped, not sent again.
///
/// KR-REQ-23.22: a live reconnect is a new connection identity with a new input stream, and old
/// raw input is never replayed. The device types one command and sees it acknowledged, then types
/// another and loses the connection before that one's answer comes back. What the client carries
/// across holds no input and nothing to send again. The next connection has an identity of
/// its own; either command sent again under the old connection's attachment, lease and sequence is
/// refused there, and a new attachment's lease starts an input stream of its own at sequence zero,
/// which the shell runs. Afterwards the acknowledged command ran exactly once and the uncertain one
/// at most once.
#[ignore = "launches a worker process; run through scripts/end-to-end.sh"]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_reconnect_opens_a_new_input_stream_and_replays_no_input() {
    use kr_client::transport::ControlTransport as _;

    /// What the command typed just before the connection is lost prints, and the command itself.
    const UNCERTAIN: &str = "kalareach-uncertain";
    const UNCERTAIN_COMMAND: &str = "printf 'kala%s-uncertain\n' reach\n";

    let host = Host::create();
    let owner = DeviceKeys::generate().expect("owner keys");
    let daemon = host.start(loopback(), &owner).await;
    let environment_id = host.environment_id;
    let mut local = host.client().await;
    let created = create(&mut local, &host).await;
    let session_id = created.session.session_id;
    let device = Device::create(&loopback()).await;
    let record = pair(&daemon, &device, &owner).await;

    // The first connection attaches, takes the input lease and types on it.
    let first = pairing_calls::connect_until_answered(
        &device.endpoint,
        host_addr_of(&daemon),
        &device.paired_identity(record.device_id),
        &host_paired_record(&daemon),
    )
    .await
    .expect("the device connects");
    let first_connection = first.connection_id();
    let session = Session::start(Arc::new(first)).expect("a session");
    let attached = attach(&session, environment_id, session_id).await;
    let old = acquire(&session, environment_id, session_id, attached.typing).await;
    let old_attachment = attached.typing;
    let mut input = Typing::open(&session, environment_id, session_id, old_attachment)
        .await
        .expect("the input lane opens");
    let mut events = session.events();
    input
        .type_bytes(old.lease.epoch, MARKER_COMMAND.as_bytes())
        .await
        .expect("the first command is accepted");
    observe(&session, &mut events, MARKER).await;

    // The second command is handed to the connection, and the connection is lost before the
    // host's acceptance can come back: its delivery is uncertain. The lane admits the command and
    // the case reads what the lane has told so far, which is nothing of it, before the
    // connection ends; the lane's own end then tells where the epoch's frames stand.
    {
        input
            .lane()
            .try_send(UNCERTAIN_COMMAND.as_bytes())
            .expect("the lane takes the second command");
        while let Some(told) = input.events().try_recv() {
            assert!(
                !matches!(&told, kr_client::input::InputEvent::Accepted { through, .. } if through.get() >= 1),
                "the acceptance came back before the connection could be lost: {told:?}"
            );
        }
        session.close();
        let ended = within_patience("the lane to end with the connection", async {
            loop {
                match input.events().recv().await {
                    Some(kr_client::input::InputEvent::Ended { sets, .. }) => return sets,
                    Some(kr_client::input::InputEvent::Accepted { through, .. })
                        if through.get() >= 1 =>
                    {
                        panic!("the second command was accepted before the connection ended")
                    }
                    Some(_) => {}
                    None => panic!("the lane told nothing of its end"),
                }
            }
        })
        .await
        .expect("the lane's end tells where the epoch's frames stand");
        assert_eq!(
            (
                ended.accepted.frames,
                ended.refused.frames,
                ended.uncertain.frames + ended.unsent.frames
            ),
            (1, 0, 1),
            "the first command was accepted, and the second never was: {ended:?}"
        );
    }
    drop(input);
    let mut carried = session.cursors().await;
    carried.reconnected();
    assert!(
        session.submitted_actions().await.is_empty()
            && unresolved_actions(&session).await.is_empty(),
        "the client carries nothing to send again: raw input is no action"
    );
    drop(session);

    let second = pairing_calls::connect_until_answered(
        &device.endpoint,
        host_addr_of(&daemon),
        &device.paired_identity(record.device_id),
        &host_paired_record(&daemon),
    )
    .await
    .expect("the device reconnects");
    assert_ne!(
        second.connection_id(),
        first_connection,
        "a reconnect is a connection identity of its own"
    );
    let session = Session::resume(Arc::new(second), carried).expect("a resumed session");

    // The new connection attaches first. The attach fixes the connection's route to the worker, which
    // a stream's admission waits for, so a stream opened after it is let in and what it carries
    // reaches the decision on the old lease.
    let attached = attach(&session, environment_id, session_id).await;

    // A client that replayed would send each command again exactly as it went, on a lane of this
    // connection for the old attachment, under the old connection's lease and the first sequence of
    // it. Neither is carried on this connection, and the host turns it away in one of two ways,
    // by the path that carries typing to the worker: on the worker's lane path the worker binds a
    // lane only for an attachment that the connection's own link owns, so the host ends the stream
    // before its first word; on the serial path the lane opens and the frame is turned away. Either
    // passes, and the case prints which one answered. An open that ran out of time never put the
    // old lease to a decision and fails the case. The history below holds on both paths: nothing
    // the replay carried ran.
    for command in [MARKER_COMMAND, UNCERTAIN_COMMAND] {
        let turned_away = Typing::replay(
            &session,
            environment_id,
            session_id,
            old_attachment,
            old.lease.epoch,
            command.as_bytes(),
        )
        .await
        .unwrap_or_else(|why| {
            panic!("the replay of {command:?} was not turned away by the host: {why}")
        });
        println!("the replay of {command:?}: {turned_away}");
    }

    // A new attachment's lease is a new input stream, and it starts at sequence zero.
    let new = acquire(&session, environment_id, session_id, attached.typing).await;
    assert!(
        new.lease.epoch > old.lease.epoch,
        "the new stream is under a lease of its own"
    );
    let mut events = session.events();
    let mut input = Typing::open(&session, environment_id, session_id, attached.typing)
        .await
        .expect("the input lane opens");
    input
        .type_bytes(new.lease.epoch, SECOND_MARKER_COMMAND.as_bytes())
        .await
        .expect("the new stream's first batch is accepted");
    observe(&session, &mut events, SECOND_MARKER).await;

    // Each command ran as often as it was delivered, and no more: the acknowledged one once, the
    // uncertain one at most once, and the new stream's once.
    let history = retained_history(&created).await;
    let ran = |marker: &str| occurrences(history.as_bytes(), marker.as_bytes());
    assert_eq!(ran(MARKER), 1, "{history:?}");
    assert!(ran(UNCERTAIN) <= 1, "{history:?}");
    assert_eq!(ran(SECOND_MARKER), 1, "{history:?}");

    session.close();
    close_session(&mut local, &host, session_id).await;
    daemon.stop().await;
}

/// The actions whose outcome the session has not seen settled: those whose receipt is not terminal
/// and those sent with no receipt back. A send refused for now is not one of them, because the
/// host decided nothing of it.
async fn unresolved_actions(session: &Session) -> Vec<kr_protocol::ids::ActionId> {
    let (receipts, submitted) = session.outcomes().await;
    let mut actions = receipts.unresolved();
    for action in submitted.iter().filter(|action| !action.refused_for_now) {
        if !actions.contains(&action.action_id) {
            actions.push(action.action_id);
        }
    }
    actions.sort_unstable();
    actions
}

/// How many times `needle` occurs in `haystack`.
fn occurrences(haystack: &[u8], needle: &[u8]) -> usize {
    haystack
        .windows(needle.len())
        .filter(|window| *window == needle)
        .count()
}

// Ignored by default: this suite starts real processes, and the binary it launches is built by
// `scripts/end-to-end.sh`, which runs it with `--include-ignored`. A suite that skipped itself
// silently when that binary was absent would report a pass for something it never ran.
/// KR-ACC-001: one query responder, with a local client and a remote device attached to the same
/// session. The application asks the terminal what it is: the host answers it exactly once, the
/// question reaches neither client, and the application goes on to its next line rather than
/// waiting for an answer that never comes.
#[ignore = "launches a worker process; run through scripts/end-to-end.sh"]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_responder_answers_a_query_with_a_local_and_a_remote_client_attached() {
    use kr_protocol::envelope::ControlFrame;

    let host = Host::create();
    let owner = DeviceKeys::generate().expect("owner keys");
    let daemon = host.start(loopback(), &owner).await;
    let environment_id = host.environment_id;
    let mut local = host.client().await;
    let created = create(&mut local, &host).await;
    let session_id = created.session.session_id;

    // A local client on the worker's own endpoint, watching the session's output.
    let mut watcher = LocalClient::connect(
        &kr_ipc::paths::Endpoint::from_path(
            created
                .endpoint
                .as_ref()
                .cloned()
                .expect("a live session names its worker"),
        )
        .expect("a worker endpoint"),
        LocalClientKind::Cli,
        build(),
    )
    .await
    .expect("the local client reaches the worker");
    let watching: SessionAttachResult = watcher
        .mutate(
            Method::SessionAttach,
            ActionId::new(kr_ipc::new_uuid()),
            on_session(environment_id, session_id),
            &SessionAttachParams {
                session_id,
                mode: AttachMode::Semantic,
                claim_geometry: false,
                dimensions: Nullable::null(),
                terminal_profile_id: Nullable::null(),
                requested: [AttachmentCapability::ObserveTerminal]
                    .into_iter()
                    .collect(),
            },
        )
        .await
        .expect("the call reaches the worker")
        .expect("the local attachment is admitted")
        .to_typed()
        .expect("an attachment");
    watcher
        .request(
            Method::EventsSubscribe,
            &kr_protocol::recovery::EventsSubscribeParams {
                session_id,
                attachment_id: watching.attachment.attachment_id,
                streams: [EventStream::Output].into_iter().collect(),
                from_cursor: Nullable::null(),
            },
        )
        .await
        .expect("the call reaches the worker")
        .expect("the local subscription succeeds");

    // A paired device, attached over the network, which types.
    let device = Device::create(&loopback()).await;
    let record = pair(&daemon, &device, &owner).await;
    let session = connect(&daemon, &device, &record).await;
    let attached = attach(&session, environment_id, session_id).await;
    let lease = acquire(&session, environment_id, session_id, attached.typing).await;
    let mut input = Typing::open(&session, environment_id, session_id, attached.typing)
        .await
        .expect("the input lane opens");
    let mut events = session.events();
    // The shell asks the terminal what it is, waits for the answer's line to end, and says it went
    // on. The answer the host writes into its input is echoed back out as ordinary text.
    input
        .type_bytes(
            lease.lease.epoch,
            b"printf '\\033[c'; read -r _; printf 'kala%s-after\\n' reach\n",
        )
        .await
        .expect("the command is accepted");
    let answered = observe(&session, &mut events, "[?62;22c").await;
    input
        .type_bytes(lease.lease.epoch, b"\n")
        .await
        .expect("the line ends");
    let remote = format!(
        "{answered}{}",
        observe(&session, &mut events, "kalareach-after").await
    );

    // What the local client was sent, up to the line the application printed after its answer.
    let deadline = tokio::time::Instant::now() + PATIENCE;
    let mut seen = Vec::new();
    while occurrences(&seen, b"kalareach-after") == 0 {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        match tokio::time::timeout(remaining, watcher.recv()).await {
            Ok(Ok(ControlFrame::Notification(notification)))
                if notification.event_type.as_str() == "session.output" =>
            {
                if let Ok(event) = notification.payload.to_typed::<OutputEvent>() {
                    seen.extend_from_slice(event.bytes.as_slice());
                }
            }
            Ok(Ok(_)) => {}
            Ok(Err(error)) => panic!("the local client's connection ended: {error}"),
            Err(_) => panic!(
                "the local client was never sent the line after the answer: {:?}",
                String::from_utf8_lossy(&seen)
            ),
        }
    }

    // One answer, written by the host into the application's input and echoed once.
    let history = retained_history(&created).await;
    assert_eq!(
        occurrences(history.as_bytes(), b"[?62;22c"),
        1,
        "the query was answered exactly once: {history:?}"
    );
    // The question itself reached neither client, so neither could answer it a second time.
    assert_eq!(
        occurrences(&seen, b"\x1b[c"),
        0,
        "{:?}",
        String::from_utf8_lossy(&seen)
    );
    assert!(!remote.contains("\u{1b}[c"), "{remote:?}");
    assert!(remote.contains("kalareach-after"));

    session.close();
    drop(watcher);
    close_session(&mut local, &host, session_id).await;
    daemon.stop().await;
}

/// The questions a read was answered with, by identity, in the order it gave them.
fn asked_ids(
    read: &kr_protocol::question::QuestionReadResult,
) -> Vec<kr_protocol::ids::QuestionId> {
    read.questions
        .iter()
        .map(|question| question.question_id)
        .collect()
}

/// KR-REQ-25.10 and KR-REQ-18.03 over the real network path, for a share that includes the screen.
/// A line is on the session's screen before anything is shared. The owner is shown it in the
/// preview, as the text itself. The device it is shared with, whose own pairing grant reaches no
/// session, attaches and subscribes only once it has redeemed the invitation, is sent what the
/// session prints from then on, and is cut off when the owner withdraws the share.
#[ignore = "launches a worker process; run through scripts/end-to-end.sh"]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_25_10_a_device_given_the_screen_is_shown_it_and_follows_it_until_the_share_is_withdrawn()
 {
    let host = Host::create();
    let owner = DeviceKeys::generate().expect("owner keys");
    let daemon = host.start(loopback(), &owner).await;
    let mut local = host.client().await;
    let created = create(&mut local, &host).await;
    let session_id = created.session.session_id;
    let on_session = ActionTarget {
        environment_id: host.environment_id,
        session_id: Nullable::some(session_id),
        session_epoch: Nullable::some(kr_protocol::ids::SessionEpoch::V1),
        application_instance_id: Nullable::null(),
        agent_binding_revision: Nullable::null(),
    };
    let on_the_host = ActionTarget {
        environment_id: host.environment_id,
        session_id: Nullable::null(),
        session_epoch: Nullable::null(),
        application_instance_id: Nullable::null(),
        agent_binding_revision: Nullable::null(),
    };

    // A device that types puts a line on the screen before anything is shared.
    let typist = Device::create(&loopback()).await;
    let typist_record = pair(&daemon, &typist, &owner).await;
    let typing = connect(&daemon, &typist, &typist_record).await;
    let attached = attach(&typing, host.environment_id, session_id).await;
    let mut input = Typing::open(&typing, host.environment_id, session_id, attached.typing)
        .await
        .expect("the input lane opens");
    let printed = type_and_observe(
        &typing,
        &mut input,
        host.environment_id,
        session_id,
        attached.typing,
        MARKER_COMMAND,
    )
    .await;
    assert!(printed.contains(MARKER));

    // The device the owner shares with is paired under a grant that reaches no session.
    let viewer = Device::create(&loopback()).await;
    let viewer_record = pair_with(
        &daemon,
        &viewer,
        &owner,
        proposing(&[ActionRight::SessionView], SessionSelector::None),
    )
    .await;
    let selection = kr_protocol::sharing::RoleSelection {
        include_live_screen: true,
        ..kr_protocol::sharing::RoleSelection::plain(kr_protocol::sharing::SessionRole::Viewer)
    };
    let issued: kr_protocol::sharing::GrantCreateResult = local
        .mutate(
            Method::GrantCreate,
            ActionId::new(kr_ipc::new_uuid()),
            on_session.clone(),
            &kr_protocol::sharing::GrantCreateParams {
                session_id,
                recipient_device_id: viewer_record.device_id,
                parent_grant_id: Nullable::null(),
                accepted_notices: kr_protocol::sharing::AuthorityNotice::for_actions(
                    &selection.actions(),
                ),
                selection,
                lifetime_ms: Nullable::null(),
                owner_confirmation: Nullable::null(),
            },
        )
        .await
        .expect("the call reaches the daemon")
        .expect("the share is written")
        .to_typed()
        .expect("decodes");
    let shown = issued
        .preview
        .live_screen
        .0
        .expect("the owner is shown the screen being shared");
    assert!(!shown.truncated);
    assert!(
        shown.lines.iter().any(|line| line.contains(MARKER)),
        "the preview is the text on the screen, printed before the share: {shown:?}"
    );

    // Until it is redeemed the share reaches nothing.
    let session = connect(&daemon, &viewer, &viewer_record).await;
    let before = session
        .mutate(
            Method::SessionAttach,
            on_session.clone(),
            None,
            &ParamsValue::empty(),
            &SessionAttachParams {
                session_id,
                mode: AttachMode::Semantic,
                claim_geometry: false,
                dimensions: Nullable::null(),
                terminal_profile_id: Nullable::null(),
                requested: [AttachmentCapability::ObserveTerminal]
                    .into_iter()
                    .collect(),
            },
            DurationMs::new(120_000),
        )
        .await
        .expect_err("a share nobody redeemed attaches nothing");
    assert_eq!(before.code(), ErrorCode::PermissionDenied);

    // The device is told what it is offered before it accepts, and the offer carries that the
    // screen is included and none of the text on it: the text the owner was shown goes to no
    // device until the share is redeemed and the device attaches.
    let offered: kr_protocol::sharing::GrantHeldResult = session
        .read(
            Method::GrantHeld,
            &kr_protocol::sharing::GrantHeldParams {
                offers_after: Nullable::null(),
                shares_after: Nullable::null(),
            },
        )
        .await
        .expect("the device asks what it is offered");
    assert_eq!(offered.offers.len(), 1);
    assert_eq!(
        offered.offers[0].invitation_id,
        issued.preview.invitation_id
    );
    assert_eq!(offered.offers[0].grant_id, issued.grant.grant_id);
    assert_eq!(
        offered.offers[0].display_number,
        created.session.display_number
    );
    assert!(offered.offers[0].includes_live_screen);
    assert!(offered.shares.is_empty());
    let on_the_wire = kr_cbor::to_canonical_vec(&offered).expect("the offer encodes");
    assert!(
        !on_the_wire
            .windows(MARKER.len())
            .any(|window| window == MARKER.as_bytes()),
        "the offer carries no text of the screen it includes"
    );
    let _: kr_protocol::sharing::GrantRedeemResult = session
        .mutate(
            Method::GrantRedeem,
            on_the_host.clone(),
            None,
            &ParamsValue::empty(),
            &kr_protocol::sharing::GrantRedeemParams {
                invitation_id: issued.preview.invitation_id,
            },
            DurationMs::new(120_000),
        )
        .await
        .expect("the invitation is redeemed")
        .to_typed()
        .expect("decodes");

    // Redeemed, the offer has become a share the device holds.
    let held: kr_protocol::sharing::GrantHeldResult = session
        .read(
            Method::GrantHeld,
            &kr_protocol::sharing::GrantHeldParams {
                offers_after: Nullable::null(),
                shares_after: Nullable::null(),
            },
        )
        .await
        .expect("the device asks what it holds");
    assert!(held.offers.is_empty());
    assert_eq!(held.shares.len(), 1);
    assert_eq!(held.shares[0].grant.grant_id, issued.grant.grant_id);

    // Redeemed, it attaches and follows the screen.
    let watching = attach_one(
        &session,
        host.environment_id,
        session_id,
        &[AttachmentCapability::ObserveTerminal],
    )
    .await;
    let mut events = session.events();
    let mut restoration = Restoration::start(output_stream(), &session.cursors().await);
    let params = restoration
        .subscribe_params(session_id, watching, &[EventStream::Output])
        .expect("the stream is waiting to subscribe");
    session
        .subscribe_events(&params)
        .await
        .expect("the share includes the live screen, so the device subscribes");
    restoration.subscribed().expect("the order is kept");
    input
        .type_bytes(
            kr_protocol::ids::InputLeaseEpoch::new(1),
            SECOND_MARKER_COMMAND.as_bytes(),
        )
        .await
        .expect("the second command is accepted");
    let seen = observe(&session, &mut events, SECOND_MARKER).await;
    assert!(seen.contains(SECOND_MARKER));

    // The owner withdraws the share: the device is served nothing more.
    local
        .mutate(
            Method::GrantRevoke,
            ActionId::new(kr_ipc::new_uuid()),
            on_the_host,
            &kr_protocol::sharing::GrantRevokeParams {
                grant_id: issued.grant.grant_id,
            },
        )
        .await
        .expect("the call reaches the daemon")
        .expect("the share is revoked");
    let after = session
        .read::<_, SessionReadResult>(Method::SessionRead, &SessionReadParams { session_id })
        .await;
    assert!(
        after.is_err(),
        "a device whose share was withdrawn is not served: {after:?}"
    );

    typing.close();
    session.close();
    close_session(&mut local, &host, session_id).await;
    daemon.stop().await;
}

/// KR-REQ-10.49, KR-REQ-10.51 and KR-REQ-25.01 over the real network path: earlier history is
/// opt-in. Two devices are paired under the same grant, which has no history cursor and no live
/// screen. One is paired before an application inside a session asks a question, the other after.
/// The first reads the question from the worker and is shown its item in the inbox; the second reads
/// none of it and is shown no item, though both are admitted to the session; the owner reads and is
/// shown it.
#[ignore = "launches a worker process; run through scripts/end-to-end.sh"]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_10_49_a_device_under_a_grant_with_no_cursor_reads_what_is_first_seen_after_its_pairing()
 {
    let host = Host::create();
    let owner = DeviceKeys::generate().expect("owner keys");
    let daemon = host.start(loopback(), &owner).await;
    let mut local = host.client().await;
    let grant = || proposing(&[ActionRight::SessionView], SessionSelector::Any);

    let early = Device::create(&loopback()).await;
    let early_record = pair_with(&daemon, &early, &owner, grant()).await;
    let early_session = connect(&daemon, &early, &early_record).await;

    let Asked {
        created,
        question: asked,
        terminal,
        reader,
        ..
    } = asked_in_a_new_session(&host, &mut local).await;
    let session_id = created.session.session_id;

    let late = Device::create(&loopback()).await;
    let late_record = pair_with(&daemon, &late, &owner, grant()).await;
    let late_session = connect(&daemon, &late, &late_record).await;

    let questions = kr_protocol::question::QuestionReadParams {
        session_id,
        question_id: Nullable::null(),
        include_resolved: true,
    };
    let early_read: kr_protocol::question::QuestionReadResult = early_session
        .read(Method::QuestionRead, &questions)
        .await
        .expect("the device is admitted to the session and reads its questions");
    let late_read: kr_protocol::question::QuestionReadResult = late_session
        .read(Method::QuestionRead, &questions)
        .await
        .expect("the device is admitted to the session and reads its questions");
    assert_eq!(
        asked_ids(&early_read),
        vec![asked.question_id],
        "the device paired before the question reads it"
    );
    assert!(
        asked_ids(&late_read).is_empty(),
        "the device paired after it reads none of it"
    );

    // The inbox: the daemon raises the item once it has read the question from the worker.
    let page = kr_protocol::attention::AttentionReadParams {
        session_id: Nullable::null(),
        include_acknowledged: true,
        max_items: kr_protocol::scalars::U64::new(50),
        after: Nullable::null(),
    };
    let started = tokio::time::Instant::now();
    loop {
        let owners: kr_protocol::attention::AttentionReadResult = local
            .request(Method::AttentionRead, &page)
            .await
            .expect("the call reaches the daemon")
            .expect("the owner reads the inbox")
            .to_typed()
            .expect("decodes");
        if !owners.items.is_empty() {
            break;
        }
        assert!(
            started.elapsed() < PATIENCE,
            "the question never reached the owner's inbox"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let early_items: kr_protocol::attention::AttentionReadResult = early_session
        .read(Method::AttentionRead, &page)
        .await
        .expect("the device reads the inbox");
    let late_items: kr_protocol::attention::AttentionReadResult = late_session
        .read(Method::AttentionRead, &page)
        .await
        .expect("the device reads the inbox");
    assert_eq!(early_items.items.len(), 1, "{early_items:?}");
    assert!(late_items.items.is_empty(), "{late_items:?}");

    early_session.close();
    late_session.close();
    drop(reader);
    drop(terminal);
    close_session(&mut local, &host, session_id).await;
    daemon.stop().await;
}

/// KR-REQ-10.51, KR-REQ-25.10 and KR-REQ-18.03 over the real network path: the local owner shares
/// a session with a paired device, naming a question an application inside the session asked
/// before the history bound the share sets. The owner is shown the question as the session's own
/// worker holds it. The device, whose own pairing grant reaches no session, reads nothing of the
/// session until it redeems the invitation, and then reads that question from the worker while it
/// is open, and not once it has been answered. A device whose grant reaches back to the same
/// moment and names nothing never reads it, and a device the invitation does not name cannot
/// redeem it and is told nothing about it.
/// KR-REQ-25.28, the part about a device paired with no session: the device whose pairing grant
/// reaches no session reads nothing of it, twice, before it redeems the invitation it was given.
#[ignore = "launches a worker process; run through scripts/end-to-end.sh"]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_10_51_a_device_reads_the_question_its_grant_names_while_it_is_open() {
    let host = Host::create();
    let owner = DeviceKeys::generate().expect("owner keys");
    let daemon = host.start(loopback(), &owner).await;
    let mut local = host.client().await;
    let Asked {
        created,
        target,
        question: asked,
        terminal,
        mut reader,
    } = asked_in_a_new_session(&host, &mut local).await;
    let session_id = created.session.session_id;
    let bound = asked.created_at_ms.get() + 1;
    let only_this_session = || SessionSelector::These {
        session_ids: [session_id].into_iter().collect(),
    };

    // The device the owner shares with is paired the way a person who was only ever asked to look
    // at one session is: under a grant that reaches no session at all.
    let named = Device::create(&loopback()).await;
    let named_record = pair_with(
        &daemon,
        &named,
        &owner,
        proposing(&[ActionRight::SessionView], SessionSelector::None),
    )
    .await;
    let named_device_id = named_record.device_id;
    let questions = kr_protocol::question::QuestionReadParams {
        session_id,
        question_id: Nullable::null(),
        include_resolved: true,
    };
    let session = connect(&daemon, &named, &named_record).await;
    let before = session
        .read::<_, kr_protocol::question::QuestionReadResult>(Method::QuestionRead, &questions)
        .await
        .expect_err("a device whose grant reaches no session reads nothing of it");
    assert_eq!(before.code(), ErrorCode::PermissionDenied);

    // The owner shares the session with it, reaching back to just after the question and naming
    // it, and is shown the question as the worker holds it.
    let selection = kr_protocol::sharing::RoleSelection {
        history_from_cursor_ms: Nullable::some(kr_protocol::scalars::TimestampMs::new(bound)),
        named_questions: [asked.question_id].into_iter().collect(),
        ..kr_protocol::sharing::RoleSelection::plain(kr_protocol::sharing::SessionRole::Viewer)
    };
    let share = kr_protocol::sharing::GrantCreateParams {
        session_id,
        recipient_device_id: named_device_id,
        parent_grant_id: Nullable::null(),
        accepted_notices: kr_protocol::sharing::AuthorityNotice::for_actions(&selection.actions()),
        selection,
        lifetime_ms: Nullable::null(),
        owner_confirmation: Nullable::null(),
    };
    let issued: kr_protocol::sharing::GrantCreateResult = local
        .mutate(
            Method::GrantCreate,
            ActionId::new(kr_ipc::new_uuid()),
            target.clone(),
            &share,
        )
        .await
        .expect("the call reaches the daemon")
        .expect("the share is written")
        .to_typed()
        .expect("decodes");
    assert_eq!(
        issued.preview.named_questions,
        vec![kr_protocol::sharing::NamedQuestionPreview {
            question_id: asked.question_id,
            revision: asked.revision,
            question: asked.question.clone(),
            created_at_ms: asked.created_at_ms,
        }]
    );
    // The invitation authorises nothing until it is redeemed.
    let still_nothing = session
        .read::<_, kr_protocol::question::QuestionReadResult>(Method::QuestionRead, &questions)
        .await
        .expect_err("a share nobody redeemed reads nothing");
    assert_eq!(still_nothing.code(), ErrorCode::PermissionDenied);

    // A device the invitation does not name cannot redeem it, and is told what it would be told
    // of an invitation that does not exist.
    let other = Device::create(&loopback()).await;
    let other_record = pair_with(
        &daemon,
        &other,
        &owner,
        proposing(&[ActionRight::SessionView], SessionSelector::None),
    )
    .await;
    let other_session = connect(&daemon, &other, &other_record).await;
    let redeem = |invitation_id| kr_protocol::sharing::GrantRedeemParams { invitation_id };
    let on_the_host = || ActionTarget {
        environment_id: host.environment_id,
        session_id: Nullable::null(),
        session_epoch: Nullable::null(),
        application_instance_id: Nullable::null(),
        agent_binding_revision: Nullable::null(),
    };
    let not_theirs = other_session
        .mutate(
            Method::GrantRedeem,
            on_the_host(),
            None,
            &ParamsValue::empty(),
            &redeem(issued.preview.invitation_id),
            DurationMs::new(120_000),
        )
        .await
        .expect_err("a device the invitation does not name redeems nothing");
    let unknown = other_session
        .mutate(
            Method::GrantRedeem,
            on_the_host(),
            None,
            &ParamsValue::empty(),
            &redeem(kr_protocol::ids::InvitationId::new(kr_ipc::new_uuid())),
            DurationMs::new(120_000),
        )
        .await
        .expect_err("an invitation nobody issued is redeemed by nobody");
    assert_eq!(not_theirs.code(), ErrorCode::PermissionDenied);
    assert_eq!(not_theirs.code(), unknown.code());
    assert_eq!(not_theirs.to_string(), unknown.to_string());
    other_session.close();

    // The device the invitation names redeems it over its own connection.
    let redeemed: kr_protocol::sharing::GrantRedeemResult = session
        .mutate(
            Method::GrantRedeem,
            on_the_host(),
            None,
            &ParamsValue::empty(),
            &redeem(issued.preview.invitation_id),
            DurationMs::new(120_000),
        )
        .await
        .expect("the invitation is redeemed")
        .to_typed()
        .expect("decodes");
    assert_eq!(redeemed.grant.grant_id, issued.grant.grant_id);
    let read: kr_protocol::question::QuestionReadResult = session
        .read(Method::QuestionRead, &questions)
        .await
        .expect("the named device reads the questions");
    assert_eq!(asked_ids(&read), vec![asked.question_id]);
    session.close();

    // A device whose grant reaches back to the same moment and names nothing reads none of it.
    let unnamed = Device::create(&loopback()).await;
    let mut reaching = proposing(&[ActionRight::SessionView], only_this_session());
    reaching.history.lower_bound_ms = Nullable::some(kr_protocol::scalars::TimestampMs::new(bound));
    let unnamed_record = pair_with(&daemon, &unnamed, &owner, reaching).await;
    let unnamed_session = connect(&daemon, &unnamed, &unnamed_record).await;
    let read: kr_protocol::question::QuestionReadResult = unnamed_session
        .read(Method::QuestionRead, &questions)
        .await
        .expect("the read is answered");
    assert!(asked_ids(&read).is_empty(), "{read:?}");
    unnamed_session.close();

    // The owner answers the question; the named device no longer reads it, and the owner does.
    let _: kr_protocol::question::QuestionResolveResult = reader
        .mutate(
            Method::QuestionAnswer,
            ActionId::new(kr_ipc::new_uuid()),
            target.clone(),
            &kr_protocol::question::QuestionAnswerParams {
                session_id,
                question_id: asked.question_id,
                expected_revision: asked.revision,
                answer: kr_protocol::question::QuestionAnswer::Decision { decided: true },
            },
        )
        .await
        .expect("the call reaches the worker")
        .expect("the owner answers")
        .to_typed()
        .expect("decodes");
    let session = connect(&daemon, &named, &named_record).await;
    let read: kr_protocol::question::QuestionReadResult = session
        .read(Method::QuestionRead, &questions)
        .await
        .expect("the named device reads the questions");
    assert!(asked_ids(&read).is_empty(), "{read:?}");
    session.close();
    let owners: kr_protocol::question::QuestionReadResult = reader
        .request(Method::QuestionRead, &questions)
        .await
        .expect("the call reaches the worker")
        .expect("the owner reads the questions")
        .to_typed()
        .expect("decodes");
    assert_eq!(asked_ids(&owners), vec![asked.question_id]);

    drop(reader);
    drop(terminal);
    close_session(&mut local, &host, session_id).await;
    daemon.stop().await;
}

/// A device the owner gave the session's live screen to for `lifetime_ms`, which redeemed the
/// invitation and is attached and subscribed to the screen, and sends nothing from there on.
struct Watching {
    /// The recipient's endpoint, which the connection ends with when it is dropped.
    _device: Device,
    session: Session,
    events: tokio::sync::broadcast::Receiver<kr_protocol::envelope::Notification>,
    grant_id: kr_protocol::ids::GrantId,
}

/// Has a device hold a share of the live screen and follow it from a connection that sends nothing
/// more.
async fn watching_a_shared_screen(
    daemon: &RunningDaemon,
    host: &Host,
    owner: &DeviceKeys,
    local: &mut LocalClient,
    session_id: SessionId,
    lifetime_ms: Option<u64>,
) -> Watching {
    let redeemed = a_redeemed_share(
        daemon,
        host,
        owner,
        local,
        session_id,
        kr_protocol::sharing::SessionRole::Viewer,
        lifetime_ms,
    )
    .await;
    let watching = attach_one(
        &redeemed.session,
        host.environment_id,
        session_id,
        &[AttachmentCapability::ObserveTerminal],
    )
    .await;
    let events = redeemed.session.events();
    let mut restoration = Restoration::start(output_stream(), &redeemed.session.cursors().await);
    let params = restoration
        .subscribe_params(session_id, watching, &[EventStream::Output])
        .expect("the stream is waiting to subscribe");
    redeemed
        .session
        .subscribe_events(&params)
        .await
        .expect("the share includes the live screen, so the device subscribes");
    restoration.subscribed().expect("the order is kept");
    Watching {
        _device: redeemed._device,
        session: redeemed.session,
        events,
        grant_id: redeemed.grant_id,
    }
}

/// Waits until the session has exactly `attachments` attachments, as its owner reads them.
///
/// The worker detaches a connection's attachments when the host lets go of that connection's link,
/// so the owner's own view of the session says when a device was released, whatever the device
/// itself has been told.
///
/// The whole wait is bounded, each request included: the local client's request has no timer of
/// its own, so a daemon that stopped answering would otherwise hold it for good.
async fn waits_for_attachments(
    local: &mut LocalClient,
    session_id: SessionId,
    attachments: u64,
    why: &str,
) {
    let mut held = None;
    let waited = tokio::time::timeout(PATIENCE, async {
        loop {
            let read: SessionReadResult = local
                .request(Method::SessionRead, &SessionReadParams { session_id })
                .await
                .expect("the call reaches the daemon")
                .expect("the owner's connection is served")
                .to_typed()
                .expect("decodes");
            held = Some(read.session.attachment_count.get());
            if held == Some(attachments) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
    assert!(
        waited.is_ok(),
        "{why}: after {PATIENCE:?} the session holds {held:?} attachments, not {attachments}"
    );
}

/// Withdraws a share as the local owner.
async fn withdraw_share(local: &mut LocalClient, host: &Host, grant_id: kr_protocol::ids::GrantId) {
    local
        .mutate(
            Method::GrantRevoke,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(host.environment_id),
            &kr_protocol::sharing::GrantRevokeParams { grant_id },
        )
        .await
        .expect("the call reaches the daemon")
        .expect("the share is revoked");
}

/// KR-REQ-25.10: withdrawing a share lets go of the connection that acts under it and no other. A
/// device that types under its own pairing grant on the same session keeps both its attachments
/// and is served after the withdrawal on the connection it had, and so is the owner on the
/// connection that withdrew the share.
#[ignore = "launches a worker process; run through scripts/end-to-end.sh"]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_25_10_a_shares_withdrawal_fences_what_acted_under_it_and_nothing_else() {
    let host = Host::create();
    let owner = DeviceKeys::generate().expect("owner keys");
    let daemon = host.start(loopback(), &owner).await;
    let mut local = host.client().await;
    let created = create(&mut local, &host).await;
    let session_id = created.session.session_id;

    let typist = Device::create(&loopback()).await;
    let typist_record = pair(&daemon, &typist, &owner).await;
    let typing = connect(&daemon, &typist, &typist_record).await;
    let _attached = attach(&typing, host.environment_id, session_id).await;
    let watching =
        watching_a_shared_screen(&daemon, &host, &owner, &mut local, session_id, None).await;
    waits_for_attachments(
        &mut local,
        session_id,
        3,
        "the typist's two and the recipient's",
    )
    .await;

    withdraw_share(&mut local, &host, watching.grant_id).await;

    waits_for_attachments(
        &mut local,
        session_id,
        2,
        "the recipient's attachment is let go of, and the typist's two are not",
    )
    .await;
    let still_served: SessionReadResult = typing
        .read(Method::SessionRead, &SessionReadParams { session_id })
        .await
        .expect("the device that did not act under the share is served");
    assert_eq!(still_served.session.session_id, session_id);
    // The owner's connection is the one that withdrew the share, and it is served on the same
    // connection afterwards: the polls for the attachments above were made on it.

    typing.close();
    watching.session.close();
    close_session(&mut local, &host, session_id).await;
    daemon.stop().await;
}

/// KR-REQ-25.10: a recipient whose share is withdrawn is sent no screen output after it, though it
/// sends nothing. While the share stood it followed what a typist put on the screen; once the
/// owner's view says its attachment is gone, the typist puts another line on the screen, and the
/// recipient's connection has not been sent it.
#[ignore = "launches a worker process; run through scripts/end-to-end.sh"]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_25_10_a_recipient_whose_share_is_withdrawn_is_sent_nothing_more() {
    let host = Host::create();
    let owner = DeviceKeys::generate().expect("owner keys");
    let daemon = host.start(loopback(), &owner).await;
    let mut local = host.client().await;
    let created = create(&mut local, &host).await;
    let session_id = created.session.session_id;

    let typist = Device::create(&loopback()).await;
    let typist_record = pair(&daemon, &typist, &owner).await;
    let typing = connect(&daemon, &typist, &typist_record).await;
    let attached = attach(&typing, host.environment_id, session_id).await;
    // The typist holds the input lease before anything is shared.
    let mut input = Typing::open(&typing, host.environment_id, session_id, attached.typing)
        .await
        .expect("the input lane opens");
    let printed = type_and_observe(
        &typing,
        &mut input,
        host.environment_id,
        session_id,
        attached.typing,
        MARKER_COMMAND,
    )
    .await;
    assert!(printed.contains(MARKER));
    let mut watching =
        watching_a_shared_screen(&daemon, &host, &owner, &mut local, session_id, None).await;

    // While the share stands the recipient follows the screen.
    input
        .type_bytes(
            kr_protocol::ids::InputLeaseEpoch::new(1),
            SECOND_MARKER_COMMAND.as_bytes(),
        )
        .await
        .expect("the second command is accepted");
    let followed = observe(&watching.session, &mut watching.events, SECOND_MARKER).await;
    assert!(followed.contains(SECOND_MARKER));

    withdraw_share(&mut local, &host, watching.grant_id).await;
    waits_for_attachments(
        &mut local,
        session_id,
        2,
        "the recipient's attachment is let go of at the withdrawal",
    )
    .await;

    // The screen changes after that, and the recipient is not sent the change. The typist takes
    // the lease again, so its lane begins the new epoch.
    let printed = type_and_wait_for(
        &typing,
        &mut input,
        host.environment_id,
        session_id,
        attached.typing,
        THIRD_MARKER_COMMAND,
        THIRD_MARKER,
    )
    .await;
    assert!(printed.contains(THIRD_MARKER));
    let mut received = String::new();
    while let Ok(notification) = watching.events.try_recv() {
        if notification.event_type.as_str() == "session.output" {
            let event: OutputEvent = notification.payload.to_typed().expect("an output event");
            received.push_str(&String::from_utf8_lossy(event.bytes.as_slice()));
        }
    }
    assert!(
        !received.contains(THIRD_MARKER),
        "nothing printed after the withdrawal reached the recipient: {received:?}"
    );

    typing.close();
    watching.session.close();
    close_session(&mut local, &host, session_id).await;
    daemon.stop().await;
}

/// KR-REQ-10.45: one device changing its own grants does not take the input lease another device
/// holds. A typist holds the lease under its pairing grant. A second device, holding an owner's
/// share, delegates a viewer's share to a third, which redeems it, and then withdraws it: the
/// withdrawal advances the host's authority revision. The typist's next line, at the epoch and the
/// sequence it was on, is accepted and runs; it takes no lease again.
#[ignore = "launches a worker process; run through scripts/end-to-end.sh"]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_10_45_a_devices_own_grant_changes_leave_another_devices_input_lease() {
    use kr_protocol::sharing::{
        GrantCreateParams, GrantCreateResult, GrantRedeemParams, GrantRevokeParams, RoleSelection,
        SessionRole,
    };

    let host = Host::create();
    let owner = DeviceKeys::generate().expect("owner keys");
    let daemon = host.start(loopback(), &owner).await;
    let mut local = host.client().await;
    let created = create(&mut local, &host).await;
    let session_id = created.session.session_id;
    let environment_id = host.environment_id;

    let typist = Device::create(&loopback()).await;
    let typist_record = pair(&daemon, &typist, &owner).await;
    let typing = connect(&daemon, &typist, &typist_record).await;
    let attached = attach(&typing, environment_id, session_id).await;
    let lease = acquire(&typing, environment_id, session_id, attached.typing).await;
    let mut input = Typing::open(&typing, environment_id, session_id, attached.typing)
        .await
        .expect("the input lane opens");
    let mut events = typing.events();
    input
        .type_bytes(lease.lease.epoch, MARKER_COMMAND.as_bytes())
        .await
        .expect("the first command is accepted");
    assert!(observe(&typing, &mut events, MARKER).await.contains(MARKER));

    // The second device holds an owner's share, which it delegates a viewer's share from.
    let sharer = a_redeemed_share(
        &daemon,
        &host,
        &owner,
        &mut local,
        session_id,
        SessionRole::Owner,
        None,
    )
    .await;
    let third = Device::create(&loopback()).await;
    let third_record = pair_with(
        &daemon,
        &third,
        &owner,
        proposing(&[ActionRight::SessionView], SessionSelector::None),
    )
    .await;
    let selection = RoleSelection::plain(SessionRole::Viewer);
    let delegated: GrantCreateResult = sharer
        .session
        .mutate(
            Method::GrantCreate,
            on_session(environment_id, session_id),
            None,
            &ParamsValue::empty(),
            &GrantCreateParams {
                session_id,
                recipient_device_id: third_record.device_id,
                parent_grant_id: Nullable::some(sharer.grant_id),
                accepted_notices: kr_protocol::sharing::AuthorityNotice::for_actions(
                    &selection.actions(),
                ),
                selection,
                lifetime_ms: Nullable::some(DurationMs::new(600_000)),
                owner_confirmation: Nullable::null(),
            },
            DurationMs::new(120_000),
        )
        .await
        .expect("the device delegates from the share it holds")
        .to_typed()
        .expect("decodes");
    let redeeming = connect(&daemon, &third, &third_record).await;
    let _: kr_protocol::sharing::GrantRedeemResult = redeeming
        .mutate(
            Method::GrantRedeem,
            ActionTarget::environment(environment_id),
            None,
            &ParamsValue::empty(),
            &GrantRedeemParams {
                invitation_id: delegated.preview.invitation_id,
            },
            DurationMs::new(120_000),
        )
        .await
        .expect("the third device redeems it")
        .to_typed()
        .expect("decodes");
    let withdrawn: kr_protocol::sharing::RevocationResult = sharer
        .session
        .mutate(
            Method::GrantRevoke,
            ActionTarget::environment(environment_id),
            None,
            &ParamsValue::empty(),
            &GrantRevokeParams {
                grant_id: delegated.grant.grant_id,
            },
            DurationMs::new(120_000),
        )
        .await
        .expect("the device withdraws what it delegated")
        .to_typed()
        .expect("decodes");
    assert!(withdrawn.revoked_grants.contains(&delegated.grant.grant_id));

    // The typist writes again at the epoch and the sequence it was on.
    input
        .type_bytes(lease.lease.epoch, SECOND_MARKER_COMMAND.as_bytes())
        .await
        .expect("the typist still holds its lease");
    assert!(
        observe(&typing, &mut events, SECOND_MARKER)
            .await
            .contains(SECOND_MARKER)
    );

    typing.close();
    redeeming.close();
    sharer.session.close();
    close_session(&mut local, &host, session_id).await;
    daemon.stop().await;
}

/// KR-REQ-25.10: a recipient whose share runs out is let go of with it, though it sends nothing. The
/// share lasts twenty seconds and the device spends them listening: the owner's view of the session
/// shows its attachment until the share ends and not after.
#[ignore = "launches a worker process; run through scripts/end-to-end.sh"]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_25_10_a_recipient_whose_share_runs_out_is_let_go_of_with_it() {
    let host = Host::create();
    let owner = DeviceKeys::generate().expect("owner keys");
    let daemon = host.start(loopback(), &owner).await;
    let mut local = host.client().await;
    let created = create(&mut local, &host).await;
    let session_id = created.session.session_id;

    let watching =
        watching_a_shared_screen(&daemon, &host, &owner, &mut local, session_id, Some(20_000))
            .await;
    waits_for_attachments(&mut local, session_id, 1, "while the share lasts").await;
    waits_for_attachments(
        &mut local,
        session_id,
        0,
        "the share ran out and the recipient, which sent nothing, was let go of",
    )
    .await;

    watching.session.close();
    close_session(&mut local, &host, session_id).await;
    daemon.stop().await;
}

/// KR-REQ-19.01: a recipient holding a view-only share attaches a terminal with no input, and the
/// lease it asks for is refused; a recipient holding a controller share attaches with input and is
/// given the lease. The attachment is the intermediary: it is granted what the share carries and
/// nothing it asks for beyond that.
#[ignore = "launches a worker process; run through scripts/end-to-end.sh"]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_19_01_a_view_only_recipient_attaches_with_no_input() {
    use kr_protocol::sharing::SessionRole;

    let host = Host::create();
    let owner = DeviceKeys::generate().expect("owner keys");
    let daemon = host.start(loopback(), &owner).await;
    let mut local = host.client().await;
    let created = create(&mut local, &host).await;
    let session_id = created.session.session_id;

    let mut granted = Vec::new();
    for role in [SessionRole::Viewer, SessionRole::Controller] {
        let recipient =
            a_redeemed_share(&daemon, &host, &owner, &mut local, session_id, role, None).await;
        let attached: SessionAttachResult = recipient
            .session
            .mutate(
                Method::SessionAttach,
                on_session(host.environment_id, session_id),
                None,
                &ParamsValue::empty(),
                &SessionAttachParams {
                    session_id,
                    mode: AttachMode::Semantic,
                    claim_geometry: false,
                    dimensions: Nullable::null(),
                    terminal_profile_id: Nullable::null(),
                    requested: [
                        AttachmentCapability::ObserveTerminal,
                        AttachmentCapability::Input,
                    ]
                    .into_iter()
                    .collect(),
                },
                DurationMs::new(120_000),
            )
            .await
            .expect("the attach is settled")
            .to_typed()
            .expect("an attachment");
        let lease = recipient
            .session
            .mutate(
                Method::InputAcquire,
                on_session(host.environment_id, session_id),
                None,
                &ParamsValue::empty(),
                &InputAcquireParams {
                    session_id,
                    attachment_id: attached.attachment.attachment_id,
                    expected_epoch: Nullable::null(),
                },
                DurationMs::new(120_000),
            )
            .await;
        granted.push((attached.attachment.granted, lease.is_ok()));
        recipient.session.close();
    }
    let (viewer_granted, viewer_leased) = &granted[0];
    assert!(viewer_granted.contains(&AttachmentCapability::ObserveTerminal));
    assert!(!viewer_granted.contains(&AttachmentCapability::Input));
    assert!(!viewer_leased, "a viewer is given no input lease");
    let (controller_granted, controller_leased) = &granted[1];
    assert!(controller_granted.contains(&AttachmentCapability::Input));
    assert!(controller_leased, "a controller is");

    close_session(&mut local, &host, session_id).await;
    daemon.stop().await;
}

/// A device paired under a grant that reaches no session, shared the live screen of `session_id`
/// by the local owner as `role` for `lifetime_ms`, which redeemed the invitation.
struct Redeemed {
    session: Session,
    grant_id: kr_protocol::ids::GrantId,
    /// The screen its issuer was shown before the share existed.
    shown: kr_protocol::sharing::LiveScreenPreview,
    _device: Device,
}

async fn a_redeemed_share(
    daemon: &RunningDaemon,
    host: &Host,
    owner: &DeviceKeys,
    local: &mut LocalClient,
    session_id: SessionId,
    role: kr_protocol::sharing::SessionRole,
    lifetime_ms: Option<u64>,
) -> Redeemed {
    let viewer = Device::create(&loopback()).await;
    let viewer_record = pair_with(
        daemon,
        &viewer,
        owner,
        proposing(&[ActionRight::SessionView], SessionSelector::None),
    )
    .await;
    let selection = kr_protocol::sharing::RoleSelection {
        include_live_screen: true,
        ..kr_protocol::sharing::RoleSelection::plain(role)
    };
    let issued: kr_protocol::sharing::GrantCreateResult = local
        .mutate(
            Method::GrantCreate,
            ActionId::new(kr_ipc::new_uuid()),
            on_session(host.environment_id, session_id),
            &kr_protocol::sharing::GrantCreateParams {
                session_id,
                recipient_device_id: viewer_record.device_id,
                parent_grant_id: Nullable::null(),
                accepted_notices: kr_protocol::sharing::AuthorityNotice::for_actions(
                    &selection.actions(),
                ),
                selection,
                lifetime_ms: Nullable(lifetime_ms.map(DurationMs::new)),
                owner_confirmation: Nullable::null(),
            },
        )
        .await
        .expect("the call reaches the daemon")
        .expect("the share is written")
        .to_typed()
        .expect("decodes");
    let session = connect(daemon, &viewer, &viewer_record).await;
    let _: kr_protocol::sharing::GrantRedeemResult = session
        .mutate(
            Method::GrantRedeem,
            ActionTarget::environment(host.environment_id),
            None,
            &ParamsValue::empty(),
            &kr_protocol::sharing::GrantRedeemParams {
                invitation_id: issued.preview.invitation_id,
            },
            DurationMs::new(120_000),
        )
        .await
        .expect("the invitation is redeemed")
        .to_typed()
        .expect("decodes");
    Redeemed {
        session,
        grant_id: issued.grant.grant_id,
        shown: issued
            .preview
            .live_screen
            .0
            .expect("the owner is shown the screen being shared"),
        _device: viewer,
    }
}

/// The owner's own terminal on the worker's endpoint: drawn the whole screen, holding the input
/// lease, and reading every byte the session's output carries.
struct OwnerTerminal {
    client: LocalClient,
    session_id: SessionId,
    attachment_id: AttachmentId,
    epoch: kr_protocol::ids::InputLeaseEpoch,
    next_sequence: u64,
    seen: String,
}

impl OwnerTerminal {
    async fn start(created: &SessionCreateResult, host: &Host) -> Self {
        let session_id = created.session.session_id;
        let mut client = LocalClient::connect(
            &kr_ipc::paths::Endpoint::from_path(
                created
                    .endpoint
                    .as_ref()
                    .cloned()
                    .expect("a live session names its worker"),
            )
            .expect("a worker endpoint"),
            LocalClientKind::Cli,
            build(),
        )
        .await
        .expect("the local terminal reaches the worker");
        let target = on_session(host.environment_id, session_id);
        let attached: SessionAttachResult = client
            .mutate(
                Method::SessionAttach,
                ActionId::new(kr_ipc::new_uuid()),
                target.clone(),
                &SessionAttachParams {
                    session_id,
                    mode: AttachMode::Terminal,
                    claim_geometry: false,
                    dimensions: Nullable::some(created.session.dimensions),
                    terminal_profile_id: Nullable::some("xterm-256color".to_owned()),
                    requested: [
                        AttachmentCapability::ObserveTerminal,
                        AttachmentCapability::Input,
                    ]
                    .into_iter()
                    .collect(),
                },
            )
            .await
            .expect("the call reaches the worker")
            .expect("the local terminal attaches")
            .to_typed()
            .expect("decodes");
        let attachment_id = attached.attachment.attachment_id;
        let lease: InputAcquireResult = client
            .mutate(
                Method::InputAcquire,
                ActionId::new(kr_ipc::new_uuid()),
                target,
                &InputAcquireParams {
                    session_id,
                    attachment_id,
                    expected_epoch: Nullable::null(),
                },
            )
            .await
            .expect("the call reaches the worker")
            .expect("the local terminal takes the keys")
            .to_typed()
            .expect("decodes");
        let _: EventsSubscribeResult = client
            .request(
                Method::EventsSubscribe,
                &kr_protocol::recovery::EventsSubscribeParams {
                    session_id,
                    attachment_id,
                    streams: [EventStream::Output].into_iter().collect(),
                    from_cursor: Nullable::null(),
                },
            )
            .await
            .expect("the call reaches the worker")
            .expect("the local terminal subscribes")
            .to_typed()
            .expect("decodes");
        Self {
            client,
            session_id,
            attachment_id,
            epoch: lease.lease.epoch,
            next_sequence: 0,
            seen: String::new(),
        }
    }

    /// Types `text` and reads the output until `wanted` has come back.
    async fn type_and_read(&mut self, text: &str, wanted: &str) {
        let _: InputWriteResult = self
            .client
            .request(
                Method::InputWrite,
                &InputWriteParams {
                    session_id: self.session_id,
                    attachment_id: self.attachment_id,
                    epoch: self.epoch,
                    sequence: kr_protocol::ids::InputSequence::new(self.next_sequence),
                    input: InputContent::Bytes {
                        bytes: kr_protocol::scalars::Bytes::new(text.as_bytes().to_vec()),
                    },
                },
            )
            .await
            .expect("the call reaches the worker")
            .expect("the worker takes the line")
            .to_typed()
            .expect("decodes");
        self.next_sequence += 1;
        let deadline = tokio::time::Instant::now() + PATIENCE;
        while !self.seen.contains(wanted) {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            match tokio::time::timeout(remaining, self.client.recv()).await {
                Ok(Ok(kr_protocol::envelope::ControlFrame::Notification(notification)))
                    if notification.event_type.as_str() == "session.output" =>
                {
                    if let Ok(event) = notification.payload.to_typed::<OutputEvent>() {
                        self.seen
                            .push_str(&String::from_utf8_lossy(event.bytes.as_slice()));
                    }
                }
                Ok(Ok(_)) => {}
                Ok(Err(error)) => {
                    panic!("the terminal's connection ended ({error}): {:?}", self.seen)
                }
                Err(_) => panic!("the terminal never read {wanted:?}: {:?}", self.seen),
            }
        }
    }
}

/// What a share's recipient was sent until `wanted` arrived: the bytes of the session's output and
/// every other event's fields as one text, and the kinds of event it was sent.
async fn received_until(
    events: &mut tokio::sync::broadcast::Receiver<kr_protocol::envelope::Notification>,
    wanted: &str,
) -> (String, std::collections::BTreeSet<String>) {
    let deadline = tokio::time::Instant::now() + PATIENCE;
    let mut seen = String::new();
    let mut kinds = std::collections::BTreeSet::new();
    while tokio::time::Instant::now() < deadline && !seen.contains(wanted) {
        let Ok(Ok(notification)) =
            tokio::time::timeout(Duration::from_secs(5), events.recv()).await
        else {
            continue;
        };
        kinds.insert(notification.event_type.as_str().to_owned());
        if notification.event_type.as_str() == "session.output" {
            let event: OutputEvent = notification.payload.to_typed().expect("an output event");
            seen.push_str(&String::from_utf8_lossy(event.bytes.as_slice()));
        } else {
            // The payload's own fields: a parameters value prints its size and a digest, not what it
            // holds, and this reads what the recipient was sent.
            seen.push_str(&format!("{:?}", notification.payload.as_value()));
        }
    }
    assert!(
        seen.contains(wanted),
        "the recipient never received {wanted:?}: {seen:?}"
    );
    (seen, kinds)
}

/// The title and the link target a screen's text does not show.
const HIDDEN_TITLE: &str = "title-hidden-5e2";
const HIDDEN_LINK: &str = "https://example.invalid/link-hidden-5e2";
const LATER_TITLE: &str = "title-later-8b4";
const LATER_LINK: &str = "https://example.invalid/link-later-8b4";

/// A command that sets the window title, prints a linked word and then `word`.
///
/// The title, the target and the word are cut across the command's own text, so the line the
/// terminal echoes holds none of them whole: they are in the output only as what the command
/// writes, and a wait for the word is a wait for the command to have run.
fn sets_a_title_and_a_link(title: &str, link: &str, word: &str) -> String {
    let (title_head, title_tail) = title.split_at(2);
    let (link_head, link_tail) = link.split_at(10);
    let (word_head, word_tail) = word.split_at(6);
    format!(
        "printf '\\033]2;{title_head}%s\\033\\\\\\033]8;;{link_head}%s\\033\\\\a link\\033]8;;\\033\\\\ {word_head}%s\\n' {title_tail} {link_tail} {word_tail}\n"
    )
}

/// KR-REQ-25.10 and KR-REQ-10.50: what a recipient is sent of the live screen is what its issuer was
/// shown. The issuer's preview is the screen's text; a window title and the target of a link are
/// behind that text, so a recipient is sent neither, in the screen it joins, in the updates that
/// follow, or in the bytes that follow, whichever way it is served. The owner's own terminal and a
/// device that acts under its pairing grant, whose pairing no preview described, are sent both.
#[ignore = "launches a worker process; run through scripts/end-to-end.sh"]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_25_10_a_recipient_is_sent_no_title_and_no_link_target_its_issuer_was_not_shown() {
    use kr_protocol::sharing::SessionRole;

    let host = Host::create();
    let owner = DeviceKeys::generate().expect("owner keys");
    let daemon = host.start(loopback(), &owner).await;
    let mut local = host.client().await;
    let created = create(&mut local, &host).await;
    let session_id = created.session.session_id;

    // Before anything is shared the screen has a title and a link on it.
    let mut terminal = OwnerTerminal::start(&created, &host).await;
    terminal
        .type_and_read(
            &sets_a_title_and_a_link(HIDDEN_TITLE, HIDDEN_LINK, "shown-before"),
            "shown-before",
        )
        .await;
    for told in [HIDDEN_TITLE, HIDDEN_LINK] {
        assert!(
            terminal.seen.contains(told),
            "the owner's terminal is sent {told}: {:?}",
            terminal.seen
        );
    }

    // Two recipients of the one screen, served in the two forms a recipient can be: the session's
    // bytes, and a rendering of its grid.
    let raw = a_redeemed_share(
        &daemon,
        &host,
        &owner,
        &mut local,
        session_id,
        SessionRole::Viewer,
        None,
    )
    .await;
    let drawn = a_redeemed_share(
        &daemon,
        &host,
        &owner,
        &mut local,
        session_id,
        SessionRole::Viewer,
        None,
    )
    .await;
    for recipient in [&raw, &drawn] {
        let previewed = recipient.shown.lines.join("\n");
        assert!(previewed.contains("a link shown-before"), "{previewed:?}");
        for hidden in [HIDDEN_TITLE, HIDDEN_LINK] {
            assert!(
                !previewed.contains(hidden),
                "the preview shows {hidden}: {previewed:?}"
            );
        }
    }
    let mut raw_events = raw.session.events();
    let watching = attach_one(
        &raw.session,
        host.environment_id,
        session_id,
        &[AttachmentCapability::ObserveTerminal],
    )
    .await;
    let mut restoration = Restoration::start(output_stream(), &raw.session.cursors().await);
    let params = restoration
        .subscribe_params(session_id, watching, &[EventStream::Output])
        .expect("the stream is waiting to subscribe");
    raw.session
        .subscribe_events(&params)
        .await
        .expect("the share includes the live screen");
    restoration.subscribed().expect("the order is kept");

    let mut drawn_events = drawn.session.events();
    let attached: SessionAttachResult = drawn
        .session
        .mutate(
            Method::SessionAttach,
            on_session(host.environment_id, session_id),
            None,
            &ParamsValue::empty(),
            &SessionAttachParams {
                session_id,
                mode: AttachMode::Terminal,
                claim_geometry: false,
                dimensions: Nullable::some(created.session.dimensions),
                terminal_profile_id: Nullable::null(),
                requested: [AttachmentCapability::ObserveTerminal]
                    .into_iter()
                    .collect(),
            },
            DurationMs::new(120_000),
        )
        .await
        .expect("the attach is settled")
        .to_typed()
        .expect("an attachment");
    let mut restoration = Restoration::start(output_stream(), &drawn.session.cursors().await);
    let params = restoration
        .subscribe_params(
            session_id,
            attached.attachment.attachment_id,
            &[EventStream::Output],
        )
        .expect("the stream is waiting to subscribe");
    drawn
        .session
        .subscribe_events(&params)
        .await
        .expect("the share includes the live screen");
    restoration.subscribed().expect("the order is kept");

    // And a device that acts under its pairing grant, which reaches the session and its live
    // screen. No issuer was shown a preview of what it is sent, so it is sent the screen as the
    // application wrote it.
    let own_device = Device::create(&loopback()).await;
    let mut own_grant = proposing(&[ActionRight::SessionView], SessionSelector::Any);
    own_grant.history.include_live_screen = true;
    let own_record = pair_with(&daemon, &own_device, &owner, own_grant).await;
    let own = connect(&daemon, &own_device, &own_record).await;
    let mut own_events = own.events();
    let own_watching = attach_one(
        &own,
        host.environment_id,
        session_id,
        &[AttachmentCapability::ObserveTerminal],
    )
    .await;
    let mut restoration = Restoration::start(output_stream(), &own.cursors().await);
    let params = restoration
        .subscribe_params(session_id, own_watching, &[EventStream::Output])
        .expect("the stream is waiting to subscribe");
    own.subscribe_events(&params)
        .await
        .expect("the pairing grant includes the live screen");
    restoration.subscribed().expect("the order is kept");

    // The screen each was joined on, and then what the application sets next.
    terminal
        .type_and_read(
            &sets_a_title_and_a_link(LATER_TITLE, LATER_LINK, "shown-after"),
            "shown-after",
        )
        .await;
    for told in [LATER_TITLE, LATER_LINK] {
        assert!(
            terminal.seen.contains(told),
            "the owner's terminal is sent {told}"
        );
    }
    let (by_bytes, byte_kinds) = received_until(&mut raw_events, "shown-after").await;
    let (by_rendering, rendering_kinds) = received_until(&mut drawn_events, "shown-after").await;
    let (by_pairing_grant, _) = received_until(&mut own_events, "shown-after").await;
    assert!(
        byte_kinds.contains("session.output"),
        "one recipient is served the session's bytes: {byte_kinds:?}"
    );
    assert!(
        rendering_kinds.contains("session.projection.snapshot")
            && rendering_kinds.contains("session.projection.delta"),
        "the other is served a rendering of its grid, installed and then updated: {rendering_kinds:?}"
    );
    for (how, received) in [("bytes", &by_bytes), ("a rendering", &by_rendering)] {
        for hidden in [HIDDEN_TITLE, HIDDEN_LINK, LATER_TITLE, LATER_LINK] {
            assert!(
                !received.contains(hidden),
                "a recipient served {how} is sent {hidden}: {received:?}"
            );
        }
        assert!(
            received.contains("a link"),
            "and is sent the text: {received:?}"
        );
    }
    // The control: nothing was previewed to a device under its pairing grant, and it is sent the
    // titles and the targets as the application wrote them.
    for told in [HIDDEN_TITLE, HIDDEN_LINK, LATER_TITLE, LATER_LINK] {
        assert!(
            by_pairing_grant.contains(told),
            "a device under its pairing grant is sent {told}: {by_pairing_grant:?}"
        );
    }

    raw.session.close();
    drawn.session.close();
    own.close();
    drop(terminal);
    close_session(&mut local, &host, session_id).await;
    daemon.stop().await;
}

/// A console-shaped program: it announces itself, reads a line, prints a result and loops until
/// its input ends, which is the shape of a REPL or a database console. Each result is followed by
/// a line shaped like `ps` output, naming a process that does not exist, so a view that read terminal
/// text would list it. On Linux it also starts a process in a session of its own, which the worker
/// can see only while this program, that process's parent, is alive.
#[cfg(unix)]
const CONSOLE: &str = "#!/bin/sh\n\
    case \"$(uname -s)\" in Linux) setsid sleep 90 & ;; esac\n\
    printf 'console-%s\\n' ready\n\
    while IFS= read -r line; do\n\
      printf 'result:%s\\n' \"$line\"\n\
      printf '%10s ? S 0:00 fakeproc\\n' 999999999\n\
      printf '%10s ? S 0:00 liar\\n' \"$$\"\n\
    done\n\
    printf 'console-%s\\n' gone\n";

/// Reads `session.processes` as the owner at this machine does.
#[cfg(unix)]
async fn processes_of(
    client: &mut LocalClient,
    session_id: SessionId,
) -> Result<kr_protocol::session_processes::SessionProcessesResult, kr_protocol::error::ProtocolError>
{
    client
        .request(
            Method::SessionProcesses,
            &kr_protocol::session_processes::SessionProcessesParams { session_id },
        )
        .await
        .expect("the call reaches the daemon")
        .map(|answer| answer.to_typed().expect("decodes"))
}

/// KR-REQ-25.06: the process view of a real session, and the third clause with it. A console-shaped
/// program started in the session's shell uses the terminal like any program: what is typed reaches
/// it and its result is in the session's retained output, and nothing structured is involved. The
/// view lists the shell as the root and the console as a running process whose parent is that root,
/// each read from the operating system with the start the kernel recorded. The fake `ps` lines the
/// console prints are never listed. When the console ends its row is not running. The method
/// refuses a session that has closed and one that was never there.
///
/// The worker records what it has seen at its next observation, which is about a second after
/// traffic and about thirty seconds when the session is idle, so every wait is for the expected
/// rows themselves, with a deadline above that.
#[cfg(unix)]
#[ignore = "launches a worker process; run through scripts/end-to-end.sh"]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sessions_processes_are_read_from_the_system_and_a_console_uses_the_terminal() {
    use kr_protocol::session_processes::{
        ProcessBoot, ProcessListing, ProcessRole, ProcessStanding, SessionProcessesResult,
    };

    const WAIT: Duration = Duration::from_secs(90);

    async fn until_listed(
        client: &mut LocalClient,
        session_id: SessionId,
        wanted: impl Fn(&SessionProcessesResult) -> bool,
    ) -> SessionProcessesResult {
        let deadline = tokio::time::Instant::now() + WAIT;
        loop {
            let view = processes_of(client, session_id)
                .await
                .expect("the owner reads the view");
            if wanted(&view) {
                return view;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "the view never listed what was expected: {view:?}"
            );
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    let host = Host::create();
    let owner = DeviceKeys::generate().expect("owner keys");
    let daemon = host.start(loopback(), &owner).await;
    let mut local = host.client().await;
    let created = create(&mut local, &host).await;
    let session_id = created.session.session_id;
    let worker_endpoint = kr_ipc::paths::Endpoint::from_path(
        created
            .endpoint
            .as_ref()
            .cloned()
            .expect("a live session names its worker"),
    )
    .expect("a worker endpoint");

    // The console runs in the session's shell, and what is typed at it is printed by it.
    let console = host.tree().root().join("console.sh");
    kr_ipc::testing::place_script(&console, CONSOLE);
    the_owner_types_until(
        &worker_endpoint,
        host.environment_id,
        session_id,
        &format!("{}\n", kr_worker::testing::shell_quoted(&console)),
        "console-ready",
    )
    .await;
    the_owner_types_until(
        &worker_endpoint,
        host.environment_id,
        session_id,
        "select 1\n",
        "result:select 1",
    )
    .await;

    // The view lists the shell and, below it, the console, each as the system reads it.
    let view = until_listed(&mut local, session_id, |view| {
        let root = view
            .processes
            .iter()
            .find(|row| row.role == ProcessRole::Root);
        root.is_some_and(|root| {
            view.processes.iter().any(|row| {
                row.role == ProcessRole::Descendant
                    && row.state == ProcessStanding::Running
                    && row.parent.0.as_ref() == Some(&root.process)
            })
        })
    })
    .await;
    assert_eq!(view.listing, ProcessListing::Recorded);
    assert_eq!(view.boot, ProcessBoot::Same);
    let root = view
        .processes
        .iter()
        .find(|row| row.role == ProcessRole::Root)
        .expect("a root");
    assert_eq!(root.state, ProcessStanding::Running, "the shell runs");
    let console_row = view
        .processes
        .iter()
        .find(|row| {
            row.role == ProcessRole::Descendant && row.parent.0.as_ref() == Some(&root.process)
        })
        .expect("the console");
    assert_eq!(console_row.state, ProcessStanding::Running);
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    assert!(
        console_row
            .name
            .0
            .as_deref()
            .is_some_and(|name| !name.contains('/')),
        "the system gives the executable's base name: {console_row:?}"
    );
    // Nothing the console printed is a process of the view: not the number it printed, which is
    // above any process identifier a system hands out (Linux's limit is 2^22, macOS's 99,999), and
    // not the names it printed beside that number and beside its own.
    assert!(
        view.processes
            .iter()
            .all(|row| row.process.pid.get() != 999_999_999
                && !matches!(row.name.0.as_deref(), Some("fakeproc" | "liar"))),
        "text on the terminal is not a process: {view:?}"
    );

    // On Linux the console's own child in a session of its own is recorded while the console, its
    // parent, is alive.
    #[cfg(target_os = "linux")]
    {
        let console_identity = console_row.process.clone();
        until_listed(&mut local, session_id, |view| {
            view.processes.iter().any(|row| {
                row.state == ProcessStanding::Running
                    && row.parent.0.as_ref() == Some(&console_identity)
            })
        })
        .await;
    }

    // When the console's input ends it ends, and its row is no longer running.
    let console_identity = console_row.process.clone();
    the_owner_types_until(
        &worker_endpoint,
        host.environment_id,
        session_id,
        "\u{4}",
        "console-gone",
    )
    .await;
    until_listed(&mut local, session_id, |view| {
        view.processes
            .iter()
            .find(|row| row.process == console_identity)
            .is_none_or(|row| row.state != ProcessStanding::Running)
    })
    .await;

    // A session that was never there, and one that has closed.
    let unknown = processes_of(
        &mut local,
        SessionId::new(kr_protocol::scalars::Uuid::from_bytes([7; 16])),
    )
    .await
    .expect_err("no such session");
    assert_eq!(unknown.code, ErrorCode::UnknownSession, "{unknown:?}");
    close_session(&mut local, &host, session_id).await;
    let closed = processes_of(&mut local, session_id)
        .await
        .expect_err("the session has closed");
    assert_eq!(closed.code, ErrorCode::SessionClosed, "{closed:?}");
    daemon.stop().await;
}
