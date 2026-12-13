//! The root editor's fence and detach machine, driven end to end.
//!
//! Every test here runs a real session with a real pseudo-terminal, a real owner-only endpoint and
//! a real handshake. The reader on the other end is the contract's reference bridge rather than a
//! patched shell, which is the point: what these tests exercise is the *host* half, and it has to
//! behave the same whichever qualified package is speaking to it. The package half is qualified
//! against the same corpus by its own tests.
//!
//! Every path is on the internal disk. The session's runtime directory, its journal, its spool and
//! its bridge socket all live under a temporary host tree, and nothing a launched process opens is
//! in the workspace.

use std::sync::Arc;
use std::time::Duration;

use kr_ipc::client::LocalClient;
use kr_ipc::endpoint::Listener;
use kr_ipc::verify::WorkerIdentity;
use kr_protocol::attachment::{AttachMode, AttachmentCapability, SessionAttachParams};
use kr_protocol::envelope::{ActionTarget, ControlFrame};
use kr_protocol::error::ErrorCode;
use kr_protocol::hello::PROTOCOL_VERSION;
use kr_protocol::identity::{DesktopBinding, WorkerProfile};
use kr_protocol::ids::{
    ActionId, AttachmentId, BuildId, ConnectionId, ControllerGeneration, InputLeaseEpoch,
    SessionEpoch, SessionId,
};
use kr_protocol::local::LocalClientKind;
use kr_protocol::method::Method;
use kr_protocol::recovery::{EventStream, EventsSubscribeParams};
use kr_protocol::root::{
    AcceptedOrigin, CwdRevision, EditorBufferRevision, EditorBusyReason, EditorKeymap, EditorState,
    FenceAcknowledgement, FenceState, KeyQueueSnapshot, LAUNCH_SURFACE_CHANGED_EVENT,
    LaunchCommand, LaunchEditor, LaunchInput, LaunchSurfaceChanged, LaunchUnverified,
    PendingReaderInput, PromptGeneration, QueueDrainReport, ReaderContext, ReaderRevision,
    RootCommandAcceptedParams, RootEditorEnterParams, RootEditorFenceResult, RootEditorLeaveParams,
    RootEofDetachParams, ShellLaunchParams, ShellLaunchResult,
};
use kr_protocol::scalars::{CanonicalSet, Nullable, U64};
use kr_protocol::session::{ClosureReason, Dimensions, DisplayNumber, SessionState, ShellMode};
use kr_shell_integration::contract::events::{
    BridgeEvent, EofGesture, HooksActivated, LoadedModule, ModuleImports, ReaderIdle,
};
use kr_shell_integration::contract::fence::{AmbiguityReason, DetachTarget, InputRef, LeaseView};
use kr_shell_integration::contract::qualification::{IntegrationLoss, ShellKind};
use kr_shell_integration::contract::requests::{
    BridgeAnswer, LaunchAccepted, LaunchDecision, LaunchRejection, LaunchRejectionReason,
    WorkerRequest,
};
use kr_shell_integration::contract::transport::{HandshakeOutcome, WorkerExpectation};
use kr_shell_integration::host::endpoint::HostEndpoint;
use kr_shell_integration::host::package::PACKAGE_ROOT_VARIABLE;
use kr_shell_integration::host::scripted::{
    ReferenceShell, ScriptedBridge, ToBridge, qualified_hello,
};
use kr_transport::clock::SystemContinuousClock;
use kr_worker::fence::bridge::{FenceGate, FenceHold};
use kr_worker::fence::{FenceDriver, ReaderDiscards};
use kr_worker::runtime::SessionRuntime;
use kr_worker::service::{ServiceBinding, WorkerService};
use kr_worker::session::{Session, SessionConfig};

/// How long a case that runs a real shell package waits for a condition before it takes the wait
/// for lost. It is a liveness bound and decides nothing: two minutes is outside the range a loaded
/// host reaches when the real-package cases run beside the rest of the suite, which the thirty and
/// sixty seconds these waits had were not.
const REAL_SHELL_LIVENESS: Duration = Duration::from_secs(120);

/// How long a case waits for the worker to answer what the case itself set going: the next frame it
/// sends the bridge, the publication of a fence the reader proved, the reply to a launch the reader
/// accepted, or one ask of a read of a receipt. It is a liveness bound and decides nothing: the
/// machine in these cases reads a clock that only the case moves, so its exchange, launch and write
/// deadlines pass only when the case moves it, and no deadline of the host decides which answer
/// comes. The wait only tells an answer that was lost from one that is late. `SOON` is too short
/// for that on a loaded host, where the threads of the cases that run at once can go unscheduled
/// for longer than it while the worker is right.
const WORKER_ANSWER_LIVENESS: Duration = Duration::from_secs(60);

/// How long a test waits for something that should already have happened.
const SOON: Duration = Duration::from_secs(5);

/// How long a case waits for a fixture to let go of its files or its runtime before it takes the
/// fixture for one that keeps them. It is a liveness bound and decides nothing: the cases that use
/// it hold that the fixture does let go, and each of them ends as soon as it has. It is not
/// `kr_ipc::testing::REMOVAL_PATIENCE`, which is how long the drop of a fixture's directory tries
/// its removal again before it says so and leaves the directory to the cleanup of the temporary
/// folder. A journal can stay open for longer than that in a blocking thread or in a shell's
/// teardown on a loaded hosted runner, and that is no fault of the fixture.
const FIXTURE_LET_GO_LIVENESS: Duration = Duration::from_secs(60);

/// How long a case waits for a real package to register and qualify, or for the worker to close the
/// session it lost, before it takes the package for hung. Nothing is decided by it: a package that
/// is slow because the machine is busy is waited for, and the case ends on what the worker reports.
const PACKAGE_HANG_GUARD: Duration = Duration::from_secs(600);

/// How long the machine holds input for a reader's exchange, which is the 250 ms rule: a case that
/// is about that deadline passing moves its session's clock this far.
const THE_HOLD: Duration = Duration::from_millis(kr_protocol::root::FENCE_EXCHANGE_TIMEOUT.get());

fn build() -> BuildId {
    BuildId::new("kr-test/0").expect("a build identifier")
}

fn configuration(host: &kr_ipc::testing::TempHost, mode: ShellMode) -> SessionConfig {
    let session_id = SessionId::new(kr_ipc::new_uuid());
    SessionConfig {
        session_id,
        session_epoch: SessionEpoch::V1,
        environment_id: host.environment_id(),
        display_number: DisplayNumber::new(1),
        // A program that reads its input and says nothing, so what the session retains is what
        // the host wrote rather than what a prompt drew.
        shell: kr_worker::testing::posix_script("exec cat"),
        shell_mode: mode,
        worker_profile: WorkerProfile::HeadlessUser,
        desktop: DesktopBinding::none(),
        dimensions: Dimensions::new(80, 24),
        journal_path: Some(host.environment().journal_database(session_id)),
        spool_directory: Some(host.environment().session_spool(session_id)),
        worker_endpoint: None,
        send_queue_bytes: 8 * 1024 * 1024,
        resident_bytes: 1024 * 1024,
        time: kr_worker::action::time::TimeSources::system(),
        launch_profile: kr_protocol::session::LaunchProfile::default(),
    }
}

fn terminal(session_id: SessionId) -> SessionAttachParams {
    let mut requested = CanonicalSet::new();
    requested.insert(AttachmentCapability::ObserveTerminal);
    requested.insert(AttachmentCapability::Input);
    SessionAttachParams {
        session_id,
        mode: AttachMode::Terminal,
        claim_geometry: false,
        dimensions: Nullable::some(Dimensions::new(80, 24)),
        terminal_profile_id: Nullable::some("xterm-256color".to_owned()),
        requested,
    }
}

/// One session, its endpoint, its bridge and the client that talks to it.
///
/// The session's fence machine reads a clock that only the case moves. Its exchange, launch and
/// write deadlines therefore never pass because the case was slow to answer on a loaded machine,
/// and a case that is about a deadline passing says so with [`Wired::pass`].
struct Wired {
    _service: Arc<WorkerService>,
    _serving: tokio::task::JoinHandle<kr_worker::Result<()>>,
    _bridge_task: tokio::task::JoinHandle<()>,
    // These end the two tasks above when the fixture is dropped, whether or not a case closed it.
    _serving_ends: kr_ipc::testing::Serving,
    _bridge_ends: kr_ipc::testing::Serving,
    runtime: Arc<SessionRuntime>,
    session_id: SessionId,
    environment_id: kr_protocol::ids::EnvironmentId,
    endpoint: kr_ipc::paths::Endpoint,
    bridge: ScriptedBridge,
    clock: Arc<kr_transport::clock::ManualClock>,
    // Declared last: the directory is removed after every field above has let go of its files.
    _temp: kr_ipc::testing::TempHost,
}

impl Wired {
    /// Lets `by` pass on the machine's own clock, and has the connection's timer look at it.
    ///
    /// A deadline the machine set earlier is reached once the clock has moved past it. Call this
    /// after the stimulus that started the deadline has been seen on the bridge: a deadline is
    /// counted from the reading the machine took when it was set.
    fn pass(&self, by: Duration) {
        self.clock.advance(by);
        self.runtime
            .session()
            .fence()
            .expect("a driver")
            .waker()
            .notify_one();
    }

    fn target(&self) -> ActionTarget {
        ActionTarget {
            environment_id: self.environment_id,
            session_id: Nullable::some(self.session_id),
            session_epoch: Nullable::some(SessionEpoch::V1),
            application_instance_id: Nullable::null(),
            agent_binding_revision: Nullable::null(),
        }
    }

    /// Attaches a terminal and gives it the keys.
    fn holder(&self) -> AttachmentId {
        let attachment_id = AttachmentId::new(kr_ipc::new_uuid());
        let params = terminal(self.session_id);
        let mut session = self.runtime.session();
        session
            .attach(&params, params.requested.clone(), attachment_id)
            .expect("attaches");
        session
            .acquire_input(attachment_id, ConnectionId::new(kr_ipc::new_uuid()), None)
            .expect("takes the keys");
        attachment_id
    }

    /// Reads the next frame the worker sends the bridge, or fails.
    async fn next(&mut self) -> ToBridge {
        tokio::time::timeout(WORKER_ANSWER_LIVENESS, self.bridge.recv())
            .await
            .expect("the worker answered")
            .expect("a frame")
    }

    /// Closes the session and waits for it, so the reader on the terminal ends with it.
    async fn close(self) {
        drop(self.end().await);
    }

    /// Closes the session, ends the tasks the fixture started and lets go of every handle it
    /// holds, and returns the directory the session lived in, which is removed when that is
    /// dropped.
    async fn end(self) -> kr_ipc::testing::TempHost {
        self.runtime
            .close(ClosureReason::CloseRequested)
            .1
            .release();
        let _ = tokio::time::timeout(Duration::from_secs(30), self.runtime.wait_closed()).await;
        self._bridge_task.abort();
        self._serving.abort();
        let Wired { _temp, .. } = self;
        _temp
    }
}

/// A session with a fence on a clock this test moves, and no bridge reading it.
///
/// Nothing sweeps the machine's deadlines here except the stimuli this test sends, which is the
/// point: what a client's own request releases has to reach the terminal on that request's own
/// boundary, and a bridge timer running beside it would hide whether it did.
struct Unpumped {
    _service: Arc<WorkerService>,
    _serving: tokio::task::JoinHandle<kr_worker::Result<()>>,
    runtime: Arc<SessionRuntime>,
    session_id: SessionId,
    environment_id: kr_protocol::ids::EnvironmentId,
    endpoint: kr_ipc::paths::Endpoint,
    clock: Arc<kr_transport::clock::ManualClock>,
    // Declared last: the directory is removed after every field above has let go of its files.
    _temp: kr_ipc::testing::TempHost,
}

impl Unpumped {
    fn target(&self) -> ActionTarget {
        ActionTarget {
            environment_id: self.environment_id,
            session_id: Nullable::some(self.session_id),
            session_epoch: Nullable::some(SessionEpoch::V1),
            application_instance_id: Nullable::null(),
            agent_binding_revision: Nullable::null(),
        }
    }

    async fn close(self) {
        self.runtime
            .close(ClosureReason::CloseRequested)
            .1
            .release();
        let _ = tokio::time::timeout(Duration::from_secs(30), self.runtime.wait_closed()).await;
        self._serving.abort();
    }
}

async fn unpumped() -> Unpumped {
    // A shell that echoes what it is sent and ignores an interrupt, because one of these tests
    // sends the configured native interrupt and still expects the application to be there to
    // receive what the machine released on the same boundary.
    unpumped_running("trap '' INT; while IFS= read -r line; do printf '%s\\n' \"$line\"; done")
        .await
}

/// The same, with the shell the script names.
async fn unpumped_running(script: &str) -> Unpumped {
    unpumped_under(script, kr_worker::session::StartTerms::default()).await
}

/// The same, started under `terms`.
async fn unpumped_under(script: &str, terms: kr_worker::session::StartTerms) -> Unpumped {
    let temp = kr_ipc::testing::TempHost::create();
    let environment = temp.environment();
    let environment_id = temp.environment_id();
    let mut config = configuration(&temp, ShellMode::Managed);
    config.shell = kr_worker::testing::posix_script(script);
    let session_id = config.session_id;
    let boot = kr_ipc::identity::boot_identity().expect("a boot identity");
    let process = kr_ipc::identity::current_process_start_identity().expect("a process identity");
    let identity = Arc::new(
        WorkerIdentity::generate(
            session_id,
            SessionEpoch::V1,
            boot.clone(),
            process,
            PROTOCOL_VERSION,
        )
        .expect("a session key"),
    );
    let controller_public_key = *kr_crypto::keys::AuthorisationKeyPair::generate()
        .expect("an authorisation key")
        .public();

    let clock = Arc::new(kr_transport::clock::ManualClock::new());
    let mut session = Session::open(config).expect("opens the session");
    session.start_under(terms);
    session.launch().expect("launches the shell");
    session.install_fence(FenceDriver::new(
        session_id,
        LeaseView::unheld(InputLeaseEpoch::new(0)),
        Arc::clone(&clock) as Arc<_>,
    ));
    // Registered and qualified without a bridge: the phases are the driver's own, and what this
    // test needs from them is a session that accepts input and holds it for a reader.
    {
        let mut driver = session.fence_mut().expect("a driver");
        assert!(driver.registered(ShellKind::Zsh, "zle-5.9"));
        let _ = driver.bridge_event(
            kr_protocol::ids::RequestId::new(1),
            &BridgeEvent::HooksActivated(HooksActivated {
                session_id,
                prompt_generation: PromptGeneration::new(1),
                modules: Vec::new(),
            }),
        );
        assert!(driver.phase().reports_ready());
    }
    let runtime = Arc::new(
        SessionRuntime::start(
            session,
            std::sync::Arc::new(kr_ipc::clock::SystemSharedClock),
        )
        .expect("starts the runtime"),
    );

    let endpoint = environment
        .worker_endpoint(DisplayNumber::new(1))
        .expect("an endpoint");
    let listener = Listener::bind(&endpoint).expect("binds the endpoint");
    let service = Arc::new(
        WorkerService::new(
            Arc::clone(&runtime),
            identity,
            endpoint.clone(),
            ServiceBinding {
                environment_id,
                boot_identity: boot,
                controller_public_key,
                controller_generation: ControllerGeneration::new(1),
                build_id: build(),
                journal_path: Some(environment.journal_database(session_id)),
            },
        )
        .expect("a service"),
    );
    let serving = tokio::spawn(Arc::clone(&service).serve(listener));
    Unpumped {
        _temp: temp,
        _service: service,
        _serving: serving,
        runtime,
        session_id,
        environment_id,
        endpoint,
        clock,
    }
}

/// Reads everything the session has retained.
fn retained(session: &Session) -> Vec<u8> {
    let mut seen = Vec::new();
    let mut cursor = 0_u64;
    loop {
        let page = session
            .history_page(cursor, 1024 * 1024)
            .expect("reads the retained output");
        if page.bytes.as_slice().is_empty() {
            break;
        }
        seen.extend_from_slice(page.bytes.as_slice());
        cursor = page.next_cursor.get();
    }
    seen
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    position(haystack, needle).is_some()
}

fn position(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn reference() -> ReferenceShell {
    ReferenceShell::new(ShellKind::Zsh, "/bin/cat", "5.9", "zle-5.9")
}

/// Attaches a terminal over `client`, without the keys.
async fn attached_over(client: &mut LocalClient, wired: &Wired) -> AttachmentId {
    let attached: kr_protocol::attachment::SessionAttachResult = client
        .mutate(
            Method::SessionAttach,
            ActionId::new(kr_ipc::new_uuid()),
            wired.target(),
            &terminal(wired.session_id),
        )
        .await
        .expect("reaches the worker")
        .expect("attaches")
        .to_typed()
        .expect("decodes");
    attached.attachment.attachment_id
}

/// Attaches a terminal over `client` and gives it the keys.
///
/// The connection has to own the attachment that holds the lease: a launch is attributed to the
/// client that asked for it, so one that does not hold the keys on this connection cannot put a
/// command in the editor under somebody else's name.
async fn holder_over(client: &mut LocalClient, wired: &Wired) -> AttachmentId {
    let attachment_id = attached_over(client, wired).await;
    client
        .mutate(
            Method::InputAcquire,
            ActionId::new(kr_ipc::new_uuid()),
            wired.target(),
            &kr_protocol::input::InputAcquireParams {
                session_id: wired.session_id,
                attachment_id,
                expected_epoch: Nullable::null(),
            },
        )
        .await
        .expect("reaches the worker")
        .expect("takes the keys");
    attachment_id
}

/// Asks the worker what one invocation resolves to, over the real endpoint.
async fn resolve_over(
    wired: &mut Wired,
    argv: &[&str],
    interactive: bool,
) -> kr_protocol::root::RootCommandResolveResult {
    resolve_at(wired, PromptGeneration::new(1), argv, interactive).await
}

/// Asks the worker what one invocation resolves to, at one prompt generation.
async fn resolve_at(
    wired: &mut Wired,
    prompt_generation: PromptGeneration,
    argv: &[&str],
    interactive: bool,
) -> kr_protocol::root::RootCommandResolveResult {
    // What a shell's own search would have found: the path it was given, or the name in a
    // directory on its search path.
    let executable = match argv.first() {
        Some(named) if named.contains('/') => (*named).to_owned(),
        Some(name) => format!("/usr/local/bin/{name}"),
        None => String::new(),
    };
    wired
        .bridge
        .send_event(BridgeEvent::CommandResolve(
            kr_protocol::root::RootCommandResolveParams {
                session_id: wired.session_id,
                prompt_generation,
                argv: argv.iter().map(|word| (*word).to_owned()).collect(),
                executable,
                interactive,
                cwd: "/Users/someone/project".to_owned(),
                cwd_revision: CwdRevision::new(1),
            },
        ))
        .await
        .expect("asks");
    loop {
        if let ToBridge::EventResult { result, .. } = wired.next().await
            && let kr_shell_integration::contract::transport::EventOutcome::CommandResolved(
                resolved,
            ) = *result
        {
            return *resolved;
        }
    }
}

/// Reports one command block over the real endpoint.
async fn block_over(
    wired: &mut Wired,
    block: kr_protocol::root::RootCommandBlockParams,
) -> kr_protocol::root::RootCommandBlockResult {
    wired
        .bridge
        .send_event(BridgeEvent::CommandBlock(Box::new(block)))
        .await
        .expect("reports");
    loop {
        if let ToBridge::EventResult { result, .. } = wired.next().await
            && let kr_shell_integration::contract::transport::EventOutcome::CommandBlockRecorded(
                recorded,
            ) = *result
        {
            return recorded;
        }
    }
}

/// Starts a managed session with its bridge registered.
async fn wired() -> Wired {
    wired_with(ShellMode::Managed, true).await
}

async fn wired_with(mode: ShellMode, register: bool) -> Wired {
    wired_profiled(
        mode,
        register,
        kr_protocol::session::LaunchProfile::default(),
    )
    .await
}

async fn wired_profiled(
    mode: ShellMode,
    register: bool,
    launch_profile: kr_protocol::session::LaunchProfile,
) -> Wired {
    wired_built(
        mode,
        register,
        Bridging::on_a_clock_of_its_own(),
        move |config| {
            config.launch_profile = launch_profile.clone();
        },
    )
    .await
}

/// Starts a managed session with its bridge registered, on a clock this test moves, with the bridge
/// server keeping each published fence from its writer while `gate` is closed.
///
/// The machine's own deadlines pass only when the test moves `clock`, and a fence is written only
/// once the test opens the gate, so neither depends on how quickly anything here is scheduled.
async fn wired_holding_fences(
    clock: &Arc<kr_transport::clock::ManualClock>,
    gate: Option<&FenceGate>,
) -> Wired {
    wired_built(
        ShellMode::Managed,
        true,
        Bridging {
            clock: Arc::clone(clock),
            fence_hold: gate.map(|gate| FenceHold::Gate(gate.clone())),
            ..Bridging::on_a_clock_of_its_own()
        },
        |_| {},
    )
    .await
}

/// What a session's bridge server is built with.
struct Bridging {
    /// The clock the session's fence machine reads, which only the case moves.
    clock: Arc<kr_transport::clock::ManualClock>,
    /// What the server keeps each published fence from its connection's writer for, if anything.
    fence_hold: Option<FenceHold>,
    /// The editor ABI the reference shell's hello declares. The worker supports `zle-5.9`.
    hello_abi: &'static str,
    /// The integration version the reference shell's hello declares, which the worker supports.
    hello_integration_version: &'static str,
    /// The continuous clock the terminal's writer reads to decide whether the authority of what it
    /// writes has ended.
    shared_clock: Arc<dyn kr_ipc::clock::SharedClock>,
}

impl Bridging {
    /// A clock of its own that the case moves, and every fence written as soon as the writer has it.
    /// The writer reads the machine's own continuous clock.
    fn on_a_clock_of_its_own() -> Self {
        Self {
            clock: Arc::new(kr_transport::clock::ManualClock::new()),
            fence_hold: None,
            hello_abi: "zle-5.9",
            hello_integration_version: "1",
            shared_clock: Arc::new(kr_ipc::clock::SystemSharedClock),
        }
    }
}

async fn wired_built(
    mode: ShellMode,
    register: bool,
    bridging: Bridging,
    describe: impl FnOnce(&mut SessionConfig),
) -> Wired {
    let temp = kr_ipc::testing::TempHost::create();
    let environment = temp.environment();
    let environment_id = temp.environment_id();
    let mut config = configuration(&temp, mode);
    describe(&mut config);
    let session_id = config.session_id;
    let boot = kr_ipc::identity::boot_identity().expect("a boot identity");
    let process = kr_ipc::identity::current_process_start_identity().expect("a process identity");
    let identity = Arc::new(
        WorkerIdentity::generate(
            session_id,
            SessionEpoch::V1,
            boot.clone(),
            process.clone(),
            PROTOCOL_VERSION,
        )
        .expect("a session key"),
    );
    // No controller connects in this suite, so the key a generation token would be checked against
    // is a fresh one rather than the environment's own. Opening the environment's identity writes to
    // the platform credential store, which costs about a minute per session and proves nothing here.
    let controller_public_key = *kr_crypto::keys::AuthorisationKeyPair::generate()
        .expect("an authorisation key")
        .public();

    // The bridge endpoint is inside the session's own owner-only runtime directory, on the
    // internal disk, and it is bound before the shell starts.
    let host_endpoint = HostEndpoint::open_for_session(
        environment.runtime_root(),
        environment.runtime_dir(),
        session_id,
    )
    .expect("binds the bridge");
    let address = host_endpoint.address().clone();
    let secret = host_endpoint.secret().clone();

    let mut session = Session::open(config).expect("opens the session");
    session.launch().expect("launches the shell");
    let clock = Arc::clone(&bridging.clock);
    if mode == ShellMode::Managed {
        session.install_fence(FenceDriver::new(
            session_id,
            LeaseView::unheld(InputLeaseEpoch::new(0)),
            bridging.clock,
        ));
    }
    let runtime = Arc::new(
        SessionRuntime::start(session, bridging.shared_clock).expect("starts the runtime"),
    );

    let expectation = WorkerExpectation {
        session_id,
        // The reference bridge runs in this process, so this process is the root shell the worker
        // expects on its endpoint.
        root_process: process.clone(),
        supported_editor_abis: vec!["zle-5.9".to_owned()],
        supported_integration_versions: vec![bridging.hello_integration_version.to_owned()],
        launched_package: None,
        already_registered: false,
        gesture: EofGesture::default(),
    };
    let mut server = kr_worker::fence::bridge::BridgeServer::new(
        Arc::clone(&runtime),
        host_endpoint,
        expectation,
    );
    if let Some(hold) = bridging.fence_hold {
        server = server.holding_fences(hold);
    }
    let bridge_task = tokio::spawn(server.serve());

    let declared = ReferenceShell::new(ShellKind::Zsh, "/bin/cat", "5.9", bridging.hello_abi)
        .declaring_integration_version(bridging.hello_integration_version);
    let hello =
        qualified_hello(&declared, session_id, &address, process, &secret).expect("a hello");
    let (mut bridge, outcome) =
        tokio::time::timeout(SOON, ScriptedBridge::connect(&address, &hello))
            .await
            .expect("the worker accepted a connection")
            .expect("connects");
    if bridging.hello_abi == "zle-5.9" {
        assert!(
            matches!(outcome, HandshakeOutcome::Accepted(_)),
            "a qualified root shell registers: {outcome:?}"
        );
    } else {
        assert!(
            matches!(outcome, HandshakeOutcome::Refused(_)),
            "a shell built against another editor is refused: {outcome:?}"
        );
    }
    if register {
        // The user's startup files have run and the integration's own hooks are live. Until this
        // the session is authenticated but not qualified, and it holds no fence.
        bridge
            .send_event(BridgeEvent::HooksActivated(HooksActivated {
                session_id,
                prompt_generation: PromptGeneration::new(1),
                modules: Vec::new(),
            }))
            .await
            .expect("reports");
    }

    let endpoint = environment
        .worker_endpoint(DisplayNumber::new(1))
        .expect("an endpoint");
    let listener = Listener::bind(&endpoint).expect("binds the endpoint");
    let service = Arc::new(
        WorkerService::new(
            Arc::clone(&runtime),
            identity,
            endpoint.clone(),
            ServiceBinding {
                environment_id,
                boot_identity: boot,
                controller_public_key,
                controller_generation: ControllerGeneration::new(1),
                build_id: build(),
                journal_path: Some(environment.journal_database(session_id)),
            },
        )
        .expect("a service"),
    );
    let serving = tokio::spawn(Arc::clone(&service).serve(listener));

    let serving_ends = kr_ipc::testing::Serving::guarding(&serving);
    let bridge_ends = kr_ipc::testing::Serving::guarding(&bridge_task);
    Wired {
        _temp: temp,
        _service: service,
        _serving: serving,
        _bridge_task: bridge_task,
        _serving_ends: serving_ends,
        _bridge_ends: bridge_ends,
        runtime,
        session_id,
        environment_id,
        endpoint,
        bridge,
        clock,
    }
}

fn editor_state(empty: bool, revision: u64) -> EditorState {
    EditorState {
        buffer_empty: empty,
        buffer_revision: EditorBufferRevision::new(revision),
        keymap: EditorKeymap::Emacs,
        pending: PendingReaderInput::NONE,
    }
}

fn enter(session_id: SessionId, prompt: u64, revision: u64) -> BridgeEvent {
    BridgeEvent::EditorEnter(RootEditorEnterParams {
        session_id,
        root_process: kr_ipc::identity::current_process_start_identity().expect("this process"),
        prompt_generation: PromptGeneration::new(prompt),
        reader_revision: ReaderRevision::new(revision),
        reader_context: ReaderContext::Primary,
        editor: editor_state(true, 1),
        cwd_revision: CwdRevision::new(1),
    })
}

fn idle(session_id: SessionId, prompt: u64, revision: u64) -> BridgeEvent {
    BridgeEvent::ReaderIdle(ReaderIdle {
        session_id,
        prompt_generation: PromptGeneration::new(prompt),
        reader_revision: ReaderRevision::new(revision),
        reader_context: ReaderContext::Primary,
        snapshot: KeyQueueSnapshot::drained(),
        editor: editor_state(true, 1),
        cwd_revision: CwdRevision::new(1),
    })
}

fn drained(prompt: u64, revision: u64, fence_id: kr_protocol::root::FenceId) -> BridgeAnswer {
    BridgeAnswer::Fence(RootEditorFenceResult::Acknowledged(FenceAcknowledgement {
        fence_id,
        prompt_generation: PromptGeneration::new(prompt),
        reader_revision: ReaderRevision::new(revision),
        reader_context: ReaderContext::Primary,
        queues: QueueDrainReport::CLEAR,
        snapshot: KeyQueueSnapshot::drained(),
        editor: editor_state(true, 1),
        cwd_revision: CwdRevision::new(1),
    }))
}

/// Takes the session to a published fence for a reader the `read` builtin opened.
///
/// The same exchange the primary prompt has, with the context the reader is actually in: a command
/// is running and it is reading its own input through the editor.
async fn fenced_read(
    wired: &mut Wired,
    prompt: u64,
    revision: u64,
) -> kr_protocol::root::EditorFence {
    let mut entry = enter(wired.session_id, prompt, revision);
    if let BridgeEvent::EditorEnter(params) = &mut entry {
        params.reader_context = ReaderContext::ReadBuiltin;
    }
    wired.bridge.send_event(entry).await.expect("enters");
    let fence_id = loop {
        match wired.next().await {
            ToBridge::Request { request, .. } => match *request {
                WorkerRequest::Fence(params) => break params.fence_id,
                _ => continue,
            },
            _ => continue,
        }
    };
    let mut answer = drained(prompt, revision, fence_id);
    if let BridgeAnswer::Fence(RootEditorFenceResult::Acknowledged(acknowledgement)) = &mut answer {
        acknowledgement.reader_context = ReaderContext::ReadBuiltin;
    }
    wired
        .bridge
        .answer(kr_protocol::ids::RequestId::new(0), answer)
        .await
        .expect("acknowledges");
    loop {
        match wired.next().await {
            ToBridge::FencePublished(kr_protocol::root::FencePublication::Published(fence)) => {
                return fence;
            }
            ToBridge::FencePublished(other) => panic!("the fence was withheld: {other:?}"),
            _ => {}
        }
    }
}

/// Takes the session through entry to a published fence, and returns it.
async fn fenced(wired: &mut Wired, prompt: u64, revision: u64) -> kr_protocol::root::EditorFence {
    wired
        .bridge
        .send_event(enter(wired.session_id, prompt, revision))
        .await
        .expect("enters");
    let fence_id = asked_for_a_fence(wired).await;
    wired
        .bridge
        .answer(
            kr_protocol::ids::RequestId::new(0),
            drained(prompt, revision, fence_id),
        )
        .await
        .expect("acknowledges");
    published(wired).await
}

/// Waits for the worker to ask the reader for a fence, and returns the fence it asked for.
async fn asked_for_a_fence(wired: &mut Wired) -> kr_protocol::root::FenceId {
    loop {
        match wired.next().await {
            ToBridge::Request { request, .. } => match *request {
                WorkerRequest::Fence(params) => return params.fence_id,
                // A cancellation the entry asked for is not the exchange; it is answered by
                // whichever test needs it.
                _ => continue,
            },
            _ => continue,
        }
    }
}

/// Waits for the worker to publish a fence to the reader, and returns it.
async fn published(wired: &mut Wired) -> kr_protocol::root::EditorFence {
    loop {
        match wired.next().await {
            ToBridge::FencePublished(kr_protocol::root::FencePublication::Published(fence)) => {
                return fence;
            }
            ToBridge::FencePublished(other) => panic!("the fence was withheld: {other:?}"),
            _ => {}
        }
    }
}

// --------------------------------------------------------------------------------------------
// KR-REQ-07.22, KR-REQ-23.37: the bridge is authenticated and ABI-checked, and the root methods
// travel only on this endpoint.
// --------------------------------------------------------------------------------------------

/// KR-REQ-07.22, KR-REQ-23.37.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_the_launched_root_shell_registers_and_only_on_its_own_endpoint() {
    let wired = wired().await;
    // The registration succeeded in the harness. A second connection with the same proof is
    // refused, because this session already has a registered root integration.
    let registration = {
        let session = wired.runtime.session();
        session
            .root_integration()
            .expect("the handshake was recorded")
            .clone()
    };
    assert_eq!(registration.shell.kind, ShellKind::Zsh);
    assert_eq!(registration.shell.editor_abi, "zle-5.9");

    // Every root method is in the registry's own root-integration group, which no client endpoint
    // serves: they arrive here as bridge events and nowhere else.
    for method in [
        "root.editor.enter",
        "root.editor.leave",
        "root.editor.fence",
        "root.eof.detach",
        "root.command.accepted",
    ] {
        assert!(
            kr_worker::fence::bridge::BridgeServer::serves(method),
            "{method} belongs to the root integration"
        );
        let entry = kr_protocol::method::lookup(method).expect("a listed method");
        assert_eq!(
            entry.ingress,
            &[kr_protocol::actor::ActorIngress::LocalIpc],
            "{method} is private IPC only"
        );
    }
    assert!(!kr_worker::fence::bridge::BridgeServer::serves(
        "shell.launch"
    ));
    wired.close().await;
}

// --------------------------------------------------------------------------------------------
// KR-REQ-07.77, KR-REQ-07.79: entry and a lease change start an exchange; a fence publishes only
// after an acknowledged drain.
// --------------------------------------------------------------------------------------------

/// KR-REQ-07.77, KR-REQ-07.79.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fence_publishes_only_after_the_reader_says_its_queues_are_clear() {
    let mut wired = wired().await;
    // The keys are taken before a reader is registered, so nothing waits for a fence: outside a
    // registered root editor the lease changes and input forwards immediately.
    let holder = wired.holder();
    let fence = fenced(&mut wired, 1, 1).await;
    assert_eq!(fence.originating_attachment, holder);
    assert_eq!(fence.prompt_generation, PromptGeneration::new(1));
    assert_eq!(
        wired.runtime.session().fence().expect("a driver").state(),
        FenceState::Fenced
    );
    wired.close().await;
}

/// KR-REQ-07.79: the 250 ms rule on plain editor entry, with the release and the event.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unanswered_exchange_releases_the_held_input_and_says_the_editor_was_busy() {
    let mut wired = wired().await;
    let _holder = wired.holder();
    wired
        .bridge
        .send_event(enter(wired.session_id, 1, 1))
        .await
        .expect("enters");
    // The reader is asked and never answers.
    let asked = loop {
        match wired.next().await {
            ToBridge::Request { request, .. } => match *request {
                WorkerRequest::Fence(params) => break params,
                WorkerRequest::Cancel(_) => continue,
                other => panic!("unexpected request: {other:?}"),
            },
            _ => continue,
        }
    };
    assert_eq!(asked.deadline_ms.get(), 250);
    wired.pass(THE_HOLD);
    let withheld = loop {
        match wired.next().await {
            ToBridge::FencePublished(publication) => break publication,
            _ => continue,
        }
    };
    assert!(
        matches!(
            withheld,
            kr_protocol::root::FencePublication::Withheld {
                reason: kr_protocol::root::WithheldReason::ExchangeTimedOut,
                ..
            }
        ),
        "the exchange timed out: {withheld:?}"
    );
    {
        let session = wired.runtime.session();
        let driver = session.fence().expect("a driver");
        assert_eq!(
            driver.state(),
            FenceState::Unfenced,
            "the editor stays unfenced"
        );
        assert!(driver.held().is_empty(), "nothing is still held");
    }
    wired.close().await;
}

// --------------------------------------------------------------------------------------------
// KR-REQ-07.79, KR-REQ-07.84: what a fence lets go of reaches the shell after the fence does.
// --------------------------------------------------------------------------------------------

/// How long the cases that keep a fence from the writer watch the shell for keys that should be
/// waiting.
///
/// A fence is written only when the case opens its gate, and the case reads the session's queue on
/// the step that decides, so this decides nothing by itself. It is many times what a key that did
/// not wait takes to reach the shell and come back as output, which is what the check beside that
/// read looks for.
const WHILE_HELD: Duration = Duration::from_millis(300);

/// Types `bytes` through the lease `holder` holds, as its client's `input.write` does, and hands
/// the session's queue for the terminal to the writer.
fn type_keys(wired: &Wired, holder: AttachmentId, sequence: u64, bytes: &[u8]) {
    let mut session = wired.runtime.session();
    let epoch = session.lease().epoch.get();
    session
        .write_input(
            holder,
            epoch,
            sequence,
            bytes,
            None,
            std::time::Instant::now(),
        )
        .expect("the keys are accepted");
    wired.runtime.flush_input();
}

/// Returns whether the shell has already echoed `keys`.
///
/// The shell here is `cat` on a terminal in its ordinary mode, which echoes what it is given the
/// moment it arrives, so keys in the output are keys that reached the shell.
fn echoed_now(runtime: &SessionRuntime, keys: &[u8]) -> bool {
    contains(&retained(&runtime.session()), keys)
}

/// Waits until the shell has echoed `keys`.
async fn echoed(runtime: &SessionRuntime, keys: &[u8]) {
    tokio::time::timeout(SOON, async {
        while !echoed_now(runtime, keys) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "the shell never had {}",
            String::from_utf8_lossy(keys).escape_debug()
        )
    });
}

/// Waits until the machine has published the fence its reader acknowledged.
async fn until_fenced(runtime: &SessionRuntime) {
    tokio::time::timeout(WORKER_ANSWER_LIVENESS, async {
        while runtime.session().fence().expect("a driver").state() != FenceState::Fenced {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the acknowledged fence was published");
}

/// Returns how many batches the session keeps behind a fence its writer has not written.
fn waiting(runtime: &SessionRuntime) -> usize {
    runtime.session().waiting_for_fence()
}

/// Waits until the connection's writer has brought the published fence to `gate`, or fails.
///
/// A writer that ended before it got there would never arrive, and the case fails rather than
/// waiting for it.
async fn at_the_gate(gate: &FenceGate) {
    tokio::time::timeout(SOON, gate.arrived(1))
        .await
        .expect("the writer brought the published fence to the gate");
}

/// Takes the session through entry to a published fence, typing `held` while the reader is asked
/// when there is anything to type, and returns once the machine has published the fence.
async fn fenced_with(
    wired: &mut Wired,
    holder: AttachmentId,
    held: Option<&[u8]>,
) -> kr_protocol::root::FenceId {
    wired
        .bridge
        .send_event(enter(wired.session_id, 1, 1))
        .await
        .expect("enters");
    let fence_id = asked_for_a_fence(wired).await;
    if let Some(keys) = held {
        type_keys(wired, holder, 0, keys);
        assert_eq!(
            wired
                .runtime
                .session()
                .fence()
                .expect("a driver")
                .held()
                .len(),
            1,
            "the machine holds what arrives while the reader is asked"
        );
    }
    wired
        .bridge
        .answer(kr_protocol::ids::RequestId::new(0), drained(1, 1, fence_id))
        .await
        .expect("acknowledges");
    until_fenced(&wired.runtime).await;
    fence_id
}

/// KR-REQ-07.79, KR-REQ-07.84: keys held while the reader is asked reach the shell only once the
/// fence they were held for has been written to the reader.
///
/// A reader takes what is on its endpoint before it acts on a key, and only what is already there.
/// A key that reaches the shell ahead of the fence it was released under is accepted without it:
/// the line it makes is one the worker cannot attribute, and it runs without the capability the
/// fence exists to mint. The connection's writer here keeps the published fence back, as a writer
/// on a loaded machine sometimes does, until the case lets it go.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn held_keys_reach_the_shell_only_once_their_fence_is_written() {
    let clock = Arc::new(kr_transport::clock::ManualClock::new());
    let gate = FenceGate::closed();
    let mut wired = wired_holding_fences(&clock, Some(&gate)).await;
    let holder = wired.holder();
    let fence_id = fenced_with(&mut wired, holder, Some(b"held-keys\n")).await;
    // The machine published the fence and let the keys go on one step. The writer has the fence
    // and is keeping it, so the session keeps the keys.
    at_the_gate(&gate).await;
    assert_eq!(
        waiting(&wired.runtime),
        1,
        "the keys went to the terminal's writer before the fence they were held for was written"
    );
    tokio::time::sleep(WHILE_HELD).await;
    assert!(
        !echoed_now(&wired.runtime, b"held-keys"),
        "the keys reached the shell before the fence they were held for reached the reader"
    );

    gate.open();
    let fence = published(&mut wired).await;
    assert_eq!(fence.fence_id, fence_id);
    echoed(&wired.runtime, b"held-keys").await;
    assert_eq!(waiting(&wired.runtime), 0);
    assert_eq!(
        gate.kept_as_written(),
        [1],
        "the keys were still kept when the fence reached the socket"
    );
    wired.close().await;
}

/// KR-REQ-07.79, KR-REQ-07.84: keys typed once the fence is published, while it is still on its
/// way to the reader, wait for it as well.
///
/// The machine forwards them the moment they arrive, because it is fenced and nothing is being
/// decided; the reader is not fenced until it has the fence.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn keys_typed_while_their_fence_is_on_its_way_wait_for_it() {
    let clock = Arc::new(kr_transport::clock::ManualClock::new());
    let gate = FenceGate::closed();
    let mut wired = wired_holding_fences(&clock, Some(&gate)).await;
    let holder = wired.holder();
    let _ = fenced_with(&mut wired, holder, None).await;
    at_the_gate(&gate).await;

    type_keys(&wired, holder, 0, b"typed-keys\n");
    assert!(
        wired
            .runtime
            .session()
            .fence()
            .expect("a driver")
            .held()
            .is_empty(),
        "a fenced machine forwards what arrives rather than holding it"
    );
    assert_eq!(
        waiting(&wired.runtime),
        1,
        "the keys went to the terminal's writer before the fence published for them was written"
    );
    tokio::time::sleep(WHILE_HELD).await;
    assert!(
        !echoed_now(&wired.runtime, b"typed-keys"),
        "the keys reached the shell before the fence published for them reached the reader"
    );

    gate.open();
    published(&mut wired).await;
    echoed(&wired.runtime, b"typed-keys").await;
    assert_eq!(
        gate.kept_as_written(),
        [1],
        "the keys were still kept when the fence reached the socket"
    );
    wired.close().await;
}

/// KR-REQ-07.79, KR-REQ-07.84, KR-REQ-07.24: keys waiting for a fence whose connection ends before
/// the fence is written go to the shell only once the worker has recorded the loss.
///
/// They are not fenced input: the fence went with the connection, the session is degraded, and
/// nothing the reader says about a line can reach the worker any more. So they go to the shell in
/// their order, as input a degraded session forwards like any application's, which is what the
/// machine does with what it was holding when a bridge is lost.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn keys_behind_a_fence_never_written_go_once_the_loss_is_recorded() {
    let clock = Arc::new(kr_transport::clock::ManualClock::new());
    // Never opened, so the fence is never written.
    let gate = FenceGate::closed();
    let mut wired = wired_holding_fences(&clock, Some(&gate)).await;
    let holder = wired.holder();
    let _ = fenced_with(&mut wired, holder, Some(b"stranded-keys\n")).await;
    at_the_gate(&gate).await;
    assert_eq!(waiting(&wired.runtime), 1, "the keys wait for their fence");
    tokio::time::sleep(WHILE_HELD).await;
    assert!(
        !echoed_now(&wired.runtime, b"stranded-keys"),
        "the keys reached the shell before the fence they were held for reached the reader"
    );

    // The reader goes away with the fence still unwritten.
    let Wired {
        _temp,
        _service,
        _serving,
        _bridge_task,
        runtime,
        bridge,
        ..
    } = wired;
    drop(bridge);
    echoed(&runtime, b"stranded-keys").await;
    {
        let session = runtime.session();
        assert_eq!(session.waiting_for_fence(), 0);
        let driver = session.fence().expect("a driver");
        assert!(
            driver.fence().is_none(),
            "the fence went with the connection"
        );
        assert_ne!(driver.state(), FenceState::Fenced);
        assert_eq!(
            driver.phase().phase(),
            kr_shell_integration::contract::qualification::IntegrationPhase::Degraded,
            "the loss was recorded before the keys went"
        );
    }

    runtime.close(ClosureReason::CloseRequested).1.release();
    let _ = tokio::time::timeout(Duration::from_secs(30), runtime.wait_closed()).await;
    _bridge_task.abort();
    _serving.abort();
}

/// KR-REQ-07.79, KR-REQ-07.24: a reader that does not take a published fence within the limit has
/// its connection ended, and the keys waiting for the fence go once the loss is recorded.
///
/// A reader that has stopped reading its own socket must not hold the terminal's input for as long
/// as it stays away. The writer here never writes the fence, as one stuck behind such a reader
/// would not, and the limit passes on the session's own clock.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fence_not_written_within_its_limit_ends_the_connection_and_lets_the_keys_go() {
    let clock = Arc::new(kr_transport::clock::ManualClock::new());
    let gate = FenceGate::closed();
    let mut wired = wired_holding_fences(&clock, Some(&gate)).await;
    let holder = wired.holder();
    let _ = fenced_with(&mut wired, holder, Some(b"waiting-keys\n")).await;
    at_the_gate(&gate).await;
    assert_eq!(waiting(&wired.runtime), 1, "the keys wait for their fence");

    wired.pass(kr_worker::fence::FENCE_WRITE_LIMIT);
    echoed(&wired.runtime, b"waiting-keys").await;
    {
        let session = wired.runtime.session();
        assert_eq!(session.waiting_for_fence(), 0);
        let driver = session.fence().expect("a driver");
        assert!(
            driver.fence().is_none(),
            "the fence went with the connection"
        );
        assert_eq!(
            driver.phase().phase(),
            kr_shell_integration::contract::qualification::IntegrationPhase::Degraded,
            "the loss was recorded before the keys went"
        );
    }
    // The bridge finds its connection over.
    tokio::time::timeout(SOON, async { while wired.bridge.recv().await.is_ok() {} })
        .await
        .expect("the connection ended");
    wired.close().await;
}

/// Subscribes the output stream of an attachment over `client`.
async fn subscribed_over(client: &mut LocalClient, wired: &Wired, attachment_id: AttachmentId) {
    let mut streams = CanonicalSet::new();
    streams.insert(EventStream::Output);
    client
        .request(
            Method::EventsSubscribe,
            &EventsSubscribeParams {
                session_id: wired.session_id,
                attachment_id,
                streams,
                from_cursor: Nullable::null(),
            },
        )
        .await
        .expect("reaches the worker")
        .expect("subscribes");
}

/// Reads the stream until a launch event that `wanted` accepts, and returns it with how many frames
/// of the terminal's output came before it, or `None` when the bound passes or the stream ends first.
async fn launch_event_within(
    client: &mut LocalClient,
    wanted: impl Fn(&LaunchSurfaceChanged) -> bool,
) -> Option<(LaunchSurfaceChanged, usize)> {
    let deadline = tokio::time::Instant::now() + SOON;
    let mut output = 0;
    loop {
        let frame = tokio::time::timeout_at(deadline, client.recv())
            .await
            .ok()?
            .ok()?;
        let ControlFrame::Notification(notification) = frame else {
            continue;
        };
        if notification.event_type.as_str() == kr_protocol::worker_surface::SESSION_OUTPUT.name() {
            output += 1;
        } else if notification.event_type.as_str() == LAUNCH_SURFACE_CHANGED_EVENT {
            let event: LaunchSurfaceChanged = notification
                .payload
                .to_typed()
                .expect("a launch event decodes");
            if wanted(&event) {
                return Some((event, output));
            }
        }
    }
}

/// As [`launch_event_within`], for a step whose event the case needs to go on. `what` is what the
/// case says when none arrives.
async fn launch_event_where(
    client: &mut LocalClient,
    wanted: impl Fn(&LaunchSurfaceChanged) -> bool,
    what: &str,
) -> (LaunchSurfaceChanged, usize) {
    launch_event_within(client, wanted)
        .await
        .unwrap_or_else(|| panic!("{what}"))
}

/// Whether the event says the root integration was lost.
fn says_integration_lost(event: &LaunchSurfaceChanged) -> bool {
    event.editor
        == LaunchEditor::Unverified {
            reason: LaunchUnverified::IntegrationLost,
        }
}

/// Attaches a watcher to a session whose fence is published and unwritten, subscribes its stream and
/// reads its first launch event.
async fn watching_a_published_fence(wired: &Wired) -> LocalClient {
    let mut watcher = LocalClient::connect(&wired.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    let watching = attached_over(&mut watcher, wired).await;
    subscribed_over(&mut watcher, wired, watching).await;
    launch_event_where(
        &mut watcher,
        |_| true,
        "the stream was sent no launch event after its first frame",
    )
    .await;
    watcher
}

/// Detaches `holder`, which lets its lease go, and reads the launch event that says nobody holds the
/// input: a change after the loss is sent as a further event.
async fn a_later_change_sends_a_further_event(
    runtime: &Arc<SessionRuntime>,
    holder: AttachmentId,
    watcher: &mut LocalClient,
) {
    {
        let mut session = runtime.session();
        let _ = session.detach(holder, None);
    }
    runtime.flush_input();
    let (further, _) = launch_event_where(
        watcher,
        |_| true,
        "a change after the loss sent no further launch event",
    )
    .await;
    assert_eq!(
        further.input,
        LaunchInput::Free,
        "the launch event after the loss was not the one that the change made: {further:?}"
    );
}

/// KR-REQ-13.11: the loss of the root integration with its fence unwritten is told by one launch
/// event, and nothing is written to the terminal between the loss and the event.
///
/// No keys wait behind the fence, so the loss has no input to release and the event is all that
/// follows it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn integration_loss_sends_an_event_with_no_terminal_output() {
    let clock = Arc::new(kr_transport::clock::ManualClock::new());
    // Never opened, so the fence is never written.
    let gate = FenceGate::closed();
    let mut wired = wired_holding_fences(&clock, Some(&gate)).await;
    let holder = wired.holder();
    let _ = fenced_with(&mut wired, holder, None).await;
    at_the_gate(&gate).await;
    let mut watcher = watching_a_published_fence(&wired).await;

    // The reader goes away with the fence still unwritten.
    let Wired {
        _temp,
        _service,
        _serving,
        _bridge_task,
        runtime,
        bridge,
        ..
    } = wired;
    drop(bridge);
    let heard = launch_event_within(&mut watcher, says_integration_lost).await;
    assert!(
        heard.is_some(),
        "the loss of the integration sent no launch event"
    );
    let (lost, output) = heard.expect("asserted above");
    assert_eq!(
        output, 0,
        "the loss wrote to the terminal before it was told: {lost:?}"
    );
    a_later_change_sends_a_further_event(&runtime, holder, &mut watcher).await;

    runtime.close(ClosureReason::CloseRequested).1.release();
    let _ = tokio::time::timeout(Duration::from_secs(30), runtime.wait_closed()).await;
    _bridge_task.abort();
    _serving.abort();
}

/// KR-REQ-13.11: a fence that the writer has not written within its limit ends the connection, and
/// the loss is told by one launch event with nothing written to the terminal before it.
///
/// This is the loss that a timer causes. The pump ends the connection and the serving loop records
/// the loss, as it does when the reader goes away; the case waits past the limit on the machine's clock.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unwritten_fence_that_reaches_its_write_limit_sends_an_integration_loss_event_with_no_terminal_output()
 {
    let clock = Arc::new(kr_transport::clock::ManualClock::new());
    let gate = FenceGate::closed();
    let mut wired = wired_holding_fences(&clock, Some(&gate)).await;
    let holder = wired.holder();
    let _ = fenced_with(&mut wired, holder, None).await;
    at_the_gate(&gate).await;
    let mut watcher = watching_a_published_fence(&wired).await;

    wired.pass(kr_worker::fence::FENCE_WRITE_LIMIT);
    let heard = launch_event_within(&mut watcher, says_integration_lost).await;
    assert!(
        heard.is_some(),
        "the fence that was not written within its limit sent no launch event"
    );
    let (lost, output) = heard.expect("asserted above");
    assert_eq!(
        output, 0,
        "the end of the connection wrote to the terminal before it was told: {lost:?}"
    );
    a_later_change_sends_a_further_event(&wired.runtime, holder, &mut watcher).await;
    // The bridge finds its connection over.
    tokio::time::timeout(SOON, async { while wired.bridge.recv().await.is_ok() {} })
        .await
        .expect("the connection ended");
    wired.close().await;
}
/// KR-REQ-07.79, KR-REQ-07.82: a takeover whose exchange times out lets the new holder's keys go at
/// the timeout, while the fence the previous holder had is still unwritten.
///
/// Input waits for a published fence only while it is the machine's. The takeover drops the first
/// fence, so nothing waits for its frame any more: an acceptance or a detach made through it is
/// refused as not the fence this session holds, however late it reaches the reader. The new
/// exchange's request waits on the writer behind the frame it is keeping, so the reader never
/// answers, and the 250 ms rule has the held keys released in order, unfenced, with the connection
/// still up.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_takeover_that_times_out_lets_its_keys_go_while_an_earlier_fence_is_unwritten() {
    let clock = Arc::new(kr_transport::clock::ManualClock::new());
    let gate = FenceGate::closed();
    let mut wired = wired_holding_fences(&clock, Some(&gate)).await;
    let first = wired.holder();
    let _ = fenced_with(&mut wired, first, None).await;
    at_the_gate(&gate).await;

    let second = wired.holder();
    type_keys(&wired, second, 0, b"second-keys\n");
    assert_eq!(
        wired
            .runtime
            .session()
            .fence()
            .expect("a driver")
            .held()
            .len(),
        1,
        "the machine holds the new holder's keys while it asks for a new fence"
    );
    // The exchange's deadline passes on the machine's own clock.
    wired.pass(THE_HOLD);
    echoed(&wired.runtime, b"second-keys").await;
    {
        let session = wired.runtime.session();
        assert_eq!(session.waiting_for_fence(), 0);
        let driver = session.fence().expect("a driver");
        assert_eq!(
            driver.state(),
            FenceState::Unfenced,
            "the editor stays unfenced"
        );
        assert_eq!(
            driver.phase().phase(),
            kr_shell_integration::contract::qualification::IntegrationPhase::Qualified,
            "nothing ended the connection"
        );
    }
    gate.open();
    wired.close().await;
}

/// KR-REQ-07.77, KR-REQ-07.79: keys waiting for a fence go to the terminal the moment the reader
/// leaves the prompt, while that fence is still unwritten.
///
/// Outside a registered root editor input does not wait for a reader. The leave drops the fence,
/// so nothing waits for its frame, and the keys go to whatever reads the terminal now.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn keys_waiting_for_a_fence_go_when_the_reader_leaves_the_prompt() {
    let clock = Arc::new(kr_transport::clock::ManualClock::new());
    let gate = FenceGate::closed();
    let mut wired = wired_holding_fences(&clock, Some(&gate)).await;
    let holder = wired.holder();
    let _ = fenced_with(&mut wired, holder, None).await;
    at_the_gate(&gate).await;
    type_keys(&wired, holder, 0, b"leaving-keys\n");
    assert_eq!(waiting(&wired.runtime), 1, "the keys wait for their fence");

    // Another reader takes over from the prompt, a pager inside the shell, say.
    wired
        .bridge
        .send_event(BridgeEvent::EditorLeave(RootEditorLeaveParams {
            session_id: wired.session_id,
            prompt_generation: PromptGeneration::new(1),
            reader_revision: ReaderRevision::new(1),
            reason: kr_protocol::root::EditorLeaveReason::ReaderTakeover,
        }))
        .await
        .expect("leaves");
    echoed(&wired.runtime, b"leaving-keys").await;
    {
        let session = wired.runtime.session();
        assert_eq!(session.waiting_for_fence(), 0);
        let driver = session.fence().expect("a driver");
        assert_eq!(driver.state(), FenceState::Outside);
        assert!(driver.fence().is_none(), "the leave dropped the fence");
    }
    gate.open();
    wired.close().await;
}

/// KR-REQ-07.83, KR-REQ-07.79: a launch whose hold ends while the fence it reserved is still
/// unwritten gives up the connection, and the keys it held go at the end of the hold.
///
/// The fence is still the machine's, so the keys may not go ahead of it. A writer that has kept a
/// frame for a launch's whole hold is not delivering, and the connection is given up at once rather
/// than at the write limit: the loss drops the fence, the keys go unfenced at the time the 250 ms
/// rule gives, and the caller is told nothing can say whether a command was installed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_launch_that_times_out_behind_an_unwritten_fence_gives_up_the_connection() {
    let clock = Arc::new(kr_transport::clock::ManualClock::new());
    let gate = FenceGate::closed();
    let mut wired = wired_holding_fences(&clock, Some(&gate)).await;
    let mut client = LocalClient::connect(&wired.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    let holder = holder_over(&mut client, &wired).await;
    let _ = fenced_with(&mut wired, holder, None).await;
    at_the_gate(&gate).await;

    // The launch reserves the fence, and its request waits on the writer behind it.
    let params = ShellLaunchParams {
        session_id: wired.session_id,
        command: LaunchCommand::QuotedCommand("true".to_owned()),
        expected_prompt_generation: PromptGeneration::new(1),
        expected_buffer_revision: EditorBufferRevision::new(1),
        after_input: None,
    };
    let target = wired.target();
    // The caller's connection is handed back with its answer and kept until the case ends. It is
    // the lease holder's, so when it goes the lease ends, and keys the writer has not yet written
    // by then are dropped with it, however soon the writer would have written them.
    let calling = tokio::spawn(async move {
        let outcome = client
            .mutate(
                Method::ShellLaunch,
                ActionId::new(kr_ipc::new_uuid()),
                target,
                &params,
            )
            .await;
        (client, outcome)
    });
    tokio::time::timeout(SOON, async {
        while wired.runtime.session().fence().expect("a driver").state()
            != FenceState::LaunchReserved
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the launch reserved the fence");
    type_keys(&wired, holder, 0, b"launch-held-keys\n");
    assert_eq!(
        wired
            .runtime
            .session()
            .fence()
            .expect("a driver")
            .held()
            .len(),
        1,
        "the machine holds what arrives while a launch is in flight"
    );

    // The launch's hold ends on the machine's own clock.
    wired.pass(THE_HOLD);
    echoed(&wired.runtime, b"launch-held-keys").await;
    {
        let session = wired.runtime.session();
        assert_eq!(session.waiting_for_fence(), 0);
        let driver = session.fence().expect("a driver");
        assert!(
            driver.fence().is_none(),
            "the fence went with the connection"
        );
        assert_eq!(
            driver.phase().phase(),
            kr_shell_integration::contract::qualification::IntegrationPhase::Degraded,
            "the loss was recorded before the keys went"
        );
    }
    let (_client, outcome) = tokio::time::timeout(SOON, calling)
        .await
        .expect("the caller was answered")
        .expect("joins");
    let error = outcome.expect("reaches the worker").expect_err("refused");
    assert_eq!(
        error.code,
        ErrorCode::OutcomeUnknown,
        "nothing can say whether the reader installed the command"
    );
    wired.close().await;
}

/// KR-REQ-07.79: keys typed with no fence on its way to the reader are handed to the terminal's
/// writer on the step that accepted them.
///
/// Only a published fence the writer has not written holds anything back. Once the writer has
/// written it, a line typed at the prompt waits for nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn keys_typed_behind_a_written_fence_are_not_held() {
    let clock = Arc::new(kr_transport::clock::ManualClock::new());
    let mut wired = wired_holding_fences(&clock, None).await;
    let holder = wired.holder();
    let _fence = fenced(&mut wired, 1, 1).await;
    // The reader has the fence; the writer says so on its own task, just after.
    tokio::time::timeout(SOON, async {
        while wired
            .runtime
            .session()
            .fence()
            .expect("a driver")
            .unwritten_fence()
            .is_some()
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the writer reported the fence written");

    let taken = {
        let mut session = wired.runtime.session();
        let epoch = session.lease().epoch.get();
        session
            .write_input(
                holder,
                epoch,
                0,
                b"ordinary-keys\n",
                None,
                std::time::Instant::now(),
            )
            .expect("the keys are accepted");
        kr_worker::testing::take_pending_input(&mut session)
    };
    assert!(
        taken.iter().any(|batch| matches!(
            batch,
            kr_worker::session::InputBatch::Lease { bytes, .. } if bytes == b"ordinary-keys\n"
        )),
        "the keys go to the writer at once: {taken:?}"
    );
    wired.close().await;
}

// --------------------------------------------------------------------------------------------
// KR-REQ-07.78, KR-REQ-07.82: a takeover cancels the reader's incomplete operation, discards the
// old lease's undelivered input and reports it.
// --------------------------------------------------------------------------------------------

/// KR-REQ-07.78: the takeover receipt records pending, known and unknown rather than a zero.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_takeover_cancels_the_readers_wait_and_the_receipt_says_what_it_knows() {
    let mut wired = wired().await;
    let _first = wired.holder();
    let _fence = fenced(&mut wired, 1, 1).await;

    // A second client takes the keys while the reader is fenced.
    let second = AttachmentId::new(kr_ipc::new_uuid());
    {
        let params = terminal(wired.session_id);
        let mut session = wired.runtime.session();
        session
            .attach(&params, params.requested.clone(), second)
            .expect("attaches");
        session
            .acquire_input(second, ConnectionId::new(kr_ipc::new_uuid()), None)
            .expect("takes the keys");
    }
    // The reader is asked to end whatever key wait the previous holder left it in, without losing
    // the edit buffer.
    let cancellation = loop {
        match wired.next().await {
            ToBridge::Request { request, .. } => match *request {
                WorkerRequest::Cancel(cancel) => break cancel,
                _ => continue,
            },
            _ => continue,
        }
    };
    {
        let session = wired.runtime.session();
        let receipt = session
            .fence()
            .expect("a driver")
            .open_receipt()
            .copied()
            .expect("a takeover opened a receipt");
        assert_eq!(
            receipt.reader_discards,
            ReaderDiscards::Pending,
            "the reader has been asked and has not answered"
        );
    }
    wired
        .bridge
        .answer(
            kr_protocol::ids::RequestId::new(0),
            BridgeAnswer::Cancel(
                kr_shell_integration::contract::requests::CancellationReport {
                    sequence: cancellation.sequence,
                    epoch: cancellation.epoch,
                    prompt_generation: cancellation.prompt_generation,
                    reader_revision: cancellation.reader_revision,
                    cancelled: kr_shell_integration::contract::requests::CancelledOperations {
                        partial_escape: true,
                        ..kr_shell_integration::contract::requests::CancelledOperations::NONE
                    },
                    buffer_preserved: true,
                    discarded_bytes: U64::new(3),
                },
            ),
        )
        .await
        .expect("reports");
    let receipt = tokio::time::timeout(SOON, async {
        loop {
            {
                let session = wired.runtime.session();
                let open = session.fence().expect("a driver").open_receipt().copied();
                if open.is_none() {
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        wired.runtime.session().last_takeover_receipt()
    })
    .await
    .expect("the receipt closed");
    let receipt = receipt.expect("a completed receipt");
    assert_eq!(
        receipt.reader_discards,
        ReaderDiscards::Known(U64::new(3)),
        "the reader answered inside the hold"
    );
    wired.close().await;
}

// --------------------------------------------------------------------------------------------
// KR-REQ-07.80: the interrupt bypasses the hold, needs the current epoch and takes no bytes.
// --------------------------------------------------------------------------------------------

/// KR-REQ-07.80, KR-REQ-01.12.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_interrupt_needs_the_current_lease_and_is_not_held_behind_a_reader() {
    let mut wired = wired().await;
    let holder = wired.holder();
    wired
        .bridge
        .send_event(enter(wired.session_id, 1, 1))
        .await
        .expect("enters");
    // An exchange is in flight, so ordinary input is being held. The interrupt is not.
    let epoch = wired.runtime.session().lease().epoch.get();
    {
        let mut session = wired.runtime.session();
        session.interrupt(holder, epoch).expect("interrupts");
        let refused = session
            .interrupt(holder, epoch.saturating_sub(1))
            .expect_err("a stale epoch holds no lease");
        assert_eq!(refused.to_protocol_error().code, ErrorCode::LeaseLost);
        let stranger = AttachmentId::new(kr_ipc::new_uuid());
        let refused = session
            .interrupt(stranger, epoch)
            .expect_err("a caller that does not hold the keys interrupts nothing");
        assert_eq!(refused.to_protocol_error().code, ErrorCode::LeaseLost);
    }
    wired.close().await;
}

// --------------------------------------------------------------------------------------------
// KR-REQ-07.81, KR-REQ-07.82, KR-REQ-01.12: an attributable detach, and a stale one refused.
// --------------------------------------------------------------------------------------------

/// KR-REQ-07.81, KR-REQ-07.82, KR-REQ-01.12.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_empty_prompt_gesture_detaches_the_attachment_its_fence_names() {
    let mut wired = wired().await;
    let holder = wired.holder();
    let fence = fenced(&mut wired, 1, 1).await;
    assert_eq!(fence.originating_attachment, holder);

    wired
        .bridge
        .send_event(BridgeEvent::EofDetach(RootEofDetachParams {
            session_id: wired.session_id,
            fence_id: fence.fence_id,
            prompt_generation: fence.prompt_generation,
            input_epoch: fence.input_epoch,
        }))
        .await
        .expect("submits");
    let detached = loop {
        match wired.next().await {
            ToBridge::EventResult { result, .. } => match *result {
                kr_shell_integration::contract::transport::EventOutcome::Detached(result) => {
                    break result;
                }
                _ => continue,
            },
            _ => continue,
        }
    };
    assert_eq!(detached.detached_attachment, holder);
    assert_eq!(detached.state, FenceState::Unfenced);
    assert!(
        wired
            .runtime
            .session()
            .attachments()
            .iter()
            .all(|summary| summary.attachment_id != holder),
        "the attachment the fence named is gone"
    );
    wired.close().await;
}

/// KR-REQ-07.81: a gesture with no fence behind it is refused, so the bridge consumes it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_gesture_with_a_stale_fence_is_refused_rather_than_becoming_an_end_of_file() {
    let mut wired = wired().await;
    let _holder = wired.holder();
    let fence = fenced(&mut wired, 1, 1).await;
    // The reader moves on, which invalidates the fence.
    wired
        .bridge
        .send_event(BridgeEvent::EditorLeave(RootEditorLeaveParams {
            session_id: wired.session_id,
            prompt_generation: fence.prompt_generation,
            reader_revision: ReaderRevision::new(1),
            reason: kr_protocol::root::EditorLeaveReason::CommandAccepted,
        }))
        .await
        .expect("leaves");
    wired
        .bridge
        .send_event(BridgeEvent::EofDetach(RootEofDetachParams {
            session_id: wired.session_id,
            fence_id: fence.fence_id,
            prompt_generation: fence.prompt_generation,
            input_epoch: fence.input_epoch,
        }))
        .await
        .expect("submits");
    let refusal = loop {
        match wired.next().await {
            ToBridge::EventResult { result, .. } => match *result {
                kr_shell_integration::contract::transport::EventOutcome::Refused(error) => {
                    break error;
                }
                _ => continue,
            },
            _ => continue,
        }
    };
    assert_eq!(refusal.code, ErrorCode::EditorBusy);
    wired.close().await;
}

// --------------------------------------------------------------------------------------------
// A-17: a desktop reading never stands between the fence and the terminal.
// --------------------------------------------------------------------------------------------

/// KR-REQ-07.83: asking whether the desktop has gone costs no conversation with the platform.
///
/// The watch holds the answer and a reading reaches it from outside the session, so a session held
/// while a login facility was answering is not a thing that can happen. This is the shape of the
/// fix: a reading taken back under the lock would make this question as slow as the platform is.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn asking_whether_the_desktop_has_gone_takes_no_reading() {
    let temp = kr_ipc::testing::TempHost::create();
    let mut config = configuration(&temp, ShellMode::Managed);
    config.worker_profile = WorkerProfile::DesktopBound;
    let mut session = Session::open(config).expect("opens the session");
    session.launch().expect("launches the shell");

    // What a reading costs, taken here, on this thread, exactly as the supervision takes it.
    let probing = std::time::Instant::now();
    let _ = kr_worker::desktop::Probe::Session.take();
    let reading = probing.elapsed();

    // What the answer is depends on the host: a machine with no graphical login has already lost
    // the desktop a desktop-bound session was created for. What this is about is the cost.
    let asking = std::time::Instant::now();
    for _ in 0..1_000 {
        let _ = std::hint::black_box(session.desktop_lost());
    }
    let asked = asking.elapsed();
    assert!(
        asked < Duration::from_millis(50),
        "a thousand answers cost {asked:?}, and one reading costs {reading:?}: the answer is a \
         field of the watch rather than a question for the platform"
    );
}

/// KR-REQ-07.83: held input reaches the writer at its own deadline while a desktop reading is
/// outstanding.
///
/// The session is desktop-bound, so its supervision wants a reading; the reading is taken on a
/// blocking thread, and this runtime has one, which this test occupies. The probe is therefore
/// outstanding for the whole of what follows, and what follows is the fence releasing what it held
/// at the deadline A-17 gives it.
///
/// It needs a graphical login for the session to be bound to: a person logged in at the console,
/// as on a macOS workstation and continuous integration's macOS job. Where there is none it fails
/// and says so; elsewhere than macOS it is left out of an ordinary run.
#[test]
#[cfg_attr(
    not(target_os = "macos"),
    ignore = "needs a graphical login for a desktop-bound session to watch; it runs on macOS with a person logged in at the console, and with --ignored on another desktop with one"
)]
fn held_input_reaches_the_writer_while_a_desktop_reading_is_outstanding() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        // One blocking thread, taken below, so the supervision's reading is queued behind it and
        // stays outstanding.
        .max_blocking_threads(1)
        .enable_all()
        .build()
        .expect("a runtime");
    runtime.block_on(async {
        let occupied = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let taken = Arc::clone(&occupied);
        let holding = tokio::task::spawn_blocking(move || {
            taken.store(true, std::sync::atomic::Ordering::SeqCst);
            std::thread::sleep(Duration::from_secs(20));
        });
        while !occupied.load(std::sync::atomic::Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }

        let wired = wired_desktop_bound().await;
        if wired
            .runtime
            .session()
            .desktop_probe(std::time::Instant::now())
            .is_none()
        {
            // A host with no graphical login has nothing for a desktop-bound session to watch, so
            // there is no reading for this test to hold outstanding.
            holding.abort();
            wired.close().await;
            panic!(
                "this host has no graphical login, so a desktop-bound session wants no reading and \
                 this check cannot run here"
            );
        }
        let mut client = LocalClient::connect(&wired.endpoint, LocalClientKind::Cli, build())
            .await
            .expect("connects");
        let holder = holder_over(&mut client, &wired).await;
        let epoch = wired.runtime.session().lease().epoch.get();
        // A reader enters, which starts an exchange this test never answers, so the batch below is
        // held for the machine's own deadline and no longer.
        {
            let mut session = wired.runtime.session();
            let mut driver = session.fence_mut().expect("a driver");
            let _ = driver.bridge_event(
                kr_protocol::ids::RequestId::new(9),
                &enter(wired.session_id, 1, 1),
            );
            drop(driver);
            session
                .write_input(holder, epoch, 0, b"held\n", None, std::time::Instant::now())
                .expect("accepted");
        }
        wired.pass(THE_HOLD);
        let delivered = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if contains(&retained(&wired.runtime.session()), b"held") {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
        assert!(
            delivered.is_ok(),
            "the held input reached the terminal while the desktop reading was still outstanding"
        );
        assert!(
            !holding.is_finished(),
            "the only blocking thread is still occupied, so the reading had not been taken"
        );
        holding.abort();
        wired.close().await;
    });
}

/// A managed session bound to this host's desktop, with its bridge registered.
async fn wired_desktop_bound() -> Wired {
    wired_built(
        ShellMode::Managed,
        true,
        Bridging::on_a_clock_of_its_own(),
        |config| {
            // Desktop-bound, so its watch wants a reading of its own rather than reporting none.
            config.worker_profile = WorkerProfile::DesktopBound;
        },
    )
    .await
}

// --------------------------------------------------------------------------------------------
// KR-REQ-07.83: a login manager that never answers, on a host with no graphical login (Linux), and
// a launchd that never answers a graphical login's question (macOS).
// --------------------------------------------------------------------------------------------

/// The variable that tells a case it is the one running in a process of its own, and names where
/// the login manager it was started with keeps its record.
#[cfg(any(target_os = "linux", target_os = "macos"))]
const OWN_LOGIN_MANAGER: &str = "KR_CASE_LOGIN_MANAGER";

/// A login manager that fails the way one that cannot be reached does the first time it is asked,
/// which is when the session opens, and never answers again. It records the process that is
/// waiting, so the case knows a reading is outstanding and can tell when that process is gone.
#[cfg(any(target_os = "linux", target_os = "macos"))]
const UNANSWERING_LOGIN_MANAGER: &str = r#"#!/bin/sh
here=$(dirname "$0")
if mkdir "$here/asked-once" 2>/dev/null; then
    echo "Failed to connect to bus: No such file or directory" >&2
    exit 1
fi
echo $$ > "$here/waiting.tmp"
mv "$here/waiting.tmp" "$here/waiting"
exec sleep 3600
"#;

/// A login manager with a graphical session, led by the process that started the case.
#[cfg(target_os = "linux")]
const ANSWERING_LOGIN_MANAGER: &str = r#"#!/bin/sh
printf '%s\n' "Type=x11" "Class=user" "State=active" "Remote=no" "LockedHint=no" "Active=yes" \
    "Leader=$KR_CASE_LEADER" "Desktop=test" "Name=tester"
"#;

/// A login manager that has no such session, which is what a logout leaves.
#[cfg(target_os = "linux")]
const LOGGED_OUT_LOGIN_MANAGER: &str = r#"#!/bin/sh
echo "Failed to get session: No such session" >&2
exit 1
"#;

/// The name the login manager's program is planted under: the one this platform's reading asks.
#[cfg(any(target_os = "linux", target_os = "macos"))]
const PLANTED_LOGIN_MANAGER: &str = if cfg!(target_os = "macos") {
    "launchctl"
} else {
    "loginctl"
};

/// Runs the named case again in a process of its own, whose search path holds a login manager that
/// behaves as `script` says, and returns where that program keeps its record when this is that
/// process.
///
/// The platform reading finds its command by name on the process's own search path (macOS names it
/// by its absolute path, and the case then tells the reading to run the planted program in its
/// place), and a test cannot change either in place: both are shared with every other case running
/// in this binary. So the case is started again, with only what it needs, and the outer call checks
/// that the inner one ran and passed. In the outer process this returns nothing and the case ends
/// there.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn in_a_process_with_this_login_manager(case: &str, script: &str) -> Option<std::path::PathBuf> {
    if let Some(directory) = std::env::var_os(OWN_LOGIN_MANAGER) {
        return Some(directory.into());
    }
    let home = tempfile::tempdir().expect("a directory on the internal disk");
    let bin = home.path().join("bin");
    std::fs::create_dir(&bin).expect("a directory for the program");
    let source = home.path().join("login-manager.source");
    std::fs::write(&source, script).expect("the program's text");
    kr_ipc::testing::place_program(&source, &bin.join(PLANTED_LOGIN_MANAGER));
    // Its output goes to files, so that a case that has stopped can be read after it is ended.
    let stdout = home.path().join("case.stdout");
    let stderr = home.path().join("case.stderr");
    let mut case_process =
        std::process::Command::new(std::env::current_exe().expect("this test binary"))
            .args(["--exact", case, "--nocapture", "--test-threads=1"])
            .env(OWN_LOGIN_MANAGER, &bin)
            .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
            .env("XDG_SESSION_ID", "42")
            .env("KR_CASE_LEADER", std::process::id().to_string())
            .stdout(std::fs::File::create(&stdout).expect("a file for the case's output"))
            .stderr(std::fs::File::create(&stderr).expect("a file for the case's errors"))
            .spawn()
            .expect("starts the case in a process of its own");
    // The case ends when it is done. A case whose launch hold waited for the reading it was to be
    // shown not to wait for would not end for as long as the reading is given, which is an hour, so
    // the wait is bounded by a liveness deadline and a case that outlasts it is stopped and failed.
    // The case's own fixed bounds, taken one after another, come to less than this, so on a slow
    // machine it is one of them that fails the case, with what it was waiting for. The waits that
    // look through the frames the reader sends for one kind have no bound of their own beyond each
    // receive, so this can still end a case that is only very slow.
    let deadline = std::time::Instant::now() + Duration::from_secs(300);
    let ended = loop {
        match case_process.try_wait().expect("the case can be waited for") {
            Some(status) => break Some(status),
            None if std::time::Instant::now() >= deadline => break None,
            None => std::thread::sleep(Duration::from_millis(50)),
        }
    };
    if ended.is_none() {
        let _ = case_process.kill();
        let _ = case_process.wait();
    }
    // A reading the case left outstanding is a process this test started, and it is stopped here
    // whatever became of the case. It is only ever the recorded one, and only while it is still
    // the program that was waiting.
    if let Some(waiting) = waiting_reading(&bin)
        && is_the_waiting_sleep(waiting)
    {
        let _ = std::process::Command::new("kill")
            .args(["-KILL", &waiting.to_string()])
            .status();
    }
    let said = format!(
        "{}{}",
        String::from_utf8_lossy(&std::fs::read(&stdout).unwrap_or_default()),
        String::from_utf8_lossy(&std::fs::read(&stderr).unwrap_or_default())
    );
    assert!(
        ended.is_some(),
        "the case, run in a process of its own, did not end within its liveness deadline:\n{said}"
    );
    assert!(
        ended.is_some_and(|status| status.success()) && said.contains("test result: ok. 1 passed"),
        "the case, run in a process of its own, did not pass:\n{said}"
    );
    None
}

/// Returns the process the unanswering login manager recorded as waiting, once it has.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn waiting_reading(record: &std::path::Path) -> Option<u32> {
    std::fs::read_to_string(record.join("waiting"))
        .ok()?
        .trim()
        .parse()
        .ok()
}

/// Returns whether a process is still in the process table, which one that has ended and not been
/// reaped is.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn still_there(pid: u32) -> bool {
    if cfg!(target_os = "linux") {
        return std::path::Path::new(&format!("/proc/{pid}")).exists();
    }
    std::process::Command::new("/bin/ps")
        .args(["-p", &pid.to_string(), "-o", "pid="])
        .output()
        .is_ok_and(|listed| !listed.stdout.is_empty())
}

/// Returns whether a process is the `sleep` the unanswering login manager became, which is the
/// only thing this suite stops by number.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn is_the_waiting_sleep(pid: u32) -> bool {
    if cfg!(target_os = "linux") {
        return std::fs::read(format!("/proc/{pid}/cmdline"))
            .is_ok_and(|command| command.starts_with(b"sleep"));
    }
    std::process::Command::new("/bin/ps")
        .args(["-p", &pid.to_string(), "-o", "comm="])
        .output()
        .is_ok_and(|listed| {
            String::from_utf8_lossy(&listed.stdout)
                .trim()
                .ends_with("sleep")
        })
}

/// KR-REQ-07.83: a reading the platform never answers leaves the launch hold on its own deadline,
/// and ends with its command killed and reaped and the session not lost.
///
/// The session is desktop-bound on a host with no graphical login, and its login manager is a
/// program that never answers once the session has opened. The supervision's first reading
/// therefore stays outstanding for as long as the platform command is given, which the case
/// decides: it gives the command an hour, and lets the reading end by the deadline the product
/// ships with when it has seen what it came for. Left to that deadline from the start, a machine
/// slow enough to take longer than it over the case's own steps would end the reading before the
/// keys were released, and the case would show nothing. A launch reserves the
/// fence, the keys typed while it is in flight are held, and the machine's clock reaches the
/// hold's deadline: the reader is told the transaction is revoked, the held keys reach the
/// terminal in the order they were typed, and the reader, which installs nothing, refuses the
/// launch as `EDITOR_BUSY`. All of that happens while the reading is still outstanding. Later the
/// command the reading started is gone from the process table, which is what reaping it means,
/// and the reading, folded in as an answer that establishes nothing, has not closed the session.
/// A reading taken under the session's lock keeps the session from being built at all, so the
/// session is built on a task of its own and the case fails, on an assertion, when it is not built
/// within its bound.
///
/// On macOS the login manager is `launchctl`, which the platform reading runs by its absolute path,
/// and a person is logged in at the console of the machine that runs the case. The case tells the
/// reading to run the planted program in its place, so the question the host puts to launchd is
/// the one that never answers, and nothing of the real launchd or the real login is consulted. The
/// product's own deadline, command, kill and reap are what run.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_launch_hold_ends_on_its_own_deadline_while_the_login_manager_never_answers() {
    let Some(record) = in_a_process_with_this_login_manager(
        "a_launch_hold_ends_on_its_own_deadline_while_the_login_manager_never_answers",
        UNANSWERING_LOGIN_MANAGER,
    ) else {
        return;
    };
    // This process is the case's own, so the deadline it moves is no other case's. The reading
    // below is outstanding until the case ends it. A case that fails ends it too: the runtime
    // waits for the reading before the process can end, so a panic gives the command no time.
    kr_worker::desktop::platform::set_probe_deadline(Some(Duration::from_secs(60 * 60)));
    // The reading runs the planted program, by name on the search path where this platform has the
    // reading named that way, and by this where it has an absolute path.
    kr_worker::desktop::platform::set_probe_program(Some(&record.join(PLANTED_LOGIN_MANAGER)));
    let ordinary_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |panic| {
        kr_worker::desktop::platform::set_probe_deadline(Some(Duration::ZERO));
        ordinary_hook(panic);
    }));
    let clock = Arc::new(kr_transport::clock::ManualClock::new());
    // The session is built on a task of its own, so that a session that cannot be built while the
    // platform's reading is outstanding fails here: the session's lock is what every request, key
    // and clock step the worker takes goes through, and a reading taken under it would keep all of
    // them waiting for as long as the platform command is given.
    let building = tokio::spawn(wired_built(
        ShellMode::Managed,
        true,
        Bridging {
            clock: Arc::clone(&clock),
            ..Bridging::on_a_clock_of_its_own()
        },
        |config| config.worker_profile = WorkerProfile::DesktopBound,
    ));
    let built = tokio::time::timeout(Duration::from_secs(60), building).await;
    assert!(
        built.is_ok(),
        "the session was not built while the platform's reading was outstanding, so nothing could \
         end the launch hold on its own deadline"
    );
    let mut wired = built.expect("built in time").expect("the session is built");

    // The reading is outstanding when the login manager has been asked a second time and is
    // waiting: the first question was the session's own, when it opened.
    let waiting = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            if let Some(waiting) = waiting_reading(&record) {
                return waiting;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the supervision asked the platform for its first reading");

    let mut client = LocalClient::connect(&wired.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    let holder = holder_over(&mut client, &wired).await;
    let _ = fenced_with(&mut wired, holder, None).await;
    let params = ShellLaunchParams {
        session_id: wired.session_id,
        command: LaunchCommand::QuotedCommand("kr-launched-command".to_owned()),
        expected_prompt_generation: PromptGeneration::new(1),
        expected_buffer_revision: EditorBufferRevision::new(1),
        after_input: None,
    };
    let target = wired.target();
    let calling = tokio::spawn(async move {
        client
            .mutate(
                Method::ShellLaunch,
                ActionId::new(kr_ipc::new_uuid()),
                target,
                &params,
            )
            .await
    });
    let request = loop {
        match wired.next().await {
            ToBridge::Request { request, .. } => match *request {
                WorkerRequest::Launch(request) => break request,
                _ => continue,
            },
            _ => continue,
        }
    };
    tokio::time::timeout(SOON, async {
        while wired.runtime.session().fence().expect("a driver").state()
            != FenceState::LaunchReserved
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the launch reserved the fence");
    type_keys(&wired, holder, 0, b"first\n");
    type_keys(&wired, holder, 1, b"second\n");
    assert_eq!(
        wired
            .runtime
            .session()
            .fence()
            .expect("a driver")
            .held()
            .len(),
        2,
        "the machine holds what arrives while the launch is in flight"
    );
    assert!(
        !echoed_now(&wired.runtime, b"first"),
        "and nothing has reached the terminal"
    );

    // The hold's deadline is reached on the machine's own clock. Nothing but this and the reader's
    // own frames can end it, and the reading has not ended.
    wired.pass(THE_HOLD);
    echoed(&wired.runtime, b"second").await;
    assert!(
        still_there(waiting),
        "the reading had ended before the held keys were released, so this case did not show \
         that the release does not wait for it"
    );
    let seen = retained(&wired.runtime.session());
    assert!(
        position(&seen, b"first").expect("the first batch")
            < position(&seen, b"second").expect("the second batch"),
        "released in the order they were typed"
    );
    let revoked = loop {
        match wired.next().await {
            ToBridge::LaunchRevoked { transaction, .. } => break transaction,
            _ => continue,
        }
    };
    assert_eq!(revoked, request.transaction, "the reader was told to stop");
    wired
        .bridge
        .answer(
            kr_protocol::ids::RequestId::new(0),
            BridgeAnswer::Launch(LaunchDecision::Rejected(LaunchRejection {
                transaction: request.transaction,
                reason: LaunchRejectionReason::Revoked,
                fence_id: request.fence_id,
                prompt_generation: PromptGeneration::new(1),
                buffer_revision: EditorBufferRevision::new(1),
            })),
        )
        .await
        .expect("answers");
    let refused = tokio::time::timeout(SOON, calling)
        .await
        .expect("the caller was answered")
        .expect("joins")
        .expect("reaches the worker")
        .expect_err("the reader installed nothing");
    assert_eq!(refused.code, ErrorCode::EditorBusy, "{refused}");
    assert!(
        !contains(&retained(&wired.runtime.session()), b"kr-launched-command"),
        "and the command never went into the terminal"
    );
    assert!(wired.runtime.session().late_installations().is_empty());

    // The reading's own deadline ends it, now that the case has seen what it came for and the
    // product's deadline is the one in force again: the command is killed and reaped, so its
    // process is not in the table at all.
    kr_worker::desktop::platform::set_probe_deadline(None);
    tokio::time::timeout(Duration::from_secs(60), async {
        while still_there(waiting) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the platform command was killed and reaped");
    // The session has been given what the reading found, which is nothing: the supervision does
    // not ask again until the slower cadence says so.
    tokio::time::timeout(Duration::from_secs(30), async {
        while wired
            .runtime
            .session()
            .desktop_probe(std::time::Instant::now())
            .is_some()
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the reading was folded into the watch");
    {
        let session = wired.runtime.session();
        assert!(
            !session.desktop_lost(),
            "a reading the platform never answered is not a desktop that ended"
        );
        assert!(session.closure().is_none(), "and the session is still open");
    }
    wired.close().await;
}

/// The control for the case above: a login manager that answers reads as present, and the session
/// is bound to the login it names and is not lost.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_answering_login_manager_reads_as_present_and_binds_the_session() {
    let Some(_record) = in_a_process_with_this_login_manager(
        "an_answering_login_manager_reads_as_present_and_binds_the_session",
        ANSWERING_LOGIN_MANAGER,
    ) else {
        return;
    };
    let wired = wired_desktop_bound().await;
    {
        let session = wired.runtime.session();
        let bound = session
            .summary()
            .desktop
            .desktop_session_id
            .as_ref()
            .map(|name| name.as_str().to_owned())
            .expect("the session is bound to the login the manager described");
        assert!(bound.contains(":session=42:"), "{bound}");
        assert!(!session.desktop_lost());
    }
    wired.close().await;
}

/// The other control: a login manager that has no such session is a desktop that ended, and this
/// same wiring closes the session for it, so the case above cannot pass by never being able to.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_login_manager_with_no_such_session_ends_a_desktop_bound_session() {
    let Some(_record) = in_a_process_with_this_login_manager(
        "a_login_manager_with_no_such_session_ends_a_desktop_bound_session",
        LOGGED_OUT_LOGIN_MANAGER,
    ) else {
        return;
    };
    let wired = wired_desktop_bound().await;
    let record = tokio::time::timeout(Duration::from_secs(30), wired.runtime.wait_closed())
        .await
        .expect("the session closes when its login is gone");
    assert_eq!(record.reason, ClosureReason::DesktopLost);
    wired._bridge_task.abort();
    wired._serving.abort();
}

// --------------------------------------------------------------------------------------------
// KR-REQ-07.22, KR-REQ-07.24: a bridge that closes only the side it reads from.
// --------------------------------------------------------------------------------------------

/// KR-REQ-07.22, KR-REQ-07.24: the loss is reported when the peer half-closes the connection.
///
/// A peer can close the side it reads from and leave the side it writes to open. The worker's
/// writes then fail while its read waits for a frame that is never coming, and nothing else would
/// report the loss. The condition is produced here rather than described: the bridge reaches the
/// worker through a relay of this test's own, which forwards bytes in both directions and, when
/// the test says so, shuts down the side it reads the worker's frames on. The relay's other
/// direction goes on running, so what ends the worker's read is its writer rather than an ordinary
/// end of the peer's stream.
///
/// Linux, because that is where a write to a socket whose peer has shut down reading is reported
/// to the writer. The same worker code answers a write that fails for any other reason the same
/// way, and two tests in `crates/kr-worker/src/fence/bridge.rs` pin that on every platform.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_peer_that_closes_only_what_it_reads_from_is_reported_as_a_lost_bridge() {
    use std::os::fd::AsFd as _;

    let temp = kr_ipc::testing::TempHost::create();
    let environment = temp.environment();
    let config = configuration(&temp, ShellMode::Managed);
    let session_id = config.session_id;
    let process = kr_ipc::identity::current_process_start_identity().expect("a process identity");
    let host_endpoint = HostEndpoint::open_for_session(
        environment.runtime_root(),
        environment.runtime_dir(),
        session_id,
    )
    .expect("binds the bridge");
    let worker_address = host_endpoint.address().clone();
    let secret = host_endpoint.secret().clone();

    let mut session = Session::open(config).expect("opens the session");
    session.launch().expect("launches the shell");
    session.install_fence(FenceDriver::new(
        session_id,
        LeaseView::unheld(InputLeaseEpoch::new(0)),
        Arc::new(SystemContinuousClock::new()),
    ));
    let runtime = Arc::new(
        SessionRuntime::start(
            session,
            std::sync::Arc::new(kr_ipc::clock::SystemSharedClock),
        )
        .expect("starts the runtime"),
    );
    let bridge_task = tokio::spawn(
        kr_worker::fence::bridge::BridgeServer::new(
            Arc::clone(&runtime),
            host_endpoint,
            WorkerExpectation {
                session_id,
                root_process: process.clone(),
                supported_editor_abis: vec!["zle-5.9".to_owned()],
                supported_integration_versions: vec!["1".to_owned()],
                launched_package: None,
                already_registered: false,
                gesture: EofGesture::default(),
            },
        )
        .serve(),
    );

    // The relay sits between the bridge and the worker, in the same owner-only runtime directory.
    // It parses nothing: what reaches the worker is exactly what the bridge sent.
    let relay_path = environment.runtime_dir().join("relay");
    let relay = tokio::net::UnixListener::bind(&relay_path).expect("binds the relay");
    let (half_close, halved) = tokio::sync::oneshot::channel::<()>();
    let worker_path = worker_address.path.clone();
    let relaying = tokio::spawn(async move {
        let (inbound, _peer) = relay.accept().await.expect("the bridge connects");
        let outbound = tokio::net::UnixStream::connect(&worker_path)
            .await
            .expect("the relay reaches the worker");
        let inbound = Arc::new(inbound);
        let outbound = Arc::new(outbound);
        // Both directions are copied byte for byte. Nothing here parses a frame: what reaches the
        // worker is exactly what the bridge sent, and the other way round.
        let forward = copy(Arc::clone(&inbound), Arc::clone(&outbound));
        let back = copy(Arc::clone(&outbound), Arc::clone(&inbound));
        let shut = {
            let outbound = Arc::clone(&outbound);
            async move {
                if halved.await.is_ok() {
                    // The half-close: the relay stops reading what the worker writes and keeps
                    // its own write side open. This is the condition, produced on a real socket.
                    // A duplicate of the descriptor shuts down the socket both name.
                    if let Ok(duplicate) = outbound.as_fd().try_clone_to_owned() {
                        let socket = std::os::unix::net::UnixStream::from(duplicate);
                        let _ = socket.shutdown(std::net::Shutdown::Read);
                    }
                }
                std::future::pending::<()>().await;
            }
        };
        // The forward direction outlives the back one. A half-close makes the relay's own read of
        // the worker end, and a relay that stopped there would close the whole connection, which
        // the worker's read would notice by itself: the assertion below would then pass for a
        // reason that is not the one it is about.
        tokio::spawn(back);
        tokio::select! {
            () = forward => {}
            () = shut => {}
        }
    });

    // The bridge registers through the relay. Its proof is taken over the endpoint the worker
    // owns, which is what the worker rebuilds the transcript from; the path it dials is the
    // relay's.
    let hello = qualified_hello(&reference(), session_id, &worker_address, process, &secret)
        .expect("a hello");
    let relay_address = kr_shell_integration::contract::transport::BridgeEndpoint::unix(
        relay_path.display().to_string(),
    );
    let (mut bridge, outcome) =
        tokio::time::timeout(SOON, ScriptedBridge::connect(&relay_address, &hello))
            .await
            .expect("the worker answered")
            .expect("connects");
    assert!(
        matches!(outcome, HandshakeOutcome::Accepted(_)),
        "a qualified root shell registers through the relay: {outcome:?}"
    );
    bridge
        .send_event(BridgeEvent::HooksActivated(HooksActivated {
            session_id,
            prompt_generation: PromptGeneration::new(1),
            modules: Vec::new(),
        }))
        .await
        .expect("reports");
    tokio::time::timeout(SOON, async {
        loop {
            if wired_ready(&runtime) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the integration qualified");

    // Now the peer closes only what it reads from. The worker goes on being told things, so it
    // goes on answering, and its answers are what find the closed half.
    half_close.send(()).expect("the relay is listening");
    let lost = tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            if !wired_ready(&runtime) {
                return;
            }
            let _ = bridge.send_event(idle(session_id, 1, 1)).await;
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await;
    assert!(
        lost.is_ok(),
        "a peer that closed the side it reads from is reported as a lost bridge rather than \
         leaving the read waiting for a frame that is never coming"
    );

    runtime.close(ClosureReason::CloseRequested).1.release();
    let _ = tokio::time::timeout(Duration::from_secs(30), runtime.wait_closed()).await;
    relaying.abort();
    bridge_task.abort();
}

/// Copies every byte one socket receives into another, until either end stops.
#[cfg(target_os = "linux")]
async fn copy(from: Arc<tokio::net::UnixStream>, to: Arc<tokio::net::UnixStream>) {
    let mut buffer = vec![0_u8; 8 * 1024];
    loop {
        if from.readable().await.is_err() {
            return;
        }
        let read = match from.try_read(&mut buffer) {
            Ok(0) => return,
            Ok(read) => read,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => continue,
            Err(_) => return,
        };
        let mut written = 0;
        while written < read {
            if to.writable().await.is_err() {
                return;
            }
            match to.try_write(&buffer[written..read]) {
                Ok(0) => return,
                Ok(sent) => written += sent,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(_) => return,
            }
        }
    }
}

/// Returns whether this session's integration is registered and reporting ready.
#[cfg(target_os = "linux")]
fn wired_ready(runtime: &Arc<SessionRuntime>) -> bool {
    runtime
        .session()
        .fence()
        .is_some_and(|driver| driver.phase().reports_ready())
}

// --------------------------------------------------------------------------------------------
// KR-REQ-07.16, KR-REQ-07.17, KR-REQ-07.44: a real qualified package, launched by this host.
// --------------------------------------------------------------------------------------------

/// KR-REQ-07.16, KR-REQ-07.17, KR-REQ-07.44.
///
/// Everything this test touches is on the internal disk: the package is the installed build, and
/// the session's home, runtime directory, endpoint and working directory are all under the
/// platform temporary directory. Nothing a launched process opens is in the workspace.
///
/// It needs a built package, which only a run that built one has, so an ordinary run leaves it
/// out; see [`package_root`].
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the built shell packages that KR_SHELL_PACKAGES names; it runs with --ignored in a run that has built them, as the build box's verification does"]
async fn a_real_qualified_package_registers_and_qualifies_on_this_hosts_endpoint() {
    let package = installed_package();
    let shell = RealShell::start(
        &package,
        kr_protocol::session::LaunchProfile::default(),
        Vec::new(),
        None,
    )
    .await;
    assert_eq!(
        shell.qualified,
        Some(package.kind()),
        "the session's registered root integration is the package this host launched"
    );
    assert_eq!(
        shell.runtime.session().config().shell.program,
        package.executable().display().to_string(),
        "and the executable it launched is the package's own binary"
    );
    shell.close().await;
}

/// The question a startup file asks, in the shell's own words for reading a line, before the
/// package's entry: the shell prints what it read put together from two pieces, so its own echo of
/// the answer cannot make the marker appear.
#[cfg(unix)]
fn startup_question(kind: ShellKind) -> &'static str {
    match kind {
        ShellKind::Zsh => {
            "kr_answer=\nvared -p 'ASK> ' kr_answer\nprint -r -- \"kr-answer-<${kr_answer}>\"\n"
        }
        ShellKind::Bash => {
            "read -r -p 'ASK> ' kr_answer\nprintf 'kr-answer-<%s>\\n' \"$kr_answer\"\n"
        }
        ShellKind::Fish => "read -P 'ASK> ' kr_answer\nprintf 'kr-answer-<%s>\\n' $kr_answer\n",
        ShellKind::PowerShell => {
            "$kr_answer = Read-Host 'ASK>'\nWrite-Host \"kr-answer-<$kr_answer>\"\n"
        }
    }
}

/// The shells whose packages a startup prompt is put to.
#[cfg(unix)]
const STARTUP_PROMPT_SHELLS: [ShellKind; 4] = [
    ShellKind::Zsh,
    ShellKind::Bash,
    ShellKind::Fish,
    ShellKind::PowerShell,
];

/// KR-REQ-07.23: a startup prompt takes its answer through the worker while the session is
/// authenticated, and the session is ready, and a launch is possible, only after the profile that
/// asked has finished.
///
/// The person's startup asks before the package's entry has run, in a real qualified package
/// launched by a real worker session, for each of the four shells section 7 packages: Zsh and Bash
/// with their built shells, Fish with its built shell, whose entry waits for the first prompt, and
/// PowerShell with the qualified host, whose profile asks with `Read-Host` between the entry that
/// opens the bridge and the entry that goes live after the profile. The worker takes the
/// keystrokes because the bridge is authenticated: a session that refused input until it was ready
/// would leave the profile asking a question nobody could answer.
///
/// What the phase says is read from the worker's own driver for the session, which `shell.launch`
/// consults, and the create's own wait (`await_qualification`, the one a managed create is answered
/// from) is asked of the runtime: this suite starts no service on it, so the launch refusal itself
/// is the case keyed to that method.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the built shell packages that KR_SHELL_PACKAGES names; it runs with --ignored in a run that has built them, as the build box's verification does"]
async fn a_startup_prompt_takes_its_answer_through_the_worker_and_the_session_is_ready_after_the_profile()
 {
    for kind in STARTUP_PROMPT_SHELLS {
        let package = installed_package_of(kind);
        let shell = RealShell::start_with_profile(
            &package,
            kr_protocol::session::LaunchProfile::default(),
            Vec::new(),
            None,
            startup_question(kind),
            false,
        )
        .await;
        shell.produced(b"ASK>", 1).await;
        {
            let session = shell.runtime.session();
            let driver = session.fence().expect("a driver");
            let phase = driver.phase();
            assert!(
                phase.accepts_external_input(),
                "{kind:?}: the bridge is authenticated before the profile asks, so its answer is taken"
            );
            assert!(
                !phase.reports_ready(),
                "{kind:?}: the profile has not finished"
            );
            assert!(!phase.permits_launch(), "{kind:?}");
        }
        // The wait a managed create answers from, asked once with no time to wait: a session whose
        // profile is still asking is not an answer to a create.
        let pending = shell
            .runtime
            .await_qualification(Duration::ZERO)
            .await
            .expect_err("the create is not answered while the profile asks");
        assert_eq!(
            pending.code,
            ErrorCode::ShellIntegrationUnsupported,
            "{kind:?}"
        );
        // The answer is the create's wait running out and not the session's end.
        assert_eq!(
            shell.runtime.state(),
            kr_protocol::session::SessionState::Live,
            "{kind:?}"
        );

        let mut keys = shell.keys();
        keys.type_line(&shell, "the-answer");
        shell.produced(b"kr-answer-<the-answer>", 1).await;
        // The profile has finished, so the entry's activation is what qualifies the session, and
        // the create is answered.
        shell
            .runtime
            .await_qualification(Duration::from_secs(30))
            .await
            .unwrap_or_else(|error| {
                panic!(
                    "{kind:?}: the create was not answered after the profile finished: {error:?}"
                )
            });
        {
            let session = shell.runtime.session();
            let driver = session.fence().expect("a driver");
            let phase = driver.phase();
            assert!(phase.reports_ready(), "{kind:?}");
            assert!(phase.permits_launch(), "{kind:?}");
        }
        shell.close().await;
    }
}

/// The control for the case above: a profile nobody answers leaves the session authenticated and
/// not ready, and the session still closes when asked.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the built shell packages that KR_SHELL_PACKAGES names; it runs with --ignored in a run that has built them, as the build box's verification does"]
async fn a_startup_prompt_nobody_answers_leaves_the_session_not_ready_and_it_still_closes() {
    for kind in STARTUP_PROMPT_SHELLS {
        let package = installed_package_of(kind);
        let shell = RealShell::start_with_profile(
            &package,
            kr_protocol::session::LaunchProfile::default(),
            Vec::new(),
            None,
            startup_question(kind),
            false,
        )
        .await;
        shell.produced(b"ASK>", 1).await;
        {
            let session = shell.runtime.session();
            let driver = session.fence().expect("a driver");
            let phase = driver.phase();
            assert!(phase.accepts_external_input(), "{kind:?}");
            assert!(
                !phase.reports_ready(),
                "{kind:?}: a profile that is still waiting for its answer is not a ready session"
            );
            assert!(!phase.permits_launch(), "{kind:?}");
        }
        let pending = shell
            .runtime
            .await_qualification(Duration::ZERO)
            .await
            .expect_err("the create is not answered while the profile asks");
        assert_eq!(
            pending.code,
            ErrorCode::ShellIntegrationUnsupported,
            "{kind:?}"
        );
        // The answer is the create's wait running out and not the session's end.
        assert_eq!(
            shell.runtime.state(),
            kr_protocol::session::SessionState::Live,
            "{kind:?}"
        );
        assert!(
            shell.close().await,
            "{kind:?}: the session waiting for its profile did not close within its bound"
        );
    }
}

/// A real qualified package launched as this host's root shell, registered and qualified on the
/// host's own endpoint.
struct RealShell {
    /// The shell's home, which is also the directory it starts in, kept for as long as it runs.
    _home: tempfile::TempDir,
    runtime: Arc<SessionRuntime>,
    bridge_task: tokio::task::JoinHandle<()>,
    /// The shell of the package this session launched, which is what its keyboard and startup file
    /// are chosen by.
    #[cfg(unix)]
    kind: ShellKind,
    /// The shell the session qualified as, once it has: not yet while a profile is still asking.
    qualified: Option<ShellKind>,
    // Declared last: the directory is removed after every field above has let go of its files.
    _temp: kr_ipc::testing::TempHost,
}

impl RealShell {
    /// Launches `package` with the package's guarded entry in the startup file the person would
    /// have, and waits until the entry has reported the hooks live after the startup files, which
    /// is what qualifies the session.
    ///
    /// The bridge server keeps each published fence from its writer as `fence_hold` says, when
    /// there is one.
    async fn start(
        package: &kr_shell_integration::host::package::ShellPackage,
        launch_profile: kr_protocol::session::LaunchProfile,
        extra: Vec<(String, String)>,
        fence_hold: Option<FenceHold>,
    ) -> Self {
        Self::start_with_profile(package, launch_profile, extra, fence_hold, "", true).await
    }

    /// Launches `package` as [`Self::start`] does, with `after_configuration` running in the
    /// person's startup file before the package's entry, and returns at once when `wait_ready` is
    /// false rather than after the entry has qualified the session.
    ///
    /// A session that is not waited for is one whose profile may be waiting for something, which
    /// is what a startup prompt is: the caller decides what to do about it and when.
    async fn start_with_profile(
        package: &kr_shell_integration::host::package::ShellPackage,
        launch_profile: kr_protocol::session::LaunchProfile,
        extra: Vec<(String, String)>,
        fence_hold: Option<FenceHold>,
        after_configuration: &str,
        wait_ready: bool,
    ) -> Self {
        let temp = kr_ipc::testing::TempHost::create();
        let environment = temp.environment();
        // The shell's own home, on the internal disk, with the package's guarded entry in the
        // startup file the person would have. The entry is what activates the integration after the
        // user's own configuration has run, which is the ordering section 7 requires.
        let home = tempfile::Builder::new()
            .prefix("kr-package-home-")
            .tempdir()
            .expect("a home directory on the internal disk");
        let entry =
            std::fs::read_to_string(package.startup_entry()).expect("the package's own entry");
        if package.kind() == ShellKind::Fish {
            // Files under `conf.d` run before the person's own `config.fish`, which is why the
            // entry waits for the first prompt before it activates anything. A bare assignment is
            // not fish, and a startup file with one would run nothing after it.
            let configuration = home.path().join(".config").join("fish");
            std::fs::create_dir_all(configuration.join("conf.d"))
                .expect("a configuration directory");
            std::fs::write(
                configuration.join("config.fish"),
                format!("set -g KR_TEST_USER_CONFIGURATION 1\n\n{after_configuration}"),
            )
            .expect("the startup file");
            std::fs::write(
                configuration.join("conf.d").join("kr-kalareach.fish"),
                entry,
            )
            .expect("the startup entry");
        } else if package.kind() == ShellKind::PowerShell {
            // The entries go in as `kr shell install` puts them: the one that opens the bridge is
            // the first thing in the profile every host reads, and the one that goes live after
            // the person's own profile is the last thing in the profile this host reads. What the
            // person's profile asks for sits between them.
            let configuration = home.path().join(".config").join("powershell");
            std::fs::create_dir_all(&configuration).expect("a configuration directory");
            let all_hosts = configuration.join("profile.ps1");
            let current_host = configuration.join("Microsoft.PowerShell_profile.ps1");
            std::fs::write(&all_hosts, "").expect("the startup file");
            std::fs::write(
                &current_host,
                format!(
                    "$global:KR_TEST_USER_CONFIGURATION = 1\nSet-PSReadLineOption -HistorySaveStyle \
                     SaveNothing\n\n{after_configuration}"
                ),
            )
            .expect("the startup file");
            // The installation's own record keeps its locks, beside the home and not in it.
            let state = temp.root().join("install-state");
            let record =
                kr_shell_integration::host::startup::EntryRecord::in_state_directory(&state);
            for target in kr_shell_integration::host::startup::powershell_targets(
                &kr_shell_integration::host::startup::PowerShell::of_package(package),
                all_hosts,
                current_host,
            ) {
                let body = kr_shell_integration::host::startup::entry(
                    &target,
                    &package.startup_entry(),
                    false,
                )
                .expect("the package's entry is text");
                kr_shell_integration::host::startup::install(
                    &target.path,
                    &body,
                    &target.placement,
                    &record,
                )
                .expect("the entry goes into the profile");
            }
        } else {
            let startup = match package.kind() {
                ShellKind::Zsh => home.path().join(".zshrc"),
                _ => home.path().join(".bashrc"),
            };
            std::fs::write(
                &startup,
                format!("HISTFILE=\nKR_TEST_USER_CONFIGURATION=1\n\n{after_configuration}{entry}"),
            )
            .expect("the startup file");
        }

        let mut config = configuration(&temp, ShellMode::Managed);
        let session_id = config.session_id;
        let host_endpoint = HostEndpoint::open_for_session(
            environment.runtime_root(),
            environment.runtime_dir(),
            session_id,
        )
        .expect("binds the bridge");
        let address = host_endpoint.address().clone();
        let bootstrap = host_endpoint.bootstrap();

        config.journal_path = Some(environment.journal_database(session_id));
        config.spool_directory = Some(environment.session_spool(session_id));
        config.launch_profile = launch_profile;
        let mut variables = vec![
            ("TERM".to_owned(), "xterm-256color".to_owned()),
            ("LANG".to_owned(), "C".to_owned()),
            ("HOME".to_owned(), home.path().display().to_string()),
            ("ZDOTDIR".to_owned(), home.path().display().to_string()),
            (
                kr_worker::environment::SESSION_VARIABLE.to_owned(),
                session_id.to_string(),
            ),
        ];
        if package.kind() == ShellKind::PowerShell {
            variables.push((
                "XDG_CONFIG_HOME".to_owned(),
                home.path().join(".config").display().to_string(),
            ));
        }
        variables.extend(extra);
        variables.extend(
            bootstrap
                .exported_variables()
                .into_iter()
                .map(|(name, value)| (name.to_owned(), value)),
        );
        // What the package's launch sets over the environment built above: the runtime location
        // the qualification recorded, and the package's module directory first on the module path.
        for (name, value) in package.launch_environment(&variables, cfg!(windows)) {
            variables.retain(|(held, _)| *held != name);
            variables.push((name, value));
        }
        config.shell = kr_worker::pty::ShellCommand {
            program: package.executable().display().to_string(),
            arguments: package
                .arguments(kr_shell_integration::host::package::StartupMode::Interactive),
            cwd: home.path().display().to_string(),
            environment: variables,
        };

        let mut session = Session::open(config).expect("opens the session");
        session.launch().expect("launches the packaged shell");
        let root_process = session
            .root_identity()
            .expect("the launched shell has a process identity");
        let identity = package.identity();
        session.install_fence(FenceDriver::new(
            session_id,
            LeaseView::unheld(InputLeaseEpoch::new(0)),
            Arc::new(SystemContinuousClock::new()),
        ));
        let runtime = Arc::new(
            SessionRuntime::start(
                session,
                std::sync::Arc::new(kr_ipc::clock::SystemSharedClock),
            )
            .expect("starts the runtime"),
        );
        let expectation = WorkerExpectation {
            session_id,
            root_process,
            supported_editor_abis: vec![identity.editor_abi.clone()],
            supported_integration_versions: vec![identity.integration_version.clone()],
            launched_package: Some(package.declaration()),
            already_registered: false,
            gesture: EofGesture::default(),
        };
        let mut server = kr_worker::fence::bridge::BridgeServer::new(
            Arc::clone(&runtime),
            host_endpoint,
            expectation,
        );
        if let Some(hold) = fence_hold {
            server = server.holding_fences(hold);
        }
        let bridge_task = tokio::spawn(server.serve());

        // The package connects to the endpoint it was given, proves itself over the bootstrap
        // secret and is registered; then its own entry reports that the hooks are live after the
        // startup files, which is what qualifies the session.
        let qualified = if wait_ready {
            let ready = async {
                loop {
                    {
                        let session = runtime.session();
                        if let Some(driver) = session.fence()
                            && driver.phase().reports_ready()
                        {
                            return driver.phase().shell();
                        }
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            };
            // The worker says when the package has registered and qualified, and when it closes the
            // session instead, which it does for a package that is lost before it qualifies. The
            // case goes on with whichever it says; the guard ends only a package that says nothing.
            tokio::select! {
                shell = ready => shell,
                closed = runtime.wait_closed() => panic!(
                    "the {} package at {} closed its session before it registered and qualified on \
                     this host's endpoint at {}: {closed:?}",
                    package.kind().as_str(),
                    package.directory.display(),
                    address.path
                ),
                () = tokio::time::sleep(PACKAGE_HANG_GUARD) => panic!(
                    "the {} package at {} neither registered and qualified on this host's endpoint \
                     at {} nor closed its session",
                    package.kind().as_str(),
                    package.directory.display(),
                    address.path
                ),
            }
        } else {
            None
        };
        Self {
            _temp: temp,
            _home: home,
            runtime,
            bridge_task,
            #[cfg(unix)]
            kind: package.kind(),
            qualified,
        }
    }

    /// The directory the shell started in, which is its home, as the kernel names it: the name a
    /// shell reports.
    #[cfg(unix)]
    fn home(&self) -> std::path::PathBuf {
        let started_in = self.runtime.session().config().shell.cwd.clone();
        std::fs::canonicalize(started_in).expect("the home resolves")
    }

    /// Attaches a terminal that takes the keys, as a person's terminal does.
    #[cfg(unix)]
    fn keys(&self) -> RealKeys {
        let attachment_id = self.terminal_attached();
        self.takes_the_keys(attachment_id)
    }

    /// Attaches a terminal that holds nothing, as a second window on the session is.
    #[cfg(unix)]
    fn terminal_attached(&self) -> AttachmentId {
        let attachment_id = AttachmentId::new(kr_ipc::new_uuid());
        let mut params = terminal(self.runtime.session().config().session_id);
        if self.kind == ShellKind::Fish {
            // This shell turns the Kitty keyboard protocol on, and the keys go to a terminal that
            // can supply the encoding the application reads.
            params.terminal_profile_id = Nullable::some("xterm-kitty".to_owned());
        }
        self.runtime
            .session()
            .attach(&params, params.requested.clone(), attachment_id)
            .expect("attaches");
        attachment_id
    }

    /// Gives an attached terminal the keys, taking them from whoever holds them.
    #[cfg(unix)]
    fn takes_the_keys(&self, attachment_id: AttachmentId) -> RealKeys {
        let epoch = {
            let mut session = self.runtime.session();
            session
                .acquire_input(attachment_id, ConnectionId::new(kr_ipc::new_uuid()), None)
                .expect("takes the keys");
            session.lease().epoch.get()
        };
        RealKeys {
            attachment_id,
            epoch,
            sequence: 0,
        }
    }

    /// Waits until the session's retained output carries `marker` `count` times.
    #[cfg(unix)]
    async fn produced(&self, marker: &[u8], count: usize) {
        let deadline = tokio::time::Instant::now() + REAL_SHELL_LIVENESS;
        loop {
            let seen = retained(&self.runtime.session());
            let times = seen
                .windows(marker.len())
                .filter(|window| *window == marker)
                .count();
            if times >= count {
                return;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "waited for {count} of {} in the session's output, which ends {}",
                String::from_utf8_lossy(marker).escape_debug(),
                String::from_utf8_lossy(&seen[seen.len().saturating_sub(512)..]).escape_debug()
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Closes the session and waits for it, so the reader on the terminal ends with it, and says
    /// whether it had closed within its bound.
    async fn close(self) -> bool {
        self.runtime
            .close(ClosureReason::CloseRequested)
            .1
            .release();
        let closed = tokio::time::timeout(REAL_SHELL_LIVENESS, self.runtime.wait_closed())
            .await
            .is_ok();
        self.bridge_task.abort();
        closed
    }
}

/// The input lease a real shell's terminal holds.
#[cfg(unix)]
struct RealKeys {
    attachment_id: AttachmentId,
    epoch: u64,
    sequence: u64,
}

#[cfg(unix)]
impl RealKeys {
    /// Types one line into the shell through the lease, as a person at the terminal does.
    fn type_line(&mut self, shell: &RealShell, line: &str) {
        self.type_bytes(shell, format!("{line}\r").as_bytes());
    }

    /// Types these bytes into the shell through the lease, as a person at the terminal does.
    fn type_bytes(&mut self, shell: &RealShell, bytes: &[u8]) {
        {
            let mut session = shell.runtime.session();
            session
                .write_input(
                    self.attachment_id,
                    self.epoch,
                    self.sequence,
                    bytes,
                    None,
                    std::time::Instant::now(),
                )
                .expect("the keystrokes are accepted");
        }
        self.sequence += 1;
        shell.runtime.flush_input();
    }
}

/// A recording program on the internal disk, what it recorded, and the integration's diagnostics.
///
/// The program is a POSIX shell script made executable through its permission bits, so it and the
/// cases that start it are for Unix only.
#[cfg(unix)]
struct RealProbes {
    _directory: tempfile::TempDir,
    root: std::path::PathBuf,
}

#[cfg(unix)]
impl RealProbes {
    fn new() -> Self {
        // The directory's name holds an apostrophe, so every path below it is one a shell line has
        // to quote properly, and a line that did not would not survive it.
        let directory = tempfile::Builder::new()
            .prefix("kr-probes-it's-")
            .tempdir()
            .expect("a directory on the internal disk");
        let root = std::fs::canonicalize(directory.path()).expect("the directory resolves");
        std::fs::create_dir(root.join("bin")).expect("a directory for the program");
        let program = root.join("bin").join("kr-probe");
        // It records its arguments and every reserved variable it was started with, waits while
        // its first argument is `hold` and no release has been written, and prints a word it puts
        // together from two pieces.
        let text = root.join("kr-probe.text");
        std::fs::write(
            &text,
            format!(
                "#!/bin/sh\n\
                 {{\n\
                 printf 'run\\n'\n\
                 for word in \"$@\"; do printf 'arg %s\\n' \"$word\"; done\n\
                 env | LC_ALL=C sort | while IFS= read -r line; do\n\
                 case $line in KR_*) printf 'env %s\\n' \"$line\" ;; esac\n\
                 done\n\
                 printf 'end\\n'\n\
                 }} >> {record}\n\
                 if [ \"$1\" = hold ]; then\n\
                 while [ ! -e {release} ]; do sleep 0.05; done\n\
                 fi\n\
                 printf '%s%s\\n' 'probe-' 'ran'\n",
                record = kr_worker::testing::shell_quoted(&root.join("record")),
                release = kr_worker::testing::shell_quoted(&root.join("release")),
            ),
        )
        .expect("the program's text");
        // Placed by another process rather than written by this one, so no child another test
        // starts can hold it open for writing when a shell starts it; and started once here, where
        // nothing is timed, because some systems check a program the first time anything starts it
        // and on a busy machine that check can outlast a wait.
        kr_ipc::testing::place_and_start_once(&text, &program, &[]);
        let _ = std::fs::remove_file(&text);
        let _ = std::fs::remove_file(root.join("record"));
        std::fs::write(root.join("script.sh"), "kr-probe from-a-script\n").expect("a script");
        Self {
            _directory: directory,
            root,
        }
    }

    /// What the shell is started with: the program on its search path, and the file the
    /// integration writes its diagnostics to.
    fn variables(&self) -> Vec<(String, String)> {
        vec![
            (
                "PATH".to_owned(),
                format!("{}:/usr/bin:/bin", self.root.join("bin").display()),
            ),
            (
                "KR_SHELL_BRIDGE_TRACE".to_owned(),
                self.root.join("trace").display().to_string(),
            ),
        ]
    }

    fn program(&self) -> std::path::PathBuf {
        self.root.join("bin").join("kr-probe")
    }

    fn script(&self) -> std::path::PathBuf {
        self.root.join("script.sh")
    }

    fn release(&self) {
        std::fs::write(self.root.join("release"), "").expect("the release");
    }

    /// Takes a release back, so the next start that is told to hold waits again.
    fn hold(&self) {
        match std::fs::remove_file(self.root.join("release")) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => panic!("the release is taken back: {error}"),
        }
    }

    /// Every start of the program: its arguments after its own name, and its reserved variables.
    fn runs(&self) -> Vec<(Vec<String>, std::collections::BTreeMap<String, String>)> {
        let text = std::fs::read_to_string(self.root.join("record")).unwrap_or_default();
        let mut runs = Vec::new();
        let mut current = None;
        for line in text.lines() {
            match line {
                "run" => current = Some((Vec::new(), std::collections::BTreeMap::new())),
                "end" => runs.extend(current.take()),
                _ => {
                    let Some((arguments, environment)) = current.as_mut() else {
                        continue;
                    };
                    if let Some(argument) = line.strip_prefix("arg ") {
                        arguments.push(argument.to_owned());
                    } else if let Some((name, value)) = line
                        .strip_prefix("env ")
                        .and_then(|pair| pair.split_once('='))
                    {
                        environment.insert(name.to_owned(), value.to_owned());
                    }
                }
            }
        }
        runs
    }

    /// The lines of the integration's diagnostics that record a question asked.
    fn asked(&self) -> Vec<String> {
        std::fs::read_to_string(self.root.join("trace"))
            .unwrap_or_default()
            .lines()
            .filter(|line| line.contains(": asked about "))
            .map(str::to_owned)
            .collect()
    }

    /// The lines of the integration's diagnostics.
    fn trace(&self) -> String {
        std::fs::read_to_string(self.root.join("trace")).unwrap_or_default()
    }
}

/// The recording program works where its directory's name holds an apostrophe: a held start
/// records its words and variables, waits for its release and then answers, and a script sourced
/// by its quoted path runs it.
#[cfg(unix)]
#[test]
fn the_recording_program_works_where_its_directory_holds_an_apostrophe() {
    let probes = RealProbes::new();
    assert!(
        probes.root.display().to_string().contains('\''),
        "the recording program's directory is one whose name holds an apostrophe: {}",
        probes.root.display()
    );

    let held = std::process::Command::new(probes.program())
        .args(["hold", "two words"])
        .env("KR_PROBE_CHECK", "set")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("the recording program starts");
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    while probes.runs().is_empty() {
        assert!(
            std::time::Instant::now() < deadline,
            "the held start recorded nothing"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    probes.release();
    let answered = held.wait_with_output().expect("the held start ends");
    assert!(
        answered.status.success(),
        "the held start failed: {}",
        String::from_utf8_lossy(&answered.stderr)
    );
    assert_eq!(answered.stdout, b"probe-ran\n");
    let (arguments, environment) = probes.runs().pop().expect("the held start was recorded");
    assert_eq!(arguments, ["hold", "two words"]);
    assert_eq!(
        environment.get("KR_PROBE_CHECK").map(String::as_str),
        Some("set")
    );

    let sourced = std::process::Command::new("/bin/sh")
        .arg("-c")
        .arg(format!(
            ". {}",
            kr_worker::testing::shell_quoted(&probes.script())
        ))
        .envs(probes.variables())
        .stdin(std::process::Stdio::null())
        .output()
        .expect("a shell starts");
    assert!(
        sourced.status.success(),
        "the script sourced by its quoted path failed: {}",
        String::from_utf8_lossy(&sourced.stderr)
    );
    assert_eq!(sourced.stdout, b"probe-ran\n");
    let (arguments, _) = probes
        .runs()
        .pop()
        .expect("the sourced script started the program");
    assert_eq!(arguments, ["from-a-script"]);
}

/// KR-REQ-12.07, KR-REQ-07.45, KR-REQ-07.84, KR-REQ-25.05: a real package asks the real worker
/// before each command of a line and runs a bypassed command exactly as it was typed; forms the
/// root shell does not start itself ask nothing; the line's capability and its block reach the
/// worker.
///
/// The worker here is given no command backends to establish, so every answer is a bypass:
/// `not_integrated` for a session created with no integration, and `backend_unavailable` for one
/// created with an integration for the name. The real daemon, worker, shell package and launcher
/// that do establish one are in the `gateway` suite of the end-to-end checkpoint.
///
/// Each package runs it twice: once as the host runs, and once with every published fence kept
/// from the bridge's writer for [`PACKAGE_FENCE_HOLD`], as a writer on a loaded machine now and
/// then keeps one. A line typed at the prompt goes through the fence either way.
///
/// It needs the built Zsh, Bash and Fish packages, which only a run that built them has, so an
/// ordinary run leaves it out; see [`package_root`].
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the built shell packages that KR_SHELL_PACKAGES names; it runs with --ignored in a run that has built them, as the build box's verification does"]
async fn a_real_package_asks_the_real_worker_before_each_command_and_runs_a_bypass_as_typed() {
    let root = package_root();
    let set =
        kr_shell_integration::host::package::PackageSet::discover(std::path::Path::new(&root))
            .unwrap_or_else(|fault| panic!("{PACKAGE_ROOT_VARIABLE} names {root:?}: {fault}"));
    for fence_hold in [None, Some(FenceHold::For(PACKAGE_FENCE_HOLD))] {
        for kind in [ShellKind::Zsh, ShellKind::Bash, ShellKind::Fish] {
            let package = set
                .select(Some(kind.as_str()))
                .unwrap_or_else(|fault| panic!("{PACKAGE_ROOT_VARIABLE} has no {kind:?}: {fault}"))
                .clone();
            asks_the_real_worker_before_each_command(&package, fence_hold.clone()).await;
        }
    }
}

/// How long the real-package case's second run keeps each published fence from the writer.
#[cfg(unix)]
const PACKAGE_FENCE_HOLD: Duration = Duration::from_millis(100);

/// What [`a_real_package_asks_the_real_worker_before_each_command_and_runs_a_bypass_as_typed`]
/// asks of one package, with each published fence kept from the writer as `fence_hold` says.
#[cfg(unix)]
async fn asks_the_real_worker_before_each_command(
    package: &kr_shell_integration::host::package::ShellPackage,
    fence_hold: Option<FenceHold>,
) {
    for (integrations, bypass) in [
        (Vec::new(), "bypass not_integrated"),
        (
            vec![kr_protocol::session::CommandIntegration {
                plugin_id: kr_protocol::ids::PluginId::new("kalareach/probe")
                    .expect("a plugin identifier"),
                command: "kr-probe".to_owned(),
                flags: vec!["--kr-integrated".to_owned()],
                enabled: true,
            }],
            "bypass backend_unavailable",
        ),
    ] {
        let probes = RealProbes::new();
        let shell = RealShell::start(
            package,
            kr_protocol::session::LaunchProfile {
                command_integrations: integrations,
                ..kr_protocol::session::LaunchProfile::default()
            },
            probes.variables(),
            fence_hold.clone(),
        )
        .await;
        let mut keys = shell.keys();
        let mut printed = 0;

        // A pipeline runs in a child the shell forks and asks nothing; what it was started with is
        // what the shell passes a command it does not ask about.
        keys.type_line(&shell, "kr-probe control | cat");
        printed += 1;
        shell.produced(b"probe-ran", printed).await;
        assert!(probes.asked().is_empty(), "{}", probes.trace());
        let control = probes.runs().last().cloned().expect("the control ran");

        // One command of the line asks once, is answered by the worker, and runs as it was typed.
        keys.type_line(&shell, "kr-probe one 'two words'");
        printed += 1;
        shell.produced(b"probe-ran", printed).await;
        let asked = probes.asked();
        assert_eq!(asked.len(), 1, "{}", probes.trace());
        assert!(
            asked[0].contains(&format!(
                "asked about kr-probe as {} in {}",
                probes.program().display(),
                shell.home().display()
            )),
            "{}",
            probes.trace()
        );
        assert!(probes.trace().contains(bypass), "{}", probes.trace());
        let (arguments, environment) = probes.runs().last().cloned().expect("the command ran");
        assert_eq!(
            arguments,
            ["one", "two words"],
            "the vector as it was typed"
        );
        // Whether a line holds a capability depends on whether the worker could attribute the line;
        // everything else is the shell's own environment, with nothing added.
        let names = |environment: &std::collections::BTreeMap<String, String>| {
            environment
                .keys()
                .filter(|name| name.as_str() != "KR_DETACH_TOKEN")
                .cloned()
                .collect::<Vec<_>>()
        };
        assert_eq!(
            names(&environment),
            names(&control.1),
            "nothing was added to the environment"
        );
        assert!(!environment.contains_key("KR_REGISTRATION"));

        // A sourced script and a script of its own ask nothing for what they run.
        let source = if package.kind() == ShellKind::Fish {
            "source"
        } else {
            "."
        };
        let sourced = format!(
            "{source} {}",
            kr_worker::testing::shell_quoted(&probes.script())
        );
        keys.type_line(&shell, &sourced);
        printed += 1;
        shell.produced(b"probe-ran", printed).await;
        assert_eq!(probes.asked().len(), 1, "{}", probes.trace());

        // The line's capability reaches the command, and the worker resolves it to the
        // attachment that typed the line while the line runs. A capability is minted only for a
        // line the reader accepted behind the fence the worker published for its prompt, so the
        // line is typed at the prompt: keys typed while the sourced script's line is still
        // finishing are typeahead, which the worker cannot attribute to anyone. A shell that had
        // no answer within its deadline runs the line without its capability, which is how it
        // keeps a command from waiting on the worker. What the worker recorded for the line, and
        // what the shell traced, say which happened. Keys typed at the prompt reach the shell only
        // behind its fence, so a line the worker did not record as fenced went behind a fence a
        // reply of the host to the shell's own question had invalidated, or it fails; a fenced line
        // the shell had its answer for must carry its capability; and a fenced line the shell had
        // no answer for in time, or one typed behind a fence that reply invalidated, is let finish
        // and typed again at the next prompt, a bounded number of times.
        const ATTEMPTS: usize = 5;
        let mut previous = sourced;
        let mut attempt = 0;
        let token = loop {
            attempt += 1;
            let host_bytes_before = back_at_the_prompt(&shell, &probes, &previous)
                .await
                .host_bytes;
            probes.hold();
            let before = probes.runs().len();
            // The bridge reports a line's acceptance before its block, on one connection, and the
            // worker takes them in that order. Once the worker holds a running block for this line
            // at a newer prompt than the line before, what it recorded about the acceptance is
            // about this line, whether or not the shell had the answer in time.
            let earlier = shell
                .runtime
                .session()
                .last_command_block()
                .map(|block| block.prompt_generation.0.get());
            keys.type_line(&shell, "kr-probe hold");
            let (token, fenced, host_bytes) =
                tokio::time::timeout(Duration::from_secs(30), async {
                    let mut started = None;
                    loop {
                        if started.is_none() {
                            let runs = probes.runs();
                            if runs.len() > before
                                && let Some((arguments, environment)) = runs.last()
                                && arguments.first().map(String::as_str) == Some("hold")
                            {
                                started = Some(environment.get("KR_DETACH_TOKEN").cloned());
                            }
                        }
                        if let Some(token) = &started {
                            let session = shell.runtime.session();
                            if let Some(block) = session.last_command_block()
                                && block.command == "kr-probe hold"
                                && !block.finished()
                                && earlier
                                    .is_none_or(|earlier| block.prompt_generation.0.get() > earlier)
                            {
                                // The line is held, so no reader has started since its acceptance:
                                // what the worker recorded and the host's answers accounted are read in
                                // one hold of the session. An answer to the prompt's own question can
                                // come after the acceptance and is in the count, though it
                                // invalidated nothing.
                                let driver = session.fence().expect("a driver");
                                let fenced = driver.detach_target()
                                    == DetachTarget::Attachment(keys.attachment_id);
                                return (token.clone(), fenced, driver.host_reply_bytes());
                            }
                        }
                        tokio::time::sleep(Duration::from_millis(20)).await;
                    }
                })
                .await
                .unwrap_or_else(|_| {
                    panic!(
                        "the held command started and the worker has its block ({:?}, {bypass}, \
                     each published fence kept from the writer: {fence_hold:?}, attempt \
                     {attempt}): {}",
                        package.kind(),
                        probes.trace()
                    )
                });
            // The shell's own word for the line it just accepted, which is its last.
            let answered = probes
                .trace()
                .lines()
                .rev()
                .find(|line| line.starts_with("line ") && line.contains(": "))
                .is_some_and(|line| !line.ends_with("no answer, so no capability"));
            match token {
                Some(token) => break token,
                None if fenced && !answered && attempt < ATTEMPTS => {
                    eprintln!(
                        "the {:?} package's held line was answered after the shell's deadline on \
                         attempt {attempt} (each published fence kept from the writer: \
                         {fence_hold:?}), so it is typed again at the next prompt",
                        package.kind()
                    );
                    probes.release();
                    printed += 1;
                    shell.produced(b"probe-ran", printed).await;
                    previous = "kr-probe hold".to_owned();
                }
                None if !fenced && attempt < ATTEMPTS && host_bytes > host_bytes_before => {
                    eprintln!(
                        "the {:?} package's held line was typed behind a fence that a reply of \
                         the host to the shell's own question invalidated on attempt {attempt} \
                         (each published fence kept from the writer: {fence_hold:?}), so it is \
                         typed again at the next prompt",
                        package.kind()
                    );
                    probes.release();
                    printed += 1;
                    shell.produced(b"probe-ran", printed).await;
                    previous = "kr-probe hold".to_owned();
                }
                None => panic!(
                    "the {:?} package started the held command without its line's capability \
                     ({bypass}, each published fence kept from the writer: {fence_hold:?}, \
                     attempt {attempt}, the line {} through the fence and the shell {} its \
                     answer, bytes of the host's answers accounted between the fence being \
                     seen valid and the held line's block being seen running: {}): {}",
                    package.kind(),
                    if fenced { "went" } else { "did not go" },
                    if answered { "had" } else { "did not have" },
                    host_bytes.saturating_sub(host_bytes_before),
                    probes.trace()
                ),
            }
        };
        assert_eq!(
            shell
                .runtime
                .session()
                .fence()
                .expect("a driver")
                .detach_for_token(&token),
            Some(keys.attachment_id),
            "the capability names the attachment that typed the line"
        );
        probes.release();
        printed += 1;
        shell.produced(b"probe-ran", printed).await;

        // The line's block reaches the worker with the shell's own status for it.
        keys.type_line(&shell, "sh -c 'exit 7'");
        let block = tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                if let Some(block) = shell.runtime.session().last_command_block()
                    && block.command == "sh -c 'exit 7'"
                    && block.finished()
                {
                    return block;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the line's finished block reached the worker");
        assert_eq!(block.exit_status.0.map(|status| status.get()), Some(7));
        assert_eq!(block.cwd, shell.home().display().to_string());
        assert!(block.duration_ms.0.is_some());

        if package.kind() == ShellKind::Fish {
            a_reader_the_line_starts_keeps_the_lines_capability(&shell, &probes, &mut keys).await;
        }

        shell.close().await;
    }
}

/// Waits until `ready` holds of what the worker has recorded.
///
/// # Panics
///
/// Panics when it does not hold inside the case's own bound.
#[cfg(unix)]
async fn the_worker_reaches(what: &str, ready: impl Fn() -> bool) {
    tokio::time::timeout(Duration::from_secs(30), async {
        while !ready() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("the worker did not reach: {what}"));
}

/// A line that starts a reader of its own (a breakpoint) goes on holding the capability and the
/// block the worker has for it: the nested reader is not a new prompt, so the worker keeps the
/// accepted line, and the command the line runs after the breakpoint presents the line's capability
/// to the worker still.
///
/// The worker's own transitions decide each step rather than the probe the line runs at the end:
/// the first prompt's fence is recorded, the worker holds a running block for the line, a fence
/// with a later reader revision is published (which is the nested reader's, because both packages
/// raise the revision at every entry), `exit` leaves it and the state is outside again, and only
/// then does the probe the line runs afterwards show its capability.
#[cfg(unix)]
async fn a_reader_the_line_starts_keeps_the_lines_capability(
    shell: &RealShell,
    probes: &RealProbes,
    keys: &mut RealKeys,
) {
    const LINE: &str = "begin; breakpoint; end; kr-probe hold";
    // A line typed behind a fence that a reply of the host invalidated, or one the shell had no
    // answer for in time, holds no capability; it is let finish and typed again at the next
    // prompt, a bounded number of times.
    const ATTEMPTS: usize = 5;
    let mut previous = "sh -c 'exit 7'";
    for attempt in 1..=ATTEMPTS {
        if a_reader_the_line_starts_keeps_the_lines_capability_once(shell, probes, keys, previous)
            .await
        {
            return;
        }
        eprintln!(
            "the line went without its capability for a reason that is not the nested reader's \
             on attempt {attempt}, so it is typed again at the next prompt"
        );
        previous = LINE;
    }
    panic!("the line went without its capability for such a reason {ATTEMPTS} times");
}

/// One attempt at [`a_reader_the_line_starts_keeps_the_lines_capability`], after the line
/// `previous` finished. Returns false, with the line let finish, when the line's command ran
/// without its capability for a reason that is not the nested reader's: the worker did not record
/// it as fenced and a reply of the host was accounted since the fence was seen valid, or it did
/// and the shell had no answer for it in time.
#[cfg(unix)]
async fn a_reader_the_line_starts_keeps_the_lines_capability_once(
    shell: &RealShell,
    probes: &RealProbes,
    keys: &mut RealKeys,
    previous: &str,
) -> bool {
    const LINE: &str = "begin; breakpoint; end; kr-probe hold";
    // (1) The reader revision of the fence the first prompt published and the host's answers
    // accounted by then, both read where the fence was seen valid, and the generation of the block
    // before this line's.
    let AtThePrompt {
        host_bytes: host_bytes_before,
        reader_revision: first_revision,
    } = back_at_the_prompt(shell, probes, previous).await;
    let earlier = shell
        .runtime
        .session()
        .last_command_block()
        .map(|block| block.prompt_generation.0.get());
    probes.hold();
    let before = probes.runs().len();
    let unanswered_before = probes
        .trace()
        .matches("no answer, so no capability")
        .count();
    keys.type_line(shell, LINE);

    // (2) The worker holds the line's running block, at a newer prompt than the line before.
    the_worker_reaches("the running block of the line", || {
        shell
            .runtime
            .session()
            .last_command_block()
            .is_some_and(|block| {
                block.command == LINE
                    && !block.finished()
                    && earlier.is_none_or(|earlier| block.prompt_generation.0.get() > earlier)
            })
    })
    .await;
    let line_generation = shell
        .runtime
        .session()
        .last_command_block()
        .expect("the line's block")
        .prompt_generation;
    // The worker's own record of the line's acceptance, read where the line's running block is
    // seen, with the host's answers accounted by then: a line it recorded as typed behind its
    // fence has a capability, and losing it from here on is a fault of the nested reader whatever
    // else the host said to the shell. The nested reader may have entered by now, and its entry
    // draws an answer of its own, so a line the worker did not record as fenced is typed again.
    let (fenced, host_bytes) = {
        let session = shell.runtime.session();
        let driver = session.fence().expect("a driver");
        (
            driver.detach_target() == DetachTarget::Attachment(keys.attachment_id),
            driver.host_reply_bytes(),
        )
    };
    // (3) A fence with a later reader revision: the nested reader's.
    the_worker_reaches("a published fence of a later reader", || {
        shell
            .runtime
            .session()
            .fence()
            .and_then(|driver| driver.fence().cloned())
            .is_some_and(|fence| fence.reader_revision > first_revision)
    })
    .await;
    // (4) `exit` at the nested prompt leaves it, which follows the nested acceptance on the
    // connection, so the worker has applied the acceptance once the state is outside again.
    keys.type_line(shell, "exit");
    the_worker_reaches("the state outside after the nested reader left", || {
        shell
            .runtime
            .session()
            .fence()
            .is_some_and(|driver| driver.state() == FenceState::Outside)
    })
    .await;
    // (5) The probe the line runs after the breakpoint, with the capability it presents.
    the_worker_reaches("the probe the line runs after the breakpoint", || {
        probes
            .runs()
            .iter()
            .skip(before)
            .any(|(arguments, _)| arguments.first().map(String::as_str) == Some("hold"))
    })
    .await;
    let (_, environment) = probes
        .runs()
        .into_iter()
        .skip(before)
        .find(|(arguments, _)| arguments.first().map(String::as_str) == Some("hold"))
        .expect("the probe ran");
    let Some(token) = environment.get("KR_DETACH_TOKEN").cloned() else {
        // Two reasons a line goes without its capability that are not the nested reader's: it was
        // typed behind a fence that a reply of the host invalidated or that never stood, which the
        // worker did not record as fenced, or the shell had no answer for it in time, which its
        // trace says.
        let host_replied = host_bytes > host_bytes_before;
        let unanswered = probes
            .trace()
            .matches("no answer, so no capability")
            .count()
            > unanswered_before;
        assert!(
            (!fenced && host_replied) || (fenced && unanswered),
            "the line's command carries the line's capability (the worker recorded the line as \
             typed behind its fence: {fenced}; a reply of the host since: {host_replied}; the \
             shell had no answer in time: {unanswered}): {}",
            probes.trace()
        );
        probes.release();
        return false;
    };
    let session = shell.runtime.session();
    assert_eq!(
        session.fence().expect("a driver").detach_for_token(&token),
        Some(keys.attachment_id),
        "a reader the line started took the line's capability from the worker"
    );
    let block = session
        .last_command_block()
        .expect("the worker holds the line's block");
    assert_eq!(block.command, LINE);
    assert!(
        !block.finished(),
        "a reader the line started finished the line's block"
    );
    assert_eq!(
        block.prompt_generation, line_generation,
        "a reader the line started moved the line to another prompt"
    );
    drop(session);
    probes.release();
    true
}

/// Waits until the line `command` has finished and the reader is back at its prompt behind a valid
/// fence, which is when a line typed next is typed at that prompt rather than ahead of it.
///
/// The bridge reports a line's block finished when the next reader starts, and the fence that
/// reader answers is valid only after that, so the two together say the prompt is the next one.
///
/// A shell asks its terminal a question of its own as a prompt starts, and the host's answer is
/// accounted within milliseconds of the fence being published, which invalidates it. So the fence
/// has to stand across two looks, with no answer accounted between them: a line typed at the first
/// look it was valid would race that answer at every prompt. A line typed behind a fence the
/// answer invalidates after all is still typed again by the callers.
///
/// Returns what the session held at the second look, read in the same hold of it. An answer of the
/// host accounted after that invalidates the fence while it stands, and a count or a revision read
/// later would have missed what changed in between.
#[cfg(unix)]
async fn back_at_the_prompt(shell: &RealShell, probes: &RealProbes, command: &str) -> AtThePrompt {
    tokio::time::timeout(Duration::from_secs(30), async {
        let mut last = None;
        loop {
            {
                let session = shell.runtime.session();
                let finished = session
                    .last_command_block()
                    .is_some_and(|block| block.command == command && block.finished());
                let look = session
                    .fence()
                    .filter(|driver| finished && driver.state() == FenceState::Fenced)
                    .and_then(|driver| {
                        driver.fence().map(|fence| {
                            (
                                fence.fence_id,
                                driver.host_reply_bytes(),
                                fence.reader_revision,
                            )
                        })
                    });
                match look {
                    Some((fence_id, host_bytes, reader_revision))
                        if last == Some((fence_id, host_bytes)) =>
                    {
                        return AtThePrompt {
                            host_bytes,
                            reader_revision,
                        };
                    }
                    Some((fence_id, host_bytes, _)) => last = Some((fence_id, host_bytes)),
                    None => last = None,
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        let session = shell.runtime.session();
        let seen = retained(&session);
        panic!(
            "the {:?} shell did not come back to its prompt after {command:?} ({:?}; its output \
             ends {}): {}",
            shell.qualified,
            session.fence(),
            String::from_utf8_lossy(&seen[seen.len().saturating_sub(600)..]).escape_debug(),
            probes.trace()
        )
    })
}

/// What [`back_at_the_prompt`] read in the hold of the session in which it found the fence valid
/// for the second time.
#[cfg(unix)]
struct AtThePrompt {
    /// How many bytes of the host's own answers to the shell had been accounted.
    ///
    /// A shell asks its terminal questions of its own, and the worker answers them in the terminal
    /// without a lease. An answer that is queued after a fence was published invalidates the
    /// fence, because the bytes it puts into the terminal are no one's typing: a line typed behind
    /// that fence goes unattributed, which is how the worker keeps a line from being given to a
    /// client that did not type all of it. Whether one arrives after a prompt's fence is the
    /// machine's: it depends on when the question's bytes reach the worker beside the shell's
    /// report of its reader.
    host_bytes: u64,
    /// The reader revision of the fence that stood.
    reader_revision: kr_protocol::root::ReaderRevision,
}

/// Returns the root of the built packages this run named.
///
/// Only a run that names [`PACKAGE_ROOT_VARIABLE`] launches a package: the machine's own package
/// cache is not this suite's to depend on, and an ordinary acceptance run must not vary with it. So
/// the cases that launch one are left out of an ordinary run, and a run that built the packages
/// names their root and runs them with `--ignored`, as the build box's verification does. Run
/// without that variable, they fail and say so.
fn package_root() -> std::ffi::OsString {
    std::env::var_os(PACKAGE_ROOT_VARIABLE).unwrap_or_else(|| {
        panic!(
            "{PACKAGE_ROOT_VARIABLE} names no directory with a qualified package, so there is no \
             built package for this check to launch; build the packages and name their root in it"
        )
    })
}

/// Returns the qualified package of one shell this run named.
#[cfg(unix)]
fn installed_package_of(kind: ShellKind) -> kr_shell_integration::host::package::ShellPackage {
    let root = package_root();
    let set =
        kr_shell_integration::host::package::PackageSet::discover(std::path::Path::new(&root))
            .unwrap_or_else(|fault| panic!("{PACKAGE_ROOT_VARIABLE} names {root:?}: {fault}"));
    set.get(kind)
        .unwrap_or_else(|| panic!("{PACKAGE_ROOT_VARIABLE} names {root:?}, which has no {kind:?}"))
        .clone()
}

/// Returns the qualified package this run named, the first the installation there has.
fn installed_package() -> kr_shell_integration::host::package::ShellPackage {
    let root = package_root();
    let set =
        kr_shell_integration::host::package::PackageSet::discover(std::path::Path::new(&root))
            .unwrap_or_else(|fault| panic!("{PACKAGE_ROOT_VARIABLE} names {root:?}: {fault}"));
    set.select(None)
        .unwrap_or_else(|fault| panic!("{PACKAGE_ROOT_VARIABLE} names {root:?}: {fault}"))
        .clone()
}

/// Copies a directory tree.
#[cfg(unix)]
fn copy_tree(from: &std::path::Path, to: &std::path::Path) {
    std::fs::create_dir_all(to).expect("a directory for the copy");
    for entry in std::fs::read_dir(from)
        .expect("a directory to copy")
        .flatten()
    {
        let target = to.join(entry.file_name());
        if entry.path().is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).expect("a file to copy");
        }
    }
}

/// KR-REQ-07.86: a PowerShell package that has been moved, with the directory it was published in
/// removed, qualifies a real session with its own module, and that module is the one the session
/// imports when a module of the same name is first on the creator's own module path.
///
/// The package states its record as it was published, so the worker that reads the moved package
/// expects the module tree it was published with, and the session reports that same record from
/// the moved module. What differs is where the files are, and the launch puts the moved package's
/// directory first on the module path whatever else the creator listed.
///
/// It needs a PowerShell on the path, which only a run that has one can use, so an ordinary run
/// leaves it out.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs a PowerShell on the path; it runs with --ignored in a run that has one, as the build box's verification does"]
async fn a_moved_powershell_package_qualifies_with_its_own_module_over_a_competing_one() {
    let source = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../shells/psreadline/module")
        .canonicalize()
        .expect("the module's source");
    let published = tempfile::tempdir().expect("a directory on the internal disk");
    let published_by = std::process::Command::new("pwsh")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            &format!(
                "Import-Module '{}'; Publish-KalaReachQualification -Prefix '{}' | Out-Null",
                source.join("KalaReach.ShellBridge.psd1").display(),
                published.path().display()
            ),
        ])
        .output()
        .expect("PowerShell publishes the package");
    assert!(
        published_by.status.success(),
        "{}",
        String::from_utf8_lossy(&published_by.stderr)
    );
    let identity = std::fs::read_to_string(published.path().join("powershell/current"))
        .expect("the published package is current")
        .trim()
        .to_owned();

    // Moved: the package's directory is copied elsewhere and the place it was published in goes.
    let moved = tempfile::tempdir().expect("a directory on the internal disk");
    let package_directory = moved.path().join("powershell").join(&identity);
    copy_tree(
        &published.path().join("powershell").join(&identity),
        &package_directory,
    );
    let original = published.path().join("powershell").join(&identity);
    drop(published);
    assert!(!original.exists(), "the place it was published in is gone");

    // A module of the same name that a creator lists first on its own module path.
    let competing = tempfile::tempdir().expect("a directory on the internal disk");
    copy_tree(&source, &competing.path().join("KalaReach.ShellBridge"));

    let package = kr_shell_integration::host::package::ShellPackage::read(&package_directory)
        .expect("the moved package reads");
    let shell = RealShell::start(
        &package,
        kr_protocol::session::LaunchProfile::default(),
        vec![(
            "PSModulePath".to_owned(),
            competing.path().display().to_string(),
        )],
        None,
    )
    .await;
    assert_eq!(
        shell.qualified,
        Some(ShellKind::PowerShell),
        "the moved package qualified the session"
    );
    let own = package_directory.join("modules");
    let mut keys = shell.keys();
    keys.type_line(
        &shell,
        &format!(
            "'kr-own=' + (Get-Module KalaReach.ShellBridge).ModuleBase.StartsWith('{}')",
            own.display()
        ),
    );
    shell.produced(b"kr-own=True", 1).await;
    shell.close().await;
}

/// KR-REQ-01.14, KR-REQ-22.05: a real managed shell that ran `cd` is described by the directory it
/// is in at the next prompt, with nothing more typed. The block the shell's hooks report names the
/// directory the command began in, so the worker reads the directory the shell is in once the
/// command has ended; the first command's own block is the control, naming the directory it ran in.
///
/// It needs the built Zsh and Bash packages, which only a run that built them has, so an ordinary
/// run leaves it out; see [`package_root`].
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the built shell packages that KR_SHELL_PACKAGES names; it runs with --ignored in a run that has built them, as the build box's verification does"]
async fn a_real_shell_that_ran_cd_is_described_by_its_new_directory_at_the_next_prompt() {
    let root = package_root();
    let set =
        kr_shell_integration::host::package::PackageSet::discover(std::path::Path::new(&root))
            .unwrap_or_else(|fault| panic!("{PACKAGE_ROOT_VARIABLE} names {root:?}: {fault}"));
    for kind in [ShellKind::Zsh, ShellKind::Bash] {
        let package = set
            .select(Some(kind.as_str()))
            .unwrap_or_else(|fault| panic!("{PACKAGE_ROOT_VARIABLE} has no {kind:?}: {fault}"))
            .clone();
        let shell = RealShell::start(
            &package,
            kr_protocol::session::LaunchProfile::default(),
            Vec::new(),
            None,
        )
        .await;
        let target = shell.home().join("kr-moved-here");
        std::fs::create_dir(&target).expect("a directory to move to");
        let home_name = shell
            .home()
            .file_name()
            .and_then(|name| name.to_str())
            .expect("a home with a name")
            .to_owned();

        let mut keys = shell.keys();
        keys.type_line(&shell, "true");
        shell
            .directory_described_as(&home_name, "the command that ran where the shell began")
            .await;
        keys.type_line(
            &shell,
            &format!("cd {}", kr_worker::testing::shell_quoted(&target)),
        );
        shell
            .directory_described_as("kr-moved-here", "the prompt after `cd`, with nothing typed")
            .await;
        shell.close().await;
    }
}

/// KR-REQ-22.05: a real managed shell names the program its own search resolved to a file, and
/// the word it found no file for is no program: a command found on the path is recorded as the
/// program of its line, and a token typed at the prompt as one plain word, which the shell
/// reports as not found, is recorded as no program and is in no fact.
///
/// It needs the built Zsh and Bash packages, which only a run that built them has, so an ordinary
/// run leaves it out; see [`package_root`].
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the built shell packages that KR_SHELL_PACKAGES names; it runs with --ignored in a run that has built them, as the build box's verification does"]
async fn a_real_shell_names_the_program_it_resolved_and_not_a_word_it_found_no_file_for() {
    use kr_protocol::describe::DescriptionCompletion;

    let root = package_root();
    let set =
        kr_shell_integration::host::package::PackageSet::discover(std::path::Path::new(&root))
            .unwrap_or_else(|fault| panic!("{PACKAGE_ROOT_VARIABLE} names {root:?}: {fault}"));
    for kind in [ShellKind::Zsh, ShellKind::Bash] {
        let package = set
            .select(Some(kind.as_str()))
            .unwrap_or_else(|fault| panic!("{PACKAGE_ROOT_VARIABLE} has no {kind:?}: {fault}"))
            .clone();
        let shell = RealShell::start(
            &package,
            kr_protocol::session::LaunchProfile::default(),
            Vec::new(),
            None,
        )
        .await;

        let mut keys = shell.keys();
        keys.type_line(&shell, "uname");
        let ran = shell
            .until_described("`uname` to end, named as the program it ran", |facts| {
                facts.completion.0 == Some(DescriptionCompletion::Succeeded)
            })
            .await;
        assert_eq!(ran.application.0.as_deref(), Some("uname"), "{kind:?}");

        keys.type_line(&shell, "kr-9f3a7c1e-notacommand");
        let pasted = shell
            .until_described("the word with no file to end as not found", |facts| {
                facts.completion.0 == Some(DescriptionCompletion::Failed)
            })
            .await;
        assert_eq!(
            pasted.application.0, None,
            "{kind:?}: a word the shell found no file for is no program"
        );
        let encoded = serde_json::to_string(&pasted).expect("facts encode");
        assert!(!encoded.contains("9f3a7c1e"), "{kind:?}: {encoded}");

        // A word with slashes in it is the word itself to a shell's search, found or not, and a
        // shell may ask about it with the path it would have been: a token with slashes in it and
        // an address pasted at the prompt name no program either.
        let mut before = pasted.revision.get();
        for word in [
            "kr-9f3a7c1e/kr-5d2b/notacommand",
            "https://hooks.example.test/services/kr-77aa31/notacommand",
        ] {
            keys.type_line(&shell, word);
            let after = before;
            let pasted = shell
                .until_described("the word with slashes to end", |facts| {
                    facts.revision.get() > after
                        && facts.completion.0 == Some(DescriptionCompletion::Failed)
                })
                .await;
            before = pasted.revision.get();
            assert_eq!(
                pasted.application.0, None,
                "{kind:?}: {word}: a word with slashes in it that is no file names no program"
            );
            let encoded = serde_json::to_string(&pasted).expect("facts encode");
            assert!(
                !encoded.contains("notacommand") && !encoded.contains("kr-77aa31"),
                "{kind:?}: {encoded}"
            );
        }
        shell.close().await;
    }
}

#[cfg(unix)]
impl RealShell {
    /// Waits until the session's description facts satisfy `holds`, and returns them; says what
    /// they were when they never do.
    async fn until_described(
        &self,
        waited_for: &str,
        holds: impl Fn(&kr_protocol::describe::DescriptionFacts) -> bool,
    ) -> kr_protocol::describe::DescriptionFacts {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        loop {
            let facts = self
                .runtime
                .session()
                .description_facts()
                .read(0, None)
                .facts;
            if let Some(facts) = facts.as_ref().filter(|facts| holds(facts)) {
                return facts.clone();
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "waited for {waited_for}; the facts are {facts:?}"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Waits until the session's description facts name `directory`, and says what they did name
    /// when they never do.
    async fn directory_described_as(&self, directory: &str, waited_for: &str) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        loop {
            let facts = self
                .runtime
                .session()
                .description_facts()
                .read(0, None)
                .facts;
            if facts
                .as_ref()
                .is_some_and(|facts| facts.directory.0.as_deref() == Some(directory))
            {
                return;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "waited for the facts to name {directory:?} ({waited_for}); they are {facts:?}"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}

// --------------------------------------------------------------------------------------------
// KR-REQ-12.07, KR-REQ-25.05: the command hooks the private integration reports through.
// --------------------------------------------------------------------------------------------

/// KR-REQ-07.17: the bridge server compares the declaration against the package it launched.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_bridge_that_declares_another_build_is_refused_on_the_real_endpoint() {
    let temp = kr_ipc::testing::TempHost::create();
    let environment = temp.environment();
    let config = configuration(&temp, ShellMode::Managed);
    let session_id = config.session_id;
    let process = kr_ipc::identity::current_process_start_identity().expect("a process identity");
    let host_endpoint = HostEndpoint::open_for_session(
        environment.runtime_root(),
        environment.runtime_dir(),
        session_id,
    )
    .expect("binds the bridge");
    let address = host_endpoint.address().clone();
    let secret = host_endpoint.secret().clone();

    let mut session = Session::open(config).expect("opens the session");
    session.launch().expect("launches the shell");
    session.install_fence(FenceDriver::new(
        session_id,
        LeaseView::unheld(InputLeaseEpoch::new(0)),
        Arc::new(SystemContinuousClock::new()),
    ));
    let runtime = Arc::new(
        SessionRuntime::start(
            session,
            std::sync::Arc::new(kr_ipc::clock::SystemSharedClock),
        )
        .expect("starts the runtime"),
    );

    // The reference bridge declares /bin/cat; this session launched a different build of the same
    // shell, with the same editor ABI and the same integration version.
    let declared = reference();
    let expectation = WorkerExpectation {
        session_id,
        root_process: process.clone(),
        supported_editor_abis: vec!["zle-5.9".to_owned()],
        supported_integration_versions: vec!["1".to_owned()],
        launched_package: Some(
            kr_shell_integration::contract::transport::PackageDeclaration {
                kind: ShellKind::Zsh,
                executable: "/opt/kalareach/shells/zsh/another-build/bin/zsh".to_owned(),
                upstream_version: "5.9".to_owned(),
                editor_abi: "zle-5.9".to_owned(),
                integration_version: "1".to_owned(),
                patches: Vec::new(),
                modules: Vec::new(),
            },
        ),
        already_registered: false,
        gesture: EofGesture::default(),
    };
    let bridge_task = tokio::spawn(
        kr_worker::fence::bridge::BridgeServer::new(
            Arc::clone(&runtime),
            host_endpoint,
            expectation,
        )
        .serve(),
    );

    let hello =
        qualified_hello(&declared, session_id, &address, process, &secret).expect("a hello");
    let (_bridge, outcome) = tokio::time::timeout(SOON, ScriptedBridge::connect(&address, &hello))
        .await
        .expect("the worker answered")
        .expect("connects");
    match outcome {
        HandshakeOutcome::Refused(refusal) => {
            assert_eq!(
                refusal.reason,
                kr_shell_integration::contract::qualification::QualificationReason::PackageMismatch
            );
            assert_eq!(refusal.error.code, ErrorCode::PermissionDenied);
        }
        HandshakeOutcome::Accepted(_) => {
            panic!("a declaration of another build is not this session's package")
        }
    }
    assert!(
        runtime
            .session()
            .fence()
            .expect("a driver")
            .phase()
            .shell()
            .is_none(),
        "and nothing is registered"
    );
    runtime.close(ClosureReason::CloseRequested).1.release();
    let _ = tokio::time::timeout(Duration::from_secs(30), runtime.wait_closed()).await;
    bridge_task.abort();
}

/// KR-REQ-12.07: an integration a worker can put no backend behind adds no flags.
///
/// Section 12 requires the worker-owned backend and its gateway to exist before the native program
/// does. The worker here has no command backends, so an invocation that would need one runs
/// exactly as it was typed: an agent started with integration flags and nothing behind them is
/// worse off than one started without them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_integration_with_no_backend_behind_it_runs_the_invocation_as_typed() {
    let mut wired = wired_profiled(
        ShellMode::Managed,
        true,
        kr_protocol::session::LaunchProfile {
            command_integrations: vec![kr_protocol::session::CommandIntegration {
                plugin_id: kr_protocol::ids::PluginId::new("kalareach/codex")
                    .expect("a plugin identifier"),
                command: "codex".to_owned(),
                flags: vec!["--kr-gateway".to_owned()],
                enabled: true,
            }],
            ..kr_protocol::session::LaunchProfile::default()
        },
    )
    .await;
    let resolved = resolve_over(&mut wired, &["codex", "--model", "opus"], true).await;
    assert_eq!(
        resolved.bypass.0,
        Some(kr_protocol::root::CommandBypassReason::BackendUnavailable)
    );
    assert_eq!(
        resolved.arguments,
        vec!["codex".to_owned(), "--model".to_owned(), "opus".to_owned()],
        "the command name and the vector the person typed are what runs"
    );
    assert!(resolved.added.is_empty());
    assert!(
        resolved.backend.0.is_none(),
        "and no gateway is claimed for it, then or later"
    );

    // A session that is closing starts nothing new, whatever its integration last reported.
    wired
        .runtime
        .session()
        .begin_close(ClosureReason::CloseRequested);
    let refused = resolve_at(&mut wired, PromptGeneration::new(2), &["codex"], true).await;
    assert_eq!(
        refused.bypass.0,
        Some(kr_protocol::root::CommandBypassReason::SessionClosing)
    );
    assert!(refused.backend.0.is_none());
    assert_eq!(refused.arguments, vec!["codex".to_owned()]);
    wired.close().await;
}

/// KR-REQ-12.07: the three bypasses keep the invocation and get no gateway.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_bypassed_invocation_runs_as_typed_and_is_given_no_backend() {
    let mut wired = wired_profiled(
        ShellMode::Managed,
        true,
        kr_protocol::session::LaunchProfile {
            command_integrations: vec![
                kr_protocol::session::CommandIntegration {
                    plugin_id: kr_protocol::ids::PluginId::new("kalareach/codex")
                        .expect("a plugin identifier"),
                    command: "codex".to_owned(),
                    flags: vec!["--kr-gateway".to_owned()],
                    enabled: true,
                },
                kr_protocol::session::CommandIntegration {
                    plugin_id: kr_protocol::ids::PluginId::new("kalareach/opencode")
                        .expect("a plugin identifier"),
                    command: "opencode".to_owned(),
                    flags: vec!["--kr-gateway".to_owned()],
                    enabled: false,
                },
            ],
            ..kr_protocol::session::LaunchProfile::default()
        },
    )
    .await;
    for (argv, interactive, reason) in [
        (
            vec!["/usr/local/bin/codex".to_owned()],
            true,
            kr_protocol::root::CommandBypassReason::AbsolutePath,
        ),
        (
            vec!["opencode".to_owned()],
            true,
            kr_protocol::root::CommandBypassReason::Disabled,
        ),
        (
            vec!["codex".to_owned()],
            false,
            kr_protocol::root::CommandBypassReason::NotInteractive,
        ),
        (
            vec!["make".to_owned()],
            true,
            kr_protocol::root::CommandBypassReason::NotIntegrated,
        ),
    ] {
        let borrowed: Vec<&str> = argv.iter().map(String::as_str).collect();
        let resolved = resolve_over(&mut wired, &borrowed, interactive).await;
        assert_eq!(
            resolved.arguments, argv,
            "the invocation is exactly as typed"
        );
        assert!(resolved.added.is_empty());
        assert_eq!(resolved.bypass.0, Some(reason));
        assert!(
            resolved.backend.0.is_none(),
            "a bypassed invocation never gets a gateway, then or later"
        );
    }
    wired.close().await;
}

/// KR-REQ-12.07: a shell whose integration is not yet a managed root shell is never intercepted.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unmanaged_shell_is_never_intercepted() {
    let mut wired = wired_profiled(
        ShellMode::Managed,
        false,
        kr_protocol::session::LaunchProfile {
            command_integrations: vec![kr_protocol::session::CommandIntegration {
                plugin_id: kr_protocol::ids::PluginId::new("kalareach/codex")
                    .expect("a plugin identifier"),
                command: "codex".to_owned(),
                flags: vec!["--kr-gateway".to_owned()],
                enabled: true,
            }],
            ..kr_protocol::session::LaunchProfile::default()
        },
    )
    .await;
    // Registered but not qualified: the user's startup files have not finished, so the hooks
    // that make this a managed root shell are not live yet.
    let resolved = resolve_over(&mut wired, &["codex"], true).await;
    assert_eq!(resolved.arguments, vec!["codex".to_owned()]);
    assert_eq!(
        resolved.bypass.0,
        Some(kr_protocol::root::CommandBypassReason::UnmanagedShell)
    );
    assert!(resolved.backend.0.is_none());
    wired.close().await;
}

/// KR-REQ-25.05: a command block carries its exit status, duration and directory to a reader.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_command_block_reaches_the_session_read_with_its_status_duration_and_directory() {
    let mut wired = wired().await;
    let mut client = LocalClient::connect(&wired.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");

    let started = kr_protocol::root::RootCommandBlockParams {
        session_id: wired.session_id,
        prompt_generation: PromptGeneration::new(4),
        command: "cargo test".to_owned(),
        started_at_ms: kr_protocol::scalars::TimestampMs::new(1_700_000_000_000),
        duration_ms: Nullable::null(),
        exit_status: Nullable::null(),
        cwd: "/tmp/project".to_owned(),
        cwd_revision: CwdRevision::new(3),
    };
    let recorded = block_over(&mut wired, started.clone()).await;
    assert_eq!(recorded.retained.get(), 1);

    let read: kr_protocol::session::SessionReadResult = client
        .request(
            Method::SessionRead,
            &kr_protocol::session::SessionReadParams {
                session_id: wired.session_id,
            },
        )
        .await
        .expect("reaches the worker")
        .expect("reads")
        .to_typed()
        .expect("decodes");
    let running = read.last_command_block.0.expect("a block");
    assert_eq!(running.command, "cargo test");
    assert!(!running.finished(), "it is still running");

    // The same command ends. One entry per command, with what it exited with.
    let finished = kr_protocol::root::RootCommandBlockParams {
        duration_ms: Nullable::some(kr_protocol::scalars::DurationMs::new(4_200)),
        exit_status: Nullable::some(U64::new(101)),
        ..started
    };
    let recorded = block_over(&mut wired, finished).await;
    assert_eq!(recorded.retained.get(), 1, "the end replaces the start");

    let read: kr_protocol::session::SessionReadResult = client
        .request(
            Method::SessionRead,
            &kr_protocol::session::SessionReadParams {
                session_id: wired.session_id,
            },
        )
        .await
        .expect("reaches the worker")
        .expect("reads")
        .to_typed()
        .expect("decodes");
    let block = read.last_command_block.0.expect("a block");
    assert!(block.finished());
    assert!(block.completed_nonzero());
    assert_eq!(block.exit_status.0.expect("a status").get(), 101);
    assert_eq!(block.duration_ms.0.expect("a duration").get(), 4_200);
    assert_eq!(block.cwd, "/tmp/project");
    assert_eq!(block.cwd_revision, CwdRevision::new(3));
    wired.close().await;
}

// --------------------------------------------------------------------------------------------
// KR-REQ-07.84: acceptance is attributed, and an unqualified detach resolves against it.
// --------------------------------------------------------------------------------------------

/// KR-REQ-07.84.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_accepted_line_names_the_client_that_typed_it_and_an_ambiguous_one_says_so() {
    let mut wired = wired().await;
    let holder = wired.holder();
    let fence = fenced(&mut wired, 1, 1).await;
    assert_eq!(
        wired
            .runtime
            .session()
            .fence()
            .expect("a driver")
            .detach_target(),
        DetachTarget::Ambiguous(AmbiguityReason::NoAcceptedCommand)
    );
    wired
        .bridge
        .send_event(BridgeEvent::CommandAccepted(RootCommandAcceptedParams {
            session_id: wired.session_id,
            fence_id: Nullable::some(fence.fence_id),
            prompt_generation: fence.prompt_generation,
            origin: AcceptedOrigin::Fenced {
                attachment_id: holder,
                input_epoch: fence.input_epoch,
            },
        }))
        .await
        .expect("reports");
    let recorded = loop {
        match wired.next().await {
            ToBridge::EventResult { result, .. } => match *result {
                kr_shell_integration::contract::transport::EventOutcome::CommandRecorded(
                    result,
                ) => break result,
                _ => continue,
            },
            _ => continue,
        }
    };
    assert_eq!(
        recorded.origin,
        AcceptedOrigin::Fenced {
            attachment_id: holder,
            input_epoch: fence.input_epoch,
        }
    );
    assert_eq!(
        wired
            .runtime
            .session()
            .fence()
            .expect("a driver")
            .detach_target(),
        DetachTarget::Attachment(holder),
        "kr detach with no identifier targets the client that typed the line"
    );

    // A line whose input came from more than one place cannot be attributed at all.
    let fence = fenced(&mut wired, 2, 1).await;
    wired
        .bridge
        .send_event(BridgeEvent::CommandAccepted(RootCommandAcceptedParams {
            session_id: wired.session_id,
            fence_id: Nullable::some(fence.fence_id),
            prompt_generation: fence.prompt_generation,
            origin: AcceptedOrigin::Mixed,
        }))
        .await
        .expect("reports");
    tokio::time::timeout(SOON, async {
        loop {
            if wired
                .runtime
                .session()
                .fence()
                .expect("a driver")
                .detach_target()
                == DetachTarget::Ambiguous(AmbiguityReason::MixedContext)
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the mixed context was recorded");
    assert_eq!(
        DetachTarget::Ambiguous(AmbiguityReason::MixedContext).code(),
        Some(ErrorCode::AmbiguousAttachment)
    );
    wired.close().await;
}

/// KR-REQ-23.38: the session's launch profile is one of the launch's preconditions.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_profile_that_refuses_a_fenced_launch_installs_nothing() {
    let mut wired = wired_profiled(
        ShellMode::Managed,
        true,
        kr_protocol::session::LaunchProfile {
            fenced_launch: false,
            ..kr_protocol::session::LaunchProfile::default()
        },
    )
    .await;
    let mut client = LocalClient::connect(&wired.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    let _holder = holder_over(&mut client, &wired).await;
    let fence = fenced(&mut wired, 1, 1).await;

    let refused = client
        .mutate(
            Method::ShellLaunch,
            ActionId::new(kr_ipc::new_uuid()),
            wired.target(),
            &ShellLaunchParams {
                session_id: wired.session_id,
                command: LaunchCommand::Arguments(vec!["ls".to_owned()]),
                expected_prompt_generation: fence.prompt_generation,
                expected_buffer_revision: EditorBufferRevision::new(1),
                after_input: None,
            },
        )
        .await
        .expect("reaches the worker")
        .expect_err("this session's profile admits no fenced launch");
    assert_eq!(refused.code, ErrorCode::ShellIntegrationUnsupported);
    assert!(
        refused.message.contains("launch profile"),
        "the refusal names the precondition that failed: {}",
        refused.message
    );
    assert!(
        !contains(&retained(&wired.runtime.session()), b"ls"),
        "and nothing was written into the terminal"
    );
    wired.close().await;
}

/// Section 7's own instruction to a caller whose attachment this host cannot name.
const DETACH_HINT: &str = "Use kr detach --attachment <id> to detach";

/// Reads the capability the worker minted for the line it has just recorded.
async fn recorded_token(wired: &mut Wired) -> Option<String> {
    loop {
        if let ToBridge::EventResult { result, .. } = wired.next().await
            && let kr_shell_integration::contract::transport::EventOutcome::CommandRecorded(
                recorded,
            ) = *result
        {
            return recorded.detach_token.0;
        }
    }
}

/// Calls `session.detach` with whatever this caller holds.
async fn detach(
    client: &mut LocalClient,
    wired: &Wired,
    attachment_id: Nullable<AttachmentId>,
    line_token: Nullable<String>,
) -> std::result::Result<
    kr_protocol::attachment::SessionDetachResult,
    kr_protocol::error::ProtocolError,
> {
    detach_after(client, wired, attachment_id, line_token, None).await
}

/// Calls `session.detach` with whatever this caller holds and the position of the typing that the
/// detach follows.
async fn detach_after(
    client: &mut LocalClient,
    wired: &Wired,
    attachment_id: Nullable<AttachmentId>,
    line_token: Nullable<String>,
    after_input: Option<kr_protocol::input::InputBarrier>,
) -> std::result::Result<
    kr_protocol::attachment::SessionDetachResult,
    kr_protocol::error::ProtocolError,
> {
    client
        .mutate(
            Method::SessionDetach,
            ActionId::new(kr_ipc::new_uuid()),
            wired.target(),
            &kr_protocol::attachment::SessionDetachParams {
                attachment_id,
                line_token,
                after_input,
                fenced_report: false,
            },
        )
        .await
        .expect("reaches the worker")
        .map(|answered| answered.to_typed().expect("decodes"))
}

/// KR-REQ-07.84: `session.detach` with no attachment named resolves against the recorded origin.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_detach_that_names_nothing_removes_the_attachment_the_line_was_typed_from() {
    let mut wired = wired().await;
    let mut client = LocalClient::connect(&wired.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    let typist = holder_over(&mut client, &wired).await;
    let fence = fenced(&mut wired, 1, 1).await;
    wired
        .bridge
        .send_event(BridgeEvent::CommandAccepted(RootCommandAcceptedParams {
            session_id: wired.session_id,
            fence_id: Nullable::some(fence.fence_id),
            prompt_generation: fence.prompt_generation,
            origin: AcceptedOrigin::Fenced {
                attachment_id: typist,
                input_epoch: fence.input_epoch,
            },
        }))
        .await
        .expect("reports");
    let token = recorded_token(&mut wired).await;

    // A second client takes the keys while the command from that line is still running, which is
    // exactly the case section 7 refuses to let decide a detach.
    let later = holder_over(&mut client, &wired).await;
    assert_ne!(later, typist);
    assert_eq!(wired.runtime.session().lease().holder.0, Some(later));

    // A caller holding no capability is told to name the attachment, whatever it looks like.
    let refused = detach(&mut client, &wired, Nullable::null(), Nullable::null())
        .await
        .expect_err("a caller with no capability names the attachment it means");
    assert_eq!(refused.code, ErrorCode::AmbiguousAttachment);
    assert!(
        refused.message.contains(DETACH_HINT),
        "the refusal carries section 7's own instruction: {}",
        refused.message
    );

    // And one holding a capability that is not this line's is told the same.
    let refused = detach(
        &mut client,
        &wired,
        Nullable::null(),
        Nullable::some("not-a-token".to_owned()),
    )
    .await
    .expect_err("a capability this line does not hold names nothing");
    assert_eq!(refused.code, ErrorCode::AmbiguousAttachment);
    assert!(refused.message.contains(DETACH_HINT));
    assert_eq!(
        wired.runtime.session().attachments().len(),
        2,
        "and nothing was detached"
    );

    // The line's own capability names the attachment that line was typed in, not the lease holder
    // that took the keys after it.
    let detached = detach(
        &mut client,
        &wired,
        Nullable::null(),
        Nullable::some(token.expect("a capability was minted for the line")),
    )
    .await
    .expect("detaches");
    assert_eq!(detached.attachment_id, typist);
    assert!(
        wired
            .runtime
            .session()
            .attachment_capabilities(typist)
            .is_none()
    );
    wired.close().await;
}

/// Types one line from a first attachment, which is given a capability for it, and then lets a
/// second attachment take the keys. Returns the first attachment, the second and the capability.
async fn a_line_with_a_capability_and_a_later_holder(
    wired: &mut Wired,
    client: &mut LocalClient,
) -> (AttachmentId, AttachmentId, String) {
    let typist = holder_over(client, wired).await;
    let fence = fenced(wired, 1, 1).await;
    accept(wired, &fence, typist).await;
    let token = recorded_token(wired)
        .await
        .expect("a capability was minted for the line");
    let later = holder_over(client, wired).await;
    assert_ne!(later, typist);
    (typist, later, token)
}

/// The position that a request of `attachment_id` counts at the lease's current epoch.
fn barrier_at(
    wired: &Wired,
    attachment_id: AttachmentId,
    count: u64,
) -> kr_protocol::input::InputBarrier {
    kr_protocol::input::InputBarrier {
        attachment_id,
        epoch: wired.runtime.session().lease().epoch,
        count: U64::new(count),
        launch: Nullable::null(),
    }
}

/// KR-REQ-23.36: a detach that presents a line's capability and a barrier that names another
/// attachment than the one the capability resolves to is a definite refusal, whatever position the
/// barrier counts: a request orders itself after its own typing and no one else's.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_detach_by_a_capability_whose_barrier_names_another_attachment_is_refused_and_detaches_nothing()
 {
    let mut wired = wired().await;
    let mut client = LocalClient::connect(&wired.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    let (typist, later, token) =
        a_line_with_a_capability_and_a_later_holder(&mut wired, &mut client).await;

    let refused = detach_after(
        &mut client,
        &wired,
        Nullable::null(),
        Nullable::some(token),
        Some(barrier_at(&wired, later, 0)),
    )
    .await
    .expect_err("the barrier names an attachment that the capability does not");
    assert_eq!(refused.code, ErrorCode::InvalidArgument);
    assert_eq!(
        refused.message,
        kr_worker::input_domain::POSITION_NAMES_ANOTHER
    );
    assert_eq!(
        wired.runtime.session().attachments().len(),
        2,
        "nothing was detached"
    );
    assert!(
        wired
            .runtime
            .session()
            .attachment_capabilities(typist)
            .is_some(),
        "the attachment that the capability names stays"
    );
    wired.close().await;
}

/// KR-REQ-23.36: a detach that presents a line's capability and a barrier for the attachment that
/// the capability resolves to is taken, also when the keys have moved to another attachment since.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_detach_by_a_capability_whose_barrier_names_its_own_attachment_at_count_zero_is_taken() {
    let mut wired = wired().await;
    let mut client = LocalClient::connect(&wired.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    let (typist, later, token) =
        a_line_with_a_capability_and_a_later_holder(&mut wired, &mut client).await;

    let detached = detach_after(
        &mut client,
        &wired,
        Nullable::null(),
        Nullable::some(token),
        Some(barrier_at(&wired, typist, 0)),
    )
    .await
    .expect("a position that names the capability's own attachment is taken");
    assert_eq!(detached.attachment_id, typist);
    assert_eq!(
        wired.runtime.session().attachments().len(),
        1,
        "only the capability's attachment went"
    );
    assert!(
        wired
            .runtime
            .session()
            .attachment_capabilities(later)
            .is_some(),
        "the holder that came later stays"
    );
    wired.close().await;
}

/// KR-REQ-07.84: a capability from an earlier line names nothing once another line is accepted.
///
/// This is every arrangement a shell's job control can make of two attachments, at the level that
/// decides the answer. `(sleep 10; exec kr detach) &` from A followed by `fg %1` from B, a
/// background job of A's calling detach while B's line runs, and either of those with `set +m` so
/// that every child shares the shell's own process group: each one is a caller from A's line
/// asking after another line has been accepted. No reading of such a caller's process tells it
/// apart from the line running now — `exec` keeps the identifier, `fg` gives it the terminal, and
/// without job control it has the shell's own group — and none of that has to be told apart: the
/// capability A's line holds is not the one this session's current line holds, so it names
/// nothing at all.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_capability_from_an_earlier_line_names_nothing_after_another_is_accepted() {
    let mut wired = wired().await;
    let mut client = LocalClient::connect(&wired.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");

    // A types a line and is given a capability for it.
    let typist = holder_over(&mut client, &wired).await;
    let fence = fenced(&mut wired, 1, 1).await;
    accept(&mut wired, &fence, typist).await;
    let first = recorded_token(&mut wired)
        .await
        .expect("a capability for the line");

    // The next line is accepted, whatever A left running behind it.
    wired
        .bridge
        .send_event(BridgeEvent::CommandAccepted(RootCommandAcceptedParams {
            session_id: wired.session_id,
            fence_id: Nullable::some(fence.fence_id),
            prompt_generation: PromptGeneration::new(2),
            origin: AcceptedOrigin::Fenced {
                attachment_id: typist,
                input_epoch: fence.input_epoch,
            },
        }))
        .await
        .expect("reports");
    assert!(
        recorded_token(&mut wired).await.is_none(),
        "a line this host cannot attribute holds no capability"
    );

    // And A's caller, however its shell arranged the process it runs in, names nothing.
    let refused = detach(&mut client, &wired, Nullable::null(), Nullable::some(first))
        .await
        .expect_err("a capability from a line that has been replaced names nothing");
    assert_eq!(refused.code, ErrorCode::AmbiguousAttachment);
    assert!(refused.message.contains(DETACH_HINT));
    assert_eq!(
        wired.runtime.session().attachments().len(),
        1,
        "and nothing was detached"
    );
    wired.close().await;
}

/// KR-REQ-07.84: input a running command reads is not a line, and does not move the capability.
///
/// `read -e answer; kr detach` is one accepted line. The `read` builtin opens another reader and
/// the shell reports what it accepts there exactly as it reports a line, because to the editor it
/// is one. It is not: the command A typed is still running, and a detach from inside it is still
/// A's. Another attachment answering the question, under a fence of its own, changes neither the
/// record nor the capability.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn input_a_command_reads_is_not_a_line_and_leaves_the_capability_alone() {
    let mut wired = wired().await;
    let mut client = LocalClient::connect(&wired.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    let typist = holder_over(&mut client, &wired).await;
    let fence = fenced(&mut wired, 1, 1).await;
    accept(&mut wired, &fence, typist).await;
    let token = recorded_token(&mut wired)
        .await
        .expect("a capability for the line");

    // The reader leaves, which is what running the command looks like from here.
    wired
        .bridge
        .send_event(BridgeEvent::EditorLeave(RootEditorLeaveParams {
            session_id: wired.session_id,
            prompt_generation: fence.prompt_generation,
            reader_revision: ReaderRevision::new(1),
            reason: kr_protocol::root::EditorLeaveReason::CommandAccepted,
        }))
        .await
        .expect("leaves");
    until_the_reader_has_left(&wired.runtime).await;

    // The command asks its question, and another client has the keys by the time it does.
    let answerer = holder_over(&mut client, &wired).await;
    assert_ne!(answerer, typist);
    let read = fenced_read(&mut wired, 1, 2).await;
    accept(&mut wired, &read, answerer).await;
    assert!(
        recorded_token(&mut wired).await.is_none(),
        "an answer to a question is not a line, so nothing is minted for it"
    );

    // The capability the line holds is untouched, and it still names the terminal that typed it.
    let detached = detach(&mut client, &wired, Nullable::null(), Nullable::some(token))
        .await
        .expect("detaches");
    assert_eq!(
        detached.attachment_id, typist,
        "the line's own terminal goes, not the one that answered its question"
    );
    assert!(
        wired
            .runtime
            .session()
            .attachment_capabilities(typist)
            .is_none()
    );
    assert!(
        wired
            .runtime
            .session()
            .attachment_capabilities(answerer)
            .is_some(),
        "and the attachment that answered stays"
    );
    wired.close().await;
}

/// KR-REQ-07.84: a capability names nothing once its own line has finished.
///
/// Nothing else has to happen for a line to end: no second line is typed, no client takes the
/// keys, no attachment leaves. The command reports the status it exited with and the reader comes
/// back at the next prompt, and from that moment the question a bare `kr detach` asks — which
/// terminal typed the line I am running from — has no answer, because nothing is running from a
/// line any more. A caller still holding the capability that line was given is told to name the
/// attachment it means.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_capability_names_nothing_once_its_own_line_has_finished() {
    let mut wired = wired().await;
    let mut client = LocalClient::connect(&wired.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    let typist = holder_over(&mut client, &wired).await;
    let fence = fenced(&mut wired, 1, 1).await;
    accept(&mut wired, &fence, typist).await;
    let token = recorded_token(&mut wired)
        .await
        .expect("a capability for the line");

    // The command that line started ends, with the status it exited with.
    let finished = kr_protocol::root::RootCommandBlockParams {
        session_id: wired.session_id,
        prompt_generation: fence.prompt_generation,
        command: "sleep 10".to_owned(),
        started_at_ms: kr_protocol::scalars::TimestampMs::new(1_700_000_000_000),
        duration_ms: Nullable::some(kr_protocol::scalars::DurationMs::new(10_000)),
        exit_status: Nullable::some(U64::ZERO),
        cwd: "/tmp/project".to_owned(),
        cwd_revision: CwdRevision::new(1),
    };
    let recorded = block_over(&mut wired, finished).await;
    assert_eq!(recorded.retained.get(), 1);

    // No further line is accepted, and the attachment that typed the first one is still here.
    assert_eq!(wired.runtime.session().attachments().len(), 1);
    let refused = detach(
        &mut client,
        &wired,
        Nullable::null(),
        Nullable::some(token.clone()),
    )
    .await
    .expect_err("a capability whose line has finished names nothing");
    assert_eq!(refused.code, ErrorCode::AmbiguousAttachment);
    assert!(
        refused.message.contains(DETACH_HINT),
        "the refusal carries section 7's own instruction: {}",
        refused.message
    );
    assert_eq!(
        wired.runtime.session().attachments().len(),
        1,
        "and nothing was detached"
    );
    wired.close().await;
}

/// KR-REQ-07.84: a capability names nothing once the reader is back at the next prompt.
///
/// The packaged shells report no command block today, so the reader's own return is what says a
/// line is over for them: a primary prompt after the one a line was accepted at is reached only
/// once that line has finished. Nothing else changes here — one attachment, no second line, no
/// lease change — and the capability from the prompt before names nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_capability_names_nothing_once_the_reader_is_back_at_the_next_prompt() {
    let mut wired = wired().await;
    let mut client = LocalClient::connect(&wired.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    let typist = holder_over(&mut client, &wired).await;
    let fence = fenced(&mut wired, 1, 1).await;
    accept(&mut wired, &fence, typist).await;
    let token = recorded_token(&mut wired)
        .await
        .expect("a capability for the line");
    let _next = fenced(&mut wired, 2, 2).await;

    let refused = detach(&mut client, &wired, Nullable::null(), Nullable::some(token))
        .await
        .expect_err("a capability from the prompt before this one names nothing");
    assert_eq!(refused.code, ErrorCode::AmbiguousAttachment);
    assert!(refused.message.contains(DETACH_HINT));
    assert_eq!(
        wired.runtime.session().attachments().len(),
        1,
        "and nothing was detached"
    );
    wired.close().await;
}

/// KR-REQ-07.84: a session that lost its integration holds no capability.
///
/// After a loss the host is no longer told anything it can rely on: the hooks, the reader or the
/// root shell itself has gone, so it would never learn that the line the capability names had
/// ended. The capability ends with the loss, and a detach that names nothing is answered with the
/// instruction to name one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_capability_ends_with_the_integration_that_recorded_its_line() {
    let mut wired = wired().await;
    let mut client = LocalClient::connect(&wired.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    let typist = holder_over(&mut client, &wired).await;
    let fence = fenced(&mut wired, 1, 1).await;
    accept(&mut wired, &fence, typist).await;
    let token = recorded_token(&mut wired)
        .await
        .expect("a capability for the line");

    let outcome = wired
        .runtime
        .drive_fence(|driver| driver.integration_lost(IntegrationLoss::SemanticHookLoss));
    assert_eq!(
        outcome.close_session, None,
        "a live session is not closed by it"
    );

    let refused = detach(&mut client, &wired, Nullable::null(), Nullable::some(token))
        .await
        .expect_err("a capability outlives neither the reader nor the hooks that recorded it");
    assert_eq!(refused.code, ErrorCode::AmbiguousAttachment);
    assert!(refused.message.contains(DETACH_HINT));
    assert_eq!(
        wired.runtime.session().attachments().len(),
        1,
        "and nothing was detached"
    );
    wired.close().await;
}

/// Records one accepted line for this attachment and waits for the machine to take it.
async fn accept(
    wired: &mut Wired,
    fence: &kr_protocol::root::EditorFence,
    attachment_id: AttachmentId,
) {
    wired
        .bridge
        .send_event(BridgeEvent::CommandAccepted(RootCommandAcceptedParams {
            session_id: wired.session_id,
            fence_id: Nullable::some(fence.fence_id),
            prompt_generation: fence.prompt_generation,
            origin: AcceptedOrigin::Fenced {
                attachment_id,
                input_epoch: fence.input_epoch,
            },
        }))
        .await
        .expect("reports");
}

/// KR-REQ-07.84: a mixed origin is refused rather than guessed at.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_detach_that_names_nothing_is_refused_when_the_origin_was_mixed() {
    let mut wired = wired().await;
    let mut client = LocalClient::connect(&wired.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    let holder = holder_over(&mut client, &wired).await;
    let _ = holder;

    // Before any line has been accepted there is no origin, and one remaining terminal is not
    // proof that it is the one a command would have come from.
    let refused = wired
        .runtime
        .session()
        .detach_origin()
        .expect_err("a session that has accepted no line names no originating attachment");
    assert!(refused.to_string().contains("--attachment"));

    let fence = fenced(&mut wired, 1, 1).await;
    wired
        .bridge
        .send_event(BridgeEvent::CommandAccepted(RootCommandAcceptedParams {
            session_id: wired.session_id,
            fence_id: Nullable::some(fence.fence_id),
            prompt_generation: fence.prompt_generation,
            origin: AcceptedOrigin::Mixed,
        }))
        .await
        .expect("reports");
    tokio::time::timeout(SOON, async {
        loop {
            if wired
                .runtime
                .session()
                .fence()
                .expect("a driver")
                .detach_target()
                == DetachTarget::Ambiguous(AmbiguityReason::MixedContext)
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the mixed context was recorded");

    let refused = wired
        .runtime
        .session()
        .detach_origin()
        .expect_err("a mixed context cannot name one attachment");
    assert!(
        refused.to_string().contains("more than one attachment"),
        "the refusal says why: {refused}"
    );

    // And no capability was minted for it, so the method refuses it too.
    assert!(recorded_token(&mut wired).await.is_none());
    let refused = detach(&mut client, &wired, Nullable::null(), Nullable::null())
        .await
        .expect_err("a mixed context cannot name one attachment");
    assert_eq!(refused.code, ErrorCode::AmbiguousAttachment);
    assert_eq!(
        wired.runtime.session().attachments().len(),
        1,
        "and nothing was detached"
    );
    wired.close().await;
}

// --------------------------------------------------------------------------------------------
// KR-REQ-07.32, KR-REQ-07.33, KR-REQ-07.83, KR-REQ-23.38, KR-REQ-23.54: the launch transaction.
// --------------------------------------------------------------------------------------------

/// A launch the reader has not answered is work this host has outstanding.
///
/// Section 9's sleep demand reads it, so it has to survive the revocation A-17 sends at 250 ms:
/// that bounds how long input is held, not how long the reader may take to decide. What ends it
/// is the reader's answer, the bridge going, or the session closing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unanswered_launch_is_outstanding_through_its_revocation_and_ends_with_the_answer() {
    let mut wired = wired().await;
    let mut client = LocalClient::connect(&wired.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    let _holder = holder_over(&mut client, &wired).await;
    assert_eq!(
        wired.runtime.session().outstanding_launches(),
        Some(0),
        "a managed session with nothing in flight says none, which is not the same as saying \
         nothing"
    );

    let fence = fenced(&mut wired, 1, 1).await;
    let params = ShellLaunchParams {
        session_id: wired.session_id,
        command: LaunchCommand::Arguments(vec!["ls".to_owned()]),
        expected_prompt_generation: fence.prompt_generation,
        expected_buffer_revision: EditorBufferRevision::new(1),
        after_input: None,
    };
    let target = wired.target();
    let calling = tokio::spawn(async move {
        client
            .mutate(
                Method::ShellLaunch,
                ActionId::new(kr_ipc::new_uuid()),
                target,
                &params,
            )
            .await
    });
    let request = loop {
        match wired.next().await {
            ToBridge::Request { request, .. } => match *request {
                WorkerRequest::Launch(request) => break request,
                _ => continue,
            },
            _ => continue,
        }
    };
    assert_eq!(
        wired.runtime.session().outstanding_launches(),
        Some(1),
        "the reader has it and the caller is waiting"
    );

    // The revocation comes and goes. The launch is still with the reader, and the caller is still
    // waiting for its decision, so it is still outstanding.
    wired.pass(THE_HOLD);
    let revoked = tokio::time::timeout(SOON, async {
        loop {
            if matches!(wired.next().await, ToBridge::LaunchRevoked { .. }) {
                return;
            }
        }
    })
    .await;
    assert!(
        revoked.is_ok(),
        "the hold expired and the launch was revoked"
    );
    assert_eq!(
        wired.runtime.session().outstanding_launches(),
        Some(1),
        "a revocation bounds the hold on input, not the reader's decision"
    );

    // The reader decides, the caller is answered, and nothing is outstanding.
    wired
        .bridge
        .answer(
            kr_protocol::ids::RequestId::new(0),
            BridgeAnswer::Launch(LaunchDecision::Rejected(LaunchRejection {
                transaction: request.transaction,
                reason: LaunchRejectionReason::Revoked,
                fence_id: request.fence_id,
                prompt_generation: fence.prompt_generation,
                buffer_revision: EditorBufferRevision::new(1),
            })),
        )
        .await
        .expect("answers");
    let _ = tokio::time::timeout(SOON, calling).await.expect("answered");
    tokio::time::timeout(SOON, async {
        loop {
            if wired.runtime.session().outstanding_launches() == Some(0) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the reader's answer ended it");

    // And a session with no managed editor says nothing at all, which is a different answer from
    // saying none.
    let stock = wired_with(ShellMode::NativeCompat, false).await;
    assert_eq!(stock.runtime.session().outstanding_launches(), None);
    stock.close().await;
    wired.close().await;
}

/// A bridge that goes takes every launch it was deciding with it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lost_bridge_leaves_no_launch_outstanding() {
    let mut wired = wired().await;
    let mut client = LocalClient::connect(&wired.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    let _holder = holder_over(&mut client, &wired).await;
    let fence = fenced(&mut wired, 1, 1).await;
    let params = ShellLaunchParams {
        session_id: wired.session_id,
        command: LaunchCommand::Arguments(vec!["ls".to_owned()]),
        expected_prompt_generation: fence.prompt_generation,
        expected_buffer_revision: EditorBufferRevision::new(1),
        after_input: None,
    };
    let target = wired.target();
    let calling = tokio::spawn(async move {
        client
            .mutate(
                Method::ShellLaunch,
                ActionId::new(kr_ipc::new_uuid()),
                target,
                &params,
            )
            .await
    });
    loop {
        if let ToBridge::Request { request, .. } = wired.next().await
            && matches!(*request, WorkerRequest::Launch(_))
        {
            break;
        }
    }
    assert_eq!(wired.runtime.session().outstanding_launches(), Some(1));

    let _ = wired
        .runtime
        .drive_fence(|driver| driver.integration_lost(IntegrationLoss::BridgeDisconnected));
    let _ = tokio::time::timeout(SOON, calling)
        .await
        .expect("the caller is answered rather than left waiting");
    assert_eq!(
        wired.runtime.session().outstanding_launches(),
        Some(0),
        "a bridge that has gone is deciding nothing"
    );
    wired.close().await;
}

/// KR-REQ-07.32, KR-REQ-23.38: a launch reaches the reader's mailbox and nothing else.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_launch_is_installed_through_the_reader_and_never_written_into_the_terminal() {
    let mut wired = wired().await;
    let mut client = LocalClient::connect(&wired.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    let holder = holder_over(&mut client, &wired).await;
    let fence = fenced(&mut wired, 1, 1).await;
    let params = ShellLaunchParams {
        session_id: wired.session_id,
        command: LaunchCommand::Arguments(vec![
            "git".to_owned(),
            "commit".to_owned(),
            "-m".to_owned(),
            "it's done".to_owned(),
        ]),
        expected_prompt_generation: fence.prompt_generation,
        expected_buffer_revision: EditorBufferRevision::new(1),
        after_input: None,
    };
    let target = wired.target();
    // The caller's connection is handed back with its answer and kept until the case ends: it is
    // the lease holder's, and the keys typed below are accepted only while it holds them.
    let calling = tokio::spawn(async move {
        let outcome = client
            .mutate(
                Method::ShellLaunch,
                ActionId::new(kr_ipc::new_uuid()),
                target,
                &params,
            )
            .await;
        (client, outcome)
    });
    let request = loop {
        match wired.next().await {
            ToBridge::Request { request, .. } => match *request {
                WorkerRequest::Launch(request) => break request,
                _ => continue,
            },
            _ => continue,
        }
    };
    assert_eq!(
        request.command,
        LaunchCommand::Arguments(vec![
            "git".to_owned(),
            "commit".to_owned(),
            "-m".to_owned(),
            "it's done".to_owned(),
        ]),
        "the argument vector reaches the reader literally"
    );
    assert_eq!(request.fence_id, fence.fence_id);
    assert_eq!(request.expected_cwd_revision, CwdRevision::new(1));
    assert!(request.deadline_ms.get() <= 200);
    wired
        .bridge
        .answer(
            kr_protocol::ids::RequestId::new(0),
            BridgeAnswer::Launch(LaunchDecision::Accepted(LaunchAccepted {
                transaction: request.transaction,
                installed: request.command.clone(),
                fence_id: request.fence_id,
                prompt_generation: fence.prompt_generation,
                buffer_revision: EditorBufferRevision::new(2),
                reader_revision: ReaderRevision::new(1),
            })),
        )
        .await
        .expect("installs");
    let (_client, outcome) = tokio::time::timeout(SOON, calling)
        .await
        .expect("the caller was answered")
        .expect("joins");
    let outcome = outcome.expect("reaches the worker").expect("installed");
    let result: ShellLaunchResult = outcome.to_typed().expect("a launch result");
    assert_eq!(result.fence_id, fence.fence_id);
    assert_eq!(result.buffer_revision, EditorBufferRevision::new(2));

    // Nothing of the launch went into the terminal. The shell here echoes what it is given, and a
    // key typed after the launch is echoed after anything the launch had written, so once that key
    // is back the retained output holds all that the launch could have put there.
    type_keys(&wired, holder, 0, b"kr-after-the-launch\n");
    echoed(&wired.runtime, b"kr-after-the-launch").await;
    let seen = retained(&wired.runtime.session());
    for word in ["git", "commit", "it's done"] {
        assert!(
            !contains(&seen, word.as_bytes()),
            "the launch reached the terminal ({word:?}): {}",
            String::from_utf8_lossy(&seen)
        );
    }
    wired.close().await;
}

/// KR-REQ-07.83, KR-REQ-23.54: a buffer that moved is DRAFT_CONFLICT, not a second install.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_intervening_local_edit_is_a_draft_conflict() {
    let mut wired = wired().await;
    let mut client = LocalClient::connect(&wired.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    let _holder = holder_over(&mut client, &wired).await;
    let fence = fenced(&mut wired, 1, 1).await;
    let params = ShellLaunchParams {
        session_id: wired.session_id,
        command: LaunchCommand::QuotedCommand("cargo test".to_owned()),
        expected_prompt_generation: fence.prompt_generation,
        expected_buffer_revision: EditorBufferRevision::new(1),
        after_input: None,
    };
    let target = wired.target();
    let calling = tokio::spawn(async move {
        client
            .mutate(
                Method::ShellLaunch,
                ActionId::new(kr_ipc::new_uuid()),
                target,
                &params,
            )
            .await
    });
    let request = loop {
        match wired.next().await {
            ToBridge::Request { request, .. } => match *request {
                WorkerRequest::Launch(request) => break request,
                _ => continue,
            },
            _ => continue,
        }
    };
    wired
        .bridge
        .answer(
            kr_protocol::ids::RequestId::new(0),
            BridgeAnswer::Launch(LaunchDecision::Rejected(LaunchRejection {
                transaction: request.transaction,
                fence_id: request.fence_id,
                reason: LaunchRejectionReason::BufferRevisionMismatch,
                prompt_generation: fence.prompt_generation,
                buffer_revision: EditorBufferRevision::new(9),
            })),
        )
        .await
        .expect("refuses");
    let error = tokio::time::timeout(SOON, calling)
        .await
        .expect("the caller was answered")
        .expect("joins")
        .expect("reaches the worker")
        .expect_err("refused");
    assert_eq!(error.code, ErrorCode::DraftConflict);
    wired.close().await;
}

/// KR-REQ-23.54: a command that holds a NUL is refused before the reader is asked.
///
/// Every shell and every exec reads a NUL as the end of a string, so the command the person would
/// see run is not the one named. The same is refused in an argument vector and in a command the
/// caller already quoted, and the reader is asked about neither.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_launch_that_holds_a_nul_is_refused_and_the_reader_is_never_asked() {
    for command in [
        LaunchCommand::Arguments(vec!["ls".to_owned(), "a\0b".to_owned()]),
        LaunchCommand::Arguments(vec!["l\0s".to_owned()]),
        LaunchCommand::QuotedCommand("echo a\0b".to_owned()),
    ] {
        let mut wired = wired().await;
        let mut client = LocalClient::connect(&wired.endpoint, LocalClientKind::Cli, build())
            .await
            .expect("connects");
        let _holder = holder_over(&mut client, &wired).await;
        let fence = fenced(&mut wired, 1, 1).await;
        let params = ShellLaunchParams {
            session_id: wired.session_id,
            command: command.clone(),
            expected_prompt_generation: fence.prompt_generation,
            expected_buffer_revision: EditorBufferRevision::new(1),
            after_input: None,
        };
        let target = wired.target();
        let calling = tokio::spawn(async move {
            client
                .mutate(
                    Method::ShellLaunch,
                    ActionId::new(kr_ipc::new_uuid()),
                    target,
                    &params,
                )
                .await
        });
        let error = tokio::time::timeout(SOON, calling)
            .await
            .unwrap_or_else(|_| panic!("{command:?} was not answered: it is with the reader"))
            .expect("joins")
            .expect("reaches the worker")
            .expect_err("refused");
        assert_eq!(error.code, ErrorCode::InvalidArgument, "{command:?}");
        assert_eq!(
            wired.runtime.session().outstanding_launches(),
            Some(0),
            "{command:?} was handed to the reader"
        );
        wired.close().await;
    }
}

/// KR-REQ-07.83, decision A-17: a reader that never answers leaves the outcome unknown, and the
/// held input is released rather than lost.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_launch_the_reader_never_answers_revokes_and_reports_what_it_can() {
    let mut wired = wired().await;
    let mut client = LocalClient::connect(&wired.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    let _holder = holder_over(&mut client, &wired).await;
    let fence = fenced(&mut wired, 1, 1).await;
    let params = ShellLaunchParams {
        session_id: wired.session_id,
        command: LaunchCommand::QuotedCommand("cargo test".to_owned()),
        expected_prompt_generation: fence.prompt_generation,
        expected_buffer_revision: EditorBufferRevision::new(1),
        after_input: None,
    };
    let target = wired.target();
    let calling = tokio::spawn(async move {
        client
            .mutate(
                Method::ShellLaunch,
                ActionId::new(kr_ipc::new_uuid()),
                target,
                &params,
            )
            .await
    });
    // The worker revokes at its own deadline and waits for the reader's word.
    loop {
        match wired.next().await {
            ToBridge::Request { request, .. } if matches!(*request, WorkerRequest::Launch(_)) => {
                break;
            }
            _ => continue,
        }
    }
    wired.pass(THE_HOLD);
    let revoked = loop {
        match wired.next().await {
            ToBridge::LaunchRevoked { reason, .. } => break reason,
            _ => continue,
        }
    };
    assert_eq!(revoked, LaunchRejectionReason::Timeout);
    // The reader is gone, so nothing can say whether a command reached the editor.
    let _ = wired
        .runtime
        .drive_fence(|driver| driver.integration_lost(IntegrationLoss::BridgeDisconnected));
    let error = tokio::time::timeout(SOON, calling)
        .await
        .expect("the caller was answered")
        .expect("joins")
        .expect("reaches the worker")
        .expect_err("refused");
    assert_eq!(
        error.code,
        ErrorCode::OutcomeUnknown,
        "a command that may be in the editor is never reported as not installed"
    );
    wired.close().await;
}

/// KR-REQ-07.20, KR-ACC-035: `native_compat` claims none of this and installs nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stock_shell_session_claims_no_managed_editor() {
    let temp = kr_ipc::testing::TempHost::create();
    let config = configuration(&temp, ShellMode::NativeCompat);
    let mut session = Session::open(config).expect("opens");
    session.launch().expect("launches");
    assert!(
        session.fence().is_none(),
        "a stock shell registers no root editor"
    );
    assert!(!ShellMode::NativeCompat.claims_managed_editor());
    assert!(ShellMode::Managed.claims_managed_editor());
    let runtime = Arc::new(
        SessionRuntime::start(
            session,
            std::sync::Arc::new(kr_ipc::clock::SystemSharedClock),
        )
        .expect("starts"),
    );
    runtime.close(ClosureReason::CloseRequested).1.release();
    let _ = tokio::time::timeout(Duration::from_secs(30), runtime.wait_closed()).await;
}

/// Section 7 paragraph 4: nothing external reaches the terminal before the bridge is authenticated.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_managed_session_takes_no_input_before_its_bridge_has_authenticated() {
    let temp = kr_ipc::testing::TempHost::create();
    let config = configuration(&temp, ShellMode::Managed);
    let session_id = config.session_id;
    let mut session = Session::open(config).expect("opens the session");
    session.launch().expect("launches the shell");
    session.install_fence(FenceDriver::new(
        session_id,
        LeaseView::unheld(InputLeaseEpoch::new(0)),
        Arc::new(SystemContinuousClock::new()),
    ));
    let params = terminal(session_id);
    let holder = AttachmentId::new(kr_ipc::new_uuid());
    session
        .attach(&params, params.requested.clone(), holder)
        .expect("attaches");
    session
        .acquire_input(holder, ConnectionId::new(kr_ipc::new_uuid()), None)
        .expect("takes the keys");
    let epoch = session.lease().epoch.get();

    // A whole frame is refused, and so is one that is only part of a delimiter: a refusal that let
    // the recogniser keep the prefix would leave the session inside a paste nothing opened. A
    // refused frame takes no sequence number, so each is offered at the first one.
    for bytes in [b"\x1b[200~".as_slice(), b"\x1b".as_slice()] {
        let error = session
            .write_input(holder, epoch, 0, bytes, None, std::time::Instant::now())
            .expect_err("refused before the bridge authenticated");
        assert!(
            matches!(
                error,
                kr_worker::error::WorkerError::PreconditionFailed { .. }
            ),
            "{error}"
        );
    }
    assert!(
        retained(&session).is_empty(),
        "and nothing reached the terminal"
    );
    assert_eq!(
        session.expire_paste_prefix(std::time::Instant::now()),
        0,
        "the recogniser is holding nothing, so no prefix is waiting on a timer"
    );

    let runtime = Arc::new(
        SessionRuntime::start(
            session,
            std::sync::Arc::new(kr_ipc::clock::SystemSharedClock),
        )
        .expect("starts"),
    );
    runtime.close(ClosureReason::CloseRequested).1.release();
    let _ = tokio::time::timeout(Duration::from_secs(30), runtime.wait_closed()).await;
}

/// KR-REQ-07.22: a loss before the session has qualified closes the session that was being made.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_integration_failure_before_qualification_closes_the_creating_session() {
    let wired = wired_with(ShellMode::Managed, false).await;
    {
        let session = wired.runtime.session();
        let driver = session.fence().expect("a driver");
        assert!(
            !driver.phase().reports_ready(),
            "a session whose startup files have not finished is not ready"
        );
        assert!(
            driver.phase().accepts_external_input(),
            "an authenticated bridge is enough for a startup prompt to read its input"
        );
        assert!(!driver.phase().permits_launch());
    }
    let outcome = wired
        .runtime
        .drive_fence(|driver| driver.integration_lost(IntegrationLoss::PostStartupFailure));
    assert_eq!(
        outcome.close_session,
        Some(IntegrationLoss::PostStartupFailure)
    );
    // A close always spends the worker's drain, and one whose shell has not ended when it is asked
    // spends the grace period before it forces it. Thirty seconds is the allowance this file's
    // other waits for a close use: a close that takes longer fails the case, whether it comes late
    // or never.
    let record = tokio::time::timeout(Duration::from_secs(30), wired.runtime.wait_closed())
        .await
        .expect("the session closed");
    assert_eq!(record.reason, ClosureReason::RootLaunchFailed);
}

/// KR-REQ-07.24: a live session that loses its hooks keeps the fail-safe gesture and nothing else.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_live_session_that_loses_its_hooks_stops_attributing_and_stops_installing() {
    let mut wired = wired().await;
    let _holder = wired.holder();
    let _fence = fenced(&mut wired, 1, 1).await;
    let outcome = wired
        .runtime
        .drive_fence(|driver| driver.integration_lost(IntegrationLoss::SemanticHookLoss));
    assert_eq!(
        outcome.close_session, None,
        "a live session is not closed by it"
    );
    {
        let session = wired.runtime.session();
        let driver = session.fence().expect("a driver");
        assert!(!driver.phase().permits_launch());
        assert!(!driver.phase().permits_attribution());
        assert!(!driver.phase().retains_fence());
        assert!(
            driver.phase().consumes_eligible_eof(),
            "the pre-EOF hook stays fail-safe"
        );
        assert!(driver.fence().is_none(), "the fence went with the hooks");
        assert_eq!(
            driver.state(),
            FenceState::Outside,
            "the reader the session can no longer speak for is deregistered"
        );
    }

    // And a takeover afterwards starts no exchange, so no fence is published and no detach proof is
    // handed out by a session the phase says is degraded.
    let second = AttachmentId::new(kr_ipc::new_uuid());
    {
        let params = terminal(wired.session_id);
        let mut session = wired.runtime.session();
        session
            .attach(&params, params.requested.clone(), second)
            .expect("attaches");
        session
            .acquire_input(second, ConnectionId::new(kr_ipc::new_uuid()), None)
            .expect("takes the keys");
    }
    // The loss itself tells the bridge its fence has gone, which is a frame. What must not appear
    // is another exchange or another published fence.
    while let Ok(Ok(frame)) =
        tokio::time::timeout(Duration::from_millis(400), wired.bridge.recv()).await
    {
        match frame {
            ToBridge::Request { request, .. } => assert!(
                !matches!(*request, WorkerRequest::Fence(_)),
                "a degraded session asks the reader for no fence"
            ),
            ToBridge::FencePublished(publication) => assert!(
                !matches!(
                    publication,
                    kr_protocol::root::FencePublication::Published(_)
                ),
                "and publishes none"
            ),
            ToBridge::EventResult { .. } | ToBridge::LaunchRevoked { .. } => {}
        }
    }
    assert!(
        wired
            .runtime
            .session()
            .fence()
            .expect("a driver")
            .fence()
            .is_none(),
        "and publishes no fence"
    );
    wired.close().await;
}

/// A-17: input a client's own request released reaches the terminal on that request's boundary.
///
/// The hold has a deadline, and every stimulus sweeps it. A request from a client can therefore be
/// what expires a hold, and the batches it releases are the application's from that moment: a
/// session that queued them and then waited for something else to come along would be holding
/// input nobody is holding it for.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_request_that_expires_a_hold_delivers_what_it_released() {
    let wired = unpumped().await;
    // One client, which holds the keys and later asks for the launch: a launch belongs to the
    // attachment that holds the lease, and a second attachment taking the keys would discard what
    // the first one had handed over rather than release it.
    let mut client = LocalClient::connect(&wired.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    let attached: kr_protocol::attachment::SessionAttachResult = client
        .mutate(
            Method::SessionAttach,
            ActionId::new(kr_ipc::new_uuid()),
            wired.target(),
            &terminal(wired.session_id),
        )
        .await
        .expect("reaches the worker")
        .expect("attaches")
        .to_typed()
        .expect("decodes");
    let holder = attached.attachment.attachment_id;
    client
        .mutate(
            Method::InputAcquire,
            ActionId::new(kr_ipc::new_uuid()),
            wired.target(),
            &kr_protocol::input::InputAcquireParams {
                session_id: wired.session_id,
                attachment_id: holder,
                expected_epoch: Nullable::null(),
            },
        )
        .await
        .expect("reaches the worker")
        .expect("takes the keys");

    let epoch = wired.runtime.session().lease().epoch.get();
    {
        // A reader enters, which starts an exchange nothing will answer: this session has no bridge.
        let mut session = wired.runtime.session();
        let mut driver = session.fence_mut().expect("a driver");
        let _ = driver.bridge_event(
            kr_protocol::ids::RequestId::new(2),
            &enter(wired.session_id, 1, 1),
        );
        drop(driver);
        session
            .write_input(holder, epoch, 0, b"held\n", None, std::time::Instant::now())
            .expect("accepted");
        assert_eq!(
            session.fence().expect("a driver").held().len(),
            1,
            "the exchange is in flight, so the batch waits"
        );
    }
    assert!(
        !contains(&retained(&wired.runtime.session()), b"held"),
        "and nothing has reached the terminal"
    );

    // The deadline passes with nothing else running. The next stimulus is this client's own launch,
    // which the machine refuses because no fence was ever published.
    wired.clock.advance(Duration::from_millis(400));
    let refused = client
        .mutate(
            Method::ShellLaunch,
            ActionId::new(kr_ipc::new_uuid()),
            wired.target(),
            &kr_protocol::root::ShellLaunchParams {
                session_id: wired.session_id,
                command: kr_protocol::root::LaunchCommand::Arguments(vec!["ls".to_owned()]),
                expected_prompt_generation: PromptGeneration::new(1),
                expected_buffer_revision: EditorBufferRevision::new(1),
                after_input: None,
            },
        )
        .await
        .expect("reaches the worker")
        .expect_err("no fence is published, so nothing is installed");
    assert_eq!(refused.code, ErrorCode::EditorBusy, "{refused}");

    // What the machine let go of on that boundary is the application's, with nothing else running.
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        if contains(&retained(&wired.runtime.session()), b"held") {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the released input never reached the terminal"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    wired.close().await;
}

/// KR-PERF-002: a keystroke that expires a hold queues its own bytes on its own boundary.
///
/// The exchange a reader transition started is past its deadline while something else holds the
/// session, and the next keystroke sweeps it: the machine releases what it held, says the editor
/// was busy, and forwards the keystroke. The session is not there to carry out the event, and the
/// bytes behind it must not wait for it, or the keystroke after it would reach the application
/// first. What the application was handed is read without the session: from the file it keeps, or
/// where a Windows pseudo-console would hold a lone Escape back, from what the terminal's writer
/// wrote.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_keystroke_that_expires_a_hold_reaches_the_terminal_in_order_while_the_session_is_held() {
    let kept = tempfile::tempdir().expect("a directory for what the application keeps");
    let received = kept.path().join("received");
    let wired = unpumped_running(&format!(
        "stty raw -echo; exec tee {}",
        kr_worker::testing::shell_quoted(&received)
    ))
    .await;
    let mut client = LocalClient::connect(&wired.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    let attached: kr_protocol::attachment::SessionAttachResult = client
        .mutate(
            Method::SessionAttach,
            ActionId::new(kr_ipc::new_uuid()),
            wired.target(),
            &terminal(wired.session_id),
        )
        .await
        .expect("reaches the worker")
        .expect("attaches")
        .to_typed()
        .expect("decodes");
    let holder = attached.attachment.attachment_id;
    let acquired = client
        .mutate(
            Method::InputAcquire,
            ActionId::new(kr_ipc::new_uuid()),
            wired.target(),
            &kr_protocol::input::InputAcquireParams {
                session_id: wired.session_id,
                attachment_id: holder,
                expected_epoch: Nullable::null(),
            },
        )
        .await
        .expect("reaches the worker")
        .expect("takes the keys");
    let epoch = acquired
        .to_typed::<kr_protocol::input::InputAcquireResult>()
        .expect("decodes")
        .lease
        .epoch;
    let mut events = wired
        .runtime
        .session()
        .subscribe(holder)
        .expect("subscribes");
    {
        // A reader enters, which starts an exchange nothing will answer: this session has no
        // bridge. What is typed meanwhile waits for it.
        let mut session = wired.runtime.session();
        let mut driver = session.fence_mut().expect("a driver");
        let _ = driver.bridge_event(
            kr_protocol::ids::RequestId::new(2),
            &enter(wired.session_id, 1, 1),
        );
        drop(driver);
        session
            .write_input(
                holder,
                epoch.get(),
                0,
                b"held\n",
                None,
                std::time::Instant::now(),
            )
            .expect("accepted");
        assert_eq!(session.fence().expect("a driver").held().len(), 1);
    }

    // Something takes the session and keeps it, as a mutation committing to a busy disk does.
    let (held, release) = wired.runtime.hold_the_session();
    held.await.expect("the session is held");
    wired.clock.advance(Duration::from_millis(400));

    for (sequence, bytes) in [(1_u64, &b"a"[..]), (2, &b"b"[..])] {
        let accepted: Result<kr_protocol::input::InputWriteResult, _> = client
            .request(
                Method::InputWrite,
                &kr_protocol::input::InputWriteParams {
                    session_id: wired.session_id,
                    attachment_id: holder,
                    epoch,
                    sequence: kr_protocol::ids::InputSequence::new(sequence),
                    input: kr_protocol::input::InputContent::Bytes {
                        bytes: kr_protocol::scalars::Bytes::new(bytes.to_vec()),
                    },
                },
            )
            .await
            .expect("reaches the worker")
            .map(|value| value.to_typed().expect("decodes"));
        accepted.expect("the keystroke is accepted while the session is held");
    }

    // Everything the application was typed reaches it, in order, with the session still held.
    let handed = || -> Vec<u8> {
        #[cfg(windows)]
        {
            wired
                .runtime
                .input()
                .terminal_writes()
                .into_iter()
                .filter(|write| write.of_a_lease)
                .flat_map(|write| write.bytes)
                .collect()
        }
        #[cfg(not(windows))]
        {
            std::fs::read(&received).unwrap_or_default()
        }
    };
    let reached = tokio::time::timeout(SOON, async {
        while handed() != b"held\nab" {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    let seen = handed();
    release.send(()).expect("lets the session go");
    assert!(
        reached.is_ok(),
        "the keystrokes were left behind the session, or passed one another: the application \
         has {:?}",
        String::from_utf8_lossy(&seen)
    );

    // And the client is still told the editor was busy, once the session is free.
    let busy = tokio::time::timeout(SOON, async {
        loop {
            match events.recv().await {
                Some(kr_worker::output::OutputDelivery::EditorBusy(event)) => return Some(*event),
                Some(_) => {}
                None => return None,
            }
        }
    })
    .await
    .expect("an attachment event")
    .expect("the stream stayed open");
    assert_eq!(busy.attachment_id, holder);
    assert_eq!(busy.released_input_bytes.get(), b"held\n".len() as u64);
    wired.close().await;
}

/// A-17 again, on the interrupt's own boundary.
///
/// An interrupt is not held behind a reader transition, and the sweep it performs on the way can
/// let go of input that was. Those bytes are the application's from that moment: they reach it on
/// the interrupt's own boundary rather than waiting for whatever happens next.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg_attr(
    windows,
    ignore = "on Windows the native interrupt ends the shell this case runs: a console control event interrupts its read, the loop ends and the shell exits with status 0, where a Unix shell that ignores SIGINT keeps reading, so the session is closed before it echoes what the sweep released"
)]
async fn an_interrupt_delivers_what_its_own_sweep_released() {
    let wired = unpumped().await;
    let mut client = LocalClient::connect(&wired.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    let attached: kr_protocol::attachment::SessionAttachResult = client
        .mutate(
            Method::SessionAttach,
            ActionId::new(kr_ipc::new_uuid()),
            wired.target(),
            &terminal(wired.session_id),
        )
        .await
        .expect("reaches the worker")
        .expect("attaches")
        .to_typed()
        .expect("decodes");
    let holder = attached.attachment.attachment_id;
    client
        .mutate(
            Method::InputAcquire,
            ActionId::new(kr_ipc::new_uuid()),
            wired.target(),
            &kr_protocol::input::InputAcquireParams {
                session_id: wired.session_id,
                attachment_id: holder,
                expected_epoch: Nullable::null(),
            },
        )
        .await
        .expect("reaches the worker")
        .expect("takes the keys");

    let epoch = wired.runtime.session().lease().epoch.get();
    {
        let mut session = wired.runtime.session();
        let mut driver = session.fence_mut().expect("a driver");
        let _ = driver.bridge_event(
            kr_protocol::ids::RequestId::new(2),
            &enter(wired.session_id, 1, 1),
        );
        drop(driver);
        session
            .write_input(
                holder,
                epoch,
                0,
                b"waited\n",
                None,
                std::time::Instant::now(),
            )
            .expect("accepted");
    }
    assert!(!contains(&retained(&wired.runtime.session()), b"waited"));

    wired.clock.advance(Duration::from_millis(400));
    client
        .mutate(
            Method::InputInterrupt,
            ActionId::new(kr_ipc::new_uuid()),
            wired.target(),
            &kr_protocol::input::InputInterruptParams {
                session_id: wired.session_id,
                attachment_id: holder,
                epoch: kr_protocol::ids::InputLeaseEpoch::new(epoch),
                action: kr_protocol::input::InterruptAction::NativeInterrupt,
            },
        )
        .await
        .expect("reaches the worker")
        .expect("the holder interrupts at the epoch it holds");

    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        if contains(&retained(&wired.runtime.session()), b"waited") {
            break;
        }
        if std::time::Instant::now() >= deadline {
            // Each of these takes the session's lock, and holds it only until the line ends.
            let state = wired.runtime.state();
            let closure = wired
                .runtime
                .session()
                .closure()
                .map(|record| (record.reason, record.root_exit_code));
            let output = retained(&wired.runtime.session());
            panic!(
                "the interrupt kept what its own sweep released; the session is {state:?} \
                 (closure {closure:?}) and the retained output is {}",
                String::from_utf8_lossy(&output).escape_debug()
            );
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    wired.close().await;
}

/// KR-REQ-07.79: a retry happens at the reader's next idle callback, and waits for a drain.
///
/// The machine's own deadlines pass only when the test moves its clock, so the fence the reader is
/// asked for cannot time out before this test has answered it, however long that takes here.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_withheld_fence_is_retried_at_the_next_idle_callback() {
    let clock = Arc::new(kr_transport::clock::ManualClock::new());
    let mut wired = wired_holding_fences(&clock, None).await;
    let _holder = wired.holder();
    wired
        .bridge
        .send_event(enter(wired.session_id, 1, 1))
        .await
        .expect("enters");
    let asked = loop {
        match wired.next().await {
            ToBridge::Request { request, .. } => match *request {
                WorkerRequest::Fence(params) => break params,
                _ => continue,
            },
            _ => continue,
        }
    };
    // The reader answers with queues that are not clear. A retry never discards them.
    wired
        .bridge
        .answer(
            kr_protocol::ids::RequestId::new(0),
            BridgeAnswer::Fence(RootEditorFenceResult::Acknowledged(FenceAcknowledgement {
                fence_id: asked.fence_id,
                prompt_generation: asked.prompt_generation,
                reader_revision: asked.reader_revision,
                reader_context: ReaderContext::Primary,
                queues: QueueDrainReport {
                    tty_typeahead_drained: false,
                    macro_input_drained: true,
                    partial_key_drained: true,
                },
                snapshot: KeyQueueSnapshot::drained(),
                editor: editor_state(true, 1),
                cwd_revision: CwdRevision::new(1),
            })),
        )
        .await
        .expect("acknowledges");
    let withheld = loop {
        match wired.next().await {
            ToBridge::FencePublished(publication) => break publication,
            _ => continue,
        }
    };
    assert!(
        matches!(
            withheld,
            kr_protocol::root::FencePublication::Withheld {
                reason: kr_protocol::root::WithheldReason::QueuesNotDrained,
                ..
            }
        ),
        "{withheld:?}"
    );
    // The reader goes idle: that is one of the three points a withheld fence is retried at.
    wired
        .bridge
        .send_event(idle(wired.session_id, 1, 1))
        .await
        .expect("idles");
    let retried = loop {
        match wired.next().await {
            ToBridge::Request { request, .. } => match *request {
                WorkerRequest::Fence(params) => break params,
                _ => continue,
            },
            _ => continue,
        }
    };
    assert_eq!(retried.cause, kr_protocol::root::FenceCause::Retry);
    assert_ne!(retried.fence_id, asked.fence_id);
    let _ = EditorBusyReason::FenceExchangeTimedOut;
    let _ = InputRef::new("unused");
    wired.close().await;
}

// --------------------------------------------------------------------------------------------
// KR-REQ-07.79, KR-REQ-07.82: what happens to a client's keystrokes while a fence is being made.
// --------------------------------------------------------------------------------------------

/// KR-REQ-07.79: the held input reaches the terminal in its original order, and the client is told.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn held_input_reaches_the_terminal_in_order_and_the_client_hears_why_it_waited() {
    let mut wired = wired().await;
    let holder = wired.holder();
    let mut events = {
        let mut session = wired.runtime.session();
        session.subscribe(holder).expect("subscribes")
    };
    // A reader starts and never answers the exchange, so everything typed is held.
    wired
        .bridge
        .send_event(enter(wired.session_id, 1, 1))
        .await
        .expect("enters");
    loop {
        match wired.next().await {
            ToBridge::Request { request, .. } => match *request {
                WorkerRequest::Fence(_) => break,
                _ => continue,
            },
            _ => continue,
        }
    }
    let epoch = wired.runtime.session().lease().epoch.get();
    for (sequence, bytes) in [b"first\n".as_slice(), b"second\n".as_slice()]
        .into_iter()
        .enumerate()
    {
        let mut session = wired.runtime.session();
        session
            .write_input(
                holder,
                epoch,
                sequence as u64,
                bytes,
                None,
                std::time::Instant::now(),
            )
            .expect("accepted");
        assert_eq!(
            session.fence().expect("a driver").held().len(),
            sequence + 1,
            "each batch is held while the exchange is in flight"
        );
    }
    assert!(
        !contains(&retained(&wired.runtime.session()), b"first"),
        "nothing reaches the terminal while the exchange is in flight"
    );

    // The hold ends at its own deadline. The batches go to the terminal in the order they arrived,
    // which is what the program on the other end of it echoes back.
    wired.pass(THE_HOLD);
    let seen = tokio::time::timeout(SOON, async {
        loop {
            let seen = retained(&wired.runtime.session());
            if contains(&seen, b"first") && contains(&seen, b"second") {
                return seen;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the hold ended and both batches reached the terminal");
    let first = position(&seen, b"first").expect("the first batch");
    let second = position(&seen, b"second").expect("the second batch");
    assert!(
        first < second,
        "released in the order they arrived, not the order they were let go"
    );

    // And the client whose keystrokes waited is told why, on its own attachment event stream.
    let busy = tokio::time::timeout(SOON, async {
        loop {
            match events.recv().await {
                Some(kr_worker::output::OutputDelivery::EditorBusy(event)) => return Some(*event),
                Some(_) => {}
                None => return None,
            }
        }
    })
    .await
    .expect("an attachment event")
    .expect("the stream stayed open");
    assert_eq!(busy.attachment_id, holder);
    assert_eq!(busy.reason, EditorBusyReason::FenceExchangeTimedOut);
    assert_eq!(busy.state, FenceState::Unfenced);
    assert_eq!(
        busy.released_input_bytes.get(),
        b"first\nsecond\n".len() as u64,
        "the event counts what went to the terminal"
    );
    assert_eq!(
        busy.input_epoch.get(),
        epoch,
        "the lease change stands: this is an event about the editor, not a failed acquire"
    );
    wired.close().await;
}

/// KR-REQ-07.78: a reader that never answers its cancellation leaves the receipt saying so.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_reader_that_never_answers_leaves_the_takeover_receipt_unknown() {
    let mut wired = wired().await;
    let _first = wired.holder();
    let _fence = fenced(&mut wired, 1, 1).await;
    let second = AttachmentId::new(kr_ipc::new_uuid());
    {
        let params = terminal(wired.session_id);
        let mut session = wired.runtime.session();
        session
            .attach(&params, params.requested.clone(), second)
            .expect("attaches");
        session
            .acquire_input(second, ConnectionId::new(kr_ipc::new_uuid()), None)
            .expect("takes the keys");
    }
    // The cancellation goes out and is never answered.
    loop {
        match wired.next().await {
            ToBridge::Request { request, .. } => match *request {
                WorkerRequest::Cancel(_) => break,
                _ => continue,
            },
            _ => continue,
        }
    }
    wired.pass(THE_HOLD);
    let receipt = tokio::time::timeout(SOON, async {
        loop {
            if let Some(receipt) = wired.runtime.session().last_takeover_receipt() {
                return receipt;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the receipt closed at the hold's deadline");
    assert_eq!(
        receipt.reader_discards,
        ReaderDiscards::Unknown,
        "nobody measured it, so the receipt says so rather than reporting a zero"
    );
    wired.close().await;
}

/// KR-REQ-07.83: a reader that answers after the revocation is believed, and the record kept.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_launch_answered_after_its_revocation_is_reported_and_recorded() {
    let mut wired = wired().await;
    let mut client = LocalClient::connect(&wired.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    let _holder = holder_over(&mut client, &wired).await;
    let fence = fenced(&mut wired, 1, 1).await;
    let target = wired.target();
    let session_id = wired.session_id;
    let prompt = fence.prompt_generation;

    let mut second = LocalClient::connect(&wired.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    // The second connection has no attachment of its own, so it is refused before the machine sees
    // it: a launch belongs to the client that holds the keys on the connection that asked.
    let refused = second
        .mutate(
            Method::ShellLaunch,
            ActionId::new(kr_ipc::new_uuid()),
            target.clone(),
            &ShellLaunchParams {
                session_id,
                command: LaunchCommand::QuotedCommand("ls".to_owned()),
                expected_prompt_generation: prompt,
                expected_buffer_revision: EditorBufferRevision::new(1),
                after_input: None,
            },
        )
        .await
        .expect("reaches the worker")
        .expect_err("refused");
    assert_eq!(refused.code, ErrorCode::LeaseLost);

    // The holder's own launch is dispatched, times out, and is then answered by the reader.
    let calling = tokio::spawn(async move {
        client
            .mutate(
                Method::ShellLaunch,
                ActionId::new(kr_ipc::new_uuid()),
                target,
                &ShellLaunchParams {
                    session_id,
                    command: LaunchCommand::QuotedCommand("ls".to_owned()),
                    expected_prompt_generation: prompt,
                    expected_buffer_revision: EditorBufferRevision::new(1),
                    after_input: None,
                },
            )
            .await
    });
    let request = loop {
        match wired.next().await {
            ToBridge::Request { request, .. } => match *request {
                WorkerRequest::Launch(request) => break request,
                _ => continue,
            },
            _ => continue,
        }
    };
    wired.pass(THE_HOLD);
    let revoked = loop {
        match wired.next().await {
            ToBridge::LaunchRevoked { transaction, .. } => break transaction,
            _ => continue,
        }
    };
    assert_eq!(revoked, request.transaction);
    // The reader answers after the revocation. The command is in the editor, so the caller is told
    // what happened rather than told it failed.
    wired
        .bridge
        .answer(
            kr_protocol::ids::RequestId::new(0),
            BridgeAnswer::Launch(LaunchDecision::Accepted(LaunchAccepted {
                transaction: request.transaction,
                installed: request.command.clone(),
                fence_id: request.fence_id,
                prompt_generation: prompt,
                buffer_revision: EditorBufferRevision::new(2),
                reader_revision: ReaderRevision::new(1),
            })),
        )
        .await
        .expect("installs");
    let result: ShellLaunchResult = tokio::time::timeout(SOON, calling)
        .await
        .expect("the caller was answered")
        .expect("joins")
        .expect("reaches the worker")
        .expect("installed")
        .to_typed()
        .expect("a launch result");
    assert_eq!(result.buffer_revision, EditorBufferRevision::new(2));
    assert_eq!(
        wired.runtime.session().late_installations().len(),
        1,
        "the session records a command the reader installed after the transaction was revoked"
    );
    wired.close().await;
}

// --------------------------------------------------------------------------------------------
// KR-REQ-23.38: what `shell.launch` checks before it asks the reader to install anything.
// --------------------------------------------------------------------------------------------

/// A launch of `command` for the prompt `fence` was published at, with the buffer revision the
/// reader reports for an empty one.
fn launch_of(
    wired: &Wired,
    fence: &kr_protocol::root::EditorFence,
    command: &str,
) -> ShellLaunchParams {
    ShellLaunchParams {
        session_id: wired.session_id,
        command: LaunchCommand::QuotedCommand(command.to_owned()),
        expected_prompt_generation: fence.prompt_generation,
        expected_buffer_revision: EditorBufferRevision::new(1),
        after_input: None,
    }
}

/// What `shell.launch` answers a launch it refuses without asking the reader. A launch that is not
/// refused waits for the reader, so the call is given a bound rather than an unending wait.
async fn refused_launch(
    client: &mut LocalClient,
    wired: &Wired,
    params: &ShellLaunchParams,
) -> kr_protocol::error::ProtocolError {
    tokio::time::timeout(
        SOON,
        client.mutate(
            Method::ShellLaunch,
            ActionId::new(kr_ipc::new_uuid()),
            wired.target(),
            params,
        ),
    )
    .await
    .expect("the launch was refused, and was not sent to a reader that would take it")
    .expect("reaches the worker")
    .expect_err("refused")
}

/// Waits for the next launch the worker asks the reader to install.
async fn next_launch_asked(
    wired: &mut Wired,
) -> kr_shell_integration::contract::requests::LaunchMailboxRequest {
    loop {
        if let ToBridge::Request { request, .. } = wired.next().await
            && let WorkerRequest::Launch(request) = *request
        {
            return request;
        }
    }
}

/// The reader's answer that it installed `request` at the prompt `fence` stands at.
fn installed(
    request: &kr_shell_integration::contract::requests::LaunchMailboxRequest,
    fence: &kr_protocol::root::EditorFence,
) -> BridgeAnswer {
    BridgeAnswer::Launch(LaunchDecision::Accepted(LaunchAccepted {
        transaction: request.transaction,
        installed: request.command.clone(),
        fence_id: request.fence_id,
        prompt_generation: fence.prompt_generation,
        buffer_revision: EditorBufferRevision::new(2),
        reader_revision: ReaderRevision::new(1),
    }))
}

/// Asserts that the terminal holds none of `words`, after a key typed behind everything the
/// launches could have put there has come back from it.
async fn terminal_holds_none_of(
    wired: &Wired,
    holder: AttachmentId,
    sequence: u64,
    words: &[&str],
) {
    type_keys(wired, holder, sequence, b"kr-sentinel\n");
    echoed(&wired.runtime, b"kr-sentinel").await;
    let seen = retained(&wired.runtime.session());
    for word in words {
        assert!(
            !contains(&seen, word.as_bytes()),
            "the launch reached the terminal ({word:?}): {}",
            String::from_utf8_lossy(&seen)
        );
    }
}

/// KR-REQ-23.38: `shell.launch` checks the current input lease. A connection that holds no
/// attachment is refused LEASE_LOST, and so is one that attached and does not hold the keys,
/// whoever does; the reader is asked to install nothing for either, and the first launch it is
/// asked for is the holder's. Once the holder releases the keys, its own connection is refused
/// too.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_launch_is_refused_unless_its_connection_holds_the_current_input_lease() {
    let mut wired = wired().await;
    let mut client = LocalClient::connect(&wired.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    let holder = holder_over(&mut client, &wired).await;
    let fence = fenced(&mut wired, 1, 1).await;

    let mut onlooker = LocalClient::connect(&wired.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    let refused = refused_launch(
        &mut onlooker,
        &wired,
        &launch_of(&wired, &fence, "kr-from-no-attachment"),
    )
    .await;
    assert_eq!(refused.code, ErrorCode::LeaseLost, "{refused}");
    onlooker
        .mutate(
            Method::SessionAttach,
            ActionId::new(kr_ipc::new_uuid()),
            wired.target(),
            &terminal(wired.session_id),
        )
        .await
        .expect("reaches the worker")
        .expect("attaches without taking the keys");
    let refused = refused_launch(
        &mut onlooker,
        &wired,
        &launch_of(&wired, &fence, "kr-from-an-attachment-without-the-keys"),
    )
    .await;
    assert_eq!(refused.code, ErrorCode::LeaseLost, "{refused}");

    // The holder's launch is the first the reader is asked for, so neither of the others reached
    // it.
    let target = wired.target();
    let params = launch_of(&wired, &fence, "kr-from-the-holder");
    let calling = tokio::spawn(async move {
        let outcome = client
            .mutate(
                Method::ShellLaunch,
                ActionId::new(kr_ipc::new_uuid()),
                target,
                &params,
            )
            .await;
        (client, outcome)
    });
    let request = next_launch_asked(&mut wired).await;
    assert_eq!(
        request.command,
        LaunchCommand::QuotedCommand("kr-from-the-holder".to_owned()),
        "the reader was asked for the holder's launch and for no other"
    );
    wired
        .bridge
        .answer(
            kr_protocol::ids::RequestId::new(0),
            installed(&request, &fence),
        )
        .await
        .expect("installs");
    let (mut client, outcome) = tokio::time::timeout(SOON, calling)
        .await
        .expect("the caller was answered")
        .expect("joins");
    outcome.expect("reaches the worker").expect("installed");

    // The holder lets the keys go, and its connection is then refused as well.
    let epoch = wired.runtime.session().lease().epoch;
    client
        .mutate(
            Method::InputRelease,
            ActionId::new(kr_ipc::new_uuid()),
            wired.target(),
            &kr_protocol::input::InputReleaseParams {
                session_id: wired.session_id,
                attachment_id: holder,
                epoch,
                after_input: None,
                fenced_report: false,
            },
        )
        .await
        .expect("reaches the worker")
        .expect("releases the keys");
    let refused = refused_launch(
        &mut client,
        &wired,
        &launch_of(&wired, &fence, "kr-after-the-release"),
    )
    .await;
    assert_eq!(refused.code, ErrorCode::LeaseLost, "{refused}");
    wired.close().await;
}

/// KR-REQ-23.38: `shell.launch` checks the prompt: a fence has to stand, at the prompt generation
/// the caller names. A launch before any reader has entered is refused EDITOR_BUSY, and one that
/// names another prompt than the one fenced is refused DRAFT_CONFLICT; the reader is asked to
/// install neither, and none of either reaches the terminal.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_launch_is_refused_without_a_fence_and_at_a_prompt_other_than_the_one_fenced() {
    let mut wired = wired().await;
    let mut client = LocalClient::connect(&wired.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    let holder = holder_over(&mut client, &wired).await;

    // No reader has entered, so there is no fence to launch under.
    let unfenced = ShellLaunchParams {
        session_id: wired.session_id,
        command: LaunchCommand::QuotedCommand("kr-before-any-fence".to_owned()),
        expected_prompt_generation: PromptGeneration::new(1),
        expected_buffer_revision: EditorBufferRevision::new(1),
        after_input: None,
    };
    let refused = refused_launch(&mut client, &wired, &unfenced).await;
    assert_eq!(refused.code, ErrorCode::EditorBusy, "{refused}");

    // The reader fences prompt 1, and a launch that names prompt 2 is not for this prompt.
    let fence = fenced(&mut wired, 1, 1).await;
    let mut elsewhere = launch_of(&wired, &fence, "kr-for-another-prompt");
    elsewhere.expected_prompt_generation = PromptGeneration::new(fence.prompt_generation.get() + 1);
    let refused = refused_launch(&mut client, &wired, &elsewhere).await;
    assert_eq!(refused.code, ErrorCode::DraftConflict, "{refused}");

    // The launch for the fenced prompt is the first the reader is asked for.
    let target = wired.target();
    let params = launch_of(&wired, &fence, "kr-at-this-prompt");
    let calling = tokio::spawn(async move {
        let outcome = client
            .mutate(
                Method::ShellLaunch,
                ActionId::new(kr_ipc::new_uuid()),
                target,
                &params,
            )
            .await;
        (client, outcome)
    });
    let request = next_launch_asked(&mut wired).await;
    assert_eq!(
        request.command,
        LaunchCommand::QuotedCommand("kr-at-this-prompt".to_owned()),
        "the reader was asked for the launch at the fenced prompt and for no other"
    );
    wired
        .bridge
        .answer(
            kr_protocol::ids::RequestId::new(0),
            installed(&request, &fence),
        )
        .await
        .expect("installs");
    // The connection is kept until the case ends, with the keys typed below.
    let (_client, outcome) = tokio::time::timeout(SOON, calling)
        .await
        .expect("the caller was answered")
        .expect("joins");
    outcome.expect("reaches the worker").expect("installed");
    terminal_holds_none_of(
        &wired,
        holder,
        0,
        &["kr-before-any-fence", "kr-for-another-prompt"],
    )
    .await;
    wired.close().await;
}

/// KR-REQ-23.38: `shell.launch` hands the reader the working-directory revision the session
/// recorded, which is the one the reader reported when it fenced the prompt and not the one it
/// entered at, and the buffer revision the caller expects, and the reader decides them: a reader
/// that refuses because the directory moved, or because the prompt is not empty, installs nothing,
/// and the caller is told DRAFT_CONFLICT with nothing of the launch in the terminal.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_launch_carries_the_recorded_directory_and_a_refusal_for_it_or_an_edit_is_a_conflict() {
    for reason in [
        LaunchRejectionReason::CwdRevisionMismatch,
        LaunchRejectionReason::BufferNotEmpty,
    ] {
        let refused = a_launch_the_reader_refuses(reason).await;
        assert_eq!(
            refused.code,
            ErrorCode::DraftConflict,
            "{reason:?}: {refused}"
        );
    }
}

/// KR-REQ-23.38: a reader that refuses a launch because a table of its own shell would change the
/// line (a function, an alias, a global alias, an abbreviation, a changed builtin or a hash entry)
/// installs nothing, and the caller is told
/// SHELL_INTEGRATION_UNSUPPORTED, not a conflict of its draft: the shell's own state refuses, and
/// the same launch is refused again until that state changes. The message names the table's
/// reason, and nothing of the launch is in the terminal.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_launch_a_table_of_the_shell_would_change_is_refused_as_unsupported_with_its_reason() {
    for reason in [
        LaunchRejectionReason::FunctionShadowsLaunchWord,
        LaunchRejectionReason::AliasShadowsLaunchWord,
        LaunchRejectionReason::GlobalAliasShadowsLaunchWord,
        LaunchRejectionReason::AbbreviationShadowsLaunchWord,
        LaunchRejectionReason::CommandBuiltinChanged,
        LaunchRejectionReason::HashedProgramShadowsLaunchWord,
    ] {
        let refused = a_launch_the_reader_refuses(reason).await;
        assert_eq!(
            refused.code,
            ErrorCode::ShellIntegrationUnsupported,
            "{reason:?}: {refused}"
        );
        assert!(
            refused.message.contains(reason.as_str()),
            "{reason:?}: the caller reads the reason's name beside the code: {refused}"
        );
    }
}

/// Drives one launch that the reader refuses with `reason`, over a session of its own, and
/// returns what the caller was told. The reader is handed the directory and buffer revisions the
/// session recorded, and the refusal leaves nothing of the launch in the terminal.
async fn a_launch_the_reader_refuses(
    reason: LaunchRejectionReason,
) -> kr_protocol::error::ProtocolError {
    let mut wired = wired().await;
    let mut client = LocalClient::connect(&wired.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    let holder = holder_over(&mut client, &wired).await;

    // The reader enters at the third revision of the shell's working directory, and when it
    // answers the worker's fence it says the shell is at the fourth.
    wired
        .bridge
        .send_event(BridgeEvent::EditorEnter(RootEditorEnterParams {
            session_id: wired.session_id,
            root_process: kr_ipc::identity::current_process_start_identity().expect("this process"),
            prompt_generation: PromptGeneration::new(1),
            reader_revision: ReaderRevision::new(1),
            reader_context: ReaderContext::Primary,
            editor: editor_state(true, 1),
            cwd_revision: CwdRevision::new(3),
        }))
        .await
        .expect("enters");
    let fence_id = asked_for_a_fence(&mut wired).await;
    wired
        .bridge
        .answer(
            kr_protocol::ids::RequestId::new(0),
            BridgeAnswer::Fence(RootEditorFenceResult::Acknowledged(FenceAcknowledgement {
                fence_id,
                prompt_generation: PromptGeneration::new(1),
                reader_revision: ReaderRevision::new(1),
                reader_context: ReaderContext::Primary,
                queues: QueueDrainReport::CLEAR,
                snapshot: KeyQueueSnapshot::drained(),
                editor: editor_state(true, 1),
                cwd_revision: CwdRevision::new(4),
            })),
        )
        .await
        .expect("acknowledges");
    let fence = published(&mut wired).await;

    let target = wired.target();
    let params = launch_of(&wired, &fence, "kr-refused-by-the-reader");
    let calling = tokio::spawn(async move {
        let outcome = client
            .mutate(
                Method::ShellLaunch,
                ActionId::new(kr_ipc::new_uuid()),
                target,
                &params,
            )
            .await;
        (client, outcome)
    });
    let request = next_launch_asked(&mut wired).await;
    assert_eq!(
        request.expected_cwd_revision,
        CwdRevision::new(4),
        "{reason:?}: the reader is handed the revision it reported when it fenced the prompt"
    );
    assert_eq!(
        request.expected_buffer_revision,
        EditorBufferRevision::new(1),
        "{reason:?}: and the buffer revision the caller expects"
    );
    wired
        .bridge
        .answer(
            kr_protocol::ids::RequestId::new(0),
            BridgeAnswer::Launch(LaunchDecision::Rejected(LaunchRejection {
                transaction: request.transaction,
                reason,
                fence_id: request.fence_id,
                prompt_generation: fence.prompt_generation,
                buffer_revision: EditorBufferRevision::new(1),
            })),
        )
        .await
        .expect("refuses");
    // The connection is kept until the case ends, with the keys typed below.
    let (_client, outcome) = tokio::time::timeout(SOON, calling)
        .await
        .expect("the caller was answered")
        .expect("joins");
    let refused = outcome
        .expect("reaches the worker")
        .expect_err("the reader installed nothing");
    assert!(wired.runtime.session().late_installations().is_empty());
    terminal_holds_none_of(&wired, holder, 0, &["kr-refused-by-the-reader"]).await;
    wired.close().await;
    refused
}

/// KR-REQ-23.38: `shell.launch` checks the editor. A session that runs a stock shell has no
/// managed root editor to install into, so a launch sent to it is refused
/// SHELL_INTEGRATION_UNSUPPORTED before anything is dispatched: its receipt says it was rejected
/// and not that it may have happened, and nothing of the command reaches the terminal. The holder
/// of the input lease asks, so the lease is not what refuses it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_launch_to_a_session_that_runs_a_stock_shell_is_refused_before_it_is_dispatched() {
    let wired = wired_with(ShellMode::NativeCompat, false).await;
    let mut client = LocalClient::connect(&wired.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    let holder = holder_over(&mut client, &wired).await;

    let action_id = ActionId::new(kr_ipc::new_uuid());
    let refused = client
        .mutate(
            Method::ShellLaunch,
            action_id,
            wired.target(),
            &ShellLaunchParams {
                session_id: wired.session_id,
                command: LaunchCommand::QuotedCommand("kr-into-a-stock-shell".to_owned()),
                expected_prompt_generation: PromptGeneration::new(1),
                expected_buffer_revision: EditorBufferRevision::new(1),
                after_input: None,
            },
        )
        .await
        .expect("reaches the worker")
        .expect_err("a stock shell has no managed editor");
    assert_eq!(
        refused.code,
        ErrorCode::ShellIntegrationUnsupported,
        "{refused}"
    );

    let read: kr_protocol::receipt::ActionReadResult = read_receipt(async || {
        client
            .request(
                Method::ActionRead,
                &kr_protocol::receipt::ActionReadParams {
                    action_id,
                    session_id: None,
                },
            )
            .await
    })
    .await
    .to_typed()
    .expect("decodes");
    assert_eq!(
        read.receipt.state,
        kr_protocol::receipt::ReceiptState::Rejected,
        "the launch was refused before the dispatch marker, not after it: {:?}",
        read.receipt
    );
    terminal_holds_none_of(&wired, holder, 0, &["kr-into-a-stock-shell"]).await;
    wired.close().await;
}

// --------------------------------------------------------------------------------------------
// KR-REQ-12.03: a launch the foreground has moved past.
// --------------------------------------------------------------------------------------------

/// KR-REQ-12.03: a launch offered at the idle prompt is refused once an application has taken the
/// foreground, and it is never pasted into that application's input. The launch names the prompt
/// it was offered at. The person runs a command and the reader leaves the prompt for it, so the
/// launch is refused with the editor busy; once the application has ended and the shell prompts
/// again, the same launch is refused as a conflict. The reader is asked to install nothing, and
/// the terminal carries none of the command's bytes, while the keys the holder types reach it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_launch_is_refused_once_an_application_takes_the_foreground_and_is_never_pasted() {
    let mut wired = wired().await;
    let mut client = LocalClient::connect(&wired.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    let holder = holder_over(&mut client, &wired).await;
    let offered = fenced(&mut wired, 1, 1).await;
    let launch = ShellLaunchParams {
        session_id: wired.session_id,
        command: LaunchCommand::QuotedCommand("printf 'kala%s-launched\\n' reach".to_owned()),
        expected_prompt_generation: offered.prompt_generation,
        expected_buffer_revision: EditorBufferRevision::new(1),
        after_input: None,
    };

    // The person runs a command, and the application it starts has the terminal.
    wired
        .bridge
        .send_event(BridgeEvent::EditorLeave(RootEditorLeaveParams {
            session_id: wired.session_id,
            prompt_generation: offered.prompt_generation,
            reader_revision: ReaderRevision::new(1),
            reason: kr_protocol::root::EditorLeaveReason::CommandAccepted,
        }))
        .await
        .expect("leaves");
    until_the_reader_has_left(&wired.runtime).await;
    let refused = client
        .mutate(
            Method::ShellLaunch,
            ActionId::new(kr_ipc::new_uuid()),
            wired.target(),
            &launch,
        )
        .await
        .expect("reaches the worker")
        .expect_err("a launch the foreground moved past is refused");
    assert_eq!(refused.code, ErrorCode::EditorBusy, "{refused:?}");
    type_keys(&wired, holder, 0, b"kr-typed-by-the-holder\n");
    echoed(&wired.runtime, b"kr-typed-by-the-holder").await;

    // The application ends and the shell prompts again, at a later prompt.
    let _ = fenced(&mut wired, 2, 1).await;
    let refused = client
        .mutate(
            Method::ShellLaunch,
            ActionId::new(kr_ipc::new_uuid()),
            wired.target(),
            &launch,
        )
        .await
        .expect("reaches the worker")
        .expect_err("a launch offered at an earlier prompt is refused");
    assert_eq!(refused.code, ErrorCode::DraftConflict, "{refused:?}");

    // The reader was asked to install nothing, and the terminal holds none of the command.
    while let Ok(Ok(frame)) =
        tokio::time::timeout(Duration::from_millis(400), wired.bridge.recv()).await
    {
        if let ToBridge::Request { request, .. } = frame {
            assert!(
                !matches!(*request, WorkerRequest::Launch(_)),
                "the reader was asked to install a launch the foreground moved past"
            );
        }
    }
    let seen = retained(&wired.runtime.session());
    assert!(contains(&seen, b"kr-typed-by-the-holder"));
    assert!(
        !contains(&seen, b"-launched") && !contains(&seen, b"printf"),
        "the launch reached the terminal: {}",
        String::from_utf8_lossy(&seen)
    );
    wired.close().await;
}

fn activation(session_id: SessionId, modules: Vec<LoadedModule>) -> BridgeEvent {
    BridgeEvent::HooksActivated(HooksActivated {
        session_id,
        prompt_generation: PromptGeneration::new(1),
        modules,
    })
}

/// KR-REQ-07.87: a session whose shell holds modules that bind qualifies, and the create that is
/// waiting on it is answered.
// A synchronous drop on a current-thread runtime gives the aborted tasks no turn.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_shell_holding_modules_that_bind_qualifies_and_the_create_is_answered() {
    let mut wired = wired_with(ShellMode::Managed, false).await;
    wired
        .bridge
        .send_event(activation(
            wired.session_id,
            vec![LoadedModule {
                name: "kr_user".to_owned(),
                path: "/home/person/modules/kr_user.so".to_owned(),
                imports: ModuleImports::Bound,
            }],
        ))
        .await
        .expect("reports");
    wired
        .runtime
        .await_qualification(Duration::from_secs(10))
        .await
        .expect("the create is answered");
    wired.close().await;
}

/// KR-REQ-07.87, KR-REQ-07.88: a module the editor cannot bind ends the create with the named
/// error, never a ready state, and the session it was creating is closed.
// A synchronous drop on a current-thread runtime gives the aborted tasks no turn.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_module_the_editor_cannot_bind_ends_the_create_with_the_named_error() {
    let mut wired = wired_with(ShellMode::Managed, false).await;
    wired
        .bridge
        .send_event(activation(
            wired.session_id,
            vec![LoadedModule {
                name: "kr_user".to_owned(),
                path: "/home/person/modules/kr_user.so".to_owned(),
                imports: ModuleImports::Missing("zle_abi_newer_entry".to_owned()),
            }],
        ))
        .await
        .expect("reports");
    let error = wired
        .runtime
        .await_qualification(Duration::from_secs(10))
        .await
        .expect_err("a session with a module that cannot bind is not answered ready");
    assert_eq!(error.code, ErrorCode::ShellIntegrationUnsupported);
    assert_eq!(
        error.message,
        "module_tree_unsupported: module kr_user imports zle_abi_newer_entry, which neither this \
         reader (zle-5.9) nor anything else the shell holds provides; rebuild the module for this \
         reader, stop loading it in KalaReach sessions, or create the session with --shell-mode \
         native_compat; where a name is missing, load the module that provides it before this one"
    );
    // The session that was being created is closed, and it was never ready.
    tokio::time::timeout(Duration::from_secs(30), wired.runtime.wait_closed())
        .await
        .expect("the session closes");
    assert_eq!(
        wired.runtime.state(),
        kr_protocol::session::SessionState::Closed
    );
    {
        let session = wired.runtime.session();
        assert!(!session.fence().expect("a driver").phase().reports_ready());
    }
    // The answer survives the closure: asking again names the same refusal.
    let again = wired
        .runtime
        .await_qualification(Duration::from_secs(1))
        .await
        .expect_err("still refused");
    assert_eq!(again.message, error.message);
    wired.close().await;
}

/// A session that has been qualified and then closed is no answer to a create that asks afterwards.
// A synchronous drop on a current-thread runtime gives the aborted tasks no turn.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_session_that_closed_after_it_qualified_is_not_answered_ready() {
    let mut wired = wired_with(ShellMode::Managed, false).await;
    wired
        .bridge
        .send_event(activation(wired.session_id, Vec::new()))
        .await
        .expect("reports");
    wired
        .runtime
        .await_qualification(Duration::from_secs(10))
        .await
        .expect("the create is answered while the session is live");
    wired
        .runtime
        .close(ClosureReason::CloseRequested)
        .1
        .release();
    tokio::time::timeout(Duration::from_secs(30), wired.runtime.wait_closed())
        .await
        .expect("the session closes");
    let error = wired
        .runtime
        .await_qualification(Duration::from_secs(1))
        .await
        .expect_err("a closed session is not ready");
    assert_eq!(error.code, ErrorCode::ShellIntegrationUnsupported);
    assert_eq!(
        error.message,
        "the session ended before the create was answered"
    );
    wired.close().await;
}

/// A shell refused for what it cannot do, and gone by the time the worker answers, still ends the
/// create with the named error: the reason is kept before the answer is written, so a write that
/// fails loses nothing. The shell hangs up before the worker serves, so the answer cannot be
/// written and nothing here depends on timing. Linux, where the peer of a closed connection is
/// still known.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_shell_refused_at_the_handshake_that_has_gone_still_ends_the_create_by_name() {
    let temp = kr_ipc::testing::TempHost::create();
    let environment = temp.environment();
    let config = configuration(&temp, ShellMode::Managed);
    let session_id = config.session_id;
    let process = kr_ipc::identity::current_process_start_identity().expect("a process identity");
    let host_endpoint = HostEndpoint::open_for_session(
        environment.runtime_root(),
        environment.runtime_dir(),
        session_id,
    )
    .expect("binds the bridge");
    let address = host_endpoint.address().clone();
    let secret = host_endpoint.secret().clone();
    let mut session = Session::open(config).expect("opens the session");
    session.launch().expect("launches the shell");
    session.install_fence(FenceDriver::new(
        session_id,
        LeaseView::unheld(InputLeaseEpoch::new(0)),
        Arc::new(SystemContinuousClock::new()),
    ));
    let runtime = Arc::new(
        SessionRuntime::start(
            session,
            std::sync::Arc::new(kr_ipc::clock::SystemSharedClock),
        )
        .expect("starts the runtime"),
    );

    // The shell, built against another editor, says hello and goes.
    let declared = ReferenceShell::new(ShellKind::Zsh, "/bin/cat", "5.9", "zle-5.8");
    let hello = qualified_hello(&declared, session_id, &address, process.clone(), &secret)
        .expect("a hello");
    ScriptedBridge::hello_and_hang_up(&address, &hello)
        .await
        .expect("the hello is written");

    let expectation = WorkerExpectation {
        session_id,
        root_process: process,
        supported_editor_abis: vec!["zle-5.9".to_owned()],
        supported_integration_versions: vec!["1".to_owned()],
        launched_package: None,
        already_registered: false,
        gesture: EofGesture::default(),
    };
    let bridge_task = tokio::spawn(
        kr_worker::fence::bridge::BridgeServer::new(
            Arc::clone(&runtime),
            host_endpoint,
            expectation,
        )
        .serve(),
    );

    let error = runtime
        .await_qualification(Duration::from_secs(10))
        .await
        .expect_err("a shell built against another editor is not qualified");
    assert_eq!(error.code, ErrorCode::ShellIntegrationUnsupported);
    assert!(
        error.message.starts_with(
            "editor_abi_unsupported: editor ABI zle-5.8 is not one this build was qualified against"
        ),
        "{}",
        error.message
    );
    runtime.close(ClosureReason::CloseRequested).1.release();
    let _ = tokio::time::timeout(Duration::from_secs(30), runtime.wait_closed()).await;
    bridge_task.abort();
}

/// A hello refused for what the shell cannot do reaches the create as the named error at once,
/// where it used to wait out its bound and say the integration did not qualify.
// A synchronous drop on a current-thread runtime gives the aborted tasks no turn.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_shell_refused_at_the_handshake_ends_the_create_with_the_named_error() {
    let wired = wired_built(
        ShellMode::Managed,
        false,
        Bridging {
            hello_abi: "zle-5.8",
            ..Bridging::on_a_clock_of_its_own()
        },
        |_| {},
    )
    .await;
    let error = wired
        .runtime
        .await_qualification(Duration::from_secs(10))
        .await
        .expect_err("a shell built against another editor is not qualified");
    assert_eq!(error.code, ErrorCode::ShellIntegrationUnsupported);
    assert!(
        error.message.starts_with(
            "editor_abi_unsupported: editor ABI zle-5.8 is not one this build was qualified against"
        ),
        "{}",
        error.message
    );
    wired.close().await;
}

// --------------------------------------------------------------------------------------------
// KR-REQ-08.49: the host's answers to the application, and what they do to the reader.
// --------------------------------------------------------------------------------------------

/// KR-REQ-08.49: an answer leaves the response lane carrying the lane's own deadline.
///
/// The writer is the last boundary before the application, and an answer can wait in the queue for
/// the terminal behind an application that has stopped reading. What the writer drops an answer
/// against is the deadline the lane gave it when it was offered, two seconds on the lane's clock,
/// which is what this reads from the batch.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_answer_leaves_the_lane_with_the_lanes_deadline() {
    let temp = kr_ipc::testing::TempHost::create();
    let config = configuration(&temp, ShellMode::NativeCompat);
    // The lane's deadlines are readings of the session's own continuous clock.
    let clock = std::sync::Arc::clone(&config.time.continuous);
    let mut session = Session::open(config).expect("opens the session");
    session.launch().expect("launches the shell");
    let before = clock.boot_elapsed_ms();
    // The terminal's own question about what it is talking to, which the host answers itself.
    session
        .ingest_output(b"\x1b[c")
        .expect("the session accepts output");
    let after = clock.boot_elapsed_ms();
    let replies: Vec<_> = kr_worker::testing::take_pending_input(&mut session)
        .into_iter()
        .filter_map(|batch| match batch {
            kr_worker::session::InputBatch::Reply {
                bytes,
                expires_at_ms,
            } => Some((bytes, expires_at_ms)),
            _ => None,
        })
        .collect();
    assert_eq!(replies.len(), 1, "the host answers the question once");
    let (bytes, expires_at_ms) = &replies[0];
    assert_eq!(bytes.as_slice(), b"\x1b[?62;22c");
    let expires = expires_at_ms.expect("the answer carries the lane's deadline");
    assert!(
        (before + 2_000..=after + 2_000).contains(&expires),
        "the deadline is two seconds after the answer was offered: {before}..{after} and {expires}"
    );
}

/// KR-REQ-08.49: more answers than one drain of the response lane takes reach the terminal in the
/// order they were asked, whichever drain they came out in.
///
/// One write asks for the colour of many palette entries, so the lane holds more than the bytes one
/// drain may take. The root editor's machine hears of a batch once it is queued, and what it does
/// with that drains the lane again: the rest of the lane has to come out behind the first batch and
/// never in front of any of it. The question of each entry names its index, so the order of what
/// the terminal was handed is read from the answers themselves. Control: a session with no
/// driver is handed the same answers in the same order.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn answers_that_outrun_one_drain_of_the_lane_reach_the_terminal_in_the_order_they_were_asked()
{
    const ENTRIES: usize = 200;
    let asked: Vec<u8> = (0..ENTRIES)
        .flat_map(|index| format!("\x1b]4;{index};?\x1b\\").into_bytes())
        .collect();
    let indices_handed = |managed: bool| -> Vec<usize> {
        let temp = kr_ipc::testing::TempHost::create();
        let config = configuration(&temp, ShellMode::NativeCompat);
        let session_id = config.session_id;
        let mut session = Session::open(config).expect("opens the session");
        session.launch().expect("launches the shell");
        if managed {
            session.install_fence(FenceDriver::new(
                session_id,
                LeaseView::unheld(InputLeaseEpoch::new(0)),
                Arc::new(kr_transport::clock::ManualClock::new()) as Arc<_>,
            ));
        }
        session
            .ingest_output(&asked)
            .expect("the session accepts output");
        let mut handed = Vec::new();
        for batch in kr_worker::testing::take_pending_input(&mut session) {
            if let kr_worker::session::InputBatch::Reply { bytes, .. } = batch {
                let text = String::from_utf8_lossy(&bytes).into_owned();
                for answer in text.split("\x1b]4;").skip(1) {
                    let index = answer
                        .split(';')
                        .next()
                        .and_then(|index| index.parse::<usize>().ok())
                        .expect("an answer names its palette entry");
                    handed.push(index);
                }
            }
        }
        handed
    };
    // The control has no driver, so nothing drains the lane again and it is handed what one drain
    // takes: the first of the answers, in the order they were asked.
    let plain = indices_handed(false);
    assert!(
        plain.len() < ENTRIES && plain.windows(2).all(|pair| pair[0] < pair[1]),
        "the case asks for more than one drain takes, and the control gets the first of them in order: {plain:?}"
    );
    // With a driver the machine hears of each batch and the lane is drained again behind it, so the
    // rest of the answers follow the first ones: all of them, each once, in the order asked.
    let managed = indices_handed(true);
    assert_eq!(
        managed,
        (0..ENTRIES).collect::<Vec<_>>(),
        "the rest of the lane came out in front of, or in the middle of, the first batch"
    );
}

/// Queues the host's own answer to the application for the terminal, as the response lane does
/// when the program in the terminal asks what it is talking to.
fn the_host_answers_the_application(wired: &Wired) {
    let mut session = wired.runtime.session();
    session
        .ingest_output(b"\x1b[c")
        .expect("the session accepts output");
    wired.runtime.flush_input();
}

/// KR-REQ-08.49: an answer the host queues for the terminal after the reader proved its queues
/// clear invalidates the fence, and a launch cannot be reserved on it until the reader has said
/// again, from its own snapshot, that it is clear.
///
/// The mechanism is `FenceDriver::host_reply_queued`, which tells the machine of every byte the
/// host puts into the terminal that no person typed. The driver had been told of a person's input
/// only, and an answer is never held behind an exchange because it holds no lease, so it could reach
/// the reader behind a published fence without the fence noticing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_answer_queued_after_the_fence_invalidates_it_until_the_reader_proves_its_queues_again()
{
    let mut wired = wired().await;
    let mut client = LocalClient::connect(&wired.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    let _holder = holder_over(&mut client, &wired).await;
    let fence = fenced(&mut wired, 1, 1).await;

    the_host_answers_the_application(&wired);
    let (invalidated, why) = loop {
        match wired.next().await {
            ToBridge::FencePublished(kr_protocol::root::FencePublication::Invalidated {
                fence_id,
                reason,
                ..
            }) => break (fence_id, reason),
            _ => continue,
        }
    };
    assert_eq!(
        invalidated, fence.fence_id,
        "the fence the bridge held is the one named"
    );
    assert_eq!(
        why,
        kr_protocol::root::WithheldReason::QueuesNotDrained,
        "the reader's queues are no longer known to be clear"
    );
    {
        let session = wired.runtime.session();
        let driver = session.fence().expect("a driver");
        assert_eq!(driver.state(), FenceState::Unfenced);
        assert!(driver.fence().is_none());
        assert_eq!(
            driver.host_reply_bytes(),
            b"\x1b[?62;22c".len() as u64,
            "every byte the host queued for the terminal is accounted for"
        );
    }

    // A launch asked for now has no fence to be reserved on.
    let refused = client
        .mutate(
            Method::ShellLaunch,
            ActionId::new(kr_ipc::new_uuid()),
            wired.target(),
            &ShellLaunchParams {
                session_id: wired.session_id,
                command: LaunchCommand::Arguments(vec!["ls".to_owned()]),
                expected_prompt_generation: fence.prompt_generation,
                expected_buffer_revision: EditorBufferRevision::new(1),
                after_input: None,
            },
        )
        .await
        .expect("reaches the worker")
        .expect_err("refused");
    assert_eq!(refused.code, ErrorCode::EditorBusy, "{refused}");

    // The reader idles, which is where a withheld fence is asked for again, and its own snapshot
    // is what accounts for the bytes it was sent once the writer has written them. A launch
    // reserved on that fence is not refused.
    until_replies_written(&wired.runtime).await;
    wired
        .bridge
        .send_event(idle(wired.session_id, 1, 1))
        .await
        .expect("idles");
    let second = asked_for_a_fence(&mut wired).await;
    wired
        .bridge
        .answer(kr_protocol::ids::RequestId::new(0), drained(1, 1, second))
        .await
        .expect("acknowledges");
    until_fenced(&wired.runtime).await;
    let target = wired.target();
    let session_id = wired.session_id;
    let calling = tokio::spawn(async move {
        client
            .mutate(
                Method::ShellLaunch,
                ActionId::new(kr_ipc::new_uuid()),
                target,
                &ShellLaunchParams {
                    session_id,
                    command: LaunchCommand::Arguments(vec!["ls".to_owned()]),
                    expected_prompt_generation: PromptGeneration::new(1),
                    expected_buffer_revision: EditorBufferRevision::new(1),
                    after_input: None,
                },
            )
            .await
    });
    let request = loop {
        match wired.next().await {
            ToBridge::Request { request, .. } => match *request {
                WorkerRequest::Launch(request) => break request,
                _ => continue,
            },
            _ => continue,
        }
    };
    assert_eq!(
        wired.runtime.session().fence().expect("a driver").state(),
        FenceState::LaunchReserved,
        "the launch was reserved on the fence the reader proved again"
    );
    wired
        .bridge
        .answer(
            kr_protocol::ids::RequestId::new(0),
            BridgeAnswer::Launch(LaunchDecision::Accepted(LaunchAccepted {
                transaction: request.transaction,
                installed: request.command.clone(),
                fence_id: request.fence_id,
                prompt_generation: PromptGeneration::new(1),
                buffer_revision: EditorBufferRevision::new(2),
                reader_revision: ReaderRevision::new(1),
            })),
        )
        .await
        .expect("installs");
    let _ = tokio::time::timeout(WORKER_ANSWER_LIVENESS, calling)
        .await
        .expect("the caller was answered");
    wired.close().await;
}

/// The control for the case above: output that asks nothing is answered with nothing, and the fence
/// stands.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn output_the_host_has_no_answer_for_leaves_the_fence_standing() {
    let mut wired = wired().await;
    let _holder = wired.holder();
    let fence = fenced(&mut wired, 1, 1).await;
    {
        let mut session = wired.runtime.session();
        session
            .ingest_output(b"plain output\r\n")
            .expect("the session accepts output");
        wired.runtime.flush_input();
    }
    {
        let session = wired.runtime.session();
        let driver = session.fence().expect("a driver");
        assert_eq!(driver.state(), FenceState::Fenced);
        assert_eq!(
            driver.fence().map(|held| held.fence_id),
            Some(fence.fence_id),
            "nothing was sent to the reader, so nothing it proved is in question"
        );
        assert_eq!(driver.host_reply_bytes(), 0);
    }
    wired.close().await;
}

/// KR-REQ-08.49: a launch reserved before the host's answer is revoked as queued prior input, and
/// the caller is refused as the editor being busy.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_launch_reserved_before_the_hosts_answer_is_revoked_and_refused() {
    let mut wired = wired().await;
    let mut client = LocalClient::connect(&wired.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    let holder = holder_over(&mut client, &wired).await;
    let fence = fenced(&mut wired, 1, 1).await;
    let target = wired.target();
    let session_id = wired.session_id;
    let prompt = fence.prompt_generation;
    let calling = tokio::spawn(async move {
        client
            .mutate(
                Method::ShellLaunch,
                ActionId::new(kr_ipc::new_uuid()),
                target,
                &ShellLaunchParams {
                    session_id,
                    command: LaunchCommand::Arguments(vec!["ls".to_owned()]),
                    expected_prompt_generation: prompt,
                    expected_buffer_revision: EditorBufferRevision::new(1),
                    after_input: None,
                },
            )
            .await
    });
    let request = loop {
        match wired.next().await {
            ToBridge::Request { request, .. } => match *request {
                WorkerRequest::Launch(request) => break request,
                _ => continue,
            },
            _ => continue,
        }
    };
    assert_eq!(
        wired.runtime.session().fence().expect("a driver").state(),
        FenceState::LaunchReserved
    );
    // Keys typed while the launch holds the editor wait for it.
    type_keys(&wired, holder, 0, b"held-keys\n");
    assert!(
        !echoed_now(&wired.runtime, b"held-keys"),
        "the launch holds what is typed while it is reserved"
    );

    the_host_answers_the_application(&wired);
    // The revocation ends the hold with it: the keys go to the terminal, in the order they were
    // typed, rather than waiting for a deadline nothing is left to set. Keys typed after the answer
    // go behind them, and neither waits for a hold nothing will end.
    type_keys(&wired, holder, 1, b"later-keys\n");
    echoed(&wired.runtime, b"held-keys").await;
    echoed(&wired.runtime, b"later-keys").await;
    let seen = retained(&wired.runtime.session());
    let position = |needle: &[u8]| {
        seen.windows(needle.len())
            .position(|window| window == needle)
            .expect("the keys were echoed")
    };
    assert!(
        position(b"held-keys") < position(b"later-keys"),
        "the keys held for the launch reached the terminal before the ones typed after the answer"
    );
    let (transaction, reason) = loop {
        match wired.next().await {
            ToBridge::LaunchRevoked {
                transaction,
                reason,
            } => break (transaction, reason),
            _ => continue,
        }
    };
    assert_eq!(transaction, request.transaction);
    assert_eq!(
        reason,
        LaunchRejectionReason::QueuedPriorInput,
        "the reader's queue holds bytes the launch was not reserved against"
    );
    wired
        .bridge
        .answer(
            kr_protocol::ids::RequestId::new(0),
            BridgeAnswer::Launch(LaunchDecision::Rejected(LaunchRejection {
                transaction: request.transaction,
                reason: LaunchRejectionReason::QueuedPriorInput,
                fence_id: request.fence_id,
                prompt_generation: prompt,
                buffer_revision: EditorBufferRevision::new(1),
            })),
        )
        .await
        .expect("answers");
    let refused = tokio::time::timeout(SOON, calling)
        .await
        .expect("the caller was answered")
        .expect("joins")
        .expect("reaches the worker")
        .expect_err("refused");
    assert_eq!(refused.code, ErrorCode::EditorBusy, "{refused}");
    wired.close().await;
}

/// KR-REQ-08.48: the host's answer to the application bypasses the root editor's hold on the
/// person's keys and the recognition of the paste among them, and still waits for a paste that is
/// open.
///
/// Bracketed paste is on, so what the person types is framed, and a launch is reserved, so the
/// root editor holds it: a paste begun and not ended. The application asks while the paste is
/// open, and the lane keeps the answer back rather than put it inside what the person is typing.
/// When the paste ends the answer goes to the terminal first, as a write of its own that belongs to
/// no lease, and the paste the editor held follows it whole. An answer framed as the person's input
/// would belong to a lease, and one held behind the keys would be written after the paste.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_hosts_answer_goes_ahead_of_the_keys_the_root_editor_holds_and_apart_from_the_paste() {
    const ANSWER: &[u8] = b"\x1b[?62;22c";
    const PASTE: &[u8] = b"\x1b[200~pasted";
    const PASTE_END: &[u8] = b"\x1b[201~";
    let mut wired = wired().await;
    let mut client = LocalClient::connect(&wired.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    let holder = holder_over(&mut client, &wired).await;
    let fence = fenced(&mut wired, 1, 1).await;
    // The application turns bracketed paste on, which is when the person's input is framed.
    wired
        .runtime
        .session()
        .ingest_output(b"\x1b[?2004h")
        .expect("the session accepts output");
    let target = wired.target();
    let session_id = wired.session_id;
    let prompt = fence.prompt_generation;
    let calling = tokio::spawn(async move {
        client
            .mutate(
                Method::ShellLaunch,
                ActionId::new(kr_ipc::new_uuid()),
                target,
                &ShellLaunchParams {
                    session_id,
                    command: LaunchCommand::Arguments(vec!["ls".to_owned()]),
                    expected_prompt_generation: prompt,
                    expected_buffer_revision: EditorBufferRevision::new(1),
                    after_input: None,
                },
            )
            .await
    });
    loop {
        match wired.next().await {
            ToBridge::Request { request, .. } if matches!(*request, WorkerRequest::Launch(_)) => {
                break;
            }
            _ => continue,
        }
    }
    let state = |wired: &Wired| wired.runtime.session().fence().expect("a driver").state();
    assert_eq!(state(&wired), FenceState::LaunchReserved);
    let written_before = wired.runtime.input().terminal_writes().len();

    // The person begins a paste. The framer sees it open, and the editor holds it.
    type_keys(&wired, holder, 0, PASTE);
    assert!(
        wired.runtime.session().input().lock().paste_open(),
        "the person's paste is recognised as open"
    );
    // The application asks while it is. Its answer is kept back, so it is not queued for the
    // terminal and cannot land inside the paste.
    wired
        .runtime
        .session()
        .ingest_output(b"\x1b[c")
        .expect("the session accepts output");
    wired.runtime.flush_input();
    assert_eq!(
        wired
            .runtime
            .session()
            .fence()
            .expect("a driver")
            .host_reply_bytes(),
        0,
        "the answer waits for the paste to end"
    );
    assert_eq!(
        state(&wired),
        FenceState::LaunchReserved,
        "the editor still holds the paste"
    );
    assert_eq!(
        wired.runtime.input().terminal_writes().len(),
        written_before,
        "neither the held paste nor the answer has reached the terminal"
    );

    // The paste ends. That opens the gate, and the answer is written while the editor still held
    // the paste it ends.
    type_keys(&wired, holder, 1, PASTE_END);
    let all = [PASTE, PASTE_END].concat();
    let written = || -> Vec<kr_worker::testing::TerminalWrite> {
        wired.runtime.input().terminal_writes()[written_before..].to_vec()
    };
    tokio::time::timeout(SOON, async {
        while written()
            .iter()
            .filter(|write| write.of_a_lease)
            .flat_map(|write| write.bytes.clone())
            .collect::<Vec<u8>>()
            != all
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the held paste reached the terminal once the answer was written");
    let writes = written();
    let ahead = writes.iter().take_while(|write| !write.of_a_lease).count();
    assert_eq!(
        writes[..ahead]
            .iter()
            .flat_map(|write| write.bytes.clone())
            .collect::<Vec<u8>>(),
        ANSWER,
        "the answer is the first thing the terminal is given, and it belongs to no lease: {writes:?}"
    );
    assert!(
        writes[ahead..].iter().all(|write| write.of_a_lease),
        "the paste follows the answer whole, with nothing of the host's inside it: {writes:?}"
    );
    assert!(
        !wired.runtime.session().input().lock().paste_open(),
        "the paste ended"
    );
    calling.abort();
    wired.close().await;
}

/// KR-PERF-002, KR-REQ-08.49: the client whose keys a launch held is told the editor was busy once
/// the host's answer to the application releases them, and the keys reach the terminal first.
///
/// The answer is queued under the session and the input domain, and what the machine says about it
/// that needs the session, the event for the client's subscription, is carried out with the domain
/// let go. The keys it released are in the terminal's queue by then, so the event never describes
/// keys that are still held.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_client_is_told_the_editor_was_busy_after_the_hosts_answer_released_its_keys() {
    let mut wired = wired().await;
    let mut client = LocalClient::connect(&wired.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    let holder = holder_over(&mut client, &wired).await;
    let mut events = {
        let mut session = wired.runtime.session();
        session.subscribe(holder).expect("subscribes")
    };
    let fence = fenced(&mut wired, 1, 1).await;
    let target = wired.target();
    let session_id = wired.session_id;
    let prompt = fence.prompt_generation;
    let calling = tokio::spawn(async move {
        client
            .mutate(
                Method::ShellLaunch,
                ActionId::new(kr_ipc::new_uuid()),
                target,
                &ShellLaunchParams {
                    session_id,
                    command: LaunchCommand::Arguments(vec!["ls".to_owned()]),
                    expected_prompt_generation: prompt,
                    expected_buffer_revision: EditorBufferRevision::new(1),
                    after_input: None,
                },
            )
            .await
    });
    let request = loop {
        match wired.next().await {
            ToBridge::Request { request, .. } => match *request {
                WorkerRequest::Launch(request) => break request,
                _ => continue,
            },
            _ => continue,
        }
    };
    type_keys(&wired, holder, 0, b"held-keys\n");
    assert!(
        !echoed_now(&wired.runtime, b"held-keys"),
        "the launch holds what is typed while it is reserved"
    );

    the_host_answers_the_application(&wired);
    echoed(&wired.runtime, b"held-keys").await;
    let busy = tokio::time::timeout(SOON, async {
        loop {
            match events.recv().await {
                Some(kr_worker::output::OutputDelivery::EditorBusy(event)) => return Some(*event),
                Some(_) => {}
                None => return None,
            }
        }
    })
    .await
    .expect("an attachment event")
    .expect("the stream stayed open");
    assert_eq!(busy.attachment_id, holder);
    assert_eq!(
        busy.input_epoch, fence.input_epoch,
        "the event names the lease the keys were typed under"
    );
    assert_eq!(busy.reason, EditorBusyReason::QueuesNotDrained);
    assert_eq!(
        busy.released_input_bytes.get(),
        b"held-keys\n".len() as u64,
        "the event counts the keys the answer released, and not the answer's own bytes"
    );

    let _ = request;
    calling.abort();
    wired.close().await;
}

/// KR-REQ-08.49: an answer queued while the exchange is in flight withholds the fence the reader's
/// acknowledgement would have published, and the next exchange, from the reader's own snapshot,
/// publishes one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_answer_queued_during_the_exchange_withholds_the_fence_until_the_next_one() {
    let mut wired = wired().await;
    let _holder = wired.holder();
    wired
        .bridge
        .send_event(enter(wired.session_id, 1, 1))
        .await
        .expect("enters");
    let first = asked_for_a_fence(&mut wired).await;
    the_host_answers_the_application(&wired);
    wired
        .bridge
        .answer(kr_protocol::ids::RequestId::new(0), drained(1, 1, first))
        .await
        .expect("acknowledges");
    let withheld = loop {
        match wired.next().await {
            ToBridge::FencePublished(publication) => break publication,
            _ => continue,
        }
    };
    assert!(
        matches!(
            withheld,
            kr_protocol::root::FencePublication::Withheld {
                reason: kr_protocol::root::WithheldReason::QueuesNotDrained,
                ..
            }
        ),
        "an acknowledgement the answer overlapped proves nothing about it: {withheld:?}"
    );
    assert_eq!(
        wired.runtime.session().fence().expect("a driver").state(),
        FenceState::Unfenced
    );

    // The next exchange proves the queues clear only once the answer has reached the terminal, so
    // it begins after the writer has written it.
    until_replies_written(&wired.runtime).await;
    wired
        .bridge
        .send_event(idle(wired.session_id, 1, 1))
        .await
        .expect("idles");
    let second = asked_for_a_fence(&mut wired).await;
    wired
        .bridge
        .answer(kr_protocol::ids::RequestId::new(0), drained(1, 1, second))
        .await
        .expect("acknowledges");
    until_fenced(&wired.runtime).await;
    wired.close().await;
}

/// KR-REQ-08.49: an answer the writer has not yet written when a later exchange begins keeps that
/// exchange from publishing a fence, and one the writer has written lets the exchange after it
/// publish.
///
/// The terminal's writer is held at its input boundary, which is where it waits when the terminal
/// has no room, so the answer stays queued and unwritten for as long as the case wants and nothing
/// here is decided by how long anything took. The first exchange overlaps the answer and is
/// withheld. The second begins after the answer was queued, so what the machine was told of it
/// says nothing about it, and the reader's snapshot was taken before the bytes reach it: the
/// acknowledgement must still not publish. Once the writer has written the answer the next
/// exchange proves the queues clear.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_answer_still_unwritten_when_a_later_exchange_begins_keeps_that_exchange_from_publishing()
 {
    let mut wired = wired().await;
    let _holder = wired.holder();
    wired
        .bridge
        .send_event(enter(wired.session_id, 1, 1))
        .await
        .expect("enters");
    let first = asked_for_a_fence(&mut wired).await;
    // The boundary is held by a thread of its own until the case lets it go, so no guard is held
    // across an await here.
    let boundary = wired.runtime.session().input().lock().input_gate();
    let (holding, held) = std::sync::mpsc::channel();
    let (release, released) = std::sync::mpsc::channel::<()>();
    let holder = std::thread::spawn(move || {
        let _boundary = boundary.lock().expect("the input boundary is not poisoned");
        holding.send(()).expect("the case is waiting");
        let _ = released.recv();
    });
    held.recv().expect("the boundary is held");
    the_host_answers_the_application(&wired);
    wired
        .bridge
        .answer(kr_protocol::ids::RequestId::new(0), drained(1, 1, first))
        .await
        .expect("acknowledges");
    withheld_as_not_drained(&mut wired, "an acknowledgement the answer overlapped").await;

    wired
        .bridge
        .send_event(idle(wired.session_id, 1, 1))
        .await
        .expect("idles");
    let second = asked_for_a_fence(&mut wired).await;
    wired
        .bridge
        .answer(kr_protocol::ids::RequestId::new(0), drained(1, 1, second))
        .await
        .expect("acknowledges");
    withheld_as_not_drained(
        &mut wired,
        "an exchange that began with the answer unwritten",
    )
    .await;
    assert_eq!(
        wired.runtime.session().fence().expect("a driver").state(),
        FenceState::Unfenced
    );

    release.send(()).expect("the holder is waiting");
    holder.join().expect("the holder ended");
    until_replies_written(&wired.runtime).await;
    wired
        .bridge
        .send_event(idle(wired.session_id, 1, 1))
        .await
        .expect("idles");
    let third = asked_for_a_fence(&mut wired).await;
    wired
        .bridge
        .answer(kr_protocol::ids::RequestId::new(0), drained(1, 1, third))
        .await
        .expect("acknowledges");
    until_fenced(&wired.runtime).await;
    wired.close().await;
}

/// Waits until the machine has taken the reader's leave. A takeover the machine takes while it
/// still has the reader asks that reader for a fence, and the leave then withholds that exchange:
/// the publication of that reaches the bridge ahead of the fence a case asks for next.
async fn until_the_reader_has_left(runtime: &SessionRuntime) {
    tokio::time::timeout(SOON, async {
        while runtime.session().fence().expect("a driver").state() != FenceState::Outside {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the reader left the prompt");
}

/// Waits until the writer has written every answer the host queued for the terminal.
async fn until_replies_written(runtime: &SessionRuntime) {
    let owed = runtime.session().input().lock().unwritten_replies();
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        while owed.load(std::sync::atomic::Ordering::Acquire) != 0 {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the writer wrote the host's answer once its boundary was let go");
}

/// Reads the fence publications until one says the queues were not clear.
async fn withheld_as_not_drained(wired: &mut Wired, why: &str) {
    let publication = loop {
        match wired.next().await {
            ToBridge::FencePublished(publication) => break publication,
            _ => continue,
        }
    };
    assert!(
        matches!(
            publication,
            kr_protocol::root::FencePublication::Withheld {
                reason: kr_protocol::root::WithheldReason::QueuesNotDrained,
                ..
            }
        ),
        "{why} proves nothing about the answer: {publication:?}"
    );
}

/// Queues the host's answer to a primary device-attributes question of the application, under the
/// hold of the session the caller has, and expects the fence machine to have taken the reader's
/// fence away and to have counted the answer's bytes.
#[cfg(unix)]
fn the_host_answers_the_applications_question(
    shell: &RealShell,
    session: &mut Session,
    kind: ShellKind,
) {
    let before = session.fence().expect("a driver").host_reply_bytes();
    session
        .ingest_output(b"\x1b[c")
        .expect("the session accepts output");
    shell.runtime.flush_input();
    let driver = session.fence().expect("a driver");
    assert!(
        driver.fence().is_none(),
        "{kind:?}: the answer reached the reader's terminal behind the fence it proved"
    );
    assert_eq!(
        driver.host_reply_bytes() - before,
        b"\x1b[?62;22c".len() as u64
    );
}

/// Whether the PowerShell editor has asked where the cursor is after its prompt, which it does
/// before it reads a key, and the host's reply to it is written.
///
/// The shell asks once before it draws the prompt and the editor asks once more after it, so the
/// second question in what the session retained is the editor's.
#[cfg(unix)]
fn the_powershell_editor_is_reading(shell: &RealShell) -> bool {
    let session = shell.runtime.session();
    let seen = retained(&session);
    let question = b"\x1b[6n";
    let asked = seen
        .windows(question.len())
        .filter(|part| *part == question)
        .count()
        >= 2;
    asked
        && session
            .input()
            .lock()
            .unwritten_replies()
            .load(std::sync::atomic::Ordering::Acquire)
            == 0
}

/// Waits until the reader holds a fence other than `not` that it has proved, and returns it. Where
/// `answering` names a reader, the host answers the application's question in the same hold of the
/// session that saw the fence, so no other answer can enter between the two.
///
/// A PowerShell reader answers a request only at a key it has run, and asks again only after it has
/// reported itself idle, which it does at the end of a key. So where `stepping` is set the wait
/// gives it a key, Ctrl+F on an empty line, whenever it holds no fence, as a person would: the key
/// that follows the report is the one that answers the request the report brought. It gives the
/// key only once the editor is reading. A key typed before then keeps the reader's queue from being
/// clear, and so hides a fence the reader would have proved on its own before its editor had asked
/// where the cursor is, which is the fence an answer written behind it would damage.
#[cfg(unix)]
async fn until_the_reader_proves_a_fence(
    shell: &RealShell,
    keys: &mut RealKeys,
    stepping: bool,
    answering: Option<ShellKind>,
    not: Option<kr_protocol::root::FenceId>,
    within: Duration,
) -> Option<kr_protocol::root::FenceId> {
    tokio::time::timeout(within, async {
        loop {
            {
                let mut session = shell.runtime.session();
                let proved = session
                    .fence()
                    .expect("a driver")
                    .fence()
                    .map(|fence| fence.fence_id);
                if let Some(proved) = proved
                    && Some(proved) != not
                {
                    if let Some(kind) = answering {
                        the_host_answers_the_applications_question(shell, &mut session, kind);
                    }
                    return proved;
                }
            }
            if stepping && the_powershell_editor_is_reading(shell) {
                keys.type_bytes(shell, b"\x06");
                tokio::time::sleep(Duration::from_millis(200)).await;
            } else {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
    })
    .await
    .ok()
}

/// With a real qualified reader of `kind` at its prompt, the host's answer to the application
/// invalidates the fence the reader proved, and the reader proves it again from its own snapshot.
///
/// The mechanism is `FenceDriver::host_reply_queued`, which tells the fence machine of every byte
/// the host queues for the terminal that no person typed. The answer goes into the terminal the
/// real shell is reading, so what the reader's next snapshot accounts for is real input.
///
/// The case starts with the shell, before the editor's first read, and the answer is written the
/// moment the first fence stands. A fence rests on the reader's queues and not on its line, so for
/// PowerShell the case also asks the line the second fence is over to be empty, as the reader says
/// in its acknowledgement: an editor that took the answer's characters into the line would leave it
/// not. A PowerShell editor reads the reply to its question about the cursor from the same input as
/// every other byte, so the answer must not be written before that reply. The case gives the reader
/// no key until the editor has asked where the cursor is, so the first fence stands only if the
/// reader proved it on its own, and a reader that proves one before the editor has asked has the
/// answer written ahead of the reply and damages the editor.
#[cfg(unix)]
async fn a_readers_fence_is_invalidated_by_the_hosts_answer(kind: ShellKind) {
    let package = installed_package_of(kind);
    let shell = RealShell::start(
        &package,
        kr_protocol::session::LaunchProfile::default(),
        Vec::new(),
        None,
    )
    .await;
    // Taking the keys is what starts an exchange, and the real reader answers it.
    let mut keys = shell.keys();
    let stepping = kind == ShellKind::PowerShell;
    // A reader may ask the terminal questions of its own at start (fish does), and the host
    // answers those as it answers the application. So the answer under test is counted from
    // the moment the proved fence is seen, and it is queued under the same hold of the session,
    // which no other answer can enter.
    let proved =
        until_the_reader_proves_a_fence(&shell, &mut keys, stepping, Some(kind), None, SOON)
            .await
            .unwrap_or_else(|| panic!("{kind:?}: the reader never proved a fence"));
    // The reader consumes what it was sent and idles, which is where the exchange is asked for
    // again, and it answers from its own snapshot.
    if until_the_reader_proves_a_fence(
        &shell,
        &mut keys,
        stepping,
        None,
        Some(proved),
        Duration::from_secs(30),
    )
    .await
    .is_none()
    {
        let session = shell.runtime.session();
        let state = session.fence().map(|driver| driver.state());
        let seen = retained(&session);
        panic!(
            "{kind:?}: the reader never proved its queues again; the fence is {state:?} and the \
             session's output ends {}",
            String::from_utf8_lossy(&seen[seen.len().saturating_sub(512)..]).escape_debug()
        )
    }
    if kind == ShellKind::PowerShell {
        use kr_shell_integration::contract::fence::LaunchStanding;
        let session = shell.runtime.session();
        let standing = session.launch_standing();
        let seen = retained(&session);
        assert!(
            matches!(
                standing,
                Some(LaunchStanding::Fenced(editor)) if editor.acknowledged.buffer_empty
            ),
            "{kind:?}: the fence the reader proved again is not over an empty line: {standing:?}; \
             the session's output ends {}",
            String::from_utf8_lossy(&seen[seen.len().saturating_sub(512)..]).escape_debug()
        );
    }
    shell.close().await;
}

/// KR-REQ-08.49: with a real qualified reader of Zsh, Bash or Fish at its prompt, the host's answer
/// to the application invalidates the fence the reader proved, and the reader proves it again from
/// its own snapshot.
///
/// See [`a_readers_fence_is_invalidated_by_the_hosts_answer`] for the mechanism. The PowerShell
/// reader has a case of its own, which needs the package published rather than built.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the built shell packages that KR_SHELL_PACKAGES names; it runs with --ignored in a run that has built them, as the build box's verification does"]
async fn a_real_readers_fence_is_invalidated_by_the_hosts_answer_and_proven_again() {
    for kind in [ShellKind::Zsh, ShellKind::Bash, ShellKind::Fish] {
        a_readers_fence_is_invalidated_by_the_hosts_answer(kind).await;
    }
}

/// What an application at a prompt can ask the terminal. The host's query broker answers each in
/// words of its own, and no answer is a key.
///
/// The cursor questions are asked after [`MOVE_THE_CURSOR`], so that the position the broker
/// reports is not on the first row, where a report cannot be told from a modified function key.
#[cfg(unix)]
const APPLICATION_QUESTIONS: &[(&str, &[u8])] = &[
    ("primary device attributes", b"\x1b[c"),
    ("secondary device attributes", b"\x1b[>c"),
    ("tertiary device attributes", b"\x1b[=c"),
    ("operating status", b"\x1b[5n"),
    ("cursor position", b"\x1b[6n"),
    ("extended cursor position", b"\x1b[?6n"),
    ("printer status", b"\x1b[?15n"),
    ("user-defined keys", b"\x1b[?25n"),
    ("keyboard", b"\x1b[?26n"),
    ("ANSI mode", b"\x1b[4$p"),
    ("DEC mode", b"\x1b[?25$p"),
    ("window state", b"\x1b[11t"),
    ("window position", b"\x1b[13t"),
    ("window size in pixels", b"\x1b[14t"),
    ("cell size in pixels", b"\x1b[16t"),
    ("text area size", b"\x1b[18t"),
    ("screen size", b"\x1b[19t"),
    ("terminal version", b"\x1b[>q"),
    ("keyboard protocol", b"\x1b[?u"),
    ("modify other keys", b"\x1b[?4m"),
    ("setting", b"\x1bP$qm\x1b\\"),
    ("capability", b"\x1bP+q544e\x1b\\"),
    ("foreground colour", b"\x1b]10;?\x1b\\"),
    ("background colour", b"\x1b]11;?\x07"),
    ("palette colour", b"\x1b]4;1;?\x07"),
    ("clipboard", b"\x1b]52;c;?\x07"),
];

/// Moves the engine's cursor to row 5, column 7, which the broker's cursor reports then state.
#[cfg(unix)]
const MOVE_THE_CURSOR: &[u8] = b"\x1b[5;7H";

/// Waits until the reader proves a fence other than `not` while the host's answers are all in the
/// terminal and more than `after` bytes of them have been written, and returns that fence.
///
/// The first fence the reader proves after the answer is the one that rests on the reader having
/// taken it, so waiting for a fence other than the last one is what waits for the reader to have
/// read the answer.
#[cfg(unix)]
async fn until_the_reader_has_taken_the_hosts_answer(
    shell: &RealShell,
    not: kr_protocol::root::FenceId,
    after: u64,
) -> Option<kr_protocol::root::FenceId> {
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            {
                let session = shell.runtime.session();
                // The view holds the input domain, which the count of unwritten answers needs.
                let (written, proved) = {
                    let view = session.fence().expect("a driver");
                    (
                        view.host_reply_bytes(),
                        view.fence().map(|fence| fence.fence_id),
                    )
                };
                if written > after
                    && let Some(proved) = proved
                    && proved != not
                    && session
                        .input()
                        .lock()
                        .unwritten_replies()
                        .load(std::sync::atomic::Ordering::Acquire)
                        == 0
                {
                    return proved;
                }
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .ok()
}

/// How many answers the writer has dropped without writing them to the terminal. The wait above
/// ends when the writer owes no answer, which an answer it dropped also satisfies, so a case checks
/// that this count did not move before it takes the wait to say the terminal was given the answer.
#[cfg(unix)]
fn answers_dropped(shell: &RealShell) -> u64 {
    shell.runtime.session().replies_dropped()
}

/// Says whether the line the reader's newest fence is over is empty, or `None` when no fence
/// stands.
#[cfg(unix)]
fn the_line_under_the_fence_is_empty(shell: &RealShell) -> Option<bool> {
    use kr_shell_integration::contract::fence::LaunchStanding;
    match shell.runtime.session().launch_standing() {
        Some(LaunchStanding::Fenced(editor)) => Some(editor.acknowledged.buffer_empty),
        _ => None,
    }
}

/// Waits until a fence stands over the line the reader edits, and says whether the line is empty,
/// or `None` when none stands within 30 seconds. The wait for the host's answer ends when the
/// machine names a fence other than the last one, which can be before the reader has acknowledged
/// it; this waits for the acknowledgement.
#[cfg(unix)]
async fn until_the_line_under_the_fence_stands(shell: &RealShell) -> Option<bool> {
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            if let Some(empty) = the_line_under_the_fence_is_empty(shell) {
                return empty;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .ok()
}

/// Runs a line that prints a word it puts together from two pieces and waits for the word, which
/// shows the shell takes a line typed after the host's answer and runs it as typed.
#[cfg(unix)]
async fn a_line_typed_afterwards_runs(shell: &RealShell, keys: &mut RealKeys) -> bool {
    keys.type_line(shell, "printf '%s%s\\n' kr-ans wered");
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            if retained(&shell.runtime.session())
                .windows(b"kr-answered".len())
                .any(|part| part == b"kr-answered")
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .is_ok()
}

/// The end of the retained output, for a failure to show.
#[cfg(unix)]
fn the_end_of_the_output(shell: &RealShell) -> String {
    let seen = retained(&shell.runtime.session());
    String::from_utf8_lossy(&seen[seen.len().saturating_sub(300)..])
        .escape_debug()
        .to_string()
}

/// KR-REQ-08.48: with a real qualified reader at its prompt, the host's answer to a question an
/// application put to the terminal never reaches the line the reader edits.
///
/// An application asks the terminal something and ends, or never reads, so the answer the host
/// writes lands in the terminal of a shell at its prompt. The answer is no key the person pressed.
/// The case sends each question an application can ask to the real worker, whose broker answers it,
/// and after each answer waits for the fence the reader proves once it has taken the answer. The
/// fence is over the line the reader edits, which has to be empty, and a line typed afterwards has
/// to run as typed. Each question is asked at a prompt the reader has proved a fence at, so the
/// answer is in the terminal when the reader next looks.
#[cfg(unix)]
async fn a_hosts_answers_stay_out_of_a_real_readers_line(
    kind: ShellKind,
    questions: &[(&str, &[u8])],
) -> Vec<String> {
    let package = installed_package_of(kind);
    let shell = RealShell::start(
        &package,
        kr_protocol::session::LaunchProfile::default(),
        Vec::new(),
        None,
    )
    .await;
    let mut keys = shell.keys();
    let mut proved = until_the_reader_proves_a_fence(
        &shell,
        &mut keys,
        false,
        None,
        None,
        Duration::from_secs(60),
    )
    .await
    .unwrap_or_else(|| panic!("{kind:?}: the reader never proved a fence"));
    let mut failures = Vec::new();
    for (name, question) in questions {
        let dropped = answers_dropped(&shell);
        let after = shell
            .runtime
            .session()
            .fence()
            .expect("a driver")
            .host_reply_bytes();
        {
            let mut session = shell.runtime.session();
            session
                .ingest_output(MOVE_THE_CURSOR)
                .expect("the session accepts output");
            session
                .ingest_output(question)
                .expect("the session accepts output");
        }
        shell.runtime.flush_input();
        let answered = shell
            .runtime
            .session()
            .fence()
            .expect("a driver")
            .host_reply_bytes()
            > after;
        if !answered {
            failures.push(format!("{kind:?}: the host gave no answer to the {name}"));
            continue;
        }
        let Some(again) = until_the_reader_has_taken_the_hosts_answer(&shell, proved, after).await
        else {
            failures.push(format!(
                "{kind:?}: the reader never proved a fence once the host had answered the {name}; \
                 the output ends {}",
                the_end_of_the_output(&shell)
            ));
            break;
        };
        proved = again;
        if answers_dropped(&shell) != dropped {
            failures.push(format!(
                "{kind:?}: the writer dropped the host's answer to the {name} instead of writing \
                 it to the terminal"
            ));
            break;
        }
        if until_the_line_under_the_fence_stands(&shell).await != Some(true) {
            failures.push(format!(
                "{kind:?}: the host's answer to the {name} is in the line the reader edits; the \
                 output ends {}",
                the_end_of_the_output(&shell)
            ));
            break;
        }
    }
    if failures.is_empty() && !a_line_typed_afterwards_runs(&shell, &mut keys).await {
        failures.push(format!(
            "{kind:?}: a line typed after the host's answers did not run as typed; the output \
             ends {}",
            the_end_of_the_output(&shell)
        ));
    }
    shell.close().await;
    failures
}

/// KR-REQ-08.48: with a real qualified reader at its prompt, the host's answer to a question a
/// program the person ran put to the terminal never reaches the line the reader edits.
///
/// The program is `printf`, which writes the question and ends before anything could read the
/// answer, as the programs that do not read their answers do. The host answers it from the
/// terminal's output as it answers every question, and the answer waits in the terminal for the
/// reader of the next prompt.
#[cfg(unix)]
async fn a_hosts_answer_to_a_program_that_ended_stays_out_of_a_real_readers_line(
    kind: ShellKind,
) -> Vec<String> {
    let package = installed_package_of(kind);
    let shell = RealShell::start(
        &package,
        kr_protocol::session::LaunchProfile::default(),
        Vec::new(),
        None,
    )
    .await;
    let mut keys = shell.keys();
    let proved = until_the_reader_proves_a_fence(
        &shell,
        &mut keys,
        false,
        None,
        None,
        Duration::from_secs(60),
    )
    .await
    .unwrap_or_else(|| panic!("{kind:?}: the reader never proved a fence"));
    let dropped = answers_dropped(&shell);
    let after = shell
        .runtime
        .session()
        .fence()
        .expect("a driver")
        .host_reply_bytes();
    keys.type_line(&shell, "printf '\\033[c'");
    let mut failures = Vec::new();
    if until_the_reader_has_taken_the_hosts_answer(&shell, proved, after)
        .await
        .is_none()
    {
        failures.push(format!(
            "{kind:?}: the reader never proved a fence once the program's question was answered; \
             the output ends {}",
            the_end_of_the_output(&shell)
        ));
    } else if answers_dropped(&shell) != dropped {
        failures.push(format!(
            "{kind:?}: the writer dropped the host's answer to the program that ended instead of \
             writing it to the terminal"
        ));
    } else if until_the_line_under_the_fence_stands(&shell).await != Some(true) {
        failures.push(format!(
            "{kind:?}: the host's answer to a program that ended is in the line the reader \
             edits; the output ends {}",
            the_end_of_the_output(&shell)
        ));
    } else if !a_line_typed_afterwards_runs(&shell, &mut keys).await {
        failures.push(format!(
            "{kind:?}: a line typed after the host's answer did not run as typed; the output \
             ends {}",
            the_end_of_the_output(&shell)
        ));
    }
    shell.close().await;
    failures
}

/// KR-REQ-08.48: with a real qualified reader of Zsh, Bash or Fish at its prompt, the host's
/// answers to the questions applications put to the terminal never reach the line the reader edits,
/// and a line typed afterwards runs as typed.
///
/// See [`a_hosts_answers_stay_out_of_a_real_readers_line`] and
/// [`a_hosts_answer_to_a_program_that_ended_stays_out_of_a_real_readers_line`]. The PowerShell
/// reader has a case of its own, which needs the package published rather than built.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the built shell packages that KR_SHELL_PACKAGES names; it runs with --ignored in a run that has built them, as the build box's verification does"]
async fn a_real_readers_line_stays_empty_when_the_host_answers_an_application() {
    let mut failures = Vec::new();
    for kind in [ShellKind::Zsh, ShellKind::Bash, ShellKind::Fish] {
        failures.extend(
            a_hosts_answers_stay_out_of_a_real_readers_line(kind, APPLICATION_QUESTIONS).await,
        );
        failures.extend(
            a_hosts_answer_to_a_program_that_ended_stays_out_of_a_real_readers_line(kind).await,
        );
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// KR-REQ-08.49: with a real qualified PowerShell reader at its prompt, the host's answer to the
/// application invalidates the fence the reader proved, and the reader proves it again from its own
/// snapshot.
///
/// The answer goes into the terminal the real PowerShell is reading, and the fence machine takes it
/// into its account of the input no person typed, as it does for the readers above. The module
/// drops the answer before the editor puts any of it into the line, so the case shows the fence the
/// answer invalidated, the answer's bytes counted, and a fence proved again over a line that is
/// empty. It starts with the shell, before the editor's first read, and writes the answer when the
/// first fence stands. It does not show a fence delayed by an answer that arrives while an exchange
/// is under way.
///
/// It needs the PowerShell package published into the root that `KR_SHELL_PACKAGES` names, by
/// `Publish-KalaReachQualification` with `KR_SHELL_PREFIX` naming the root; a run that names it
/// without one fails.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the PowerShell package published into the root that KR_SHELL_PACKAGES names; it runs with --ignored on a host that has published one, as the build box's verification does"]
async fn a_real_powershell_readers_fence_is_invalidated_by_the_hosts_answer() {
    a_readers_fence_is_invalidated_by_the_hosts_answer(ShellKind::PowerShell).await;
}

/// KR-REQ-08.48, KR-REQ-08.49: with a real qualified PowerShell reader, the host's answers to the
/// application's questions that the host produces after the editor began its read do not go in
/// ahead of the reply to the editor's question about the cursor.
///
/// The editor reads that reply from the same input as every other byte, and joins into it any
/// byte that comes ahead of it: three answers to a device-attributes question ahead of a reply
/// make its column 226222621, and the editor throws and stops answering. The case watches from the
/// start of the shell, so the first read is the one it sees begin: the moment the worker has
/// registered the editor it asks the terminal for its device attributes eight times, which the host
/// answers at once, and it expects the editor to go on to prove a fence over an empty line. What
/// the host held back for the editor's report is written behind it, and the module takes it out of
/// the keys as it does any answer. An answer written ahead of the report makes the case fail: the
/// editor does not get to prove a fence, or has part of an answer in its line.
///
/// It needs the PowerShell package published into the root that `KR_SHELL_PACKAGES` names, as the
/// case above does.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the PowerShell package published into the root that KR_SHELL_PACKAGES names; it runs with --ignored on a host that has published one, as the build box's verification does"]
async fn a_real_powershell_editor_reads_its_cursor_report_whole_while_the_host_answers_the_application()
 {
    let package = installed_package_of(ShellKind::PowerShell);
    let shell = RealShell::start_with_profile(
        &package,
        kr_protocol::session::LaunchProfile::default(),
        Vec::new(),
        None,
        "",
        false,
    )
    .await;
    let mut keys = shell.keys();
    // The worker has registered the first read of the editor: it has not asked where the cursor is.
    // Nothing before this moment can make the session leave `Outside`.
    tokio::time::timeout(REAL_SHELL_LIVENESS, async {
        loop {
            let registered = shell
                .runtime
                .session()
                .fence()
                .is_some_and(|driver| driver.state() != FenceState::Outside);
            if registered {
                return;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("the editor never began a read");
    for _ in 0..8 {
        shell
            .runtime
            .session()
            .ingest_output(b"\x1b[c")
            .expect("the session accepts output");
        shell.runtime.flush_input();
        tokio::task::yield_now().await;
    }
    let proved = until_the_reader_proves_a_fence(
        &shell,
        &mut keys,
        true,
        None,
        None,
        Duration::from_secs(60),
    )
    .await;
    {
        let session = shell.runtime.session();
        let seen = retained(&session);
        assert!(
            proved.is_some(),
            "the editor never proved a fence after the host answered eight questions; the session's \
             output ends {}",
            String::from_utf8_lossy(&seen[seen.len().saturating_sub(512)..]).escape_debug()
        );
        let standing = session.launch_standing();
        assert!(
            matches!(
                standing,
                Some(kr_shell_integration::contract::fence::LaunchStanding::Fenced(editor))
                    if editor.acknowledged.buffer_empty
            ),
            "the fence the editor proved is not over an empty line: {standing:?}; the session's \
             output ends {}",
            String::from_utf8_lossy(&seen[seen.len().saturating_sub(512)..]).escape_debug()
        );
    }
    shell.close().await;
}

// --------------------------------------------------------------------------------------------
// Ownership transfer during an end of input, at a real root prompt.
// --------------------------------------------------------------------------------------------

/// What a terminal sends to end its input at an empty prompt: the byte the tty's `VEOF` is by
/// default.
#[cfg(unix)]
const END_OF_INPUT: &[u8] = &[0x04];

/// How many end-of-input bytes the terminal's writer has written to the pseudo-terminal for a
/// lease's input: the deliveries the shell was given, whatever it did with them.
#[cfg(unix)]
fn end_of_input_writes(shell: &RealShell) -> usize {
    shell
        .runtime
        .input()
        .terminal_writes()
        .iter()
        .filter(|write| write.of_a_lease)
        .map(|write| {
            write
                .bytes
                .iter()
                .filter(|byte| **byte == END_OF_INPUT[0])
                .count()
        })
        .sum()
}

/// How many times a real session's retained output says what a bridge prints when it consumes an
/// end-of-input gesture it cannot attribute.
#[cfg(unix)]
fn hints_printed(shell: &RealShell) -> usize {
    let seen = retained(&shell.runtime.session());
    let hint = kr_protocol::root::DETACH_HINT.as_bytes();
    seen.windows(hint.len())
        .filter(|window| *window == hint)
        .count()
}

#[cfg(unix)]
impl RealShell {
    /// The attachments the session holds.
    fn attached(&self) -> Vec<AttachmentId> {
        self.runtime
            .session()
            .attachments()
            .iter()
            .map(|summary| summary.attachment_id)
            .collect()
    }

    /// Waits until the reader has proved a fence for `attachment`: the shell is at an empty prompt
    /// and the worker holds the proof that the keys reaching it are that attachment's.
    async fn until_fenced_for(&self, attachment: AttachmentId) {
        tokio::time::timeout(REAL_SHELL_LIVENESS, async {
            loop {
                {
                    let session = self.runtime.session();
                    let driver = session.fence().expect("a driver");
                    if driver.state() == FenceState::Fenced
                        && driver
                            .fence()
                            .is_some_and(|fence| fence.originating_attachment == attachment)
                    {
                        return;
                    }
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("the reader never proved a fence for {attachment}"));
    }

    /// Waits until the reader has proved a fence for `attachment` and the fence has been written to
    /// the terminal, and returns the session, held.
    ///
    /// The fence is written by the connection's writer, which takes the session, and a byte queued
    /// while the fence is unwritten waits behind it. A case that holds the session across a byte
    /// takes the hold only when no fence is unwritten: taken earlier, the byte would wait for a
    /// writer that waits for the case.
    async fn hold_when_fenced_for(
        &self,
        attachment: AttachmentId,
    ) -> std::sync::MutexGuard<'_, Session> {
        tokio::time::timeout(REAL_SHELL_LIVENESS, async {
            loop {
                {
                    let session = self.runtime.session();
                    let ready = {
                        let driver = session.fence().expect("a driver");
                        driver.state() == FenceState::Fenced
                            && driver
                                .fence()
                                .is_some_and(|fence| fence.originating_attachment == attachment)
                            && driver.unwritten_fence().is_none()
                    };
                    if ready {
                        return session;
                    }
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("the reader never proved a written fence for {attachment}"))
    }

    /// Waits until the session no longer holds `attachment`.
    async fn until_gone(&self, attachment: AttachmentId) {
        tokio::time::timeout(REAL_SHELL_LIVENESS, async {
            while self.attached().contains(&attachment) {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{attachment} was not taken off the session"));
    }

    /// Types a command whose output the shell's own echo of the line cannot make, and waits for it
    /// and for the prompt after it: the shell took what it was typed and is back at an empty prompt
    /// whose fence the reader has proved anew for `keys`.
    ///
    /// The output comes before the prompt that follows it. A byte typed between the two reaches a
    /// reader that has not yet proved its queues, which is a different case from the one under test.
    async fn answers_a_command(&self, keys: &mut RealKeys, word: &str) {
        let before = {
            let session = self.runtime.session();
            let driver = session.fence().expect("a driver");
            driver.fence().map(|fence| fence.fence_id)
        };
        keys.type_line(self, &format!("printf 'kr-%s-ran\\n' {word}"));
        // The terminal writes the line end it is asked for as a carriage return and a line feed.
        self.produced(format!("kr-{word}-ran\r\n").as_bytes(), 1)
            .await;
        tokio::time::timeout(REAL_SHELL_LIVENESS, async {
            loop {
                {
                    let session = self.runtime.session();
                    let driver = session.fence().expect("a driver");
                    if driver.state() == FenceState::Fenced
                        && driver.fence().is_some_and(|fence| {
                            fence.originating_attachment == keys.attachment_id
                                && Some(fence.fence_id) != before
                        })
                    {
                        return;
                    }
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("no prompt followed the command {word}"));
    }
}

/// KR-REQ-27.05, ownership transfer during an end of input: an end of input typed at the empty
/// prompt of a real root shell, in each of the three ways a takeover can meet it. The end of input
/// is the shell's: it reaches it once, from the attachment that held the lease, and removes that
/// attachment alone; or it does not reach it, and the refusal is recorded. It is never the next
/// holder's, and it never ends the shell.
///
/// "Once" is the number of end-of-input bytes the terminal's writer wrote for a lease's input, which
/// the case reads after each step: the bridge prints one hint for a prompt whatever the number of
/// gestures it consumed there, so the hint alone cannot tell one delivery from two.
///
/// * The takeover first: the old holder's end of input carries a lease it no longer holds and is
///   refused at the worker (`LeaseLost`), so none is written, the shell prints no hint, and takes
///   the next holder's command.
/// * The end of input reached the terminal and the takeover came before the shell's detach was
///   handled (the session is held across both, so the order is the case's): the detach names a
///   fence the takeover invalidated, so it is refused, nobody is taken off, the shell consumes the
///   gesture and prints the hint once, and the next holder's command runs. The takeover's
///   invalidation goes out under the same hold, so a bridge that reads it before it reads the
///   gesture finds the gesture without a fence and consumes it as a missing one; the outcome is the
///   same, and the case holds the outcome.
/// * The detach handled first: the holder is taken off the session once and the attachment that
///   waited is untouched; its own end of input, typed after it takes the keys and the reader proves
///   a fence for it, takes it off and nothing else.
///
/// Zsh and Bash are the shells whose package patches the editor's own end-of-file decision; Fish
/// binds its own gesture. A shell that closed on the gesture, or that took the wrong attachment off,
/// fails the first case that sees it.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the built shell packages that KR_SHELL_PACKAGES names; it runs with --ignored in a run that has built them"]
async fn a_takeover_racing_an_end_of_input_at_a_real_prompt_reaches_the_shell_once_from_its_holder_or_not_at_all()
 {
    for kind in [ShellKind::Zsh, ShellKind::Bash, ShellKind::Fish] {
        let package = installed_package_of(kind);
        let start = || {
            RealShell::start(
                &package,
                kr_protocol::session::LaunchProfile::default(),
                Vec::new(),
                None,
            )
        };

        // The takeover first.
        {
            let shell = start().await;
            let first = shell.keys();
            let second = shell.terminal_attached();
            shell.until_fenced_for(first.attachment_id).await;
            let (refused, epoch) = {
                let mut session = shell.runtime.session();
                session
                    .acquire_input(second, ConnectionId::new(kr_ipc::new_uuid()), None)
                    .expect("the second terminal takes the keys");
                let epoch = session.lease().epoch.get();
                (
                    session.write_input(
                        first.attachment_id,
                        first.epoch,
                        first.sequence,
                        END_OF_INPUT,
                        None,
                        std::time::Instant::now(),
                    ),
                    epoch,
                )
            };
            assert!(
                matches!(refused, Err(kr_worker::WorkerError::LeaseLost)),
                "{kind:?}: an end of input typed under a lease the terminal no longer holds was not \
                 refused as a lost lease: {refused:?}"
            );
            let mut second = RealKeys {
                attachment_id: second,
                epoch,
                sequence: 0,
            };
            shell.until_fenced_for(second.attachment_id).await;
            shell.answers_a_command(&mut second, "first").await;
            assert_eq!(
                end_of_input_writes(&shell),
                0,
                "{kind:?}: a refused end of input was written to the terminal"
            );
            assert_eq!(
                hints_printed(&shell),
                0,
                "{kind:?}: the shell was given an end of input that was refused"
            );
            assert_eq!(
                shell.attached().len(),
                2,
                "{kind:?}: a refused end of input took an attachment off"
            );
            assert_eq!(
                shell.runtime.state(),
                kr_protocol::session::SessionState::Live
            );
            assert!(shell.close().await, "{kind:?}: the session did not close");
        }

        // The end of input reached the terminal; the takeover came before the detach was handled.
        {
            let shell = start().await;
            let first = shell.keys();
            let second = shell.terminal_attached();
            let epoch = {
                // Held across the write and the takeover: the bridge handles the shell's detach
                // under this hold, so it is handled after the takeover whatever the shell does. The
                // hold is taken once the fence is written, so the byte has nothing to wait behind.
                let mut session = shell.hold_when_fenced_for(first.attachment_id).await;
                session
                    .write_input(
                        first.attachment_id,
                        first.epoch,
                        first.sequence,
                        END_OF_INPUT,
                        None,
                        std::time::Instant::now(),
                    )
                    .expect("the holder's end of input is accepted");
                shell.runtime.flush_input();
                // The byte is the terminal's before the lease moves, so what the takeover leaves
                // behind is nothing, and the shell has been given the gesture.
                let started = std::time::Instant::now();
                while end_of_input_writes(&shell) == 0 {
                    assert!(
                        started.elapsed() < REAL_SHELL_LIVENESS,
                        "{kind:?}: the end of input was never written to the terminal"
                    );
                    std::thread::sleep(Duration::from_millis(5));
                }
                let acquired = session
                    .acquire_input(second, ConnectionId::new(kr_ipc::new_uuid()), None)
                    .expect("the second terminal takes the keys");
                assert_eq!(
                    acquired.discarded_bytes,
                    U64::new(0),
                    "{kind:?}: the takeover discarded bytes that were already the terminal's"
                );
                session.lease().epoch.get()
            };
            let mut second = RealKeys {
                attachment_id: second,
                epoch,
                sequence: 0,
            };
            // The shell consumes the gesture and says once how to detach by hand.
            tokio::time::timeout(REAL_SHELL_LIVENESS, async {
                while hints_printed(&shell) == 0 {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            })
            .await
            .unwrap_or_else(|_| {
                panic!(
                    "{kind:?}: the shell consumed an end of input with a stale fence and did not \
                     say how to detach"
                )
            });
            shell.until_fenced_for(second.attachment_id).await;
            shell.answers_a_command(&mut second, "second").await;
            assert_eq!(
                end_of_input_writes(&shell),
                1,
                "{kind:?}: the holder's end of input reached the terminal once"
            );
            assert_eq!(
                hints_printed(&shell),
                1,
                "{kind:?}: the gesture was consumed once"
            );
            let held = shell.attached();
            assert!(
                held.contains(&first.attachment_id) && held.contains(&second.attachment_id),
                "{kind:?}: an end of input that lost the takeover took an attachment off: {held:?}"
            );
            assert_eq!(
                shell.runtime.state(),
                kr_protocol::session::SessionState::Live
            );
            assert!(shell.close().await, "{kind:?}: the session did not close");
        }

        // The detach handled first.
        {
            let shell = start().await;
            let mut first = shell.keys();
            let waiting = shell.terminal_attached();
            shell.until_fenced_for(first.attachment_id).await;
            shell
                .runtime
                .session()
                .write_input(
                    first.attachment_id,
                    first.epoch,
                    first.sequence,
                    END_OF_INPUT,
                    None,
                    std::time::Instant::now(),
                )
                .expect("the holder's end of input is accepted");
            first.sequence += 1;
            shell.runtime.flush_input();
            shell.until_gone(first.attachment_id).await;
            assert_eq!(
                shell.attached(),
                vec![waiting],
                "{kind:?}: the end of input took the holder off, and nothing else"
            );
            assert_eq!(
                end_of_input_writes(&shell),
                1,
                "{kind:?}: the holder's end of input reached the terminal once"
            );
            assert_eq!(
                hints_printed(&shell),
                0,
                "{kind:?}: a detach that was accepted printed the hint"
            );
            // The next holder is attributed its own gesture, and the shell is still there to take it.
            let mut next = shell.takes_the_keys(waiting);
            shell.until_fenced_for(waiting).await;
            shell.answers_a_command(&mut next, "third").await;
            assert_eq!(
                hints_printed(&shell),
                0,
                "{kind:?}: the shell consumed the first gesture as one it could not attribute"
            );
            shell
                .runtime
                .session()
                .write_input(
                    next.attachment_id,
                    next.epoch,
                    next.sequence,
                    END_OF_INPUT,
                    None,
                    std::time::Instant::now(),
                )
                .expect("the next holder's end of input is accepted");
            shell.runtime.flush_input();
            shell.until_gone(waiting).await;
            assert_eq!(
                shell.attached(),
                Vec::<AttachmentId>::new(),
                "{kind:?}: each gesture took off the attachment that typed it"
            );
            assert_eq!(
                end_of_input_writes(&shell),
                2,
                "{kind:?}: each holder's end of input reached the terminal once"
            );
            assert_eq!(
                hints_printed(&shell),
                0,
                "{kind:?}: an accepted detach printed the hint"
            );
            assert_eq!(
                shell.runtime.state(),
                kr_protocol::session::SessionState::Live,
                "{kind:?}: the end of input closed the session"
            );
            assert!(shell.close().await, "{kind:?}: the session did not close");
        }
    }
}

/// KR-REQ-27.05, the root shell killed on its own: the real shell of a qualified package, at its
/// empty prompt with two terminals attached, is killed outright by a signal. The session closes with
/// the kill signal that ended the shell, the record names it, and the shell is gone. The shell is
/// the package's own, as a managed session runs it, with its editor reader and its bridge; the root
/// program the daemon fault suite kills is a script that stands in for one, and that suite is where
/// the worker is shown to end by itself and the daemon to keep the record. This case runs in the
/// worker's own runtime, with no daemon.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the built shell packages that KR_SHELL_PACKAGES names; it runs with --ignored in a run that has built them"]
async fn a_real_root_shell_killed_at_its_prompt_closes_its_session_with_the_signal() {
    for kind in [ShellKind::Zsh, ShellKind::Bash, ShellKind::Fish] {
        let package = installed_package_of(kind);
        let shell = RealShell::start(
            &package,
            kr_protocol::session::LaunchProfile::default(),
            Vec::new(),
            None,
        )
        .await;
        let first = shell.keys();
        let _second = shell.terminal_attached();
        shell.until_fenced_for(first.attachment_id).await;
        // The control: a shell nobody kills is live, with both terminals on it.
        assert_eq!(
            shell.runtime.state(),
            kr_protocol::session::SessionState::Live,
            "{kind:?}: the session is live before the kill"
        );
        assert_eq!(
            shell.attached().len(),
            2,
            "{kind:?}: both terminals are attached before the kill"
        );
        let root = shell
            .runtime
            .session()
            .root_identity()
            .expect("the launched shell has a process identity");
        assert_eq!(
            kr_ipc::identity::process_state(&root),
            kr_ipc::identity::ProcessState::Running,
            "{kind:?}: the shell is running before the kill"
        );

        rustix::process::kill_process(
            rustix::process::Pid::from_raw(i32::try_from(root.pid.get()).expect("an identifier"))
                .expect("a process identifier"),
            rustix::process::Signal::KILL,
        )
        .expect("kills the shell");

        let closure = tokio::time::timeout(REAL_SHELL_LIVENESS, shell.runtime.wait_closed())
            .await
            .unwrap_or_else(|_| {
                panic!("{kind:?}: the session did not close when its shell was killed")
            });
        assert_eq!(
            closure.reason,
            ClosureReason::RootSignal,
            "{kind:?}: the closure names a signal as what ended the shell: {closure:?}"
        );
        assert!(
            closure
                .root_signal
                .0
                .as_ref()
                .is_some_and(|signal| signal.to_ascii_lowercase().contains("kill")),
            "{kind:?}: and the record names the kill signal: {closure:?}"
        );
        assert_eq!(
            shell.runtime.state(),
            kr_protocol::session::SessionState::Closed,
            "{kind:?}: the session is closed"
        );
        assert_eq!(
            kr_ipc::identity::process_state(&root),
            kr_ipc::identity::ProcessState::Ended,
            "{kind:?}: the shell is gone"
        );
        shell.bridge_task.abort();
    }
}

// --------------------------------------------------------------------------------------------
// KR-REQ-13.11: `shell.launch.surface` says whether a launch could be made at the root editor now,
// and the press agrees with it.
// --------------------------------------------------------------------------------------------

/// Connects the way the host's own caller does, which sees the live screen.
async fn surface_client(wired: &Wired) -> LocalClient {
    LocalClient::connect(&wired.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects")
}

/// Asks the worker for the launch surface over `client`.
async fn surface_over(
    client: &mut LocalClient,
    session_id: SessionId,
) -> kr_protocol::root::ShellLaunchSurfaceResult {
    client
        .request(
            Method::ShellLaunchSurface,
            &kr_protocol::root::ShellLaunchSurfaceParams { session_id },
        )
        .await
        .expect("reaches the worker")
        .expect("reads")
        .to_typed()
        .expect("decodes")
}

/// The reason a read gives for the editor not being verified. A verified one fails the case.
fn reason_of(
    surface: &kr_protocol::root::ShellLaunchSurfaceResult,
) -> kr_protocol::root::LaunchUnverified {
    match &surface.editor {
        kr_protocol::root::LaunchEditor::Unverified { reason } => *reason,
        kr_protocol::root::LaunchEditor::Verified { .. } => {
            panic!("the editor is verified: {surface:?}")
        }
    }
}

/// The numbers a verified read names. An unverified one fails the case.
fn verified_numbers(
    surface: &kr_protocol::root::ShellLaunchSurfaceResult,
) -> (PromptGeneration, EditorBufferRevision, CwdRevision) {
    match &surface.editor {
        kr_protocol::root::LaunchEditor::Verified {
            prompt_generation,
            buffer_revision,
            cwd_revision,
        } => (*prompt_generation, *buffer_revision, *cwd_revision),
        kr_protocol::root::LaunchEditor::Unverified { reason } => {
            panic!("the editor is not verified ({reason:?}): {surface:?}")
        }
    }
}

/// A launch of `command` that quotes `generation` and `revision`.
fn launch_quoting(
    wired: &Wired,
    generation: PromptGeneration,
    revision: EditorBufferRevision,
    command: &[&str],
) -> ShellLaunchParams {
    ShellLaunchParams {
        session_id: wired.session_id,
        command: LaunchCommand::Arguments(command.iter().map(|word| (*word).to_owned()).collect()),
        expected_prompt_generation: generation,
        expected_buffer_revision: revision,
        after_input: None,
    }
}

/// Presses a launch on `client`, which comes back with the answer.
fn pressing(
    mut client: LocalClient,
    target: ActionTarget,
    params: ShellLaunchParams,
) -> tokio::task::JoinHandle<(
    LocalClient,
    std::result::Result<kr_protocol::envelope::ParamsValue, kr_protocol::error::ProtocolError>,
)> {
    tokio::spawn(async move {
        let outcome = client
            .mutate(
                Method::ShellLaunch,
                ActionId::new(kr_ipc::new_uuid()),
                target,
                &params,
            )
            .await
            .expect("reaches the worker");
        (client, outcome)
    })
}

/// Waits for the launch the worker hands the reader's mailbox.
async fn the_reader_is_asked(
    wired: &mut Wired,
) -> kr_shell_integration::contract::requests::LaunchMailboxRequest {
    loop {
        if let ToBridge::Request { request, .. } = wired.next().await
            && let WorkerRequest::Launch(request) = *request
        {
            return request;
        }
    }
}

/// The reader installs the launch it was asked for.
async fn the_reader_installs(
    wired: &mut Wired,
    request: &kr_shell_integration::contract::requests::LaunchMailboxRequest,
    generation: PromptGeneration,
    buffer: EditorBufferRevision,
) {
    wired
        .bridge
        .answer(
            kr_protocol::ids::RequestId::new(0),
            BridgeAnswer::Launch(LaunchDecision::Accepted(LaunchAccepted {
                transaction: request.transaction,
                installed: request.command.clone(),
                fence_id: request.fence_id,
                prompt_generation: generation,
                buffer_revision: buffer,
                reader_revision: ReaderRevision::new(1),
            })),
        )
        .await
        .expect("installs");
}

/// The reader refuses the launch it was asked for.
async fn the_reader_refuses(
    wired: &mut Wired,
    request: &kr_shell_integration::contract::requests::LaunchMailboxRequest,
    reason: LaunchRejectionReason,
    generation: PromptGeneration,
) {
    wired
        .bridge
        .answer(
            kr_protocol::ids::RequestId::new(0),
            BridgeAnswer::Launch(LaunchDecision::Rejected(LaunchRejection {
                transaction: request.transaction,
                reason,
                fence_id: request.fence_id,
                prompt_generation: generation,
                buffer_revision: EditorBufferRevision::new(1),
            })),
        )
        .await
        .expect("refuses");
}

/// Reads the worker's frames until it has handled every event sent before this call, and returns
/// them.
///
/// The frames on the bridge's endpoint arrive in the order the worker sent them and the worker
/// handles the reader's events in the order they came, so once the answer to a later event is
/// here, the worker has handled everything before it and every frame it sent for that has been
/// read.
async fn settled(wired: &mut Wired) -> Vec<ToBridge> {
    wired
        .bridge
        .send_event(BridgeEvent::CommandBlock(Box::new(
            kr_protocol::root::RootCommandBlockParams {
                session_id: wired.session_id,
                prompt_generation: PromptGeneration::new(1),
                command: "true".to_owned(),
                started_at_ms: kr_protocol::scalars::TimestampMs::new(1_700_000_000_000),
                duration_ms: Nullable::null(),
                exit_status: Nullable::null(),
                cwd: "/tmp".to_owned(),
                cwd_revision: CwdRevision::new(1),
            },
        )))
        .await
        .expect("reports");
    let mut seen = Vec::new();
    loop {
        let frame = wired.next().await;
        if let ToBridge::EventResult { result, .. } = &frame
            && matches!(
                **result,
                kr_shell_integration::contract::transport::EventOutcome::CommandBlockRecorded(_)
            )
        {
            return seen;
        }
        seen.push(frame);
    }
}

/// Fails the case if a launch reached the reader's mailbox.
async fn nothing_was_asked_of_the_reader(wired: &mut Wired) {
    for frame in settled(wired).await {
        assert!(
            !matches!(&frame, ToBridge::Request { request, .. } if matches!(**request, WorkerRequest::Launch(_))),
            "a launch reached the reader: {frame:?}"
        );
    }
}

/// The reader leaves the prompt it is at.
async fn the_reader_leaves(wired: &mut Wired, prompt: u64) {
    wired
        .bridge
        .send_event(BridgeEvent::EditorLeave(RootEditorLeaveParams {
            session_id: wired.session_id,
            prompt_generation: PromptGeneration::new(prompt),
            reader_revision: ReaderRevision::new(1),
            reason: kr_protocol::root::EditorLeaveReason::ReaderTakeover,
        }))
        .await
        .expect("leaves");
    let _ = settled(wired).await;
}

/// Takes a session whose shell ignores an interrupt to a stage of its own: managed, registered, with
/// the keys held by an attachment of `client`'s connection and a fence published at `prompt`.
async fn wired_ignoring_interrupts() -> Wired {
    wired_built(
        ShellMode::Managed,
        true,
        Bridging::on_a_clock_of_its_own(),
        |config| {
            // Bracketed paste on, so a lone Escape may begin a delimiter, and an interrupt ignored.
            config.shell = kr_worker::testing::posix_script(
                "printf '\\033[?2004hkr-ready.'; trap '' INT; exec cat",
            );
        },
    )
    .await
}

/// What a reader built from the 0.78 package decodes of the answer to a launch: the three members
/// that package named, in a type that is closed as that package's was.
#[derive(Debug, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct EarlierLaunchResult {
    fence_id: kr_protocol::root::FenceId,
    prompt_generation: PromptGeneration,
    buffer_revision: EditorBufferRevision,
}

/// The answer to a launch, read as a 0.78 reader reads it, with the members it has on the wire.
fn read_as_the_earlier_package(answer: &kr_protocol::envelope::ParamsValue) -> EarlierLaunchResult {
    let mut members: Vec<&str> = answer
        .as_value()
        .as_map()
        .expect("an answer is a map")
        .entries()
        .iter()
        .map(|(name, _)| name.as_str())
        .collect();
    members.sort_unstable();
    assert_eq!(
        members,
        ["buffer_revision", "fence_id", "prompt_generation"],
        "the answer to a launch has the members it had at the 0.78 package, and no provenance"
    );
    kr_cbor::from_canonical_value(answer.as_value())
        .expect("a reader built from the 0.78 package reads the answer to a launch")
}

/// How long, counted from the first try, another try of a read of a receipt may start after the
/// worker answered that it did not take the session in time. It is not a liveness bound: a client
/// of the host sends an idempotent read again, at most three times, after a transient code, so a
/// session that stays held for longer than a real client waits is a failure of the case, and this
/// is that wait and not a ceiling for a slow machine. It does not cut a try that is under way: that
/// one is bound by `WORKER_ANSWER_LIVENESS`.
const RECEIPT_READ_DEADLINE: Duration = Duration::from_secs(2);

/// How long a read of a receipt waits before it asks again.
const RECEIPT_READ_PAUSE: Duration = Duration::from_millis(50);

/// What the worker says of a read of a receipt that did not take the session in time, journal
/// prefix included. The whole of it is compared and no part of it: the store's own answer holds
/// "did not answer in time" as well, and it is a fault that a second ask must not hide.
const RECEIPT_READ_MISSED_TAKE: &str = "the session journal is unavailable: \
     The session did not answer in time, so the receipt was not read.";

/// What the client gives back for a read: the host's answer or its refusal, or the failure of the
/// connection.
type ReceiptAnswer<E> =
    Result<Result<kr_protocol::envelope::ParamsValue, kr_protocol::error::ProtocolError>, E>;

/// Reads a receipt with `ask`, and asks again when the worker answered that it did not take the
/// session in time, and for nothing else.
///
/// The worker gives up a read that does not get its session within a short bound, and answers
/// `STORAGE_UNAVAILABLE` as transient. A client asks an idempotent read again for that, so the
/// helper asks the same read again, `RECEIPT_READ_PAUSE` after each answer. The deadline of
/// `RECEIPT_READ_DEADLINE` is taken once, before the first try, and it decides one thing: whether
/// another try may start after a miss. At the deadline the failure gives the number of tries, the
/// time they covered and the last refusal. Each miss says so on the process's standard error, past
/// the output capture of a passing case, with the case's name, the try's number and the time since
/// the first try, so that a log shows how often the take misses; the worker's diagnostics writer
/// may drop a line, so the lines are a lower count.
///
/// The deadline cuts no try that is under way, and a receipt that comes after it is accepted: a
/// loaded host answers late, and that is no fault of the worker. Each try is bound by
/// `WORKER_ANSWER_LIVENESS` instead, which decides nothing but tells an answer that was lost from
/// one that is late; a try with no answer by then fails the read, and the failure names the bound
/// and the try.
///
/// Every other answer is the caller's at once: a receipt is returned, and a failure of the
/// connection, a decode error, another refusal and the store's own sentence fail the read at the
/// first try.
async fn read_receipt<E: std::fmt::Debug>(
    ask: impl AsyncFnMut() -> ReceiptAnswer<E>,
) -> kr_protocol::envelope::ParamsValue {
    try_read_receipt(ask)
        .await
        .unwrap_or_else(|failure| panic!("{failure}"))
}

/// [`read_receipt`] with its failure returned as text, so that a case can judge the failure itself.
async fn try_read_receipt<E: std::fmt::Debug>(
    mut ask: impl AsyncFnMut() -> ReceiptAnswer<E>,
) -> Result<kr_protocol::envelope::ParamsValue, String> {
    let started = tokio::time::Instant::now();
    let deadline = started + RECEIPT_READ_DEADLINE;
    let mut tries = 0_u32;
    loop {
        tries += 1;
        let answer = tokio::time::timeout(WORKER_ANSWER_LIVENESS, ask())
            .await
            .map_err(|_| {
                format!(
                    "the read of the receipt had no answer within the liveness bound of {} s on \
                     try {tries}",
                    WORKER_ANSWER_LIVENESS.as_secs()
                )
            })?;
        let refusal = match answer {
            Ok(Ok(receipt)) => return Ok(receipt),
            Ok(Err(refusal)) => refusal,
            Err(error) => {
                return Err(format!(
                    "the read of the receipt did not reach the worker on try {tries}: {error:?}"
                ));
            }
        };
        let missed_take = refusal.code == ErrorCode::StorageUnavailable
            && refusal.retry == kr_protocol::error::RetryCategory::Transient
            && refusal.message == RECEIPT_READ_MISSED_TAKE;
        if !missed_take {
            return Err(format!(
                "the receipt is not read on try {tries}: {refusal:?}"
            ));
        }
        let covered = started.elapsed();
        // Offered to the process's own standard error through the worker's diagnostics, which a
        // passing case's output capture does not hold back: a miss that the case then survives is
        // what this line is for. The writer may drop a line, so the lines are a lower count.
        let thread = std::thread::current();
        kr_worker::diagnostics::tell(format_args!(
            "receipt-read-miss {} try {tries} after {} ms",
            thread.name().unwrap_or("a thread with no name"),
            covered.as_millis()
        ));
        let now = tokio::time::Instant::now();
        if now >= deadline {
            return Err(format!(
                "the receipt is not read after {tries} tries over {} ms, which is the deadline of \
                 {} ms; the worker kept answering that it did not take the session in time: \
                 {refusal:?}",
                covered.as_millis(),
                RECEIPT_READ_DEADLINE.as_millis()
            ));
        }
        tokio::time::sleep_until((now + RECEIPT_READ_PAUSE).min(deadline)).await;
    }
}

/// The worker's answer to a read of a receipt that did not take the session in time.
fn a_missed_take() -> kr_protocol::error::ProtocolError {
    kr_protocol::error::ProtocolError {
        code: ErrorCode::StorageUnavailable,
        message: RECEIPT_READ_MISSED_TAKE.to_owned(),
        retry: kr_protocol::error::RetryCategory::Transient,
        diagnostic_id: Nullable::null(),
        link_fenced: false,
    }
}

/// A read of a receipt whose every answer is that the worker did not take the session in time is
/// asked again until its deadline, and then fails; the failure counts the tries.
///
/// The clock is paused, so the figures are exact: a try at the start and one every
/// `RECEIPT_READ_PAUSE` up to the deadline, which is 41 tries, and the read ends at the deadline.
/// The answerer has a count limit of its own: a helper that took a new deadline at each try would
/// otherwise ask for ever.
#[tokio::test(start_paused = true)]
async fn a_receipt_read_that_misses_its_take_without_end_fails_at_its_deadline_and_counts_the_tries()
 {
    const SCRIPTED_ASKS_LIMIT: u32 = 100;
    let expected_tries =
        u32::try_from(RECEIPT_READ_DEADLINE.as_millis() / RECEIPT_READ_PAUSE.as_millis() + 1)
            .expect("a count");
    let started = tokio::time::Instant::now();
    let mut asked = 0_u32;
    let Err(failure) = try_read_receipt(async || -> ReceiptAnswer<std::convert::Infallible> {
        asked += 1;
        assert!(
            asked <= SCRIPTED_ASKS_LIMIT,
            "the read asked {asked} times and is still not at its deadline: it takes a new one at \
             each try"
        );
        Ok(Err(a_missed_take()))
    })
    .await
    else {
        panic!("a take that is missed without end is no receipt");
    };
    assert_eq!(asked, expected_tries, "the read was asked at each pause");
    assert!(
        failure.contains(&format!("after {asked} tries")),
        "the failure counts the tries, {asked}: {failure}"
    );
    assert_eq!(
        started.elapsed(),
        RECEIPT_READ_DEADLINE,
        "the read ended at its deadline: {failure}"
    );
}

/// The store's own sentence also says that something did not answer in time, and it is a fault: the
/// read fails at the first answer and is not asked again.
#[tokio::test(start_paused = true)]
async fn a_receipt_read_refused_with_the_stores_sentence_fails_at_the_first_answer() {
    let mut asked = 0_u32;
    let Err(failure) = try_read_receipt(async || -> ReceiptAnswer<std::convert::Infallible> {
        asked += 1;
        Ok(Err(kr_protocol::error::ProtocolError {
            message: "the session journal is unavailable: The session's store did not answer in \
                      time, so the receipt was not read."
                .to_owned(),
            ..a_missed_take()
        }))
    })
    .await
    else {
        panic!("the store's sentence is no receipt");
    };
    assert_eq!(asked, 1, "the read was asked once: {failure}");
    assert!(
        failure.contains("try 1") && failure.contains("The session's store did not answer"),
        "the failure is the first answer, whole: {failure}"
    );
}

/// A receipt that a script gives, which no other value of these cases equals.
fn a_receipt_of(words: &str) -> kr_protocol::envelope::ParamsValue {
    kr_protocol::envelope::ParamsValue::from_typed(words).expect("a value")
}

/// A read that misses its take once and is asked again returns the receipt of the second ask.
#[tokio::test(start_paused = true)]
async fn a_receipt_read_that_misses_its_take_once_returns_the_receipt_of_the_second_ask() {
    let mut asked = 0_u32;
    let result = try_read_receipt(async || -> ReceiptAnswer<std::convert::Infallible> {
        asked += 1;
        if asked == 1 {
            Ok(Err(a_missed_take()))
        } else {
            Ok(Ok(a_receipt_of("the receipt of the second ask")))
        }
    })
    .await;
    let receipt = result.expect("the second ask gave the receipt");
    assert!(
        receipt == a_receipt_of("the receipt of the second ask"),
        "the read returned the receipt that the second ask gave"
    );
    assert_eq!(asked, 2, "the read was asked twice");
}

/// A receipt that comes after the window for another try is accepted. The window decides whether
/// another try starts and cuts no try that is under way: a loaded host answers late, and that is
/// no fault of the worker.
#[tokio::test(start_paused = true)]
async fn a_receipt_that_comes_after_the_window_for_another_try_is_accepted() {
    let late = RECEIPT_READ_DEADLINE + Duration::from_millis(250);
    let started = tokio::time::Instant::now();
    let mut asked = 0_u32;
    let result = try_read_receipt(async || -> ReceiptAnswer<std::convert::Infallible> {
        asked += 1;
        if asked == 1 {
            return Ok(Err(a_missed_take()));
        }
        tokio::time::sleep(late).await;
        Ok(Ok(a_receipt_of("the late receipt")))
    })
    .await;
    let receipt = result.expect("the late receipt was accepted");
    assert!(
        receipt == a_receipt_of("the late receipt"),
        "the read returned the late receipt"
    );
    assert_eq!(asked, 2, "the read was asked twice");
    assert_eq!(
        started.elapsed(),
        RECEIPT_READ_PAUSE + late,
        "the receipt came after the window, which is what the case is about"
    );
    assert!(started.elapsed() > RECEIPT_READ_DEADLINE);
}

/// An ask that the worker never answers fails the read at the liveness bound, with the bound and
/// the try in the failure; no other bound decides it. The case has a bound of its own, so a helper
/// with none fails it in finite time: the clock is paused, and the bound is the one timer that
/// moves it.
#[tokio::test(start_paused = true)]
async fn a_receipt_read_that_is_never_answered_fails_at_the_liveness_bound() {
    let started = tokio::time::Instant::now();
    let mut asked = 0_u32;
    let read = tokio::time::timeout(
        WORKER_ANSWER_LIVENESS * 2,
        try_read_receipt(async || -> ReceiptAnswer<std::convert::Infallible> {
            asked += 1;
            std::future::pending().await
        }),
    )
    .await
    .expect("the helper bounds an ask that is never answered");
    let Err(failure) = read else {
        panic!("an ask that is never answered is no receipt");
    };
    assert_eq!(asked, 1, "the read was asked once: {failure}");
    assert!(
        failure.contains("try 1")
            && failure.contains(&format!("{} s", WORKER_ANSWER_LIVENESS.as_secs())),
        "the failure names the try and the bound: {failure}"
    );
    assert_eq!(
        started.elapsed(),
        WORKER_ANSWER_LIVENESS,
        "the read ended at the liveness bound: {failure}"
    );
}

/// A read is asked again only for the sentence of the missed take, whole, with its code and its
/// class. Each of these answers is the caller's at the first try: a refusal that has the sentence
/// and another code, one that has the code and the sentence and a class that is not transient, one
/// whose message holds the sentence and more, and the failure of the connection.
#[tokio::test(start_paused = true)]
async fn a_receipt_read_is_asked_again_only_for_the_whole_sentence_with_its_code_and_class() {
    let refusals = [
        (
            "another code",
            kr_protocol::error::ProtocolError {
                code: ErrorCode::EditorBusy,
                ..a_missed_take()
            },
        ),
        (
            "a class that is not transient",
            kr_protocol::error::ProtocolError {
                retry: kr_protocol::error::RetryCategory::NoRetry,
                ..a_missed_take()
            },
        ),
        (
            "the sentence and a word more",
            kr_protocol::error::ProtocolError {
                message: format!("{RECEIPT_READ_MISSED_TAKE} Try later."),
                ..a_missed_take()
            },
        ),
    ];
    for (what, refusal) in refusals {
        let mut asked = 0_u32;
        let Err(failure) = try_read_receipt(async || -> ReceiptAnswer<std::convert::Infallible> {
            asked += 1;
            Ok(Err(refusal.clone()))
        })
        .await
        else {
            panic!("{what} is no receipt");
        };
        assert_eq!(asked, 1, "{what}: the read was asked once: {failure}");
        assert!(
            failure.contains("try 1"),
            "{what}: the failure is the first answer: {failure}"
        );
    }

    let mut asked = 0_u32;
    let Err(failure) = try_read_receipt(async || -> ReceiptAnswer<String> {
        asked += 1;
        Err("the connection ended".to_owned())
    })
    .await
    else {
        panic!("a failed connection is no receipt");
    };
    assert_eq!(asked, 1, "the read was asked once: {failure}");
    assert!(
        failure.contains("try 1") && failure.contains("the connection ended"),
        "the failure is the first answer, whole: {failure}"
    );
}

/// What `action.read` returns as the result of `action_id`.
async fn kept_result_of(
    client: &mut LocalClient,
    action_id: ActionId,
) -> kr_protocol::envelope::ParamsValue {
    let read: kr_protocol::receipt::ActionReadResult = read_receipt(async || {
        client
            .request(
                Method::ActionRead,
                &kr_protocol::receipt::ActionReadParams {
                    action_id,
                    session_id: None,
                },
            )
            .await
    })
    .await
    .to_typed()
    .expect("decodes");
    read.result.0.expect("the launch's result is kept")
}

/// KR-REQ-13.11: the launch surface says that the session's shell bridge refuses a launch of
/// `command` that a function or an alias would change only where the bridge declares the version
/// that has that check. A bridge of an earlier version states nothing, and then the answer has the
/// members it had at the 0.78 package; a bridge that states the check adds one member.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_launch_surface_states_the_command_check_of_a_bridge_that_declares_it() {
    for (version, states) in [("1", false), ("2", true)] {
        let wired = wired_built(
            ShellMode::Managed,
            true,
            Bridging {
                hello_integration_version: version,
                ..Bridging::on_a_clock_of_its_own()
            },
            |_| {},
        )
        .await;
        let mut client = surface_client(&wired).await;
        let answer = client
            .request(
                Method::ShellLaunchSurface,
                &kr_protocol::root::ShellLaunchSurfaceParams {
                    session_id: wired.session_id,
                },
            )
            .await
            .expect("reaches the worker")
            .expect("reads");

        let mut members: Vec<&str> = answer
            .as_value()
            .as_map()
            .expect("an answer is a map")
            .entries()
            .iter()
            .map(|(name, _)| name.as_str())
            .collect();
        members.sort_unstable();
        let mut expected = vec!["editor", "input", "offers", "session_id", "shell"];
        if states {
            expected.push("refuses_shadowed_command");
            expected.sort_unstable();
        }
        assert_eq!(
            members, expected,
            "version {version}: the members on the wire"
        );

        let surface: kr_protocol::root::ShellLaunchSurfaceResult =
            answer.to_typed().expect("decodes");
        assert_eq!(
            surface.refuses_shadowed_command, states,
            "version {version}: what the answer states"
        );
        wired.close().await;
    }
}

/// KR-REQ-12.09: the answer to a launch keeps the shape a reader built from the 0.78 package reads,
/// on the answer the caller waits for, on a repeat of the action and on `action.read`; and a second
/// press, a fresh action identifier at the surface the first press quoted, installs nothing again:
/// the reader is asked once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_launch_answer_keeps_the_earlier_shape_and_a_second_press_installs_nothing_twice() {
    let mut wired = wired().await;
    let mut client = surface_client(&wired).await;
    let _holder = holder_over(&mut client, &wired).await;
    let fence = fenced(&mut wired, 1, 1).await;
    let surface = surface_over(&mut client, wired.session_id).await;
    let (generation, revision, _) = verified_numbers(&surface);
    let params = launch_quoting(&wired, generation, revision, &["claude"]);
    let target = wired.target();
    let first = ActionId::new(kr_ipc::new_uuid());

    let calling = tokio::spawn({
        let (params, target) = (params.clone(), target.clone());
        async move {
            let outcome = client
                .mutate(Method::ShellLaunch, first, target, &params)
                .await
                .expect("reaches the worker");
            (client, outcome)
        }
    });
    let request = the_reader_is_asked(&mut wired).await;
    the_reader_installs(
        &mut wired,
        &request,
        generation,
        EditorBufferRevision::new(2),
    )
    .await;
    let (mut client, outcome) = calling.await.expect("joins");
    let answer = outcome.expect("the reader installed it");
    let read = read_as_the_earlier_package(&answer);
    assert_eq!(read.fence_id, fence.fence_id);
    assert_eq!(read.prompt_generation, generation);
    assert_eq!(read.buffer_revision, EditorBufferRevision::new(2));

    // The same action again is answered with what was kept, and the reader is not asked again.
    let repeated = client
        .mutate(Method::ShellLaunch, first, target.clone(), &params)
        .await
        .expect("reaches the worker")
        .expect("the kept answer");
    assert_eq!(
        kr_cbor::encode(repeated.as_value()),
        kr_cbor::encode(answer.as_value())
    );
    let kept = kept_result_of(&mut client, first).await;
    assert_eq!(
        kr_cbor::encode(kept.as_value()),
        kr_cbor::encode(answer.as_value())
    );
    read_as_the_earlier_package(&kept);

    // A second press: the page's surface has not moved, so it quotes the same numbers under a fresh
    // action identifier. The worker asks the reader, as it asks for every press, and the reader,
    // whose buffer is no longer at the revision the press quoted, refuses it. Nothing is installed
    // again: the refusal reaches the caller as it is, and the session records no installation of
    // its own.
    let second = pressing(client, target, params);
    let asked = the_reader_is_asked(&mut wired).await;
    the_reader_refuses(
        &mut wired,
        &asked,
        LaunchRejectionReason::BufferRevisionMismatch,
        generation,
    )
    .await;
    let (_client, outcome) = tokio::time::timeout(SOON, second)
        .await
        .expect("the caller was answered")
        .expect("joins");
    assert_eq!(
        outcome.expect_err("the second press installs nothing").code,
        ErrorCode::DraftConflict
    );
    assert_eq!(
        wired.runtime.session().late_installations().len(),
        0,
        "the session recorded no installation of its own"
    );
    wired.close().await;
}

/// KR-REQ-12.09: a reader that answers after the launch's hold has been revoked is believed and the
/// caller is told what happened. That answer, and the kept result `action.read` returns, keep the
/// shape a reader built from the 0.78 package reads.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_launch_installed_after_its_revocation_is_answered_in_the_earlier_shape() {
    let mut wired = wired().await;
    let mut client = surface_client(&wired).await;
    let _holder = holder_over(&mut client, &wired).await;
    let fence = fenced(&mut wired, 1, 1).await;
    let surface = surface_over(&mut client, wired.session_id).await;
    let (generation, revision, _) = verified_numbers(&surface);
    let target = wired.target();
    let params = launch_quoting(&wired, generation, revision, &["claude"]);
    let action = ActionId::new(kr_ipc::new_uuid());

    let calling = tokio::spawn(async move {
        let outcome = client
            .mutate(Method::ShellLaunch, action, target, &params)
            .await
            .expect("reaches the worker");
        (client, outcome)
    });
    let request = the_reader_is_asked(&mut wired).await;
    wired.pass(THE_HOLD);
    loop {
        if let ToBridge::LaunchRevoked { transaction, .. } = wired.next().await {
            assert_eq!(transaction, request.transaction);
            break;
        }
    }
    the_reader_installs(
        &mut wired,
        &request,
        generation,
        EditorBufferRevision::new(2),
    )
    .await;
    let (mut client, outcome) = tokio::time::timeout(SOON, calling)
        .await
        .expect("the caller was answered")
        .expect("joins");
    let answer = outcome.expect("the caller is told what happened");
    let read = read_as_the_earlier_package(&answer);
    assert_eq!(read.fence_id, fence.fence_id);
    assert_eq!(read.buffer_revision, EditorBufferRevision::new(2));
    let kept = kept_result_of(&mut client, action).await;
    read_as_the_earlier_package(&kept);
    assert_eq!(
        kr_cbor::encode(kept.as_value()),
        kr_cbor::encode(answer.as_value())
    );
    wired.close().await;
}

/// KR-REQ-13.11: a press that quotes what a verified read named is installed by the reader, and the
/// read then follows the editor: it is a launch in progress while the reader holds the command, no
/// prompt once the reader leaves, and verified at the next prompt with that prompt's numbers.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_13_11_a_press_quoting_a_verified_read_is_installed_and_the_read_then_follows_the_prompt()
 {
    let mut wired = wired().await;
    let mut client = surface_client(&wired).await;
    let _holder = holder_over(&mut client, &wired).await;
    let fence = fenced(&mut wired, 1, 1).await;

    let surface = surface_over(&mut client, wired.session_id).await;
    let (generation, revision, directory) = verified_numbers(&surface);
    assert_eq!(generation, fence.prompt_generation);
    assert_eq!(revision, EditorBufferRevision::new(1));
    assert_eq!(directory, CwdRevision::new(1));
    assert_eq!(surface.input, kr_protocol::root::LaunchInput::HeldHere);
    assert_eq!(
        surface.shell.0,
        Some(kr_protocol::root::LaunchShell::Zsh),
        "the managed package names the shell"
    );

    let calling = pressing(
        client,
        wired.target(),
        launch_quoting(&wired, generation, revision, &["claude"]),
    );
    let request = the_reader_is_asked(&mut wired).await;
    assert_eq!(
        request.command,
        LaunchCommand::Arguments(vec!["claude".to_owned()]),
        "the reader is asked for what the press named"
    );
    the_reader_installs(
        &mut wired,
        &request,
        generation,
        EditorBufferRevision::new(2),
    )
    .await;
    let (mut client, outcome) = calling.await.expect("joins");
    outcome.expect("the reader installed it");

    // The reader holds the command. The buffer it acknowledged empty is not the editor's now, though
    // the machine is fenced again and no launch is outstanding.
    let surface = surface_over(&mut client, wired.session_id).await;
    assert_eq!(
        reason_of(&surface),
        kr_protocol::root::LaunchUnverified::LaunchInProgress
    );

    the_reader_leaves(&mut wired, 1).await;
    let surface = surface_over(&mut client, wired.session_id).await;
    assert_eq!(
        reason_of(&surface),
        kr_protocol::root::LaunchUnverified::NotAtPrompt
    );

    // The next prompt is proved afresh, and the read names its numbers.
    let next = fenced(&mut wired, 2, 1).await;
    let surface = surface_over(&mut client, wired.session_id).await;
    let (generation, _, _) = verified_numbers(&surface);
    assert_eq!(generation, next.prompt_generation);
    assert_ne!(generation, fence.prompt_generation);
    wired.close().await;
}

/// KR-REQ-13.11: a press that a read does not support installs nothing. While no fence stands the
/// read says so, and a press quoting the numbers the prompt entered with is refused before the
/// reader is asked; once the fence stands, a press quoting an earlier prompt is refused as well.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_13_11_a_press_the_read_does_not_support_installs_nothing() {
    let mut wired = wired().await;
    let mut client = surface_client(&wired).await;
    let _holder = holder_over(&mut client, &wired).await;
    wired
        .bridge
        .send_event(enter(wired.session_id, 1, 1))
        .await
        .expect("enters");
    let fence_id = asked_for_a_fence(&mut wired).await;

    let surface = surface_over(&mut client, wired.session_id).await;
    assert_eq!(
        reason_of(&surface),
        kr_protocol::root::LaunchUnverified::NoFence
    );
    assert_eq!(surface.input, kr_protocol::root::LaunchInput::HeldHere);
    let (client, outcome) = pressing(
        client,
        wired.target(),
        launch_quoting(
            &wired,
            PromptGeneration::new(1),
            EditorBufferRevision::new(1),
            &["claude"],
        ),
    )
    .await
    .expect("joins");
    outcome.expect_err("no fence stands, so nothing can be installed");
    nothing_was_asked_of_the_reader(&mut wired).await;

    wired
        .bridge
        .answer(kr_protocol::ids::RequestId::new(0), drained(1, 1, fence_id))
        .await
        .expect("acknowledges");
    let _ = published(&mut wired).await;
    let mut client = client;
    let surface = surface_over(&mut client, wired.session_id).await;
    let (generation, _, _) = verified_numbers(&surface);
    let (_client, outcome) = pressing(
        client,
        wired.target(),
        launch_quoting(
            &wired,
            PromptGeneration::new(generation.0.get() - 1),
            EditorBufferRevision::new(1),
            &["claude"],
        ),
    )
    .await
    .expect("joins");
    let refused = outcome.expect_err("a quote of an earlier prompt is stale");
    assert_eq!(refused.code, ErrorCode::DraftConflict);
    nothing_was_asked_of_the_reader(&mut wired).await;
    wired.close().await;
}

/// The reader's acknowledgement of a fence, with the buffer state it names.
fn drained_with(
    prompt: u64,
    revision: u64,
    fence_id: kr_protocol::root::FenceId,
    editor: EditorState,
) -> BridgeAnswer {
    let mut answer = drained(prompt, revision, fence_id);
    if let BridgeAnswer::Fence(RootEditorFenceResult::Acknowledged(acknowledgement)) = &mut answer {
        acknowledgement.editor = editor;
    }
    answer
}

/// Takes the session to a published fence whose acknowledgement names `editor`.
async fn fenced_on(wired: &mut Wired, prompt: u64, editor: EditorState) {
    wired
        .bridge
        .send_event(enter(wired.session_id, prompt, 1))
        .await
        .expect("enters");
    let fence_id = asked_for_a_fence(wired).await;
    wired
        .bridge
        .answer(
            kr_protocol::ids::RequestId::new(0),
            drained_with(prompt, 1, fence_id, editor),
        )
        .await
        .expect("acknowledges");
    let _ = published(wired).await;
}

/// KR-REQ-13.11: what the worker admits or learns after the fence was proved makes the read
/// unverified until the next prompt: a key held through the exchange, a key, an interrupt, a lone
/// Escape the paste recogniser still holds, a launch the reader refused because the editor had
/// moved, and a report of the reader that differs from what it acknowledged. A report that agrees
/// with it clears nothing, because a report and a forwarded key can cross.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_13_11_what_changes_the_picture_after_the_fence_makes_the_read_unverified() {
    use kr_protocol::root::LaunchUnverified::ChangedSinceFence;
    let mut wired = wired_ignoring_interrupts().await;
    let mut client = surface_client(&wired).await;
    let holder = holder_over(&mut client, &wired).await;

    // A key typed while the reader is asked is held, and goes to the terminal when the fence is
    // published: the reader's snapshot never accounted for it.
    let _ = fenced_with(&mut wired, holder, Some(b"x")).await;
    let _ = published(&mut wired).await;
    assert_eq!(
        reason_of(&surface_over(&mut client, wired.session_id).await),
        ChangedSinceFence,
        "a key held through the exchange"
    );

    // A key admitted after the fence.
    let _ = fenced(&mut wired, 2, 1).await;
    assert!(
        verified_numbers(&surface_over(&mut client, wired.session_id).await).0
            == PromptGeneration::new(2)
    );
    type_keys(&wired, holder, 1, b"x");
    assert_eq!(
        reason_of(&surface_over(&mut client, wired.session_id).await),
        ChangedSinceFence,
        "a key admitted after the fence"
    );
    // The reader reports what it acknowledged. That is not proof the buffer is still empty.
    wired
        .bridge
        .send_event(idle(wired.session_id, 2, 1))
        .await
        .expect("reports");
    let _ = settled(&mut wired).await;
    assert_eq!(
        reason_of(&surface_over(&mut client, wired.session_id).await),
        ChangedSinceFence,
        "a report that agrees clears nothing"
    );

    // An interrupt.
    let _ = fenced(&mut wired, 3, 1).await;
    verified_numbers(&surface_over(&mut client, wired.session_id).await);
    let epoch = wired.runtime.session().lease().epoch.get();
    wired
        .runtime
        .session()
        .interrupt(holder, epoch)
        .expect("interrupts");
    assert_eq!(
        reason_of(&surface_over(&mut client, wired.session_id).await),
        ChangedSinceFence,
        "an interrupt"
    );

    // A launch the reader refused because the editor had moved. The fence still stands, so the read
    // would otherwise give the refused numbers again.
    let fence = fenced(&mut wired, 4, 1).await;
    let (generation, revision, _) =
        verified_numbers(&surface_over(&mut client, wired.session_id).await);
    let calling = pressing(
        client,
        wired.target(),
        launch_quoting(&wired, generation, revision, &["claude"]),
    );
    let request = the_reader_is_asked(&mut wired).await;
    the_reader_refuses(
        &mut wired,
        &request,
        LaunchRejectionReason::BufferNotEmpty,
        fence.prompt_generation,
    )
    .await;
    let (mut client, outcome) = calling.await.expect("joins");
    assert_eq!(
        outcome.expect_err("the buffer is not empty").code,
        ErrorCode::DraftConflict
    );
    assert_eq!(
        reason_of(&surface_over(&mut client, wired.session_id).await),
        ChangedSinceFence,
        "a launch the reader refused because the editor had moved"
    );

    // A report that differs from what the reader acknowledged.
    let _ = fenced(&mut wired, 5, 1).await;
    verified_numbers(&surface_over(&mut client, wired.session_id).await);
    let mut differing = idle(wired.session_id, 5, 1);
    if let BridgeEvent::ReaderIdle(report) = &mut differing {
        report.editor = editor_state(true, 2);
    }
    wired.bridge.send_event(differing).await.expect("reports");
    let _ = settled(&mut wired).await;
    assert_eq!(
        reason_of(&surface_over(&mut client, wired.session_id).await),
        ChangedSinceFence,
        "a report of another buffer revision"
    );

    // The next prompt is proved afresh.
    let _ = fenced(&mut wired, 6, 1).await;
    assert_eq!(
        verified_numbers(&surface_over(&mut client, wired.session_id).await).0,
        PromptGeneration::new(6)
    );

    // A lone Escape, which the recogniser holds in case it begins a paste delimiter: the worker
    // accepted it and the machine has not seen it. The write is stamped an hour on, so the
    // recogniser's deadline is not one this case races.
    echoed(&wired.runtime, b"kr-ready.").await;
    let epoch = wired.runtime.session().lease().epoch.get();
    wired
        .runtime
        .session()
        .write_input(
            holder,
            epoch,
            2,
            b"\x1b",
            None,
            std::time::Instant::now() + Duration::from_secs(3600),
        )
        .expect("the Escape is accepted");
    assert!(
        wired.runtime.session().paste_deadline().is_some(),
        "the recogniser is holding it"
    );
    assert_eq!(
        reason_of(&surface_over(&mut client, wired.session_id).await),
        ChangedSinceFence,
        "a prefix the worker accepted and holds"
    );
    wired.close().await;
}

/// KR-REQ-13.11: an interrupt admitted while the reader is asked for its fence is one the reader's
/// snapshot cannot be placed against, so the fence that exchange proves is not one a launch rests
/// on. The next prompt is proved afresh.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_13_11_an_interrupt_admitted_while_the_reader_is_asked_changes_the_picture() {
    use kr_protocol::root::LaunchUnverified::ChangedSinceFence;
    let mut wired = wired_ignoring_interrupts().await;
    let mut client = surface_client(&wired).await;
    let holder = holder_over(&mut client, &wired).await;

    wired
        .bridge
        .send_event(enter(wired.session_id, 1, 1))
        .await
        .expect("enters");
    let fence_id = asked_for_a_fence(&mut wired).await;
    let epoch = wired.runtime.session().lease().epoch.get();
    wired
        .runtime
        .session()
        .interrupt(holder, epoch)
        .expect("the interrupt is admitted while the reader is asked");
    wired
        .bridge
        .answer(kr_protocol::ids::RequestId::new(0), drained(1, 1, fence_id))
        .await
        .expect("acknowledges");
    until_fenced(&wired.runtime).await;
    assert_eq!(
        reason_of(&surface_over(&mut client, wired.session_id).await),
        ChangedSinceFence,
        "an interrupt admitted during the exchange"
    );

    let _ = fenced(&mut wired, 2, 1).await;
    verified_numbers(&surface_over(&mut client, wired.session_id).await);
    wired.close().await;
}

/// KR-REQ-13.11: the reader's own account of its buffer at the fence decides the reason when
/// nothing has changed since: text in the buffer, or an operation in progress in the reader.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_13_11_the_buffer_the_reader_acknowledged_decides_the_reason() {
    let mut wired = wired().await;
    let mut client = surface_client(&wired).await;
    let _holder = holder_over(&mut client, &wired).await;
    fenced_on(&mut wired, 1, editor_state(false, 1)).await;
    assert_eq!(
        reason_of(&surface_over(&mut client, wired.session_id).await),
        kr_protocol::root::LaunchUnverified::BufferNotEmpty
    );
    let mut searching = editor_state(true, 1);
    searching.pending.search = true;
    fenced_on(&mut wired, 2, searching).await;
    assert_eq!(
        reason_of(&surface_over(&mut client, wired.session_id).await),
        kr_protocol::root::LaunchUnverified::ReaderPending
    );
    wired.close().await;
}

/// KR-REQ-13.11: before a prompt there is no editor to launch in, a reader that is not the primary
/// prompt is not one either, and the editor leaving takes the verification with it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_13_11_only_the_primary_prompt_of_a_registered_reader_is_launchable() {
    let mut wired = wired().await;
    let mut client = surface_client(&wired).await;
    let _holder = holder_over(&mut client, &wired).await;
    // The hooks are live once the worker has handled the event the harness sent.
    let _ = settled(&mut wired).await;
    assert_eq!(
        reason_of(&surface_over(&mut client, wired.session_id).await),
        kr_protocol::root::LaunchUnverified::NotAtPrompt,
        "no root editor is registered yet"
    );
    let _ = fenced_read(&mut wired, 1, 1).await;
    assert_eq!(
        reason_of(&surface_over(&mut client, wired.session_id).await),
        kr_protocol::root::LaunchUnverified::NotPrimaryPrompt,
        "the `read` builtin is not the primary prompt"
    );
    let _ = fenced(&mut wired, 2, 1).await;
    verified_numbers(&surface_over(&mut client, wired.session_id).await);
    the_reader_leaves(&mut wired, 2).await;
    assert_eq!(
        reason_of(&surface_over(&mut client, wired.session_id).await),
        kr_protocol::root::LaunchUnverified::NotAtPrompt
    );
    wired.close().await;
}

/// KR-REQ-13.11: a launch the reader is deciding keeps the read from verifying, a launch the
/// worker revoked at its hold's end still does until the reader answers, and a reader that
/// installed nothing leaves the fence it had.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_13_11_a_launch_in_flight_is_in_progress_until_the_reader_answers() {
    use kr_protocol::root::LaunchUnverified::LaunchInProgress;
    let mut wired = wired().await;
    let mut client = surface_client(&wired).await;
    let _holder = holder_over(&mut client, &wired).await;
    let fence = fenced(&mut wired, 1, 1).await;
    let mut reading = surface_client(&wired).await;
    let calling = pressing(
        client,
        wired.target(),
        launch_quoting(
            &wired,
            fence.prompt_generation,
            EditorBufferRevision::new(1),
            &["claude"],
        ),
    );
    let request = the_reader_is_asked(&mut wired).await;
    assert_eq!(
        reason_of(&surface_over(&mut reading, wired.session_id).await),
        LaunchInProgress,
        "the reader is deciding"
    );

    wired.pass(THE_HOLD);
    loop {
        if matches!(wired.next().await, ToBridge::LaunchRevoked { .. }) {
            break;
        }
    }
    assert_eq!(
        reason_of(&surface_over(&mut reading, wired.session_id).await),
        LaunchInProgress,
        "the revocation bounds the hold on input, not the reader's decision"
    );

    the_reader_refuses(
        &mut wired,
        &request,
        LaunchRejectionReason::Revoked,
        fence.prompt_generation,
    )
    .await;
    let (_client, outcome) = calling.await.expect("joins");
    assert_eq!(
        outcome.expect_err("it was revoked").code,
        ErrorCode::EditorBusy
    );
    let surface = surface_over(&mut reading, wired.session_id).await;
    assert_eq!(
        verified_numbers(&surface).0,
        fence.prompt_generation,
        "the reader installed nothing, so the fence and what it proved stand"
    );
    wired.close().await;
}

/// KR-REQ-13.11: how the asking connection stands to the session's input. A connection with two
/// attachments, one of which holds the keys, holds them; another connection does not; and nobody
/// holding them is free, which no managed session verifies.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_13_11_the_input_relation_is_the_asking_connections() {
    use kr_protocol::root::LaunchInput;
    let wired = wired().await;
    let mut client = surface_client(&wired).await;
    let surface = surface_over(&mut client, wired.session_id).await;
    assert_eq!(surface.input, LaunchInput::Free);
    assert!(
        matches!(
            surface.editor,
            kr_protocol::root::LaunchEditor::Unverified { .. }
        ),
        "a session nobody holds is never verified"
    );

    let _holder = holder_over(&mut client, &wired).await;
    // A second attachment of the same connection, which does not hold the keys.
    let _second: kr_protocol::attachment::SessionAttachResult = client
        .mutate(
            Method::SessionAttach,
            ActionId::new(kr_ipc::new_uuid()),
            wired.target(),
            &terminal(wired.session_id),
        )
        .await
        .expect("reaches the worker")
        .expect("attaches")
        .to_typed()
        .expect("decodes");
    assert_eq!(
        surface_over(&mut client, wired.session_id).await.input,
        LaunchInput::HeldHere
    );

    // Another connection asks while this connection's attachment holds the keys.
    let mut other = surface_client(&wired).await;
    assert_eq!(
        surface_over(&mut other, wired.session_id).await.input,
        LaunchInput::HeldElsewhere
    );
    wired.close().await;
}

/// KR-REQ-13.11: a session whose integration has not qualified is starting, not lost; one that
/// lost its hooks is lost, and a press quoting what it was verified at is refused before the
/// reader is asked; one that is closing says so.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_13_11_a_session_is_starting_until_it_qualifies_and_lost_when_it_loses_its_hooks() {
    use kr_protocol::root::LaunchUnverified;
    // Authenticated and not qualified: the startup files have not finished.
    let starting = wired_with(ShellMode::Managed, false).await;
    let mut client = surface_client(&starting).await;
    assert_eq!(
        reason_of(&surface_over(&mut client, starting.session_id).await),
        LaunchUnverified::Starting
    );
    starting.close().await;

    let mut wired = wired().await;
    let mut client = surface_client(&wired).await;
    let _holder = holder_over(&mut client, &wired).await;
    let _ = fenced(&mut wired, 1, 1).await;
    let (generation, revision, _) =
        verified_numbers(&surface_over(&mut client, wired.session_id).await);
    let _ = wired
        .runtime
        .drive_fence(|driver| driver.integration_lost(IntegrationLoss::SemanticHookLoss));
    assert_eq!(
        reason_of(&surface_over(&mut client, wired.session_id).await),
        LaunchUnverified::IntegrationLost
    );
    let (_client, outcome) = pressing(
        client,
        wired.target(),
        launch_quoting(&wired, generation, revision, &["claude"]),
    )
    .await
    .expect("joins");
    outcome.expect_err("a session that lost its hooks installs nothing");
    nothing_was_asked_of_the_reader(&mut wired).await;
    wired.close().await;

    let closing = wired_with(ShellMode::Managed, true).await;
    let mut client = surface_client(&closing).await;
    let _ = closing
        .runtime
        .drive_fence(|driver| driver.session_closing());
    assert_eq!(
        reason_of(&surface_over(&mut client, closing.session_id).await),
        LaunchUnverified::Closing
    );
    closing.close().await;
}

/// KR-REQ-13.11: a stock shell is shown instructions and its offers, a launch profile that forbids
/// a fenced launch is told so, and neither is a managed session's verification.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_13_11_a_stock_shell_and_a_forbidding_profile_are_told_apart_from_a_managed_prompt()
{
    use kr_protocol::root::{LaunchShell, LaunchUnverified};
    let stock = wired_with(ShellMode::NativeCompat, false).await;
    let mut client = surface_client(&stock).await;
    let surface = surface_over(&mut client, stock.session_id).await;
    assert_eq!(reason_of(&surface), LaunchUnverified::StockShell);
    assert_eq!(
        surface.shell.0,
        Some(LaunchShell::Sh),
        "the program's file name names the shell where no package does"
    );
    stock.close().await;

    let forbidding = wired_profiled(
        ShellMode::Managed,
        true,
        kr_protocol::session::LaunchProfile {
            fenced_launch: false,
            ..kr_protocol::session::LaunchProfile::default()
        },
    )
    .await;
    let mut client = surface_client(&forbidding).await;
    assert_eq!(
        reason_of(&surface_over(&mut client, forbidding.session_id).await),
        LaunchUnverified::ProfileForbids
    );
    forbidding.close().await;
}

/// KR-REQ-13.11: a session the host started to run a command has no shell to type into, and is not
/// shown instructions for one either.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_13_11_a_session_whose_root_is_a_command_is_not_a_shell() {
    let unpumped = unpumped_under(
        "exec cat",
        kr_worker::session::StartTerms {
            root_is_command: true,
            not_after_boot_ms: None,
            expected_start: None,
        },
    )
    .await;
    let mut client = LocalClient::connect(&unpumped.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    let surface = surface_over(&mut client, unpumped.session_id).await;
    assert_eq!(
        reason_of(&surface),
        kr_protocol::root::LaunchUnverified::NotAShell
    );
    assert_eq!(
        surface.shell.0, None,
        "there is no shell to quote for, so none is named"
    );
    unpumped.close().await;
}

/// Waits until a real reader's picture is one a launch could rest on, and returns the prompt it is
/// at: a fence stands, the reader acknowledged an empty buffer with nothing pending, and nothing
/// the worker admitted or learned since has changed that. A prompt before `after` is not the one.
#[cfg(unix)]
async fn until_launchable(
    shell: &RealShell,
    kind: ShellKind,
    after: Option<PromptGeneration>,
) -> PromptGeneration {
    use kr_shell_integration::contract::fence::LaunchStanding;
    tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            if let Some(LaunchStanding::Fenced(editor)) = shell.runtime.session().launch_standing()
                && editor.acknowledged.buffer_empty
                && editor.acknowledged.pending.is_idle()
                && !editor.changed
                && after.is_none_or(|earlier| editor.prompt_generation > earlier)
            {
                return editor.prompt_generation;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{kind:?}: the reader never became launchable"))
}

/// KR-REQ-13.11: a real reader is launchable at its first prompt; the key a person types there makes
/// it unlaunchable until the next prompt; and the next prompt is launchable at a later generation.
///
/// A reader that reports an unchanged buffer differently from its acknowledgement would make the
/// worker's flag rise with no key typed. The case waits for the first prompt that is launchable and
/// reads the worker's own standing, so it holds what the reader reports until that prompt, not what
/// it reports later.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the built shell packages that KR_SHELL_PACKAGES names; it runs with --ignored in a run that has built them, as the build box's verification does"]
async fn kr_req_13_11_a_real_reader_is_launchable_at_its_prompt_and_not_after_a_key_until_the_next()
{
    use kr_shell_integration::contract::fence::LaunchStanding;
    for kind in [ShellKind::Zsh, ShellKind::Bash, ShellKind::Fish] {
        let package = installed_package_of(kind);
        let shell = RealShell::start(
            &package,
            kr_protocol::session::LaunchProfile::default(),
            Vec::new(),
            None,
        )
        .await;
        let mut keys = shell.keys();
        let first = until_launchable(&shell, kind, None).await;

        {
            let mut session = shell.runtime.session();
            session
                .write_input(
                    keys.attachment_id,
                    keys.epoch,
                    keys.sequence,
                    b"x",
                    None,
                    std::time::Instant::now(),
                )
                .expect("the key is accepted");
            keys.sequence += 1;
        }
        shell.runtime.flush_input();
        let changed = tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                if matches!(
                    shell.runtime.session().launch_standing(),
                    Some(LaunchStanding::Fenced(editor)) if editor.changed
                ) {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        assert!(
            changed.is_ok(),
            "{kind:?}: a key typed at the prompt changed nothing"
        );

        // Erase it and end the line: the reader returns an empty line and draws the next prompt.
        {
            let mut session = shell.runtime.session();
            session
                .write_input(
                    keys.attachment_id,
                    keys.epoch,
                    keys.sequence,
                    b"\x7f\r",
                    None,
                    std::time::Instant::now(),
                )
                .expect("the keys are accepted");
        }
        shell.runtime.flush_input();
        let second = until_launchable(&shell, kind, Some(first)).await;
        assert!(
            second > first,
            "{kind:?}: the next prompt is a later generation"
        );
        shell.close().await;
    }
}

/// The identifier every recorded answer names its session by.
const RECORDED_SESSION: &str = "00000000-0000-4000-8000-000000000001";

/// Holds the agents a worker offers to the three a person is shown, drawn from packages written the
/// way the catalogue's store extracts one.
fn offering_three_agents(wired: &Wired, root: &std::path::Path) {
    use kr_worker::broker::connectors::fixture;
    let package = |shape: &fixture::Shape| {
        fixture::package(root, std::path::Path::new(fixture::FORWARDER), shape)
            .expect("the package is written")
    };
    let refused = wired._service.connector_sources().replace(vec![
        package(&fixture::Shape::claude_code()),
        package(&fixture::Shape::codex_backend()),
        package(&fixture::Shape::gemini_cli(&[])),
    ]);
    assert!(refused.is_empty(), "{refused:?}");
}

/// Adds the answer `surface` to `recorded` under `name`, naming the session by the recorded
/// identifier.
fn recorded_as(
    recorded: &mut serde_json::Map<String, serde_json::Value>,
    name: &str,
    surface: &kr_protocol::root::ShellLaunchSurfaceResult,
) {
    let mut answer = serde_json::to_value(surface).expect("the answer serialises");
    answer["session_id"] = serde_json::Value::from(RECORDED_SESSION);
    recorded.insert(name.to_owned(), answer);
}

/// KR-REQ-13.11: the answers the companion's page is drawn from are the ones a worker gives. Seven
/// states a companion meets are reached on a real worker whose reader is scripted, not every state
/// a worker can return, and what the worker answered is held against the answers the page's host
/// serves, so a change in what a worker says in one of them cannot reach a person's screen unseen.
/// `KR_WRITE_FIXTURES=1` records them again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_13_11_the_answers_recorded_for_the_page_are_the_ones_a_worker_gives() {
    let root = std::env::temp_dir().join(format!("kr-launch-answers-{}", kr_ipc::new_uuid()));
    std::fs::create_dir_all(&root).expect("a directory for the packages");
    let mut recorded = serde_json::Map::new();

    let mut wired = wired().await;
    offering_three_agents(&wired, &root);
    let mut mine = surface_client(&wired).await;
    let mut theirs = surface_client(&wired).await;

    // The reader is at a prompt and nobody holds the keys, so no fence stands.
    wired
        .bridge
        .send_event(enter(wired.session_id, 1, 1))
        .await
        .expect("enters");
    let _ = settled(&mut wired).await;
    recorded_as(
        &mut recorded,
        "free_no_fence",
        &surface_over(&mut theirs, wired.session_id).await,
    );

    // This connection takes the keys, and the reader proves its queues at that prompt.
    let holder = holder_over(&mut mine, &wired).await;
    let fence_id = asked_for_a_fence(&mut wired).await;
    wired
        .bridge
        .answer(kr_protocol::ids::RequestId::new(0), drained(1, 1, fence_id))
        .await
        .expect("acknowledges");
    let _ = published(&mut wired).await;
    recorded_as(
        &mut recorded,
        "verified_held_here",
        &surface_over(&mut mine, wired.session_id).await,
    );
    recorded_as(
        &mut recorded,
        "verified_held_elsewhere",
        &surface_over(&mut theirs, wired.session_id).await,
    );

    // A key typed after the fence was proved.
    type_keys(&wired, holder, 0, b"x");
    recorded_as(
        &mut recorded,
        "changed_since_fence",
        &surface_over(&mut mine, wired.session_id).await,
    );

    // A launch the reader is deciding.
    let _ = fenced(&mut wired, 2, 1).await;
    let surface = surface_over(&mut mine, wired.session_id).await;
    let (generation, revision, _) = verified_numbers(&surface);
    let calling = pressing(
        mine,
        wired.target(),
        launch_quoting(&wired, generation, revision, &["claude"]),
    );
    let request = the_reader_is_asked(&mut wired).await;
    recorded_as(
        &mut recorded,
        "launch_in_progress",
        &surface_over(&mut theirs, wired.session_id).await,
    );
    the_reader_installs(&mut wired, &request, generation, revision).await;
    let (mut mine, outcome) = calling.await.expect("joins");
    outcome.expect("the reader installed it");

    // The reader leaves the prompt for an application.
    the_reader_leaves(&mut wired, 2).await;
    recorded_as(
        &mut recorded,
        "not_at_prompt",
        &surface_over(&mut mine, wired.session_id).await,
    );
    wired.close().await;

    // A session that runs a stock shell, whose editor is not the host's to see.
    let wired = wired_with(ShellMode::NativeCompat, false).await;
    offering_three_agents(&wired, &root);
    let mut client = surface_client(&wired).await;
    recorded_as(
        &mut recorded,
        "stock_shell",
        &surface_over(&mut client, wired.session_id).await,
    );
    wired.close().await;
    let _ = std::fs::remove_dir_all(&root);

    let recorded = serde_json::Value::Object(recorded);
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/shell-launch/answers.json");
    if std::env::var_os("KR_WRITE_FIXTURES").is_some() {
        let answers = serde_json::to_string_pretty(&recorded).expect("serialises") + "\n";
        std::fs::create_dir_all(path.parent().expect("a directory")).expect("the directory");
        std::fs::write(&path, &answers).expect("the answers are recorded");
        return;
    }
    // The values are compared, not their text: the page reads values, whatever order a serialiser
    // writes the members in.
    let held: serde_json::Value = std::fs::read_to_string(&path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or(serde_json::Value::Null);
    assert!(
        held == recorded,
        "the page is drawn from answers a worker no longer gives; set KR_WRITE_FIXTURES=1 to record \
         them again:\n{}",
        serde_json::to_string_pretty(&recorded).expect("serialises")
    );
}

/// Whether anything holds a file under `root` open: a file that is open without sharing cannot be
/// opened without sharing, and that is also what refuses the removal of the folder it is in. It
/// tests files and not directory handles: a directory that a process has as its current directory
/// or holds open refuses the removal too, and is not seen here.
#[cfg(windows)]
fn a_file_under_is_held(root: &std::path::Path) -> bool {
    use std::os::windows::fs::OpenOptionsExt as _;
    let Ok(entries) = std::fs::read_dir(root) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let path = entry.path();
        if path.is_dir() {
            return a_file_under_is_held(&path);
        }
        std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&path)
            .is_err()
    })
}

/// The files this process has open under `root`, read from `/proc/self/fd`.
#[cfg(target_os = "linux")]
fn files_open_under(root: &std::path::Path) -> Vec<std::path::PathBuf> {
    let root = std::fs::canonicalize(root).expect("the directory is there");
    std::fs::read_dir("/proc/self/fd")
        .expect("the process lists its descriptors")
        .flatten()
        .filter_map(|descriptor| std::fs::read_link(descriptor.path()).ok())
        .filter(|target| target.starts_with(&root))
        .collect()
}

/// A closed session lets go of its journal when its fixture is dropped, whatever is still
/// connected to it: no file under the session's directory is open in this process once the
/// runtime has had its next turns. It reads `/proc/self/fd`, so it runs where that exists.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_closed_session_lets_go_of_its_files_when_its_fixture_is_dropped() {
    let wired = wired().await;
    let mut client = LocalClient::connect(&wired.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    let _holder = holder_over(&mut client, &wired).await;
    let temp = wired.end().await;
    let root = temp.root().to_path_buf();
    // The client is still connected. What is waited for is the condition, and the bound only ends
    // the wait for a fixture that keeps its files.
    let _ = tokio::time::timeout(FIXTURE_LET_GO_LIVENESS, async {
        while !files_open_under(&root).is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    assert_eq!(
        files_open_under(&root),
        Vec::<std::path::PathBuf>::new(),
        "the session's files are still open after its fixture ended"
    );
    drop(client);
}

/// The directory of a fixture whose session closed is removed at the first try, which a file
/// held open by a task that outlived the fixture would refuse.
#[cfg(windows)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_directory_of_a_closed_session_is_removed_at_the_first_try() {
    let wired = wired().await;
    let temp = wired.end().await;
    let root = temp.root().to_path_buf();
    // Tasks and a thread of the session let go of its files after the fixture is dropped. What is
    // waited for is the condition, and the bound only ends the wait for a fixture that keeps its
    // files.
    let _ = tokio::time::timeout(FIXTURE_LET_GO_LIVENESS, async {
        while a_file_under_is_held(&root) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    std::fs::remove_dir_all(&root).expect("the directory goes at the first try");
    // The directory is gone already, and the drop of the handle has nothing left to remove.
    drop(temp);
}

/// A fixture's guard asks for the close of its session when it is dropped, where the shell does not
/// end with the session. The close is admitted at the drop, before the directory is removed.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_guarded_fixture_asks_for_a_close_when_it_is_dropped() {
    let wired = wired().await;
    let guard = kr_worker::testing::ClosedOnDrop::of(&wired.runtime);
    assert_eq!(wired.runtime.session().state(), SessionState::Live);
    drop(guard);
    assert!(
        matches!(
            wired.runtime.session().state(),
            SessionState::Closing | SessionState::Closed
        ),
        "the dropped guard did not ask for a close"
    );
    wired.close().await;
}

/// A fixture's guard asks for no close on Windows, where the shell ends with the session's drop and
/// a close would hold the journal through the session's drain.
#[cfg(windows)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_guarded_fixture_asks_for_no_close_when_it_is_dropped() {
    let wired = wired().await;
    let guard = kr_worker::testing::ClosedOnDrop::of(&wired.runtime);
    drop(guard);
    assert!(
        !matches!(
            wired.runtime.session().state(),
            SessionState::Closing | SessionState::Closed
        ),
        "the dropped guard asked for a close"
    );
    wired.close().await;
}

/// A fixture that is dropped with its session still running, and that asked for no close, lets go
/// of the session: nothing that its service started keeps the session's runtime, and so its
/// journal, once the service is gone.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_dropped_service_lets_go_of_its_session_without_a_close() {
    let wired = wired().await;
    let runtime = Arc::downgrade(&wired.runtime);
    assert_eq!(wired.runtime.session().state(), SessionState::Live);
    drop(wired);
    // The tasks the drop cancelled go at the runtime's next turn. What is waited for is the
    // condition, and the bound only ends the wait for a fixture that keeps its runtime.
    tokio::time::timeout(FIXTURE_LET_GO_LIVENESS, async {
        while runtime.strong_count() > 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("a handle to the session's runtime is still held after its service was dropped");
}

/// A session that refused a request goes on: the error answer ends nothing, and the same
/// connection and the bridge are served after it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_session_that_refused_a_request_goes_on_serving() {
    let mut wired = wired().await;
    let mut client = LocalClient::connect(&wired.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    let _holder = holder_over(&mut client, &wired).await;
    detach(&mut client, &wired, Nullable::null(), Nullable::null())
        .await
        .expect_err("a detach that names nothing, before any line has been accepted, is refused");
    let _ = fenced(&mut wired, 1, 1).await;
    detach(&mut client, &wired, Nullable::null(), Nullable::null())
        .await
        .expect_err("the connection answers again, and refuses again");
    wired.close().await;
}

// --------------------------------------------------------------------------------------------
// KR-REQ-08.62, KR-REQ-07.77, KR-REQ-07.79, KR-REQ-07.83: a look at the clock floor's name that
// does not return holds nothing but the writer that made it.
// --------------------------------------------------------------------------------------------

/// The bytes of the first holder that the cases below leave unwritten behind a stopped look, and
/// that a change of the lease then counts.
const LEFT_BEHIND: &[u8] = b"left-behind";

/// A session whose writer decides a UTC deadline against a clock floor of this process's own.
///
/// Such a floor has no pathname to look at, so the look at its name answers at once until a case
/// stops it.
async fn wired_with_a_floor() -> Wired {
    wired_built(
        ShellMode::Managed,
        true,
        Bridging::on_a_clock_of_its_own(),
        with_a_floor,
    )
    .await
}

/// Gives a session the floor [`wired_with_a_floor`] describes.
fn with_a_floor(config: &mut SessionConfig) {
    config.time = kr_worker::action::time::TimeSources::system()
        .with_floor(Arc::new(kr_ipc::floor::SharedFloor::in_process(0)));
}

/// Gives a session an application that sets its terminal to take input as it comes and then reads
/// none of it, so a terminal that has taken what it has room for takes no more.
fn over_an_application_that_does_not_read(config: &mut SessionConfig) {
    config.shell =
        kr_worker::testing::posix_script("stty raw -echo; printf 'kr-ready\\n'; sleep 120");
}

/// The same, with a floor.
async fn wired_with_a_floor_over_an_application_that_does_not_read() -> Wired {
    wired_built(
        ShellMode::Managed,
        true,
        Bridging::on_a_clock_of_its_own(),
        |config| {
            with_a_floor(config);
            over_an_application_that_does_not_read(config);
        },
    )
    .await
}

/// Stands the terminal's writer in the look at the floor's name, behind a batch of `holder`'s
/// bytes, and returns the end that lets it go. Dropping that end lets the writer go too, so a case
/// that fails ends with the writer free.
///
/// The batch carries a UTC end an hour away, so every look answers that the deadline has not
/// passed, and `boot_ms` as the end of its authority on the continuous clock. The writer makes one
/// look before it offers the batch to the terminal and one for each piece it offers: the first is
/// let by, and the stop is where the piece's look is made.
async fn stand_the_writer_in_a_look(
    wired: &Wired,
    holder: AttachmentId,
    bytes: &[u8],
    boot_ms: Option<u64>,
) -> std::sync::mpsc::Sender<()> {
    let time = Arc::clone(wired.runtime.session().time());
    let (arrived, release) = time.arm_floor_look_stall(1);
    {
        let mut session = wired.runtime.session();
        let epoch = session.lease().epoch.get();
        session
            .write_input_until(
                holder,
                epoch,
                0,
                bytes,
                kr_worker::session::InputAuthority {
                    boot_ms,
                    utc_ms: Some(kr_ipc::now_ms().get() + 3_600_000),
                },
                std::time::Instant::now(),
            )
            .expect("accepted");
    }
    wired.runtime.flush_input();
    tokio::time::timeout(SOON, arrived)
        .await
        .expect("the writer reached the look at the floor's name")
        .expect("the look was armed");
    release
}

/// What a step run on a thread or a task sent, waited for up to [`SOON`] with a bound of the
/// standard library's own, or nothing where the step had not answered by then. A wait on the
/// runtime's clock could stand behind the very stop the cases below are about.
fn answered_within_soon<T>(answered: &std::sync::mpsc::Receiver<T>) -> Option<T> {
    answered.recv_timeout(SOON).ok()
}

/// Has `client` ask for the keys for `attachment_id` from a task of its own, and returns the end
/// the answer arrives on.
fn acquiring(
    mut client: LocalClient,
    wired: &Wired,
    attachment_id: AttachmentId,
) -> std::sync::mpsc::Receiver<kr_protocol::input::InputAcquireResult> {
    let (answer, answered) = std::sync::mpsc::channel();
    let target = wired.target();
    let session_id = wired.session_id;
    tokio::spawn(async move {
        let taken = client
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
            .expect("reaches the worker")
            .expect("takes the keys");
        let _ = answer.send(taken.to_typed().expect("decodes"));
    });
    answered
}

/// Has `client` let the keys go from a task of its own, and returns the end the answer arrives on,
/// as [`acquiring`] does.
fn releasing(
    mut client: LocalClient,
    wired: &Wired,
    attachment_id: AttachmentId,
    epoch: InputLeaseEpoch,
) -> std::sync::mpsc::Receiver<kr_protocol::input::InputLeaseResult> {
    let (answer, answered) = std::sync::mpsc::channel();
    let target = wired.target();
    let session_id = wired.session_id;
    tokio::spawn(async move {
        let released = client
            .mutate(
                Method::InputRelease,
                ActionId::new(kr_ipc::new_uuid()),
                target,
                &kr_protocol::input::InputReleaseParams {
                    session_id,
                    attachment_id,
                    epoch,
                    after_input: None,
                    fenced_report: false,
                },
            )
            .await
            .expect("reaches the worker")
            .expect("releases the keys");
        let _ = answer.send(released.to_typed().expect("decodes"));
    });
    answered
}

/// KR-REQ-08.62: `input.acquire` returns the new epoch, and the exact count of what the lease it
/// ended left unwritten, while the terminal's writer stands in a look at the floor's name that does
/// not return.
///
/// The writer stands in the look it makes for the first holder's piece, with that holder's bytes
/// still unwritten. A takeover stores the new fence and takes the count on the boundary the writer
/// also takes, so the writer's look must not be made while it holds that boundary. And the count
/// stays true of what the application receives: once the look returns the writer finds the
/// piece's lease ended, and none of those bytes reaches the terminal.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_takeover_returns_its_epoch_while_the_writer_stands_in_a_look_at_the_floors_name() {
    let wired = wired_with_a_floor().await;
    let mut first = LocalClient::connect(&wired.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    let mut second = LocalClient::connect(&wired.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    let holder = holder_over(&mut first, &wired).await;
    let challenger = attached_over(&mut second, &wired).await;
    let epoch = wired.runtime.session().lease().epoch.get();
    let room = wired.runtime.input().lock().input_room();
    let release = stand_the_writer_in_a_look(&wired, holder, LEFT_BEHIND, None).await;

    let answered = acquiring(second, &wired, challenger);
    let in_the_look = answered_within_soon(&answered);
    let answered_in_the_look = in_the_look.is_some();
    // The look returns whatever the takeover did, so a takeover that waited for the writer is
    // answered too, and what it counted says whether the writer wrote first.
    drop(release);
    let taken = match in_the_look {
        Some(taken) => taken,
        None => answered
            .recv_timeout(SOON)
            .expect("the takeover is answered once the look returns"),
    };
    assert_eq!(
        taken.discarded_bytes.get(),
        LEFT_BEHIND.len() as u64,
        "the takeover counts what the first holder's lease left unwritten"
    );
    assert!(
        answered_in_the_look,
        "the takeover was not answered while the writer stood in the look at the floor's name"
    );
    assert_eq!(
        taken.lease.epoch.get(),
        epoch + 1,
        "the takeover returns the epoch that follows the one it ended"
    );
    assert_eq!(taken.lease.holder.0, Some(challenger));

    // The writer is serial, so the first holder's batch is settled once nothing is owed for it, and
    // what it settled to is what the application was handed.
    let settled = std::time::Instant::now() + SOON;
    while room.held().bytes != 0 && std::time::Instant::now() < settled {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        room.held().bytes,
        0,
        "the writer settled the first holder's batch"
    );
    let handed: Vec<u8> = wired
        .runtime
        .input()
        .terminal_writes()
        .into_iter()
        .filter(|write| write.of_a_lease)
        .flat_map(|write| write.bytes)
        .collect();
    assert!(
        !contains(&handed, LEFT_BEHIND),
        "bytes the takeover counted as discarded reached the application: {handed:?}"
    );
    wired.close().await;
}

/// KR-REQ-07.77, KR-REQ-07.79, KR-REQ-07.83: a release of the keys completes while the terminal's
/// writer stands in a look at the floor's name that does not return.
///
/// A release is one of the changes of the lease that wait for the writer's boundary, and it holds
/// the session and the input domain while it waits.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_release_of_the_keys_completes_while_the_writer_stands_in_a_look_at_the_floors_name() {
    let wired = wired_with_a_floor().await;
    let mut client = LocalClient::connect(&wired.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    let holder = holder_over(&mut client, &wired).await;
    let epoch = wired.runtime.session().lease().epoch;
    let release = stand_the_writer_in_a_look(&wired, holder, LEFT_BEHIND, None).await;

    let answered = releasing(client, &wired, holder, epoch);
    let released = answered_within_soon(&answered);
    assert!(
        released.is_some(),
        "the release was not answered while the writer stood in the look at the floor's name"
    );
    let lease = released.expect("answered").lease;
    assert_eq!(
        lease.holder.0, None,
        "the release leaves the keys with no holder"
    );
    assert_eq!(
        lease.epoch.get(),
        epoch.get() + 1,
        "the release ends the lease it was made for"
    );
    drop(release);
    wired.close().await;
}

/// KR-REQ-07.77, KR-REQ-07.79, KR-REQ-07.83: the timer of the fence's hold fires while a change of
/// the lease is waiting on the terminal's writer, and the writer stands in a look at the floor's
/// name that does not return.
///
/// A reader enters, and a second attachment takes the keys, so the machine starts an exchange for
/// it with the 250 ms hold. The case moves the machine's clock and wakes its timer without the
/// session or the input domain, which the takeover holds while it waits for the writer, and then
/// waits for the editor-busy event the timer sends the holder.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_hold_timer_fires_while_the_writer_stands_in_a_look_at_the_floors_name() {
    let mut wired = wired_with_a_floor().await;
    let holder = wired.holder();
    let challenger = AttachmentId::new(kr_ipc::new_uuid());
    let params = terminal(wired.session_id);
    let mut events = {
        let mut session = wired.runtime.session();
        session
            .attach(&params, params.requested.clone(), challenger)
            .expect("attaches");
        session.subscribe(challenger).expect("subscribes")
    };
    // Taken before anything holds the session: the clock and the timer's waker are moved without
    // it, which `Wired::pass` does not.
    let waker = wired.runtime.session().fence().expect("a driver").waker();
    let epoch = wired.runtime.session().lease().epoch.get();
    let release = stand_the_writer_in_a_look(&wired, holder, LEFT_BEHIND, None).await;

    wired
        .bridge
        .send_event(enter(wired.session_id, 1, 1))
        .await
        .expect("enters");
    loop {
        match wired.next().await {
            ToBridge::Request { request, .. } => match *request {
                WorkerRequest::Fence(_) => break,
                _ => continue,
            },
            _ => continue,
        }
    }

    // The takeover is made on a thread of its own, which says that it holds the session before it
    // asks for the keys.
    let runtime = Arc::clone(&wired.runtime);
    let (owning, owned) = std::sync::mpsc::channel();
    let (done, answered) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut session = runtime.session();
        let _ = owning.send(());
        let acquired =
            session.acquire_input(challenger, ConnectionId::new(kr_ipc::new_uuid()), None);
        drop(session);
        runtime.flush_input();
        let _ = done.send(acquired.is_ok());
    });
    assert!(
        owned.recv_timeout(SOON).is_ok(),
        "the takeover never took the session"
    );
    // Whether the takeover is answered is the first case's to say. Where it is, the machine holds
    // the new exchange before the clock moves, so only the bridge's timer can end it.
    let _ = answered.recv_timeout(SOON);

    wired.clock.advance(THE_HOLD);
    waker.notify_one();
    let by = std::time::Instant::now() + SOON;
    let busy = loop {
        match events.try_recv() {
            Some(kr_worker::output::OutputDelivery::EditorBusy(event)) => break Some(*event),
            Some(_) => {}
            None if std::time::Instant::now() >= by => break None,
            None => std::thread::sleep(Duration::from_millis(5)),
        }
    };
    assert!(
        busy.is_some(),
        "the timer of the hold never fired while the writer stood in the look at the floor's name"
    );
    let busy = busy.expect("an event");
    assert_eq!(busy.attachment_id, challenger);
    assert_eq!(busy.reason, EditorBusyReason::FenceExchangeTimedOut);
    assert_eq!(busy.input_epoch.get(), epoch + 1);
    drop(release);
    wired.close().await;
}

/// KR-REQ-07.77, KR-REQ-07.79, KR-REQ-07.83: a piece whose authority ends on the continuous clock
/// while the writer stands in a look at the floor's name is not written.
///
/// A look that stands on storage answers from readings taken before it stood, here that the UTC end
/// is an hour away. No lease changes, so no fence ends the batch: the writer has to read the
/// continuous clock again once the look has answered.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_piece_whose_boot_end_passes_while_the_writer_stands_in_a_look_is_not_written() {
    use kr_ipc::clock::SharedClock as _;
    let wired = wired_with_a_floor().await;
    let holder = wired.holder();
    let room = wired.runtime.input().lock().input_room();
    let clock = kr_ipc::clock::SystemSharedClock;
    let end = clock.boot_elapsed_ms() + 3_000;
    let release = stand_the_writer_in_a_look(&wired, holder, LEFT_BEHIND, Some(end)).await;

    // The end passes with the writer in the look.
    let by = std::time::Instant::now() + 30 * SOON;
    while clock.boot_elapsed_ms() <= end && std::time::Instant::now() < by {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        clock.boot_elapsed_ms() > end,
        "the continuous clock did not pass the end of the batch's authority"
    );
    drop(release);
    let settled = std::time::Instant::now() + SOON;
    while room.held().bytes != 0 && std::time::Instant::now() < settled {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        room.held().bytes,
        0,
        "the writer settled the holder's batch"
    );
    let handed: Vec<u8> = wired
        .runtime
        .input()
        .terminal_writes()
        .into_iter()
        .filter(|write| write.of_a_lease)
        .flat_map(|write| write.bytes)
        .collect();
    assert!(
        !contains(&handed, LEFT_BEHIND),
        "a piece was written after the end of its authority: {handed:?}"
    );
    wired.close().await;
}

/// How much `holder` hands the terminal to fill it: far more than a terminal takes while nothing
/// reads.
fn more_than_the_terminal_takes() -> Vec<u8> {
    b"fill-the-terminal\n".repeat(4096)
}

/// Fills the terminal with `holder`'s bytes, whose authority ends as `authority` says, until the
/// writer waits for room. Returns what the writer still owes the terminal.
///
/// The writer is waiting for room once what it owes has stopped falling.
fn fill_the_terminal_until_the_writer_waits_for_room(
    wired: &Wired,
    holder: AttachmentId,
    authority: kr_worker::session::InputAuthority,
) -> usize {
    let ready = std::time::Instant::now() + SOON;
    while !contains(&retained(&wired.runtime.session()), b"kr-ready")
        && std::time::Instant::now() < ready
    {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        contains(&retained(&wired.runtime.session()), b"kr-ready"),
        "the application has set its terminal"
    );
    let room = wired.runtime.input().lock().input_room();
    let bytes = more_than_the_terminal_takes();
    {
        let mut session = wired.runtime.session();
        let epoch = session.lease().epoch.get();
        session
            .write_input_until(
                holder,
                epoch,
                0,
                &bytes,
                authority,
                std::time::Instant::now(),
            )
            .expect("accepted");
    }
    wired.runtime.flush_input();
    let by = std::time::Instant::now() + 6 * SOON;
    let mut owed = room.held().bytes;
    let mut since = std::time::Instant::now();
    while std::time::Instant::now() < by {
        std::thread::sleep(Duration::from_millis(20));
        let now = room.held().bytes;
        if now != owed {
            owed = now;
            since = std::time::Instant::now();
        } else if owed < bytes.len() && since.elapsed() >= Duration::from_millis(500) {
            break;
        }
    }
    assert!(
        owed > 0 && owed < bytes.len(),
        "the terminal took some of the bytes and not all of them: {owed} of {} are owed",
        bytes.len()
    );
    owed
}

/// Fills the terminal with `holder`'s bytes until the writer waits for room, and stands the writer
/// in the look it makes there. Returns the end that lets the look go, and what the writer still
/// owes the terminal.
///
/// The batch carries a UTC end an hour away, so the look answers that the deadline has not passed.
async fn stand_the_writer_waiting_for_room_in_a_look(
    wired: &Wired,
    holder: AttachmentId,
) -> (std::sync::mpsc::Sender<()>, usize) {
    let owed = fill_the_terminal_until_the_writer_waits_for_room(
        wired,
        holder,
        kr_worker::session::InputAuthority {
            boot_ms: None,
            utc_ms: Some(kr_ipc::now_ms().get() + 3_600_000),
        },
    );
    let time = Arc::clone(wired.runtime.session().time());
    let (arrived, release) = time.arm_floor_look_stall(0);
    tokio::time::timeout(SOON, arrived)
        .await
        .expect("the writer reached the look at the floor's name while it waited for room")
        .expect("the look was armed");
    (release, owed)
}

/// KR-REQ-08.62: `input.acquire` returns the new epoch, and the exact count of what the lease it
/// ended left unwritten, while the writer waits for room in a terminal that has none and stands in
/// a look at the floor's name that does not return.
///
/// The look the writer makes while it waits for room is made outside the boundary too, so a
/// takeover is answered before that look returns. The case records whether the look had been let
/// go when the takeover was answered.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg_attr(
    windows,
    ignore = "a Unix terminal stops taking input while the application is not reading, which makes the writer wait for room; a Windows pseudo-console takes it at once"
)]
async fn a_takeover_returns_its_epoch_while_the_writer_waiting_for_room_stands_in_a_look_at_the_floors_name()
 {
    let wired = wired_with_a_floor_over_an_application_that_does_not_read().await;
    let holder = wired.holder();
    let challenger = AttachmentId::new(kr_ipc::new_uuid());
    let params = terminal(wired.session_id);
    wired
        .runtime
        .session()
        .attach(&params, params.requested.clone(), challenger)
        .expect("attaches");
    let epoch = wired.runtime.session().lease().epoch.get();
    let room = wired.runtime.input().lock().input_room();
    let (release, owed) = stand_the_writer_waiting_for_room_in_a_look(&wired, holder).await;

    // The takeover is made on a thread of its own, which notes whether the look had been let go
    // when the takeover was answered.
    let let_go = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let runtime = Arc::clone(&wired.runtime);
    let noted = Arc::clone(&let_go);
    let (done, answered) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let acquired = runtime
            .session()
            .acquire_input(challenger, ConnectionId::new(kr_ipc::new_uuid()), None)
            .ok();
        let _ = done.send((acquired, noted.load(std::sync::atomic::Ordering::SeqCst)));
        runtime.flush_input();
    });
    let in_the_look = answered_within_soon(&answered);
    let_go.store(true, std::sync::atomic::Ordering::SeqCst);
    drop(release);
    let (taken, let_go_before_the_answer) = match in_the_look {
        Some(answer) => answer,
        None => answered
            .recv_timeout(SOON)
            .expect("the takeover is answered once the look returns"),
    };
    assert!(
        !let_go_before_the_answer,
        "the takeover was answered only once the look at the floor's name had returned"
    );
    let taken = taken.expect("the takeover takes the keys");
    assert_eq!(
        taken.lease.epoch.get(),
        epoch + 1,
        "the takeover returns the epoch that follows the one it ended"
    );
    assert_eq!(taken.lease.holder.0, Some(challenger));
    assert_eq!(
        taken.discarded_bytes.get(),
        owed as u64,
        "the takeover counts what the first holder's lease left unwritten"
    );

    // The look returns and finds the lease ended: nothing more of the first holder's bytes goes.
    let settled = std::time::Instant::now() + SOON;
    while room.held().bytes != 0 && std::time::Instant::now() < settled {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        room.held().bytes,
        0,
        "the writer settled the first holder's batch"
    );
    wired.close().await;
}

/// A session whose writer reads the continuous clock `clock`, which only the case moves, over an
/// application that reads none of its input.
async fn wired_on_a_clock_over_an_application_that_does_not_read(
    clock: &kr_ipc::clock::ManualSharedClock,
) -> Wired {
    wired_built(
        ShellMode::Managed,
        true,
        Bridging {
            shared_clock: Arc::new(clock.clone()),
            ..Bridging::on_a_clock_of_its_own()
        },
        over_an_application_that_does_not_read,
    )
    .await
}

/// How many bytes of a lease's input the terminal has taken so far.
fn lease_bytes_the_terminal_has_taken(wired: &Wired) -> usize {
    wired
        .runtime
        .input()
        .terminal_writes()
        .into_iter()
        .filter(|write| write.of_a_lease)
        .map(|write| write.bytes.len())
        .sum()
}

/// KR-REQ-07.77, KR-REQ-07.79, KR-REQ-07.83, KR-REQ-23.36: a batch whose authority ends on the
/// continuous clock while the writer waits for room in a terminal that has none is given up: nothing
/// more of it is written, what it still owed is settled, and its lease ends. Typing the session
/// accepted is never discarded with no word, so the end of the lease counts what the terminal had
/// not taken of the batch, and whoever takes the keys next is told how many bytes that was.
///
/// The batch carries no UTC end, so the writer makes no look at storage, and no lease changes, so
/// no fence ends the batch. The one thing that can end it while it waits is the end of its authority
/// on the continuous clock, which the writer asks about each time the terminal still has no room.
/// The clock is the case's own and moves only when the case moves it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg_attr(
    windows,
    ignore = "a Unix terminal stops taking input while the application is not reading, which makes the writer wait for room; a Windows pseudo-console takes it at once"
)]
async fn a_batch_whose_authority_ends_while_the_writer_waits_for_room_is_given_up() {
    const AUTHORITY_ENDS_AT_MS: u64 = 60_000;
    let clock = kr_ipc::clock::ManualSharedClock::new();
    let wired = wired_on_a_clock_over_an_application_that_does_not_read(&clock).await;
    let holder = wired.holder();
    let challenger = AttachmentId::new(kr_ipc::new_uuid());
    let params = terminal(wired.session_id);
    wired
        .runtime
        .session()
        .attach(&params, params.requested.clone(), challenger)
        .expect("attaches");
    let sent = more_than_the_terminal_takes().len();

    // The clock reads zero, so the batch has a minute of authority left while the writer waits.
    let owed = fill_the_terminal_until_the_writer_waits_for_room(
        &wired,
        holder,
        kr_worker::session::InputAuthority {
            boot_ms: Some(AUTHORITY_ENDS_AT_MS),
            utc_ms: None,
        },
    );
    let taken = sent - owed;
    assert_eq!(
        lease_bytes_the_terminal_has_taken(&wired),
        taken,
        "the terminal has taken what the batch is short of"
    );

    // The end of the authority passes with the writer waiting for room. The writer gives the batch
    // up at its next look at the end and asks for its lease to end, so the case waits for the lease
    // to have no holder.
    clock.advance(Duration::from_millis(AUTHORITY_ENDS_AT_MS + 1_000));
    let settled = std::time::Instant::now() + SOON;
    while wired.runtime.session().lease().holder.is_present() && std::time::Instant::now() < settled
    {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        !wired.runtime.session().lease().holder.is_present(),
        "the writer gave the batch up once its authority had ended while it waited for room, and its lease ended"
    );
    let handed = lease_bytes_the_terminal_has_taken(&wired);

    // A takeover reports what the ended lease left unwritten: the bytes of the batch that the
    // terminal had not taken, which the lease's end kept and did not forget.
    let acquired = wired
        .runtime
        .session()
        .acquire_input(challenger, ConnectionId::new(kr_ipc::new_uuid()), None)
        .expect("the takeover takes the keys");
    assert_eq!(
        acquired.discarded_bytes.get(),
        u64::try_from(sent - handed).expect("a count"),
        "the lease that ended with the batch's authority reports what the terminal had not taken of the batch, so that typing the session accepted is not discarded with no word"
    );
    assert_eq!(
        handed, taken,
        "nothing more of the batch reached the terminal after its authority ended"
    );
    wired.close().await;
}

/// What the worker holds for the terminal and has promised to, in one read of the input domain: the
/// sum that every write's admission is judged against.
fn committed(runtime: &SessionRuntime) -> kr_worker::input_room::Cost {
    let ledger = runtime.input().lock().ledger();
    ledger.held.plus(ledger.reserved).plus(ledger.promised)
}

/// Types `bytes` as the next write of the lease `holder` holds, without handing the queue to the
/// writer, and returns whether the worker accepted it.
fn typed(wired: &Wired, holder: AttachmentId, sequence: u64, bytes: &[u8]) -> bool {
    let mut session = wired.runtime.session();
    let epoch = session.lease().epoch.get();
    session
        .write_input(
            holder,
            epoch,
            sequence,
            bytes,
            None,
            std::time::Instant::now(),
        )
        .is_ok()
}

/// KR-REQ-07.79: a key that the root editor's machine holds while its reader is asked is part of
/// what the worker holds for the terminal. With the queue nearly full, a write that would fit if the
/// held key were not counted is refused, and one that fits beside it is accepted: a client that keeps
/// typing through a hold cannot pass the room by what the machine holds.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_key_the_machine_holds_counts_against_the_room_beside_a_full_queue() {
    use kr_worker::input_room::ROOM;
    const HELD_KEY: &[u8] = b"held";
    /// What a write claims beyond its bytes: the end of a paste delimiter that the recogniser may
    /// still add behind it.
    const CLAIMED_BEYOND: usize = 6;

    let clock = Arc::new(kr_transport::clock::ManualClock::new());
    let mut wired = wired_holding_fences(&clock, None).await;
    let holder = wired.holder();
    // The terminal's writer stands on the first batch it takes, so what the case queues stays
    // queued: the room is full of what the terminal has not taken.
    let (_stopped, release) = wired.runtime.input().writer_hold().arm();
    let mut sequence = 0;
    const LARGE: usize = 60_000;
    let large = vec![b'x'; LARGE];
    let mut large_writes = 0;
    while ROOM.bytes - committed(&wired.runtime).bytes >= 64_000 {
        assert!(
            typed(&wired, holder, sequence, &large),
            "the room had space"
        );
        sequence += 1;
        large_writes += 1;
    }

    // The machine is entered and its reader is asked: it holds the next key.
    wired
        .bridge
        .send_event(enter(wired.session_id, 1, 1))
        .await
        .expect("enters");
    asked_for_a_fence(&mut wired).await;
    assert!(typed(&wired, holder, sequence, HELD_KEY));
    sequence += 1;
    assert_eq!(
        wired
            .runtime
            .session()
            .fence()
            .expect("a driver")
            .held()
            .len(),
        1,
        "the machine holds what arrives while the reader is asked"
    );

    // What is left of the room with the machine's key counted. A write that claims that much plus
    // the key's bytes would fit only if the key were left out.
    // What the worker has to keep for what it accepted, counted from what the case wrote and not
    // from the worker's own ledger: each large write holds its bytes, the held key holds its own,
    // and every accepted write has promised the delimiter that may still follow it.
    let counted = LARGE * large_writes + HELD_KEY.len() + CLAIMED_BEYOND * (large_writes + 1);
    assert_eq!(
        committed(&wired.runtime).bytes,
        counted,
        "the worker's count of what it holds leaves out a key the machine holds"
    );
    let left = ROOM.bytes - counted;
    let too_large = left + HELD_KEY.len() - CLAIMED_BEYOND;
    assert!(
        !typed(&wired, holder, sequence, &vec![b'y'; too_large]),
        "a write was accepted that fits only when the key the machine holds is not counted"
    );
    assert!(
        typed(&wired, holder, sequence, &vec![b'y'; left - CLAIMED_BEYOND]),
        "a write that fits beside the held key was refused"
    );
    release.send(()).expect("lets the writer go");
    wired.close().await;
}
