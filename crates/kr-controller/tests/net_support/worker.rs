//! A worker in this process, on a host tree a daemon of it adopts.
//!
//! The worker is the product's own: a session service over a real terminal, its question ledger,
//! its broker and its admission of every caller, serving a real local endpoint with its journal and
//! its spool. It is recorded the way a daemon records a worker it adopts, a registry row and a
//! published descriptor, so a daemon started afterwards reaches it at its start. A suite that needs
//! an agent registers one on the worker's broker with a transport of its own, which is the only
//! thing a test supplies in place of an upstream.

use std::mem::ManuallyDrop;
use std::sync::Arc;
use std::time::{Duration, Instant};

use kr_controller::registry::{LaunchPhase, Registry, WorkerRecord};
use kr_controller::service::Clocks;
use kr_crypto::keys::DeviceKeys;
use kr_crypto::store::open_store_in;
use kr_ipc::endpoint::Listener;
use kr_ipc::verify::{ControllerIdentity, WorkerIdentity};
use kr_protocol::broker::{
    ActionProvenance, BrokerGrant, BrokerGrants, InstanceCapabilityIdentity,
    InstanceCapabilityRecord, InstanceCapabilityState, InstanceEvidenceSource,
    InstanceInvalidation, IntegrationMode,
};
use kr_protocol::envelope::ActionTarget;
use kr_protocol::hello::PROTOCOL_VERSION;
use kr_protocol::identity::{
    DesktopBinding, ProcessStartIdentity, ProcessStartSource, WorkerProfile,
};
use kr_protocol::ids::{
    AgentBindingRevision, ApplicationInstanceId, AuthorityRevision, BrokerBindingId, BuildId,
    CapabilityId, CapabilityRevision, ConnectionId, ControllerGeneration, EnvironmentId,
    InputLeaseEpoch, PluginId, PublisherId, SessionEpoch, SessionId, UpstreamRequestId,
};
use kr_protocol::method::Method;
use kr_protocol::question::{Question, QuestionCreateParams, QuestionKind};
use kr_protocol::root::PromptGeneration;
use kr_protocol::scalars::{Digest256, DurationMs, Nullable, TimestampMs, Uuid};
use kr_protocol::session::{ClosureReason, Dimensions, DisplayNumber, SessionState, ShellMode};
use kr_protocol::worker::WorkerDescriptor;
use kr_shell_integration::contract::events::{BridgeEvent, HooksActivated};
use kr_shell_integration::contract::fence::LeaseView;
use kr_shell_integration::contract::qualification::ShellKind;
use kr_shell_integration::contract::transport::{HandshakeOutcome, WorkerExpectation};
use kr_shell_integration::host::endpoint::HostEndpoint;
use kr_shell_integration::host::scripted::{
    ReaderNumbers, ReferenceShell, ScriptedBridge, ScriptedReader, qualified_hello,
};
use kr_worker::action::time::TimeSources;
use kr_worker::broker::{
    BrokerError, BrokerTransport, Credential, ManagedProcess, PendingTransmission, TransportHandle,
    UpstreamBody, UpstreamDispatch, UpstreamOutcome, UpstreamRequest,
};
use kr_worker::fence::FenceDriver;
use kr_worker::runtime::SessionRuntime;
use kr_worker::service::{ServiceBinding, WorkerService};
use kr_worker::session::{Session, SessionConfig};

use super::Host;

fn build() -> BuildId {
    BuildId::new("kr-test/0").expect("a build identifier")
}

fn now() -> TimestampMs {
    kr_ipc::now_ms()
}

/// A worker's dispatch boundary, held until it is released ([`Worker::hold_the_dispatch_boundary`]).
pub struct HeldBoundary {
    release: Option<std::sync::mpsc::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl HeldBoundary {
    /// Lets the boundary go.
    pub fn release(mut self) {
        drop(self.release.take());
        if let Some(thread) = self.thread.take() {
            thread.join().expect("the holding thread finishes");
        }
    }
}

/// Serves the bridge endpoint of a managed session and connects the reference reader to it as the
/// root shell, which is this process, with its hooks live.
fn managed_reader(
    runtime: Arc<SessionRuntime>,
    host_endpoint: HostEndpoint,
    session_id: SessionId,
    process: ProcessStartIdentity,
    numbers: ReaderNumbers,
) -> (
    impl Future<Output = ScriptedReader>,
    tokio::task::JoinHandle<()>,
) {
    let address = host_endpoint.address().clone();
    let secret = host_endpoint.secret().clone();
    let server = kr_worker::fence::bridge::BridgeServer::new(
        runtime,
        host_endpoint,
        WorkerExpectation {
            session_id,
            root_process: process.clone(),
            supported_editor_abis: vec!["zle-5.9".to_owned()],
            supported_integration_versions: vec!["1".to_owned()],
            launched_package: None,
            already_registered: false,
            gesture: kr_shell_integration::contract::events::EofGesture::default(),
        },
    );
    let task = tokio::spawn(server.serve());
    // The test end of the bridge connects on its caller's reactor.
    let connect = async move {
        let declared = ReferenceShell::new(ShellKind::Zsh, "/bin/cat", "5.9", "zle-5.9");
        let hello = qualified_hello(&declared, session_id, &address, process.clone(), &secret)
            .expect("a hello");
        let (mut bridge, outcome) =
            tokio::time::timeout(super::LONG_WAIT, ScriptedBridge::connect(&address, &hello))
                .await
                .expect("the worker accepted a connection")
                .expect("connects");
        assert!(
            matches!(outcome, HandshakeOutcome::Accepted(_)),
            "a qualified root shell registers: {outcome:?}"
        );
        bridge
            .send_event(BridgeEvent::HooksActivated(HooksActivated {
                session_id,
                prompt_generation: PromptGeneration::new(1),
                modules: Vec::new(),
            }))
            .await
            .expect("reports");
        ScriptedReader::new(bridge, session_id, process, numbers)
    };
    (connect, task)
}

/// A worker for one session, in this process, on an environment tree a daemon of it serves.
pub struct Worker {
    pub service: Arc<WorkerService>,
    pub session_id: SessionId,
    endpoint: kr_ipc::paths::Endpoint,
    secrets_dir: std::path::PathBuf,
    environment_id: EnvironmentId,
    _runtime: Arc<SessionRuntime>,
    /// The reference reader of a managed session ([`Self::start_managed`]); none for a session
    /// with no reader.
    reader: Option<tokio::sync::Mutex<ScriptedReader>>,
    owner: Owner,
}

type Completion = Result<(), String>;

// Install the guard before waiting for publication or a managed reader. Even a cancelled
// start has a worker to observe. Dropping the caller must never wait for a lock it holds.
struct Owner(Option<Pending>);

struct Stop {
    deadline: Instant,
    force: bool,
}

struct Pending {
    end: tokio::sync::oneshot::Sender<Stop>,
    force: bool,
    worker: Stopping,
}

struct Stopping {
    thread: std::thread::JoinHandle<Completion>,
    session: SessionId,
    directory: ManuallyDrop<Arc<kr_ipc::testing::PrivateTempDir>>,
}

impl Pending {
    fn stop(self, deadline: Instant) -> Stopping {
        // If the receiver has gone, the join reports why the owner exited.
        let _ = self.end.send(Stop {
            deadline,
            force: self.force,
        });
        self.worker
    }
}

impl Stopping {
    fn join(self, deadline: Instant) -> Completion {
        let session = self.session;
        let path = self.directory.path().to_owned();
        self.wait(deadline)
            .map_err(|error| format!("worker {session} at {}: {error}", path.display()))
    }

    fn wait(self, deadline: Instant) -> Completion {
        while !self.thread.is_finished() {
            if Instant::now() >= deadline {
                return Err("worker shutdown deadline expired".to_owned());
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        self.thread.join().map_err(|_| "worker owner panicked")??;
        if Instant::now() >= deadline {
            return Err("worker did not stop before its deadline".to_owned());
        }
        drop(ManuallyDrop::into_inner(self.directory));
        Ok(())
    }
}

impl Drop for Owner {
    fn drop(&mut self) {
        use std::io::Write as _;

        if let Some(owner) = self.0.take() {
            let deadline = Instant::now() + super::LONG_WAIT;
            let stopping = owner.stop(deadline);
            let session = stopping.session;
            let observer = std::thread::Builder::new().spawn(move || {
                if let Err(error) = stopping.join(deadline) {
                    let _ = writeln!(
                        std::io::stderr(),
                        "implicit test worker shutdown failed: {error}"
                    );
                }
            });
            if let Err(error) = observer {
                let _ = writeln!(
                    std::io::stderr(),
                    "cannot observe worker {session}: {error}"
                );
            }
        }
    }
}

async fn cancel<T: std::fmt::Debug>(task: tokio::task::JoinHandle<T>, name: &str) -> Completion {
    let ended = task.is_finished();
    task.abort();
    match task.await {
        Err(error) if !ended && error.is_cancelled() => Ok(()),
        Err(error) => Err(format!("{name} failed: {error}")),
        Ok(result) => Err(format!("{name} ended before cancellation: {result:?}")),
    }
}

fn close_session(runtime: &Arc<SessionRuntime>, stop: Stop) -> Completion {
    let deadline = stop.deadline;
    let mut session = runtime
        .session_within(deadline.saturating_duration_since(Instant::now()))
        .ok_or("worker session lock timed out")?;
    if stop.force {
        // A lost close in the hung-store fixture leaves a shell that ignores graceful signals.
        let _ = session.force_close();
    }
    let (_, gate) = runtime.close_locked(&mut session, ClosureReason::CloseRequested);
    drop(session);
    gate.release();
    // Another request may own the gate until it has delivered the acceptance.
    while Instant::now() < deadline {
        if let Some(mut session) = runtime.try_session()
            && session.closure().is_some()
        {
            return session
                .root_has_ended()
                .then_some(())
                .ok_or_else(|| "worker root still running".to_owned());
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    Err("worker session drain timed out".to_owned())
}

async fn drain(
    runtime: &Arc<SessionRuntime>,
    serving: tokio::task::JoinHandle<kr_worker::Result<()>>,
    bridge: Option<tokio::task::JoinHandle<()>>,
    stop: Stop,
) -> Completion {
    let deadline = stop.deadline;
    let mut result = close_session(runtime, stop);
    if let Some(task) = bridge {
        result = result.and(cancel(task, "worker bridge").await);
    }
    if result.is_ok() {
        let left = deadline.saturating_duration_since(Instant::now());
        if !runtime
            .closure_delivered(left.min(kr_worker::runtime::CLOSURE_NOTICE_TIMEOUT))
            .await
        {
            result = Err("worker closure delivery timed out".to_owned());
        }
    }
    result = result.and(cancel(serving, "worker listener").await);
    if !runtime.stop_tasks_for_tests(deadline) {
        return Err("worker session tasks did not stop".to_owned());
    }
    result
}

// The private runtime is already gone. Receipt reads and the ownership writer use OS threads.
fn finish_writes(
    runtime: &SessionRuntime,
    service: &WorkerService,
    deadline: Instant,
) -> Completion {
    while service.receipt_threads_alive() != 0 {
        if Instant::now() >= deadline {
            return Err("worker receipt readers did not stop".to_owned());
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let writer = runtime
        .session_within(deadline.saturating_duration_since(Instant::now()))
        .ok_or("worker final session lock timed out")?
        .take_owned_writer_for_tests();
    if writer.is_some_and(|writer| !writer.finish_for_tests()) {
        return Err("worker ownership writer failed".to_owned());
    }
    Ok(())
}

async fn stop_workers(workers: impl IntoIterator<Item = Worker>, deadline: Instant) -> Completion {
    let mut threads = Vec::new();
    for mut worker in workers {
        let owner = worker.owner.0.take().expect("worker owner");
        threads.push(owner.stop(deadline));
    }
    // A saturated blocking pool must not delay the observer or hold the caller open.
    let (done, observed) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .spawn(move || {
            let mut result = Ok(());
            for thread in threads {
                result = result.and(thread.join(deadline));
            }
            if let Err(Err(error)) = done.send(result) {
                use std::io::Write as _;
                let _ = writeln!(
                    std::io::stderr(),
                    "cancelled test worker shutdown failed: {error}"
                );
            }
        })
        .map_err(|error| format!("shutdown observer failed: {error}"))?;
    tokio::time::timeout_at(deadline.into(), observed)
        .await
        .map_err(|_| "worker shutdown deadline expired")?
        .map_err(|_| "worker shutdown observer ended early")?
}

/// What the reader of a managed worker reports: all different, so that a report that reads one
/// for another shows.
pub const MANAGED_NUMBERS: ReaderNumbers = ReaderNumbers {
    prompt_generation: 12,
    reader_revision: 1,
    entered_buffer_revision: 1,
    buffer_revision: 3,
    cwd_revision: 5,
};

impl Worker {
    /// Force the stubborn shell on the owner thread if the case loses its close.
    pub fn force_on_stop(&mut self) {
        self.owner.0.as_mut().expect("worker owner").force = true;
    }

    /// Starts a worker for one session and records it the way a daemon records one it adopts: a
    /// registry row and a published descriptor. A daemon started afterwards reaches it at its
    /// start. No daemon may be running on the tree while this runs.
    pub async fn start(tree: &kr_ipc::testing::TempHost, display: u64) -> Self {
        Self::start_as(tree, display, false, "exec cat").await
    }

    /// As [`Self::start_reserved`], for a session whose application is `script`, a POSIX shell
    /// script.
    pub async fn start_running(
        tree: &kr_ipc::testing::TempHost,
        display: u64,
        script: &str,
    ) -> Self {
        Self::start_as(tree, display, true, script).await
    }

    /// As [`Self::start_running`], for a session of `dimensions`.
    pub async fn start_running_sized(
        tree: &kr_ipc::testing::TempHost,
        display: u64,
        script: &str,
        dimensions: Dimensions,
    ) -> Self {
        Self::start_with(
            tree,
            display,
            true,
            script,
            TimeSources::system(),
            dimensions,
            None,
        )
        .await
    }

    /// As [`Self::start_running`], for a session that keeps no spool and retains only the last
    /// `window` bytes of its output. A device whose position falls behind them is behind the
    /// session's bounded history, which the spool a host keeps, at 128 MiB for one session, would
    /// take far more output to reach.
    pub async fn start_running_with_a_window(
        tree: &kr_ipc::testing::TempHost,
        display: u64,
        script: &str,
        window: usize,
    ) -> Self {
        Self::start_with(
            tree,
            display,
            true,
            script,
            TimeSources::system(),
            Dimensions::new(80, 24),
            Some(window),
        )
        .await
    }

    /// As [`Self::start`], for a session the registry also holds an open reservation of, as it does
    /// for every session a daemon creates. What a share or an offer of a session tells a device
    /// depends on that: a session with no reservation is not one the host can tell a device about.
    pub async fn start_reserved(tree: &kr_ipc::testing::TempHost, display: u64) -> Self {
        Self::start_as(tree, display, true, "exec cat").await
    }

    /// As [`Self::start_running`], for a worker whose time service keeps its clock, so that the
    /// time each part of its output is written at is recorded as proven. A host with no such
    /// service to read, as a runner may be, would record none of it as proven.
    pub async fn start_running_on_a_kept_clock(
        tree: &kr_ipc::testing::TempHost,
        display: u64,
        script: &str,
    ) -> Self {
        let kept = kr_worker::action::adapter::classify_unix(
            "macos",
            "ntp_adjtime(2)",
            kr_worker::action::adapter::UnixTimex {
                time_state: kr_worker::action::adapter::unix_model::TIME_OK,
                status: kr_worker::action::adapter::unix_model::STA_PLL,
                maxerror_us: 62_192,
                esterror_us: 500,
            },
            now(),
        );
        let time = TimeSources {
            adapter: Arc::new(kr_worker::action::adapter::RecordedTimeAdapter::new(kept)),
            ..TimeSources::system()
        };
        Self::start_with(
            tree,
            display,
            true,
            script,
            time,
            Dimensions::new(80, 24),
            None,
        )
        .await
    }

    async fn start_as(
        tree: &kr_ipc::testing::TempHost,
        display: u64,
        reserved: bool,
        script: &str,
    ) -> Self {
        Self::start_with(
            tree,
            display,
            reserved,
            script,
            TimeSources::system(),
            Dimensions::new(80, 24),
            None,
        )
        .await
    }

    /// As [`Self::start_reserved`], for a worker whose runtime reads the continuous clock that the
    /// case moves by hand. A question's deadline on that clock passes when the case moves it, and
    /// not before.
    pub async fn start_reserved_on_a_shared_clock(
        tree: &kr_ipc::testing::TempHost,
        display: u64,
        shared_clock: Arc<dyn kr_ipc::clock::SharedClock>,
    ) -> Self {
        Self::start_with_reader(
            tree,
            display,
            true,
            "exec cat",
            TimeSources::system(),
            Dimensions::new(80, 24),
            None,
            None,
            shared_clock,
        )
        .await
    }

    /// `window` is the size of a session that keeps no spool; `None` is the session every other
    /// constructor starts, with its spool and its 64 KiB window.
    async fn start_with(
        tree: &kr_ipc::testing::TempHost,
        display: u64,
        reserved: bool,
        script: &str,
        time: TimeSources,
        dimensions: Dimensions,
        window: Option<usize>,
    ) -> Self {
        Self::start_with_reader(
            tree,
            display,
            reserved,
            script,
            time,
            dimensions,
            window,
            None,
            Arc::new(kr_ipc::clock::SystemSharedClock),
        )
        .await
    }

    /// A reserved session in the registry whose shell is managed: its reader is the reference
    /// reader of `kr_shell_integration`, which has registered and whose hooks are live, with no
    /// prompt entered yet. The reader reports [`MANAGED_NUMBERS`]. `script` is the session's
    /// application, a POSIX shell script.
    pub async fn start_managed(
        tree: &kr_ipc::testing::TempHost,
        display: u64,
        script: &str,
    ) -> Self {
        Self::start_with_reader(
            tree,
            display,
            true,
            script,
            TimeSources::system(),
            Dimensions::new(80, 24),
            None,
            Some(MANAGED_NUMBERS),
            Arc::new(kr_ipc::clock::SystemSharedClock),
        )
        .await
    }

    /// How many `shell.launch` requests this worker has been sent, whatever it answered: the
    /// forwarding of a press, observed apart from what the reader was asked.
    pub fn launches_received(&self) -> usize {
        let launch = kr_protocol::method::MethodName::from(Method::ShellLaunch);
        self.service
            .received()
            .iter()
            .filter(|(name, _)| *name == launch)
            .count()
    }

    /// The managed session's reader, for a step a case drives. Panics for a session with none.
    pub async fn reader(&self) -> tokio::sync::MutexGuard<'_, ScriptedReader> {
        self.reader
            .as_ref()
            .expect("a managed worker has a reader")
            .lock()
            .await
    }

    /// As [`Self::start_with`], for a session whose shell is managed when `managed` is given, and
    /// on the continuous clock `shared_clock`, which the session's runtime reads.
    #[allow(clippy::too_many_arguments)]
    async fn start_with_reader(
        tree: &kr_ipc::testing::TempHost,
        display: u64,
        reserved: bool,
        script: &str,
        time: TimeSources,
        dimensions: Dimensions,
        window: Option<usize>,
        managed: Option<ReaderNumbers>,
        shared_clock: Arc<dyn kr_ipc::clock::SharedClock>,
    ) -> Self {
        let environment = tree.environment();
        let environment_id = tree.environment_id();
        let (session_id, display_number) = if reserved {
            let mut registry = Registry::open(environment.registry_database(), environment_id)
                .expect("the registry");
            let admitted = registry
                .reserve(
                    &kr_protocol::ids::ActorId::new("local:501").expect("an actor"),
                    kr_ipc::new_uuid(),
                    Digest256::from_bytes([0x5e; 32]),
                    &[0xa0],
                    now(),
                )
                .expect("the session is reserved");
            registry
                .set_phase(admitted.reservation.reservation_id, LaunchPhase::Live)
                .expect("the session is live");
            assert_eq!(
                admitted.reservation.display_number,
                DisplayNumber::new(display),
                "sessions are reserved in the order their workers start"
            );
            (
                admitted.reservation.session_id,
                admitted.reservation.display_number,
            )
        } else {
            (
                SessionId::new(kr_ipc::new_uuid()),
                DisplayNumber::new(display),
            )
        };
        let config = SessionConfig {
            session_id,
            session_epoch: SessionEpoch::V1,
            environment_id,
            display_number,
            shell: kr_worker::testing::posix_script(script),
            shell_mode: if managed.is_some() {
                ShellMode::Managed
            } else {
                ShellMode::NativeCompat
            },
            worker_profile: WorkerProfile::HeadlessUser,
            desktop: DesktopBinding::none(),
            dimensions,
            journal_path: Some(environment.journal_database(session_id)),
            spool_directory: match window {
                Some(_) => None,
                None => Some(environment.session_spool(session_id)),
            },
            worker_endpoint: None,
            send_queue_bytes: 1024 * 1024,
            resident_bytes: window.unwrap_or(64 * 1024),
            time,
            launch_profile: kr_protocol::session::LaunchProfile::default(),
        };
        Self::start_configured(tree, config, managed, shared_clock, |_| ())
            .await
            .0
    }

    /// Launches a session with the case's initial state before supervision starts.
    pub async fn start_configured<T: Send + 'static>(
        tree: &kr_ipc::testing::TempHost,
        config: SessionConfig,
        managed: Option<ReaderNumbers>,
        shared_clock: Arc<dyn kr_ipc::clock::SharedClock>,
        initialise: impl FnOnce(&mut Session) -> T + Send + 'static,
    ) -> (Self, T) {
        let environment = tree.environment();
        let environment_id = tree.environment_id();
        let session_id = config.session_id;
        let display_number = config.display_number;
        let boot = kr_ipc::identity::boot_identity().expect("a boot identity");
        let controller_key = {
            let store = open_store_in(&environment.secrets_dir()).expect("a secret store");
            *ControllerIdentity::open(store.store.as_ref(), environment_id, false)
                .expect("the daemon's identity")
                .public_key()
        };
        let process =
            kr_ipc::identity::current_process_start_identity().expect("a process identity");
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
        let journal_path = config.journal_path.clone().expect("a worker journal");
        if let Some(parent) = journal_path.parent() {
            std::fs::create_dir_all(parent).expect("the journal directory");
        }
        let endpoint = environment
            .worker_endpoint(display_number)
            .expect("an endpoint");
        let public_key = *identity.public_key();
        let binding = ServiceBinding {
            environment_id,
            boot_identity: boot.clone(),
            controller_public_key: controller_key,
            controller_generation: ControllerGeneration::new(1),
            journal_path: Some(journal_path),
            build_id: build(),
        };
        let paths = environment.clone();
        let address = endpoint.clone();
        let root = process.clone();
        let (publish, ready) = tokio::sync::oneshot::channel();
        let (end, stopping) = tokio::sync::oneshot::channel();
        // Only a successful join releases this reference. Keep it through observer cancellation,
        // startup failure, panic and any writer that runs beyond the common deadline.
        let directory = ManuallyDrop::new(tree.retain_root());
        let thread = std::thread::spawn(move || {
            let executor = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .expect("worker executor");
            let (runtime, service, listener, deadline, result) = executor.block_on(async move {
                let host_endpoint = managed.map(|_| {
                    HostEndpoint::open_for_session(
                        paths.runtime_root(),
                        paths.runtime_dir(),
                        session_id,
                    )
                    .expect("binds the bridge")
                });
                let mut session = Session::open(config).expect("opens the session");
                session.launch().expect("launches the shell");
                let initial = initialise(&mut session);
                if managed.is_some() {
                    // The machine reads a clock that only this test could move, and this test never moves
                    // it, so none of its deadlines passes because the test was slow to answer.
                    session.install_fence(FenceDriver::new(
                        session_id,
                        LeaseView::unheld(InputLeaseEpoch::new(0)),
                        Arc::new(kr_transport::clock::ManualClock::new()),
                    ));
                }
                let runtime = Arc::new(
                    SessionRuntime::start(session, shared_clock).expect("starts the runtime"),
                );

                let (reader, bridge_task) = match (managed, host_endpoint) {
                    (Some(numbers), Some(host_endpoint)) => {
                        let (reader, task) = managed_reader(
                            Arc::clone(&runtime),
                            host_endpoint,
                            session_id,
                            root,
                            numbers,
                        );
                        (Some(reader), Some(task))
                    }
                    _ => (None, None),
                };
                let listener = Listener::bind(&address).expect("binds the endpoint");
                let service = Arc::new(
                    WorkerService::new(Arc::clone(&runtime), identity, address, binding)
                        .expect("a worker service"),
                );
                let serving = tokio::spawn(Arc::clone(&service).serve(listener));
                let listener = serving.abort_handle();
                let _ = publish.send((Arc::clone(&runtime), Arc::clone(&service), reader, initial));
                let stop: Stop = stopping.await.expect("worker stop signal");
                let deadline = stop.deadline;
                let result = drain(&runtime, serving, bridge_task, stop).await;
                (runtime, service, listener, deadline, result)
            });
            // Only the owner thread waits for blocking tasks and detached server children.
            drop(executor);
            result?;
            if !listener.is_finished() {
                return Err("worker listener did not stop".to_owned());
            }
            finish_writes(&runtime, &service, deadline)
        });
        let owner = Owner(Some(Pending {
            end,
            force: false,
            worker: Stopping {
                thread,
                session: session_id,
                directory,
            },
        }));
        let (runtime, service, reader, initial) = ready.await.expect("worker owner started");
        let reader = match reader {
            Some(connect) => Some(tokio::sync::Mutex::new(connect.await)),
            None => None,
        };
        let mut registry =
            Registry::open(environment.registry_database(), environment_id).expect("the registry");
        registry
            .adopt_worker(
                &WorkerRecord {
                    session_id,
                    display_number,
                    public_key,
                    process_identity: process.clone(),
                    endpoint: endpoint.as_text(),
                    profile: WorkerProfile::HeadlessUser,
                    state: SessionState::Live,
                    acknowledged_revision: AuthorityRevision::new(0),
                },
                // A headless worker is bound to no desktop.
                Some(&kr_protocol::identity::DesktopBinding::none()),
            )
            .expect("the worker is recorded");
        drop(registry);
        kr_ipc::descriptor::publish(
            &environment,
            &WorkerDescriptor {
                session_id,
                session_epoch: SessionEpoch::V1,
                environment_id,
                display_number,
                boot_identity: boot,
                process_start_identity: process,
                protocol_version: PROTOCOL_VERSION,
                endpoint: endpoint.as_text(),
                worker_public_key: public_key,
                worker_profile: WorkerProfile::HeadlessUser,
                published_at_ms: now(),
            },
        )
        .expect("the worker's descriptor is published");
        (
            Self {
                service,
                session_id,
                endpoint,
                secrets_dir: environment.secrets_dir(),
                environment_id,
                _runtime: runtime,
                owner,
                reader,
            },
            initial,
        )
    }

    /// Begins a presentation of the daemon's generation at this worker on a connection that
    /// declared `role`, as one of the daemon's own readers does: signed with the daemon's key and
    /// carrying the generation the worker has accepted. The task ends once the worker has decided
    /// the presentation, which a held dispatch boundary delays, and gives the link back.
    pub fn begin_a_presentation_as(
        &self,
        role: kr_protocol::local::ControllerConnectionRole,
    ) -> tokio::task::JoinHandle<kr_ipc::client::BoundLink> {
        let generation = self
            .service
            .accepted_generation()
            .expect("the daemon presented a generation at its start");
        let identity = {
            let store = open_store_in(&self.secrets_dir).expect("a secret store");
            ControllerIdentity::open(store.store.as_ref(), self.environment_id, false)
                .expect("the daemon's identity")
        };
        let boot = kr_ipc::identity::boot_identity().expect("a boot identity");
        let endpoint = self.endpoint.clone();
        tokio::spawn(async move {
            let mut link = kr_ipc::client::BoundLink::connect(&endpoint, build())
                .await
                .expect("connects to the worker");
            link.send(&kr_protocol::envelope::ControlFrame::ControllerRole(role))
                .await
                .expect("declares its role");
            let _ = link.recv().await.expect("the role is acknowledged");
            link.present_generation(move |nonce| {
                identity
                    .generation_token(generation, &boot, nonce)
                    .map_err(kr_ipc::IpcError::from)
            })
            .await
            .expect("the presentation is decided");
            link
        })
    }

    /// The owner's own client on this worker's socket, as a terminal on this machine reaches it.
    pub async fn client(&self) -> kr_ipc::client::LocalClient {
        kr_ipc::client::LocalClient::connect(
            &self.endpoint,
            kr_protocol::local::LocalClientKind::Cli,
            build(),
        )
        .await
        .expect("connects to the worker")
    }

    /// Stops only this worker's server, bridge and session tasks.
    pub async fn stop(self) {
        stop_without_host([self]).await;
    }

    /// The session's runtime, for a suite that stops the journal's next commit.
    pub fn runtime(&self) -> &Arc<SessionRuntime> {
        &self._runtime
    }

    /// Makes a page of this worker's revocation evidence carry at most `names` names, so that a
    /// fence of a few actions spans pages. Each action a fence takes back is a durable commit of
    /// its own, so a fence of hundreds is as slow as the disk's durable write makes it.
    pub fn limit_evidence_page_for_tests(&self, names: usize) {
        self._runtime
            .session()
            .journal_mut()
            .expect("a journal")
            .limit_evidence_page_for_tests(names);
    }

    /// Accepts `count` intents from `actor` that the worker never dispatches, so that a fence for
    /// a revocation takes them back and names them.
    pub fn seed_undispatched_intents(&self, actor: &kr_protocol::ids::ActorId, count: usize) {
        let mut session = self._runtime.session();
        let journal = session.journal_mut().expect("a journal");
        for index in 0..count {
            let mut bytes = [0_u8; 16];
            bytes[..8].copy_from_slice(&(index as u64 + 1).to_be_bytes());
            let now_ms = now();
            journal
                .accept(&kr_worker::journal::Submission {
                    actor_id: actor.clone(),
                    action_id: kr_protocol::ids::ActionId::new(Uuid::from_bytes(bytes)),
                    method: Method::AgentApprovalRespond.into(),
                    method_version: kr_protocol::method::MethodVersion::V1,
                    payload_digest: Digest256::from_bytes(
                        [u8::try_from(index % 251).unwrap_or(0); 32],
                    ),
                    subject_digest: Digest256::from_bytes([0xa5; 32]),
                    intent: vec![0xa0],
                    accepted_deadline_ms: Some(TimestampMs::new(now_ms.get() + 120_000)),
                    now_ms,
                })
                .expect("an admitted intent");
        }
    }

    /// Takes the worker's dispatch boundary and holds it on a thread of its own until it is
    /// released: what an announcement of an authority revision meets while a mutation, a
    /// generation another link presents or a maintenance pass is inside it. The announcement is
    /// refused, not waited for.
    pub async fn hold_the_dispatch_boundary(&self) -> HeldBoundary {
        let (release, wait) = std::sync::mpsc::channel::<()>();
        let (held, confirmed) = tokio::sync::oneshot::channel::<()>();
        let service = Arc::clone(&self.service);
        let thread = std::thread::spawn(move || {
            let _boundary = service.hold_the_dispatch_boundary();
            let _ = held.send(());
            // Held until the test lets it go, or until the test ends without doing so.
            let _ = wait.recv();
        });
        confirmed
            .await
            .expect("the holder ended without holding the boundary");
        HeldBoundary {
            release: Some(release),
            thread: Some(thread),
        }
    }

    /// How many attachments the session holds now.
    pub fn attachments(&self) -> usize {
        self._runtime.session().attachments().len()
    }

    /// Detaches every attachment the session holds, as the session does for one it ends, so that
    /// each attachment's subscriber is told it was detached.
    pub fn detach_attachments(&self) {
        let mut session = self._runtime.session();
        for attachment in session.attachments() {
            session
                .detach(attachment.attachment_id, None)
                .expect("the attachment is held");
        }
    }

    /// The action target of this session.
    pub fn target(&self, environment_id: EnvironmentId) -> ActionTarget {
        ActionTarget {
            environment_id,
            session_id: Nullable::some(self.session_id),
            session_epoch: Nullable::some(SessionEpoch::V1),
            application_instance_id: Nullable::null(),
            agent_binding_revision: Nullable::null(),
        }
    }

    /// Asks a question from inside the session, as a verified source bound to it does.
    pub fn ask(&self, request: &str) -> Question {
        self.ask_with_context(request, "the release is tagged")
    }

    /// As [`Self::ask`], for a question that comes with `context` to decide it by.
    pub fn ask_with_context(&self, request: &str, context: &str) -> Question {
        self.ask_from(request, context, "/bin/agent", "an agent", None, None)
    }

    /// As [`Self::ask`], for a question asked by the program at `executable`, which gives itself
    /// the name `label`: the worker verifies the program, and nothing verifies the name.
    pub fn ask_as(&self, request: &str, executable: &str, label: &str) -> Question {
        self.ask_from(
            request,
            "the release is tagged",
            executable,
            label,
            None,
            None,
        )
    }

    /// As [`Self::ask`], for a question the ledger records as created at `utc_ms`.
    pub fn ask_at(&self, request: &str, utc_ms: u64) -> Question {
        self.ask_from(
            request,
            "the release is tagged",
            "/bin/agent",
            "an agent",
            Some(utc_ms),
            None,
        )
    }

    /// As [`Self::ask_with_context`], for a question that asks to expire `expiry` after it is
    /// created, which is the expiry the question's own parameter allows (at most a day).
    pub fn ask_expiring(
        &self,
        request: &str,
        context: &str,
        expiry: std::time::Duration,
    ) -> Question {
        let expiry = DurationMs::new(u64::try_from(expiry.as_millis()).expect("a short expiry"));
        self.ask_from(
            request,
            context,
            "/bin/agent",
            "an agent",
            None,
            Some(expiry),
        )
    }

    fn ask_from(
        &self,
        request: &str,
        context: &str,
        executable: &str,
        label: &str,
        utc_ms: Option<u64>,
        expiry: Option<DurationMs>,
    ) -> Question {
        self.service
            .questions()
            .create(
                &kr_worker::questions::VerifiedSource {
                    process: kr_ipc::identity::current_process_start_identity()
                        .expect("a process identity"),
                    executable: Some(executable.to_owned()),
                    session_member: true,
                    ancestry: true,
                    launch_channel: true,
                    connection_id: ConnectionId::new(kr_ipc::new_uuid()),
                },
                &QuestionCreateParams {
                    session_id: self.session_id,
                    request_id: request.to_owned(),
                    agent_name: Nullable::some(label.to_owned()),
                    context: context.to_owned(),
                    question: format!("Publish the release ({request})?"),
                    kind: QuestionKind::Confirm,
                    choices: Vec::new(),
                    requested_expiry_ms: expiry.map_or_else(Nullable::null, Nullable::some),
                    wait_ms: Nullable::null(),
                },
                kr_worker::questions::Now {
                    utc_ms: utc_ms.map_or_else(kr_ipc::now_ms, TimestampMs::new),
                    boot_ms: kr_ipc::clock::boot_elapsed_ms(),
                },
                kr_worker::testing::order_stamp(0),
            )
            .expect("a verified source asks")
            .0
            .question
    }

    /// What the worker's ledger holds of a question, whatever any caller was shown.
    pub fn held(&self, question: &Question) -> Question {
        self.service
            .questions()
            .question(question.question_id)
            .expect("the question is in the ledger")
    }
}

/// An upstream that records the prompts it is given and answers each as applied.
///
/// It is the one thing a suite supplies in place of an agent's own upstream: the broker admits,
/// records and dispatches the operation as it does in the product, and this transport is what it
/// hands the operation to.
#[derive(Debug, Default)]
pub struct Upstream {
    prompts: std::sync::Mutex<Vec<String>>,
}

impl Upstream {
    /// The text of every prompt the broker handed over, in order.
    pub fn prompts(&self) -> Vec<String> {
        self.prompts
            .lock()
            .expect("the record is not poisoned")
            .clone()
    }
}

impl UpstreamDispatch for Upstream {
    fn admit(&self, _request: &UpstreamRequest) -> Result<(), BrokerError> {
        Ok(())
    }

    fn submit(&self, request: &UpstreamRequest) -> Result<PendingTransmission, BrokerError> {
        if let UpstreamBody::Prompt { text, .. } = &request.body {
            self.prompts
                .lock()
                .expect("the record is not poisoned")
                .push(text.clone().unwrap_or_default());
        }
        Ok(PendingTransmission::settled(Ok(UpstreamOutcome {
            upstream_request_id: Some(UpstreamRequestId::new("upstream-1").expect("valid")),
            turn_id: request.turn_id.clone(),
            provenance: ActionProvenance::UpstreamTypedRpc,
        })))
    }
}

impl Worker {
    /// Registers an agent on this worker's broker, able to take a prompt, with `upstream` as the
    /// transport its operations leave on. The instance is the one the page finds in the session's
    /// snapshot.
    pub fn register_agent(&self, upstream: Arc<Upstream>) -> ApplicationInstanceId {
        self.register_agent_on(upstream)
    }

    /// As [`Self::register_agent`], with any upstream a test gives.
    pub fn register_agent_on(&self, upstream: Arc<dyn UpstreamDispatch>) -> ApplicationInstanceId {
        self.register_agent_numbered(2, upstream)
    }

    /// As [`Self::register_agent_on`], for the instance numbered `number`: a second agent on one
    /// session is registered under another number. Number 2 is the one the other helpers act on.
    pub fn register_agent_numbered(
        &self,
        number: u8,
        upstream: Arc<dyn UpstreamDispatch>,
    ) -> ApplicationInstanceId {
        let instance = ApplicationInstanceId::new(Uuid::from_bytes([number; 16]));
        let binding = number.wrapping_add(7);
        let broker = self.service.broker();
        let process = ProcessStartIdentity::new(
            41 + u64::from(number - 2),
            ProcessStartSource::MacosProcBsdInfo,
            900,
        );
        broker
            .register_instance(
                instance,
                IntegrationMode::Gateway,
                None,
                Some(ManagedProcess::new(
                    instance,
                    process.clone(),
                    TransportHandle {
                        transport: BrokerTransport::PrivateSocket,
                        application_instance_id: instance,
                        executable_digest: Digest256::from_bytes([3; 32]),
                        process,
                    },
                    Credential::from_bytes([binding; 32]),
                    TimestampMs::new(1),
                )),
            )
            .expect("the instance is registered");
        broker
            .bind_descriptor(
                BrokerBindingId::new(Uuid::from_bytes([binding; 16])),
                instance,
                PluginId::new("kalareach.codex").expect("valid"),
                PublisherId::new("kalareach").expect("valid"),
                Digest256::from_bytes([5; 32]),
                BrokerGrants::granted([BrokerGrant::UpstreamAction]),
                None,
                TimestampMs::new(1),
            )
            .expect("the binding is recorded");
        broker
            .record_capability(InstanceCapabilityRecord {
                capability_id: CapabilityId::new("agent.prompt").expect("valid"),
                capability_version: "1".to_owned(),
                application_instance_id: instance,
                identity: InstanceCapabilityIdentity::default(),
                revision: CapabilityRevision::new(1),
                state: InstanceCapabilityState::QualifiedAvailable,
                source: InstanceEvidenceSource::HostProbe,
                invalidated_by: [InstanceInvalidation::BindingChanged].into_iter().collect(),
                disabled_reason: Nullable::null(),
                observed_at: TimestampMs::new(1),
            })
            .expect("the capability is recorded");
        broker
            .bind_dispatch(instance, upstream)
            .expect("the transport is bound");
        // The session learns of the instance as a launch announces it, which is where a view
        // finds it.
        self._runtime
            .session()
            .announce_instance(kr_protocol::projection::AgentInstanceSummary {
                application_instance_id: instance,
                plugin_id: Nullable::null(),
                profile_id: Nullable::null(),
                mode: IntegrationMode::Gateway,
                bypass: Nullable::null(),
                started_at: TimestampMs::new(1),
                ended_at: Nullable::null(),
                refusal: Nullable::null(),
            });
        instance
    }

    /// Announces the agent registered under `number` as the package its binding names recognised it,
    /// as a launch announces it. The phone's composer offers a prompt only to an agent that a
    /// package is bound to, and the registration alone announces none.
    pub fn announce_agent_package_numbered(&self, number: u8) {
        let instance = ApplicationInstanceId::new(Uuid::from_bytes([number; 16]));
        self._runtime
            .session()
            .announce_instance(kr_protocol::projection::AgentInstanceSummary {
                application_instance_id: instance,
                plugin_id: Nullable::some(PluginId::new("kalareach.codex").expect("valid")),
                profile_id: Nullable::null(),
                mode: IntegrationMode::Gateway,
                bypass: Nullable::null(),
                started_at: TimestampMs::new(1),
                ended_at: Nullable::null(),
                refusal: Nullable::null(),
            });
    }

    /// Has the registered agent ask for one approval a decoder has given meaning to, with
    /// `upstream` as the transport an answer would leave on, and returns the pending resource it
    /// became.
    ///
    /// This is the native half of an approval: the qualified table, the authenticated connection,
    /// the transport that carries an answer out, and one request offering a single decision,
    /// `allow`. The upstream's own deadline for the request is `deadline`, where it states one.
    pub fn offer_approval(
        &self,
        instance: ApplicationInstanceId,
        upstream: Arc<dyn UpstreamDispatch>,
        deadline: Option<TimestampMs>,
    ) -> kr_protocol::ids::PendingResourceId {
        self.offer_approval_at(instance, upstream, deadline, TimestampMs::new(2))
    }

    /// As [`Self::offer_approval`], for a request the broker records at `recorded_at`, which is
    /// the moment a grant's history bound is checked a pending approval against.
    pub fn offer_approval_at(
        &self,
        instance: ApplicationInstanceId,
        upstream: Arc<dyn UpstreamDispatch>,
        deadline: Option<TimestampMs>,
        recorded_at: TimestampMs,
    ) -> kr_protocol::ids::PendingResourceId {
        self.offer_approvals_at(instance, upstream, deadline, recorded_at, 1)[0]
    }

    /// As [`Self::offer_approval_at`], for `count` requests the agent makes one after the other
    /// over the one connection, each a pending resource of its own.
    pub fn offer_approvals_at(
        &self,
        instance: ApplicationInstanceId,
        upstream: Arc<dyn UpstreamDispatch>,
        deadline: Option<TimestampMs>,
        recorded_at: TimestampMs,
        count: u64,
    ) -> Vec<kr_protocol::ids::PendingResourceId> {
        use kr_protocol::gateway::{
            DeclarativeEntry, DeclarativeTable, NativeFraming, NativeMethodClass, RichMethodEntry,
            RichMethodTable, RichOperation,
        };
        use kr_protocol::ids::{GatewayConnectionId, MethodTableVersion, UpstreamMethod};

        let broker = self.service.broker();
        let plugin = PluginId::new("kalareach.codex").expect("valid");
        let publisher = PublisherId::new("kalareach").expect("valid");
        let digest = Digest256::from_bytes([5; 32]);
        let permission = UpstreamMethod::new("session/request_permission").expect("valid");
        broker
            .bind_descriptor(
                BrokerBindingId::new(Uuid::from_bytes([9; 16])),
                instance,
                plugin.clone(),
                publisher.clone(),
                digest,
                BrokerGrants::granted([
                    BrokerGrant::UpstreamAction,
                    BrokerGrant::ApprovalInterpreter,
                ]),
                Some(kr_protocol::broker::DecodingTrust {
                    plugin_id: plugin.clone(),
                    publisher_id: publisher.clone(),
                    package_digest: digest,
                    methods: [permission.clone()].into_iter().collect(),
                    schema_versions: ["kr-approval/1".to_owned()].into_iter().collect(),
                    max_decisions: kr_protocol::scalars::U64::new(4),
                    may_encode_response: true,
                    granted_at: TimestampMs::new(1),
                }),
                TimestampMs::new(1),
            )
            .expect("the binding carries the interpreter grant");
        broker
            .record_capability(InstanceCapabilityRecord {
                capability_id: CapabilityId::new("agent.approval").expect("valid"),
                capability_version: "1".to_owned(),
                application_instance_id: instance,
                identity: InstanceCapabilityIdentity::default(),
                revision: CapabilityRevision::new(1),
                state: InstanceCapabilityState::QualifiedAvailable,
                source: InstanceEvidenceSource::HostProbe,
                invalidated_by: [InstanceInvalidation::BindingChanged].into_iter().collect(),
                disabled_reason: Nullable::null(),
                observed_at: TimestampMs::new(1),
            })
            .expect("the evidence is recorded");
        let mut table = DeclarativeTable {
            plugin_id: plugin.clone(),
            publisher_id: publisher.clone(),
            table_version: MethodTableVersion::new(1),
            upstream_protocol_version: "1".to_owned(),
            digest: Digest256::from_bytes([1; 32]),
            framing: NativeFraming::JsonLines,
            request_id_field: "id".to_owned(),
            response_id_field: "id".to_owned(),
            method_field: "method".to_owned(),
            params_field: "params".to_owned(),
            result_field: "result".to_owned(),
            error_field: "error".to_owned(),
            entries: vec![DeclarativeEntry {
                method: permission.clone(),
                class: NativeMethodClass::Mutation,
                expects_response: true,
                approval_option_field: Nullable::some("option_id".to_owned()),
                reverse: Nullable::null(),
            }],
        };
        table.digest = table.canonical_digest().expect("encodable");
        broker
            .pin_table(
                instance,
                kr_worker::broker::PackageIdentity {
                    plugin_id: plugin.clone(),
                    publisher_id: publisher,
                    package_digest: digest,
                },
                table,
                RichMethodTable {
                    table_version: MethodTableVersion::new(1),
                    upstream_protocol_version: "1".to_owned(),
                    entries: vec![RichMethodEntry {
                        method: UpstreamMethod::new("session/cancel").expect("valid"),
                        class: NativeMethodClass::Mutation,
                        required_right: kr_protocol::rights::ActionRight::AgentCancel,
                        operation: Nullable::some(RichOperation::TurnCancel),
                        provenance: ActionProvenance::UpstreamTypedRpc,
                    }],
                },
            )
            .expect("the installed tables are pinned");
        broker
            .open_native_connection(
                instance,
                &[9; 32],
                &ProcessStartIdentity::new(41, ProcessStartSource::MacosProcBsdInfo, 900),
                &plugin,
                "1",
            )
            .expect("the native connection is authenticated");
        broker.bind_connection_dispatch(GatewayConnectionId::new(1), upstream);
        (0..count)
            .map(|number| {
                let request = format!(
                    r#"{{"id":{},"method":"session/request_permission"}}"#,
                    11 + number
                );
                let opaque = broker
                    .forward_native(GatewayConnectionId::new(1), request.as_bytes(), recorded_at)
                    .expect("forwarded")
                    .1
                    .expect("it expects a response");
                broker
                    .interpret(
                        BrokerBindingId::new(Uuid::from_bytes([9; 16])),
                        opaque.resource_id,
                        kr_protocol::broker::DecodedProjection {
                            schema_version: "kr-approval/1".to_owned(),
                            summary: "the agent wants to write a file".to_owned(),
                            decisions: vec![kr_protocol::broker::OfferedDecision {
                                option_id: "allow".to_owned(),
                                label: "Allow".to_owned(),
                            }],
                        },
                        deadline,
                        TimestampMs::new(recorded_at.get() + 1),
                    )
                    .expect("interpreted")
                    .resource_id
            })
            .collect()
    }

    /// The binding revision a registered agent is at.
    pub const BINDING: AgentBindingRevision = AgentBindingRevision::new(1);
}

/// How long a test waits for the daemon to reach a worker, or for a change to finish in it: it
/// fails a wait that never ends, and is not a measurement ([`super::LONG_WAIT`]).
const PATIENCE: std::time::Duration = super::LONG_WAIT;

/// A daemon on the network that has adopted workers in this process, and the keys of the
/// environment's owner.
pub struct Adopted {
    pub owner: DeviceKeys,
    pub workers: Vec<Worker>,
    // Declared last: the directory is removed after every field above has let go of its files.
    pub host: Host,
}

impl Adopted {
    /// Starts a daemon on a fresh environment, bootstraps its owner, stops it, starts `sessions`
    /// workers on the tree, each reserved and open in the registry as every session a daemon
    /// creates is, and starts the daemon again, which adopts them.
    pub async fn start(sessions: u64) -> Self {
        Self::start_on(sessions, None, Clocks::system(), None, false, None).await
    }

    /// As [`Self::start`], for one session whose application is `script`, a POSIX shell script.
    pub async fn start_running(script: &str) -> Self {
        Self::start_on(1, None, Clocks::system(), Some(script), false, None).await
    }

    /// As [`Self::start`], for one session whose shell is managed and whose reader is the
    /// reference reader ([`Worker::start_managed`]): its application is `exec cat`, and no prompt
    /// has been entered.
    pub async fn start_managed() -> Self {
        Self::start_on(1, None, Clocks::system(), None, true, None).await
    }

    /// As [`Self::start`], for a host whose configuration is `document`.
    pub async fn start_with_document(
        sessions: u64,
        document: &kr_protocol::hostinfo::configuration::ConfigurationDocument,
    ) -> Self {
        Self::start_on(
            sessions,
            Some(document),
            Clocks::system(),
            None,
            false,
            None,
        )
        .await
    }

    /// As [`Self::start_with_document`], for workers whose runtimes read the continuous clock
    /// `shared_clock`, which the case moves by hand.
    pub async fn start_with_document_on_a_shared_clock(
        sessions: u64,
        document: &kr_protocol::hostinfo::configuration::ConfigurationDocument,
        shared_clock: Arc<dyn kr_ipc::clock::SharedClock>,
    ) -> Self {
        Self::start_on(
            sessions,
            Some(document),
            Clocks::system(),
            None,
            false,
            Some(shared_clock),
        )
        .await
    }

    /// As [`Self::start`], on the clocks a suite moves by hand.
    pub async fn start_on_clocks(sessions: u64, clocks: Clocks) -> Self {
        Self::start_on(sessions, None, clocks, None, false, None).await
    }

    async fn start_on(
        sessions: u64,
        document: Option<&kr_protocol::hostinfo::configuration::ConfigurationDocument>,
        clocks: Clocks,
        script: Option<&str>,
        managed: bool,
        shared_clock: Option<Arc<dyn kr_ipc::clock::SharedClock>>,
    ) -> Self {
        let owner = DeviceKeys::generate().expect("owner keys");
        let host = match document {
            Some(document) => Host::start_with_document_clocks(&owner, document, clocks).await,
            None => Host::start_on_clocks(&owner, clocks).await,
        };
        Self::adopt(host, owner, sessions, script, managed, shared_clock).await
    }

    pub async fn adopt(
        host: Host,
        owner: DeviceKeys,
        sessions: u64,
        script: Option<&str>,
        managed: bool,
        shared_clock: Option<Arc<dyn kr_ipc::clock::SharedClock>>,
    ) -> Self {
        let stopped = host.shut_down().await;
        let mut workers = Vec::new();
        for display in 1..=sessions {
            workers.push(match (script, &shared_clock) {
                _ if managed => Worker::start_managed(stopped.tree(), display, "exec cat").await,
                (Some(script), _) => Worker::start_running(stopped.tree(), display, script).await,
                (None, Some(clock)) => {
                    Worker::start_reserved_on_a_shared_clock(
                        stopped.tree(),
                        display,
                        Arc::clone(clock),
                    )
                    .await
                }
                (None, None) => Worker::start_reserved(stopped.tree(), display).await,
            });
        }
        let settings = stopped.settings().clone();
        let host = stopped.start(settings).await;
        let adopted = Self {
            host,
            owner,
            workers,
        };
        for worker in &adopted.workers {
            adopted.until_adopted(worker).await;
        }
        adopted
    }

    /// The environment the daemon serves.
    pub fn environment_id(&self) -> EnvironmentId {
        self.host.environment_id
    }

    /// Waits until the daemon serves the worker's session.
    pub async fn until_adopted(&self, worker: &Worker) {
        let deadline = tokio::time::Instant::now() + PATIENCE;
        loop {
            let mut client = self.host.client().await;
            let read = client
                .request(
                    Method::SessionRead,
                    &kr_protocol::session::SessionReadParams {
                        session_id: worker.session_id,
                    },
                )
                .await
                .expect("the call reaches the daemon");
            if read.is_ok() {
                return;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "the daemon never reached the worker: {read:?}"
            );
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    }

    /// Turns privacy mode on or off at the daemon's local socket, and waits until the change has
    /// finished taking effect in the daemon and in every worker it reaches.
    pub async fn set_privacy(&self, enabled: bool) {
        let mut client = self.host.client().await;
        client
            .mutate(
                Method::PrivacySet,
                kr_protocol::ids::ActionId::new(kr_ipc::new_uuid()),
                ActionTarget::environment(self.environment_id()),
                &kr_protocol::privacy::PrivacySetParams { enabled },
            )
            .await
            .expect("the call reaches the daemon")
            .expect("privacy mode is set");
        let deadline = tokio::time::Instant::now() + PATIENCE;
        loop {
            let report: kr_protocol::privacy::PrivacyReport = self
                .host
                .client()
                .await
                .request(
                    Method::PrivacyStatus,
                    &kr_protocol::privacy::PrivacyStatusParams {},
                )
                .await
                .expect("the call reaches the daemon")
                .expect("privacy mode's report")
                .to_typed()
                .expect("decodes");
            if matches!(
                report.completion,
                kr_protocol::privacy::PrivacyCompletion::Complete
            ) && report.enabled == enabled
            {
                return;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "privacy mode's change did not finish: {report:?}"
            );
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    }

    /// Stops the daemon and starts another on the same tree, which adopts the workers again. Every
    /// client of the daemon is closed first.
    pub async fn restart(self) -> Self {
        let Self {
            host,
            owner,
            workers,
        } = self;
        let adopted = Self {
            host: host.restart().await,
            owner,
            workers,
        };
        for worker in &adopted.workers {
            adopted.until_adopted(worker).await;
        }
        adopted
    }

    /// Stops the daemon and its adopted workers before their tree is removed.
    pub async fn stop(self) {
        stop_with_workers(self.host, self.workers).await;
    }
}

/// Stops the workers when the test has already stopped the daemon.
pub async fn stop_without_host(workers: impl IntoIterator<Item = Worker>) {
    stop_workers(workers, Instant::now() + super::LONG_WAIT)
        .await
        .expect("worker shutdown failed");
}

/// Keep journals and sockets available until each worker finishes its drain.
pub async fn stop_with_workers(host: Host, workers: impl IntoIterator<Item = Worker>) {
    stop_with_workers_after(host, workers, async {}).await;
}

/// Test the stopped daemon and release held boundaries while the workers still have their tree.
pub async fn stop_with_workers_after(
    host: Host,
    workers: impl IntoIterator<Item = Worker>,
    after_host: impl Future<Output = ()>,
) {
    finish_host(host, workers, Instant::now() + super::LONG_WAIT, after_host)
        .await
        .expect("worker shutdown failed");
}

async fn finish_host(
    host: Host,
    workers: impl IntoIterator<Item = Worker>,
    deadline: Instant,
    after_host: impl Future<Output = ()>,
) -> Completion {
    let tree = tokio::time::timeout_at(deadline.into(), async move {
        // As in Host::stop_keeping_the_tree, but retain the tree even if the host stop is cancelled.
        let Host {
            clients,
            network,
            controller,
            temp,
            ..
        } = host;
        let tree = ManuallyDrop::new(temp);
        clients.abort();
        match clients.await {
            Err(error) if error.is_cancelled() => {}
            Err(error) => return Err(format!("host listener failed: {error}")),
            Ok(Err(error)) => return Err(format!("host listener failed: {error}")),
            Ok(Ok(())) => {}
        }
        network.shutdown().await;
        drop(controller);
        after_host.await;
        Ok::<_, String>(tree)
    })
    .await
    .map_err(|_| "host shutdown timed out")??;
    stop_workers(workers, deadline).await?;
    drop(ManuallyDrop::into_inner(tree));
    Ok(())
}

/// Offers `session_id` to the device `record` names, as the person at this machine does, under
/// `selection`, and leaves the invitation for the device to redeem. The session has a worker in the
/// directory for the share, as one the daemon has reached has, and goes back to none after it.
pub async fn offer(
    host: &Host,
    session_id: SessionId,
    record: &kr_controller::service::net::devices::DeviceRecord,
    selection: kr_protocol::sharing::RoleSelection,
) -> kr_protocol::sharing::GrantCreateResult {
    let listed = super::reach_the_worker_of(host, session_id).await;
    let answer = host
        .client()
        .await
        .mutate(
            Method::GrantCreate,
            kr_protocol::ids::ActionId::new(kr_ipc::new_uuid()),
            super::on_the_session(host, session_id),
            &kr_protocol::sharing::GrantCreateParams {
                session_id,
                recipient_device_id: record.device_id,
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
        .expect("the call reaches the daemon");
    super::let_the_worker_go(host, session_id, listed).await;
    answer
        .expect("the share is written")
        .to_typed()
        .expect("decodes")
}

/// Shares `session_id` with the device `record` names, as the person at this machine does, under
/// `selection`, and has that device redeem it. Returns the grant.
pub async fn share(
    host: &Host,
    session_id: SessionId,
    device: &super::Device,
    record: &kr_controller::service::net::devices::DeviceRecord,
    selection: kr_protocol::sharing::RoleSelection,
) -> kr_protocol::grant::Grant {
    let created = offer(host, session_id, record, selection).await;
    let connection = super::RawDevice::connect(host, device, record).await;
    connection
        .mutate(
            Method::GrantRedeem,
            kr_protocol::ids::ActionId::new(kr_ipc::new_uuid()),
            super::on_the_host(host),
            &kr_protocol::sharing::GrantRedeemParams {
                invitation_id: created.preview.invitation_id,
            },
        )
        .await
        .expect("the share is redeemed");
    connection.close();
    created.grant
}

/// Withdraws a grant, as the person at this machine does.
pub async fn revoke(host: &Host, grant_id: kr_protocol::ids::GrantId) {
    host.client()
        .await
        .mutate(
            Method::GrantRevoke,
            kr_protocol::ids::ActionId::new(kr_ipc::new_uuid()),
            super::on_the_host(host),
            &kr_protocol::sharing::GrantRevokeParams { grant_id },
        )
        .await
        .expect("the call reaches the daemon")
        .expect("the grant is revoked");
}

/// A device paired with the host that holds the input lease of an attachment to a session, as the
/// device types from. The attachment lives as long as the connection does.
pub struct Typist {
    pub session: kr_client::session::Session,
    pub device: super::Device,
    pub attachment_id: kr_protocol::ids::AttachmentId,
    pub epoch: kr_protocol::ids::InputLeaseEpoch,
}

/// Types `text` into the terminal of `session_id` as a device that is paired with the host and may
/// type does, on the input lane of its attachment. The connection that typed is returned with the
/// device and the lane: the attachment lives as long as the connection does, and the screen keeps
/// what was typed after it is gone.
pub async fn type_into(
    host: &Host,
    owner: &DeviceKeys,
    session_id: SessionId,
    text: &str,
) -> (
    kr_client::session::Session,
    super::Device,
    super::typing::Typing,
) {
    let typist = a_typist(host, owner, session_id).await;
    // The typing is accepted before the connection is handed back, as the one call that typed here
    // was done once the host had answered it.
    let mut input = super::typing::Typing::open(
        &typist.session,
        host.environment_id,
        session_id,
        typist.attachment_id,
    )
    .await
    .expect("the input lane opens");
    input
        .type_bytes(typist.epoch, text.as_bytes())
        .await
        .expect("the input is accepted");
    (typist.session, typist.device, input)
}

/// Pairs a device that may type with the host, connects it, attaches it to the terminal of
/// `session_id` and gives its attachment the input lease.
pub async fn a_typist(host: &Host, owner: &DeviceKeys, session_id: SessionId) -> Typist {
    use kr_protocol::attachment::{
        AttachMode, AttachmentCapability, SessionAttachParams, SessionAttachResult,
    };
    use kr_protocol::envelope::ParamsValue;
    use kr_protocol::input::{InputAcquireParams, InputAcquireResult};
    use kr_protocol::scalars::DurationMs;

    let typist = super::Device::create().await;
    let record = super::pair_with(
        host,
        &typist,
        owner,
        super::proposal(&[
            kr_protocol::rights::ActionRight::SessionView,
            kr_protocol::rights::ActionRight::TerminalInput,
        ]),
    )
    .await;
    let session = super::connect(host, &typist, &record).await;
    let on_the_session = || ActionTarget {
        environment_id: host.environment_id,
        session_id: Nullable::some(session_id),
        session_epoch: Nullable::some(kr_protocol::ids::SessionEpoch::V1),
        application_instance_id: Nullable::null(),
        agent_binding_revision: Nullable::null(),
    };
    let attached: SessionAttachResult = session
        .mutate(
            Method::SessionAttach,
            on_the_session(),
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
    let attachment_id = attached.attachment.attachment_id;
    let acquired: InputAcquireResult = session
        .mutate(
            Method::InputAcquire,
            on_the_session(),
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
        .expect("a lease");
    Typist {
        session,
        device: typist,
        attachment_id,
        epoch: acquired.lease.epoch,
    }
}

/// An upstream that takes every prompt and answers it only once it is released, so a prompt stays
/// in flight for as long as a test needs it to.
#[derive(Debug, Default)]
pub struct HeldUpstream {
    prompts: std::sync::Mutex<Vec<String>>,
    released: Arc<tokio::sync::Notify>,
    open: Arc<std::sync::atomic::AtomicBool>,
}

impl HeldUpstream {
    /// The text of every prompt the broker handed over, in order.
    pub fn prompts(&self) -> Vec<String> {
        self.prompts
            .lock()
            .expect("the record is not poisoned")
            .clone()
    }

    /// Answers every prompt held, and every one that follows.
    pub fn release(&self) {
        self.open.store(true, std::sync::atomic::Ordering::SeqCst);
        self.released.notify_waiters();
    }
}

impl UpstreamDispatch for HeldUpstream {
    fn admit(&self, _request: &UpstreamRequest) -> Result<(), BrokerError> {
        Ok(())
    }

    fn submit(&self, request: &UpstreamRequest) -> Result<PendingTransmission, BrokerError> {
        if let UpstreamBody::Prompt { text, .. } = &request.body {
            self.prompts
                .lock()
                .expect("the record is not poisoned")
                .push(text.clone().unwrap_or_default());
        }
        let outcome = UpstreamOutcome {
            upstream_request_id: Some(UpstreamRequestId::new("upstream-1").expect("valid")),
            turn_id: request.turn_id.clone(),
            provenance: ActionProvenance::UpstreamTypedRpc,
        };
        let released = Arc::clone(&self.released);
        let open = Arc::clone(&self.open);
        Ok(PendingTransmission::carried(async move {
            loop {
                let waiting = released.notified();
                tokio::pin!(waiting);
                waiting.as_mut().enable();
                if open.load(std::sync::atomic::Ordering::SeqCst) {
                    break;
                }
                waiting.await;
            }
            Ok(outcome)
        }))
    }
}
