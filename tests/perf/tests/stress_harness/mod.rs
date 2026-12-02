//! What the stress measurements share: the host, its sessions, the views and readers attached to
//! them, the process sets, the keystroke probe and the percentile helpers.
//!
//! The daemon runs in the including test's process, and every session is a real worker process with
//! a real shell in a real pseudo-terminal. The writer's path is a parameter, because Cargo gives a
//! test the path of its own package's programs only.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use kr_controller::service::{Controller, ControllerSetup};
use kr_controller::supervision::DetachedSupervisor;
use kr_crypto::store::{StoreSelection, open_store_in};
use kr_ipc::client::LocalClient;
use kr_ipc::endpoint::Listener;
use kr_ipc::paths::Endpoint;
use kr_ipc::testing::started_environment::StartedEnvironment;
use kr_ipc::verify::ControllerIdentity;
use kr_perf::process;
use kr_protocol::attachment::{
    AttachMode, AttachmentCapability, SessionAttachParams, SessionAttachResult,
};
use kr_protocol::envelope::{ActionTarget, ControlFrame, Outcome, ParamsValue, Request};
use kr_protocol::ids::{
    ActionId, AttachmentId, BuildId, EnvironmentId, InputLeaseEpoch, InputSequence, RequestId,
    SessionEpoch, SessionId,
};
use kr_protocol::input::{
    InputAcquireParams, InputAcquireResult, InputContent, InputWriteParams, InputWriteResult,
};
use kr_protocol::local::LocalClientKind;
use kr_protocol::method::{Method, MethodVersion};
use kr_protocol::recovery::{EventStream, EventsSubscribeParams, OutputEvent};
use kr_protocol::scalars::{Bytes, CanonicalSet, Nullable};
use kr_protocol::session::{
    Presentation, SessionCloseParams, SessionCreateParams, SessionCreateResult, SessionListParams,
    SessionListResult, SessionState, ShellMode,
};

#[path = "../../../../crates/kr-controller/tests/teardown/mod.rs"]
pub mod teardown;

/// How many keystrokes the latency measurement sends, as KR-PERF-001's does.
pub const KEYSTROKES: usize = 1_000;

/// How long every session is given to start writing, and any single wait for the host.
pub const LIVENESS: Duration = Duration::from_secs(120);

/// How long one keystroke's write, answer and echo may take together.
const KEYSTROKE_LIVENESS: Duration = Duration::from_secs(10);

/// The root program of the session the keystrokes go to: it echoes what it reads, with the terminal
/// in raw mode, as KR-PERF-001's does.
const ECHO_ROOT: &str = "#!/bin/sh\nstty raw -echo\nprintf 'kr-ready.'\nexec cat\n";

pub fn build() -> BuildId {
    BuildId::new("kr-perf/0").expect("a build identifier")
}

/// Waits for `future` for at most [`LIVENESS`], so a host that holds a connection open without
/// answering ends this measurement with a named failure and its cleanup still runs.
pub async fn within<T>(
    what: &str,
    future: impl std::future::Future<Output = Result<T, String>>,
) -> Result<T, String> {
    within_for(LIVENESS, what, future).await
}

/// As [`within`], for at most `limit`, which a caller that holds a bound of its own makes the
/// smaller of that bound and [`LIVENESS`].
pub async fn within_for<T>(
    limit: Duration,
    what: &str,
    future: impl std::future::Future<Output = Result<T, String>>,
) -> Result<T, String> {
    tokio::time::timeout(limit, future)
        .await
        .map_err(|_| format!("{what} did not answer within {limit:?}"))?
}

/// Finds one of the release build's programs beside this test.
pub fn built(name: &str) -> Result<PathBuf, Failure> {
    let mut directory = std::env::current_exe().map_err(|error| {
        failed(
            "finding the programs",
            format!("this test's own path: {error}"),
        )
    })?;
    directory.pop();
    if directory.file_name().is_some_and(|last| last == "deps") {
        directory.pop();
    }
    let program = directory.join(name);
    if !program.is_file() {
        return Err(failed(
            "finding the programs",
            format!(
                "{} is not built: build the workspace's release profile first (scripts/bench-all.sh does)",
                program.display()
            ),
        ));
    }
    Ok(program)
}

pub struct Host {
    /// The host tree, which ends every process its daemon started before it goes.
    pub temp: teardown::Tree,
    environment_id: EnvironmentId,
    pub controller: Arc<Controller>,
    pub writer: PathBuf,
    pub echo_root: PathBuf,
    pub plugin_host: PathBuf,
}

/// What the host is staged with.
pub struct Options<'a> {
    /// The writer program, which is placed beside the worker.
    pub writer: &'a Path,
    /// The prefix of the shell packages the daemon gives managed sessions, when it has one.
    pub shell_packages: Option<&'a Path>,
}

/// A step of the host's start that failed, and why.
pub struct Failure {
    /// The step, in words a person reads.
    pub step: &'static str,
    /// What the step reported.
    pub detail: String,
}

impl std::fmt::Display for Failure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}: {}", self.step, self.detail)
    }
}

/// A failure prints as it reads, so a panic that carries one says what failed and why.
impl std::fmt::Debug for Failure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self, formatter)
    }
}

fn failed(step: &'static str, error: impl std::fmt::Display) -> Failure {
    Failure {
        step,
        detail: error.to_string(),
    }
}

/// The host's tree with its programs placed, before its daemon starts.
pub struct Staged {
    /// The host tree, which ends every process its daemon started before it goes.
    pub temp: teardown::Tree,
    pub worker: PathBuf,
    pub writer: PathBuf,
    pub plugin_host: PathBuf,
    pub echo_root: PathBuf,
    shell_packages: Option<PathBuf>,
}

/// Runs one placing step on a thread that may block, and waits for it. A step that panics (the
/// placing calls panic on a failed copy or start) comes back as a failure of the host's start, not
/// as a panic of the test.
pub async fn placing<T: Send + 'static>(
    step: impl FnOnce() -> T + Send + 'static,
) -> Result<T, Failure> {
    tokio::task::spawn_blocking(step)
        .await
        .map_err(|error| failed("the placing step panicked", error))
}

/// Makes the host's tree and places in it the worker, the writer, the plugin host and the echoing
/// root program, so that a caller can do its own steps before the daemon starts.
pub async fn stage(options: Options<'_>) -> Result<Staged, Failure> {
    let temp = placing(teardown::Tree::create).await?;
    // Every program on the internal disk, and each started once here, where nothing is measured,
    // so the operating system's check of a new executable is in no figure below.
    let worker = temp.root().join("kr-worker");
    let worker_source = built("kr-worker")?;
    placing({
        let worker = worker.clone();
        move || kr_ipc::testing::place_and_start_once(&worker_source, &worker, &["--version"])
    })
    .await?;
    let writer = temp.root().join("kr-perf-writer");
    placing({
        let (source, writer) = (options.writer.to_path_buf(), writer.clone());
        move || kr_ipc::testing::place_and_start_once(&source, &writer, &["--version"])
    })
    .await?;
    let plugin_host = temp.root().join("kr-plugin-host");
    let plugin_host_source = built("kr-plugin-host")?;
    placing({
        let plugin_host = plugin_host.clone();
        move || kr_ipc::testing::place_program(&plugin_host_source, &plugin_host)
    })
    .await?;
    let echo_root = temp.root().join("echo-root");
    placing({
        let echo_root = echo_root.clone();
        move || kr_ipc::testing::place_script(&echo_root, ECHO_ROOT)
    })
    .await?;
    Ok(Staged {
        temp,
        worker,
        writer,
        plugin_host,
        echo_root,
        shell_packages: options.shell_packages.map(Path::to_path_buf),
    })
}

impl Staged {
    /// Starts the daemon in this process and serves its two listeners.
    pub async fn start(self) -> Result<Host, Failure> {
        let Self {
            temp,
            worker,
            writer,
            plugin_host,
            echo_root,
            shell_packages,
        } = self;
        let environment = temp.environment();
        let environment_id = temp.environment_id();
        let secrets = environment.secrets_dir();
        let controller = Controller::start(ControllerSetup {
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
            boot_identity: kr_ipc::identity::boot_identity()
                .map_err(|error| failed("starting the daemon", error))?,
            supervisor: temp.supervisor(Box::new(DetachedSupervisor::new())),
            worker_program: worker,
            build_id: build(),
            release: "0".to_owned(),
            shell_packages,
            terminal: Box::new(kr_controller::supervision::NoTerminal),
        })
        .await
        .map_err(|error| failed("starting the daemon", error))?;
        let bound = |endpoint: Result<Endpoint, _>| {
            endpoint
                .and_then(|endpoint| Listener::bind(&endpoint))
                .map_err(|error| failed("binding the daemon's endpoints", error))
        };
        let rendezvous = bound(environment.rendezvous_endpoint())?;
        let clients = bound(environment.controller_endpoint())?;
        tokio::spawn(Arc::clone(&controller).serve_rendezvous(rendezvous));
        tokio::spawn(Arc::clone(&controller).serve_clients(clients));
        Ok(Host {
            temp,
            environment_id,
            controller,
            writer,
            echo_root,
            plugin_host,
        })
    }
}

impl Host {
    pub fn daemon(&self) -> Result<Endpoint, String> {
        self.temp
            .environment()
            .controller_endpoint()
            .map_err(|error| format!("the daemon's endpoint: {error}"))
    }

    pub fn target(&self, session_id: SessionId) -> ActionTarget {
        ActionTarget {
            environment_id: self.environment_id,
            session_id: Nullable::some(session_id),
            session_epoch: Nullable::some(SessionEpoch::V1),
            application_instance_id: Nullable::null(),
            agent_binding_revision: Nullable::null(),
        }
    }
}

/// What this run started, which it ends whatever the measurement did.
#[derive(Default)]
pub struct Run {
    pub sessions: Vec<SessionId>,
}

impl Run {
    /// Creates a session whose root program is `shell`, in `shell_mode`, recording it before
    /// anything else is done with it. A managed session's shell package is the prefix the daemon
    /// was started with.
    pub async fn create(
        &mut self,
        host: &Host,
        shell_mode: ShellMode,
        shell: &str,
    ) -> Result<SessionCreateResult, String> {
        let endpoint = host.daemon()?;
        // A create that never answers may still have made a session; the host tree ends it.
        let created: SessionCreateResult = within("a session create", async {
            let mut client = LocalClient::connect(&endpoint, LocalClientKind::Cli, build())
                .await
                .map_err(|error| format!("connect to the daemon: {error}"))?;
            client
                .mutate(
                    Method::SessionCreate,
                    ActionId::new(kr_ipc::new_uuid()),
                    ActionTarget::environment(host.environment_id),
                    &SessionCreateParams {
                        environment_id: host.environment_id,
                        presentation: Presentation::Attach,
                        shell: Nullable::some(shell.to_owned()),
                        shell_mode,
                        cwd: Nullable::some(host.temp.root().display().to_string()),
                        dimensions: Nullable::null(),
                        worker_profile: kr_protocol::identity::WorkerProfile::HeadlessUser,
                        palette: Nullable::null(),
                        environment_snapshot: vec![kr_protocol::session::EnvironmentVariable {
                            name: "PATH".to_owned(),
                            value: "/usr/bin:/bin".to_owned(),
                        }]
                        .into_iter()
                        .chain(StartedEnvironment::within(host.temp.root()).snapshot_home())
                        .collect(),
                        launch_profile: kr_protocol::session::LaunchProfile::default(),
                        terminal: Nullable::null(),
                    },
                )
                .await
                .map_err(|error| format!("the create call: {error}"))?
                .map_err(|error| format!("the daemon refused a create: {error}"))?
                .to_typed()
                .map_err(|error| format!("the create result: {error}"))
        })
        .await?;
        self.sessions.push(created.session.session_id);
        Ok(created)
    }

    /// Closes every session and waits for the daemon to record each closure.
    ///
    /// With a `guard`, the closes and the wait for the daemon's record of them take that long
    /// together: each close and each look at the session list is allowed the smaller of
    /// [`LIVENESS`] and the time the guard has left, and a failure that comes with the guard's end
    /// says so. Without one, each is allowed [`LIVENESS`].
    ///
    /// Whatever this does not reach, the host tree ends when it is dropped.
    pub async fn end(&mut self, host: &Host, guard: Option<Duration>) -> Result<(), String> {
        let endpoint = host.daemon()?;
        let guard_ends = guard.map(|guard| Instant::now() + guard);
        let guard_met = || guard_ends.is_some_and(|ends| Instant::now() >= ends);
        let allowed = || {
            guard_ends.map_or(LIVENESS, |ends| {
                LIVENESS.min(ends.saturating_duration_since(Instant::now()))
            })
        };
        let met = |failure: String| {
            if guard_met() {
                format!(
                    "{failure}; the closes' guard of {:?} was met",
                    guard.unwrap_or_default()
                )
            } else {
                failure
            }
        };
        let mut refused = Vec::new();
        for &session_id in &self.sessions {
            if guard_met() {
                refused.push(format!(
                    "the closes' guard of {:?} was met before session {session_id} was closed",
                    guard.unwrap_or_default()
                ));
                break;
            }
            let closed = within_for(allowed(), "a session close", async {
                let mut client = LocalClient::connect(&endpoint, LocalClientKind::Cli, build())
                    .await
                    .map_err(|error| format!("connect: {error}"))?;
                client
                    .mutate(
                        Method::SessionClose,
                        ActionId::new(kr_ipc::new_uuid()),
                        host.target(session_id),
                        &SessionCloseParams { session_id },
                    )
                    .await
                    .map_err(|error| format!("the close call: {error}"))?
                    .map_err(|error| format!("the daemon refused: {error}"))
                    .map(|_| ())
            })
            .await;
            if let Err(failure) = closed {
                refused.push(met(format!("{session_id}: {failure}")));
            }
        }
        let deadline = Instant::now() + LIVENESS;
        let deadline = guard_ends.map_or(deadline, |ends| ends.min(deadline));
        loop {
            if guard_met() {
                refused.push(format!(
                    "the closes' guard of {:?} was met before the daemon's session list was read, so the sessions still open are not known",
                    guard.unwrap_or_default()
                ));
                break;
            }
            let list = within_for(
                allowed(),
                "the daemon's session list",
                listed(&endpoint, true),
            )
            .await;
            let open: Vec<SessionId> = match list {
                Ok(list) => list
                    .into_iter()
                    .filter(|(session_id, state)| {
                        self.sessions.contains(session_id) && *state != SessionState::Closed
                    })
                    .map(|(session_id, _)| session_id)
                    .collect(),
                // The refusals already gathered stay in the answer.
                Err(failure) => {
                    refused.push(met(failure));
                    break;
                }
            };
            if open.is_empty() {
                break;
            }
            if Instant::now() >= deadline {
                refused.push(if guard_met() {
                    format!(
                        "the closes' guard of {:?} was met with sessions still open: {open:?}",
                        guard.unwrap_or_default()
                    )
                } else {
                    format!("still open {LIVENESS:?} after the closes: {open:?}")
                });
                break;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        if refused.is_empty() {
            Ok(())
        } else {
            Err(refused.join("; "))
        }
    }
}

/// Every session the daemon holds, with its state.
pub async fn listed(
    endpoint: &Endpoint,
    include_closed: bool,
) -> Result<Vec<(SessionId, SessionState)>, String> {
    let mut client = LocalClient::connect(endpoint, LocalClientKind::Cli, build())
        .await
        .map_err(|error| format!("connect to the daemon: {error}"))?;
    let listed: SessionListResult = client
        .request(
            Method::SessionList,
            &SessionListParams {
                environment_id: Nullable::null(),
                include_closed,
            },
        )
        .await
        .map_err(|error| format!("the list call: {error}"))?
        .map_err(|error| format!("the list failed: {error}"))?
        .to_typed()
        .map_err(|error| format!("the list result: {error}"))?;
    Ok(listed
        .sessions
        .iter()
        .map(|summary| (summary.session_id, summary.state))
        .collect())
}

/// One attachment to one session, subscribed to its output.
pub struct View {
    pub client: LocalClient,
    target: ActionTarget,
    session_id: SessionId,
    attachment_id: AttachmentId,
    lease: Option<InputLeaseEpoch>,
    sequence: u64,
}

impl View {
    /// Attaches to the session `created` names, subscribes to its output, and with `input` takes
    /// its input lease.
    pub async fn attach(
        host: &Host,
        created: &SessionCreateResult,
        input: bool,
    ) -> Result<Self, String> {
        let endpoint = Endpoint::from_path(
            created
                .endpoint
                .as_ref()
                .ok_or_else(|| "a live session has an endpoint".to_owned())?,
        )
        .map_err(|error| format!("a session's endpoint: {error}"))?;
        Self::attach_at(
            &endpoint,
            host.target(created.session.session_id),
            created.session.session_id,
            input,
        )
        .await
    }

    async fn attach_at(
        endpoint: &Endpoint,
        target: ActionTarget,
        session_id: SessionId,
        input: bool,
    ) -> Result<Self, String> {
        within(
            "an attachment",
            Self::attach_unbounded(endpoint, target, session_id, input),
        )
        .await
    }

    async fn attach_unbounded(
        endpoint: &Endpoint,
        target: ActionTarget,
        session_id: SessionId,
        input: bool,
    ) -> Result<Self, String> {
        let mut client = LocalClient::connect(endpoint, LocalClientKind::Cli, build())
            .await
            .map_err(|error| format!("connect to a worker: {error}"))?;
        let mut requested = CanonicalSet::new();
        requested.insert(AttachmentCapability::ObserveTerminal);
        if input {
            requested.insert(AttachmentCapability::Input);
        }
        let attached: SessionAttachResult = client
            .mutate(
                Method::SessionAttach,
                ActionId::new(kr_ipc::new_uuid()),
                target.clone(),
                &SessionAttachParams {
                    session_id,
                    mode: AttachMode::Terminal,
                    claim_geometry: false,
                    // The session's own size, with a terminal declared, so the view is sent the
                    // stream itself rather than a rendering of the screen.
                    dimensions: Nullable::some(kr_protocol::session::INVISIBLE_DEFAULT_DIMENSIONS),
                    terminal_profile_id: Nullable::some("xterm-256color".to_owned()),
                    requested,
                },
            )
            .await
            .map_err(|error| format!("the attach call: {error}"))?
            .map_err(|error| format!("the attach failed: {error}"))?
            .to_typed()
            .map_err(|error| format!("the attach result: {error}"))?;
        let mut view = Self {
            client,
            target,
            session_id,
            attachment_id: attached.attachment.attachment_id,
            lease: None,
            sequence: 0,
        };
        view.subscribe_unbounded().await?;
        if input {
            let acquired: InputAcquireResult = view
                .client
                .mutate(
                    Method::InputAcquire,
                    ActionId::new(kr_ipc::new_uuid()),
                    view.target.clone(),
                    &InputAcquireParams {
                        session_id,
                        attachment_id: view.attachment_id,
                        expected_epoch: Nullable::null(),
                    },
                )
                .await
                .map_err(|error| format!("the input call: {error}"))?
                .map_err(|error| format!("the input lease was refused: {error}"))?
                .to_typed()
                .map_err(|error| format!("the input lease: {error}"))?;
            view.lease = Some(acquired.lease.epoch);
        }
        Ok(view)
    }

    /// Subscribes to output from wherever the session is now, which is also how a view answers a
    /// resynchronisation.
    pub async fn subscribe(&mut self) -> Result<(), String> {
        within("a subscription", self.subscribe_unbounded()).await
    }

    async fn subscribe_unbounded(&mut self) -> Result<(), String> {
        let mut streams = CanonicalSet::new();
        streams.insert(EventStream::Output);
        self.client
            .request(
                Method::EventsSubscribe,
                &EventsSubscribeParams {
                    session_id: self.session_id,
                    attachment_id: self.attachment_id,
                    streams,
                    from_cursor: Nullable::null(),
                },
            )
            .await
            .map_err(|error| format!("the subscribe call: {error}"))?
            .map_err(|error| format!("the subscription failed: {error}"))
            .map(|_| ())
    }

    /// Writes `bytes` as input, as a person typing them would.
    pub async fn type_in(&mut self, bytes: &[u8]) -> Result<(), String> {
        let epoch = self
            .lease
            .ok_or_else(|| "this view holds no input lease".to_owned())?;
        let params = InputWriteParams {
            session_id: self.session_id,
            attachment_id: self.attachment_id,
            epoch,
            sequence: InputSequence::new(self.sequence),
            input: InputContent::Bytes {
                bytes: Bytes::new(bytes.to_vec()),
            },
        };
        self.sequence += 1;
        within("an input write", async {
            self.client
                .request(Method::InputWrite, &params)
                .await
                .map_err(|error| format!("the write call: {error}"))?
                .map_err(|error| format!("the write was refused: {error}"))
                .map(|_| ())
        })
        .await
    }
}

/// What a reading view has received.
#[derive(Default)]
pub struct Progress {
    bytes: AtomicU64,
    pub resyncs: AtomicU64,
    pub ended: Mutex<Option<String>>,
}

/// A view that reads everything it is sent, as a terminal attached to a busy session does.
pub struct Reader {
    pub progress: Arc<Progress>,
    task: tokio::task::JoinHandle<()>,
}

impl Reader {
    pub fn spawn(mut view: View) -> Self {
        let progress = Arc::new(Progress::default());
        let counting = Arc::clone(&progress);
        let task = tokio::spawn(async move {
            let ended = loop {
                match view.client.recv().await {
                    Ok(ControlFrame::Notification(notification)) => {
                        match notification.event_type.as_str() {
                            "session.output" => {
                                if let Ok(event) = notification.payload.to_typed::<OutputEvent>() {
                                    counting.bytes.fetch_add(
                                        event.bytes.as_slice().len() as u64,
                                        Ordering::Relaxed,
                                    );
                                }
                            }
                            // A view that fell behind is told so, and answers by subscribing again
                            // from where the session is now, as a terminal does.
                            "session.resync" => {
                                counting.resyncs.fetch_add(1, Ordering::Relaxed);
                                if let Err(failure) = view.subscribe().await {
                                    break format!(
                                        "resubscribing after a resynchronisation: {failure}"
                                    );
                                }
                            }
                            _ => {}
                        }
                    }
                    Ok(_) => {}
                    Err(error) => break format!("the connection ended: {error}"),
                }
            };
            *counting
                .ended
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = Some(ended);
        });
        Self { progress, task }
    }

    pub fn bytes(&self) -> u64 {
        self.progress.bytes.load(Ordering::Relaxed)
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// The processes of the host, by what they are.
#[derive(Default)]
pub struct Processes {
    /// Each writing session's worker, the one the slow observer is attached to first.
    pub workers: Vec<u32>,
    /// The workers of the echoing session and the two probes.
    pub other_workers: Vec<u32>,
    /// Every session's root program and what it runs: the writing sessions' shells and programs,
    /// the echoing program, and the probes' shells and their command.
    pub applications: Vec<u32>,
    /// The probe at its prompt, and the probe whose shell runs a command.
    pub at_prompt: u32,
    pub holding: u32,
    /// The group of one writing session's foreground command.
    pub foreground_group: Option<u32>,
}

impl Processes {
    /// The product's own processes: this one, which is the daemon, and every worker.
    pub fn product(&self) -> impl Iterator<Item = u32> + '_ {
        std::iter::once(std::process::id())
            .chain(self.workers.iter().copied())
            .chain(self.other_workers.iter().copied())
    }

    pub fn all(&self, plugin_host: Option<u32>) -> Vec<u32> {
        let mut all: Vec<u32> = self
            .product()
            .chain(self.applications.iter().copied())
            .chain(plugin_host)
            .collect();
        all.sort_unstable();
        all.dedup();
        all
    }
}

/// The root program and the worker of a session.
pub fn root_and_worker(created: &SessionCreateResult) -> Result<(u32, u32), String> {
    let root = created
        .session
        .root_process
        .as_ref()
        .ok_or_else(|| "every live session names its root process".to_owned())?;
    let root = u32::try_from(root.pid.get()).map_err(|_| "a process identifier".to_owned())?;
    let worker = process::parent_of(root)
        .ok_or_else(|| format!("the process table names the worker of root program {root}"))?;
    Ok((root, worker))
}

/// Attaches to the echoing session with the input lease, waits until its root program says it is
/// reading and its opening output has stopped, and returns the view, ready for
/// [`write_keystrokes`].
pub async fn attach_probe(
    endpoint: Endpoint,
    target: ActionTarget,
    session_id: SessionId,
) -> Result<View, String> {
    let mut view = View::attach_at(&endpoint, target, session_id, true).await?;
    // The root program says it is reading, and whatever the attachment was sent while it joined
    // stops arriving, before anything is timed.
    let mut seen = Vec::new();
    let deadline = Instant::now() + LIVENESS;
    while !seen.windows(9).any(|window| window == b"kr-ready.") {
        let left = deadline.saturating_duration_since(Instant::now());
        match tokio::time::timeout(left, view.client.recv()).await {
            Ok(Ok(ControlFrame::Notification(notification)))
                if notification.event_type.as_str() == "session.output" =>
            {
                if let Ok(event) = notification.payload.to_typed::<OutputEvent>() {
                    seen.extend_from_slice(event.bytes.as_slice());
                }
            }
            Ok(Ok(_)) => {}
            Ok(Err(error)) => return Err(format!("the echoing session's connection: {error}")),
            Err(_) => return Err("the echoing root program never said it was reading".to_owned()),
        }
    }
    let quiet_by = Instant::now() + Duration::from_secs(30);
    loop {
        match tokio::time::timeout(Duration::from_millis(500), view.client.recv()).await {
            Err(_) => break,
            Ok(Err(error)) => return Err(format!("the echoing session's connection: {error}")),
            Ok(Ok(_)) if Instant::now() >= quiet_by => {
                return Err("the echoing session's opening output never stopped".to_owned());
            }
            Ok(Ok(_)) => {}
        }
    }
    Ok(view)
}

/// Sends keystrokes to the echoing session `view` is attached to with KR-PERF-001's method, one
/// write and its echo at a time, and returns the sorted samples. It opens no window, so a caller
/// that holds a measurement's window over the writes holds it as long as it needs. With a `gap`
/// the writes are that far apart. It is called once on a view.
pub async fn write_keystrokes(
    view: &mut View,
    gap: Option<Duration>,
) -> Result<Vec<Duration>, String> {
    let session_id = view.session_id;
    let epoch = view
        .lease
        .ok_or_else(|| "the keystrokes' view holds the input lease".to_owned())?;
    let mut samples = Vec::with_capacity(KEYSTROKES);
    for sequence in 0..KEYSTROKES {
        if sequence > 0
            && let Some(gap) = gap
        {
            tokio::time::sleep(gap).await;
        }
        let params = InputWriteParams {
            session_id,
            attachment_id: view.attachment_id,
            epoch,
            sequence: InputSequence::new(sequence as u64),
            input: InputContent::Bytes {
                bytes: Bytes::new(b"x".to_vec()),
            },
        };
        let request_id = RequestId::new((1 << 32) + sequence as u64);
        let encoded = ParamsValue::from_typed(&params)
            .map_err(|error| format!("the write did not encode: {error}"))?;
        // Written rather than asked, because the answer and the echo arrive on the same connection
        // in either order, and the figure is the time to the echo. One deadline covers the write
        // and every frame after it, so a connection that keeps sending other frames cannot hold
        // the measurement.
        let deadline = tokio::time::Instant::now() + KEYSTROKE_LIVENESS;
        let late = || {
            format!(
                "keystroke {sequence} was not written, answered and echoed within {KEYSTROKE_LIVENESS:?}"
            )
        };
        let started = Instant::now();
        tokio::time::timeout_at(
            deadline,
            view.client
                .writer()
                .write_message(&ControlFrame::Request(Request {
                    request_id,
                    method: Method::InputWrite.into(),
                    method_version: MethodVersion::V1,
                    params: encoded,
                })),
        )
        .await
        .map_err(|_| late())?
        .map_err(|error| format!("the write did not reach the worker: {error}"))?;
        let mut answered = false;
        let mut echoed = None;
        while !answered || echoed.is_none() {
            let frame = tokio::time::timeout_at(deadline, view.client.recv())
                .await
                .map_err(|_| late())?
                .map_err(|error| format!("the connection ended: {error}"))?;
            match frame {
                ControlFrame::Response(response) if response.request_id == request_id => {
                    let Outcome::Ok(value) = response.outcome else {
                        return Err(format!("keystroke {sequence} was refused"));
                    };
                    let accepted: InputWriteResult = value
                        .to_typed()
                        .map_err(|error| format!("the answer did not decode: {error}"))?;
                    if accepted.forwarded_bytes.get() != 1 {
                        return Err(format!(
                            "a single ordinary byte was forwarded whole: {} forwarded",
                            accepted.forwarded_bytes.get()
                        ));
                    }
                    answered = true;
                }
                ControlFrame::Notification(notification)
                    if notification.event_type.as_str() == "session.output" =>
                {
                    let event: OutputEvent = notification
                        .payload
                        .to_typed()
                        .map_err(|error| format!("the output did not decode: {error}"))?;
                    if echoed.is_none() && !event.bytes.as_slice().is_empty() {
                        echoed = Some(started.elapsed());
                    }
                }
                ControlFrame::Response(response) => {
                    return Err(format!(
                        "an answer to request {} arrived while keystroke {sequence} was in flight",
                        response.request_id
                    ));
                }
                _ => {}
            }
        }
        samples.extend(echoed);
    }
    samples.sort_unstable();
    Ok(samples)
}

/// The percentile of a sorted sample set, by nearest rank, as KR-PERF-001's is read.
pub fn percentile(sorted: &[Duration], fraction: f64) -> Duration {
    if sorted.is_empty() {
        return Duration::ZERO;
    }
    #[expect(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "a rank inside a sample set of a thousand is exact in both directions"
    )]
    let rank = (sorted.len() as f64 * fraction).ceil() as usize;
    sorted[rank.max(1).min(sorted.len()) - 1]
}

pub fn median(values: &mut [u64]) -> u64 {
    values.sort_unstable();
    values.get(values.len() / 2).copied().unwrap_or_default()
}
