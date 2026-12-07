//! The harness the plugin runtime's daemon-side suites share: a real daemon, this test process as
//! the worker it started, the platform's own way of starting a plugin host, and the components the
//! tests ship.
//!
//! The worker here is this test process, which is how `barrier.rs` hosts one: the daemon's
//! supervisor reports this process as the worker it started, so the daemon records this process for
//! the session, and the request for the plugin runtime that the daemon answers only from the
//! process it recorded comes from the one process that is it.
//!
//! Everything a launched process opens is on the internal disk, under the test's own tree.

#![allow(
    dead_code,
    reason = "each suite that includes this harness uses the part of it that it needs"
)]

pub mod acting;
mod ended;
pub mod installed;
pub mod observing;
#[path = "../teardown/mod.rs"]
mod teardown;

use std::path::{Path, PathBuf};

#[allow(
    unused_imports,
    reason = "each suite that includes this harness uses the part of it that it needs"
)]
pub use ended::{end_hosts, kill};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use kr_controller::service::{Controller, ControllerSetup};
use kr_controller::supervision::{LaunchOutcome, ServiceLaunch, WorkerLaunch, WorkerSupervisor};
use kr_crypto::store::{StoreSelection, open_store_in};
use kr_ipc::client::{BoundLink, Client, Codec, LocalClient};
use kr_ipc::endpoint::Listener;
use kr_ipc::paths::EnvironmentPaths;
use kr_ipc::verify::{ControllerIdentity, WorkerIdentity};
use kr_plugin_sdk::digest::PayloadDigest;
use kr_plugin_service::client::PluginClient;
use kr_plugin_service::launcher;
use kr_plugin_service::protocol::{ComponentSource, HostProtocol};
use kr_protocol::admission::{PluginRuntimeState, PluginRuntimeWanted};
use kr_protocol::envelope::{ActionTarget, ControlFrame, MutationRequest, Outcome, ParamsValue};
use kr_protocol::hello::PROTOCOL_VERSION;
use kr_protocol::identity::{DesktopBinding, ProcessStartIdentity, WorkerProfile};
use kr_protocol::ids::{ActionId, BuildId, EnvironmentId, RequestId, SessionEpoch, SessionId};
use kr_protocol::local::{ControllerConnectionRole, LocalClientKind, LocalHello};
use kr_protocol::method::{Method, MethodVersion};
use kr_protocol::scalars::{DurationMs, Nullable};
use kr_protocol::session::{Dimensions, Presentation, SessionCreateParams, ShellMode};
use kr_worker::runtime::SessionRuntime;
use kr_worker::service::{ServiceBinding, WorkerService};
use kr_worker::session::{Session, SessionConfig};

/// How long a test waits for something the product does on its own. Generous, because a loaded
/// machine is slow and none of these waits is timed by the product itself.
pub const PATIENCE: Duration = Duration::from_secs(120);

/// The environment variable that makes an unbuilt component set a failure.
pub const REQUIRE_FIXTURES: &str = "KR_REQUIRE_PLUGIN_FIXTURES";

pub fn build() -> BuildId {
    BuildId::new("kr-test/0").expect("a build identifier")
}

/// The built test component named, or why this test cannot run.
pub fn component(name: &str) -> Option<Vec<u8>> {
    let directory =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/plugins/components/build");
    if !directory.is_dir() {
        let required = std::env::var(REQUIRE_FIXTURES).is_ok_and(|value| value == "1");
        assert!(
            !required,
            "{REQUIRE_FIXTURES}=1 and the test components are not built; run \
             scripts/build-plugin-fixtures.sh"
        );
        eprintln!(
            "skipping: the test components are not built. Run scripts/build-plugin-fixtures.sh"
        );
        return None;
    }
    Some(
        std::fs::read(directory.join(format!("{name}.wasm"))).unwrap_or_else(|error| {
            panic!("the component build directory holds {name}.wasm: {error}")
        }),
    )
}

/// The built test component that exercises every export.
pub fn well_behaved() -> Option<Vec<u8>> {
    component("well-behaved")
}

/// Returns a program this workspace built, which sits beside this test's own binary.
pub fn beside_this_test(name: &str) -> PathBuf {
    let mut directory = std::env::current_exe().expect("the test binary");
    directory.pop();
    if directory.file_name().is_some_and(|name| name == "deps") {
        directory.pop();
    }
    let program = directory.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
    assert!(
        program.is_file(),
        "this test starts {name} and there is none at {}; build it with `cargo build -p {name}`",
        program.display()
    );
    program
}

/// One end of an in-process wire: what the broker's transport and its scripted peers are typed by,
/// the same on every platform.
pub type Wire = tokio::io::DuplexStream;

/// A wire with room for a megabyte each way. A write that finds it full waits for the other end to
/// read, as a write to a socket does.
pub fn wire() -> (Wire, Wire) {
    tokio::io::duplex(1 << 20)
}

/// The client's connection ends at once, and what the case keeps of it is returned.
///
/// On Unix the socket is shut down before it is dropped: a process another case has started holds
/// a copy of the descriptor until it executes, and the connection does not end while a copy is
/// held. On Windows the client's handle is the pipe's only one, so dropping it ends the pipe, and
/// nothing is kept.
pub fn client_goes(client: LocalClient) -> Option<LocalClient> {
    #[cfg(unix)]
    {
        let mut client = client;
        client
            .writer()
            .shut_down(std::net::Shutdown::Both)
            .expect("shuts the client's socket down");
        Some(client)
    }
    #[cfg(not(unix))]
    {
        drop(client);
        None
    }
}

/// What the daemon asked its supervisor to start that is not a worker, with the process each start
/// produced.
pub type Services = Arc<Mutex<Vec<(String, Option<ProcessStartIdentity>)>>>;

/// The daemon's supervisor: a worker is this process, and a service is started the way the
/// platform's daemon starts one.
///
/// Nothing is spawned for the worker: the rendezvous checks the connecting process against the
/// identity the launcher reported, so a test that performs the worker's side of the rendezvous
/// itself reports its own identity here.
#[derive(Debug)]
pub struct Supervisor {
    pub launched: Mutex<Option<std::sync::mpsc::Sender<WorkerLaunch>>>,
    pub services: Services,
    pub service: Box<dyn WorkerSupervisor>,
    /// What a test adds to the arguments the daemon chose for the plugin host it starts.
    pub host_arguments: Vec<String>,
    /// Whether it still starts services, and how many starts are under way.
    pub gate: StartGate,
}

/// Whether a supervisor still starts services, and how many starts are under way.
#[derive(Debug, Default)]
pub struct StartGate {
    state: Mutex<StartState>,
    /// Signalled whenever a start has been recorded.
    recorded: std::sync::Condvar,
}

#[derive(Debug, Default)]
struct StartState {
    closed: bool,
    under_way: usize,
}

impl Supervisor {
    /// Starts nothing from here on, and waits, within `bound`, for the starts already under way to
    /// have been recorded in [`Supervisor::services`]. Returns how many are still under way.
    ///
    /// The daemon is still running when a test ends, and a request it was answering can have
    /// begun a start that the record does not hold yet; read then, the record misses a host that
    /// goes on running after the test.
    #[must_use]
    pub fn close(&self, bound: Duration) -> usize {
        let deadline = std::time::Instant::now() + bound;
        let mut state = self
            .gate
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.closed = true;
        while state.under_way > 0 {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                break;
            }
            state = match self.gate.recorded.wait_timeout(state, left) {
                Ok((state, _)) => state,
                Err(poisoned) => poisoned.into_inner().0,
            };
        }
        state.under_way
    }
}

/// How long the starts under way when a world ends are given to be recorded: the longest one start
/// can take where the service manager is the Task Scheduler (a query and a run of 120 seconds each,
/// then the starter's reach and its three exchanges, 80 seconds in all), and a margin. A start that
/// ends sooner ends the wait with it.
const STARTS_RECORDED_WITHIN: Duration = Duration::from_secs(340);

/// The supervisor a daemon is given, which a daemon started again on the same tree is given again.
#[derive(Debug)]
pub struct Handle(Arc<Supervisor>);

impl WorkerSupervisor for Handle {
    fn start(&self, launch: &WorkerLaunch) -> LaunchOutcome {
        self.0.start(launch)
    }

    fn start_service(&self, launch: &ServiceLaunch) -> LaunchOutcome {
        self.0.start_service(launch)
    }

    fn describe(&self) -> &'static str {
        self.0.describe()
    }
}

impl WorkerSupervisor for Supervisor {
    fn start(&self, launch: &WorkerLaunch) -> LaunchOutcome {
        if let Some(sender) = self
            .launched
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
        {
            let _ = sender.send(launch.clone());
        }
        LaunchOutcome::Started(
            kr_ipc::identity::current_process_start_identity().expect("a process identity"),
        )
    }

    fn start_service(&self, launch: &ServiceLaunch) -> LaunchOutcome {
        {
            let mut state = self
                .gate
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if state.closed {
                return LaunchOutcome::NotStarted {
                    detail: "this world is being taken down, so it starts nothing".to_owned(),
                };
            }
            state.under_way += 1;
        }
        let mut launch = launch.clone();
        if launch
            .program
            .file_name()
            .is_some_and(|name| name.to_string_lossy().starts_with("kr-plugin-host"))
        {
            launch.arguments.extend(self.host_arguments.iter().cloned());
        }
        let outcome = self.service.start_service(&launch);
        let process = match &outcome {
            LaunchOutcome::Started(identity) => Some(identity.clone()),
            _ => None,
        };
        self.services
            .lock()
            .expect("the record is not poisoned")
            .push((launch.label.clone(), process));
        let mut state = self
            .gate
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.under_way -= 1;
        self.gate.recorded.notify_all();
        outcome
    }

    fn describe(&self) -> &'static str {
        "this process for a worker, the platform's own start for a service"
    }
}

/// The platform's supervisor for a service, and what must live as long as it does.
///
/// The daemon's own choice. On Windows that is the environment's scheduled task, whose starter
/// creates the process outside this test's job, as it does for every suite that hosts a daemon;
/// where nobody is signed in the same type runs over the task a host with no session registers.
pub fn platform_supervisor(
    environment: &EnvironmentPaths,
) -> (Box<dyn WorkerSupervisor>, Option<Box<dyn std::any::Any>>) {
    #[cfg(windows)]
    {
        use kr_controller::supervision::windows::testing::{TestTask, built_binary};

        let task = built_binary("kr-controller")
            .and_then(|starter| TestTask::register(environment, &starter))
            .unwrap_or_else(|failure| panic!("the environment's task: {failure}"));
        (task.product_supervisor(environment), Some(Box::new(task)))
    }
    #[cfg(not(windows))]
    {
        (
            kr_controller::supervision::detect(environment, Path::new("kr-controller")),
            None,
        )
    }
}

/// Asks `check` until it answers, or the patience runs out.
pub async fn until<T, Fut>(what: &str, mut check: impl FnMut() -> Fut) -> T
where
    Fut: std::future::Future<Output = Option<T>>,
{
    let deadline = tokio::time::Instant::now() + PATIENCE;
    loop {
        if let Some(found) = check().await {
            return found;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "waited {PATIENCE:?} for {what}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Waits for work whose length is the machine's: `look` says whether what is waited for has come
/// and how far the work has got, and the wait ends with `None` only once the work has not got any
/// further for [`PATIENCE`]. Work that goes on, however slowly, is not given up on; work that has
/// stopped is.
pub async fn until_the_work_stops<T>(mut look: impl FnMut() -> (Option<T>, usize)) -> Option<T> {
    let mut furthest = 0;
    let mut moved_at = tokio::time::Instant::now();
    loop {
        let (found, got_to) = look();
        if found.is_some() {
            return found;
        }
        if got_to > furthest {
            furthest = got_to;
            moved_at = tokio::time::Instant::now();
        }
        if moved_at.elapsed() >= PATIENCE {
            return None;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Ends the plugin hosts the daemon started, and takes their jobs away, before the tree that holds
/// them goes.
///
/// A job the service manager keeps after its process has ended (launchd does) is removed by the
/// daemon's watch, which looks once a second and gives up when the job's definition is gone; the
/// definition is in the tree, and a tree that goes first leaves the job loaded on the machine for
/// good. So each job is removed here, and a job that is still there fails the test.
///
/// On Linux a host is a unit of the user's service manager that runs on after its test when the
/// record never held it: a start that was not recorded, or was recorded after the world closed. So
/// each unit that runs inside the tree is stopped by its name as well, whatever the record holds.
pub struct HostEnding {
    pub services: Services,
    pub environment: EnvironmentPaths,
    /// The tree's root: the units of the user's service manager that run inside it are stopped.
    pub root: PathBuf,
    /// The supervisor that started them, which starts nothing more once the hosts are being
    /// ended, where there is one.
    pub supervisor: Option<Arc<Supervisor>>,
}

impl HostEnding {
    /// Ends the hosts and takes their jobs away, giving the starts under way
    /// `starts_recorded_within` to be recorded, and says what it could not establish as ended.
    ///
    /// # Errors
    ///
    /// Returns the hosts that were not seen to end, the jobs still registered with the service
    /// manager, and the starts of a host still under way when the time was up.
    pub fn end(&self, starts_recorded_within: Duration) -> Result<(), String> {
        let unrecorded = self
            .supervisor
            .as_ref()
            .map_or(0, |supervisor| supervisor.close(starts_recorded_within));
        let mut hosts: Vec<ProcessStartIdentity> = Vec::new();
        let mut labels: Vec<String> = Vec::new();
        if let Ok(services) = self.services.lock() {
            for (label, process) in services.iter() {
                labels.push(label.clone());
                hosts.extend(process.clone());
            }
        }
        if let Ok(Some(published)) = launcher::read_descriptor(&self.environment, &HostProtocol::V3)
        {
            hosts.push(published.process_start_identity);
        }
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        let running = end_hosts(&hosts, deadline);
        let jobs = self.environment.jobs_dir();
        let mut left = Vec::new();
        for label in labels {
            let gone = loop {
                let outcome = kr_controller::supervision::retire_service_job(&jobs, &label);
                if matches!(outcome, kr_controller::supervision::JobRetirement::Gone) {
                    break None;
                }
                if std::time::Instant::now() >= deadline {
                    break Some(format!("{label}: {outcome:?}"));
                }
                std::thread::sleep(Duration::from_millis(100));
            };
            left.extend(gone);
        }
        #[cfg(target_os = "linux")]
        let units = teardown::remove_units_under(&self.root);
        #[cfg(not(target_os = "linux"))]
        let units: Vec<String> = Vec::new();
        if left.is_empty() && running.is_empty() && unrecorded == 0 && units.is_empty() {
            return Ok(());
        }
        Err(format!(
            "this test left plugin hosts that were not seen to end ({running:?}), jobs registered \
             with the service manager ({left:?}), units of the user's service manager that could \
             not be stopped ({units:?}), or {unrecorded} starts of a host that were still under way \
             {starts_recorded_within:?} after the world was closed to new ones"
        ))
    }
}

impl Drop for HostEnding {
    fn drop(&mut self) {
        // A test that already fails has said so, and a second panic would end the whole run.
        if let Err(why) = self.end(STARTS_RECORDED_WITHIN)
            && !std::thread::panicking()
        {
            panic!("{why}");
        }
    }
}

/// One daemon, and this process as the worker it started.
pub struct Hosted {
    pub controller: Option<Arc<Controller>>,
    pub serving: Vec<tokio::task::JoinHandle<kr_controller::error::Result<()>>>,
    pub services: Services,
    /// How many of `services` an earlier daemon of this tree started.
    pub counted_from: usize,
    pub supervisor: Arc<Supervisor>,
    pub session_id: SessionId,
    pub environment_id: EnvironmentId,
    pub worker: PathBuf,
    /// The endpoint the worker, which is this process, serves its own callers on.
    pub endpoint: kr_ipc::paths::Endpoint,
    /// The generation of the daemon that started the worker.
    pub controller_generation: kr_protocol::ids::ControllerGeneration,
    /// The worker's session, which goes on after the daemon.
    pub _runtime: Arc<SessionRuntime>,
    pub _service: Arc<WorkerService>,
    pub _task: Option<Box<dyn std::any::Any>>,
    pub _hosts: HostEnding,
    /// Last. The daemon starts no worker of its own here, so the tree has none to end.
    pub tree: kr_ipc::testing::TempHost,
}

impl Hosted {
    /// Tells the session its privacy generation on the daemon's authority connection, as the
    /// daemon does, and returns once the worker has answered.
    pub async fn tell_privacy(
        &self,
        authority: &mut kr_ipc::client::BoundLink,
        generation: u64,
        enabled: bool,
    ) {
        use kr_protocol::envelope::ControlFrame;
        authority
            .send(&ControlFrame::PrivacyGeneration(
                kr_protocol::privacy::PrivacyGenerationNotice {
                    environment_id: self.environment_id,
                    generation: kr_protocol::scalars::U64::new(generation),
                    enabled,
                },
            ))
            .await
            .expect("writes the notice");
        let acknowledged = tokio::time::timeout(PATIENCE, async {
            loop {
                match authority.recv().await.expect("the worker answers") {
                    ControlFrame::PrivacyGenerationAck(ack) => return ack,
                    ControlFrame::Notification(_) | ControlFrame::Event(_) => {}
                    other => panic!("the worker answered {other:?}"),
                }
            }
        })
        .await
        .expect("the worker acknowledges the privacy generation in time");
        assert_eq!(acknowledged.generation.get(), generation);
    }

    pub fn environment(&self) -> EnvironmentPaths {
        self.tree.environment()
    }

    /// A connection to the worker that speaks as its daemon does, in `role`, with the daemon's own
    /// identity.
    ///
    /// The daemon does not hold the worker here, so a test that needs the worker to be told
    /// something only its daemon says (an authority revision, over the authority connection) or to
    /// be forwarded a paired device's action (over a proxy) says it over this.
    pub async fn daemon_connection(&self, role: ControllerConnectionRole) -> BoundLink {
        let secrets = self.environment().secrets_dir();
        let store = open_store_in(&secrets).expect("a secret store");
        let identity = ControllerIdentity::open(store.store.as_ref(), self.environment_id, true)
            .expect("the daemon's identity");
        let boot = kr_ipc::identity::boot_identity().expect("a boot identity");
        let generation = self.controller_generation;
        let mut client = BoundLink::connect(&self.endpoint, build())
            .await
            .expect("connects to the worker");
        client
            .send(&ControlFrame::ControllerRole(role))
            .await
            .expect("declares the role");
        match client.recv().await.expect("the worker answers") {
            ControlFrame::ControllerRole(declared) => assert_eq!(declared, role),
            other => panic!("the worker answered {other:?}"),
        }
        client
            .present_generation(move |nonce| {
                identity
                    .generation_token(generation, &boot, nonce)
                    .map_err(kr_ipc::IpcError::from)
            })
            .await
            .expect("the worker accepts the daemon's generation");
        client
    }

    /// How many services the daemon has been asked to start so far.
    pub fn started(&self) -> usize {
        self.services
            .lock()
            .expect("the record")
            .len()
            .saturating_sub(self.counted_from)
    }

    /// The process the descriptor names, where a plugin host is published.
    pub fn published(&self) -> Option<ProcessStartIdentity> {
        launcher::read_descriptor(&self.environment(), &HostProtocol::V3)
            .ok()
            .flatten()
            .map(|descriptor| descriptor.process_start_identity)
    }

    /// Asks the daemon for the plugin runtime as the worker, which is this process.
    pub async fn ask(&self) -> PluginRuntimeState {
        let rendezvous = self
            .environment()
            .rendezvous_endpoint()
            .expect("an endpoint");
        let connection = kr_ipc::endpoint::Connection::connect(&rendezvous)
            .await
            .expect("connects to the rendezvous endpoint");
        let (mut reader, mut writer) =
            kr_ipc::framed::split(connection, kr_protocol::frame::StreamKind::Control);
        writer
            .write_message(&ControlFrame::Hello(LocalHello {
                offered_versions: vec![PROTOCOL_VERSION],
                build_id: build(),
                client: LocalClientKind::Worker,
                capabilities: kr_protocol::scalars::CanonicalSet::new(),
                max_receive: kr_protocol::hello::ReceiveLimits::default(),
                origin: None,
            }))
            .await
            .expect("the hello is written");
        let acknowledged: ControlFrame = reader.read_message().await.expect("acknowledged");
        assert!(matches!(acknowledged, ControlFrame::HelloAck(_)));
        writer
            .write_message(&ControlFrame::PluginRuntimeWanted(PluginRuntimeWanted {
                session_id: self.session_id,
            }))
            .await
            .expect("the request is written");
        let answer: ControlFrame = reader.read_message().await.expect("answered");
        let ControlFrame::PluginRuntimeState(state) = answer else {
            panic!("the daemon answered {answer:?}");
        };
        state
    }

    /// Asks until the daemon says the runtime is running, and connects to it. A runtime that is
    /// never reached fails the test with the daemon's last reason.
    pub async fn runtime(&self) -> PluginClient {
        let deadline = tokio::time::Instant::now() + PATIENCE;
        loop {
            let said;
            match self.ask().await {
                PluginRuntimeState::Running => {
                    match PluginClient::connect(&self.environment()).await {
                        Ok(client) => return client,
                        Err(error) => said = format!("the runtime was running and: {error}"),
                    }
                }
                PluginRuntimeState::Unavailable(told) => said = told.reason,
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "waited {PATIENCE:?} for the plugin runtime to be running; the daemon last said: \
                 {said}"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// As [`Self::runtime`], through a [`Gate`] that can keep the host's replies back.
    pub async fn runtime_through_a_gate(&self) -> (Gate, PluginClient) {
        let deadline = tokio::time::Instant::now() + PATIENCE;
        loop {
            let said;
            match self.ask().await {
                PluginRuntimeState::Running => {
                    match Gate::to_the_runtime_of(&self.environment()).await {
                        Ok(through) => return through,
                        Err(error) => said = format!("the runtime was running and: {error}"),
                    }
                }
                PluginRuntimeState::Unavailable(told) => said = told.reason,
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "waited {PATIENCE:?} for the plugin runtime to be running; the daemon last said: \
                 {said}"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// Stops the daemon and starts another on the same tree, as a restart of the host does: every
    /// durable record stays, nothing held in memory does, and the plugin host goes on running.
    /// What the new daemon is asked to start is counted from here.
    pub async fn restart(&mut self) {
        self.stop_daemon().await;
        self.start_daemon_again().await;
    }

    /// Stops the daemon: its listeners are closed and the daemon is let go.
    pub async fn stop_daemon(&mut self) {
        for serving in self.serving.drain(..) {
            serving.abort();
            let _ = serving.await;
        }
        let controller = self.controller.take().expect("a daemon");
        until("the stopped daemon to be let go", || async {
            (Arc::strong_count(&controller) == 1).then_some(())
        })
        .await;
        drop(controller);
    }

    /// Starts a daemon on the same tree after [`Self::stop_daemon`].
    pub async fn start_daemon_again(&mut self) {
        // The jobs of the hosts the earlier daemon started are still to be taken away, so the
        // record keeps them; what the new daemon is asked to start is what follows.
        self.counted_from = self.services.lock().expect("the record").len();
        let (controller, serving) = start_daemon(
            &self.environment(),
            self.environment_id,
            &self.worker,
            &self.supervisor,
        )
        .await;
        self.serving = serving;
        self.controller = Some(controller);
    }
}

/// Starts a daemon on the tree, serving its clients and its workers' rendezvous.
pub async fn start_daemon(
    environment: &EnvironmentPaths,
    environment_id: EnvironmentId,
    worker: &Path,
    supervisor: &Arc<Supervisor>,
) -> (
    Arc<Controller>,
    Vec<tokio::task::JoinHandle<kr_controller::error::Result<()>>>,
) {
    let secrets = environment.secrets_dir();
    let controller = kr_controller::testing::taken_over(|| {
        let secrets = secrets.clone();
        Controller::start(ControllerSetup {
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
            supervisor: Box::new(Handle(Arc::clone(supervisor))),
            worker_program: worker.to_path_buf(),
            build_id: build(),
            release: "0".to_owned(),
            shell_packages: None,
            terminal: Box::new(kr_controller::supervision::NoTerminal),
        })
    })
    .await
    .expect("the daemon starts");
    let serving = vec![
        tokio::spawn(
            Arc::clone(&controller).serve_clients(
                Listener::bind(&environment.controller_endpoint().expect("an endpoint"))
                    .expect("binds the client endpoint"),
            ),
        ),
        tokio::spawn(
            Arc::clone(&controller).serve_rendezvous(
                Listener::bind(&environment.rendezvous_endpoint().expect("an endpoint"))
                    .expect("binds the rendezvous endpoint"),
            ),
        ),
    ];
    (controller, serving)
}

/// Whether the plugin host a world starts has an engine whose epoch time advances.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Epoch {
    /// As a shipped host has it: a call into a component is stopped when its deadline passes, on
    /// whatever time that takes the machine.
    Running,
    /// Held still, so that no call into a component is stopped by its deadline. For the suites
    /// whose subject is what a daemon does with a component's answers: a machine that stalls the
    /// host for ten milliseconds in the middle of a call would otherwise make the component fault,
    /// and the action it was asked to prepare fail, which says nothing about those answers. The
    /// host must have been built with the `testing` feature of `kr-plugin-host`.
    Held,
}

/// What the plugin host a world starts speaks and writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Runtime {
    /// As a shipped host has it: the third and the fourth protocol, with the writer of the fourth
    /// closed, so that it reports no consumed position and takes no restore position.
    Shipped,
    /// The same with the writer open: the host reports what its component consumed and takes a
    /// restore with a position. The worker's lane is told the same by the case, since both read the
    /// shipped gate otherwise.
    WriterOpen,
    /// The third protocol only, as a host built before the fourth is.
    ThreeOnly,
}

/// A pipe between this process and the plugin host, through which a case reaches the host.
///
/// While it is held the host's replies are kept back, so a call the case has made stays unanswered
/// for as long as the case likes, which is how a host that a machine is slow to schedule looks to
/// its caller, and nothing the machine does can end it. When the host ends while its replies are
/// kept back, what it had said is lost with it and the case's connection ends, as the connection of
/// a caller of a host that ended in the middle of a call does. Letting it go passes the replies on.
pub struct Gate {
    valve: tokio::sync::watch::Sender<bool>,
    /// How many whole frames the case has sent the host through this gate.
    frames: Arc<std::sync::atomic::AtomicU64>,
    serving: tokio::task::JoinHandle<()>,
}

impl Gate {
    /// Connects a client to the plugin host of `environment` through a gate.
    async fn to_the_runtime_of(
        environment: &EnvironmentPaths,
    ) -> Result<(Self, PluginClient), String> {
        let descriptor = launcher::read_descriptor(environment, &HostProtocol::V3)
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "this environment has no plugin host".to_owned())?;
        let host = kr_ipc::paths::Endpoint::from_path(&descriptor.endpoint)
            .map_err(|error| error.to_string())?;
        let own = kr_ipc::paths::Endpoint::from_path(
            Path::new(&descriptor.endpoint).with_file_name("kr-gate"),
        )
        .map_err(|error| error.to_string())?;
        let listener = Listener::bind(&own).map_err(|error| error.to_string())?;
        let (valve, held) = tokio::sync::watch::channel(false);
        let frames = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let serving = tokio::spawn({
            let frames = Arc::clone(&frames);
            async move {
                while let Ok((worker, _peer)) = listener.accept().await {
                    let Ok(plugin_host) = kr_ipc::endpoint::Connection::connect(&host).await else {
                        continue;
                    };
                    tokio::spawn(carry(
                        worker,
                        plugin_host,
                        held.clone(),
                        Arc::clone(&frames),
                    ));
                }
            }
        });
        let gate = Self {
            valve,
            frames,
            serving,
        };
        let connection = kr_ipc::endpoint::Connection::connect(&own)
            .await
            .map_err(|error| error.to_string())?;
        let client = PluginClient::over(connection, descriptor)
            .await
            .map_err(|error| error.to_string())?;
        Ok((gate, client))
    }

    /// How many whole frames the case has sent the host through this gate so far. A frame is
    /// counted as it reaches the gate, before the host is given it, so a frame the case waited an
    /// answer to is always counted; the world a case registers its component in by hand sends the
    /// host nothing but the registration and the calls the case makes, so a call is on its way to
    /// the host, and its reply is the one the gate keeps back, once this has grown past what it
    /// was before the call.
    #[must_use]
    pub fn frames_sent(&self) -> u64 {
        self.frames.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Keeps the host's replies back from now on.
    pub fn hold(&self) {
        self.valve.send_replace(true);
    }

    /// Passes the replies kept back on, and the ones after them.
    pub fn release(&self) {
        self.valve.send_replace(false);
    }
}

impl Drop for Gate {
    fn drop(&mut self) {
        self.serving.abort();
    }
}

/// Carries one connection between the case and the host, in both directions, keeping the host's
/// bytes back while the gate is held.
async fn carry(
    worker: kr_ipc::endpoint::Connection,
    host: kr_ipc::endpoint::Connection,
    mut held: tokio::sync::watch::Receiver<bool>,
    frames: Arc<std::sync::atomic::AtomicU64>,
) {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    let (mut from_worker, mut to_worker) = tokio::io::split(worker);
    let (mut from_host, mut to_host) = tokio::io::split(host);
    let up = tokio::spawn(async move {
        // A frame is a four-byte big-endian length and a payload of that many bytes.
        let mut unparsed = Vec::<u8>::new();
        let mut chunk = vec![0_u8; 16 * 1024];
        while let Ok(count @ 1..) = from_worker.read(&mut chunk).await {
            unparsed.extend_from_slice(&chunk[..count]);
            while let Some(prefix) = unparsed.first_chunk::<4>() {
                let whole = 4 + u32::from_be_bytes(*prefix) as usize;
                if unparsed.len() < whole {
                    break;
                }
                unparsed.drain(..whole);
                frames.fetch_add(1, std::sync::atomic::Ordering::Release);
            }
            if to_host.write_all(&chunk[..count]).await.is_err() {
                break;
            }
        }
        let _ = to_host.shutdown().await;
    });
    let mut kept = Vec::new();
    let mut chunk = vec![0_u8; 16 * 1024];
    loop {
        if !*held.borrow() && !kept.is_empty() {
            if to_worker.write_all(&kept).await.is_err() {
                break;
            }
            kept.clear();
        }
        tokio::select! {
            read = from_host.read(&mut chunk) => match read {
                Ok(0) | Err(_) => break,
                Ok(count) => kept.extend_from_slice(&chunk[..count]),
            },
            changed = held.changed() => {
                if changed.is_err() {
                    break;
                }
            }
        }
    }
    // What the host said and was kept back is lost with it; what it said while the gate was open
    // has been passed on.
    let _ = to_worker.shutdown().await;
    up.abort();
}

/// A daemon, a session whose worker is this process with a shell of its own, and the plugin host
/// placed where the daemon looks for it, with the epoch running as a shipped host has it.
pub async fn hosted() -> Hosted {
    hosted_on(Epoch::Running, None).await
}

/// [`hosted`], with the plugin host's epoch as `epoch` says and, where there is a `clock`, the
/// worker's deadlines measured on it, which the test moves by hand.
pub async fn hosted_on(
    epoch: Epoch,
    clock: Option<Arc<dyn kr_transport::clock::ContinuousClock>>,
) -> Hosted {
    hosted_running(epoch, Runtime::Shipped, clock, "exec cat").await
}

/// [`hosted_on`], with the shell command the session runs and what the plugin host speaks: a case
/// about what the terminal does beside a component needs a shell that does something.
pub async fn hosted_running(
    epoch: Epoch,
    runtime: Runtime,
    clock: Option<Arc<dyn kr_transport::clock::ContinuousClock>>,
    shell: &str,
) -> Hosted {
    hosted_in(
        kr_ipc::testing::TempHost::create(),
        epoch,
        runtime,
        clock,
        shell,
    )
    .await
}

/// [`hosted_running`] on a tree the caller made, so that the caller can put what the daemon reads
/// at start, such as an installed package, on it first.
pub async fn hosted_in(
    tree: kr_ipc::testing::TempHost,
    epoch: Epoch,
    runtime: Runtime,
    clock: Option<Arc<dyn kr_transport::clock::ContinuousClock>>,
    shell: &str,
) -> Hosted {
    let environment = tree.environment();
    let environment_id = tree.environment_id();

    // The daemon looks for the plugin host beside the worker it was told, so both are placed there.
    let worker = tree
        .root()
        .join(format!("kr-worker{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(&worker, b"").expect("a stand-in for the worker program");
    let mut host_arguments = match epoch {
        Epoch::Running => Vec::new(),
        Epoch::Held => vec!["--hold-epoch".to_owned()],
    };
    match runtime {
        Runtime::Shipped => {}
        Runtime::WriterOpen => host_arguments.push("--writer-open".to_owned()),
        Runtime::ThreeOnly => host_arguments.push("--three-only".to_owned()),
    }
    let host_program = tree
        .root()
        .join(format!("kr-plugin-host{}", std::env::consts::EXE_SUFFIX));
    let host_source = beside_this_test("kr-plugin-host");
    let first_start: Vec<&str> = host_arguments
        .iter()
        .map(String::as_str)
        .chain(["--version"])
        .collect();
    let place = || kr_ipc::testing::place_and_start_once(&host_source, &host_program, &first_start);
    if host_arguments.is_empty() {
        place();
    } else if let Err(panic) = std::panic::catch_unwind(place) {
        let said = panic
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| panic.downcast_ref::<&str>().map(|text| (*text).to_owned()))
            .unwrap_or_default();
        panic!(
            "this world starts the plugin host with {host_arguments:?}, which the one at {} would \
             not take: {said}. A host with its epoch held, its writer open or only the third protocol is built with `cargo build -p \
             kr-plugin-host --features testing`, which a workspace test run does itself",
            host_source.display()
        );
    }

    let (launched, launches) = std::sync::mpsc::channel::<WorkerLaunch>();
    let (service, task) = platform_supervisor(&environment);
    let services = Services::default();
    let supervisor = Arc::new(Supervisor {
        launched: Mutex::new(Some(launched)),
        services: Arc::clone(&services),
        service,
        host_arguments,
        gate: StartGate::default(),
    });
    let (controller, serving) =
        start_daemon(&environment, environment_id, &worker, &supervisor).await;

    // The create goes on its own task: the daemon answers it only once the worker it started has
    // reported ready, and reporting ready is what this test does next.
    let client_endpoint = environment.controller_endpoint().expect("an endpoint");
    let creating = tokio::spawn(async move {
        let mut client = LocalClient::connect(&client_endpoint, LocalClientKind::Cli, build())
            .await
            .expect("connects");
        let create = MutationRequest {
            request_id: RequestId::new(1),
            method: Method::SessionCreate.into(),
            method_version: MethodVersion::V1,
            action_id: ActionId::new(kr_ipc::new_uuid()),
            grant_id: Nullable::null(),
            target: ActionTarget {
                environment_id,
                session_id: Nullable::null(),
                session_epoch: Nullable::null(),
                application_instance_id: Nullable::null(),
                agent_binding_revision: Nullable::null(),
            },
            expected: ParamsValue::empty(),
            action_window_id: client.action_window().action_window_id.clone(),
            requested_ttl_ms: DurationMs::new(kr_protocol::limits::MAX_MUTATION_TTL.get()),
            params: ParamsValue::from_typed(&SessionCreateParams {
                environment_id,
                presentation: Presentation::Invisible,
                shell: Nullable::null(),
                shell_mode: ShellMode::NativeCompat,
                cwd: Nullable::some("/".to_owned()),
                dimensions: Nullable::null(),
                worker_profile: WorkerProfile::HeadlessUser,
                environment_snapshot: Vec::new(),
                palette: Nullable::null(),
                launch_profile: kr_protocol::session::LaunchProfile::default(),
                terminal: Nullable::null(),
            })
            .expect("encodes"),
        };
        submit(&mut client, create).await
    });

    // The launch the daemon asked for. Nothing was started, so this process answers for it.
    let launch = tokio::task::spawn_blocking(move || {
        launches
            .recv_timeout(Duration::from_secs(60))
            .expect("the daemon asks for a worker")
    })
    .await
    .expect("the waiting thread finishes");
    let session_id = launch.session_id;
    let boot = kr_ipc::identity::boot_identity().expect("a boot identity");
    let identity = Arc::new(
        WorkerIdentity::generate(
            session_id,
            SessionEpoch::V1,
            boot.clone(),
            kr_ipc::identity::current_process_start_identity().expect("a process identity"),
            PROTOCOL_VERSION,
        )
        .expect("a session key"),
    );
    let rendezvous = environment.rendezvous_endpoint().expect("an endpoint");
    let connection = kr_ipc::endpoint::Connection::connect(&rendezvous)
        .await
        .expect("connects to the rendezvous");
    let (mut reader, mut writer) =
        kr_ipc::framed::split(connection, kr_protocol::frame::StreamKind::Control);
    writer
        .write_message(&ControlFrame::Hello(LocalHello {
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
    assert!(matches!(acknowledgement, ControlFrame::HelloAck(_)));
    writer
        .write_message(&ControlFrame::Rendezvous(
            identity
                .rendezvous(launch.reservation_id)
                .expect("a startup claim"),
        ))
        .await
        .expect("writes the startup claim");
    let specification: ControlFrame = reader.read_message().await.expect("the daemon answers");
    let ControlFrame::LaunchSpec(specification) = specification else {
        panic!("the daemon sends a launch specification: {specification:?}");
    };

    // The session this worker owns, on the endpoint its display number names.
    let journal_path = environment.journal_database(session_id);
    let config = SessionConfig {
        session_id,
        session_epoch: SessionEpoch::V1,
        environment_id,
        display_number: specification.display_number,
        shell: kr_worker::testing::posix_script(shell),
        shell_mode: ShellMode::NativeCompat,
        worker_profile: WorkerProfile::HeadlessUser,
        desktop: DesktopBinding::none(),
        dimensions: Dimensions::new(80, 24),
        journal_path: Some(journal_path.clone()),
        spool_directory: Some(environment.session_spool(session_id)),
        worker_endpoint: None,
        send_queue_bytes: 1024 * 1024,
        resident_bytes: 64 * 1024,
        time: kr_worker::action::time::TimeSources::system(),
        launch_profile: kr_protocol::session::LaunchProfile::default(),
    };
    let mut session = Session::open(config).expect("opens the session");
    session.launch().expect("launches the shell");
    let runtime = Arc::new(
        SessionRuntime::start(session, Arc::new(kr_ipc::clock::SystemSharedClock))
            .expect("starts the runtime"),
    );
    let endpoint = environment
        .worker_endpoint(specification.display_number)
        .expect("an endpoint");
    let listener = Listener::bind(&endpoint).expect("binds the worker endpoint");
    let mut service = WorkerService::new(
        Arc::clone(&runtime),
        Arc::clone(&identity),
        endpoint.clone(),
        ServiceBinding {
            environment_id,
            boot_identity: boot,
            controller_public_key: specification.controller_public_key,
            controller_generation: specification.controller_generation,
            journal_path: Some(journal_path),
            build_id: build(),
        },
    )
    .expect("a worker service");
    if let Some(clock) = clock {
        service = service.on_clock(clock);
    }
    let service = Arc::new(service);
    tokio::spawn(Arc::clone(&service).serve(listener));
    let ready = {
        let session = runtime.session();
        kr_protocol::worker::WorkerReady {
            session_id,
            endpoint: endpoint.as_text(),
            root_process: session.root_identity().expect("a root process"),
            shell_path: kr_worker::testing::posix_shell(),
            dimensions: session.geometry().dimensions,
            session: Box::new(session.summary()),
            gateway_peer_check: None,
            start_chain: None,
        }
    };
    writer
        .write_message(&ControlFrame::WorkerReady(ready))
        .await
        .expect("reports ready");
    let created = tokio::time::timeout(Duration::from_secs(60), creating)
        .await
        .expect("the daemon answers the create")
        .expect("the creating task finishes");
    assert!(
        matches!(created, Outcome::Ok(_)),
        "the session is created: {created:?}"
    );

    Hosted {
        controller: Some(controller),
        serving,
        services: Arc::clone(&services),
        counted_from: 0,
        session_id,
        environment_id,
        worker,
        endpoint,
        controller_generation: specification.controller_generation,
        _runtime: runtime,
        _service: service,
        _task: task,
        _hosts: HostEnding {
            services,
            environment,
            root: tree.root().to_path_buf(),
            supervisor: Some(Arc::clone(&supervisor)),
        },
        supervisor,
        tree,
    }
}

/// Puts the component where the daemon says components are, and returns how a worker names it:
/// by its path below the directory that holds every repository's store.
pub fn install(environment: &EnvironmentPaths, wasm: &[u8]) -> ComponentSource {
    let store = environment
        .state_dir()
        .join("catalogue")
        .join("repositories");
    let directory = store.join("enrolment");
    std::fs::create_dir_all(&directory).expect("a store directory");
    std::fs::write(directory.join("component.wasm"), wasm).expect("the component");
    ComponentSource {
        path: "enrolment/component.wasm".to_owned(),
        digest: PayloadDigest::of(wasm),
        bytes: wasm.len() as u64,
    }
}

/// Sends one mutation and returns the daemon's answer to it.
pub async fn submit(client: &mut Client<impl Codec>, mutation: MutationRequest) -> Outcome {
    client
        .send(&ControlFrame::Mutation(Box::new(mutation)))
        .await
        .expect("writes the mutation");
    loop {
        match client.recv().await.expect("the daemon answers") {
            ControlFrame::Response(response) => return response.outcome,
            ControlFrame::Notification(_) | ControlFrame::Event(_) => {}
            other => panic!("the daemon answered {other:?}"),
        }
    }
}
