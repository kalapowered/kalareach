//! A session worker the test scripts, reached the way a raw terminal view reaches a real one.
//!
//! The view reads a descriptor from the host's runtime directory, connects to the endpoint it names,
//! challenges the worker and only then attaches. This publishes a real descriptor in a disposable
//! host tree on the internal disk, listens on the endpoint it names, answers the opening exchange
//! and the challenge with a real per-session key, and then hands each connection to the test, which
//! reads the calls the view makes and answers them, and pushes the events a session would.
//!
//! Every frame is a real protocol value: the view under test decodes what a worker sends.

#![allow(dead_code, reason = "each suite uses the part of the script it needs")]

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use kr_ipc::endpoint::Listener;
use kr_ipc::framed::{FrameReader, FrameWriter, split};
use kr_ipc::paths::EnvironmentPaths;
use kr_ipc::testing::TempHost;
use kr_ipc::verify::WorkerIdentity;
use kr_protocol::attachment::{
    AttachMode, AttachmentSummary, GeometryState, SessionAttachParams, SessionAttachResult,
    TerminalPresentationMode,
};
use kr_protocol::envelope::{ControlFrame, Notification, Outcome, ParamsValue, Response};
use kr_protocol::error::{ErrorCode, ProtocolError};
use kr_protocol::frame::StreamKind;
use kr_protocol::hello::{
    ActionWindow, PACKAGE_VERSION, PROTOCOL_VERSION, PackageVersion, ReceiveLimits,
};
use kr_protocol::identity::WorkerProfile;
use kr_protocol::ids::{
    ActionWindowId, AttachmentId, BootEpoch, BuildId, ConnectionId, EnvironmentId, EventSequence,
    EventType, GeometryEpoch, RequestId, SessionEpoch, SessionId, StreamId,
};
use kr_protocol::local::{
    ControllerConnectionRole, LocalBuild, LocalClientKind, LocalHelloAck, LocalPeer, LocalRole,
};
use kr_protocol::method::Method;
use kr_protocol::projection::{
    CellRendition, CellRun, CharsetState, KittyKeyboardState, MarginState, PaletteProvenance,
    PaletteState, ProjectedBuffer, ProjectedCursor, ProjectedKeyboard, ProjectedRow,
    ProjectedTitle, ProjectedViewport, ProjectionDelta, ProjectionReset, ProjectionResetReason,
    ProjectionRowPage, ProjectionSnapshot, Rgb,
};
use kr_protocol::recovery::EventsSubscribeResult;
use kr_protocol::scalars::{CanonicalSet, DurationMs, Nullable, TimestampMs, U64};
use kr_protocol::session::{Dimensions, DisplayNumber};
use kr_protocol::worker::WorkerDescriptor;

/// How long a script waits for the view before it calls the test a failure.
pub const WATCHDOG: Duration = Duration::from_secs(20);

/// The stream every notification of a worker's output is carried on.
pub const OUTPUT_STREAM: &str = "session.output";

/// How the scripted worker answers the view's challenge.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Challenge {
    /// With the key the descriptor names.
    Answered,
    /// With a key of another worker's, which the view must refuse.
    Forged,
    /// Not at all before the view leaves: the worker holds each connection at its hello, before
    /// it acknowledges it, and reports when the view closes it there.
    HeldAtHello,
    /// Not before the view leaves: the worker acknowledges the hello, reads the challenge, holds
    /// the connection there without a proof, and reports when the view closes it.
    HeldAtProof,
}

/// What the scripted worker states about its build in its answer to the hello.
#[derive(Clone, Debug)]
pub enum Stated {
    /// A build of this protocol version, as a worker of the same release states it.
    ThisBuild,
    /// A build of this protocol version whose patch number is one further.
    ThisBuildPatched,
    /// Nothing, as a worker of a build before the statement answers.
    Nothing,
    /// Another build, at this protocol version's compatibility level in another minor number.
    AnotherLevel,
    /// Another build whose identifier is text of a worker's own choosing.
    Unnamed(&'static str),
}

impl Stated {
    /// The version another compatibility level has: the next minor number below 1.0.0, the next
    /// major number from it.
    pub fn another_level() -> PackageVersion {
        if PACKAGE_VERSION.major == 0 {
            PackageVersion::new(0, PACKAGE_VERSION.minor + 1, 0)
        } else {
            PackageVersion::new(PACKAGE_VERSION.major + 1, 0, 0)
        }
    }

    fn build(&self) -> Option<LocalBuild> {
        let named = |version| LocalBuild {
            build_id: BuildId::new("kr-worker/0.1.0").expect("a build identifier"),
            protocol_version: version,
        };
        match self {
            Self::ThisBuild => Some(named(PACKAGE_VERSION)),
            Self::ThisBuildPatched => Some(named(PackageVersion::new(
                PACKAGE_VERSION.major,
                PACKAGE_VERSION.minor,
                PACKAGE_VERSION.patch + 1,
            ))),
            Self::Nothing => None,
            Self::AnotherLevel => Some(named(Self::another_level())),
            Self::Unnamed(text) => Some(LocalBuild {
                build_id: BuildId::new(*text).expect("a build identifier"),
                protocol_version: Self::another_level(),
            }),
        }
    }
}

/// The display number of the next worker this process starts, so two never share an endpoint.
static NEXT_DISPLAY: AtomicU64 = AtomicU64::new(1);

type ControllerTask = tokio::task::JoinHandle<Result<(), &'static str>>;

pub(super) enum ControllerState {
    Running,
    Closed,
}

/// One scripted worker, the host tree it is published in and the connections views open to it.
pub struct ScriptedWorker {
    environment: EnvironmentPaths,
    environment_id: EnvironmentId,
    pub session_id: SessionId,
    pub descriptor: WorkerDescriptor,
    accepted: tokio::sync::mpsc::UnboundedReceiver<Link>,
    /// Connections the worker has begun to hold before the view could attach.
    holding: tokio::sync::mpsc::UnboundedReceiver<()>,
    /// Connections the view closed while the worker held them before the view could attach.
    abandoned: tokio::sync::mpsc::UnboundedReceiver<()>,
    serving: tokio::task::JoinHandle<()>,
    controller_tasks: tokio::sync::mpsc::UnboundedReceiver<ControllerTask>,
    fail_source_write: std::sync::Arc<std::sync::atomic::AtomicBool>,
    // Declared last: the directory is removed after every field above has let go of its files.
    /// The host tree, when this worker was started in one of its own.
    host: Option<TempHost>,
}

impl Drop for ScriptedWorker {
    fn drop(&mut self) {
        self.serving.abort();
        self.controller_tasks.close();
        while let Ok(task) = self.controller_tasks.try_recv() {
            task.abort();
        }
    }
}

impl ScriptedWorker {
    /// A worker for one session, published in a fresh host tree, answering its challenge as told.
    pub fn start(challenge: Challenge) -> Self {
        let host = TempHost::create();
        let mut worker = Self::publish(
            host.environment(),
            host.environment_id(),
            challenge,
            Stated::ThisBuild,
            true,
            false,
        );
        worker.host = Some(host);
        worker
    }

    /// A worker for one session that the host tree's own control daemon records, as it records
    /// every session it creates, and adopts when it starts: a daemon that is started in
    /// `environment` after this finds the worker, proves it and holds a link to it, and the calls
    /// it passes on arrive here.
    ///
    /// The worker answers the daemon the way a worker does: it issues the challenge that a
    /// controller answers for the generation it speaks for, accepts it, and takes the statements
    /// of what the local owner may do. A link the daemon opens is handed to the test only once a
    /// call arrives on it, so the first link taken is the one that carries the calls.
    pub fn start_for_daemon(environment: EnvironmentPaths, environment_id: EnvironmentId) -> Self {
        Self::publish(
            environment,
            environment_id,
            Challenge::Answered,
            Stated::ThisBuild,
            true,
            true,
        )
    }

    /// A worker that answers its challenge and states its build, as a worker of the release before
    /// the launch surface does: it does not state that it serves the read.
    pub fn start_not_stating_the_launch_surface() -> Self {
        let host = TempHost::create();
        let mut worker = Self::publish(
            host.environment(),
            host.environment_id(),
            Challenge::Answered,
            Stated::ThisBuild,
            false,
            false,
        );
        worker.host = Some(host);
        worker
    }

    /// A worker that answers its challenge and states `stated` about its build.
    pub fn start_stating(stated: Stated) -> Self {
        let host = TempHost::create();
        let mut worker = Self::publish(
            host.environment(),
            host.environment_id(),
            Challenge::Answered,
            stated,
            true,
            false,
        );
        worker.host = Some(host);
        worker
    }

    /// A second session's worker, published in the host tree `beside` is.
    pub fn start_beside(beside: &Self, challenge: Challenge) -> Self {
        Self::publish(
            beside.environment.clone(),
            beside.environment_id,
            challenge,
            Stated::ThisBuild,
            true,
            false,
        )
    }

    /// The host tree's environment, where the application reads descriptors.
    pub fn paths(&self) -> EnvironmentPaths {
        self.environment.clone()
    }

    fn publish(
        environment: EnvironmentPaths,
        environment_id: EnvironmentId,
        challenge: Challenge,
        stated: Stated,
        states_launch_surface: bool,
        recorded: bool,
    ) -> Self {
        // A session the control daemon records is reserved in its registry first, which names the
        // session and its display; any other worker's session is its own.
        let (session_id, display) = if recorded {
            let mut registry = kr_controller::registry::Registry::open(
                environment.registry_database(),
                environment_id,
            )
            .expect("the registry");
            let admitted = registry
                .reserve(
                    &kr_protocol::ids::ActorId::new("local:501").expect("an actor"),
                    kr_ipc::new_uuid(),
                    kr_protocol::scalars::Digest256::from_bytes([0x5e; 32]),
                    &[0xa0],
                    kr_ipc::now_ms(),
                )
                .expect("the session is reserved");
            registry
                .set_phase(
                    admitted.reservation.reservation_id,
                    kr_controller::registry::LaunchPhase::Live,
                )
                .expect("the session is live");
            (
                admitted.reservation.session_id,
                admitted.reservation.display_number,
            )
        } else {
            (
                SessionId::new(kr_ipc::new_uuid()),
                DisplayNumber::new(NEXT_DISPLAY.fetch_add(1, Ordering::Relaxed)),
            )
        };
        let boot = kr_ipc::identity::boot_identity().expect("a boot identity");
        let process =
            kr_ipc::identity::current_process_start_identity().expect("a process identity");
        let identity = WorkerIdentity::generate(
            session_id,
            SessionEpoch::V1,
            boot.clone(),
            process.clone(),
            PROTOCOL_VERSION,
        )
        .expect("a session key");
        // Another key for the same session, which answers the challenge with a signature the
        // descriptor's key does not verify.
        let impostor = WorkerIdentity::generate(
            session_id,
            SessionEpoch::V1,
            boot.clone(),
            process.clone(),
            PROTOCOL_VERSION,
        )
        .expect("another session key");
        let endpoint = environment
            .worker_endpoint(display)
            .expect("an endpoint for the session");
        let listener = Listener::bind(&endpoint).expect("the worker listens");
        if recorded {
            kr_controller::registry::Registry::open(
                environment.registry_database(),
                environment_id,
            )
            .expect("the registry")
            .adopt_worker(
                &kr_controller::registry::WorkerRecord {
                    session_id,
                    display_number: display,
                    public_key: *identity.public_key(),
                    process_identity: process.clone(),
                    endpoint: endpoint.as_text(),
                    profile: WorkerProfile::HeadlessUser,
                    state: kr_protocol::session::SessionState::Live,
                    acknowledged_revision: kr_protocol::ids::AuthorityRevision::new(0),
                },
                Some(&kr_protocol::identity::DesktopBinding::none()),
            )
            .expect("the worker is recorded");
        }
        let descriptor = WorkerDescriptor {
            session_id,
            session_epoch: SessionEpoch::V1,
            environment_id,
            display_number: display,
            boot_identity: boot,
            process_start_identity: process,
            protocol_version: PROTOCOL_VERSION,
            endpoint: endpoint.as_text(),
            worker_public_key: *identity.public_key(),
            worker_profile: WorkerProfile::HeadlessUser,
            published_at_ms: TimestampMs::new(0),
        };
        kr_ipc::descriptor::publish(&environment, &descriptor)
            .expect("the descriptor is published");
        let (handing, accepted) = tokio::sync::mpsc::unbounded_channel();
        let (leaving, abandoned) = tokio::sync::mpsc::unbounded_channel();
        let (held, holding) = tokio::sync::mpsc::unbounded_channel();
        let endpoint_text = endpoint.as_text();
        let mut stated_capabilities = CanonicalSet::new();
        if states_launch_surface {
            stated_capabilities.insert(
                kr_protocol::ids::CapabilityId::new(kr_protocol::local::SHELL_LAUNCH_SURFACE_READ)
                    .expect("a capability identifier"),
            );
        }
        let served = descriptor.clone();
        let identity = std::sync::Arc::new(identity);
        let impostor = std::sync::Arc::new(impostor);
        let (tasks, controller_tasks) = tokio::sync::mpsc::unbounded_channel();
        let fail_source_write = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let fail_next = std::sync::Arc::clone(&fail_source_write);
        let serving = tokio::spawn(async move {
            loop {
                let Ok((connection, peer)) = listener.accept().await else {
                    return;
                };
                let (mut reader, mut writer) = split(connection, StreamKind::Control);
                let Ok(ControlFrame::Hello(hello)) = reader.read_message::<ControlFrame>().await
                else {
                    continue;
                };
                let controller = hello.client == LocalClientKind::Controller;
                let (held, leaving, handing) = (held.clone(), leaving.clone(), handing.clone());
                let (identity, impostor) = (
                    std::sync::Arc::clone(&identity),
                    std::sync::Arc::clone(&impostor),
                );
                let stated_capabilities = stated_capabilities.clone();
                let descriptor = served.clone();
                let stated = stated.clone();
                let endpoint_text = endpoint_text.clone();
                let fail_next = std::sync::Arc::clone(&fail_next);
                let handshake = async move {
                    if challenge == Challenge::HeldAtHello {
                        // Held until the view gives up: the next read ends when it closes.
                        let _ = held.send(());
                        let _ = reader.read_message::<ControlFrame>().await;
                        let _ = leaving.send(());
                        return Ok(());
                    }
                    let connection_id = ConnectionId::new(kr_ipc::new_uuid());
                    let acknowledgement = LocalHelloAck {
                        selected_version: PROTOCOL_VERSION,
                        role: LocalRole::Worker,
                        connection_id,
                        environment_id,
                        boot_identity: kr_ipc::identity::boot_identity().expect("a boot identity"),
                        peer: LocalPeer {
                            uid: U64::new(u64::from(peer.uid)),
                            gid: U64::new(u64::from(peer.gid)),
                            pid: Nullable::null(),
                        },
                        action_window: ActionWindow {
                            action_window_id: ActionWindowId::new("window-1")
                                .expect("a literal window identifier"),
                            connection_id,
                            boot_epoch: BootEpoch::new(1),
                            issued_at_ms: TimestampMs::new(0),
                            valid_for_ms: DurationMs::new(60_000),
                        },
                        capabilities: stated_capabilities,
                        max_receive: ReceiveLimits::default(),
                        build: stated.build(),
                    };
                    if writer
                        .write_message(&ControlFrame::HelloAck(Box::new(acknowledgement)))
                        .await
                        .is_err()
                    {
                        return Ok(());
                    }
                    if controller {
                        // A controller has to prove which generation it speaks for before it acts:
                        // the worker issues the challenge as soon as it has acknowledged the hello.
                        let Ok(issued) = kr_ipc::verify::fresh_challenge() else {
                            return Ok(());
                        };
                        if writer
                            .write_message(&ControlFrame::GenerationChallenge(
                                kr_protocol::worker::GenerationChallenge {
                                    nonce: issued.nonce,
                                },
                            ))
                            .await
                            .is_err()
                        {
                            return Ok(());
                        }
                    }
                    let Ok(ControlFrame::VerifyChallenge(asked)) =
                        reader.read_message::<ControlFrame>().await
                    else {
                        return Ok(());
                    };
                    let signer = match challenge {
                        Challenge::Answered => &identity,
                        Challenge::Forged => &impostor,
                        Challenge::HeldAtHello | Challenge::HeldAtProof => {
                            let _ = held.send(());
                            let _ = reader.read_message::<ControlFrame>().await;
                            let _ = leaving.send(());
                            return Ok(());
                        }
                    };
                    let proof = signer
                        .answer(&asked, &endpoint_text)
                        .expect("the challenge is answered");
                    if writer
                        .write_message(&ControlFrame::VerifyProof(proof))
                        .await
                        .is_err()
                    {
                        return Ok(());
                    }
                    let mut link = Link {
                        reader,
                        writer,
                        sequence: 0,
                        session_id,
                        connection_id,
                        pending: None,
                        reads: controller.then(|| session_read_of(&descriptor)),
                    };
                    if controller {
                        // The daemon presents its generation and the worker accepts it, then the
                        // daemon tells the worker what the local owner may do. None of that is a
                        // call, so the link is the test's only when a call arrives on it. A link
                        // the daemon opens for something other than the authority, as the one it
                        // reads the session over, declares its role first, and the worker says it
                        // takes the role by sending it back.
                        let mut declared = ControllerConnectionRole::Authority;
                        let mut next = link.reader.read_message::<ControlFrame>().await;
                        if let Ok(ControlFrame::ControllerRole(role)) = next {
                            declared = role;
                            if link
                                .writer
                                .write_message(&ControlFrame::ControllerRole(role))
                                .await
                                .is_err()
                            {
                                return Ok(());
                            }
                            next = link.reader.read_message::<ControlFrame>().await;
                        }
                        let Ok(ControlFrame::GenerationToken(token)) = next else {
                            return Ok(());
                        };
                        if link
                            .writer
                            .write_message(&ControlFrame::GenerationAccepted(
                                kr_protocol::worker::GenerationAccepted {
                                    generation: token.generation,
                                    fenced_previous: false,
                                },
                            ))
                            .await
                            .is_err()
                        {
                            return Ok(());
                        }
                        if matches!(
                            declared,
                            ControllerConnectionRole::Attention
                                | ControllerConnectionRole::Descriptions
                        ) {
                            return link.serve_source(declared, &fail_next).await;
                        }
                        if let Some(call) = link.try_next_call().await {
                            link.pending = Some(call);
                            let _ = handing.send(link);
                        }
                        return Ok(());
                    }
                    let _ = handing.send(link);
                    Ok(())
                };
                if controller {
                    // A control daemon's connections each wait on the daemon, so none of them holds
                    // the worker's listener.
                    if let Err(unclaimed) = tasks.send(tokio::spawn(handshake)) {
                        unclaimed.0.abort();
                    }
                } else {
                    handshake.await.expect("view handshake");
                }
            }
        });
        Self {
            host: None,
            environment,
            environment_id,
            session_id,
            descriptor,
            accepted,
            holding,
            abandoned,
            serving,
            controller_tasks,
            fail_source_write,
        }
    }

    pub(super) fn fail_next_source_write(&self) {
        self.fail_source_write.store(true, Ordering::Release);
    }

    /// Stop accepting links and deliver controller failures to the test that owns this worker.
    pub(super) async fn finish_controller(
        &mut self,
        state: ControllerState,
    ) -> Result<(), &'static str> {
        self.serving.abort();
        if let Err(error) = (&mut self.serving).await
            && error.is_panic()
        {
            std::panic::resume_unwind(error.into_panic());
        }
        // A daemon keeps its links open. A test that closed its peer must observe a clean exit.
        let running = matches!(state, ControllerState::Running);
        let mut outcome = Ok(());
        if self.controller_tasks.is_empty() {
            return Err("missing controller task");
        }
        while let Ok(task) = self.controller_tasks.try_recv() {
            if running {
                task.abort();
            }
            match task.await {
                Ok(Ok(())) => {}
                Ok(Err(error)) => outcome = Err(error),
                Err(error) if error.is_panic() => std::panic::resume_unwind(error.into_panic()),
                Err(_) if running => {}
                Err(_) => outcome = Err("cancelled controller task"),
            }
        }
        if self.accepted.try_recv().is_ok() {
            return Err("unclaimed controller call");
        }
        outcome
    }

    /// The next connection a view opened, once it has proved nothing and been answered.
    pub async fn link(&mut self) -> Link {
        tokio::time::timeout(WATCHDOG, self.accepted.recv())
            .await
            .expect("a view connected within the watchdog")
            .expect("the worker is still listening")
    }

    /// The next connection a view opened, or the end of the command that was to open it, whichever
    /// comes first; `Reached::Call` is never the end given.
    pub async fn reached_by(
        &mut self,
        asked: &mut tokio::task::JoinHandle<Result<serde_json::Value, serde_json::Value>>,
    ) -> Result<Link, Reached> {
        tokio::select! {
            link = self.accepted.recv() => Ok(link.expect("the worker is still listening")),
            answer = &mut *asked => {
                Err(Reached::Answered(answer.expect("the command's thread finished")))
            }
            () = tokio::time::sleep(WATCHDOG) => Err(Reached::Silent),
        }
    }

    /// Whether a view has connected since the last one the test took.
    pub fn connected(&mut self) -> bool {
        !self.accepted.is_empty()
    }

    /// Waits until the worker holds a view's connection before its attach.
    pub async fn holding(&mut self) {
        tokio::time::timeout(WATCHDOG, self.holding.recv())
            .await
            .expect("a view connected within the watchdog")
            .expect("the worker is still listening");
    }

    /// Waits until a view closed a connection the worker was holding before its attach.
    pub async fn abandoned(&mut self) {
        tokio::time::timeout(WATCHDOG, self.abandoned.recv())
            .await
            .expect("the view closed the held connection within the watchdog")
            .expect("the worker is still listening");
    }
}

/// One view's connection to the scripted worker.
pub struct Link {
    reader: FrameReader,
    writer: FrameWriter,
    /// The sequence of the next notification on the output stream.
    sequence: u64,
    session_id: SessionId,
    /// The identity the worker gave this connection when it answered the opening exchange.
    connection_id: ConnectionId,
    /// The call that arrived on a control daemon's link before the link was handed over.
    pending: Option<Call>,
    /// What a control daemon's link is answered when it reads the session, which it does on every
    /// link it opens, whether for the host's own read or to adopt the worker.
    reads: Option<kr_protocol::session::SessionReadResult>,
}

/// How a call reached the worker: as a plain request, or as a mutation with an action identifier.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CallKind {
    Request,
    Mutation,
}

/// One call a view made: a read or a mutation, with what it asked.
#[derive(Debug)]
pub struct Call {
    pub request_id: RequestId,
    pub method: String,
    pub params: ParamsValue,
    pub kind: CallKind,
    /// What a mutation's envelope says it acts on; a read carries none.
    pub target: Option<kr_protocol::envelope::ActionTarget>,
    /// The identifier a mutation goes out under; a read carries none.
    pub action_id: Option<kr_protocol::ids::ActionId>,
    /// The preconditions a mutation carries, which name an uncertain earlier send when it quotes
    /// one; a read carries none.
    pub expected: Option<ParamsValue>,
    /// The deadline, on the machine's boot clock, that the control daemon forwarded the mutation
    /// under: zero for the probe that holds no lifetime. A call made directly, and a read, carry
    /// none.
    pub deadline_boot_ms: Option<u64>,
}

/// What the worker meets after the page made a call and before the worker is asked for anything.
#[derive(Debug)]
pub enum Reached {
    /// The call arrived.
    Call(Box<Call>),
    /// The page's command ended first, so nothing reached the worker.
    Answered(Result<serde_json::Value, serde_json::Value>),
    /// Neither happened within the watchdog.
    Silent,
}

impl Call {
    /// The call's parameters as `T`.
    pub fn params<T: kr_protocol::wire::WireMessage>(&self) -> T {
        self.params
            .to_typed()
            .unwrap_or_else(|error| panic!("{}'s parameters: {error:?}", self.method))
    }
}

/// The bytes an `input.write` carries. The view writes nothing else.
pub fn written(asked: &kr_protocol::input::InputWriteParams) -> &[u8] {
    match &asked.input {
        kr_protocol::input::InputContent::Bytes { bytes } => bytes.as_slice(),
        kr_protocol::input::InputContent::ConsoleKeys { .. } => {
            panic!("the view wrote console keys")
        }
    }
}

/// The session as its worker answers the control daemon's read of it.
fn session_read_of(descriptor: &WorkerDescriptor) -> kr_protocol::session::SessionReadResult {
    kr_protocol::session::SessionReadResult {
        session: kr_protocol::session::SessionSummary {
            session_id: descriptor.session_id,
            session_epoch: descriptor.session_epoch,
            environment_id: descriptor.environment_id,
            display_number: descriptor.display_number,
            state: kr_protocol::session::SessionState::Live,
            shell_mode: kr_protocol::session::ShellMode::Managed,
            shell_path: "/bin/zsh".to_owned(),
            cwd: "/tmp".to_owned(),
            worker_profile: WorkerProfile::HeadlessUser,
            desktop: kr_protocol::identity::DesktopBinding::none(),
            created_at_ms: TimestampMs::new(1),
            dimensions: Dimensions::new(80, 24),
            attachment_count: U64::ZERO,
            application_state: Nullable::null(),
            root_process: Nullable::null(),
            closure: Nullable::null(),
            environment_sources: None,
            root: None,
            application: None,
        },
        endpoint: Nullable::null(),
        launch_profile: Nullable::null(),
        last_command_block: Nullable::null(),
        outstanding_launches: Nullable::null(),
        metrics: None,
        held: false,
    }
}

/// The call a frame carries: a read, a mutation, or a mutation the control daemon forwarded with
/// the caller's envelope as it arrived. Any other frame is given back.
fn call_of(frame: ControlFrame) -> Result<Call, Box<ControlFrame>> {
    match frame {
        ControlFrame::Request(request) => Ok(Call {
            request_id: request.request_id,
            method: request.method.to_string(),
            params: request.params,
            kind: CallKind::Request,
            target: None,
            action_id: None,
            expected: None,
            deadline_boot_ms: None,
        }),
        ControlFrame::Mutation(mutation) => Ok(Call {
            request_id: mutation.request_id,
            method: mutation.method.to_string(),
            params: mutation.params,
            kind: CallKind::Mutation,
            target: Some(mutation.target),
            action_id: Some(mutation.action_id),
            expected: Some(mutation.expected),
            deadline_boot_ms: None,
        }),
        ControlFrame::Forwarded(forwarded) => {
            let forwarded = *forwarded;
            let mutation = forwarded.mutation;
            Ok(Call {
                request_id: mutation.request_id,
                method: mutation.method.to_string(),
                params: mutation.params,
                kind: CallKind::Mutation,
                target: Some(mutation.target),
                action_id: Some(mutation.action_id),
                expected: Some(mutation.expected),
                deadline_boot_ms: Some(forwarded.accepted_deadline_boot_ms.get()),
            })
        }
        other => Err(Box::new(other)),
    }
}

// These dedicated background connections have no source in the scripted
// worker. Give the daemon a correlated refusal and leave the test's calls alone.
pub(super) fn background_refusal(
    role: Option<ControllerConnectionRole>,
    frame: &ControlFrame,
) -> Option<ControlFrame> {
    let request_id = match (role?, frame) {
        (ControllerConnectionRole::Attention, ControlFrame::AttentionSources(request)) => {
            request.request_id
        }
        (ControllerConnectionRole::Descriptions, ControlFrame::DescriptionFacts(request)) => {
            request.request_id
        }
        _ => return None,
    };
    Some(ControlFrame::Response(Response {
        request_id,
        outcome: Outcome::Error(ProtocolError::new(
            ErrorCode::UnsupportedCapability,
            "The scripted worker does not serve this source.",
        )),
    }))
}

impl Link {
    // A source connection can never become a command connection.
    async fn serve_source(
        &mut self,
        role: ControllerConnectionRole,
        fail: &std::sync::atomic::AtomicBool,
    ) -> Result<(), &'static str> {
        loop {
            let frame = match self.reader.read_message::<ControlFrame>().await {
                Ok(frame) => frame,
                Err(kr_ipc::IpcError::PeerClosed) => return Ok(()),
                Err(_) => return Err("source request read failed"),
            };
            let refusal =
                background_refusal(Some(role), &frame).ok_or("unexpected dedicated frame")?;
            let written = if fail.swap(false, Ordering::AcqRel) {
                Err(kr_ipc::IpcError::UnexpectedMessage(
                    "injected source failure",
                ))
            } else {
                self.writer.write_message(&refusal).await
            };
            match written {
                Ok(()) => {}
                Err(kr_ipc::IpcError::PeerClosed) => return Ok(()),
                Err(_) => return Err("source refusal write failed"),
            }
        }
    }

    /// The identity the worker gave this connection.
    pub fn connection_id(&self) -> ConnectionId {
        self.connection_id
    }

    /// The next call the view makes.
    pub async fn call(&mut self) -> Call {
        tokio::time::timeout(WATCHDOG, self.next_call())
            .await
            .expect("the view called within the watchdog")
    }

    /// The next call, which a control daemon's link may already hold.
    async fn next_call(&mut self) -> Call {
        self.try_next_call()
            .await
            .expect("the view's connection is open")
    }

    /// The next call, or nothing when the connection ends first. A statement of what the local
    /// owner may do and the packages admitted, which a control daemon makes to every worker it holds a
    /// link to, are answered as a worker answers them and are not calls.
    async fn try_next_call(&mut self) -> Option<Call> {
        if let Some(call) = self.pending.take() {
            return Some(call);
        }
        loop {
            let frame = self.reader.read_message::<ControlFrame>().await.ok()?;
            if let (ControlFrame::Request(request), Some(read)) = (&frame, &self.reads)
                && request.method == Method::SessionRead.into()
            {
                let answer = ControlFrame::Response(Response {
                    request_id: request.request_id,
                    outcome: Outcome::Ok(
                        ParamsValue::from_typed(read).expect("an answer the protocol encodes"),
                    ),
                });
                self.writer.write_message(&answer).await.ok()?;
                continue;
            }
            match frame {
                ControlFrame::LocalAccess(access) => {
                    self.writer
                        .write_message(&ControlFrame::LocalAccessAck(
                            kr_protocol::worker::LocalAccessAck {
                                sequence: access.sequence,
                            },
                        ))
                        .await
                        .ok()?;
                }
                // The control daemon hands a worker the packages it admits, every part in order, and
                // reads one report part back for each. This worker holds no package, so it
                // reports none.
                ControlFrame::PluginAdmissions(part) => {
                    self.writer
                        .write_message(&ControlFrame::PluginAdmissionsAck(Box::new(
                            kr_protocol::admission::PluginAdmissionsAck {
                                session_id: self.session_id,
                                frame: part.frame,
                                report_seq: U64::new(1),
                                part: part.part,
                                parts: part.parts,
                                bindings: Vec::new(),
                                refusals: Vec::new(),
                            },
                        )))
                        .await
                        .ok()?;
                }
                other => match call_of(other) {
                    Ok(call) => return Some(call),
                    Err(other) => panic!("the view sent {other:?} rather than a call"),
                },
            }
        }
    }

    /// The next call, or the end of the command that was to make it, whichever comes first.
    ///
    /// A command that is refused before it sends anything ends without a call, and the caller is
    /// told so and decides what that means, where waiting for the call alone would end in a panic
    /// of this support's own.
    pub async fn reached_by(
        &mut self,
        asked: &mut tokio::task::JoinHandle<Result<serde_json::Value, serde_json::Value>>,
    ) -> Reached {
        tokio::select! {
            call = self.next_call() => Reached::Call(Box::new(call)),
            answer = &mut *asked => {
                Reached::Answered(answer.expect("the command's thread finished"))
            }
            () = tokio::time::sleep(WATCHDOG) => Reached::Silent,
        }
    }

    /// The next call, which has to be `method`.
    pub async fn expect(&mut self, method: Method) -> Call {
        let call = self.call().await;
        assert_eq!(call.method, method.to_string(), "the view's next call");
        call
    }

    /// Whether the view sends nothing more within `quiet`.
    pub async fn quiet_for(&mut self, quiet: Duration) -> bool {
        tokio::time::timeout(quiet, self.reader.read_message::<ControlFrame>())
            .await
            .is_err()
    }

    /// Waits for the view to close its connection, reading anything it still sends.
    pub async fn closed(&mut self) -> Vec<Call> {
        let mut sent = Vec::new();
        let ended = tokio::time::timeout(WATCHDOG, async {
            loop {
                match self.reader.read_message::<ControlFrame>().await {
                    Ok(ControlFrame::Request(request)) => sent.push(Call {
                        request_id: request.request_id,
                        method: request.method.to_string(),
                        params: request.params,
                        kind: CallKind::Request,
                        target: None,
                        action_id: None,
                        expected: None,
                        deadline_boot_ms: None,
                    }),
                    Ok(ControlFrame::Mutation(mutation)) => sent.push(Call {
                        request_id: mutation.request_id,
                        method: mutation.method.to_string(),
                        params: mutation.params,
                        kind: CallKind::Mutation,
                        target: Some(mutation.target),
                        action_id: Some(mutation.action_id),
                        expected: Some(mutation.expected),
                        deadline_boot_ms: None,
                    }),
                    Ok(_) => {}
                    Err(_) => return,
                }
            }
        })
        .await;
        assert!(
            ended.is_ok(),
            "the view closed its connection within the watchdog"
        );
        sent
    }

    /// Answers `call` with `value`.
    pub async fn answer<T: serde::Serialize>(&mut self, call: &Call, value: &T) {
        let payload = ParamsValue::from_typed(value).expect("an answer the protocol encodes");
        self.writer
            .write_message(&ControlFrame::Response(Response {
                request_id: call.request_id,
                outcome: Outcome::Ok(payload),
            }))
            .await
            .expect("the answer is written");
    }

    /// Refuses `call` with `message`.
    pub async fn refuse(&mut self, call: &Call, message: &str) {
        self.refuse_with(call, ErrorCode::InvalidArgument, message)
            .await;
    }

    /// Refuses `call` with the host's `code` and `message`.
    pub async fn refuse_with(&mut self, call: &Call, code: ErrorCode, message: &str) {
        self.writer
            .write_message(&ControlFrame::Response(Response {
                request_id: call.request_id,
                outcome: Outcome::Error(ProtocolError::new(code, message)),
            }))
            .await
            .expect("the refusal is written");
    }

    /// Pushes one event on the output stream, at the stream's next sequence.
    pub async fn push<T: serde::Serialize>(&mut self, event_type: &str, payload: &T) {
        let payload = ParamsValue::from_typed(payload).expect("a payload the protocol encodes");
        self.push_raw(event_type, payload).await;
    }

    /// Pushes one event whose payload is whatever `payload` is, decodable or not.
    pub async fn push_raw(&mut self, event_type: &str, payload: ParamsValue) {
        let sequence = self.sequence;
        self.sequence += 1;
        self.writer
            .write_message(&ControlFrame::Notification(Notification {
                stream_id: StreamId::new(OUTPUT_STREAM).expect("a literal stream name"),
                sequence: EventSequence::new(sequence),
                event_type: EventType::new(event_type).expect("a literal event type"),
                payload,
            }))
            .await
            .expect("the event is written");
    }

    /// Starts the stream again, as a new subscription's delivery does: the next event is at 0.
    pub fn restart_stream(&mut self) {
        self.sequence = 0;
    }

    /// Answers the attach and the subscription the way a worker does, and returns the attachment.
    pub async fn attach(&mut self) -> (AttachmentId, SessionAttachParams) {
        let call = self.expect(Method::SessionAttach).await;
        let asked: SessionAttachParams = call.params();
        let attachment_id = AttachmentId::new(kr_ipc::new_uuid());
        assert!(
            asked.dimensions.0.is_some(),
            "a terminal attachment names its size"
        );
        self.answer(
            &call,
            &SessionAttachResult {
                attachment: summary(attachment_id, &asked),
                geometry: GeometryState {
                    owner: Nullable::null(),
                    epoch: GeometryEpoch::new(1),
                    dimensions: Dimensions::new(80, 24),
                },
                output_cursor: U64::new(40),
            },
        )
        .await;
        let subscribe = self.expect(Method::EventsSubscribe).await;
        self.answer(&subscribe, &subscribed()).await;
        (attachment_id, asked)
    }
}

/// The summary a worker gives the attachment `asked` for, as the local owner: granted what it
/// asked for, and shown a viewport, since this worker has qualified no terminal to take its stream.
pub fn summary(attachment_id: AttachmentId, asked: &SessionAttachParams) -> AttachmentSummary {
    AttachmentSummary {
        attachment_id,
        ordinal: kr_protocol::ids::AttachmentOrdinal::new(2),
        mode: AttachMode::Terminal,
        claim_geometry: false,
        dimensions: asked.dimensions,
        presentation: Nullable::some(TerminalPresentationMode::Viewport),
        presentation_reason: Some(if asked.terminal_profile_id.0.is_some() {
            kr_protocol::attachment::PresentationReason::UnqualifiedTerminalProfile
        } else {
            kr_protocol::attachment::PresentationReason::NoTerminalProfile
        }),
        terminal_profile_id: asked.terminal_profile_id.clone(),
        granted: asked.requested.clone(),
        attached_at_ms: TimestampMs::new(1),
    }
}

/// A subscription's answer.
pub fn subscribed() -> EventsSubscribeResult {
    EventsSubscribeResult {
        stream_id: StreamId::new(OUTPUT_STREAM).expect("a literal stream name"),
        from_cursor: U64::new(40),
        oldest_retained_cursor: U64::new(0),
        gap: Nullable::null(),
        agent_resources: kr_protocol::projection::AgentResourceSnapshot {
            snapshot_id: U64::ZERO,
            stream_generation: U64::ZERO,
            cursor: U64::ZERO,
            resources: Vec::new(),
            continue_after: Nullable::null(),
        },
        agent_instances: kr_protocol::projection::AgentInstanceList {
            sequence: U64::ZERO,
            instances: Vec::new(),
        },
    }
}

/// One row of plain text.
pub fn row(id: u64, text: &str) -> ProjectedRow {
    ProjectedRow {
        row: U64::new(id),
        soft_wrapped: false,
        truncated: false,
        runs: if text.is_empty() {
            Vec::new()
        } else {
            vec![CellRun {
                column: U64::ZERO,
                cells: U64::new(u64::try_from(text.chars().count()).unwrap_or_default()),
                text: text.to_owned(),
                rendition: CellRendition::PLAIN,
                hyperlink: Nullable::null(),
            }]
        },
    }
}

/// The window a view of `columns` by `rows` is shown on a session of that size, on the live screen.
pub fn viewport(top_row: u64, columns: u64, rows: u64) -> ProjectedViewport {
    ProjectedViewport {
        top_row: U64::new(top_row),
        screen_top_row: U64::new(top_row),
        rows: U64::new(rows),
        left_column: U64::ZERO,
        columns: U64::new(columns),
    }
}

/// The palette a session with the dark preset has.
pub fn palette() -> PaletteState {
    let colour = |red, green, blue| Rgb { red, green, blue };
    PaletteState {
        source: PaletteProvenance::DarkPreset,
        foreground: colour(0xdc, 0xdc, 0xda),
        background: colour(0x07, 0x12, 0x17),
        cursor: colour(0xdc, 0xdc, 0xda),
        pointer_foreground: colour(0xdc, 0xdc, 0xda),
        pointer_background: colour(0x07, 0x12, 0x17),
        selection_background: colour(0x31, 0x5e, 0x4a),
        selection_foreground: colour(0xff, 0xff, 0xff),
        overrides: Vec::new(),
    }
}

/// A reset, at `generation`, drawn for the view's window at `window_revision`: 0 until the window
/// first changes, and one more at each change the host makes to it.
pub fn reset(
    generation: u64,
    cursor: u64,
    reason: ProjectionResetReason,
    window_revision: u64,
) -> ProjectionReset {
    ProjectionReset {
        projection_generation: U64::new(generation),
        cursor: U64::new(cursor),
        reason,
        window_revision: U64::new(window_revision),
    }
}

/// A snapshot's header: a `columns` by `rows` session, the window at `top_row`, drawn for the
/// view's window at `window_revision`.
pub fn snapshot(
    generation: u64,
    cursor: u64,
    columns: u64,
    rows: u64,
    top_row: u64,
    window_revision: u64,
) -> ProjectionSnapshot {
    ProjectionSnapshot {
        projection_generation: U64::new(generation),
        output_cursor: U64::new(cursor),
        window_revision: U64::new(window_revision),
        active_buffer: ProjectedBuffer::Primary,
        dimensions: Dimensions::new(columns, rows),
        viewport: viewport(top_row, columns, rows),
        cursor: ProjectedCursor {
            column: U64::new(2),
            row: U64::ZERO,
            visible: true,
            style: U64::new(1),
            pending_wrap: false,
        },
        saved_cursors: Vec::new(),
        margins: MarginState {
            top: U64::ZERO,
            bottom: U64::new(rows.saturating_sub(1)),
            left: U64::ZERO,
            right: U64::new(columns.saturating_sub(1)),
        },
        rendition: CellRendition::PLAIN,
        tab_stops: Vec::new(),
        charsets: CharsetState {
            g0: "Ascii".to_owned(),
            g1: "Ascii".to_owned(),
            shift_out: false,
        },
        modes: Vec::new(),
        keypad_application: false,
        keyboard: ProjectedKeyboard {
            modify_other_keys: U64::ZERO,
            primary: KittyKeyboardState {
                flags: Nullable::null(),
                stack: Vec::new(),
            },
            alternate: KittyKeyboardState {
                flags: Nullable::null(),
                stack: Vec::new(),
            },
        },
        title: ProjectedTitle::default(),
        title_stack: Vec::new(),
        hyperlink: Nullable::null(),
        palette: palette(),
        oldest_retained_row: U64::ZERO,
        evicted: false,
        degraded: false,
    }
}

/// One page of a snapshot's rows.
pub fn page(
    generation: u64,
    cursor: u64,
    rows: Vec<ProjectedRow>,
    more: bool,
) -> ProjectionRowPage {
    ProjectionRowPage {
        projection_generation: U64::new(generation),
        output_cursor: U64::new(cursor),
        buffer: ProjectedBuffer::Primary,
        rows,
        oldest_retained_row: U64::ZERO,
        evicted: false,
        more,
    }
}

/// An update from `base` to `next` that rewrites `rows`, with the window at `top_row`.
pub fn delta(
    generation: u64,
    base: u64,
    next: u64,
    columns: u64,
    screen_rows: u64,
    top_row: u64,
    rows: Vec<ProjectedRow>,
) -> ProjectionDelta {
    ProjectionDelta {
        base_cursor: U64::new(base),
        next_cursor: U64::new(next),
        projection_generation: U64::new(generation),
        buffer: ProjectedBuffer::Primary,
        viewport: viewport(top_row, columns, screen_rows),
        rows,
        cursor: ProjectedCursor {
            column: U64::new(3),
            row: U64::ZERO,
            visible: true,
            style: U64::new(1),
            pending_wrap: false,
        },
        modes: Vec::new(),
        margins: Nullable::null(),
        rendition: Nullable::null(),
        tab_stops: Nullable::null(),
        charsets: Nullable::null(),
        hyperlinks: Vec::new(),
        hyperlink: Nullable::null(),
        title: Nullable::null(),
        title_stack: Nullable::null(),
        keyboard: Nullable::null(),
        palette: Nullable::null(),
        dimensions: Nullable::null(),
        saved_cursors: Nullable::null(),
        oldest_retained_row: U64::ZERO,
        evicted: false,
        degraded: false,
    }
}

/// A subscription's opening screen, drawn for the view's window at `window_revision`: its reset,
/// its header and one page of `rows`.
pub async fn screen(
    link: &mut Link,
    generation: u64,
    cursor: u64,
    rows: Vec<ProjectedRow>,
    window_revision: u64,
) {
    let height = u64::try_from(rows.len()).unwrap_or(1);
    link.push(
        kr_protocol::projection::PROJECTION_RESET_EVENT,
        &reset(
            generation,
            cursor,
            ProjectionResetReason::Attached,
            window_revision,
        ),
    )
    .await;
    link.push(
        kr_protocol::projection::PROJECTION_SNAPSHOT_EVENT,
        &snapshot(generation, cursor, 10, height, 0, window_revision),
    )
    .await;
    link.push(
        kr_protocol::projection::PROJECTION_ROWS_EVENT,
        &page(generation, cursor, rows, false),
    )
    .await;
}

/// A screen of a session with the view's window placed on it: what the host installs for a window
/// a report moved, or one the session's own change put somewhere.
#[derive(Clone, Copy, Debug)]
pub struct Frame {
    /// The projection's generation and the output cursor it stands at.
    pub generation: u64,
    pub cursor: u64,
    /// The revision of the view's window this screen is drawn for.
    pub revision: u64,
    /// The session's size.
    pub columns: u64,
    pub rows: u64,
    /// The window's size.
    pub window_columns: u64,
    pub window_rows: u64,
    /// The row the window starts at.
    pub top_row: u64,
    /// The live screen's first row.
    pub live_top: u64,
    /// The first column the window shows.
    pub column: u64,
    /// The oldest row the session still keeps.
    pub oldest: u64,
    /// Which buffer is showing.
    pub buffer: ProjectedBuffer,
    /// How the program reports the mouse.
    pub mouse: Mouse,
    /// How the program reads keys.
    pub keys: Keys,
    /// What the window's first row holds.
    pub first: FirstRow,
}

/// What the first row of a window holds: the letters every row has, other text, nothing, or a row
/// the host cut.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FirstRow {
    /// The letters of the alphabet across the session's width, as every other row.
    Letters,
    /// This text.
    Text(&'static str),
    /// No cells at all.
    Blank,
    /// The letters, marked as cut by the host.
    Cut,
}

/// How a program reads keys, as a screen says: the keyboard negotiation of each buffer, and the
/// modes that change what a key or a paste sends.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Keys {
    /// The `modifyOtherKeys` level.
    pub modify_other_keys: u64,
    /// The primary buffer's Kitty flags, while the protocol is in use there.
    pub primary: Option<u64>,
    /// The alternate buffer's.
    pub alternate: Option<u64>,
    /// DEC mode 1, application cursor keys.
    pub cursor_keys: bool,
    /// DEC mode 2004, bracketed paste.
    pub bracketed_paste: bool,
}

impl Keys {
    /// A program that negotiated nothing.
    pub fn ordinary() -> Self {
        Self::default()
    }

    /// A program in the primary buffer that set the Kitty protocol's `flags`.
    pub fn kitty(flags: u64) -> Self {
        Self {
            primary: Some(flags),
            ..Self::default()
        }
    }

    /// A program that set `modifyOtherKeys` at `level`.
    pub fn modify_other_keys(level: u64) -> Self {
        Self {
            modify_other_keys: level,
            ..Self::default()
        }
    }

    /// The keyboard negotiation, as a header or an update carries it.
    pub fn keyboard(&self) -> ProjectedKeyboard {
        let state = |flags: Option<u64>| KittyKeyboardState {
            flags: Nullable(flags.map(U64::new)),
            stack: Vec::new(),
        };
        ProjectedKeyboard {
            modify_other_keys: U64::new(self.modify_other_keys),
            primary: state(self.primary),
            alternate: state(self.alternate),
        }
    }

    /// The modes that go with it, and the alternate buffer's three when `alternate` is showing.
    pub fn modes(&self, alternate: bool) -> Vec<kr_protocol::projection::ProjectedMode> {
        let dec = |mode: u64, enabled: bool| kr_protocol::projection::ProjectedMode {
            kind: kr_protocol::projection::ProjectedModeKind::Dec,
            mode: U64::new(mode),
            enabled,
        };
        vec![
            dec(1, self.cursor_keys),
            dec(47, alternate),
            dec(1047, alternate),
            dec(1049, alternate),
            dec(2004, self.bracketed_paste),
        ]
    }

    /// The encoding the host reads off the canonical grid from this, with the alternate buffer
    /// showing or not: the showing buffer's Kitty flags when any is set, else `modifyOtherKeys`,
    /// else the ordinary encoding.
    pub fn negotiated(&self, alternate: bool) -> Negotiated {
        match if alternate {
            self.alternate
        } else {
            self.primary
        } {
            Some(flags) if flags != 0 => Negotiated::Kitty(u8::try_from(flags).unwrap_or(u8::MAX)),
            _ if self.modify_other_keys > 0 => {
                Negotiated::ModifyOtherKeys(u8::try_from(self.modify_other_keys).unwrap_or(u8::MAX))
            }
            _ => Negotiated::Ordinary,
        }
    }
}

/// The encoding a program reads, as the host reads it off the canonical grid.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Negotiated {
    /// The ordinary encoding.
    #[default]
    Ordinary,
    /// `modifyOtherKeys` at a level.
    ModifyOtherKeys(u8),
    /// The Kitty protocol with a set of flags.
    Kitty(u8),
}

impl Negotiated {
    /// Whether a view can hold the keys under it: what the host's keyboard table gives the view's
    /// profile, `modifyOtherKeys` up to level 2 and the Kitty protocol's disambiguation and event
    /// types.
    pub fn supplied(self) -> bool {
        match self {
            Self::Ordinary => true,
            Self::ModifyOtherKeys(level) => level <= 2,
            Self::Kitty(flags) => flags & !0b0000_0011 == 0,
        }
    }

    /// The host's words for it.
    pub fn describe(self) -> String {
        match self {
            Self::Ordinary => "the ordinary terminal encoding".to_owned(),
            Self::ModifyOtherKeys(level) => format!("modifyOtherKeys level {level}"),
            Self::Kitty(flags) => format!("the Kitty keyboard protocol with flags {flags}"),
        }
    }
}

/// How a program reports the mouse, as the DEC modes it has set say.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mouse {
    /// It does not: none of 1000, 1002 and 1003 is set.
    Off,
    /// Presses and the wheel (1000) in the SGR encoding (1006).
    Sgr,
    /// Presses and the wheel (1000) in the original report.
    Original,
    /// Presses and the wheel (1000) in the UTF-8 encoding (1005), which no client here writes.
    Utf8,
}

/// The modes `mouse` sets and clears, as a header lists every tracked mode and an update lists
/// those that changed.
pub fn mouse_modes(mouse: Mouse) -> Vec<kr_protocol::projection::ProjectedMode> {
    let dec = |mode: u64, enabled: bool| kr_protocol::projection::ProjectedMode {
        kind: kr_protocol::projection::ProjectedModeKind::Dec,
        mode: U64::new(mode),
        enabled,
    };
    vec![
        dec(1000, mouse != Mouse::Off),
        dec(1002, false),
        dec(1003, false),
        dec(1005, mouse == Mouse::Utf8),
        dec(1006, mouse == Mouse::Sgr),
    ]
}

impl Frame {
    /// A window of `window` columns and rows on a session of `session`, at the live screen's first
    /// line and column, drawn for revision 0, with `history` rows kept above the live screen.
    pub fn live(session: (u64, u64), window: (u64, u64), history: u64) -> Self {
        Self {
            generation: 1,
            cursor: 40,
            revision: 0,
            columns: session.0,
            rows: session.1,
            window_columns: window.0.min(session.0),
            window_rows: window.1.min(session.1),
            top_row: history,
            live_top: history,
            column: 0,
            oldest: 0,
            buffer: ProjectedBuffer::Primary,
            mouse: Mouse::Off,
            keys: Keys::ordinary(),
            first: FirstRow::Letters,
        }
    }

    /// The same window, whose first row holds `first`.
    pub fn first_row(self, first: FirstRow) -> Self {
        Self { first, ..self }
    }

    /// The same window, of a program that reads keys as `keys` says.
    pub fn keys(self, keys: Keys) -> Self {
        Self { keys, ..self }
    }

    /// The same window, of a program that reports the mouse as `mouse` says.
    pub fn reporting(self, mouse: Mouse) -> Self {
        Self { mouse, ..self }
    }

    /// The same session, the window at line `line` of the live screen and column `column`.
    pub fn at(self, line: u64, column: u64) -> Self {
        Self {
            top_row: self.live_top + line,
            column,
            ..self
        }
    }

    /// The same session, the window starting at history row `row` and column `column`.
    pub fn in_history(self, row: u64, column: u64) -> Self {
        Self {
            top_row: row,
            column,
            ..self
        }
    }

    /// The same window, drawn for `revision`.
    pub fn revision(self, revision: u64) -> Self {
        Self { revision, ..self }
    }

    /// The window as the header and an update carry it.
    pub fn viewport(&self) -> ProjectedViewport {
        ProjectedViewport {
            top_row: U64::new(self.top_row),
            screen_top_row: U64::new(self.live_top),
            rows: U64::new(self.window_rows),
            left_column: U64::new(self.column),
            columns: U64::new(self.window_columns),
        }
    }

    /// The window's rows, each the letters of the alphabet across the session's width and named by
    /// its own row, so what a view draws says which rows and columns its window holds.
    pub fn rows(&self) -> Vec<ProjectedRow> {
        (self.top_row..self.top_row + self.window_rows)
            .map(|id| {
                let letters: String = (0..self.columns)
                    .map(|column| char::from(b'a' + u8::try_from(column % 26).unwrap_or(0)))
                    .collect();
                if id != self.top_row {
                    return row(id, &letters);
                }
                match self.first {
                    FirstRow::Letters => row(id, &letters),
                    FirstRow::Text(text) => row(id, text),
                    FirstRow::Blank => row(id, ""),
                    FirstRow::Cut => ProjectedRow {
                        truncated: true,
                        ..row(id, &letters)
                    },
                }
            })
            .collect()
    }
}

/// Pushes `frame` as a subscription or a reinstallation opens: its reset, its header and one page
/// of its window's rows.
pub async fn frame(link: &mut Link, frame: &Frame) {
    link.push(
        kr_protocol::projection::PROJECTION_RESET_EVENT,
        &reset(
            frame.generation,
            frame.cursor,
            ProjectionResetReason::Attached,
            frame.revision,
        ),
    )
    .await;
    let mut header = snapshot(
        frame.generation,
        frame.cursor,
        frame.columns,
        frame.rows,
        frame.top_row,
        frame.revision,
    );
    header.viewport = frame.viewport();
    header.active_buffer = frame.buffer;
    header.oldest_retained_row = U64::new(frame.oldest);
    header.modes = mouse_modes(frame.mouse);
    header
        .modes
        .extend(frame.keys.modes(frame.buffer == ProjectedBuffer::Alternate));
    header.keyboard = frame.keys.keyboard();
    link.push(kr_protocol::projection::PROJECTION_SNAPSHOT_EVENT, &header)
        .await;
    let mut rows = page(frame.generation, frame.cursor, frame.rows(), false);
    rows.buffer = frame.buffer;
    rows.oldest_retained_row = U64::new(frame.oldest);
    link.push(kr_protocol::projection::PROJECTION_ROWS_EVENT, &rows)
        .await;
}

/// An update from `base` to `next` that leaves `frame`'s window as it is and rewrites no row.
pub fn frame_delta(frame: &Frame, base: u64, next: u64) -> ProjectionDelta {
    let mut update = delta(
        frame.generation,
        base,
        next,
        1,
        1,
        frame.top_row,
        Vec::new(),
    );
    update.viewport = frame.viewport();
    update.buffer = frame.buffer;
    update.oldest_retained_row = U64::new(frame.oldest);
    update
}

/// An update from `base` to `next` that leaves `frame`'s window and rows as they are and changes how
/// the program reports the mouse to `mouse`.
pub fn mouse_delta(frame: &Frame, base: u64, next: u64, mouse: Mouse) -> ProjectionDelta {
    let mut update = frame_delta(frame, base, next);
    update.modes = mouse_modes(mouse);
    update
}

/// An update from `base` to `next` that leaves `frame`'s window and rows as they are and changes how
/// the program reads keys to `keys`.
pub fn keys_delta(frame: &Frame, base: u64, next: u64, keys: Keys) -> ProjectionDelta {
    let mut update = frame_delta(frame, base, next);
    update.modes = keys.modes(frame.buffer == ProjectedBuffer::Alternate);
    update.keyboard = Nullable::some(keys.keyboard());
    update
}

// ---- The input lease -------------------------------------------------------------------------

/// The session's input lease, kept the way the worker keeps it, answering a view's acquire, release
/// and write as the worker does: a takeover and a release each advance the epoch, a write is taken
/// only from the holder at the current epoch and only at the next number of its ordered stream, and
/// an acquire is refused while the program reads an encoding the view's profile is not given.
#[derive(Debug, Default)]
pub struct WorkerLease {
    pub epoch: u64,
    pub holder: Option<AttachmentId>,
    /// The connection the holder's attachment is on, which its input stream belongs to.
    pub connection: Option<ConnectionId>,
    /// The next number the holder's ordered input stream has to write.
    pub next: u64,
    /// The encoding the program reads, as the host reads it.
    pub negotiated: Negotiated,
    /// Every batch the worker took, in order: its epoch, its number and its bytes.
    pub written: Vec<(u64, u64, Vec<u8>)>,
}

impl WorkerLease {
    /// A lease whose epoch has already moved `epoch` times.
    pub fn at(epoch: u64) -> Self {
        Self {
            epoch,
            ..Self::default()
        }
    }

    fn state(&self) -> kr_protocol::input::InputLeaseState {
        kr_protocol::input::InputLeaseState {
            epoch: kr_protocol::ids::InputLeaseEpoch::new(self.epoch),
            holder: Nullable(self.holder),
            connection_id: Nullable(self.connection),
            next_sequence: kr_protocol::ids::InputSequence::new(self.next),
        }
    }

    /// Answers `call`, an acquire, a release or a write, as the worker does.
    pub async fn answer(&mut self, link: &mut Link, call: &Call) {
        if call.method == Method::InputAcquire.to_string() {
            assert_eq!(call.kind, CallKind::Mutation, "an acquire is a mutation");
            let asked: kr_protocol::input::InputAcquireParams = call.params();
            if let Some(expected) = asked.expected_epoch.0
                && expected.get() != self.epoch
            {
                link.refuse_with(call, ErrorCode::LeaseLost, "the lease has moved on")
                    .await;
                return;
            }
            if !self.negotiated.supplied() {
                let refusal = format!(
                    "the application reads {}, and this attachment offers modifyOtherKeys up to \
                     level 2 and the Kitty keyboard protocol with flags 3",
                    self.negotiated.describe()
                );
                link.refuse_with(call, ErrorCode::InputIncompatible, &refusal)
                    .await;
                return;
            }
            self.epoch += 1;
            self.holder = Some(asked.attachment_id);
            self.connection = Some(link.connection_id());
            self.next = 0;
            let answer = kr_protocol::input::InputAcquireResult {
                lease: self.state(),
                discarded_bytes: U64::ZERO,
                closed_open_paste: false,
            };
            link.answer(call, &answer).await;
        } else if call.method == Method::InputRelease.to_string() {
            assert_eq!(call.kind, CallKind::Mutation, "a release is a mutation");
            let asked: kr_protocol::input::InputReleaseParams = call.params();
            if self.holder != Some(asked.attachment_id) || asked.epoch.get() != self.epoch {
                link.refuse_with(
                    call,
                    ErrorCode::LeaseLost,
                    "this attachment does not hold it",
                )
                .await;
                return;
            }
            self.epoch += 1;
            self.holder = None;
            self.connection = None;
            self.next = 0;
            let answer = kr_protocol::input::InputLeaseResult {
                lease: self.state(),
                fenced_bytes: None,
                provenance: None,
            };
            link.answer(call, &answer).await;
        } else if call.method == Method::InputWrite.to_string() {
            assert_eq!(
                call.kind,
                CallKind::Request,
                "input is a request, not a mutation"
            );
            let asked: kr_protocol::input::InputWriteParams = call.params();
            if self.holder != Some(asked.attachment_id) || asked.epoch.get() != self.epoch {
                link.refuse_with(call, ErrorCode::LeaseLost, "the lease has moved on")
                    .await;
                return;
            }
            if asked.sequence.get() != self.next {
                link.refuse(
                    call,
                    &format!(
                        "input sequence {} does not follow {}",
                        asked.sequence.get(),
                        self.next
                    ),
                )
                .await;
                return;
            }
            self.next += 1;
            let bytes = written(&asked).to_vec();
            let forwarded = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
            self.written.push((self.epoch, asked.sequence.get(), bytes));
            let answer = kr_protocol::input::InputWriteResult {
                sequence: asked.sequence,
                forwarded_bytes: U64::new(forwarded),
                held_prefix_bytes: U64::ZERO,
                provenance: Some(kr_protocol::broker::ActionProvenance::TerminalInput),
            };
            link.answer(call, &answer).await;
        } else {
            panic!("{} is not a call of the input lease", call.method);
        }
    }

    /// Refuses the write `call` with the host's `code`, as the worker does for a refusal it decides
    /// before the stream takes the write's number (`consumes` false) or after (`consumes` true).
    pub async fn refuse_write(
        &mut self,
        link: &mut Link,
        call: &Call,
        code: ErrorCode,
        message: &str,
        consumes: bool,
    ) {
        assert_eq!(call.method, Method::InputWrite.to_string());
        if consumes {
            self.next += 1;
        }
        link.refuse_with(call, code, message).await;
    }

    /// Another attachment takes the lease over, as a takeover does.
    pub fn taken_over(&mut self) {
        self.epoch += 1;
        self.holder = Some(AttachmentId::new(kr_ipc::new_uuid()));
        self.connection = Some(ConnectionId::new(kr_ipc::new_uuid()));
        self.next = 0;
    }

    /// The program negotiates `negotiated`: a lease the view's profile cannot serve under it ends,
    /// as the host's re-evaluation ends it on the change.
    pub fn negotiate(&mut self, negotiated: Negotiated) {
        self.negotiated = negotiated;
        if !negotiated.supplied() && self.holder.take().is_some() {
            self.epoch += 1;
            self.connection = None;
            self.next = 0;
        }
    }

    /// A detach, which releases a lease its attachment holds.
    pub fn detached(&mut self, attachment_id: AttachmentId) {
        if self.holder == Some(attachment_id) {
            self.epoch += 1;
            self.holder = None;
            self.next = 0;
        }
    }
}
