//! The "Automation" method group through the real control daemon.
//!
//! A workflow node that is a real host action is carried out and bound to the run that asked
//! for it, and a redelivered trigger produces one run, not two. The cases that show a workflow
//! method's management-grant and revision rules, or a workflow's versioned definition and
//! declared grant, carry their own keys, each in its own comment.
//!
//! These run the real endpoint, the real handshake, the real envelope checks and real
//! repositories built with installed Git. The daemon starts on an environment under the
//! platform's temporary directory, which is on the internal disk, and its secrets go to a file
//! store rather than to the operator's login keychain.

#![cfg(not(windows))]

mod organisation_support;
mod teardown;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use kr_controller::grants::GrantRecord;
use kr_controller::service::{Clocks, Controller, ControllerSetup, WallClock};
use kr_controller::supervision::{LaunchOutcome, ServiceLaunch, WorkerLaunch, WorkerSupervisor};
use kr_crypto::store::{StoreSelection, open_store_in};
use kr_ipc::client::LocalClient;
use kr_ipc::endpoint::Listener;
use kr_ipc::testing::started_environment::StartedEnvironment;
use kr_ipc::verify::ControllerIdentity;
use kr_protocol::automation::{
    NodeStatus, WorkflowActionKind, WorkflowDeadlines, WorkflowDefinition, WorkflowEnableParams,
    WorkflowEnableResult, WorkflowInstallParams, WorkflowInstallResult, WorkflowNode,
    WorkflowPauseParams, WorkflowPauseResult, WorkflowReadParams, WorkflowReadResult,
    WorkflowRearmParams, WorkflowRearmResult, WorkflowResourceScope, WorkflowRunParams,
    WorkflowRunResult, WorkflowRunStatus, WorkflowTrigger,
};
use kr_protocol::changeset::{
    ChangesetCaptureParams, ChangesetMaterializeParams, ChangesetReadParams, ChangesetReadResult,
    FileGrant, TestedSource,
};
use kr_protocol::envelope::{ActionTarget, ParamsValue};
use kr_protocol::error::{ErrorCode, ProtocolError};
use kr_protocol::grant::{EnvironmentSelector, Grant, GrantExpiry, HistoryScope, SessionSelector};
use kr_protocol::ids::{
    ActionId, AuthorityRevision, BuildId, EnvironmentId, GrantId, WorkflowId, WorkspaceId,
};
use kr_protocol::local::LocalClientKind;
use kr_protocol::method::Method;
use kr_protocol::project::{
    AdoptionFlow, DestinationParent, DestinationRequest, InclusionChoice, InclusionPolicy,
    ProjectAdoptParams, ProjectAdoptResult, WorkspaceCreateParams, WorkspaceCreateResult,
    WorkspaceKind,
};
use kr_protocol::rights::ActionRight;
use kr_protocol::scalars::{CanonicalSet, Nullable, U64, Uuid};

/// A supervisor that starts nothing. These tests create no sessions.
#[derive(Debug)]
struct RefusingSupervisor;

impl WorkerSupervisor for RefusingSupervisor {
    fn start(&self, _launch: &WorkerLaunch) -> LaunchOutcome {
        LaunchOutcome::NotStarted {
            detail: "this test starts no workers".to_owned(),
        }
    }

    fn describe(&self) -> &'static str {
        "a supervisor that starts nothing"
    }
}

struct Host {
    controller: Arc<Controller>,
    environment_id: EnvironmentId,
    endpoint: kr_ipc::paths::Endpoint,
    clients: tokio::task::JoinHandle<kr_controller::error::Result<()>>,
    /// The rendezvous of a daemon that starts workers.
    _rendezvous: Option<tokio::task::JoinHandle<kr_controller::error::Result<()>>>,
    work: tempfile::TempDir,
    // Declared last: the directory is removed after every field above has let go of its files.
    /// The host tree. Whatever workers its daemon started are ended before it goes.
    _temp: teardown::Tree,
}

impl Host {
    fn work(&self) -> &Path {
        self.work.path()
    }

    /// The host tree, which holds the home folder its daemon's sessions have.
    fn tree(&self) -> &Path {
        self._temp.root()
    }

    /// Writes one live grant into this daemon's own grant store.
    ///
    /// A definition names a grant and the host reads it from here, so a test that installs one
    /// puts the grant in first, exactly as a person sharing a session would have. It carries the
    /// authority revision the host is at, as a grant the host issued now would.
    fn issue(&self, grant_id: GrantId, rights: &[ActionRight]) -> Grant {
        let device_id = kr_protocol::ids::DeviceId::new(self.environment_id.get());
        let grant = Grant {
            grant_id,
            parent_grant_id: Nullable::null(),
            issuer_device_id: device_id,
            recipient_device_id: device_id,
            authority_revision: self.controller.policy().authority_revision(),
            environment_selector: EnvironmentSelector::Any,
            session_selector: SessionSelector::Any,
            actions: rights.iter().copied().collect(),
            history: HistoryScope {
                lower_bound_ms: Nullable::null(),
                include_live_screen: false,
                named_questions: CanonicalSet::new(),
                named_approvals: CanonicalSet::new(),
            },
            expiry: GrantExpiry::Never,
            organisation: Nullable::null(),
        };
        self.controller
            .sharing()
            .grants()
            .issue(
                &GrantRecord {
                    grant: grant.clone(),
                    session_id: None,
                    issued_at_ms: 1_000,
                    activated_at_ms: Some(1_000),
                    revoked_at_ms: None,
                    revoked_by_parent: None,
                },
                || Ok(()),
            )
            .expect("the grant is written");
        grant
    }
}

fn build() -> BuildId {
    BuildId::new("kr-test/0").expect("a build identifier")
}

async fn host() -> Host {
    host_on(Clocks::system()).await
}

/// A daemon on the clocks the test gives it.
async fn host_on(clocks: Clocks) -> Host {
    let temp = teardown::Tree::create();
    let environment = temp.environment();
    let environment_id = temp.environment_id();
    let started = StartedEnvironment::within(temp.root());
    let controller = start_daemon(&environment, environment_id, clocks, &started)
        .await
        .unwrap_or_else(|error| panic!("the daemon starts: {error}"));
    let endpoint = environment.controller_endpoint().expect("an endpoint");
    let listener = Listener::bind(&endpoint).expect("binds the endpoint");
    let clients = tokio::spawn(Arc::clone(&controller).serve_clients(listener));
    Host {
        _temp: temp,
        controller,
        environment_id,
        endpoint,
        clients,
        _rendezvous: None,
        work: tempfile::TempDir::new().expect("a working directory on the internal disk"),
    }
}

/// The program `name` built beside this test, which the workspace's own test run builds.
fn beside_this_test(name: &str) -> PathBuf {
    let mut directory = std::env::current_exe().expect("the test binary");
    directory.pop();
    if directory.file_name().is_some_and(|name| name == "deps") {
        directory.pop();
    }
    let program = directory.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
    assert!(
        program.is_file(),
        "this test starts {name} and there is none at {}; build it with `cargo build -p {name}`, \
         or run the whole workspace's tests, which build it",
        program.display()
    );
    program
}

/// A daemon whose sessions are real: the worker program is the one built beside this test, placed
/// on the internal disk and started by the platform's own supervisor, and the daemon serves the
/// rendezvous its workers connect to.
async fn working_host() -> Host {
    working_host_through(|supervisor| supervisor).await
}

/// A supervisor that waits at the door of a launch until the test lets it through, and counts the
/// launches that have reached the door and the workers the platform then started.
#[derive(Debug)]
struct AtTheDoor {
    inner: Box<dyn WorkerSupervisor>,
    open: Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
    arrived: Arc<std::sync::atomic::AtomicUsize>,
    started: Arc<std::sync::atomic::AtomicUsize>,
}

impl WorkerSupervisor for AtTheDoor {
    fn start(&self, launch: &WorkerLaunch) -> LaunchOutcome {
        self.arrived
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let (lock, wake) = &*self.open;
        let mut open = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while !*open {
            open = wake
                .wait(open)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
        drop(open);
        let outcome = self.inner.start(launch);
        if matches!(outcome, LaunchOutcome::Started(_)) {
            self.started
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        outcome
    }

    fn describe(&self) -> &'static str {
        self.inner.describe()
    }
}

/// How long a launch is looked after, whatever the user manager answers, before the test is called
/// hung. It ends a manager that never answers, one that refuses every start and a unit that stays
/// loaded with no main process, and nothing else.
const MANAGER_HUNG_AFTER: std::time::Duration = std::time::Duration::from_secs(120);

/// The platform's supervisor, for a manager that answers a launch after the daemon has stopped
/// waiting for it.
///
/// The daemon gives the user manager a bound to answer one question, and a launch whose question
/// ran past it comes back as one that may be running and has no process to name: the node's
/// create fails, and the case, which is about the node and not about the manager, fails with it.
/// Every list on this machine shares one user manager, and many cases start a worker at once, so
/// the manager answers late whenever enough of them do. Whatever the reason a systemd launch comes
/// back with no process to name (the manager did not answer in time, refused the request, or did
/// not report a main process), this asks the manager what became of the unit and goes on from its
/// answer: a unit that is there has its main process named, and one the first look does not find is
/// started again. A unit that a look found and a later look did not has ended, and the launch is
/// returned as it was. Anything else the launch came to is returned as it was, and so is
/// a launch through any other supervisor than systemd's.
///
/// What it cannot give a worker is more time than the daemon gives it: a worker that connects
/// waits a bounded time for its launch to be recorded, and a launch recorded after that is refused.
#[derive(Debug)]
struct Patient {
    inner: Box<dyn WorkerSupervisor>,
}

impl WorkerSupervisor for Patient {
    fn start(&self, launch: &WorkerLaunch) -> LaunchOutcome {
        let deadline = std::time::Instant::now() + MANAGER_HUNG_AFTER;
        loop {
            let outcome = self.inner.start(launch);
            let LaunchOutcome::Uncertain { pid: None, .. } = outcome else {
                return outcome;
            };
            if !asks_a_user_manager(self.inner.as_ref()) || std::time::Instant::now() >= deadline {
                return outcome;
            }
            match unit_main_process(&launch.label(), deadline) {
                Some(Some(pid)) => return kr_controller::supervision::settle(pid),
                Some(None) => std::thread::sleep(std::time::Duration::from_millis(250)),
                None => return outcome,
            }
        }
    }

    fn start_service(&self, launch: &ServiceLaunch) -> LaunchOutcome {
        self.inner.start_service(launch)
    }

    fn describe(&self) -> &'static str {
        self.inner.describe()
    }
}

/// Whether `supervisor` is the one that starts a worker as a unit of the user manager.
#[cfg(target_os = "linux")]
fn asks_a_user_manager(supervisor: &dyn WorkerSupervisor) -> bool {
    supervisor.describe() == kr_controller::supervision::SystemdSupervisor::new().describe()
}

/// No other platform's supervisor is asked about a launch again.
#[cfg(not(target_os = "linux"))]
fn asks_a_user_manager(_supervisor: &dyn WorkerSupervisor) -> bool {
    false
}

/// What the user manager says of the unit `label`: nothing when it did not answer by `deadline`, or
/// when a look found the unit and a later one did not; otherwise the process the unit runs, or none
/// when the first look does not find the unit. A unit that is there and runs no process yet is
/// asked about again.
#[cfg(target_os = "linux")]
fn unit_main_process(label: &str, deadline: std::time::Instant) -> Option<Option<u32>> {
    let unit = format!("{label}.service");
    let mut seen = false;
    loop {
        let shown =
            systemctl_user_until(&["show", "--property=LoadState,MainPID", &unit], deadline)?;
        let property = |name: &str| {
            shown
                .lines()
                .find_map(|line| line.strip_prefix(name)?.strip_prefix('='))
        };
        if property("LoadState") == Some("not-found") {
            return if seen { None } else { Some(None) };
        }
        seen = true;
        if let Some(pid) = property("MainPID")
            .and_then(|pid| pid.parse::<u32>().ok())
            .filter(|pid| *pid != 0)
        {
            return Some(Some(pid));
        }
        if std::time::Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
}

/// What `systemctl --user <arguments>` prints: waited for until `deadline`, and asked again after a
/// short pause when it fails, while time is left.
#[cfg(target_os = "linux")]
fn systemctl_user_until(arguments: &[&str], deadline: std::time::Instant) -> Option<String> {
    loop {
        let mut child = std::process::Command::new("systemctl")
            .arg("--user")
            .args(arguments)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .ok()?;
        let printed = child.stdout.take().map(|mut stdout| {
            std::thread::spawn(move || {
                let mut text = String::new();
                let _ = std::io::Read::read_to_string(&mut stdout, &mut text);
                text
            })
        });
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break Some(status),
                Ok(None) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
            }
        };
        let text = printed.and_then(|reader| reader.join().ok());
        match status {
            Some(status) if status.success() => return text,
            None => return None,
            Some(_) if std::time::Instant::now() >= deadline => return None,
            Some(_) => std::thread::sleep(std::time::Duration::from_millis(250)),
        }
    }
}

/// Where no user manager is asked, a launch is as the platform's supervisor made it.
#[cfg(not(target_os = "linux"))]
fn unit_main_process(_label: &str, _deadline: std::time::Instant) -> Option<Option<u32>> {
    None
}

/// [`working_host`] with the supervisor wrapped by `wrap`, which sits between the daemon and the
/// tree's own.
async fn working_host_through(
    wrap: impl FnOnce(Box<dyn WorkerSupervisor>) -> Box<dyn WorkerSupervisor>,
) -> Host {
    working_host_through_on(Clocks::system(), wrap).await
}

/// [`working_host_through`] on the clocks the test gives the daemon.
async fn working_host_through_on(
    clocks: Clocks,
    wrap: impl FnOnce(Box<dyn WorkerSupervisor>) -> Box<dyn WorkerSupervisor>,
) -> Host {
    let temp = teardown::Tree::create();
    let worker = temp.root().join("kr-worker");
    kr_ipc::testing::place_and_start_once(&beside_this_test("kr-worker"), &worker, &["--version"]);
    working_host_on_clocks(temp, clocks, wrap).await
}

/// A daemon with real sessions on a tree that already holds its worker program.
async fn working_host_on(
    temp: teardown::Tree,
    wrap: impl FnOnce(Box<dyn WorkerSupervisor>) -> Box<dyn WorkerSupervisor>,
) -> Host {
    working_host_on_clocks(temp, Clocks::system(), wrap).await
}

/// [`working_host_on`] on the clocks the test gives the daemon.
async fn working_host_on_clocks(
    temp: teardown::Tree,
    clocks: Clocks,
    wrap: impl FnOnce(Box<dyn WorkerSupervisor>) -> Box<dyn WorkerSupervisor>,
) -> Host {
    let environment = temp.environment();
    let environment_id = temp.environment_id();
    let worker = temp.root().join("kr-worker");
    let supervisor = wrap(Box::new(Patient {
        inner: temp.supervisor(kr_controller::supervision::detect(&environment, &worker)),
    }));
    // Its sessions run a login shell: they are given a home inside the tree, not the person's.
    let started = StartedEnvironment::within(temp.root());
    let controller = start_daemon_with(
        &environment,
        environment_id,
        clocks,
        supervisor,
        worker,
        &started,
    )
    .await
    .unwrap_or_else(|error| panic!("the daemon starts: {error}"));
    let endpoint = environment.controller_endpoint().expect("an endpoint");
    let listener = Listener::bind(&endpoint).expect("binds the endpoint");
    let clients = tokio::spawn(Arc::clone(&controller).serve_clients(listener));
    let rendezvous = Listener::bind(&environment.rendezvous_endpoint().expect("an endpoint"))
        .expect("binds the rendezvous");
    let rendezvous = tokio::spawn(Arc::clone(&controller).serve_rendezvous(rendezvous));
    Host {
        _temp: temp,
        controller,
        environment_id,
        endpoint,
        clients,
        _rendezvous: Some(rendezvous),
        work: tempfile::TempDir::new().expect("a working directory on the internal disk"),
    }
}

/// A daemon that runs on a runtime of its own, so that ending the runtime ends every task the
/// daemon has begun, as the end of its process would, while the workers it started go on.
struct Apart {
    stop: Option<std::sync::mpsc::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Apart {
    /// Ends the daemon's runtime and waits for it to be gone.
    fn end(mut self) {
        drop(self.stop.take());
        if let Some(thread) = self.thread.take() {
            thread.join().expect("the daemon's runtime ended");
        }
    }
}

/// [`working_host`] whose daemon runs apart.
async fn working_host_apart() -> (Host, Apart) {
    working_host_apart_started_by(kr_controller::supervision::detect).await
}

/// [`working_host_apart`] whose daemon starts its workers through the supervisor `supervisor`
/// makes, which the host the test runs on would otherwise choose.
async fn working_host_apart_started_by(
    supervisor: fn(&kr_ipc::paths::EnvironmentPaths, &std::path::Path) -> Box<dyn WorkerSupervisor>,
) -> (Host, Apart) {
    let temp = teardown::Tree::create();
    let environment = temp.environment();
    let environment_id = temp.environment_id();
    let worker = temp.root().join("kr-worker");
    kr_ipc::testing::place_and_start_once(&beside_this_test("kr-worker"), &worker, &["--version"]);
    let supervisor = Box::new(Patient {
        inner: temp.supervisor(supervisor(&environment, &worker)),
    });
    let started_environment = StartedEnvironment::within(temp.root());
    let (ready_sender, ready) = std::sync::mpsc::channel();
    let (stop, stopped) = std::sync::mpsc::channel::<()>();
    let thread = std::thread::spawn({
        let environment = environment.clone();
        move || {
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(4)
                .enable_all()
                .build()
                .expect("a runtime for the daemon");
            let started = runtime.block_on(async {
                let controller = start_daemon_with(
                    &environment,
                    environment_id,
                    Clocks::system(),
                    supervisor,
                    worker,
                    &started_environment,
                )
                .await
                .unwrap_or_else(|error| panic!("the daemon starts: {error}"));
                let endpoint = environment.controller_endpoint().expect("an endpoint");
                let clients = tokio::spawn(
                    Arc::clone(&controller)
                        .serve_clients(Listener::bind(&endpoint).expect("binds the endpoint")),
                );
                let rendezvous = tokio::spawn(
                    Arc::clone(&controller).serve_rendezvous(
                        Listener::bind(&environment.rendezvous_endpoint().expect("an endpoint"))
                            .expect("binds the rendezvous"),
                    ),
                );
                (controller, endpoint, clients, rendezvous)
            });
            ready_sender.send(started).expect("the test is waiting");
            // Until the test lets go, and then the runtime goes with every task it holds.
            let _ = stopped.recv();
            drop(runtime);
        }
    });
    let (controller, endpoint, clients, rendezvous) = ready.recv().expect("the daemon started");
    (
        Host {
            _temp: temp,
            controller,
            environment_id,
            endpoint,
            clients,
            _rendezvous: Some(rendezvous),
            work: tempfile::TempDir::new().expect("a working directory on the internal disk"),
        },
        Apart {
            stop: Some(stop),
            thread: Some(thread),
        },
    )
}

/// Ends the daemon that runs apart and starts another on the same tree, as a restart does: the
/// workers it started go on running, and the new daemon finds them.
async fn restarted(host: Host, apart: Apart) -> Host {
    restarted_after(host, apart, |_| ()).await
}

/// [`restarted`], with something done to the environment while no daemon runs on it.
async fn restarted_after(
    host: Host,
    apart: Apart,
    between: impl FnOnce(&kr_ipc::paths::EnvironmentPaths),
) -> Host {
    let Host {
        _temp,
        controller,
        work,
        ..
    } = host;
    drop(controller);
    apart.end();
    between(&_temp.environment());
    // The repositories and workspaces the test made are in the working directory, and the new
    // daemon finds them where they were.
    let mut restarted = working_host_on(_temp, |supervisor| supervisor).await;
    restarted.work = work;
    restarted
}

/// Starts a daemon on an environment and on `clocks`, waiting out one that is still letting go of
/// the environment ([`kr_controller::testing::taken_over`]).
async fn start_daemon(
    environment: &kr_ipc::paths::EnvironmentPaths,
    environment_id: EnvironmentId,
    clocks: Clocks,
    started: &StartedEnvironment,
) -> kr_controller::error::Result<Arc<Controller>> {
    start_daemon_with(
        environment,
        environment_id,
        clocks,
        Box::new(RefusingSupervisor),
        PathBuf::from("/nonexistent/kr-worker"),
        started,
    )
    .await
}

/// Starts a daemon on an environment, on `clocks`, launching workers through `supervisor`, and
/// gives it the host environment of `started`, so that every session it starts has a home inside
/// the case's own tree. The daemon reads its environment once, at the start, so the setter runs
/// before any client endpoint exists.
async fn start_daemon_with(
    environment: &kr_ipc::paths::EnvironmentPaths,
    environment_id: EnvironmentId,
    clocks: Clocks,
    supervisor: Box<dyn WorkerSupervisor>,
    worker_program: PathBuf,
    started: &StartedEnvironment,
) -> kr_controller::error::Result<Arc<Controller>> {
    let supervisor = std::sync::Mutex::new(Some(supervisor));
    let controller = kr_controller::testing::taken_over(|| {
        let secrets = environment.secrets_dir();
        kr_controller::testing::with_git_read_bound(
            kr_controller::testing::HUNG_GIT_READ,
            Controller::start_on_clocks(
                ControllerSetup {
                    paths: environment.clone(),
                    environment_id,
                    identity: Box::new(move || {
                        let store = open_store_in(&secrets)
                            .expect("a secret store for the test environment");
                        Ok(
                            ControllerIdentity::open(store.store.as_ref(), environment_id, false)
                                .expect("an identity"),
                        )
                    }),
                    secret_store: StoreSelection::File,
                    boot_identity: kr_ipc::identity::boot_identity().expect("a boot identity"),
                    supervisor: supervisor
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .take()
                        .unwrap_or_else(|| Box::new(RefusingSupervisor)),
                    worker_program: worker_program.clone(),
                    build_id: build(),
                    release: "0".to_owned(),
                    shell_packages: None,
                    terminal: Box::new(kr_controller::supervision::NoTerminal),
                },
                clocks.clone(),
            ),
        )
    })
    .await?;
    controller.set_host_environment(started.host_variables());
    Ok(controller)
}

async fn client(host: &Host) -> LocalClient {
    LocalClient::connect(&host.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects to the control endpoint")
}

fn typed<T: kr_protocol::wire::WireMessage>(value: &ParamsValue) -> T {
    value.to_typed().expect("a result of the declared shape")
}

fn failure(outcome: std::result::Result<ParamsValue, ProtocolError>) -> ProtocolError {
    outcome.expect_err("this call is refused")
}

/// Runs installed Git directly, to build a repository for the daemon to find.
fn git_raw<I: IntoIterator<Item = S>, S: AsRef<std::ffi::OsStr>>(directory: &Path, arguments: I) {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(directory)
        .arg("-c")
        .arg("user.name=KalaReach Fixture")
        .arg("-c")
        .arg("user.email=fixture@example.invalid")
        .arg("-c")
        .arg("commit.gpgSign=false")
        .args(arguments)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env("LC_ALL", "C")
        .output()
        .expect("installed Git runs");
    assert!(
        output.status.success(),
        "the fixture could not be built: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// A repository with one commit and one later edit.
fn repository(parent: &Path, name: &str) -> PathBuf {
    let path = parent.join(name);
    std::fs::create_dir_all(&path).expect("a directory for the repository");
    git_raw(&path, ["init", "--initial-branch=main"]);
    std::fs::write(path.join("README.md"), "a repository\n").expect("a tracked file");
    git_raw(&path, ["add", "-A"]);
    git_raw(&path, ["commit", "-m", "the first commit"]);
    std::fs::write(path.join("README.md"), "changed after the commit\n").expect("a dirty file");
    path
}

fn include_everything() -> InclusionPolicy {
    InclusionPolicy {
        dirty_files: InclusionChoice::Include,
        untracked_files: InclusionChoice::Include,
        submodules: InclusionChoice::Include,
        binary_files: InclusionChoice::Include,
        generated_artefacts: InclusionChoice::Include,
    }
}

fn workflow_id(value: u8) -> WorkflowId {
    WorkflowId::new(Uuid::from_bytes([value; 16]))
}

fn grant_id(value: u8) -> GrantId {
    GrantId::new(Uuid::from_bytes([value; 16]))
}

/// A one-node definition, with the node the caller gave it.
fn definition(
    id: WorkflowId,
    grant: GrantId,
    name: &str,
    node: WorkflowNode,
) -> WorkflowDefinition {
    WorkflowDefinition {
        workflow_id: id,
        revision: U64::new(1),
        name: name.to_owned(),
        description: Nullable::null(),
        trigger: WorkflowTrigger {
            event_type: "manual".to_owned(),
        },
        resource_scope: WorkflowResourceScope::default(),
        nodes: vec![node],
        edges: Vec::new(),
        deadlines: WorkflowDeadlines::default(),
        grant_reference: grant,
        enabled: false,
        explicit_recurrence: false,
    }
}

/// The complete parameters of a test node: a suite, and the version its result binds to.
fn tests_params() -> String {
    serde_json::to_string(&kr_protocol::automation::RunTestsParams {
        suite: "unit".to_owned(),
        version: kr_protocol::changeset::VersionRef {
            change_set_id: kr_protocol::ids::ChangeSetId::new(Uuid::from_bytes([0x5d; 16])),
            version: kr_protocol::ids::ChangeSetVersion::new(1),
        },
    })
    .expect("a test node's typed parameters")
}

/// The parameters of a capture node: the change-set method's own typed parameters.
fn capture_node(workspace_id: WorkspaceId) -> WorkflowNode {
    let params = ChangesetCaptureParams {
        workspace_id,
        change_set_id: Nullable::null(),
        label: "the workflow's reading".to_owned(),
        policy: include_everything(),
        grant: FileGrant::default(),
        quiescence_declared: false,
        required_consistency: Nullable::null(),
        pin: false,
        session_id: Nullable::null(),
        workflow_run_id: Nullable::null(),
        note: "captured by an automation run".to_owned(),
    };
    WorkflowNode {
        node_id: "capture".to_owned(),
        action_kind: WorkflowActionKind::CaptureChangeset,
        action_params: serde_json::to_string(&params).expect("the node's typed parameters"),
        declared_environment: Nullable::null(),
    }
}

async fn install(
    control: &mut LocalClient,
    host: &Host,
    document: &WorkflowDefinition,
) -> WorkflowInstallResult {
    typed(
        &control
            .mutate(
                Method::WorkflowInstall,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget::environment(host.environment_id),
                &WorkflowInstallParams {
                    workflow_id: document.workflow_id,
                    revision: document.revision,
                    definition: document.clone(),
                    grant_reference: document.grant_reference,
                },
            )
            .await
            .expect("the call reaches the daemon")
            .expect("workflow.install succeeds"),
    )
}

/// The refusal a mutation is answered with.
async fn refused_mutation<P: serde::Serialize + ?Sized>(
    control: &mut LocalClient,
    host: &Host,
    method: Method,
    params: &P,
) -> ProtocolError {
    failure(
        control
            .mutate(
                method,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget::environment(host.environment_id),
                params,
            )
            .await
            .expect("the call reaches the daemon"),
    )
}

async fn enable(
    control: &mut LocalClient,
    host: &Host,
    document: &WorkflowDefinition,
) -> WorkflowEnableResult {
    typed(
        &control
            .mutate(
                Method::WorkflowEnable,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget::environment(host.environment_id),
                &WorkflowEnableParams {
                    workflow_id: document.workflow_id,
                    revision: document.revision,
                },
            )
            .await
            .expect("the call reaches the daemon")
            .expect("workflow.enable succeeds"),
    )
}

async fn start(
    control: &mut LocalClient,
    host: &Host,
    document: &WorkflowDefinition,
    event_id: &str,
) -> std::result::Result<ParamsValue, ProtocolError> {
    control
        .mutate(
            Method::WorkflowRun,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(host.environment_id),
            &WorkflowRunParams {
                workflow_id: document.workflow_id,
                revision: document.revision,
                event_id: event_id.to_owned(),
                event_type: "manual".to_owned(),
                event_payload: Nullable::null(),
            },
        )
        .await
        .expect("the call reaches the daemon")
}

/// KR-REQ-23.52, KR-REQ-18.04 and KR-REQ-25.19: the five methods reach the service through the
/// daemon's own admission path, the run carries out a real host action, and the version it
/// produces names the run that asked for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_automation_run_captures_a_change_set_and_the_version_names_the_run() {
    let host = host().await;
    let mut control = client(&host).await;
    let workspace = adopted_workspace(&mut control, host.environment_id, host.work()).await;
    an_automation_run_captures_a_change_set_in(&mut control, &host, workspace).await;
    host.clients.abort();
}

/// Adopts a repository with an edit in it, built under `work`, and returns the workspace over it.
async fn adopted_workspace(
    control: &mut LocalClient,
    environment_id: EnvironmentId,
    work: &Path,
) -> WorkspaceId {
    adopted_project(control, environment_id, work).await.1
}

/// Adopts a repository with an edit in it, built under `work`, selects the user's own tree as a
/// workspace, and returns the project and that workspace.
async fn adopted_project(
    control: &mut LocalClient,
    environment_id: EnvironmentId,
    work: &Path,
) -> (kr_protocol::ids::ProjectRepositoryId, WorkspaceId) {
    let _source = repository(work, "source");

    let adopted: ProjectAdoptResult = typed(
        &control
            .mutate(
                Method::ProjectAdopt,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget::environment(environment_id),
                &ProjectAdoptParams {
                    destination: DestinationRequest {
                        environment_id,
                        parent: DestinationParent::Host {
                            path: work.display().to_string(),
                        },
                        name: "source".to_owned(),
                    },
                    label: "source".to_owned(),
                    flow: AdoptionFlow::ExistingCheckout,
                },
            )
            .await
            .expect("the call reaches the daemon")
            .expect("project.adopt succeeds"),
    );
    let created: WorkspaceCreateResult = typed(
        &control
            .mutate(
                Method::WorkspaceCreate,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget::environment(environment_id),
                &WorkspaceCreateParams {
                    project_repository_id: adopted.project.project_repository_id,
                    label: "the user's own tree".to_owned(),
                    kind: WorkspaceKind::SharedExisting,
                    isolation: Nullable::null(),
                    policy: include_everything(),
                    base_revision: Nullable::null(),
                    base_change_set_id: Nullable::null(),
                    destination: Nullable::null(),
                    preview_only: false,
                },
            )
            .await
            .expect("the call reaches the daemon")
            .expect("workspace.create succeeds"),
    );
    (
        adopted.project.project_repository_id,
        created
            .workspace
            .0
            .expect("a creation returns the workspace")
            .workspace_id,
    )
}

async fn an_automation_run_captures_a_change_set_in(
    control: &mut LocalClient,
    host: &Host,
    workspace: WorkspaceId,
) {
    host.issue(grant_id(1), &[ActionRight::ChangesetCreate]);
    let document = definition(
        workflow_id(1),
        grant_id(1),
        "capture-on-trigger",
        capture_node(workspace),
    );

    let installed = install(control, host, &document).await;
    assert_eq!(installed.revision.get(), 1);

    // A revision installs disabled, whatever the document said, because enabling is its own
    // authorised method.
    let refused = failure(start(control, host, &document, "evt-before-enable").await);
    assert_eq!(refused.code, ErrorCode::PluginDisabled, "{refused:?}");

    let enabled = enable(control, host, &document).await;
    assert!(enabled.enabled);

    let run: WorkflowRunResult = typed(
        &start(control, host, &document, "evt-1")
            .await
            .expect("workflow.run succeeds"),
    );
    assert_eq!(run.status, WorkflowRunStatus::Completed, "{run:?}");
    assert_eq!(run.depth.get(), 1, "an external trigger starts a chain");

    // The same event again is one trigger arriving twice, and it produces no second run.
    let repeat = failure(start(control, host, &document, "evt-1").await);
    assert_eq!(repeat.code, ErrorCode::IdConflict, "{repeat:?}");

    // `workflow.read` answers about the revision it was asked about, with the run and its receipt.
    let read: WorkflowReadResult = typed(
        &control
            .request(
                Method::WorkflowRead,
                &WorkflowReadParams {
                    workflow_id: Nullable::some(document.workflow_id),
                    revision: Nullable::some(document.revision),
                    run_id: Nullable::some(run.run_id),
                    causal_root_id: Nullable::some(run.causal_root_id),
                },
            )
            .await
            .expect("the call reaches the daemon")
            .expect("workflow.read succeeds"),
    );
    assert_eq!(read.definitions.len(), 1);
    assert_eq!(read.runs.len(), 1, "one trigger, one run");
    assert_eq!(read.node_receipts.len(), 1);
    assert_eq!(read.node_receipts[0].status, NodeStatus::Success);
    assert!(
        read.remaining_causal_budget.0.is_some(),
        "the chain this run belongs to has a budget"
    );

    // The capture really happened, and the version it produced names the run that asked for it.
    let captured = read.node_receipts[0]
        .output
        .0
        .as_ref()
        .expect("the receipt carries what the action produced");
    assert_eq!(
        captured.action_kind(),
        WorkflowActionKind::CaptureChangeset,
        "{captured:?}"
    );

    let change_sets: ChangesetReadResult = typed(
        &control
            .request(
                Method::ChangesetRead,
                &ChangesetReadParams {
                    change_set_id: first_change_set(captured),
                    version: Nullable::null(),
                },
            )
            .await
            .expect("the call reaches the daemon")
            .expect("changeset.read succeeds"),
    );
    assert_eq!(
        change_sets.version.provenance.workflow_run_id.0,
        Some(run.run_id),
        "the version records the run that captured it"
    );
    assert_eq!(change_sets.version.provenance.method, "changeset.capture");
    // The workflow asked for a reservation and was refused one, so the version says it was read
    // file by file from a live tree and claims no quiesced or point-in-time tree.
    assert_eq!(
        change_sets.version.consistency,
        kr_protocol::changeset::SourceConsistency::PerFileCapture
    );
    assert!(
        change_sets
            .version
            .consistency_detail
            .contains("could not be reserved"),
        "{}",
        change_sets.version.consistency_detail
    );

    // A second workflow materialises the exact version the first one captured. Its node's
    // parameters are `changeset.materialize`'s own, so what installs is what runs.
    host.issue(grant_id(10), &[ActionRight::WorkspaceManage]);
    let materialise_params = kr_protocol::changeset::ChangesetMaterializeParams {
        change_set_id: change_sets.version.change_set_id,
        version: change_sets.version.version,
        purpose: kr_protocol::changeset::MaterialisationPurpose::Test,
        label: "the run's own copy".to_owned(),
    };
    let materialise_document = definition(
        workflow_id(10),
        grant_id(10),
        "materialise-for-tests",
        WorkflowNode {
            node_id: "materialise".to_owned(),
            action_kind: WorkflowActionKind::MaterializeChangeset,
            action_params: serde_json::to_string(&materialise_params)
                .expect("the node's typed parameters"),
            declared_environment: Nullable::null(),
        },
    );
    install(control, host, &materialise_document).await;
    enable(control, host, &materialise_document).await;
    let materialised: WorkflowRunResult = typed(
        &start(control, host, &materialise_document, "evt-materialise")
            .await
            .expect("the materialisation run succeeds"),
    );
    assert_eq!(
        materialised.status,
        WorkflowRunStatus::Completed,
        "{materialised:?}"
    );

    // A definition scoped to another workspace cannot read this one's work through a version
    // identifier. The version names the workspace it was captured from, and the host compares the
    // two where the effect would begin: the run pauses and nothing is materialised.
    host.issue(grant_id(11), &[ActionRight::WorkspaceManage]);
    let mut elsewhere = definition(
        workflow_id(11),
        grant_id(11),
        "materialise-from-elsewhere",
        WorkflowNode {
            node_id: "materialise".to_owned(),
            action_kind: WorkflowActionKind::MaterializeChangeset,
            action_params: serde_json::to_string(&materialise_params)
                .expect("the node's typed parameters"),
            declared_environment: Nullable::null(),
        },
    );
    elsewhere.resource_scope = WorkflowResourceScope {
        workspace_id: Nullable::some(WorkspaceId::new(Uuid::from_bytes([0x5c; 16]))),
        ..WorkflowResourceScope::default()
    };
    install(control, host, &elsewhere).await;
    enable(control, host, &elsewhere).await;
    let refused = failure(start(control, host, &elsewhere, "evt-elsewhere").await);
    assert_eq!(refused.code, ErrorCode::PermissionDenied, "{refused:?}");
    assert!(refused.message.contains("workspace"), "{refused:?}");
    let read_elsewhere: WorkflowReadResult = typed(
        &control
            .request(
                Method::WorkflowRead,
                &WorkflowReadParams {
                    workflow_id: Nullable::some(elsewhere.workflow_id),
                    revision: Nullable::some(elsewhere.revision),
                    run_id: Nullable::null(),
                    causal_root_id: Nullable::null(),
                },
            )
            .await
            .expect("the call reaches the daemon")
            .expect("workflow.read succeeds"),
    );
    assert_eq!(read_elsewhere.runs[0].status, WorkflowRunStatus::Paused);

    // `workflow.pause` stops the revision, and a later trigger is refused for that reason.
    let paused: WorkflowPauseResult = typed(
        &control
            .mutate(
                Method::WorkflowPause,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget::environment(host.environment_id),
                &WorkflowPauseParams {
                    workflow_id: document.workflow_id,
                    revision: document.revision,
                    reason: Nullable::some("the person stopped it".to_owned()),
                },
            )
            .await
            .expect("the call reaches the daemon")
            .expect("workflow.pause succeeds"),
    );
    assert!(paused.paused);
    let after_pause = failure(start(control, host, &document, "evt-2").await);
    assert_eq!(
        after_pause.code,
        ErrorCode::PluginDisabled,
        "{after_pause:?}"
    );
}

/// Reads the change-set identifier out of what the capture node produced.
fn first_change_set(output: &kr_protocol::automation::NodeOutput) -> kr_protocol::ids::ChangeSetId {
    match output {
        kr_protocol::automation::NodeOutput::CaptureChangeset { version } => version.change_set_id,
        other => panic!("a capture produces a captured version, not {other:?}"),
    }
}

/// KR-REQ-19.04: the grant a definition names is this host's, and a revoked one runs nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_revoked_grant_runs_no_workflow() {
    let host = host().await;
    let mut control = client(&host).await;

    host.issue(grant_id(2), &COMMAND_RIGHTS);
    let document = definition(
        workflow_id(2),
        grant_id(2),
        "tests-on-completion",
        WorkflowNode {
            node_id: "tests".to_owned(),
            action_kind: WorkflowActionKind::RunTests,
            action_params: tests_params(),
            declared_environment: Nullable::null(),
        },
    );
    install(&mut control, &host, &document).await;
    enable(&mut control, &host, &document).await;

    host.controller
        .sharing()
        .grants()
        .revoke(grant_id(2), 2_000, || Ok(()))
        .expect("the grant is withdrawn");

    let refused = failure(start(&mut control, &host, &document, "evt-1").await);
    assert_eq!(refused.code, ErrorCode::PermissionDenied, "{refused:?}");
    assert!(refused.message.contains("revoked"), "{refused:?}");

    host.clients.abort();
}

/// The rights a review node asks for: terminal input, creating and closing a session, managing a
/// workspace, prompting the agent and viewing a session.
const REVIEW_RIGHTS: [ActionRight; 6] = [
    ActionRight::TerminalInput,
    ActionRight::SessionCreate,
    ActionRight::SessionClose,
    ActionRight::WorkspaceManage,
    ActionRight::AgentPrompt,
    ActionRight::SessionView,
];

/// The complete parameters of a review node: the reviewer, the version it reads and what it is
/// asked.
fn review_params() -> String {
    serde_json::to_string(&kr_protocol::automation::RequestReviewParams {
        reviewer_id: kr_protocol::ids::PluginId::new("kalareach/reviewer").expect("a plugin"),
        version: kr_protocol::changeset::VersionRef {
            change_set_id: kr_protocol::ids::ChangeSetId::new(Uuid::from_bytes([0x5d; 16])),
            version: kr_protocol::ids::ChangeSetVersion::new(1),
        },
        workspace: WorkspaceKind::Isolated,
        instructions: kr_protocol::agent::PromptText::new("review this").expect("a prompt"),
    })
    .expect("a review node's typed parameters")
}

/// A node whose kind this host cannot carry out fails. It never reports success for work nobody
/// did, and it never reports an outcome nobody can establish either: nothing was dispatched, and
/// nothing was made on the way to refusing it, no session and no materialisation.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_node_this_host_cannot_carry_out_fails_rather_than_succeeding() {
    let host = host().await;
    let mut control = client(&host).await;

    host.issue(grant_id(3), &REVIEW_RIGHTS);
    let document = definition(
        workflow_id(3),
        grant_id(3),
        "review-on-completion",
        WorkflowNode {
            node_id: "review".to_owned(),
            action_kind: WorkflowActionKind::RequestReview,
            action_params: review_params(),
            declared_environment: Nullable::null(),
        },
    );
    install(&mut control, &host, &document).await;
    enable(&mut control, &host, &document).await;

    let run: WorkflowRunResult = typed(
        &start(&mut control, &host, &document, "evt-1")
            .await
            .expect("the run is admitted"),
    );
    assert_eq!(run.status, WorkflowRunStatus::Failed, "{run:?}");

    let read: WorkflowReadResult = typed(
        &control
            .request(
                Method::WorkflowRead,
                &WorkflowReadParams {
                    workflow_id: Nullable::some(document.workflow_id),
                    revision: Nullable::some(document.revision),
                    run_id: Nullable::some(run.run_id),
                    causal_root_id: Nullable::null(),
                },
            )
            .await
            .expect("the call reaches the daemon")
            .expect("workflow.read succeeds"),
    );
    assert_eq!(read.node_receipts[0].status, NodeStatus::Failed);
    assert!(
        read.node_receipts[0].output.0.is_none(),
        "a refused dispatch produced no output"
    );

    host.clients.abort();
}

/// KR-REQ-19.04: a replayed mutation is answered from what the first attempt came to, not
/// performed again.
///
/// Section 23 gives these four methods `ACTION` idempotency. Without a record of what an action
/// identifier already did, a replayed enable would undo a pause decided after it, and a replayed
/// run would be a second run under a different event.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_replayed_mutation_is_answered_from_its_record() {
    let host = host().await;
    let mut control = client(&host).await;

    host.issue(grant_id(4), &COMMAND_RIGHTS);
    let document = definition(
        workflow_id(4),
        grant_id(4),
        "replayed",
        WorkflowNode {
            node_id: "tests".to_owned(),
            action_kind: WorkflowActionKind::RunTests,
            action_params: tests_params(),
            declared_environment: Nullable::null(),
        },
    );
    install(&mut control, &host, &document).await;

    // One enable, submitted twice under one action identifier, with a pause in between.
    let enable_action = ActionId::new(kr_ipc::new_uuid());
    let enable_params = WorkflowEnableParams {
        workflow_id: document.workflow_id,
        revision: document.revision,
    };
    let first: WorkflowEnableResult = typed(
        &control
            .mutate(
                Method::WorkflowEnable,
                enable_action,
                ActionTarget::environment(host.environment_id),
                &enable_params,
            )
            .await
            .expect("the call reaches the daemon")
            .expect("workflow.enable succeeds"),
    );
    assert!(first.enabled);

    control
        .mutate(
            Method::WorkflowPause,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(host.environment_id),
            &WorkflowPauseParams {
                workflow_id: document.workflow_id,
                revision: document.revision,
                reason: Nullable::null(),
            },
        )
        .await
        .expect("the call reaches the daemon")
        .expect("workflow.pause succeeds");

    // The replay returns the first result and changes nothing: the revision stays paused.
    let replayed: WorkflowEnableResult = typed(
        &control
            .mutate(
                Method::WorkflowEnable,
                enable_action,
                ActionTarget::environment(host.environment_id),
                &enable_params,
            )
            .await
            .expect("the call reaches the daemon")
            .expect("the replay is answered from its record"),
    );
    assert_eq!(replayed, first);
    let refused = failure(start(&mut control, &host, &document, "evt-1").await);
    assert_eq!(
        refused.code,
        ErrorCode::PluginDisabled,
        "a replayed enable did not undo the pause: {refused:?}"
    );

    // The same identifier carrying something else is a reused identifier, not a repeat.
    let reused = failure(
        control
            .mutate(
                Method::WorkflowEnable,
                enable_action,
                ActionTarget::environment(host.environment_id),
                &WorkflowEnableParams {
                    workflow_id: document.workflow_id,
                    revision: U64::new(2),
                },
            )
            .await
            .expect("the call reaches the daemon"),
    );
    assert_eq!(reused.code, ErrorCode::IdConflict, "{reused:?}");

    host.clients.abort();
}

/// KR-REQ-19.04: a repeat of an automation action whose record cannot be read is told that what
/// became of the action is not known. The journal holds the record of every action it performed, so
/// one it cannot read is not one that holds none: the action may have been carried out, and a
/// transient word would say that it was not. Once the record can be read the repeat is answered
/// from it, and the action is not performed again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_repeat_whose_record_in_the_journal_cannot_be_read_is_told_the_outcome_is_unknown() {
    let host = host().await;
    let mut control = client(&host).await;

    host.issue(grant_id(6), &COMMAND_RIGHTS);
    let document = definition(
        workflow_id(6),
        grant_id(6),
        "asked when the journal cannot be read",
        WorkflowNode {
            node_id: "tests".to_owned(),
            action_kind: WorkflowActionKind::RunTests,
            action_params: tests_params(),
            declared_environment: Nullable::null(),
        },
    );
    let original = control
        .compose(
            Method::WorkflowInstall,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(host.environment_id),
            &WorkflowInstallParams {
                workflow_id: document.workflow_id,
                revision: document.revision,
                definition: document.clone(),
                grant_reference: document.grant_reference,
            },
        )
        .await
        .expect("the mutation is composed");
    let first: WorkflowInstallResult = typed(
        &control
            .repeat(&original)
            .await
            .expect("the call reaches the daemon")
            .expect("the workflow is installed"),
    );

    // The table that holds the record of every action is moved aside, as a journal that fails to
    // read it would leave it.
    let journal = rusqlite::Connection::open(
        host._temp
            .environment()
            .state_dir()
            .join(kr_automation::store::WORKFLOW_DB_NAME),
    )
    .expect("opens the workflow journal beside the daemon's own handle");
    journal
        .busy_timeout(std::time::Duration::from_secs(30))
        .expect("a busy timeout");
    journal
        .execute_batch("ALTER TABLE action_records RENAME TO action_records_aside;")
        .expect("the record cannot be read");
    let told = failure(
        client(&host)
            .await
            .repeat(&original)
            .await
            .expect("the call reaches the daemon"),
    );
    journal
        .execute_batch("ALTER TABLE action_records_aside RENAME TO action_records;")
        .expect("the record can be read again");
    assert_eq!(told.code, ErrorCode::OutcomeUnknown, "{told:?}");

    // A record whose answer is not text the journal can read is the same.
    let kept: String = journal
        .query_row(
            "SELECT result_json FROM action_records WHERE result_json IS NOT NULL",
            [],
            |row| row.get(0),
        )
        .expect("the action's answer");
    journal
        .execute("UPDATE action_records SET result_json = 'not json'", [])
        .expect("the answer cannot be read");
    let unreadable = failure(
        client(&host)
            .await
            .repeat(&original)
            .await
            .expect("the call reaches the daemon"),
    );
    assert_eq!(unreadable.code, ErrorCode::OutcomeUnknown, "{unreadable:?}");

    // A refusal the journal recorded is told as it was recorded, whatever its code: the repeat is
    // answered, and the host does not say it cannot read what it holds.
    journal
        .execute(
            "UPDATE action_records SET result_json = NULL, error_code = 'STORAGE_UNAVAILABLE',
                                       error_detail = 'the journal could not be written'",
            [],
        )
        .expect("the action is recorded as refused");
    let refused = failure(
        client(&host)
            .await
            .repeat(&original)
            .await
            .expect("the call reaches the daemon"),
    );
    journal
        .execute(
            "UPDATE action_records SET result_json = ?1, error_code = NULL, error_detail = NULL",
            [&kept],
        )
        .expect("the answer is restored");
    assert_eq!(refused.code, ErrorCode::StorageUnavailable, "{refused:?}");

    let again: WorkflowInstallResult = typed(
        &client(&host)
            .await
            .repeat(&original)
            .await
            .expect("the call reaches the daemon")
            .expect("the repeat is answered once the record can be read"),
    );
    assert_eq!(again, first);
    host.clients.abort();
}

/// KR-REQ-19.04: a repeat whose record the journal holds in a shape this build cannot make sense
/// of is told that what became of the action is not known. The record is not a refusal of the
/// argument, and it does not say the action was not performed: it says the host cannot read what
/// it kept. Four shapes are such a record: a row that says more than one thing about how the action
/// ended, a refusal under a code this build does not know, a run record under a method that starts
/// no run, and the record of a run the journal does not hold.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_repeat_whose_record_in_the_journal_makes_no_sense_is_told_the_outcome_is_unknown() {
    let host = host().await;
    let mut control = client(&host).await;

    host.issue(grant_id(7), &COMMAND_RIGHTS);
    let document = definition(
        workflow_id(7),
        grant_id(7),
        "asked when the journal holds a record that makes no sense",
        WorkflowNode {
            node_id: "tests".to_owned(),
            action_kind: WorkflowActionKind::RunTests,
            action_params: tests_params(),
            declared_environment: Nullable::null(),
        },
    );
    let installation = control
        .compose(
            Method::WorkflowInstall,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(host.environment_id),
            &WorkflowInstallParams {
                workflow_id: document.workflow_id,
                revision: document.revision,
                definition: document.clone(),
                grant_reference: document.grant_reference,
            },
        )
        .await
        .expect("the mutation is composed");
    let first: WorkflowInstallResult = typed(
        &control
            .repeat(&installation)
            .await
            .expect("the call reaches the daemon")
            .expect("the workflow is installed"),
    );
    let run = control
        .compose(
            Method::WorkflowRun,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(host.environment_id),
            &WorkflowRunParams {
                workflow_id: document.workflow_id,
                revision: document.revision,
                event_id: "event-1".to_owned(),
                event_type: "manual".to_owned(),
                event_payload: Nullable::null(),
            },
        )
        .await
        .expect("the run is composed");

    let journal = rusqlite::Connection::open(
        host._temp
            .environment()
            .state_dir()
            .join(kr_automation::store::WORKFLOW_DB_NAME),
    )
    .expect("opens the workflow journal beside the daemon's own handle");
    journal
        .busy_timeout(std::time::Duration::from_secs(30))
        .expect("a busy timeout");
    let (actor, kept): (String, String) = journal
        .query_row(
            "SELECT actor_id, result_json FROM action_records WHERE result_json IS NOT NULL",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("the installation's record");

    // The installation's record, made to say what no build writes.
    for (what, set) in [
        (
            "a refusal under a code this build does not know",
            "UPDATE action_records SET result_json = NULL, error_code = 'A_CODE_FROM_A_LATER_BUILD',
                                       error_detail = 'refused'",
        ),
        (
            "a run record under a method that starts no run",
            "UPDATE action_records SET result_json = NULL,
                                       run_id = '5c5c5c5c-5c5c-4c5c-8c5c-5c5c5c5c5c5c'",
        ),
    ] {
        journal.execute(set, []).expect("the record is made to say it");
        let told = failure(
            client(&host)
                .await
                .repeat(&installation)
                .await
                .expect("the call reaches the daemon"),
        );
        assert_eq!(told.code, ErrorCode::OutcomeUnknown, "{what}: {told:?}");
        journal
            .execute(
                "UPDATE action_records SET result_json = ?1, error_code = NULL,
                                           error_detail = NULL, run_id = NULL",
                [&kept],
            )
            .expect("the record is restored");
    }

    // A row that says two things about how the action ended. The table refuses to be written so,
    // and a table an earlier build made does not: it is put back as that build made it.
    journal
        .execute_batch(
            "ALTER TABLE action_records RENAME TO action_records_checked;
             CREATE TABLE action_records (
                actor_id TEXT NOT NULL,
                action_id TEXT NOT NULL,
                method TEXT NOT NULL,
                payload_digest BLOB NOT NULL,
                result_json TEXT,
                run_id TEXT,
                error_code TEXT,
                error_detail TEXT,
                recorded_at_ms INTEGER NOT NULL,
                PRIMARY KEY (actor_id, action_id)
             );
             INSERT INTO action_records SELECT * FROM action_records_checked;
             DROP TABLE action_records_checked;
             UPDATE action_records SET error_code = 'PERMISSION_DENIED', error_detail = 'no';",
        )
        .expect("the record is made to say two things");
    let doubled = failure(
        client(&host)
            .await
            .repeat(&installation)
            .await
            .expect("the call reaches the daemon"),
    );
    assert_eq!(doubled.code, ErrorCode::OutcomeUnknown, "{doubled:?}");
    journal
        .execute(
            "UPDATE action_records SET error_code = NULL, error_detail = NULL",
            [],
        )
        .expect("the record is restored");

    // The record of a run the journal does not hold: this action started it.
    let actor_id = kr_protocol::ids::ActorId::new(actor).expect("the actor the record names");
    let digest = kr_protocol::digest::mutation_digest(&run, &actor_id).expect("digests it");
    journal
        .execute(
            "INSERT INTO action_records (
                actor_id, action_id, method, payload_digest, result_json, run_id, error_code,
                error_detail, recorded_at_ms
            ) VALUES (?1, ?2, ?3, ?4, NULL, '5d5d5d5d-5d5d-4d5d-8d5d-5d5d5d5d5d5d', NULL, NULL, 1)",
            rusqlite::params![
                actor_id.as_str(),
                run.action_id.to_string(),
                Method::WorkflowRun.as_str(),
                digest.as_bytes().to_vec(),
            ],
        )
        .expect("the run's record is written");
    let missing = failure(
        client(&host)
            .await
            .repeat(&run)
            .await
            .expect("the call reaches the daemon"),
    );
    assert_eq!(missing.code, ErrorCode::OutcomeUnknown, "{missing:?}");

    let again: WorkflowInstallResult = typed(
        &client(&host)
            .await
            .repeat(&installation)
            .await
            .expect("the call reaches the daemon")
            .expect("the repeat is answered once the record makes sense"),
    );
    assert_eq!(again, first);
    host.clients.abort();
}

/// KR-REQ-19.04: a copy that meets, inside the journal's transaction, a record whose result is not
/// JSON of the method's type is told that what became of the action is not known. The door found no
/// record, so this is the service's own read of one another copy left meanwhile, and it is the same
/// as the door's: the result cannot be read back, and the action was performed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_copy_that_meets_a_result_it_cannot_read_where_the_action_is_performed_is_told_the_outcome_is_unknown()
 {
    let host = host().await;
    let mut control = client(&host).await;

    host.issue(grant_id(8), &COMMAND_RIGHTS);
    let document = definition(
        workflow_id(8),
        grant_id(8),
        "met when another copy left a result nobody can read",
        WorkflowNode {
            node_id: "tests".to_owned(),
            action_kind: WorkflowActionKind::RunTests,
            action_params: tests_params(),
            declared_environment: Nullable::null(),
        },
    );
    let params = WorkflowInstallParams {
        workflow_id: document.workflow_id,
        revision: document.revision,
        definition: document.clone(),
        grant_reference: document.grant_reference,
    };
    let first = control
        .compose(
            Method::WorkflowInstall,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(host.environment_id),
            &params,
        )
        .await
        .expect("the mutation is composed");
    control
        .repeat(&first)
        .await
        .expect("the call reaches the daemon")
        .expect("the workflow is installed");
    let second_action = ActionId::new(kr_ipc::new_uuid());
    let second = control
        .compose(
            Method::WorkflowInstall,
            second_action,
            ActionTarget::environment(host.environment_id),
            &params,
        )
        .await
        .expect("the mutation is composed");

    let journal = rusqlite::Connection::open(
        host._temp
            .environment()
            .state_dir()
            .join(kr_automation::store::WORKFLOW_DB_NAME),
    )
    .expect("opens the workflow journal beside the daemon's own handle");
    journal
        .busy_timeout(std::time::Duration::from_secs(30))
        .expect("a busy timeout");
    let actor: String = journal
        .query_row("SELECT actor_id FROM action_records", [], |row| row.get(0))
        .expect("the installation's record");
    let actor_id = kr_protocol::ids::ActorId::new(actor).expect("the actor the record names");
    let digest = kr_protocol::digest::mutation_digest(&second, &actor_id).expect("digests it");

    // The copy has looked for a record and found none; another copy then leaves one whose result is
    // not JSON.
    let (arrived, go) = host.controller.pause_retained_lookup();
    let sending = tokio::spawn(async move { control.repeat(&second).await });
    arrived.await.expect("the copy has looked for a record");
    journal
        .execute(
            "INSERT INTO action_records (
                actor_id, action_id, method, payload_digest, result_json, run_id, error_code,
                error_detail, recorded_at_ms
            ) VALUES (?1, ?2, ?3, ?4, 'not json', NULL, NULL, NULL, 1)",
            rusqlite::params![
                actor_id.as_str(),
                second_action.to_string(),
                Method::WorkflowInstall.as_str(),
                digest.as_bytes().to_vec(),
            ],
        )
        .expect("the other copy's record is written");
    let _ = go.send(());
    let told = failure(
        sending
            .await
            .expect("the copy ran")
            .expect("the call reaches the daemon"),
    );
    assert_eq!(told.code, ErrorCode::OutcomeUnknown, "{told:?}");
    host.clients.abort();
}

/// KR-REQ-19.04: a caller that lost its reply and asks again over a new connection is answered
/// from the record.
///
/// The retry is the original mutation, window and all, and the new connection holds a newer
/// window. The record is read before any freshness is considered, so the caller gets its own
/// result, and the run is not started a second time.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_repeat_over_a_new_connection_is_answered_from_its_record() {
    let host = host().await;
    let mut control = client(&host).await;

    host.issue(grant_id(5), &COMMAND_RIGHTS);
    let document = definition(
        workflow_id(5),
        grant_id(5),
        "asked twice",
        WorkflowNode {
            node_id: "tests".to_owned(),
            action_kind: WorkflowActionKind::RunTests,
            action_params: tests_params(),
            declared_environment: Nullable::null(),
        },
    );
    install(&mut control, &host, &document).await;
    enable(&mut control, &host, &document).await;

    let original = control
        .compose(
            Method::WorkflowRun,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(host.environment_id),
            &WorkflowRunParams {
                workflow_id: document.workflow_id,
                revision: document.revision,
                event_id: "evt-once".to_owned(),
                event_type: "manual".to_owned(),
                event_payload: Nullable::null(),
            },
        )
        .await
        .expect("the mutation is composed");
    let first: WorkflowRunResult = typed(
        &control
            .repeat(&original)
            .await
            .expect("the call reaches the daemon")
            .expect("the run is admitted"),
    );
    drop(control);

    let mut again = client(&host).await;
    let answered: WorkflowRunResult = typed(
        &again
            .repeat(&original)
            .await
            .expect("the call reaches the daemon")
            .expect("the repeat is answered from its record"),
    );
    assert_eq!(answered.run_id, first.run_id, "one action, one run");
    assert_eq!(answered.status, first.status);

    let read: WorkflowReadResult = typed(
        &again
            .request(
                Method::WorkflowRead,
                &WorkflowReadParams {
                    workflow_id: Nullable::some(document.workflow_id),
                    revision: Nullable::some(document.revision),
                    run_id: Nullable::null(),
                    causal_root_id: Nullable::null(),
                },
            )
            .await
            .expect("the call reaches the daemon")
            .expect("workflow.read succeeds"),
    );
    assert_eq!(read.runs.len(), 1, "the repeat started nothing");

    host.clients.abort();
}

/// KR-REQ-19.04: a grant stands only as this host's policy leaves it. One that claims an authority
/// revision this host never issued is refused before anything is installed, although its own
/// record says active.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_grant_the_host_policy_refuses_installs_no_workflow() {
    let host = host().await;
    let mut control = client(&host).await;

    let mut grant = host.issue(grant_id(6), &COMMAND_RIGHTS);
    grant.authority_revision = AuthorityRevision::new(1_000_000);
    let unissued = grant_id(7);
    host.controller
        .sharing()
        .grants()
        .issue(
            &GrantRecord {
                grant: Grant {
                    grant_id: unissued,
                    ..grant
                },
                session_id: None,
                issued_at_ms: 1_000,
                activated_at_ms: Some(1_000),
                revoked_at_ms: None,
                revoked_by_parent: None,
            },
            || Ok(()),
        )
        .expect("the grant is written");
    let document = definition(
        workflow_id(6),
        unissued,
        "under a revision nobody issued",
        WorkflowNode {
            node_id: "tests".to_owned(),
            action_kind: WorkflowActionKind::RunTests,
            action_params: tests_params(),
            declared_environment: Nullable::null(),
        },
    );
    let refused = failure(
        control
            .mutate(
                Method::WorkflowInstall,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget::environment(host.environment_id),
                &WorkflowInstallParams {
                    workflow_id: document.workflow_id,
                    revision: document.revision,
                    definition: document.clone(),
                    grant_reference: document.grant_reference,
                },
            )
            .await
            .expect("the call reaches the daemon"),
    );
    assert_eq!(refused.code, ErrorCode::PermissionDenied, "{refused:?}");
    assert!(refused.message.contains("revision"), "{refused:?}");

    host.clients.abort();
}

/// Reads the runs of one workflow until one appears, and fails when none has within ten seconds.
///
/// One deadline covers the whole wait, each read included, so a daemon that takes a request and
/// never answers ends the wait at the deadline too.
async fn first_run_of(
    control: &mut LocalClient,
    document: &WorkflowDefinition,
) -> kr_protocol::automation::WorkflowRunSummary {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
    let appeared = tokio::time::timeout_at(deadline, async {
        loop {
            let read: WorkflowReadResult = typed(
                &control
                    .request(
                        Method::WorkflowRead,
                        &WorkflowReadParams {
                            workflow_id: Nullable::some(document.workflow_id),
                            revision: Nullable::some(document.revision),
                            run_id: Nullable::null(),
                            causal_root_id: Nullable::null(),
                        },
                    )
                    .await
                    .expect("the call reaches the daemon")
                    .expect("workflow.read succeeds"),
            );
            if let Some(run) = read.runs.into_iter().next() {
                return run;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    })
    .await;
    appeared.unwrap_or_else(|_| {
        panic!(
            "the daemon started no run of workflow {} within ten seconds",
            document.workflow_id
        )
    })
}

/// KR-REQ-25.15, KR-REQ-19.04: a workflow triggered by another's node descends from that node, and
/// the daemon, not the caller, says so, and each run records the event that triggered it, the
/// definition revision it ran and the action identifier of the node it ran.
///
/// The capture succeeds and commits the event its action kind fixes. The daemon's dispatcher reads
/// it and starts the workflow whose trigger names that event, with the chain's root, one more level
/// of depth and the capture node as its parent, all taken from the journal's own record. The run
/// the caller started records the event the caller named and the revision it was installed at;
/// the run it triggered records the capture node's own action identifier as its trigger.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_triggered_workflow_descends_from_the_node_that_triggered_it() {
    let host = host().await;
    let mut control = client(&host).await;
    let workspace = adopted_workspace(&mut control, host.environment_id, host.work()).await;

    host.issue(grant_id(8), &[ActionRight::ChangesetCreate]);
    let capturing = definition(
        workflow_id(8),
        grant_id(8),
        "capture-on-demand",
        capture_node(workspace),
    );
    host.issue(grant_id(9), &COMMAND_RIGHTS);
    let mut tests = definition(
        workflow_id(9),
        grant_id(9),
        "tests-after-capture",
        WorkflowNode {
            node_id: "tests".to_owned(),
            action_kind: WorkflowActionKind::RunTests,
            action_params: tests_params(),
            declared_environment: Nullable::null(),
        },
    );
    tests.trigger = WorkflowTrigger {
        event_type: "changeset.captured".to_owned(),
    };
    for document in [&capturing, &tests] {
        install(&mut control, &host, document).await;
        enable(&mut control, &host, document).await;
    }

    let captured: WorkflowRunResult = typed(
        &start(&mut control, &host, &capturing, "evt-capture")
            .await
            .expect("the capture runs"),
    );
    assert_eq!(
        captured.status,
        WorkflowRunStatus::Completed,
        "{captured:?}"
    );

    let descendant = first_run_of(&mut control, &tests).await;
    assert_eq!(descendant.causal_root_id, captured.causal_root_id);
    assert_eq!(descendant.depth.get(), 2);
    assert_eq!(descendant.parent_run_id.0, Some(captured.run_id));
    assert_eq!(descendant.parent_node_id.0.as_deref(), Some("capture"));

    // What each run records of why it ran: the caller's run names the event the caller gave and the
    // revision it ran, and the node it ran carries an action identifier of its own, which the
    // descendant records as its trigger.
    let read: WorkflowReadResult = typed(
        &control
            .request(
                Method::WorkflowRead,
                &WorkflowReadParams {
                    workflow_id: Nullable::some(capturing.workflow_id),
                    revision: Nullable::some(capturing.revision),
                    run_id: Nullable::some(captured.run_id),
                    causal_root_id: Nullable::null(),
                },
            )
            .await
            .expect("the call reaches the daemon")
            .expect("workflow.read succeeds"),
    );
    assert_eq!(read.runs.len(), 1);
    assert_eq!(read.runs[0].trigger_event_id, "evt-capture");
    assert_eq!(read.runs[0].revision, capturing.revision);
    assert_eq!(read.node_receipts.len(), 1);
    let capture_action = read.node_receipts[0].action_id;
    assert_eq!(
        descendant.trigger_event_id,
        format!("node:{capture_action}"),
        "the triggered run records the action identifier of the node that produced its event"
    );
    assert_eq!(descendant.revision, tests.revision);

    host.clients.abort();
}

/// KR-REQ-19.04, KR-REQ-23.52: a workflow definition is versioned, and each method names the
/// revision it is about. A revision installs only above the latest, so a repeated or lower one is
/// refused as a conflict; every installed revision is its own and is read back with the runs made
/// under it, each of which records the revision it ran and the event that triggered it; and a
/// method that names a revision nobody installed is refused as an invalid argument.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_run_names_the_revision_it_executed_and_a_revision_never_installed_is_refused() {
    let host = host().await;
    let mut control = client(&host).await;

    host.issue(grant_id(33), &REVIEW_RIGHTS);
    let review = WorkflowNode {
        node_id: "review".to_owned(),
        action_kind: WorkflowActionKind::RequestReview,
        action_params: review_params(),
        declared_environment: Nullable::null(),
    };
    let first = definition(workflow_id(33), grant_id(33), "versioned", review);
    let second = WorkflowDefinition {
        revision: U64::new(2),
        name: "versioned, changed".to_owned(),
        ..first.clone()
    };
    for (document, event) in [(&first, "evt-first"), (&second, "evt-second")] {
        let installed = install(&mut control, &host, document).await;
        assert_eq!(installed.revision, document.revision);
        enable(&mut control, &host, document).await;
        typed::<WorkflowRunResult>(
            &start(&mut control, &host, document, event)
                .await
                .expect("the run is admitted"),
        );
    }
    // The first revision is installed and enabled in its own right, and still runs.
    typed::<WorkflowRunResult>(
        &start(&mut control, &host, &first, "evt-first-again")
            .await
            .expect("the run is admitted"),
    );

    let read: WorkflowReadResult = typed(
        &control
            .request(
                Method::WorkflowRead,
                &WorkflowReadParams {
                    workflow_id: Nullable::some(first.workflow_id),
                    revision: Nullable::null(),
                    run_id: Nullable::null(),
                    causal_root_id: Nullable::null(),
                },
            )
            .await
            .expect("the call reaches the daemon")
            .expect("workflow.read succeeds"),
    );
    let mut revisions: Vec<u64> = read
        .definitions
        .iter()
        .map(|installed| installed.revision.get())
        .collect();
    revisions.sort_unstable();
    assert_eq!(revisions, [1, 2], "both revisions are installed");
    let ran: std::collections::BTreeMap<String, u64> = read
        .runs
        .iter()
        .map(|run| (run.trigger_event_id.clone(), run.revision.get()))
        .collect();
    assert_eq!(
        ran,
        std::collections::BTreeMap::from([
            ("evt-first".to_owned(), 1),
            ("evt-second".to_owned(), 2),
            ("evt-first-again".to_owned(), 1),
        ]),
        "each run records the event that triggered it and the revision it ran"
    );

    // A revision installs only above the latest: the repeated one and a lower one are conflicts.
    for document in [&second, &first] {
        let refused = refused_mutation(
            &mut control,
            &host,
            Method::WorkflowInstall,
            &WorkflowInstallParams {
                workflow_id: document.workflow_id,
                revision: document.revision,
                definition: document.clone(),
                grant_reference: document.grant_reference,
            },
        )
        .await;
        assert_eq!(refused.code, ErrorCode::DraftConflict, "{refused:?}");
    }

    // A revision nobody installed is not found, by whichever method names it.
    let third = U64::new(3);
    let refusals = [
        (
            Method::WorkflowEnable,
            refused_mutation(
                &mut control,
                &host,
                Method::WorkflowEnable,
                &WorkflowEnableParams {
                    workflow_id: first.workflow_id,
                    revision: third,
                },
            )
            .await,
        ),
        (
            Method::WorkflowPause,
            refused_mutation(
                &mut control,
                &host,
                Method::WorkflowPause,
                &WorkflowPauseParams {
                    workflow_id: first.workflow_id,
                    revision: third,
                    reason: Nullable::null(),
                },
            )
            .await,
        ),
        (
            Method::WorkflowRun,
            refused_mutation(
                &mut control,
                &host,
                Method::WorkflowRun,
                &WorkflowRunParams {
                    workflow_id: first.workflow_id,
                    revision: third,
                    event_id: "evt-third".to_owned(),
                    event_type: "manual".to_owned(),
                    event_payload: Nullable::null(),
                },
            )
            .await,
        ),
    ];
    for (method, refused) in refusals {
        assert_eq!(
            refused.code,
            ErrorCode::InvalidArgument,
            "{method:?}: {refused:?}"
        );
    }

    // The latest revision is the bar, not the set of numbers installed: with revision 4 in place,
    // revision 3, which nobody installed, is below it and is refused as a conflict.
    let fourth = WorkflowDefinition {
        revision: U64::new(4),
        name: "versioned, numbers skipped".to_owned(),
        ..first.clone()
    };
    let installed = install(&mut control, &host, &fourth).await;
    assert_eq!(installed.revision, fourth.revision);
    let below = WorkflowDefinition {
        revision: third,
        name: "versioned, below the latest".to_owned(),
        ..first.clone()
    };
    let refused = refused_mutation(
        &mut control,
        &host,
        Method::WorkflowInstall,
        &WorkflowInstallParams {
            workflow_id: below.workflow_id,
            revision: below.revision,
            definition: below.clone(),
            grant_reference: below.grant_reference,
        },
    )
    .await;
    assert_eq!(refused.code, ErrorCode::DraftConflict, "{refused:?}");

    host.clients.abort();
}

/// A materialisation is performed only for a version whose scope was checked. One that cannot be
/// read, a version that does not exist yet among them, is refused where the effect would begin,
/// because it could be captured from anywhere before the materialisation read it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_materialisation_whose_version_cannot_be_checked_is_refused() {
    let host = host().await;
    let mut control = client(&host).await;

    host.issue(grant_id(12), &[ActionRight::WorkspaceManage]);
    let unchecked = kr_protocol::changeset::ChangesetMaterializeParams {
        change_set_id: kr_protocol::ids::ChangeSetId::new(Uuid::from_bytes([0x6d; 16])),
        version: kr_protocol::ids::ChangeSetVersion::new(1),
        purpose: kr_protocol::changeset::MaterialisationPurpose::Test,
        label: "a version nobody captured".to_owned(),
    };
    let document = definition(
        workflow_id(12),
        grant_id(12),
        "materialise-the-unknown",
        WorkflowNode {
            node_id: "materialise".to_owned(),
            action_kind: WorkflowActionKind::MaterializeChangeset,
            action_params: serde_json::to_string(&unchecked).expect("typed parameters"),
            declared_environment: Nullable::null(),
        },
    );
    install(&mut control, &host, &document).await;
    enable(&mut control, &host, &document).await;
    let refused = failure(start(&mut control, &host, &document, "evt-unknown").await);
    assert_eq!(refused.code, ErrorCode::PermissionDenied, "{refused:?}");
    assert!(
        refused.message.contains("could not be checked"),
        "{refused:?}"
    );

    host.clients.abort();
}

/// The clock floor rises with automation's own decisions. A workflow runs unattended, so nothing
/// else may advance the floor between two of its dispatches, and a clock wound back after a grant
/// was refused as expired must not make it stand again.
#[test]
fn a_clock_wound_back_does_not_revive_a_grant_a_dispatch_refused() {
    use kr_controller::grants::{HostPolicy, standing_at_dispatch};
    use kr_protocol::actor::ActorIngress;

    let environment_id = EnvironmentId::new(Uuid::from_bytes([0x3e; 16]));
    let device_id = kr_protocol::ids::DeviceId::new(Uuid::from_bytes([0x3f; 16]));
    let record = GrantRecord {
        grant: Grant {
            grant_id: grant_id(13),
            parent_grant_id: Nullable::null(),
            issuer_device_id: device_id,
            recipient_device_id: device_id,
            authority_revision: AuthorityRevision::new(1),
            environment_selector: EnvironmentSelector::Any,
            session_selector: SessionSelector::Any,
            actions: COMMAND_RIGHTS.into_iter().collect(),
            history: HistoryScope {
                lower_bound_ms: Nullable::null(),
                include_live_screen: false,
                named_questions: CanonicalSet::new(),
                named_approvals: CanonicalSet::new(),
            },
            expiry: GrantExpiry::At {
                expires_at_ms: kr_protocol::scalars::TimestampMs::new(200),
            },
            organisation: Nullable::null(),
        },
        session_id: None,
        issued_at_ms: 100,
        activated_at_ms: Some(100),
        revoked_at_ms: None,
        revoked_by_parent: None,
    };
    let mut policy = HostPolicy::personal(AuthorityRevision::new(1));

    standing_at_dispatch(
        &record,
        &mut policy,
        environment_id,
        ActorIngress::LocalIpc,
        150,
        kr_transport::clock::ContinuousClock::now(&kr_transport::clock::ManualClock::new()),
    )
    .expect("the grant stands before it expires");
    standing_at_dispatch(
        &record,
        &mut policy,
        environment_id,
        ActorIngress::LocalIpc,
        201,
        kr_transport::clock::ContinuousClock::now(&kr_transport::clock::ManualClock::new()),
    )
    .expect_err("the grant has expired");
    assert_eq!(policy.utc_floor_ms(), 201, "the refusal raised the floor");
    standing_at_dispatch(
        &record,
        &mut policy,
        environment_id,
        ActorIngress::LocalIpc,
        199,
        kr_transport::clock::ContinuousClock::now(&kr_transport::clock::ManualClock::new()),
    )
    .expect_err("a clock wound back does not revive it");
}

/// A decision stands on the clock floor in memory, so a floor that could not be written down stops
/// every dispatch until it is: on the next decision too, however many come in between and whatever
/// the clock reads meanwhile. A decision taken on it instead would be one a restart could revive,
/// because the floor on disk would still be the old one.
#[tokio::test(flavor = "multi_thread")]
async fn a_clock_floor_that_could_not_be_written_down_stays_owed_until_it_is() {
    use kr_automation::{AuthoritySource, AutomationError};
    use kr_controller::automation::HostGrants;

    let host = host().await;
    let now = kr_ipc::now_ms().get();
    let expires = now + 3_600_000;
    let device_id = kr_protocol::ids::DeviceId::new(host.environment_id.get());
    let grant = Grant {
        grant_id: grant_id(15),
        parent_grant_id: Nullable::null(),
        issuer_device_id: device_id,
        recipient_device_id: device_id,
        authority_revision: host.controller.policy().authority_revision(),
        environment_selector: EnvironmentSelector::Any,
        session_selector: SessionSelector::Any,
        actions: [ActionRight::AutomationManage].into_iter().collect(),
        history: HistoryScope {
            lower_bound_ms: Nullable::null(),
            include_live_screen: false,
            named_questions: CanonicalSet::new(),
            named_approvals: CanonicalSet::new(),
        },
        expiry: GrantExpiry::At {
            expires_at_ms: kr_protocol::scalars::TimestampMs::new(expires),
        },
        organisation: Nullable::null(),
    };
    host.controller
        .sharing()
        .grants()
        .issue(
            &GrantRecord {
                grant: grant.clone(),
                session_id: None,
                issued_at_ms: now,
                activated_at_ms: Some(now),
                revoked_at_ms: None,
                revoked_by_parent: None,
            },
            || Ok(()),
        )
        .expect("the grant is written");
    let grants = HostGrants::for_daemon(&host.controller);
    grants
        .grant(grant.grant_id, now)
        .expect("the grant stands before it expires");

    // From here every write of the host's policy fails, as it would on a full disk.
    let registry = rusqlite::Connection::open(host._temp.environment().registry_database())
        .expect("opens the registry");
    registry
        .busy_timeout(std::time::Duration::from_secs(5))
        .expect("waits for the daemon's writes");
    registry
        .execute_batch(
            "CREATE TRIGGER refuse_policy BEFORE INSERT ON host_authority
             WHEN NEW.key = 'policy'
             BEGIN SELECT RAISE(ABORT, 'no room'); END;",
        )
        .expect("the fault is in place");
    for reading in [expires + 1, expires + 1, expires - 1, now] {
        let error = grants
            .grant(grant.grant_id, reading)
            .expect_err("nothing is decided on a floor that is not written down");
        assert!(
            matches!(error, AutomationError::AuthorityUnavailable(_)),
            "at {reading}: {error}"
        );
    }

    // Once the floor can be written down, the refusal stands, and it stands on disk.
    registry
        .execute_batch("DROP TRIGGER refuse_policy;")
        .expect("the fault is cleared");
    let error = grants
        .grant(grant.grant_id, expires - 1)
        .expect_err("the grant expired at the floor this host decided from");
    assert!(
        matches!(error, AutomationError::PermissionDenied(_)),
        "{error}"
    );
    let stored = host
        .controller
        .sharing()
        .grants()
        .stored_policy()
        .expect("reads the policy")
        .expect("the host has a policy");
    assert!(stored.utc_floor_ms.get() > expires, "{stored:?}");
}

/// An admission that always stands, for work written to a journal outside any daemon.
fn standing() -> kr_automation::Result<()> {
    Ok(())
}

/// Leaves one settled node's event in an environment's workflow journal with nothing dispatched
/// for it yet, as a daemon that stopped between the two would. Returns the event's position.
async fn trigger_left_pending(state_dir: &Path, environment_id: EnvironmentId) -> u64 {
    std::fs::create_dir_all(state_dir).expect("the state directory");
    let grant = grant_id(17);
    let device_id = kr_protocol::ids::DeviceId::new(environment_id.get());
    let table = kr_automation::GrantTable::new();
    table.insert(Grant {
        grant_id: grant,
        parent_grant_id: Nullable::null(),
        issuer_device_id: device_id,
        recipient_device_id: device_id,
        authority_revision: AuthorityRevision::new(1),
        environment_selector: EnvironmentSelector::Any,
        session_selector: SessionSelector::Any,
        actions: ActionRight::ALL.iter().copied().collect(),
        history: HistoryScope {
            lower_bound_ms: Nullable::null(),
            include_live_screen: false,
            named_questions: CanonicalSet::new(),
            named_approvals: CanonicalSet::new(),
        },
        expiry: GrantExpiry::Never,
        organisation: Nullable::null(),
    });
    let service = kr_automation::AutomationService::open(
        state_dir,
        kr_automation::Host {
            environment_id,
            runner: Arc::new(kr_automation::MockActionRunner::new()),
            authority: Arc::new(table),
            clock: Arc::new(kr_automation::SystemClock),
            ceilings: Arc::new(kr_automation::FixedCeilings {
                sessions: 128,
                managed_spend: 0,
            }),
        },
    )
    .expect("the journal opens");
    let document = definition(
        workflow_id(41),
        grant,
        "producer",
        WorkflowNode {
            node_id: "tests".to_owned(),
            action_kind: WorkflowActionKind::RunTests,
            action_params: tests_params(),
            declared_environment: Nullable::null(),
        },
    );
    let key = |method: Method| kr_automation::ActionKey {
        actor_id: "local:test".to_owned(),
        action_id: kr_ipc::new_uuid().to_string(),
        method: method.as_str().to_owned(),
        digest: kr_ipc::new_uuid().as_bytes().to_vec(),
    };
    let submitted = |key| kr_automation::Submitted {
        answered: None,
        key,
        admission: &standing,
        caller_grant: None,
    };
    let now = kr_ipc::now_ms().get();
    let installing = key(Method::WorkflowInstall);
    service
        .install(
            &WorkflowInstallParams {
                workflow_id: document.workflow_id,
                revision: document.revision,
                definition: document.clone(),
                grant_reference: grant,
            },
            &submitted(&installing),
            now,
        )
        .expect("installs");
    let enabling = key(Method::WorkflowEnable);
    service
        .enable(
            &WorkflowEnableParams {
                workflow_id: document.workflow_id,
                revision: document.revision,
            },
            &submitted(&enabling),
            now,
        )
        .expect("enables");
    let running = key(Method::WorkflowRun);
    service
        .run(
            &WorkflowRunParams {
                workflow_id: document.workflow_id,
                revision: document.revision,
                event_id: "evt-left".to_owned(),
                event_type: "manual".to_owned(),
                event_payload: Nullable::null(),
            },
            &submitted(&running),
            now,
        )
        .await
        .expect("the run completes");
    service
        .store()
        .events_after(0, &[kr_automation::store::EVENT_NODE_SETTLED], 16)
        .expect("the journal's events")
        .last()
        .expect("the settled node's event")
        .sequence
}

/// Where the trigger dispatcher of an environment's journal has read to.
fn dispatched_to(journal: &kr_automation::WorkflowStore) -> Option<u64> {
    journal
        .consumer_position(kr_automation::TRIGGER_CONSUMER)
        .expect("the journal reads")
}

/// Opening the automation module recovers its journal and executes nothing: only starting it
/// does. A trigger a stopped daemon left pending is dispatched once the module is started, and
/// not while it is only open.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_open_automation_module_dispatches_nothing_until_it_is_started() {
    let host = host().await;
    let elsewhere = kr_ipc::testing::TempHost::create();
    let paths = elsewhere.environment();
    let pending = trigger_left_pending(paths.state_dir(), host.environment_id).await;

    let module = kr_controller::automation::AutomationModule::open(
        &paths,
        host.environment_id,
        Arc::clone(host.controller.changesets().service()),
        host.controller.changesets().reports().cloned(),
    )
    .await
    .expect("the module opens");
    module.bind(Arc::downgrade(&host.controller));
    // Longer than the dispatcher's own interval: a module that dispatched on opening would have
    // read past the pending event by now.
    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
    assert_eq!(
        dispatched_to(module.journal()),
        None,
        "an open module dispatches nothing"
    );
    assert_eq!(
        module.dispatch_passes(),
        0,
        "an open module makes no pass over the journal"
    );

    module.start();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    // The pass counts when it ends, which is after it has read the event, so both are waited for.
    while dispatched_to(module.journal()).is_none_or(|position| position < pending)
        || module.dispatch_passes() == 0
    {
        assert!(
            std::time::Instant::now() < deadline,
            "a started module dispatches the trigger a stopped daemon left"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    drop(module);
    host.clients.abort();
}

/// Writes one configuration document where this host reads it.
fn write_configuration(
    environment: &kr_ipc::paths::EnvironmentPaths,
    document: &kr_protocol::hostinfo::configuration::ConfigurationDocument,
) {
    let path = kr_worker::config::document_path(environment);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("the state directory");
    }
    kr_ipc::paths::write_owner_only_file(
        &path,
        kr_protocol::hostinfo::configuration::contents(document).as_bytes(),
    )
    .expect("the document");
}

/// A configuration document that narrows the rights a grant may carry to `rights`, which withdraws
/// authority and owes a fence.
fn narrowing_document(
    rights: &[ActionRight],
) -> kr_protocol::hostinfo::configuration::ConfigurationDocument {
    let mut narrowed = kr_protocol::hostinfo::configuration::ConfigurationDocument::empty();
    narrowed.revision = 1;
    narrowed.ceilings.grant_rights = Nullable::some(
        rights
            .iter()
            .map(|right| right.as_str().to_owned())
            .collect(),
    );
    narrowed
}

/// Makes this environment's registry refuse the revision advance a fence needs, as a full disk or
/// a damaged file would, until the returned connection drops the trigger.
fn refuse_fences(environment: &kr_ipc::paths::EnvironmentPaths) -> rusqlite::Connection {
    let registry =
        rusqlite::Connection::open(environment.registry_database()).expect("opens the registry");
    registry
        .busy_timeout(std::time::Duration::from_secs(5))
        .expect("waits for the daemon's writes");
    registry
        .execute_batch(
            "CREATE TRIGGER refuse_fence BEFORE UPDATE OF authority_revision ON environment
             BEGIN SELECT RAISE(ABORT, 'no room'); END;",
        )
        .expect("the fault is in place");
    registry
}

/// How long a case waits for something to happen before it calls it hung. It only ends a case
/// that is stuck: a wait that is met costs what it costs.
const LIVENESS: std::time::Duration = std::time::Duration::from_secs(60);

/// Waits until `condition` holds, and fails when it does not within a liveness bound: what the
/// wait measures is whether the condition is ever met, and one that is met costs what it costs.
async fn until(what: &str, mut condition: impl FnMut() -> bool) {
    let started = std::time::Instant::now();
    while !condition() {
        assert!(
            started.elapsed() < LIVENESS,
            "waited {} s for {what}",
            LIVENESS.as_secs()
        );
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
}

/// A start that does not pass its configuration gate executes nothing a stopped daemon left
/// behind. The document it has to put into force withdraws authority and owes a fence, the
/// registry cannot raise it, and the start fails; the trigger left pending in the journal is
/// still pending afterwards.
///
/// The first start's daemon has to be gone, its dispatcher included, before the trigger is left
/// pending. Dropping the daemon aborts the dispatcher's task, but a pass it had already handed to a
/// blocking thread goes on to its end, holding the service, and reads the journal when a loaded
/// machine gets to it: after the trigger was left pending it would dispatch it, and the failed
/// start would be blamed. The service is the dispatcher's own, so the test waits for the last
/// holder of it to let go. The failed start is then held to the same rule: it runs on a runtime of
/// its own, which is ended before it is judged, and not after a length of time.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_start_that_fails_at_its_configuration_gate_dispatches_nothing() {
    let temp = kr_ipc::testing::TempHost::create();
    let environment = temp.environment();
    let environment_id = temp.environment_id();
    // A first start makes the registry and the journal; then the daemon stops.
    let started = StartedEnvironment::within(temp.root());
    let first = start_daemon(&environment, environment_id, Clocks::system(), &started)
        .await
        .unwrap_or_else(|error| panic!("the first start: {error}"));
    let dispatcher = Arc::downgrade(first.automation().service());
    drop(first);
    until(
        "the first daemon's dispatcher to let go of the service",
        || dispatcher.strong_count() == 0,
    )
    .await;
    let pending = trigger_left_pending(environment.state_dir(), environment_id).await;
    let registry = refuse_fences(&environment);
    write_configuration(
        &environment,
        &narrowing_document(&[ActionRight::SessionView]),
    );

    // The start runs on a runtime of its own, and the runtime is dropped before the journal is
    // read: dropping one ends every task it holds and waits for every pass it handed to a blocking
    // thread. Nothing the failed start began is left running then, whichever kind of work it was,
    // and a pass that had read the pending event is in the journal by then. What this cannot tell
    // is a dispatcher that was ended before its first read from one that was never started, so it
    // holds the start to what it can see: it is refused, and the event is still where it was left.
    let refused = {
        let environment = environment.clone();
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .expect("a runtime for the start");
            let outcome = runtime
                .block_on(async {
                    start_daemon(&environment, environment_id, Clocks::system(), &started)
                        .await
                        .map(drop)
                })
                .map_err(|error| error.to_string());
            drop(runtime);
            outcome
        })
        .join()
        .expect("the start's thread ended")
    };
    let Err(refused) = refused else {
        panic!("the start does not pass its configuration gate");
    };
    assert!(refused.contains("could not be put into force"), "{refused}");
    // The first start's dispatcher registered and read nothing; the event left since is where it
    // was left.
    let journal =
        kr_automation::WorkflowStore::open(environment.state_dir()).expect("the journal opens");
    let position = dispatched_to(&journal);
    assert!(
        position.is_none_or(|position| position < pending),
        "nothing was dispatched, so the event at {pending} is still pending: {position:?}"
    );
    registry
        .execute_batch("DROP TRIGGER refuse_fence;")
        .expect("the fault is cleared");
}

/// A withdrawal whose fence could not be raised stops a workflow mutation that was admitted just
/// before it. The install passes the daemon's first check and is stopped there, and meanwhile the
/// registry refuses the fence a narrowed configuration owes; asked again inside the journal's
/// transaction, the admission refuses, and nothing is installed. The first check would refuse a
/// fence owed before it, so the narrowing waits for the install to have passed it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fence_owed_after_admission_stops_the_workflow_write() {
    let host = host().await;
    let environment = host._temp.environment();
    // Everything the workflow needs, and everything the narrowed configuration below still allows,
    // so the fence is the only thing that can refuse it.
    let needed = [ActionRight::AutomationManage, ActionRight::TerminalInput];
    let grant = host.issue(grant_id(18), &needed);
    let document = definition(
        workflow_id(42),
        grant.grant_id,
        "admitted before the fence",
        WorkflowNode {
            node_id: "tests".to_owned(),
            action_kind: WorkflowActionKind::RunTests,
            action_params: tests_params(),
            declared_environment: Nullable::null(),
        },
    );
    let mut control = client(&host).await;

    // The install is answered no retained record, passes the daemon's first check, and is stopped
    // before the journal's transaction.
    let (arrived, go) = host.controller.pause_after_the_automation_admission();
    let installing = document.clone();
    let environment_id = host.environment_id;
    let mut pending = tokio::spawn(async move {
        control
            .mutate(
                Method::WorkflowInstall,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget::environment(environment_id),
                &WorkflowInstallParams {
                    workflow_id: installing.workflow_id,
                    revision: installing.revision,
                    definition: installing.clone(),
                    grant_reference: installing.grant_reference,
                },
            )
            .await
            .expect("the call reaches the daemon")
    });
    tokio::select! {
        reached = tokio::time::timeout(LIVENESS, arrived) => {
            reached
                .expect("the install reached the daemon's first check within the liveness bound")
                .expect("the install is stopped after its first check");
        }
        answered = &mut pending => {
            panic!("the install was answered before it was stopped after its first check: {answered:?}");
        }
    }

    // The configuration narrows the grants' rights, and the fence that owes cannot be raised.
    let registry = refuse_fences(&environment);
    write_configuration(&environment, &narrowing_document(&needed));
    let effective = host.controller.effective_configuration().await;
    assert!(
        effective
            .not_in_force
            .as_ref()
            .is_some_and(|problem| problem.as_str().contains("dispatch could not be fenced")),
        "{:?}",
        effective.not_in_force
    );

    go.send(()).expect("the install goes on to the journal");
    let refusal = pending
        .await
        .expect("the install answers")
        .expect_err("the fence stops the install");
    assert_eq!(refusal.code, ErrorCode::PermissionDenied, "{refusal:?}");
    assert!(
        refusal.message.contains("could not be raised"),
        "{refusal:?}"
    );
    assert!(
        host.controller
            .automation()
            .service()
            .store()
            .list_definitions(None)
            .expect("the journal reads")
            .is_empty(),
        "nothing was installed"
    );
    registry
        .execute_batch("DROP TRIGGER refuse_fence;")
        .expect("the fault is cleared");
    host.clients.abort();
}

mod net_support;

/// Runs one automation mutation as a paired device and returns what the daemon answered.
async fn device_mutation<P: serde::Serialize + ?Sized>(
    session: &kr_client::session::Session,
    environment_id: EnvironmentId,
    method: Method,
    params: &P,
) -> std::result::Result<ParamsValue, ProtocolError> {
    match session
        .mutate(
            method,
            ActionTarget::environment(environment_id),
            None,
            &ParamsValue::empty(),
            params,
            kr_protocol::scalars::DurationMs::new(60_000),
        )
        .await
    {
        Ok(settled) => Ok(settled
            .result()
            .cloned()
            .expect("an automation mutation answers with its result")),
        Err(kr_client::error::ClientError::Host(refusal)) => Err(refusal),
        Err(other) => panic!("the call did not reach the daemon: {other}"),
    }
}

/// The event a paired device's run in `device_run` is started by.
const DEVICE_RUN_EVENT: &str = "evt-device-capture";

/// Runs a workflow as a paired device and returns the run and the status it ended with.
///
/// The paired ingress waits a bounded time for an effect, and then answers that it cannot say what
/// became of it while the effect goes on. A device told so never submits the run again: it asks the
/// host what became of it. The host keeps no receipt of a run for `action.read`, so the device
/// reads the workflow's runs until the run its event started has ended.
async fn device_run(
    session: &kr_client::session::Session,
    environment_id: EnvironmentId,
    document: &WorkflowDefinition,
) -> (kr_protocol::ids::WorkflowRunId, WorkflowRunStatus) {
    let asked = session
        .mutate(
            Method::WorkflowRun,
            ActionTarget::environment(environment_id),
            None,
            &ParamsValue::empty(),
            &WorkflowRunParams {
                workflow_id: document.workflow_id,
                revision: document.revision,
                event_id: DEVICE_RUN_EVENT.to_owned(),
                event_type: "manual".to_owned(),
                event_payload: Nullable::null(),
            },
            kr_protocol::scalars::DurationMs::new(60_000),
        )
        .await;
    match asked {
        Ok(settled) => {
            let run: WorkflowRunResult = typed(
                settled
                    .result()
                    .expect("an automation mutation answers with its result"),
            );
            (run.run_id, run.status)
        }
        Err(kr_client::error::ClientError::OutcomeUnknown { .. }) => {
            let began = std::time::Instant::now();
            loop {
                let read: WorkflowReadResult = session
                    .read(
                        Method::WorkflowRead,
                        &WorkflowReadParams {
                            workflow_id: Nullable::some(document.workflow_id),
                            revision: Nullable::some(document.revision),
                            run_id: Nullable::null(),
                            causal_root_id: Nullable::null(),
                        },
                    )
                    .await
                    .expect("a device reads its own runs");
                if let Some(run) = read.runs.iter().find(|run| {
                    run.trigger_event_id == DEVICE_RUN_EVENT
                        && run.status != WorkflowRunStatus::Pending
                        && run.status != WorkflowRunStatus::Running
                }) {
                    return (run.run_id, run.status);
                }
                assert!(
                    began.elapsed() < LIVENESS,
                    "waited {} s for the run the host could not report to end",
                    LIVENESS.as_secs()
                );
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
        }
        Err(kr_client::error::ClientError::Host(refusal)) => {
            panic!("the host refused a device its own run: {refusal:?}")
        }
        Err(other) => panic!("the call did not reach the daemon: {other}"),
    }
}

/// KR-REQ-23.52 and KR-REQ-19.04 at the paired-device ingress.
///
/// The registry is walked for the automation group, and every ingress it lists for a method is
/// one this daemon serves: each method is called here from a paired device over the network, and
/// the owner's own socket serves the others in the tests above. A device reaches only the workflows
/// that act under the grant it holds, so a workflow cannot give it rights its grant does not carry.
/// Each of the six methods needs the workflow-management grant: a device that holds every other
/// right the workflow needs, and not that grant, is refused every one of them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_automation_group_is_served_at_every_ingress_the_registry_lists() {
    use kr_protocol::actor::ActorIngress;
    use kr_protocol::method::{MethodGroup, REGISTRY};

    let listed: Vec<_> = REGISTRY
        .iter()
        .filter(|entry| entry.method.group() == MethodGroup::Automation)
        .collect();
    assert_eq!(listed.len(), 6, "the group's six methods");
    for entry in &listed {
        for ingress in entry.ingress {
            assert!(
                matches!(ingress, ActorIngress::LocalIpc | ActorIngress::PairedDevice),
                "{} lists an ingress this daemon does not serve: {ingress:?}",
                entry.name
            );
        }
        assert!(
            entry.ingress.contains(&ActorIngress::PairedDevice),
            "{} is served to a paired device and says so",
            entry.name
        );
    }

    let owner = kr_crypto::keys::DeviceKeys::generate().expect("owner keys");
    let host = net_support::Host::start(&owner).await;
    let device = net_support::Device::create().await;
    let record = net_support::pair_with(
        &host,
        &device,
        &owner,
        net_support::proposal(&[
            ActionRight::AutomationManage,
            ActionRight::TerminalInput,
            ActionRight::SessionCreate,
            ActionRight::SessionClose,
            ActionRight::WorkspaceManage,
        ]),
    )
    .await;
    let session = net_support::connect(&host, &device, &record).await;
    let own_grant = record.grant.grant_id;

    // A workflow under the device's own grant: every method answers the device.
    let document = definition(
        workflow_id(20),
        own_grant,
        "a device's own",
        WorkflowNode {
            node_id: "tests".to_owned(),
            action_kind: WorkflowActionKind::RunTests,
            action_params: tests_params(),
            declared_environment: Nullable::null(),
        },
    );
    let mut served = std::collections::BTreeSet::new();
    let installed: WorkflowInstallResult = typed(
        &device_mutation(
            &session,
            host.environment_id,
            Method::WorkflowInstall,
            &WorkflowInstallParams {
                workflow_id: document.workflow_id,
                revision: document.revision,
                definition: document.clone(),
                grant_reference: document.grant_reference,
            },
        )
        .await
        .expect("a device installs under its own grant"),
    );
    assert_eq!(installed.revision.get(), 1);
    served.insert(Method::WorkflowInstall);
    device_mutation(
        &session,
        host.environment_id,
        Method::WorkflowEnable,
        &WorkflowEnableParams {
            workflow_id: document.workflow_id,
            revision: document.revision,
        },
    )
    .await
    .expect("a device enables its own workflow");
    served.insert(Method::WorkflowEnable);
    let run: WorkflowRunResult = typed(
        &device_mutation(
            &session,
            host.environment_id,
            Method::WorkflowRun,
            &WorkflowRunParams {
                workflow_id: document.workflow_id,
                revision: document.revision,
                event_id: "evt-device".to_owned(),
                event_type: "manual".to_owned(),
                event_payload: Nullable::null(),
            },
        )
        .await
        .expect("a device runs its own workflow"),
    );
    // Nothing on this host carries out a test run, so the node fails; the run itself was served.
    assert_eq!(run.status, WorkflowRunStatus::Failed, "{run:?}");
    served.insert(Method::WorkflowRun);
    // The chain the device's run started has not run out of budget, so the rearm is decided and
    // refused for that; it reached the service, which no other answer shows.
    let live = device_mutation(
        &session,
        host.environment_id,
        Method::WorkflowRearm,
        &rearming(run.causal_root_id, own_grant, 0),
    )
    .await
    .expect_err("a chain with budget left is not rearmed");
    assert_eq!(live.code, ErrorCode::InvalidArgument, "{live:?}");
    assert!(live.message.contains("has not run out"), "{live:?}");
    served.insert(Method::WorkflowRearm);
    // Once its budget has run out, as a breached ceiling leaves it, the device rearms the chain,
    // and the exact request, sent again on another connection of the device because the reply was
    // lost, is answered from the chain with the window the first connection was issued, and gives
    // the chain nothing more.
    let journal = host.controller().automation().journal();
    let mut budget = journal
        .get_budget(run.causal_root_id)
        .expect("the budget reads")
        .expect("the chain's budget");
    budget.exhaust();
    journal.save_budget(&budget).expect("the budget is saved");
    let original = session
        .compose(
            Method::WorkflowRearm,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(host.environment_id),
            None,
            &ParamsValue::empty(),
            &rearming(run.causal_root_id, own_grant, 0),
            kr_protocol::scalars::DurationMs::new(60_000),
        )
        .await
        .expect("the rearm is composed");
    let rearmed: WorkflowRearmResult = typed(
        session
            .send(&original)
            .await
            .expect("the call reaches the daemon")
            .result()
            .expect("a device rearms the chain of its own grant"),
    );
    assert_eq!(rearmed.generation.get(), 1);
    let elsewhere = net_support::connect(&host, &device, &record).await;
    let repeated: WorkflowRearmResult = typed(
        elsewhere
            .repeat(&original)
            .await
            .expect("the call reaches the daemon")
            .result()
            .expect("the repeat is answered from the chain"),
    );
    assert_eq!(repeated, rearmed);
    assert_eq!(
        journal
            .get_budget(run.causal_root_id)
            .expect("the budget reads")
            .expect("the chain's budget")
            .generation,
        1,
        "the repeat gave no second budget"
    );
    device_mutation(
        &session,
        host.environment_id,
        Method::WorkflowPause,
        &WorkflowPauseParams {
            workflow_id: document.workflow_id,
            revision: document.revision,
            reason: Nullable::null(),
        },
    )
    .await
    .expect("a device pauses its own workflow");
    served.insert(Method::WorkflowPause);
    let read: WorkflowReadResult = session
        .read(Method::WorkflowRead, &WorkflowReadParams::default())
        .await
        .expect("a device reads its workflows");
    assert_eq!(read.definitions.len(), 1);
    assert!(read.definitions[0].paused, "the read shows the pause");
    served.insert(Method::WorkflowRead);
    assert_eq!(
        served,
        listed.iter().map(|entry| entry.method).collect(),
        "every method the registry lists for a paired device was served to one"
    );

    // The control: a device that holds every right the first device's workflow needs except the
    // workflow-management grant is refused each of the six. It installs under its own grant, so
    // the one thing it lacks is the management grant; enable, pause and run name the first
    // device's workflow, and read names none.
    let viewer = net_support::Device::create().await;
    let viewer_record = net_support::pair_with(
        &host,
        &viewer,
        &owner,
        net_support::proposal(&[
            ActionRight::SessionView,
            ActionRight::TerminalInput,
            ActionRight::SessionCreate,
            ActionRight::SessionClose,
            ActionRight::WorkspaceManage,
        ]),
    )
    .await;
    let viewer_session = net_support::connect(&host, &viewer, &viewer_record).await;
    let mut refused_without_the_grant = std::collections::BTreeSet::new();
    let viewers = definition(
        workflow_id(22),
        viewer_record.grant.grant_id,
        "a device's own, without the management grant",
        WorkflowNode {
            node_id: "tests".to_owned(),
            action_kind: WorkflowActionKind::RunTests,
            action_params: tests_params(),
            declared_environment: Nullable::null(),
        },
    );
    let installs = WorkflowInstallParams {
        workflow_id: viewers.workflow_id,
        revision: viewers.revision,
        definition: viewers.clone(),
        grant_reference: viewers.grant_reference,
    };
    let enables = WorkflowEnableParams {
        workflow_id: document.workflow_id,
        revision: document.revision,
    };
    let pauses = WorkflowPauseParams {
        workflow_id: document.workflow_id,
        revision: document.revision,
        reason: Nullable::null(),
    };
    let runs = WorkflowRunParams {
        workflow_id: document.workflow_id,
        revision: document.revision,
        event_id: "evt-without-the-grant".to_owned(),
        event_type: "manual".to_owned(),
        event_payload: Nullable::null(),
    };
    for (method, refusal) in [
        (
            Method::WorkflowInstall,
            device_mutation(
                &viewer_session,
                host.environment_id,
                Method::WorkflowInstall,
                &installs,
            )
            .await
            .expect_err("install needs the management grant")
            .code,
        ),
        (
            Method::WorkflowEnable,
            device_mutation(
                &viewer_session,
                host.environment_id,
                Method::WorkflowEnable,
                &enables,
            )
            .await
            .expect_err("enable needs the management grant")
            .code,
        ),
        (
            Method::WorkflowPause,
            device_mutation(
                &viewer_session,
                host.environment_id,
                Method::WorkflowPause,
                &pauses,
            )
            .await
            .expect_err("pause needs the management grant")
            .code,
        ),
        (
            Method::WorkflowRun,
            device_mutation(
                &viewer_session,
                host.environment_id,
                Method::WorkflowRun,
                &runs,
            )
            .await
            .expect_err("run needs the management grant")
            .code,
        ),
        (
            Method::WorkflowRearm,
            device_mutation(
                &viewer_session,
                host.environment_id,
                Method::WorkflowRearm,
                &rearming(run.causal_root_id, viewer_record.grant.grant_id, 0),
            )
            .await
            .expect_err("rearm needs the management grant")
            .code,
        ),
        (
            Method::WorkflowRead,
            viewer_session
                .read::<_, WorkflowReadResult>(Method::WorkflowRead, &WorkflowReadParams::default())
                .await
                .expect_err("read needs the management grant")
                .code(),
        ),
    ] {
        assert_eq!(refusal, ErrorCode::PermissionDenied, "{method:?}");
        refused_without_the_grant.insert(method);
    }
    assert_eq!(
        refused_without_the_grant, served,
        "each of the six methods needs the grant, and none was left out"
    );

    // A workflow under the owner's grant is not the device's: it cannot install one under that
    // grant, and it neither sees nor runs the owner's.
    let host_device = kr_protocol::ids::DeviceId::new(host.environment_id.get());
    let owners = grant_id(31);
    host.controller()
        .sharing()
        .grants()
        .issue(
            &GrantRecord {
                grant: Grant {
                    grant_id: owners,
                    parent_grant_id: Nullable::null(),
                    issuer_device_id: host_device,
                    recipient_device_id: host_device,
                    authority_revision: host.controller().policy().authority_revision(),
                    environment_selector: EnvironmentSelector::Any,
                    session_selector: SessionSelector::Any,
                    actions: COMMAND_RIGHTS.into_iter().collect(),
                    history: HistoryScope {
                        lower_bound_ms: Nullable::null(),
                        include_live_screen: false,
                        named_questions: CanonicalSet::new(),
                        named_approvals: CanonicalSet::new(),
                    },
                    expiry: GrantExpiry::Never,
                    organisation: Nullable::null(),
                },
                session_id: None,
                issued_at_ms: 1_000,
                activated_at_ms: Some(1_000),
                revoked_at_ms: None,
                revoked_by_parent: None,
            },
            || Ok(()),
        )
        .expect("the owner's grant is written");
    let borrowed = definition(
        workflow_id(21),
        owners,
        "borrowing the owner's grant",
        WorkflowNode {
            node_id: "tests".to_owned(),
            action_kind: WorkflowActionKind::RunTests,
            action_params: tests_params(),
            declared_environment: Nullable::null(),
        },
    );
    let refused = device_mutation(
        &session,
        host.environment_id,
        Method::WorkflowInstall,
        &WorkflowInstallParams {
            workflow_id: borrowed.workflow_id,
            revision: borrowed.revision,
            definition: borrowed.clone(),
            grant_reference: borrowed.grant_reference,
        },
    )
    .await
    .expect_err("a device cannot install under a grant it does not hold");
    assert_eq!(refused.code, ErrorCode::PermissionDenied, "{refused:?}");

    let mut control = host.client().await;
    typed::<WorkflowInstallResult>(
        &control
            .mutate(
                Method::WorkflowInstall,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget::environment(host.environment_id),
                &WorkflowInstallParams {
                    workflow_id: borrowed.workflow_id,
                    revision: borrowed.revision,
                    definition: borrowed.clone(),
                    grant_reference: borrowed.grant_reference,
                },
            )
            .await
            .expect("the call reaches the daemon")
            .expect("the owner installs under the owner's grant"),
    );
    let read: WorkflowReadResult = session
        .read(Method::WorkflowRead, &WorkflowReadParams::default())
        .await
        .expect("a device reads its workflows");
    assert_eq!(
        read.definitions.len(),
        1,
        "the owner's workflow is not the device's to see"
    );
    // A device names the grant it holds in a rearm, and reaches only a chain under that grant: it
    // cannot rearm under the owner's grant, and a chain the owner's grant started is a root it is
    // told nothing of.
    typed::<WorkflowEnableResult>(
        &control
            .mutate(
                Method::WorkflowEnable,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget::environment(host.environment_id),
                &WorkflowEnableParams {
                    workflow_id: borrowed.workflow_id,
                    revision: borrowed.revision,
                },
            )
            .await
            .expect("the call reaches the daemon")
            .expect("the owner enables its own workflow"),
    );
    let owners_run: WorkflowRunResult = typed(
        &control
            .mutate(
                Method::WorkflowRun,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget::environment(host.environment_id),
                &WorkflowRunParams {
                    workflow_id: borrowed.workflow_id,
                    revision: borrowed.revision,
                    event_id: "evt-owners-chain".to_owned(),
                    event_type: "manual".to_owned(),
                    event_payload: Nullable::null(),
                },
            )
            .await
            .expect("the call reaches the daemon")
            .expect("the owner runs its own workflow"),
    );
    let borrowing = device_mutation(
        &session,
        host.environment_id,
        Method::WorkflowRearm,
        &rearming(run.causal_root_id, owners, 0),
    )
    .await
    .expect_err("a device rearms under the grant it holds");
    assert_eq!(borrowing.code, ErrorCode::PermissionDenied, "{borrowing:?}");
    let foreign = device_mutation(
        &session,
        host.environment_id,
        Method::WorkflowRearm,
        &rearming(owners_run.causal_root_id, own_grant, 0),
    )
    .await
    .expect_err("the chain is the owner's");
    assert_eq!(foreign.code, ErrorCode::InvalidArgument, "{foreign:?}");
    assert!(
        foreign.message.contains("not found"),
        "it learns nothing of the chain: {foreign:?}"
    );
    let refused = device_mutation(
        &session,
        host.environment_id,
        Method::WorkflowEnable,
        &WorkflowEnableParams {
            workflow_id: borrowed.workflow_id,
            revision: borrowed.revision,
        },
    )
    .await
    .expect_err("a device cannot enable the owner's workflow");
    // Answered as a revision that is not installed, naming no grant.
    assert_eq!(refused.code, ErrorCode::InvalidArgument, "{refused:?}");
    assert!(refused.message.contains("not found"), "{refused:?}");
    assert!(
        !refused.message.contains(&owners.to_string()),
        "{refused:?}"
    );

    // A revoked device's grant runs nothing, whoever asks: the pairing record is where its
    // revocation is written, and the workflow's grant is read from there before anything runs.
    host.controller()
        .devices()
        .revoke(record.device_id, kr_ipc::now_ms())
        .expect("the device is revoked");
    let enable_again = WorkflowEnableParams {
        workflow_id: document.workflow_id,
        revision: document.revision,
    };
    typed::<WorkflowEnableResult>(
        &control
            .mutate(
                Method::WorkflowEnable,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget::environment(host.environment_id),
                &enable_again,
            )
            .await
            .expect("the call reaches the daemon")
            .expect("the owner enables the device's workflow again"),
    );
    let refused = failure(
        control
            .mutate(
                Method::WorkflowRun,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget::environment(host.environment_id),
                &WorkflowRunParams {
                    workflow_id: document.workflow_id,
                    revision: document.revision,
                    event_id: "evt-after-revocation".to_owned(),
                    event_type: "manual".to_owned(),
                    event_payload: Nullable::null(),
                },
            )
            .await
            .expect("the call reaches the daemon"),
    );
    assert_eq!(refused.code, ErrorCode::PermissionDenied, "{refused:?}");
    assert!(refused.message.contains("revoked"), "{refused:?}");

    host.stop().await;
}

/// KR-REQ-19.04 and KR-REQ-18.04 at the paired-device ingress: a workflow under a device's own
/// grant carries out the change-set node that grant allows, and the version it writes names the
/// run that asked for it. The write is held under the device's grant inside the change-set
/// service's own transaction, so the workflow reaches no further than the grant does while the
/// write prepares.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_workflow_under_a_paired_devices_grant_captures_under_that_grant() {
    let owner = kr_crypto::keys::DeviceKeys::generate().expect("owner keys");
    let host = net_support::Host::start(&owner).await;
    let device = net_support::Device::create().await;
    let record = net_support::pair_with(
        &host,
        &device,
        &owner,
        net_support::proposal(&[ActionRight::AutomationManage, ActionRight::ChangesetCreate]),
    )
    .await;
    let session = net_support::connect(&host, &device, &record).await;
    let own_grant = record.grant.grant_id;

    // The owner adopts the workspace the device's workflow reads.
    let mut control = host.client().await;
    let workspace = adopted_workspace(&mut control, host.environment_id, host.work()).await;

    let document = definition(
        workflow_id(40),
        own_grant,
        "a device's capture",
        capture_node(workspace),
    );
    device_mutation(
        &session,
        host.environment_id,
        Method::WorkflowInstall,
        &WorkflowInstallParams {
            workflow_id: document.workflow_id,
            revision: document.revision,
            definition: document.clone(),
            grant_reference: document.grant_reference,
        },
    )
    .await
    .expect("a device installs a capture under its own grant");
    device_mutation(
        &session,
        host.environment_id,
        Method::WorkflowEnable,
        &WorkflowEnableParams {
            workflow_id: document.workflow_id,
            revision: document.revision,
        },
    )
    .await
    .expect("a device enables its own workflow");
    let (run_id, status) = device_run(&session, host.environment_id, &document).await;
    assert_eq!(status, WorkflowRunStatus::Completed, "{run_id:?}");

    let read: WorkflowReadResult = session
        .read(
            Method::WorkflowRead,
            &WorkflowReadParams {
                workflow_id: Nullable::some(document.workflow_id),
                revision: Nullable::some(document.revision),
                run_id: Nullable::some(run_id),
                causal_root_id: Nullable::null(),
            },
        )
        .await
        .expect("a device reads its own run");
    assert_eq!(read.node_receipts.len(), 1);
    assert_eq!(read.node_receipts[0].status, NodeStatus::Success);
    let captured = read.node_receipts[0]
        .output
        .0
        .as_ref()
        .expect("the receipt carries what the capture produced");
    let version: ChangesetReadResult = typed(
        &control
            .request(
                Method::ChangesetRead,
                &ChangesetReadParams {
                    change_set_id: first_change_set(captured),
                    version: Nullable::null(),
                },
            )
            .await
            .expect("the call reaches the daemon")
            .expect("changeset.read succeeds"),
    );
    assert_eq!(
        version.version.provenance.workflow_run_id.0,
        Some(run_id),
        "the version records the device's run"
    );

    host.stop().await;
}

/// The versions the environment's change-set store holds, read from the store itself.
fn versions_in(environment: &kr_ipc::paths::EnvironmentPaths) -> i64 {
    let store = rusqlite::Connection::open(
        environment
            .state_dir()
            .join(kr_changeset::store::CHANGESETS_DIRECTORY)
            .join(kr_changeset::store::STORE_FILE_NAME),
    )
    .expect("opens the change-set store");
    store
        .query_row("SELECT COUNT(*) FROM versions", [], |row| row.get(0))
        .expect("counts the versions")
}

/// KR-REQ-19.04: a grant withdrawn between a node's change-set write passing its checks and the
/// change-set store's transaction stops the write. The node passed every check before its effect
/// began; the grant is asked again inside the store's own transaction, under the daemon's hold, so
/// the capture writes nothing once the grant is gone, and the node pauses on the refusal rather
/// than failing. The capture is stopped after the check that comes before it reads the working
/// tree, and the grant is withdrawn there, so the withdrawal cannot come before that check or
/// after the store's.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_grant_withdrawn_while_the_change_set_write_waits_writes_nothing() {
    let host = host().await;
    let environment = host._temp.environment();
    let mut control = client(&host).await;
    let workspace = adopted_workspace(&mut control, host.environment_id, host.work()).await;
    host.issue(grant_id(19), &[ActionRight::ChangesetCreate]);
    let document = definition(
        workflow_id(19),
        grant_id(19),
        "a capture that waits for the store",
        capture_node(workspace),
    );
    install(&mut control, &host, &document).await;
    enable(&mut control, &host, &document).await;
    assert_eq!(versions_in(&environment), 0);

    // The run passes every check the engine and the runner make, and its capture is stopped before
    // it reads the working tree and asks the change-set store for anything.
    let (arrived, go) = host
        .controller
        .automation()
        .pause_the_capture_after_its_admission();
    let mut running = {
        let host_environment = host.environment_id;
        let endpoint = host.endpoint.clone();
        let document = document.clone();
        tokio::spawn(async move {
            let mut control = LocalClient::connect(&endpoint, LocalClientKind::Cli, build())
                .await
                .expect("connects to the control endpoint");
            control
                .mutate(
                    Method::WorkflowRun,
                    ActionId::new(kr_ipc::new_uuid()),
                    ActionTarget::environment(host_environment),
                    &WorkflowRunParams {
                        workflow_id: document.workflow_id,
                        revision: document.revision,
                        event_id: "evt-while-busy".to_owned(),
                        event_type: "manual".to_owned(),
                        event_payload: Nullable::null(),
                    },
                )
                .await
                .expect("the call reaches the daemon")
        })
    };
    let stopped = tokio::task::spawn_blocking(move || arrived.recv_timeout(LIVENESS));
    // A run that is answered first never reaches the capture: it fails naming that, and does not
    // wait for the liveness bound with its answer unread.
    tokio::select! {
        reached = stopped => {
            reached
                .expect("the wait for the capture ends")
                .expect("the capture reached the place it is stopped at within the liveness bound");
        }
        answered = &mut running => {
            panic!("the run was answered before its capture was stopped: {answered:?}");
        }
    }

    // The grant is withdrawn while the capture is stopped, and then the capture goes on.
    host.controller
        .sharing()
        .grants()
        .revoke(grant_id(19), kr_ipc::now_ms().get(), || Ok(()))
        .expect("the grant is withdrawn");
    go.send(()).expect("the capture goes on");

    let refused = running
        .await
        .expect("the run answers")
        .expect_err("the withdrawn grant stops the write");
    assert_eq!(refused.code, ErrorCode::PermissionDenied, "{refused:?}");
    assert!(refused.message.contains("revoked"), "{refused:?}");
    assert_eq!(versions_in(&environment), 0, "nothing was captured");
    let read: WorkflowReadResult = typed(
        &control
            .request(
                Method::WorkflowRead,
                &WorkflowReadParams {
                    workflow_id: Nullable::some(document.workflow_id),
                    revision: Nullable::some(document.revision),
                    run_id: Nullable::null(),
                    causal_root_id: Nullable::null(),
                },
            )
            .await
            .expect("the call reaches the daemon")
            .expect("workflow.read succeeds"),
    );
    assert_eq!(read.runs.len(), 1);
    assert_eq!(read.runs[0].status, WorkflowRunStatus::Paused);

    host.clients.abort();
}

/// What the workspace's file held when a workflow captured it.
const TREE_AT_THE_CAPTURE: &[u8] = b"changed after the commit\n";

/// What the same file holds after another writer has been at it.
const TREE_AFTER_ANOTHER_WRITER: &[u8] = b"the agent has moved on\n";

/// Captures the workspace once, through a workflow of its own, and returns the version it made.
async fn a_captured_version(
    control: &mut LocalClient,
    host: &Host,
    workspace: WorkspaceId,
    number: u8,
) -> kr_protocol::changeset::VersionRef {
    host.issue(grant_id(number), &[ActionRight::ChangesetCreate]);
    let document = definition(
        workflow_id(number),
        grant_id(number),
        "captures a version to apply",
        capture_node(workspace),
    );
    install(control, host, &document).await;
    enable(control, host, &document).await;
    let run: WorkflowRunResult = typed(
        &start(control, host, &document, "evt-capture")
            .await
            .expect("the capture run succeeds"),
    );
    assert_eq!(run.status, WorkflowRunStatus::Completed, "{run:?}");
    match run_receipts(control, &document, run.run_id)
        .await
        .node_receipts[0]
        .output
        .0
        .as_ref()
        .expect("the receipt carries the version")
    {
        kr_protocol::automation::NodeOutput::CaptureChangeset { version } => *version,
        other => panic!("a capture produces a captured version, not {other:?}"),
    }
}

/// The run and receipts `workflow.read` answers for one run of a revision.
async fn run_receipts(
    control: &mut LocalClient,
    document: &WorkflowDefinition,
    run_id: kr_protocol::ids::WorkflowRunId,
) -> WorkflowReadResult {
    typed(
        &control
            .request(
                Method::WorkflowRead,
                &WorkflowReadParams {
                    workflow_id: Nullable::some(document.workflow_id),
                    revision: Nullable::some(document.revision),
                    run_id: Nullable::some(run_id),
                    causal_root_id: Nullable::null(),
                },
            )
            .await
            .expect("the call reaches the daemon")
            .expect("workflow.read succeeds"),
    )
}

/// The parameters of an apply node as a stored node carries them: the version, to a proposal,
/// expecting the working tree's file to hold `holds`.
fn apply_params(
    workspace_id: WorkspaceId,
    version: kr_protocol::changeset::VersionRef,
    holds: &[u8],
) -> serde_json::Value {
    serde_json::to_value(kr_protocol::changeset::DiffApplyParams {
        change_set_id: version.change_set_id,
        version: version.version,
        destination: kr_protocol::changeset::DestinationClass::Proposal,
        workspace_id: Nullable::some(workspace_id),
        expected_reference: Nullable::null(),
        affected: vec![kr_protocol::changeset::AffectedVersion {
            path: "README.md".to_owned(),
            expected_worktree_digest: Nullable::some(kr_changeset::objects::digest_of(holds)),
            expected_index_object_id: Nullable::null(),
            expected_index_mode: Nullable::null(),
            check_index: false,
        }],
        paths: vec!["README.md".to_owned()],
        preflight_only: false,
        acknowledged_limitations: Vec::new(),
    })
    .expect("the node's typed parameters")
}

/// Installs and enables a one-node apply workflow under a grant of its own that holds only the
/// right to apply a diff, scoped to `scope` when one is named.
async fn an_apply_workflow(
    control: &mut LocalClient,
    host: &Host,
    number: u8,
    scope: Option<WorkspaceId>,
    params: &serde_json::Value,
) -> WorkflowDefinition {
    host.issue(grant_id(number), &[ActionRight::FilesApplyDiff]);
    let mut document = definition(
        workflow_id(number),
        grant_id(number),
        "applies a version",
        WorkflowNode {
            node_id: "apply".to_owned(),
            action_kind: WorkflowActionKind::ApplyDiff,
            action_params: params.to_string(),
            declared_environment: Nullable::null(),
        },
    );
    if let Some(workspace_id) = scope {
        document.resource_scope = WorkflowResourceScope {
            workspace_id: Nullable::some(workspace_id),
            ..WorkflowResourceScope::default()
        };
    }
    install(control, host, &document).await;
    enable(control, host, &document).await;
    document
}

/// Why the journal says a run's node failed.
fn why_the_node_failed(host: &Host, run_id: kr_protocol::ids::WorkflowRunId) -> String {
    journal_reader(host)
        .query_row(
            "SELECT error_json FROM node_receipts WHERE run_id = ?1",
            [run_id.to_string()],
            |row| row.get(0),
        )
        .expect("the failed node's reason")
}

/// The proposal version a run's receipt names, read from the change-set store.
async fn the_proposal_a_receipt_names(
    control: &mut LocalClient,
    receipt: &kr_protocol::automation::NodeReceiptSummary,
) -> kr_protocol::changeset::ChangeSetVersionRecord {
    let Some(kr_protocol::automation::NodeOutput::ApplyDiff {
        proposal_version, ..
    }) = receipt.output.0.as_ref()
    else {
        panic!("an applied node's receipt names what it applied: {receipt:?}");
    };
    let proposal = proposal_version.0.expect("a proposal names its version");
    let read: ChangesetReadResult = typed(
        &control
            .request(
                Method::ChangesetRead,
                &ChangesetReadParams {
                    change_set_id: proposal.change_set_id,
                    version: Nullable::some(proposal.version),
                },
            )
            .await
            .expect("the call reaches the daemon")
            .expect("changeset.read succeeds"),
    );
    read.version
}

/// KR-REQ-18.04: an `apply_diff` node applies the version it names to a proposal and records the
/// run that asked for it. The proposal is a new version in the change-set store whose provenance
/// names the run, and no working tree is written.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_apply_diff_node_applies_a_version_as_a_proposal_and_records_the_run() {
    let host = host().await;
    let environment = host._temp.environment();
    let mut control = client(&host).await;
    let workspace = adopted_workspace(&mut control, host.environment_id, host.work()).await;
    let version = a_captured_version(&mut control, &host, workspace, 50).await;
    let captured = versions_in(&environment);

    let document = an_apply_workflow(
        &mut control,
        &host,
        51,
        None,
        &apply_params(workspace, version, TREE_AT_THE_CAPTURE),
    )
    .await;
    let run: WorkflowRunResult = typed(
        &start(&mut control, &host, &document, "evt-apply")
            .await
            .expect("the apply run is admitted"),
    );
    assert_eq!(run.status, WorkflowRunStatus::Completed, "{run:?}");

    let read = run_receipts(&mut control, &document, run.run_id).await;
    let receipt = &read.node_receipts[0];
    assert_eq!(receipt.status, NodeStatus::Success, "{receipt:?}");
    let Some(kr_protocol::automation::NodeOutput::ApplyDiff {
        applied_version,
        destination,
        outcome,
        proposal_version,
    }) = receipt.output.0.as_ref()
    else {
        panic!("the receipt carries what the apply produced: {receipt:?}");
    };
    assert_eq!(*applied_version, version);
    assert_eq!(
        *destination,
        kr_protocol::changeset::DestinationClass::Proposal
    );
    assert_eq!(
        *outcome,
        Nullable::some(kr_protocol::changeset::ApplyOutcomeClass::Applied)
    );
    assert!(proposal_version.0.is_some(), "a proposal names its version");

    // The proposal exists and names the run that asked for it, whatever the document said.
    let proposal = the_proposal_a_receipt_names(&mut control, receipt).await;
    assert_eq!(
        proposal.provenance.workflow_run_id.0,
        Some(run.run_id),
        "the proposal records the run that applied it"
    );
    assert_eq!(proposal.provenance.method, "diff.apply");
    assert_eq!(
        versions_in(&environment),
        captured + 2,
        "an apply to a proposal records the destination as it was and the proposal"
    );
    assert_eq!(
        std::fs::read(host.work().join("source/README.md")).expect("the tree is there"),
        TREE_AT_THE_CAPTURE,
        "a proposal writes to no working tree"
    );

    host.clients.abort();
}

/// KR-REQ-18.04 and KR-REQ-19.04: a grant withdrawn after an apply has passed every check the node
/// makes and before the change-set store's transaction stops the write. The grant is asked again
/// inside the store's own transaction, under the daemon's hold, so the apply writes nothing once
/// the grant is gone, and the node pauses on the refusal rather than failing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_grant_withdrawn_while_an_apply_waits_writes_nothing() {
    let host = host().await;
    let environment = host._temp.environment();
    let mut control = client(&host).await;
    let workspace = adopted_workspace(&mut control, host.environment_id, host.work()).await;
    let version = a_captured_version(&mut control, &host, workspace, 52).await;
    let captured = versions_in(&environment);
    let document = an_apply_workflow(
        &mut control,
        &host,
        53,
        None,
        &apply_params(workspace, version, TREE_AT_THE_CAPTURE),
    )
    .await;

    let (arrived, go) = host
        .controller
        .automation()
        .pause_the_apply_after_its_admission();
    let mut running = {
        let host_environment = host.environment_id;
        let endpoint = host.endpoint.clone();
        let document = document.clone();
        tokio::spawn(async move {
            let mut control = LocalClient::connect(&endpoint, LocalClientKind::Cli, build())
                .await
                .expect("connects to the control endpoint");
            control
                .mutate(
                    Method::WorkflowRun,
                    ActionId::new(kr_ipc::new_uuid()),
                    ActionTarget::environment(host_environment),
                    &WorkflowRunParams {
                        workflow_id: document.workflow_id,
                        revision: document.revision,
                        event_id: "evt-while-busy".to_owned(),
                        event_type: "manual".to_owned(),
                        event_payload: Nullable::null(),
                    },
                )
                .await
                .expect("the call reaches the daemon")
        })
    };
    let stopped = tokio::task::spawn_blocking(move || arrived.recv_timeout(LIVENESS));
    tokio::select! {
        reached = stopped => {
            reached
                .expect("the wait for the apply ends")
                .expect("the apply reached the place it is stopped at within the liveness bound");
        }
        answered = &mut running => {
            panic!("the run was answered before its apply was stopped: {answered:?}");
        }
    }

    host.controller
        .sharing()
        .grants()
        .revoke(grant_id(53), kr_ipc::now_ms().get(), || Ok(()))
        .expect("the grant is withdrawn");
    go.send(()).expect("the apply goes on");

    let refused = running
        .await
        .expect("the run answers")
        .expect_err("the withdrawn grant stops the write");
    assert_eq!(refused.code, ErrorCode::PermissionDenied, "{refused:?}");
    assert!(refused.message.contains("revoked"), "{refused:?}");
    assert_eq!(
        versions_in(&environment),
        captured,
        "nothing was recorded by the apply"
    );
    let read: WorkflowReadResult = typed(
        &control
            .request(
                Method::WorkflowRead,
                &WorkflowReadParams {
                    workflow_id: Nullable::some(document.workflow_id),
                    revision: Nullable::some(document.revision),
                    run_id: Nullable::null(),
                    causal_root_id: Nullable::null(),
                },
            )
            .await
            .expect("the call reaches the daemon")
            .expect("workflow.read succeeds"),
    );
    assert_eq!(read.runs.len(), 1);
    assert_eq!(read.runs[0].status, WorkflowRunStatus::Paused);

    host.clients.abort();
}

/// The references a repository holds, as Git lists them.
fn references_of(repository: &Path) -> Vec<u8> {
    std::process::Command::new("git")
        .arg("-C")
        .arg(repository)
        .args(["for-each-ref", "--format=%(refname) %(objectname)"])
        .output()
        .expect("git lists the references")
        .stdout
}

/// KR-REQ-18.04: an `apply_diff` node whose destination is not a plain proposal is refused, with
/// the reason, before anything is read. Each row is a node a stored definition can hold; each
/// fails the node and leaves the working tree, the repository's references and the change-set
/// versions as they were.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_apply_diff_node_that_is_not_a_plain_proposal_is_refused_with_its_reason() {
    use kr_protocol::changeset::DestinationClass;

    let host = host().await;
    let environment = host._temp.environment();
    let mut control = client(&host).await;
    let workspace = adopted_workspace(&mut control, host.environment_id, host.work()).await;
    let version = a_captured_version(&mut control, &host, workspace, 54).await;
    // The tree moves on after the capture, so applying the version in place would change its bytes.
    let tree = host.work().join("source");
    std::fs::write(tree.join("README.md"), TREE_AFTER_ANOTHER_WRITER).expect("the tree changes");
    let captured = versions_in(&environment);
    let references = references_of(&tree);

    let mut shared = apply_params(workspace, version, TREE_AFTER_ANOTHER_WRITER);
    shared["destination"] = serde_json::json!("shared_existing");
    shared["acknowledged_limitations"] = serde_json::to_value(kr_changeset::apply::limitations(
        DestinationClass::SharedExisting,
    ))
    .expect("the limitations");
    let mut shared_preflight = shared.clone();
    shared_preflight["preflight_only"] = serde_json::json!(true);
    let mut reference = apply_params(workspace, version, TREE_AFTER_ANOTHER_WRITER);
    reference["destination"] = serde_json::json!("versioned_reference");
    reference["expected_reference"] =
        serde_json::json!({ "name": "refs/heads/main", "expected_old_value": null });
    let mut reference_preflight = reference.clone();
    reference_preflight["preflight_only"] = serde_json::json!(true);
    let missing = kr_protocol::changeset::VersionRef {
        change_set_id: kr_protocol::ids::ChangeSetId::new(Uuid::from_bytes([0x5e; 16])),
        version: kr_protocol::ids::ChangeSetVersion::new(1),
    };
    let mut shared_of_nothing = apply_params(workspace, missing, TREE_AFTER_ANOTHER_WRITER);
    shared_of_nothing["destination"] = shared["destination"].clone();
    shared_of_nothing["acknowledged_limitations"] = shared["acknowledged_limitations"].clone();
    let mut reference_of_nothing = reference.clone();
    reference_of_nothing["change_set_id"] = serde_json::json!(missing.change_set_id);
    let mut proposal_naming_a_reference =
        apply_params(workspace, version, TREE_AFTER_ANOTHER_WRITER);
    proposal_naming_a_reference["expected_reference"] = reference["expected_reference"].clone();
    let mut proposal_preflight = apply_params(workspace, version, TREE_AFTER_ANOTHER_WRITER);
    proposal_preflight["preflight_only"] = serde_json::json!(true);

    // Each row: the node, and the words the failure must hold.
    let rows: [(&str, &serde_json::Value, &[&str]); 8] = [
        (
            "a: a direct apply to the shared tree",
            &shared,
            &["shared_existing", "proposal"],
        ),
        (
            "b: a versioned reference",
            &reference,
            &["versioned_reference", "proposal"],
        ),
        (
            "c: a versioned reference, preflight only",
            &reference_preflight,
            &["versioned_reference", "proposal"],
        ),
        (
            "d: a direct apply of a version that does not exist",
            &shared_of_nothing,
            &["shared_existing", "proposal"],
        ),
        (
            "d: a versioned reference of a version that does not exist",
            &reference_of_nothing,
            &["versioned_reference", "proposal"],
        ),
        (
            "e: a proposal that names a reference",
            &proposal_naming_a_reference,
            &["reference", "proposal"],
        ),
        (
            "f: a proposal, preflight only",
            &proposal_preflight,
            &["preflight", "proposal"],
        ),
        (
            "g: a direct apply, preflight only",
            &shared_preflight,
            &["shared_existing", "proposal"],
        ),
    ];
    for (position, (row, params, words)) in rows.iter().enumerate() {
        let number = 55 + u8::try_from(position).expect("a few rows");
        let document = an_apply_workflow(&mut control, &host, number, None, params).await;
        let started = start(&mut control, &host, &document, "evt-refused").await;
        assert!(
            started.is_ok(),
            "row {row}: the run is admitted and the node fails: {started:?}"
        );
        let run: WorkflowRunResult = typed(&started.expect("checked above"));
        assert_eq!(run.status, WorkflowRunStatus::Failed, "row {row}: {run:?}");
        let read = run_receipts(&mut control, &document, run.run_id).await;
        assert_eq!(
            read.node_receipts[0].status,
            NodeStatus::Failed,
            "row {row}: {read:?}"
        );
        let why = why_the_node_failed(&host, run.run_id);
        for word in *words {
            assert!(why.contains(word), "row {row} names {word}: {why}");
        }
        assert_eq!(
            std::fs::read(tree.join("README.md")).expect("the tree is there"),
            TREE_AFTER_ANOTHER_WRITER,
            "row {row}: the working tree is as it was"
        );
        assert_eq!(
            references_of(&tree),
            references,
            "row {row}: the references"
        );
        assert_eq!(
            versions_in(&environment),
            captured,
            "row {row}: the versions"
        );
    }

    host.clients.abort();
}

/// KR-REQ-18.04 and KR-REQ-19.04: an apply of a version captured from another workspace than the
/// workflow's scope names is refused, and nothing is recorded: a version identifier is not a way
/// to read another workspace's work.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_apply_of_a_version_from_another_workspace_is_refused() {
    let host = host().await;
    let environment = host._temp.environment();
    let mut control = client(&host).await;
    let workspace = adopted_workspace(&mut control, host.environment_id, host.work()).await;
    let version = a_captured_version(&mut control, &host, workspace, 63).await;
    let captured = versions_in(&environment);
    let elsewhere_directory = tempfile::tempdir().expect("a directory for the other workspace");
    let elsewhere = adopted_workspace(
        &mut control,
        host.environment_id,
        elsewhere_directory.path(),
    )
    .await;

    let document = an_apply_workflow(
        &mut control,
        &host,
        64,
        Some(elsewhere),
        &apply_params(elsewhere, version, TREE_AT_THE_CAPTURE),
    )
    .await;
    let started = start(&mut control, &host, &document, "evt-elsewhere").await;
    assert!(
        started.is_err(),
        "the apply of another workspace's version is refused: {started:?}"
    );
    let refused = failure(started);
    assert_eq!(refused.code, ErrorCode::PermissionDenied, "{refused:?}");
    assert!(
        refused.message.contains(&workspace.to_string())
            && refused.message.contains(&elsewhere.to_string()),
        "{refused:?}"
    );
    assert_eq!(
        versions_in(&environment),
        captured,
        "nothing was recorded for another workspace's version"
    );

    host.clients.abort();
}

/// KR-REQ-18.04: an apply whose expectation of the destination no longer holds fails the node with
/// the change-set service's words, and writes nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stale_expectation_fails_the_node_and_writes_nothing() {
    let host = host().await;
    let environment = host._temp.environment();
    let mut control = client(&host).await;
    let workspace = adopted_workspace(&mut control, host.environment_id, host.work()).await;
    let version = a_captured_version(&mut control, &host, workspace, 65).await;
    let captured = versions_in(&environment);

    // The node expects what the tree held at the capture, and another writer has changed it since.
    std::fs::write(
        host.work().join("source/README.md"),
        TREE_AFTER_ANOTHER_WRITER,
    )
    .expect("the tree changes");
    let document = an_apply_workflow(
        &mut control,
        &host,
        66,
        None,
        &apply_params(workspace, version, TREE_AT_THE_CAPTURE),
    )
    .await;
    let run: WorkflowRunResult = typed(
        &start(&mut control, &host, &document, "evt-stale")
            .await
            .expect("the apply run is admitted"),
    );
    assert_eq!(run.status, WorkflowRunStatus::Failed, "{run:?}");
    let read = run_receipts(&mut control, &document, run.run_id).await;
    assert_eq!(read.node_receipts[0].status, NodeStatus::Failed);
    let why = why_the_node_failed(&host, run.run_id);
    assert!(why.contains("README.md"), "the words name the path: {why}");
    assert_eq!(versions_in(&environment), captured, "nothing was recorded");

    host.clients.abort();
}

/// A device other than this host, which a grant issued to it reaches the host over the network.
fn another_device() -> kr_protocol::ids::DeviceId {
    kr_protocol::ids::DeviceId::new(Uuid::from_bytes([0x7d; 16]))
}

/// Writes a grant carrying `rights` to `recipient`, running out at `expiry`, into this daemon's
/// grant store.
fn issue_grant(
    host: &Host,
    grant_id: GrantId,
    recipient: kr_protocol::ids::DeviceId,
    rights: &[ActionRight],
    expiry: GrantExpiry,
) -> Grant {
    let issuer = kr_protocol::ids::DeviceId::new(host.environment_id.get());
    let grant = Grant {
        grant_id,
        parent_grant_id: Nullable::null(),
        issuer_device_id: issuer,
        recipient_device_id: recipient,
        authority_revision: host.controller.policy().authority_revision(),
        environment_selector: EnvironmentSelector::Any,
        session_selector: SessionSelector::Any,
        actions: rights.iter().copied().collect(),
        history: HistoryScope {
            lower_bound_ms: Nullable::null(),
            include_live_screen: false,
            named_questions: CanonicalSet::new(),
            named_approvals: CanonicalSet::new(),
        },
        expiry,
        organisation: Nullable::null(),
    };
    host.controller
        .sharing()
        .grants()
        .issue(
            &GrantRecord {
                grant: grant.clone(),
                session_id: None,
                issued_at_ms: 1_000,
                activated_at_ms: Some(1_000),
                revoked_at_ms: None,
                revoked_by_parent: None,
            },
            || Ok(()),
        )
        .expect("the grant is written");
    grant
}

/// The bounded offline validity holds a workflow's grant on the continuous clock it was anchored
/// on, as it holds a device's own request. The daemon runs on clocks this test moves by hand: the
/// continuous clock runs past the bound while the wall clock is wound back, and a decision taken
/// then is refused all the same, although UTC, through the host's floor, is still inside the
/// bound. Nothing here reads the machine's clocks and nothing sleeps.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_workflow_grant_is_held_to_the_offline_bound_on_the_continuous_clock() {
    use kr_automation::{AuthoritySource, AutomationError};
    use kr_controller::automation::HostGrants;
    use std::sync::atomic::{AtomicU64, Ordering};

    const T: u64 = 1_767_225_600_000;
    let continuous = kr_transport::clock::ManualClock::new();
    let wall = Arc::new(AtomicU64::new(T));
    let host = host_on(Clocks {
        continuous: Arc::new(continuous.clone()),
        wall: WallClock::from_fn({
            let wall = Arc::clone(&wall);
            move || wall.load(Ordering::SeqCst)
        }),
    })
    .await;
    host.controller
        .update_policy(|policy| {
            policy.set_offline_validity(Some(kr_protocol::sharing::OfflineValidityPolicy {
                maximum_offline_ms: kr_protocol::scalars::DurationMs::new(200),
                last_synchronised_at_ms: Nullable::some(kr_protocol::scalars::TimestampMs::new(T)),
            }));
        })
        .expect("the owner chooses an offline bound of a fifth of a second");
    let grant = issue_grant(
        &host,
        grant_id(21),
        another_device(),
        &[ActionRight::ChangesetCreate],
        GrantExpiry::Never,
    );
    let grants = HostGrants::for_daemon(&host.controller);
    grants.grant(grant.grant_id, T).expect("inside the bound");
    // The bound is an end the grant stands on, and a command that starts later than the node
    // asks is held to it.
    let (_, ends_in) = grants
        .grant_standing(grant.grant_id, T)
        .expect("inside the bound");
    assert!(
        ends_in.is_some_and(|ends_in| ends_in <= std::time::Duration::from_millis(201)
            && ends_in >= std::time::Duration::from_millis(200)),
        "the bound is the end of a window of two hundred milliseconds: {ends_in:?}"
    );

    // The control: a hundred milliseconds on both clocks, still inside the bound.
    continuous.advance(std::time::Duration::from_millis(100));
    wall.store(T + 100, Ordering::SeqCst);
    grants
        .grant(grant.grant_id, T + 100)
        .expect("inside the bound a hundred milliseconds on");
    let (_, ends_in) = grants
        .grant_standing(grant.grant_id, T + 100)
        .expect("inside the bound a hundred milliseconds on");
    assert!(
        ends_in.is_some_and(|ends_in| ends_in <= std::time::Duration::from_millis(101)
            && ends_in >= std::time::Duration::from_millis(100)),
        "a hundred milliseconds of the window are left: {ends_in:?}"
    );

    // Two hundred more on the continuous clock, and the wall clock wound back five seconds. The
    // host's floor holds UTC at T + 100, inside the bound, so only the continuous clock can refuse.
    continuous.advance(std::time::Duration::from_millis(200));
    wall.store(T - 5_000, Ordering::SeqCst);
    let refused = grants
        .grant(grant.grant_id, T - 5_000)
        .expect_err("the bound ran out on the continuous clock");
    assert!(
        matches!(&refused, AutomationError::PermissionDenied(detail) if detail.contains("offline")),
        "{refused}"
    );

    host.clients.abort();
}

/// A continuous clock a test moves by hand, which says when one thread has read it.
///
/// A decision takes the caller's moment on the continuous clock before it waits for anything. A
/// test that moves the clock after that reading, and lets storage go only then, has the decision
/// wait out the time it moved: whichever step of the decision the thread had reached by then, the
/// time between its first reading and its last is the time the decision waited.
#[derive(Clone, Debug)]
struct WatchedClock {
    clock: kr_transport::clock::ManualClock,
    watched: Arc<std::sync::Mutex<Option<std::thread::ThreadId>>>,
    read: Arc<tokio::sync::Notify>,
}

impl WatchedClock {
    fn new() -> Self {
        Self {
            clock: kr_transport::clock::ManualClock::new(),
            watched: Arc::new(std::sync::Mutex::new(None)),
            read: Arc::new(tokio::sync::Notify::new()),
        }
    }

    /// Has the calling thread's readings of this clock reported.
    fn watch_this_thread(&self) {
        *self.watched.lock().expect("the watched thread") = Some(std::thread::current().id());
    }

    /// Waits until the watched thread has read the clock.
    ///
    /// The wait turns on that reading and on nothing else; the bound only ends a test that would
    /// hang.
    async fn until_read(&self) {
        tokio::time::timeout(std::time::Duration::from_secs(60), self.read.notified())
            .await
            .expect("the decision read the continuous clock");
    }

    fn advance(&self, by: std::time::Duration) {
        self.clock.advance(by);
    }
}

impl kr_transport::clock::ContinuousClock for WatchedClock {
    fn now(&self) -> kr_transport::clock::ContinuousInstant {
        // The reading is taken before the test is told of it, so a test that moves the clock on
        // being told moves it after this reading and not before.
        let at = self.clock.now();
        if *self.watched.lock().expect("the watched thread") == Some(std::thread::current().id()) {
            self.read.notify_one();
        }
        at
    }
}

/// A deadline that passes while a workflow's decision waits for storage is decided after the wait.
/// A refusal left its clock floor owed, and storage is held while the next decision writes it. The
/// offline bound runs out during that wait, so the decision that follows it is a refusal rather
/// than the permission the clock gave before the wait. The daemon runs on clocks this test moves
/// by hand: the continuous clock moves once the decision has taken its reading and before storage
/// is let go, so the machine's speed bears on no step but one. The daemon's write waits at most
/// five seconds for storage, and the test lets storage go within one wake of moving the clock.
/// Nothing here reads the machine's clocks and nothing sleeps.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_deadline_that_passes_while_the_floor_is_written_is_decided_after_the_write() {
    use kr_automation::{AuthoritySource, AutomationError};
    use kr_controller::automation::HostGrants;
    use std::sync::atomic::{AtomicU64, Ordering};

    const T: u64 = 1_767_225_600_000;
    let continuous = WatchedClock::new();
    let wall = Arc::new(AtomicU64::new(T));
    let host = host_on(Clocks {
        continuous: Arc::new(continuous.clone()),
        wall: WallClock::from_fn({
            let wall = Arc::clone(&wall);
            move || wall.load(Ordering::SeqCst)
        }),
    })
    .await;
    let environment = host._temp.environment();
    host.controller
        .update_policy(|policy| {
            policy.set_offline_validity(Some(kr_protocol::sharing::OfflineValidityPolicy {
                maximum_offline_ms: kr_protocol::scalars::DurationMs::new(400),
                last_synchronised_at_ms: Nullable::some(kr_protocol::scalars::TimestampMs::new(T)),
            }));
        })
        .expect("the owner chooses an offline bound of 400 milliseconds");
    let lasting = issue_grant(
        &host,
        grant_id(23),
        another_device(),
        &[ActionRight::ChangesetCreate],
        GrantExpiry::Never,
    );
    let expired = issue_grant(
        &host,
        grant_id(24),
        another_device(),
        &[ActionRight::ChangesetCreate],
        GrantExpiry::At {
            expires_at_ms: kr_protocol::scalars::TimestampMs::new(T - 1),
        },
    );
    let grants = Arc::new(HostGrants::for_daemon(&host.controller));
    grants.grant(lasting.grant_id, T).expect("inside the bound");

    // A grant that has already run out is refused while the host's policy cannot be written, so
    // the floor that refusal stood on is owed.
    let registry =
        rusqlite::Connection::open(environment.registry_database()).expect("opens the registry");
    registry
        .busy_timeout(std::time::Duration::from_secs(5))
        .expect("waits for the daemon's writes");
    registry
        .execute_batch(
            "CREATE TRIGGER refuse_policy BEFORE INSERT ON host_authority
             WHEN NEW.key = 'policy'
             BEGIN SELECT RAISE(ABORT, 'no room'); END;",
        )
        .expect("the fault is in place");
    let owed = grants
        .grant(expired.grant_id, T + 50)
        .expect_err("an expired grant is refused");
    assert!(
        matches!(owed, AutomationError::AuthorityUnavailable(_)),
        "{owed}"
    );

    // Storage can take the write again, but another writer holds it while the next decision is
    // taken, for longer than the bound has left: the decision has read the clock, and the time
    // that passes before storage is let go is time it waited.
    registry
        .execute_batch("DROP TRIGGER refuse_policy; BEGIN IMMEDIATE;")
        .expect("storage is held");
    let deciding = {
        let grants = Arc::clone(&grants);
        let continuous = continuous.clone();
        std::thread::spawn(move || {
            continuous.watch_this_thread();
            grants.grant(lasting.grant_id, T)
        })
    };
    continuous.until_read().await;
    continuous.advance(std::time::Duration::from_millis(600));
    registry
        .execute_batch("ROLLBACK;")
        .expect("storage is free");
    let refused = deciding
        .join()
        .expect("the decision returns")
        .expect_err("the bound ran out while the decision waited for storage");
    assert!(
        matches!(&refused, AutomationError::PermissionDenied(detail) if detail.contains("offline")),
        "{refused}"
    );

    host.clients.abort();
}

/// A grant that expires while a workflow's decision waits for storage is refused after the wait.
/// The owner's own grant is held to no offline bound, so its expiry in UTC is the only deadline:
/// the decision is taken at the caller's reading advanced by the time the write took, not at the
/// reading the caller took before it.
///
/// The daemon runs on clocks this test moves by hand: the continuous clock moves once the decision
/// has taken its reading and before storage is let go, so the machine's speed bears on no step but
/// one. The daemon's write waits at most five seconds for storage; a decision refused because that
/// wait ran out (the store was held longer than the test meant, on a machine too busy to let it go)
/// was not decided after a write, and is made again on a host of its own, so that nothing an
/// earlier attempt left behind bears on the next.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_grant_that_expires_while_the_floor_is_written_is_refused_after_the_write() {
    use kr_automation::AutomationError;

    for _ in 0..5 {
        match an_expiring_grant_is_decided_while_the_floor_is_written().await {
            Err(AutomationError::AuthorityUnavailable(detail))
                if detail == kr_controller::grants::FLOOR_UNRECORDED => {}
            decided => {
                let refused =
                    decided.expect_err("the grant expired while the decision waited for storage");
                assert!(
                    matches!(&refused, AutomationError::PermissionDenied(detail) if detail.contains("expired")),
                    "{refused}"
                );
                return;
            }
        }
    }
    panic!("the daemon's wait for storage ran out in every attempt");
}

/// One attempt: a host on clocks the test moves, a floor owed its record, and the decision of a
/// grant that expires during the wait for storage.
async fn an_expiring_grant_is_decided_while_the_floor_is_written() -> kr_automation::Result<Grant> {
    use kr_automation::{AuthoritySource, AutomationError};
    use kr_controller::automation::HostGrants;
    use std::sync::atomic::{AtomicU64, Ordering};

    const T: u64 = 1_767_225_600_000;
    let continuous = WatchedClock::new();
    let wall = Arc::new(AtomicU64::new(T));
    let host = host_on(Clocks {
        continuous: Arc::new(continuous.clone()),
        wall: WallClock::from_fn({
            let wall = Arc::clone(&wall);
            move || wall.load(Ordering::SeqCst)
        }),
    })
    .await;
    let environment = host._temp.environment();
    let here = kr_protocol::ids::DeviceId::new(host.environment_id.get());
    let expiring = issue_grant(
        &host,
        grant_id(25),
        here,
        &[ActionRight::ChangesetCreate],
        GrantExpiry::At {
            expires_at_ms: kr_protocol::scalars::TimestampMs::new(T + 300),
        },
    );
    let expired = issue_grant(
        &host,
        grant_id(26),
        here,
        &[ActionRight::ChangesetCreate],
        GrantExpiry::At {
            expires_at_ms: kr_protocol::scalars::TimestampMs::new(T - 1),
        },
    );
    let grants = Arc::new(HostGrants::for_daemon(&host.controller));

    // A grant that has already run out is refused while the host's policy cannot be written, so
    // the floor that refusal stood on is owed.
    let registry =
        rusqlite::Connection::open(environment.registry_database()).expect("opens the registry");
    registry
        .busy_timeout(std::time::Duration::from_secs(5))
        .expect("waits for the daemon's writes");
    registry
        .execute_batch(
            "CREATE TRIGGER refuse_policy BEFORE INSERT ON host_authority
             WHEN NEW.key = 'policy'
             BEGIN SELECT RAISE(ABORT, 'no room'); END;",
        )
        .expect("the fault is in place");
    let owed = grants
        .grant(expired.grant_id, T + 50)
        .expect_err("an expired grant is refused");
    assert!(
        matches!(owed, AutomationError::AuthorityUnavailable(_)),
        "{owed}"
    );

    // The next decision waits for storage past the moment the first grant expires.
    registry
        .execute_batch("DROP TRIGGER refuse_policy; BEGIN IMMEDIATE;")
        .expect("storage is held");
    let deciding = {
        let grants = Arc::clone(&grants);
        let continuous = continuous.clone();
        std::thread::spawn(move || {
            continuous.watch_this_thread();
            grants.grant(expiring.grant_id, T)
        })
    };
    continuous.until_read().await;
    continuous.advance(std::time::Duration::from_millis(600));
    registry
        .execute_batch("ROLLBACK;")
        .expect("storage is free");
    let decided = deciding.join().expect("the decision returns");

    host.clients.abort();
    decided
}

/// KR-REQ-19.04: a workflow's grant is decided as a device's request is: narrowed to the rights
/// this host's configuration allows a grant to carry. A node that needs a right the configuration
/// removed is refused, whatever the grant was issued with.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_workflow_grant_is_narrowed_by_the_configured_rights_ceiling() {
    let host = host().await;
    let environment = host._temp.environment();
    let mut control = client(&host).await;
    let workspace = adopted_workspace(&mut control, host.environment_id, host.work()).await;
    host.issue(
        grant_id(22),
        &[ActionRight::ChangesetCreate, ActionRight::TerminalInput],
    );
    let document = definition(
        workflow_id(22),
        grant_id(22),
        "a capture the configuration no longer allows",
        capture_node(workspace),
    );
    install(&mut control, &host, &document).await;
    enable(&mut control, &host, &document).await;

    // The configuration allows grants terminal input and no longer the change-set right.
    write_configuration(
        &environment,
        &narrowing_document(&[ActionRight::AutomationManage, ActionRight::TerminalInput]),
    );
    let effective = host.controller.effective_configuration().await;
    assert!(
        effective.not_in_force.0.is_none(),
        "{:?}",
        effective.not_in_force
    );

    let mut control = client(&host).await;
    let refused = failure(start(&mut control, &host, &document, "evt-narrowed").await);
    assert_eq!(refused.code, ErrorCode::PermissionDenied, "{refused:?}");
    assert!(refused.message.contains("changeset.create"), "{refused:?}");

    host.clients.abort();
}

/// A capture node that requires a quiesced capture fails, and says why this host cannot hold its
/// workspace still: here, the user's own checkout, which the user's own tools write. Nothing is
/// captured.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_capture_that_requires_a_quiesced_tree_fails_and_names_why() {
    let host = host().await;
    let mut control = client(&host).await;
    let workspace = adopted_workspace(&mut control, host.environment_id, host.work()).await;
    host.issue(grant_id(24), &[ActionRight::ChangesetCreate]);
    let mut node = capture_node(workspace);
    let mut params: ChangesetCaptureParams =
        serde_json::from_str(&node.action_params).expect("the node's parameters");
    params.required_consistency =
        Nullable::some(kr_protocol::changeset::SourceConsistency::QuiescedCapture);
    node.action_params = serde_json::to_string(&params).expect("the node's parameters");
    let document = definition(
        workflow_id(24),
        grant_id(24),
        "a capture that needs a quiesced tree",
        node,
    );
    install(&mut control, &host, &document).await;
    enable(&mut control, &host, &document).await;

    let run: WorkflowRunResult = typed(
        &start(&mut control, &host, &document, "evt-quiesced")
            .await
            .expect("workflow.run answers"),
    );
    assert_eq!(run.status, WorkflowRunStatus::Failed, "{run:?}");
    let read: WorkflowReadResult = typed(
        &control
            .request(
                Method::WorkflowRead,
                &WorkflowReadParams {
                    workflow_id: Nullable::some(document.workflow_id),
                    revision: Nullable::some(document.revision),
                    run_id: Nullable::some(run.run_id),
                    causal_root_id: Nullable::null(),
                },
            )
            .await
            .expect("the call reaches the daemon")
            .expect("workflow.read succeeds"),
    );
    assert_eq!(read.node_receipts.len(), 1);
    assert_eq!(read.node_receipts[0].status, NodeStatus::Failed);
    assert!(
        read.node_receipts[0].output.0.is_none(),
        "nothing was captured"
    );
    // The journal keeps why.
    let journal = journal_reader(&host);
    let why: String = journal
        .query_row(
            "SELECT error_json FROM node_receipts WHERE run_id = ?1",
            [run.run_id.to_string()],
            |row| row.get(0),
        )
        .expect("the failed node's reason");
    assert!(
        why.contains("requires a quiesced capture") && why.contains("shared existing checkout"),
        "{why}"
    );

    host.clients.abort();
}

/// Puts a configured session number in force on this host.
async fn admit_sessions(host: &Host, revision: u64, sessions: u64) {
    let mut document = kr_protocol::hostinfo::configuration::ConfigurationDocument::empty();
    document.revision = revision;
    document.ceilings.session_limit = Nullable::some(sessions);
    write_configuration(&host._temp.environment(), &document);
    let effective = host.controller.effective_configuration().await;
    assert!(
        effective.not_in_force.0.is_none(),
        "{:?}",
        effective.not_in_force
    );
}

/// Reads the budget of the chain `run` belongs to.
async fn chain_budget(
    control: &mut LocalClient,
    document: &WorkflowDefinition,
    run: &WorkflowRunResult,
) -> kr_protocol::automation::CausalBudgetSummary {
    let read: WorkflowReadResult = typed(
        &control
            .request(
                Method::WorkflowRead,
                &WorkflowReadParams {
                    workflow_id: Nullable::some(document.workflow_id),
                    revision: Nullable::some(document.revision),
                    run_id: Nullable::some(run.run_id),
                    causal_root_id: Nullable::some(run.causal_root_id),
                },
            )
            .await
            .expect("the call reaches the daemon")
            .expect("workflow.read succeeds"),
    );
    read.remaining_causal_budget
        .0
        .expect("the chain this run belongs to has a budget")
}

/// A new chain may create no more sessions than the lower of ten and the session number this host
/// admits when the chain begins, and spend no managed allowance, because this host gives a
/// workflow none. A number the host admits later changes the ceiling of chains that begin later
/// and of no chain already begun.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_workflow_chain_inherits_the_session_number_the_host_admits_when_it_begins() {
    let host = host().await;
    let mut control = client(&host).await;
    let workspace = adopted_workspace(&mut control, host.environment_id, host.work()).await;
    host.issue(grant_id(23), &[ActionRight::ChangesetCreate]);
    let document = definition(
        workflow_id(23),
        grant_id(23),
        "a capture whose chain inherits the host's session number",
        capture_node(workspace),
    );
    install(&mut control, &host, &document).await;
    enable(&mut control, &host, &document).await;

    admit_sessions(&host, 1, 3).await;
    let mut control = client(&host).await;
    let narrow: WorkflowRunResult = typed(
        &start(&mut control, &host, &document, "evt-three-sessions")
            .await
            .expect("workflow.run succeeds"),
    );
    assert_eq!(narrow.status, WorkflowRunStatus::Completed, "{narrow:?}");
    let budget = chain_budget(&mut control, &document, &narrow).await;
    assert_eq!(budget.max_sessions.get(), 3, "the host admits three");
    assert_eq!(budget.max_managed_spend.get(), 0, "this host gives none");
    assert_eq!(budget.managed_spend.get(), 0, "a capture spends none");

    admit_sessions(&host, 2, 64).await;
    let mut control = client(&host).await;
    let wide: WorkflowRunResult = typed(
        &start(&mut control, &host, &document, "evt-sixty-four-sessions")
            .await
            .expect("workflow.run succeeds"),
    );
    assert_eq!(wide.status, WorkflowRunStatus::Completed, "{wide:?}");
    assert_ne!(wide.causal_root_id, narrow.causal_root_id, "a second chain");
    let budget = chain_budget(&mut control, &document, &wide).await;
    assert_eq!(
        budget.max_sessions.get(),
        10,
        "ten, when the host admits more"
    );
    let kept = chain_budget(&mut control, &document, &narrow).await;
    assert_eq!(
        kept.max_sessions.get(),
        3,
        "a chain already begun keeps the ceiling it inherited"
    );

    host.clients.abort();
}

// ---- KR-ACC-032 across a real daemon process restart --------------------------------------------

/// A daemon this test started as a process of its own, ended when the test lets go of it.
#[cfg(unix)]
struct DaemonProcess(Option<std::process::Child>);

#[cfg(unix)]
impl DaemonProcess {
    /// Starts the placed daemon on this test's own directories, with no worker program.
    ///
    /// The copy was placed by a process of its own, so no child another test starts holds it open
    /// for writing, and the first start is the only one.
    fn start(program: &Path, temp: &kr_ipc::testing::TempHost) -> Self {
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(temp.root().join("daemon.log"))
            .expect("opens the daemon's log");
        let child = std::process::Command::new(program)
            .current_dir(temp.root())
            .arg("--runtime-dir")
            .arg(temp.root().join("r"))
            .arg("--state-dir")
            .arg(temp.root().join("s"))
            .arg("--worker")
            .arg(temp.root().join("no-such-worker"))
            .arg("--secret-store")
            .arg("file")
            .env(
                kr_controller::testing::GIT_READ_BOUND_VARIABLE,
                kr_controller::testing::HUNG_GIT_READ
                    .as_millis()
                    .to_string(),
            )
            .stdin(std::process::Stdio::null())
            .stdout(log.try_clone().expect("duplicates the log"))
            .stderr(log)
            .spawn()
            .unwrap_or_else(|error| panic!("the daemon starts: {error:?}"));
        Self(Some(child))
    }

    /// Ends it now, as a crash or a power cut would, without giving it a chance to tidy up.
    fn kill(&mut self) {
        let Some(mut child) = self.0.take() else {
            return;
        };
        let _ = child.kill();
        let _ = child.wait();
    }
}

#[cfg(unix)]
impl Drop for DaemonProcess {
    fn drop(&mut self) {
        self.kill();
    }
}

/// Waits for a daemon process to answer on its control endpoint.
///
/// One deadline covers the whole wait, each connection and its hello included, so a daemon that
/// takes the connection and never answers ends the wait at the deadline like one that is not there.
#[cfg(unix)]
async fn answering(
    endpoint: &kr_ipc::paths::Endpoint,
    temp: &kr_ipc::testing::TempHost,
) -> LocalClient {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(120);
    let answered = tokio::time::timeout_at(deadline, async {
        loop {
            if let Ok(client) = LocalClient::connect(endpoint, LocalClientKind::Cli, build()).await
            {
                return client;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    })
    .await;
    answered.unwrap_or_else(|_| {
        panic!(
            "the daemon did not answer within two minutes, and its log says: {}",
            std::fs::read_to_string(temp.root().join("daemon.log"))
                .unwrap_or_else(|error| format!("<unreadable: {error}>"))
        )
    })
}

/// Writes one live grant into the registry of a daemon running as a process, as a person sharing
/// work would have had it written.
#[cfg(unix)]
fn grant_in_registry(
    environment: &kr_ipc::paths::EnvironmentPaths,
    environment_id: EnvironmentId,
    grant_id: GrantId,
    rights: &[ActionRight],
) {
    let device_id = kr_protocol::ids::DeviceId::new(environment_id.get());
    // The revision the host is at, as a grant it issued now would carry.
    let registry = rusqlite::Connection::open_with_flags(
        environment.registry_database(),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .expect("opens the registry");
    registry
        .busy_timeout(std::time::Duration::from_secs(5))
        .expect("waits for the daemon's writes");
    let revision: i64 = registry
        .query_row("SELECT authority_revision FROM environment", [], |row| {
            row.get(0)
        })
        .expect("the host's authority revision");
    drop(registry);
    let record = GrantRecord {
        grant: Grant {
            grant_id,
            parent_grant_id: Nullable::null(),
            issuer_device_id: device_id,
            recipient_device_id: device_id,
            authority_revision: AuthorityRevision::new(
                u64::try_from(revision).expect("a revision"),
            ),
            environment_selector: EnvironmentSelector::Any,
            session_selector: SessionSelector::Any,
            actions: rights.iter().copied().collect(),
            history: HistoryScope {
                lower_bound_ms: Nullable::null(),
                include_live_screen: false,
                named_questions: CanonicalSet::new(),
                named_approvals: CanonicalSet::new(),
            },
            expiry: GrantExpiry::Never,
            organisation: Nullable::null(),
        },
        session_id: None,
        issued_at_ms: 1_000,
        activated_at_ms: Some(1_000),
        revoked_at_ms: None,
        revoked_by_parent: None,
    };
    // The daemon writes the same database, so a write that meets its lock waits and tries again.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        let written =
            kr_controller::grants::store::GrantDirectory::open(environment.registry_database())
                .and_then(|directory| directory.issue(&record, || Ok(())));
        match written {
            Ok(()) => return,
            Err(error) if std::time::Instant::now() < deadline => {
                let _ = error;
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            Err(error) => panic!("the grant is written: {error}"),
        }
    }
}

/// How far one chain has got, read from the workflow journal: the runs of it that completed, and
/// the nodes of it whose action is under way. `None` when the journal could not be read just now.
#[cfg(unix)]
fn chain_progress(journal: &Path, root: kr_protocol::ids::CausalRootId) -> Option<(i64, i64)> {
    let connection =
        rusqlite::Connection::open_with_flags(journal, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .ok()?;
    let completed = connection
        .query_row(
            "SELECT COUNT(*) FROM workflow_runs WHERE causal_root_id = ?1 AND status = ?2",
            rusqlite::params![root.to_string(), WorkflowRunStatus::Completed.as_str()],
            |row| row.get(0),
        )
        .ok()?;
    let under_way = connection
        .query_row(
            "SELECT COUNT(*) FROM node_receipts n JOIN workflow_runs r ON n.run_id = r.run_id
             WHERE r.causal_root_id = ?1 AND n.status = ?2",
            rusqlite::params![root.to_string(), NodeStatus::Running.as_str()],
            |row| row.get(0),
        )
        .ok()?;
    Some((completed, under_way))
}

/// A gate on the workflow journal that holds every chain at a set number of runs, for as long as
/// the test keeps it.
///
/// The gate is a trigger on the journal that refuses to record a chain's next run once the chain
/// has `runs` of them. The host takes a refused write for a journal it could not write, which says
/// nothing about the trigger that asked for the run: nothing of that admission is kept, the event
/// that asked for it stays unread, and the process that reads the journal next decides it again.
/// A daemon running the chain therefore stops between two of its actions once `runs` runs have
/// completed, however fast or slow the machine is, and nothing of the chain is under way while it
/// is held. A run killed between two actions is taken up by the next daemon; one killed during an
/// action is not known to have happened, which would end the chain rather than test its budget.
#[cfg(unix)]
struct ChainGate {
    journal: PathBuf,
}

#[cfg(unix)]
impl ChainGate {
    /// The trigger's name in the journal.
    const TRIGGER: &str = "kr_test_chain_gate";

    /// Puts the gate on `journal`, holding each chain at `runs` runs.
    fn hold(journal: &Path, runs: i64) -> Self {
        let connection = rusqlite::Connection::open(journal).expect("opens the workflow journal");
        connection
            .execute_batch(&format!(
                "CREATE TRIGGER {trigger} BEFORE INSERT ON workflow_runs
                 WHEN (SELECT COUNT(*) FROM workflow_runs
                       WHERE causal_root_id = NEW.causal_root_id) >= {runs}
                 BEGIN SELECT RAISE(ABORT, 'the chain is held at its gate'); END;",
                trigger = Self::TRIGGER
            ))
            .expect("the gate is put on the journal");
        Self {
            journal: journal.to_path_buf(),
        }
    }

    /// Takes the gate off again, for a daemon that is not running, so the next one to start goes
    /// on with the chain.
    fn lift(self) {
        let connection =
            rusqlite::Connection::open(&self.journal).expect("opens the workflow journal");
        connection
            .execute_batch(&format!("DROP TRIGGER {};", Self::TRIGGER))
            .expect("the gate is taken off the journal");
    }
}

/// Waits until the chain stands at the gate: exactly `runs` of its runs completed and no action of
/// it under way, which the gate keeps true until it is lifted. Returns the runs completed.
#[cfg(unix)]
async fn held_at_the_gate(journal: &Path, root: kr_protocol::ids::CausalRootId, runs: i64) -> i64 {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
    loop {
        let progress = chain_progress(journal, root);
        if progress == Some((runs, 0)) {
            return runs;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the chain stood at its gate of {runs} runs, with nothing under way, within two \
             minutes: {progress:?} (completed, under way)"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
}

/// A chain's budget as the daemon answers it for a read of the chain's root, once there is one.
async fn budget_of(
    control: &mut LocalClient,
    root: kr_protocol::ids::CausalRootId,
) -> Option<kr_protocol::automation::CausalBudgetSummary> {
    read_chain(control, root).await.0
}

/// A chain's budget and the runs the daemon holds for its root.
async fn read_chain(
    control: &mut LocalClient,
    root: kr_protocol::ids::CausalRootId,
) -> (
    Option<kr_protocol::automation::CausalBudgetSummary>,
    Vec<kr_protocol::automation::WorkflowRunSummary>,
) {
    let read: WorkflowReadResult = typed(
        &control
            .request(
                Method::WorkflowRead,
                &WorkflowReadParams {
                    causal_root_id: Nullable::some(root),
                    ..WorkflowReadParams::default()
                },
            )
            .await
            .expect("the call reaches the daemon")
            .expect("workflow.read succeeds"),
    );
    let runs = read
        .runs
        .into_iter()
        .filter(|run| run.causal_root_id == root)
        .collect();
    (read.remaining_causal_budget.0, runs)
}

/// Waits, under one deadline, until the chain's budget satisfies `reached`, and returns it.
async fn until_budget(
    control: &mut LocalClient,
    root: kr_protocol::ids::CausalRootId,
    what: &str,
    reached: impl Fn(&kr_protocol::automation::CausalBudgetSummary) -> bool,
) -> kr_protocol::automation::CausalBudgetSummary {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(120);
    let mut last = None;
    let found = tokio::time::timeout_at(deadline, async {
        loop {
            if let Some(budget) = budget_of(control, root).await {
                if reached(&budget) {
                    return budget;
                }
                last = Some(budget);
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    })
    .await;
    found.unwrap_or_else(|_| panic!("within two minutes: {what}; the chain stood at {last:?}"))
}

/// A `workflow.rearm` request of the chain `root` under `grant`, leaving `generation`.
fn rearming(
    root: kr_protocol::ids::CausalRootId,
    grant: GrantId,
    generation: u64,
) -> WorkflowRearmParams {
    WorkflowRearmParams {
        causal_root_id: root,
        grant_reference: grant,
        generation: U64::new(generation),
    }
}

/// Sets the trigger dispatcher's position in the journal back to the start, as a stream replayed
/// from its first event would find it, and waits until the events have been decided again.
///
/// The events are still in the journal because a consumer of the test's own, which never reads,
/// keeps the stream from being pruned. The daemon's own dispatcher is reading the same position,
/// so either it or this call decides the events; the case is over when the position has reached
/// the last event the dispatcher reads, and nothing the decisions this call took starts a run.
async fn replay_the_stream(host: &Host) {
    let journal = host
        ._temp
        .environment()
        .state_dir()
        .join(kr_automation::store::WORKFLOW_DB_NAME);
    let connection = rusqlite::Connection::open(&journal).expect("opens the workflow journal");
    connection
        .busy_timeout(std::time::Duration::from_secs(30))
        .expect("waits for the daemon's writes");
    let last: i64 = connection
        .query_row(
            "SELECT COALESCE(MAX(e.outbox_id), 0) FROM outbox_events e
             JOIN event_subscriptions s ON s.event_type = e.event_type
             WHERE s.consumer = ?1",
            rusqlite::params![kr_automation::TRIGGER_CONSUMER],
            |row| row.get(0),
        )
        .expect("the last event the dispatcher reads");
    assert!(last > 0, "the stream holds events to replay");
    let rewound = connection
        .execute(
            "UPDATE event_consumers SET position = 0 WHERE consumer = ?1",
            rusqlite::params![kr_automation::TRIGGER_CONSUMER],
        )
        .expect("the position is set back");
    assert_eq!(rewound, 1, "the dispatcher is a registered consumer");
    let replayed = host
        .controller
        .automation()
        .service()
        .admit_triggers(kr_ipc::now_ms().get());
    assert!(replayed.started.is_empty(), "{:?}", replayed.decisions);
    assert!(replayed.stopped.is_none(), "{:?}", replayed.stopped);
    assert!(
        replayed
            .decisions
            .iter()
            .all(|decision| decision.outcome.is_err()),
        "{:?}",
        replayed.decisions
    );
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(120);
    loop {
        let position: i64 = connection
            .query_row(
                "SELECT position FROM event_consumers WHERE consumer = ?1",
                rusqlite::params![kr_automation::TRIGGER_CONSUMER],
                |row| row.get(0),
            )
            .expect("the dispatcher's position");
        if position >= last {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "within two minutes the events were decided again; the position stood at {position} of {last}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
}

/// KR-REQ-25.17: an exhausted chain stays paused with `CAUSAL_LIMIT` whatever replayed or late
/// events arrive, and takes a new budget only through an authorised rearm, which it then goes on
/// with.
///
/// Two workflows that are each acyclic trigger one another, and the chain they make runs into the
/// depth ceiling. The stream is replayed, and the chain neither goes on nor changes its budget. A
/// rearm under a grant without the management right, and under a grant the host does not hold,
/// changes nothing. A rearm under a grant with the right gives the chain a new generation,
/// continues it from the descendant the ceiling refused, and the chain runs a ceiling's depth
/// further. The same request sent again, on a new connection, and a request that leaves the
/// generation the chain has left, give it no second budget though it has run out again; and the
/// events of the generation before the rearm, replayed, spend nothing of the new budget.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_exhausted_chain_stays_paused_until_an_authorised_rearm_gives_it_a_new_budget() {
    let host = host().await;
    let mut control = client(&host).await;
    let workspace = adopted_workspace(&mut control, host.environment_id, host.work()).await;
    // The workflows act under grant 44; grant 45 is the management grant the rearm is made under,
    // and grant 46 carries a right that is not the management right.
    host.issue(
        grant_id(44),
        &[ActionRight::ChangesetCreate, ActionRight::WorkspaceManage],
    );
    host.issue(grant_id(45), &[ActionRight::AutomationManage]);
    host.issue(grant_id(46), &[ActionRight::ChangesetCreate]);

    let seed_params: ChangesetCaptureParams =
        serde_json::from_str(&capture_node(workspace).action_params).expect("the parameters");
    let seed: kr_protocol::changeset::ChangesetCaptureResult = typed(
        &control
            .mutate(
                Method::ChangesetCapture,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget::environment(host.environment_id),
                &seed_params,
            )
            .await
            .expect("the call reaches the daemon")
            .expect("changeset.capture succeeds"),
    );
    let mut captures = definition(
        workflow_id(44),
        grant_id(44),
        "capture after a materialisation",
        capture_node(workspace),
    );
    captures.trigger.event_type = "changeset.materialized".to_owned();
    captures.explicit_recurrence = true;
    let mut materialises = definition(
        workflow_id(47),
        grant_id(44),
        "materialise after a capture",
        WorkflowNode {
            node_id: "materialise".to_owned(),
            action_kind: WorkflowActionKind::MaterializeChangeset,
            action_params: serde_json::to_string(&ChangesetMaterializeParams {
                change_set_id: seed.version.change_set_id,
                version: seed.version.version,
                purpose: kr_protocol::changeset::MaterialisationPurpose::Test,
                label: "the chain's copy".to_owned(),
            })
            .expect("the parameters"),
            declared_environment: Nullable::null(),
        },
    );
    materialises.trigger.event_type = "changeset.captured".to_owned();
    materialises.explicit_recurrence = true;
    for document in [&captures, &materialises] {
        install(&mut control, &host, document).await;
        enable(&mut control, &host, document).await;
    }
    // A consumer of the stream that never reads keeps every settled-node event in the journal, so
    // that replaying the stream replays something.
    host.controller
        .automation()
        .journal()
        .register_consumer(
            "a-test-that-keeps-the-stream",
            &[kr_automation::store::EVENT_NODE_SETTLED],
            kr_ipc::now_ms().get(),
        )
        .expect("the consumer registers");

    let root_run: WorkflowRunResult = typed(
        &start(&mut control, &host, &captures, "evt-rearm")
            .await
            .expect("the root run is admitted"),
    );
    let root = root_run.causal_root_id;
    let limit = kr_protocol::automation::DEFAULT_CAUSAL_DEPTH_LIMIT;

    // The chain runs into the depth ceiling and stops.
    let stopped = until_budget(
        &mut control,
        root,
        "the chain ran out of budget",
        |budget| budget.exhausted,
    )
    .await;
    assert!(
        stopped.paused && stopped.generation.get() == 0,
        "{stopped:?}"
    );
    let (_, runs) = read_chain(&mut control, root).await;
    assert_eq!(
        runs.len() as u64,
        limit,
        "one run at each depth to the ceiling"
    );

    // Replayed events cannot rearm it: every event of the stream is decided again, and the chain
    // starts nothing and keeps the budget it ran out of.
    replay_the_stream(&host).await;
    let (kept, runs) = read_chain(&mut control, root).await;
    let kept = kept.expect("the chain's budget");
    assert_eq!(runs.len() as u64, limit, "no run was added");
    assert!(
        kept.exhausted && kept.paused && kept.generation.get() == 0,
        "{kept:?}"
    );

    // A rearm under a grant without the management right, and under a grant the host does not
    // hold, changes nothing.
    let without_the_right = failure(
        control
            .mutate(
                Method::WorkflowRearm,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget::environment(host.environment_id),
                &rearming(root, grant_id(46), 0),
            )
            .await
            .expect("the call reaches the daemon"),
    );
    assert_eq!(
        without_the_right.code,
        ErrorCode::PermissionDenied,
        "{without_the_right:?}"
    );
    assert!(
        without_the_right.message.contains("automation.manage"),
        "{without_the_right:?}"
    );
    let unheld = failure(
        control
            .mutate(
                Method::WorkflowRearm,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget::environment(host.environment_id),
                &rearming(root, grant_id(99), 0),
            )
            .await
            .expect("the call reaches the daemon"),
    );
    assert_eq!(unheld.code, ErrorCode::PermissionDenied, "{unheld:?}");
    let kept = budget_of(&mut control, root).await.expect("the budget");
    assert!(kept.exhausted && kept.generation.get() == 0, "{kept:?}");

    // An authorised rearm gives it a new budget, and the chain goes on from where it stopped.
    let target = ActionTarget::environment(host.environment_id);
    let request = rearming(root, grant_id(45), 0);
    let original = control
        .compose(
            Method::WorkflowRearm,
            ActionId::new(kr_ipc::new_uuid()),
            target.clone(),
            &request,
        )
        .await
        .expect("the mutation is composed");
    let rearmed: WorkflowRearmResult = typed(
        &control
            .repeat(&original)
            .await
            .expect("the call reaches the daemon")
            .expect("workflow.rearm succeeds"),
    );
    assert_eq!(
        (rearmed.causal_root_id, rearmed.generation.get()),
        (root, 1)
    );
    let again = until_budget(
        &mut control,
        root,
        "the chain ran a ceiling's depth further and ran out again",
        |budget| budget.generation.get() == 1 && budget.exhausted,
    )
    .await;
    assert!(again.paused, "{again:?}");
    let (_, runs) = read_chain(&mut control, root).await;
    let deepest = runs.iter().map(|run| run.depth.get()).max();
    assert_eq!(
        deepest,
        Some(2 * limit),
        "the new budget added a ceiling's depth"
    );
    assert!(
        runs.iter()
            .all(|run| run.status == WorkflowRunStatus::Completed),
        "{runs:?}"
    );

    // The request as it was, freshness window and all, sent again on a new connection because the
    // reply was lost, is answered and gives no second budget, though the chain has run out again
    // since.
    let mut elsewhere = client(&host).await;
    let repeated: WorkflowRearmResult = typed(
        &elsewhere
            .repeat(&original)
            .await
            .expect("the call reaches the daemon")
            .expect("the repeat is answered"),
    );
    assert_eq!(repeated, rearmed);
    // The chain's budget cannot be read when the request comes again on another connection: whether
    // the rearm was performed is not known, and the repeat is told so and not decided as a new
    // request, which its freshness window would refuse. Once the budget reads again it is answered.
    let budgets = rusqlite::Connection::open(
        host._temp
            .environment()
            .state_dir()
            .join(kr_automation::store::WORKFLOW_DB_NAME),
    )
    .expect("opens the workflow journal beside the daemon's own handle");
    budgets
        .busy_timeout(std::time::Duration::from_secs(30))
        .expect("a busy timeout");
    budgets
        .execute(
            "UPDATE causal_budgets SET generation = 'unreadable' WHERE causal_root_id = ?1",
            [root.to_string()],
        )
        .expect("the budget is made unreadable");
    let unknown = failure(
        client(&host)
            .await
            .repeat(&original)
            .await
            .expect("the call reaches the daemon"),
    );
    assert_eq!(unknown.code, ErrorCode::OutcomeUnknown, "{unknown:?}");
    budgets
        .execute(
            "UPDATE causal_budgets SET generation = ?1 WHERE causal_root_id = ?2",
            rusqlite::params![
                i64::try_from(rearmed.generation.get()).expect("a generation"),
                root.to_string()
            ],
        )
        .expect("the budget is restored");
    // A request that leaves the generation the chain has left, under an action of its own, which
    // is what `kr` sends when it is run again, is told where the chain is and changes nothing.
    let told: WorkflowRearmResult = typed(
        &elsewhere
            .mutate(
                Method::WorkflowRearm,
                ActionId::new(kr_ipc::new_uuid()),
                target.clone(),
                &request,
            )
            .await
            .expect("the call reaches the daemon")
            .expect("the request is answered"),
    );
    assert_eq!(told, rearmed);
    // And one that names a generation the chain is not on is refused.
    let wrong = failure(
        elsewhere
            .mutate(
                Method::WorkflowRearm,
                ActionId::new(kr_ipc::new_uuid()),
                target.clone(),
                &rearming(root, grant_id(45), 7),
            )
            .await
            .expect("the call reaches the daemon"),
    );
    assert_eq!(wrong.code, ErrorCode::DraftConflict, "{wrong:?}");
    let kept = budget_of(&mut control, root).await.expect("the budget");
    assert!(
        kept.exhausted && kept.generation.get() == 1,
        "no second budget: {kept:?}"
    );

    // A second rearm, leaving the generation the first one gave, is a rearm of its own. The first
    // request, sent again now, is not its repeat, because the chain is no longer on the generation
    // after the one it names: it is refused and gives the chain nothing.
    let second: WorkflowRearmResult = typed(
        &elsewhere
            .mutate(
                Method::WorkflowRearm,
                ActionId::new(kr_ipc::new_uuid()),
                target.clone(),
                &rearming(root, grant_id(45), 1),
            )
            .await
            .expect("the call reaches the daemon")
            .expect("the second rearm succeeds"),
    );
    assert_eq!(second.generation.get(), 2);
    let ran_out_again = until_budget(
        &mut control,
        root,
        "the chain ran a ceiling's depth further once more and ran out",
        |budget| budget.generation.get() == 2 && budget.exhausted,
    )
    .await;
    assert!(ran_out_again.paused, "{ran_out_again:?}");
    let stale = failure(
        elsewhere
            .repeat(&original)
            .await
            .expect("the call reaches the daemon"),
    );
    assert_eq!(
        stale.code,
        ErrorCode::PermissionDenied,
        "its window belongs to the first connection, and nothing answers it now: {stale:?}"
    );
    // A request of its own that leaves the generation the first rearm left is a conflict.
    let conflicting = failure(
        elsewhere
            .mutate(
                Method::WorkflowRearm,
                ActionId::new(kr_ipc::new_uuid()),
                target,
                &request,
            )
            .await
            .expect("the call reaches the daemon"),
    );
    assert_eq!(
        conflicting.code,
        ErrorCode::DraftConflict,
        "{conflicting:?}"
    );
    let kept = budget_of(&mut control, root).await.expect("the budget");
    assert!(
        kept.exhausted && kept.generation.get() == 2,
        "the first request gave nothing: {kept:?}"
    );

    // The events of the generations before the last rearm, replayed, spend nothing of the new
    // budget.
    replay_the_stream(&host).await;
    let (kept, runs) = read_chain(&mut control, root).await;
    let kept = kept.expect("the chain's budget");
    assert_eq!(runs.len() as u64, 3 * limit, "no run was added");
    assert!(
        kept.exhausted && kept.paused && kept.generation.get() == 2,
        "{kept:?}"
    );
    host.clients.abort();
}

/// KR-REQ-25.17, KR-REQ-19.04: a rearm whose action identifier another connection spends on a
/// different action while the rearm is on its way into its transaction is refused, and the chain
/// keeps the budget it ran out of.
///
/// The rearm has looked for an answer under its identifier and found none, and is held there. A
/// second connection then spends the identifier on a pause and gets its answer. The rearm goes on:
/// the identifier is looked at again in the transaction that would move the budget, and finds the
/// pause. The control is a rearm under an identifier of its own, which gives the chain its budget.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_rearm_whose_identifier_another_connection_spends_first_gives_the_chain_no_budget() {
    let host = host().await;
    let mut control = client(&host).await;
    host.issue(grant_id(4), &COMMAND_RIGHTS);
    host.issue(grant_id(45), &[ActionRight::AutomationManage]);
    // A workflow for the pause to act on, and a chain that ran out, in the daemon's own journal.
    let paused = definition(
        workflow_id(4),
        grant_id(4),
        "paused by the connection that spends the identifier",
        WorkflowNode {
            node_id: "tests".to_owned(),
            action_kind: WorkflowActionKind::RunTests,
            action_params: tests_params(),
            declared_environment: Nullable::null(),
        },
    );
    install(&mut control, &host, &paused).await;
    let journal = host.controller.automation().journal();
    let chain = kr_automation::create_workflow_definition(
        workflow_id(46),
        1,
        "a chain that ran out",
        grant_id(4),
        Vec::new(),
        Vec::new(),
    );
    let now = kr_ipc::now_ms().get();
    journal
        .save_definition(&chain, now)
        .expect("the revision is installed");
    let context = kr_automation::CausalContext::new_root();
    let root = context.root_id;
    let mut budget = journal
        .commit_trigger_and_run(
            kr_protocol::ids::WorkflowRunId::new(Uuid::from_bytes([0x47; 16])),
            &chain,
            "evt-root",
            &context,
            now,
        )
        .expect("the root run is admitted");
    budget.exhaust();
    journal.save_budget(&budget).expect("the budget is saved");

    let target = ActionTarget::environment(host.environment_id);
    let spent = ActionId::new(kr_ipc::new_uuid());
    let mut rearming_client = client(&host).await;
    let (arrived, go) = host.controller.pause_retained_lookup();
    let rearm = tokio::spawn({
        let target = target.clone();
        async move {
            rearming_client
                .mutate(
                    Method::WorkflowRearm,
                    spent,
                    target,
                    &rearming(root, grant_id(45), 0),
                )
                .await
        }
    });
    arrived
        .await
        .expect("the rearm has looked for an answer under its identifier");
    control
        .mutate(
            Method::WorkflowPause,
            spent,
            target.clone(),
            &WorkflowPauseParams {
                workflow_id: paused.workflow_id,
                revision: paused.revision,
                reason: Nullable::null(),
            },
        )
        .await
        .expect("the call reaches the daemon")
        .expect("the pause is answered");
    go.send(()).expect("the rearm is let go");

    let refused = failure(
        rearm
            .await
            .expect("the rearm's task ends")
            .expect("the call reaches the daemon"),
    );
    assert_eq!(refused.code, ErrorCode::IdConflict, "{refused:?}");
    let kept = budget_of(&mut control, root).await.expect("the budget");
    assert!(
        kept.exhausted && kept.generation.get() == 0,
        "the refused rearm gave the chain no budget: {kept:?}"
    );

    let rearmed: WorkflowRearmResult = typed(
        &control
            .mutate(
                Method::WorkflowRearm,
                ActionId::new(kr_ipc::new_uuid()),
                target,
                &rearming(root, grant_id(45), 0),
            )
            .await
            .expect("the call reaches the daemon")
            .expect("a rearm under an identifier of its own succeeds"),
    );
    assert_eq!(rearmed.generation.get(), 1);
    host.clients.abort();
}

/// KR-ACC-032 and KR-REQ-24.10 across a real restart of the daemon's process, not a reopened
/// service. Two workflows, each a single node and neither cyclic on its own, trigger one another:
/// a capture's success triggers a materialisation of a version, and a materialisation's success
/// triggers a capture. The chain they make starts under one root the host mints. The daemon's
/// process is killed part way through the chain, where a gate on the journal holds it after its
/// third run with nothing under way, and a new process on the same state goes on with the same
/// chain and the same budget, whose count the first process had spent part of, until the depth
/// ceiling refuses the next descendant: one chain, one budget, exhausted once, with one attention
/// item. Where the restart comes is the gate's to say, not the machine's speed.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mutually_triggering_workflows_exhaust_one_budget_across_a_daemon_process_restart() {
    let temp = kr_ipc::testing::TempHost::create();
    let environment = temp.environment();
    let environment_id = temp.environment_id();
    let program = temp.root().join("kr-controller");
    kr_ipc::testing::place_program(Path::new(env!("CARGO_BIN_EXE_kr-controller")), &program);
    let endpoint = environment.controller_endpoint().expect("an endpoint");
    let work = tempfile::TempDir::new().expect("a working directory on the internal disk");
    let journal = environment
        .state_dir()
        .join(kr_automation::store::WORKFLOW_DB_NAME);

    let mut first = DaemonProcess::start(&program, &temp);
    let mut control = answering(&endpoint, &temp).await;
    let grant = grant_id(40);
    grant_in_registry(
        &environment,
        environment_id,
        grant,
        &[ActionRight::ChangesetCreate, ActionRight::WorkspaceManage],
    );
    let workspace = adopted_workspace(&mut control, environment_id, work.path()).await;

    // The version every materialisation in the chain copies, captured directly rather than by a
    // workflow, so it triggers nothing.
    let seed_params: ChangesetCaptureParams =
        serde_json::from_str(&capture_node(workspace).action_params).expect("the parameters");
    let seed: kr_protocol::changeset::ChangesetCaptureResult = typed(
        &control
            .mutate(
                Method::ChangesetCapture,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget::environment(environment_id),
                &seed_params,
            )
            .await
            .expect("the call reaches the daemon")
            .expect("changeset.capture succeeds"),
    );

    let mut captures = definition(
        workflow_id(40),
        grant,
        "capture after a materialisation",
        capture_node(workspace),
    );
    captures.trigger.event_type = "changeset.materialized".to_owned();
    captures.explicit_recurrence = true;
    let mut materialises = definition(
        workflow_id(41),
        grant,
        "materialise after a capture",
        WorkflowNode {
            node_id: "materialise".to_owned(),
            action_kind: WorkflowActionKind::MaterializeChangeset,
            action_params: serde_json::to_string(
                &kr_protocol::changeset::ChangesetMaterializeParams {
                    change_set_id: seed.version.change_set_id,
                    version: seed.version.version,
                    purpose: kr_protocol::changeset::MaterialisationPurpose::Test,
                    label: "the chain's copy".to_owned(),
                },
            )
            .expect("the parameters"),
            declared_environment: Nullable::null(),
        },
    );
    materialises.trigger.event_type = "changeset.captured".to_owned();
    materialises.explicit_recurrence = true;
    for document in [&captures, &materialises] {
        typed::<WorkflowInstallResult>(
            &control
                .mutate(
                    Method::WorkflowInstall,
                    ActionId::new(kr_ipc::new_uuid()),
                    ActionTarget::environment(environment_id),
                    &WorkflowInstallParams {
                        workflow_id: document.workflow_id,
                        revision: document.revision,
                        definition: document.clone(),
                        grant_reference: document.grant_reference,
                    },
                )
                .await
                .expect("the call reaches the daemon")
                .expect("workflow.install succeeds"),
        );
        typed::<WorkflowEnableResult>(
            &control
                .mutate(
                    Method::WorkflowEnable,
                    ActionId::new(kr_ipc::new_uuid()),
                    ActionTarget::environment(environment_id),
                    &WorkflowEnableParams {
                        workflow_id: document.workflow_id,
                        revision: document.revision,
                    },
                )
                .await
                .expect("the call reaches the daemon")
                .expect("workflow.enable succeeds"),
        );
    }

    // The gate goes on before the chain begins, so the chain stops after its third run however
    // quickly the first process gets there.
    let gate = ChainGate::hold(&journal, 3);

    // The external trigger: the host mints the root.
    let root_run: WorkflowRunResult = typed(
        &control
            .mutate(
                Method::WorkflowRun,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget::environment(environment_id),
                &WorkflowRunParams {
                    workflow_id: captures.workflow_id,
                    revision: captures.revision,
                    event_id: "evt-acc-032".to_owned(),
                    event_type: "manual".to_owned(),
                    event_payload: Nullable::null(),
                },
            )
            .await
            .expect("the call reaches the daemon")
            .expect("workflow.run succeeds"),
    );
    assert_eq!(
        root_run.status,
        WorkflowRunStatus::Completed,
        "{root_run:?}"
    );
    let root = root_run.causal_root_id;

    // The first process goes on with the chain on its own until the gate holds it, and is killed
    // there. The gate comes off only once that process has gone, so it never admits the next run.
    drop(control);
    let before = held_at_the_gate(&journal, root, 3).await;
    first.kill();
    gate.lift();
    let depth_limit =
        i64::try_from(kr_protocol::automation::DEFAULT_CAUSAL_DEPTH_LIMIT).expect("a small limit");
    assert!(
        before < depth_limit,
        "the restart came part way through the chain: {before} runs before it"
    );

    // A new process on the same state goes on with the same chain.
    let _second = DaemonProcess::start(&program, &temp);
    let mut control = answering(&endpoint, &temp).await;
    // One deadline for the whole wait, each read included.
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(120);
    let mut last = None;
    let exhausted = tokio::time::timeout_at(deadline, async {
        loop {
            let read: WorkflowReadResult = typed(
                &control
                    .request(
                        Method::WorkflowRead,
                        &WorkflowReadParams {
                            workflow_id: Nullable::null(),
                            revision: Nullable::null(),
                            run_id: Nullable::null(),
                            causal_root_id: Nullable::some(root),
                        },
                    )
                    .await
                    .expect("the call reaches the daemon")
                    .expect("workflow.read succeeds"),
            );
            if read
                .remaining_causal_budget
                .0
                .as_ref()
                .is_some_and(|budget| budget.exhausted)
            {
                return read;
            }
            last = Some(read);
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    })
    .await;
    let read = exhausted.unwrap_or_else(|_| {
        panic!("the chain exhausted its budget within two minutes of the restart: {last:?}")
    });

    let budget = read.remaining_causal_budget.0.expect("the chain's budget");
    assert!(budget.paused, "{budget:?}");
    let chain: Vec<&kr_protocol::automation::WorkflowRunSummary> = read
        .runs
        .iter()
        .filter(|run| run.causal_root_id == root)
        .collect();
    let mut depths: Vec<u64> = chain.iter().map(|run| run.depth.get()).collect();
    depths.sort_unstable();
    let limit = kr_protocol::automation::DEFAULT_CAUSAL_DEPTH_LIMIT;
    assert_eq!(
        depths,
        (1..=limit).collect::<Vec<_>>(),
        "one run at every depth to the ceiling and none past it"
    );
    assert!(
        chain
            .iter()
            .all(|run| run.status == WorkflowRunStatus::Completed),
        "{chain:?}"
    );
    assert_eq!(
        budget.total_runs.get(),
        limit,
        "the second process spent the budget the first one had begun"
    );
    assert!(
        i64::try_from(limit).expect("a small limit") > before,
        "the second process ran part of the chain"
    );

    // One attention item for the exhausted chain, with one deadline for the whole wait.
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(60);
    let raised = tokio::time::timeout_at(deadline, async {
        loop {
            let inbox: kr_protocol::attention::AttentionReadResult = typed(
                &control
                    .request(
                        Method::AttentionRead,
                        &kr_protocol::attention::AttentionReadParams {
                            session_id: Nullable::null(),
                            include_acknowledged: true,
                            max_items: U64::new(50),
                            after: Nullable::null(),
                        },
                    )
                    .await
                    .expect("the call reaches the daemon")
                    .expect("attention.read succeeds"),
            );
            if !inbox.items.is_empty() {
                return inbox.items;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("the exhausted chain raised its attention item within a minute"));
    assert_eq!(raised.len(), 1, "{raised:?}");
}

/// Rule C for a workflow: a stored grant is anchored once in this boot and decided on both of its
/// deadlines before every node. With UTC moved past one grant's expiry while its continuous
/// deadline is still ahead, the next node under it is refused; with the continuous clock past
/// another grant's anchor while UTC is still before its expiry, so is the next node under that
/// one. No authority revision moves: nothing left the controller. The control: before either
/// deadline, both grants stand.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_workflow_under_a_stored_grant_stops_when_either_deadline_passes() {
    use kr_automation::{AuthoritySource, AutomationError};
    use kr_controller::automation::HostGrants;
    use std::sync::atomic::{AtomicU64, Ordering};

    const T: u64 = 1_767_225_600_000;
    let continuous = kr_transport::clock::ManualClock::new();
    let wall = Arc::new(AtomicU64::new(T));
    let host = host_on(Clocks {
        continuous: Arc::new(continuous.clone()),
        wall: WallClock::from_fn({
            let wall = Arc::clone(&wall);
            move || wall.load(Ordering::SeqCst)
        }),
    })
    .await;
    let revision = host.controller.policy().authority_revision();
    let by_utc = issue_grant(
        &host,
        grant_id(27),
        another_device(),
        &[ActionRight::ChangesetCreate],
        GrantExpiry::At {
            expires_at_ms: kr_protocol::scalars::TimestampMs::new(T + 60_000),
        },
    );
    let by_continuous = issue_grant(
        &host,
        grant_id(28),
        another_device(),
        &[ActionRight::ChangesetCreate],
        GrantExpiry::At {
            expires_at_ms: kr_protocol::scalars::TimestampMs::new(T + 120_000),
        },
    );
    let grants = HostGrants::for_daemon(&host.controller);
    grants
        .grant(by_utc.grant_id, T)
        .expect("the control: before either deadline");
    grants
        .grant(by_continuous.grant_id, T)
        .expect("the control: before either deadline");
    // A grant that expires is an end it stands on: a command that starts later than the node asks
    // is held to the earlier of that and its own wait.
    let (_, ends_in) = grants
        .grant_standing(by_continuous.grant_id, T)
        .expect("before the deadline");
    assert_eq!(ends_in, Some(std::time::Duration::from_secs(120)));
    let (_, ends_in) = grants
        .grant_standing(by_utc.grant_id, T)
        .expect("before the deadline");
    assert_eq!(ends_in, Some(std::time::Duration::from_secs(60)));

    // UTC runs past the first grant's expiry while the continuous clock moves one second.
    continuous.advance(std::time::Duration::from_secs(1));
    wall.store(T + 61_000, Ordering::SeqCst);
    let refused = grants
        .grant(by_utc.grant_id, T + 61_000)
        .expect_err("the first grant ran out in UTC");
    assert!(
        matches!(&refused, AutomationError::PermissionDenied(detail) if detail.contains("expired")),
        "{refused}"
    );
    grants
        .grant(by_continuous.grant_id, T + 61_000)
        .expect("the second grant stands");

    // The continuous clock runs past the second grant's anchor while UTC stays before its expiry.
    continuous.advance(std::time::Duration::from_secs(120));
    let refused = grants
        .grant(by_continuous.grant_id, T + 62_000)
        .expect_err("the second grant ran out on the continuous clock");
    assert!(
        matches!(&refused, AutomationError::PermissionDenied(detail) if detail.contains("expired")),
        "{refused}"
    );
    assert_eq!(
        host.controller.policy().authority_revision(),
        revision,
        "no lapse moves the revision"
    );

    host.clients.abort();
}

/// KR-REQ-23.52: the owner installs a workflow whose execution grant is a member device's
/// organisation grant. It is refused while that device is bound to no member, installed once the
/// device binds on a live lease, and its node is decided while the lease lasts and refused after
/// it. The control: the member's grant does not reach workflow.install itself, since no role
/// ceiling carries automation.manage.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_owner_managed_workflow_runs_under_a_members_organisation_grant_while_its_lease_lasts() {
    use kr_automation::{AuthoritySource, AutomationError};
    use kr_controller::automation::HostGrants;
    use kr_controller::grants::organisation::LeasePresentation;
    use organisation_support::{LEASE_MS, Organisation, T, member, reading};
    use std::sync::atomic::{AtomicU64, Ordering};

    const DAY_MS: u64 = 24 * 60 * 60 * 1000;
    let continuous = kr_transport::clock::ManualClock::new();
    let wall = Arc::new(AtomicU64::new(T));
    let host = host_on(Clocks {
        continuous: Arc::new(continuous.clone()),
        wall: WallClock::from_fn({
            let wall = Arc::clone(&wall);
            move || wall.load(Ordering::SeqCst)
        }),
    })
    .await;
    let mut control = client(&host).await;
    let mut organisation = Organisation::new(0x51, T - 2 * DAY_MS);
    organisation.rotate(T - DAY_MS);
    let revision = host.controller.policy().authority_revision();
    host.controller
        .update_policy(|policy| organisation.enrol(policy, T))
        .expect("the enrolment is written down");

    let member_device = another_device();
    let grant = Grant {
        grant_id: grant_id(29),
        parent_grant_id: Nullable::null(),
        issuer_device_id: kr_protocol::ids::DeviceId::new(host.environment_id.get()),
        recipient_device_id: member_device,
        authority_revision: revision,
        environment_selector: EnvironmentSelector::Any,
        session_selector: SessionSelector::Any,
        actions: [ActionRight::SessionView].into_iter().collect(),
        history: HistoryScope {
            lower_bound_ms: Nullable::null(),
            include_live_screen: false,
            named_questions: CanonicalSet::new(),
            named_approvals: CanonicalSet::new(),
        },
        expiry: GrantExpiry::Never,
        organisation: Nullable::some(kr_protocol::grant::OrganisationRequirement {
            organisation_id: organisation.organisation_id,
            policy_revision: revision,
        }),
    };
    let record = GrantRecord {
        grant: grant.clone(),
        session_id: None,
        issued_at_ms: 1_000,
        activated_at_ms: Some(1_000),
        revoked_at_ms: None,
        revoked_by_parent: None,
    };
    host.controller
        .sharing()
        .grants()
        .issue(&record, || Ok(()))
        .expect("the grant is written");
    let document = definition(
        workflow_id(29),
        grant.grant_id,
        "under a member's organisation grant",
        WorkflowNode {
            node_id: "notice".to_owned(),
            action_kind: WorkflowActionKind::AttentionNotice,
            action_params: serde_json::to_string(&kr_protocol::automation::AttentionNoticeParams {
                summary: "a notice".to_owned(),
            })
            .expect("a notice node's typed parameters"),
            declared_environment: Nullable::null(),
        },
    );
    let installing = WorkflowInstallParams {
        workflow_id: document.workflow_id,
        revision: document.revision,
        definition: document.clone(),
        grant_reference: document.grant_reference,
    };

    // The member's device is bound to nobody, so no lease answers for the grant.
    let refused = failure(
        control
            .mutate(
                Method::WorkflowInstall,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget::environment(host.environment_id),
                &installing,
            )
            .await
            .expect("the call reaches the daemon"),
    );
    assert_eq!(refused.code, ErrorCode::PermissionDenied, "{refused:?}");

    // The device binds on a live lease, and the owner installs the workflow.
    let key = organisation_support::device();
    let lease = organisation.lease(
        2,
        &member("ada"),
        *key.public(),
        T,
        &[ActionRight::SessionView],
    );
    host.controller
        .update_policy(|policy| {
            policy.install_lease(LeasePresentation {
                lease: &lease,
                device_id: member_device,
                proven_key: key.public(),
                reading: Some(reading(T)),
                now: kr_transport::clock::ContinuousClock::now(&continuous),
                generation: host.controller.generation(),
            })
        })
        .expect("the lease is written down")
        .expect("the lease installs and binds the device");
    install(&mut control, &host, &document).await;

    // A node that runs a command needs the right to create a session beside the right to type,
    // and the member's grant carries neither (nor does any role ceiling), so no node of that kind
    // is installed under it.
    let command = definition(
        workflow_id(28),
        grant.grant_id,
        "a command under a member's grant",
        command_node(&host, "command", "true"),
    );
    let refused = failure(
        control
            .mutate(
                Method::WorkflowInstall,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget::environment(host.environment_id),
                &WorkflowInstallParams {
                    workflow_id: command.workflow_id,
                    revision: command.revision,
                    definition: command.clone(),
                    grant_reference: command.grant_reference,
                },
            )
            .await
            .expect("the call reaches the daemon"),
    );
    assert_eq!(refused.code, ErrorCode::PermissionDenied, "{refused:?}");

    // Its node is decided while the lease lasts.
    let grants = HostGrants::for_daemon(&host.controller);
    let held = grants
        .grant(grant.grant_id, T + 60_000)
        .expect("the member's lease answers");
    kr_automation::authority::check_node(&held, &document, &document.nodes[0], host.environment_id)
        .expect("the node is inside the grant");
    // The lease is an end the grant stands on: a command that starts later than the node asks is
    // held to it.
    let (_, first) = grants
        .grant_standing(grant.grant_id, T + 60_000)
        .expect("the member's lease answers");
    let first = first.expect("a lease is an end");
    assert!(
        first <= std::time::Duration::from_millis(LEASE_MS) && !first.is_zero(),
        "the lease ends within its own lifetime: {first:?}"
    );

    // The control: the member's grant does not reach workflow.install itself.
    let managing = Grant {
        actions: [ActionRight::AutomationManage, ActionRight::SessionView]
            .into_iter()
            .collect(),
        ..grant.clone()
    };
    let asked = kr_controller::grants::decide(
        &managing,
        &GrantRecord {
            grant: managing.clone(),
            ..record.clone()
        },
        &mut host.controller.policy(),
        kr_controller::grants::AccessRequest {
            method: Method::WorkflowInstall,
            ingress: kr_protocol::actor::ActorIngress::PairedDevice,
            environment_id: host.environment_id,
            session_id: None,
            claims_geometry: false,
            own_subject: None,
            now_ms: T + 60_000,
            continuous_now: kr_transport::clock::ContinuousClock::now(&continuous),
        },
    );
    assert_eq!(
        asked,
        Err(kr_controller::grants::Refusal::MissingRight {
            right: ActionRight::AutomationManage
        }),
        "no role ceiling carries automation.manage"
    );

    // The end moves with the continuous clock: a second before it, a second is left.
    continuous.advance(first - std::time::Duration::from_secs(1));
    let (_, ends_in) = grants
        .grant_standing(grant.grant_id, T + 60_000)
        .expect("the lease has a second left");
    assert!(
        ends_in.is_some_and(|ends_in| ends_in >= std::time::Duration::from_secs(1)
            && ends_in <= std::time::Duration::from_millis(1_001)),
        "a second of the lease is left: {ends_in:?}"
    );

    // Once the lease has ended, the node is refused.
    continuous.advance(
        std::time::Duration::from_millis(LEASE_MS) - (first - std::time::Duration::from_secs(1)),
    );
    wall.store(T + LEASE_MS, Ordering::SeqCst);
    let refused = grants
        .grant(grant.grant_id, T + LEASE_MS)
        .expect_err("the lease has ended");
    assert!(
        matches!(&refused, AutomationError::PermissionDenied(detail) if detail.contains("lease")),
        "{refused}"
    );

    host.clients.abort();
}

/// A workflow grant's end on the continuous clock is answered as an expiry only once its tombstone
/// is on disk. The store refuses every tombstone, the grant's anchor runs out while UTC is still
/// before its expiry, and authority is unavailable rather than refused. The control: once the store
/// takes the tombstone, the grant is refused as expired.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_workflow_grant_whose_end_could_not_be_written_is_not_answered_as_expired() {
    use kr_automation::{AuthoritySource, AutomationError};
    use kr_controller::automation::HostGrants;
    use std::sync::atomic::{AtomicU64, Ordering};

    const T: u64 = 1_767_225_600_000;
    let continuous = kr_transport::clock::ManualClock::new();
    let wall = Arc::new(AtomicU64::new(T));
    let host = host_on(Clocks {
        continuous: Arc::new(continuous.clone()),
        wall: WallClock::from_fn({
            let wall = Arc::clone(&wall);
            move || wall.load(Ordering::SeqCst)
        }),
    })
    .await;
    let grant = issue_grant(
        &host,
        grant_id(30),
        another_device(),
        &[ActionRight::ChangesetCreate],
        GrantExpiry::At {
            expires_at_ms: kr_protocol::scalars::TimestampMs::new(T + 60_000),
        },
    );
    let grants = HostGrants::for_daemon(&host.controller);
    grants
        .grant(grant.grant_id, T)
        .expect("anchored in this boot, a minute from its end");

    let registry = rusqlite::Connection::open(host._temp.environment().registry_database())
        .expect("opens the registry");
    registry
        .busy_timeout(std::time::Duration::from_secs(5))
        .expect("waits for the daemon's writes");
    registry
        .execute_batch(
            "CREATE TRIGGER refuse_tombstones BEFORE UPDATE OF expired_at_ms ON grants
             BEGIN SELECT RAISE(ABORT, 'no room'); END;",
        )
        .expect("the fault is in place");
    // The continuous clock goes one millisecond past the grant's anchor, the least that ends it,
    // and UTC lags it by three seconds, which a wall clock may. Both move where no reader of the
    // daemon reads: a reader between the two steps would find UTC a minute behind and distrust the
    // clock. After the move, any reading at any time raises the host's floor to what the
    // continuous time credits from the last anchor, which is `credited` of the time moved and
    // falls short of it by the rate allowance, so the floor stays before the grant's expiry
    // whichever reader takes it and whenever it does, and only the grant's anchor has run out.
    const PAST_THE_ANCHOR_MS: u64 = 60_001;
    assert!(
        kr_ipc::clock::credited(PAST_THE_ANCHOR_MS) < 60_000,
        "a reading's floor stays before the grant's expiry"
    );
    kr_controller::testing::while_no_reader_of_the_clocks_reads(&host.controller, || {
        continuous.advance(std::time::Duration::from_millis(PAST_THE_ANCHOR_MS));
        wall.store(T + 57_000, Ordering::SeqCst);
    });
    let refused = grants
        .grant(grant.grant_id, T)
        .expect_err("the grant ran out on the continuous clock");
    assert!(
        matches!(refused, AutomationError::AuthorityUnavailable(_)),
        "not answered as an expiry while its end is not on disk: {refused}"
    );

    registry
        .execute_batch("DROP TRIGGER refuse_tombstones;")
        .expect("the fault is cleared");
    let refused = grants
        .grant(grant.grant_id, T)
        .expect_err("the grant stays run out");
    assert!(
        matches!(&refused, AutomationError::PermissionDenied(detail) if detail.contains("expired")),
        "{refused}"
    );

    host.clients.abort();
}

/// The rights a node that runs a command needs: it types into a shell account, creates its
/// session, closes it when it settles, and (for a test run) writes a version out.
const COMMAND_RIGHTS: [ActionRight; 4] = [
    ActionRight::TerminalInput,
    ActionRight::SessionCreate,
    ActionRight::SessionClose,
    ActionRight::WorkspaceManage,
];

/// The command of a node that makes the file `marker`, so that a case can tell the node ran. The
/// path is quoted for the shell that reads the command.
fn the_command_that_touches(marker: &Path) -> String {
    format!("touch {}", kr_worker::testing::shell_quoted(marker))
}

/// A `shell_command` node that runs `command` in this host's own environment.
fn command_node(host: &Host, node_id: &str, command: &str) -> WorkflowNode {
    WorkflowNode {
        node_id: node_id.to_owned(),
        action_kind: WorkflowActionKind::ShellCommand,
        action_params: serde_json::to_string(&kr_protocol::automation::ShellCommandParams {
            command: command.to_owned(),
        })
        .expect("a command node's typed parameters"),
        declared_environment: Nullable::some(host.environment_id),
    }
}

/// A `create_session` node asking for an invisible session in this host's own environment, running
/// the shell it names or, when it names none, the account's own.
fn create_session_node(host: &Host, shell: Option<&str>) -> WorkflowNode {
    create_session_node_with(host, shell, kr_protocol::session::LaunchProfile::default())
}

/// [`create_session_node`] asking for the launch profile `launch_profile`.
fn create_session_node_with(
    host: &Host,
    shell: Option<&str>,
    launch_profile: kr_protocol::session::LaunchProfile,
) -> WorkflowNode {
    let params = kr_protocol::session::SessionCreateParams {
        environment_id: host.environment_id,
        presentation: kr_protocol::session::Presentation::Invisible,
        shell: Nullable(shell.map(str::to_owned)),
        shell_mode: kr_protocol::session::ShellMode::NativeCompat,
        cwd: Nullable::some(host.work().display().to_string()),
        dimensions: Nullable::null(),
        worker_profile: kr_protocol::identity::WorkerProfile::HeadlessUser,
        environment_snapshot: Vec::new(),
        palette: Nullable::null(),
        launch_profile,
        terminal: Nullable::null(),
    };
    WorkflowNode {
        node_id: "session".to_owned(),
        action_kind: WorkflowActionKind::CreateSession,
        action_params: serde_json::to_string(&params).expect("a create node's typed parameters"),
        declared_environment: Nullable::null(),
    }
}

/// The node receipts of one run.
async fn receipts_of(
    control: &mut LocalClient,
    document: &WorkflowDefinition,
    run_id: kr_protocol::ids::WorkflowRunId,
) -> Vec<kr_protocol::automation::NodeReceiptSummary> {
    let read: WorkflowReadResult = typed(
        &control
            .request(
                Method::WorkflowRead,
                &WorkflowReadParams {
                    workflow_id: Nullable::some(document.workflow_id),
                    revision: Nullable::some(document.revision),
                    run_id: Nullable::some(run_id),
                    causal_root_id: Nullable::null(),
                },
            )
            .await
            .expect("the call reaches the daemon")
            .expect("workflow.read succeeds"),
    );
    read.node_receipts
}

/// Every session the daemon lists, closed ones included.
async fn all_sessions(control: &mut LocalClient) -> Vec<kr_protocol::session::SessionSummary> {
    let listed: kr_protocol::session::SessionListResult = typed(
        &control
            .request(
                Method::SessionList,
                &kr_protocol::session::SessionListParams {
                    environment_id: Nullable::null(),
                    include_closed: true,
                },
            )
            .await
            .expect("the call reaches the daemon")
            .expect("session.list succeeds"),
    );
    listed.sessions
}

/// A session, once it has closed.
async fn closed_session(
    control: &mut LocalClient,
    session_id: kr_protocol::ids::SessionId,
) -> kr_protocol::session::SessionSummary {
    let until = std::time::Instant::now() + std::time::Duration::from_secs(60);
    loop {
        if let Some(session) = all_sessions(control)
            .await
            .into_iter()
            .find(|session| session.session_id == session_id && session.closure.0.is_some())
        {
            return session;
        }
        assert!(
            std::time::Instant::now() < until,
            "session {session_id} has not closed"
        );
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
}

/// A connection to the resource ledger for reading it, and for the one write a case makes to it,
/// which waits for the daemon's writes as long as a case waits for anything, as [`journal_reader`]
/// does.
fn ledger_reader(host: &Host) -> rusqlite::Connection {
    let ledger = rusqlite::Connection::open(
        host._temp
            .environment()
            .state_dir()
            .join(kr_automation::resources::RESOURCES_DB_NAME),
    )
    .expect("opens the resource ledger");
    ledger
        .busy_timeout(LIVENESS)
        .expect("waits for the daemon's writes");
    ledger
}

/// The rows of the resource ledger that are still owed their release.
fn owed_rows(host: &Host) -> i64 {
    let ledger = ledger_reader(host);
    ledger
        .query_row(
            "SELECT COUNT(*) FROM owned WHERE state = 'open'",
            [],
            |row| row.get(0),
        )
        .expect("counts the open rows")
}

/// A connection to the workflow journal for reading it, which waits for the daemon's writes as long
/// as a case waits for anything. The daemon's commit to the journal takes its exclusive lock for
/// as long as the disk takes to make it durable, and a reader that gave up sooner would fail a case
/// that is slow and not hung.
fn journal_reader(host: &Host) -> rusqlite::Connection {
    let journal = rusqlite::Connection::open(
        host._temp
            .environment()
            .state_dir()
            .join(kr_automation::store::WORKFLOW_DB_NAME),
    )
    .expect("opens the journal");
    journal
        .busy_timeout(LIVENESS)
        .expect("waits for the daemon's writes");
    journal
}

/// The statuses the journal holds for the nodes of every run, as it holds them now.
fn node_statuses(host: &Host) -> Vec<String> {
    let journal = journal_reader(host);
    let mut statement = journal
        .prepare("SELECT status FROM node_receipts ORDER BY rowid")
        .expect("prepares");
    statement
        .query_map([], |row| row.get::<_, String>(0))
        .expect("reads")
        .collect::<std::result::Result<_, _>>()
        .expect("rows")
}

/// The run the journal holds, when it holds one.
fn only_run(host: &Host) -> kr_protocol::ids::WorkflowRunId {
    let journal = journal_reader(host);
    let run: String = journal
        .query_row("SELECT run_id FROM workflow_runs", [], |row| row.get(0))
        .expect("one run");
    kr_protocol::ids::WorkflowRunId::new(run.parse::<Uuid>().expect("a run identifier"))
}

/// The phases of the reservations the sessions of one grant's workflows made.
fn reservation_phases(host: &Host, grant: GrantId) -> Vec<String> {
    let registry = rusqlite::Connection::open(host._temp.environment().registry_database())
        .expect("opens the registry");
    let mut statement = registry
        .prepare("SELECT phase FROM reservations WHERE actor_id = ?1 ORDER BY created_at_ms")
        .expect("prepares");
    statement
        .query_map(
            [kr_automation::resources::session_principal(grant)],
            |row| row.get::<_, String>(0),
        )
        .expect("reads")
        .collect::<std::result::Result<_, _>>()
        .expect("rows")
}

/// Whether a worker's claim was committed on each reservation of the grant's sessions, oldest
/// first.
fn reservation_claims(host: &Host, grant: GrantId) -> Vec<bool> {
    let registry = rusqlite::Connection::open(host._temp.environment().registry_database())
        .expect("opens the registry");
    let mut statement = registry
        .prepare(
            "SELECT claimed_key IS NOT NULL FROM reservations WHERE actor_id = ?1 \
             ORDER BY created_at_ms",
        )
        .expect("prepares");
    statement
        .query_map(
            [kr_automation::resources::session_principal(grant)],
            |row| row.get::<_, bool>(0),
        )
        .expect("reads")
        .collect::<std::result::Result<_, _>>()
        .expect("rows")
}

/// The first live session whose root is a command, once there is one.
async fn live_command_session(control: &mut LocalClient) -> kr_protocol::session::SessionSummary {
    let until = std::time::Instant::now() + std::time::Duration::from_secs(60);
    loop {
        if let Some(session) = all_sessions(control).await.into_iter().find(|session| {
            session.closure.0.is_none()
                && session.root == Some(kr_protocol::session::SessionRoot::Command)
        }) {
            return session;
        }
        assert!(
            std::time::Instant::now() < until,
            "no session whose root is a command came up"
        );
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
}

/// A host whose launches wait at the supervisor's door until the test lets them through.
struct Door {
    open: Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
    arrived: Arc<std::sync::atomic::AtomicUsize>,
    started: Arc<std::sync::atomic::AtomicUsize>,
}

impl Door {
    fn shut() -> Self {
        Self {
            open: Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new())),
            arrived: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            started: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        }
    }

    async fn host(&self) -> Host {
        self.host_on(Clocks::system()).await
    }

    /// A host whose daemon runs on the clocks the test gives it.
    async fn host_on(&self, clocks: Clocks) -> Host {
        let (open, arrived, started) = (
            Arc::clone(&self.open),
            Arc::clone(&self.arrived),
            Arc::clone(&self.started),
        );
        working_host_through_on(clocks, move |inner| {
            Box::new(AtTheDoor {
                inner,
                open,
                arrived,
                started,
            })
        })
        .await
    }

    /// How many launches have reached the door.
    fn launches(&self) -> usize {
        self.arrived.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// How many workers the platform started once the door was open.
    fn workers_started(&self) -> usize {
        self.started.load(std::sync::atomic::Ordering::SeqCst)
    }

    async fn until_a_launch_arrives(&self) {
        until("a launch to reach the door", || {
            self.arrived.load(std::sync::atomic::Ordering::SeqCst) > 0
        })
        .await;
    }

    fn let_through(&self) {
        let (lock, wake) = &*self.open;
        *lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = true;
        wake.notify_all();
    }
}

/// KR-REQ-25.14 and KR-REQ-18.04: a `shell_command` node runs its command as the root of a session
/// of its own and reports how that root ended, as the host observed it. A command that exits zero
/// succeeds and names its session; one that exits with a status fails and says which; and the
/// session of each closed with that status, labelled as a command's, with nothing left behind.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_shell_command_node_reports_how_its_command_ended() {
    let host = working_host().await;
    let mut control = client(&host).await;
    host.issue(grant_id(21), &COMMAND_RIGHTS);

    let mut ended = Vec::new();
    for (number, command) in [(22_u8, "exit 0"), (23, "exit 3")] {
        let document = definition(
            workflow_id(number),
            grant_id(21),
            "a command",
            command_node(&host, "command", command),
        );
        install(&mut control, &host, &document).await;
        enable(&mut control, &host, &document).await;
        let run: WorkflowRunResult = typed(
            &start(&mut control, &host, &document, "evt-1")
                .await
                .expect("the run is admitted"),
        );
        let receipts = receipts_of(&mut control, &document, run.run_id).await;
        ended.push((run.status, receipts));
    }

    let (status, receipts) = &ended[0];
    assert_eq!(*status, WorkflowRunStatus::Completed);
    assert_eq!(receipts[0].status, NodeStatus::Success);
    let Some(kr_protocol::automation::NodeOutput::ShellCommand { session_id }) =
        receipts[0].output.0.clone()
    else {
        panic!("a command that succeeded names its session: {receipts:?}");
    };
    let session = closed_session(&mut control, session_id).await;
    let closure = session.closure.0.expect("a closed session has its closure");
    assert_eq!(
        closure.reason,
        kr_protocol::session::ClosureReason::RootExit
    );
    assert_eq!(closure.root_exit_code.0, Some(U64::new(0)));

    let (status, receipts) = &ended[1];
    assert_eq!(*status, WorkflowRunStatus::Failed);
    assert_eq!(receipts[0].status, NodeStatus::Failed);
    assert!(receipts[0].output.0.is_none());
    let sessions = all_sessions(&mut control).await;
    assert_eq!(sessions.len(), 2, "one session for each command");
    let failed = sessions
        .iter()
        .find(|session| session.session_id != session_id)
        .expect("the second command's session");
    let closure = failed.closure.0.clone().expect("it closed");
    assert_eq!(closure.root_exit_code.0, Some(U64::new(3)));

    until("what each dispatch owned to be released", || {
        owed_rows(&host) == 0
    })
    .await;
    let scratch = host
        ._temp
        .environment()
        .state_dir()
        .join("workflow-scratch");
    assert!(
        std::fs::read_dir(&scratch).map_or(true, |mut entries| entries.next().is_none()),
        "the directories the commands ran in are gone"
    );
    host.clients.abort();
}

/// KR-REQ-25.15: a `create_session` node creates a session through the daemon's own create path
/// and leaves it running; the session is the node's output and nothing closes it afterwards. A
/// workflow triggered by the node's event descends from it: the daemon, not the caller, says which
/// run and node produced the trigger, one level deeper in the same chain.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_create_session_node_creates_a_session_that_outlives_its_node() {
    let host = working_host().await;
    let mut control = client(&host).await;
    host.issue(grant_id(24), &[ActionRight::SessionCreate]);
    host.issue(grant_id(34), &[ActionRight::SessionView]);
    let document = definition(
        workflow_id(24),
        grant_id(24),
        "a session",
        create_session_node(&host, None),
    );
    let mut follower = definition(
        workflow_id(34),
        grant_id(34),
        "after a session",
        WorkflowNode {
            node_id: "notice".to_owned(),
            action_kind: WorkflowActionKind::AttentionNotice,
            action_params: serde_json::to_string(&kr_protocol::automation::AttentionNoticeParams {
                summary: "a session was created".to_owned(),
            })
            .expect("a notice node's typed parameters"),
            declared_environment: Nullable::null(),
        },
    );
    follower.trigger = WorkflowTrigger {
        event_type: "session.created".to_owned(),
    };
    for document in [&document, &follower] {
        install(&mut control, &host, document).await;
        enable(&mut control, &host, document).await;
    }

    let run: WorkflowRunResult = typed(
        &start(&mut control, &host, &document, "evt-1")
            .await
            .expect("the run is admitted"),
    );
    assert_eq!(run.status, WorkflowRunStatus::Completed, "{run:?}");
    let receipts = receipts_of(&mut control, &document, run.run_id).await;
    let Some(kr_protocol::automation::NodeOutput::CreateSession { session_id }) =
        receipts[0].output.0.clone()
    else {
        panic!("the node names the session it created: {receipts:?}");
    };

    // The session is there, running, and a node's end did not close it.
    let sessions = all_sessions(&mut control).await;
    let session = sessions
        .iter()
        .find(|session| session.session_id == session_id)
        .expect("the session is listed");
    assert!(session.closure.0.is_none(), "{session:?}");
    assert_eq!(session.root, None, "an ordinary session's root is a shell");
    assert_eq!(owed_rows(&host), 0, "the node owns nothing to release");

    let descendant = first_run_of(&mut control, &follower).await;
    assert_eq!(descendant.causal_root_id, run.causal_root_id);
    assert_eq!(descendant.depth.get(), 2);
    assert_eq!(descendant.parent_run_id.0, Some(run.run_id));
    assert_eq!(descendant.parent_node_id.0.as_deref(), Some("session"));
    host.clients.abort();
}

/// KR-REQ-25.14 and KR-REQ-25.19: a command that outlives the node's wait is asked to stop, and
/// its session is closed; nothing is claimed about what it did.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_command_that_outlives_its_wait_is_stopped() {
    let host = working_host().await;
    let mut control = client(&host).await;
    host.issue(grant_id(25), &COMMAND_RIGHTS);
    let mut document = definition(
        workflow_id(25),
        grant_id(25),
        "a long command",
        command_node(&host, "long", "sleep 120"),
    );
    // Long enough for the worker to start under load, and far shorter than the command.
    document.deadlines = WorkflowDeadlines {
        run_deadline_ms: U64::new(120_000),
        action_wait_ms: U64::new(15_000),
    };
    install(&mut control, &host, &document).await;
    enable(&mut control, &host, &document).await;
    // The run blocks until the node's wait ends, so the live session is read from another
    // connection while the command runs.
    let watcher = {
        let endpoint = host.endpoint.clone();
        tokio::spawn(async move {
            let mut other = LocalClient::connect(&endpoint, LocalClientKind::Cli, build())
                .await
                .expect("connects to the control endpoint");
            live_command_session(&mut other).await
        })
    };
    let run: WorkflowRunResult = typed(
        &start(&mut control, &host, &document, "evt-1")
            .await
            .expect("the run is admitted"),
    );
    let live = watcher.await.expect("the watcher answers");
    assert_eq!(
        live.root,
        Some(kr_protocol::session::SessionRoot::Command),
        "a live session whose root is a command says so"
    );
    let receipts = receipts_of(&mut control, &document, run.run_id).await;
    assert_eq!(receipts[0].status, NodeStatus::Cancelled, "{receipts:?}");

    let sessions = all_sessions(&mut control).await;
    assert_eq!(sessions.len(), 1);
    let closed = closed_session(&mut control, sessions[0].session_id).await;
    assert_eq!(
        closed.root,
        Some(kr_protocol::session::SessionRoot::Command),
        "a command's session says its root was a command after it has closed"
    );
    assert_eq!(
        closed.closure.0.expect("closed").reason,
        kr_protocol::session::ClosureReason::CloseRequested,
        "the session was closed because the node was asked to stop"
    );
    until(
        "what the dispatch owned to be released once the closure was recorded",
        || owed_rows(&host) == 0,
    )
    .await;
    host.clients.abort();
}

/// KR-REQ-25.19: a run cancelled by request while its command runs stops the command and closes
/// its session, and nothing is paused: the run exceeded no limit, so the workflow stays enabled
/// and no attention item is owed. What the dispatch owned is released.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_run_cancelled_while_its_command_runs_stops_it_and_pauses_nothing() {
    let host = working_host().await;
    let mut control = client(&host).await;
    host.issue(grant_id(35), &COMMAND_RIGHTS);
    let document = definition(
        workflow_id(35),
        grant_id(35),
        "a long command",
        command_node(&host, "long", "sleep 120"),
    );
    install(&mut control, &host, &document).await;
    enable(&mut control, &host, &document).await;
    let running = run_from_another_task(&host, &document, "evt-cancelled");
    let live = live_command_session(&mut control).await;

    host.controller
        .automation()
        .journal()
        .cancel_run(
            only_run(&host),
            "run cancelled by request",
            kr_ipc::now_ms().get(),
        )
        .expect("the run is cancelled");

    let answered: WorkflowRunResult = typed(
        &running
            .await
            .expect("the run answers")
            .expect("the cancelled run is answered"),
    );
    assert_eq!(
        answered.status,
        WorkflowRunStatus::Cancelled,
        "{answered:?}"
    );
    let closed = closed_session(&mut control, live.session_id).await;
    assert_eq!(
        closed.closure.0.expect("closed").reason,
        kr_protocol::session::ClosureReason::CloseRequested,
        "the command's session was closed because its run was cancelled"
    );
    assert_eq!(node_statuses(&host), [NodeStatus::Cancelled.as_str()]);
    assert!(
        !host
            .controller
            .automation()
            .journal()
            .is_paused(document.workflow_id, 1)
            .expect("reads"),
        "a cancellation is no limit exceeded"
    );
    until("what the dispatch owned to be released", || {
        owed_rows(&host) == 0
    })
    .await;
    host.clients.abort();
}

/// KR-REQ-25.14: the directory a command ran in is removed only while it is the one that was made.
/// A directory put at its path in the meantime is not this host's to remove, and the row is
/// released all the same. The control is the case above it, where the directory is the one made
/// and is gone.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_directory_put_in_place_of_a_commands_own_is_left_alone() {
    let host = working_host().await;
    let mut control = client(&host).await;
    host.issue(grant_id(36), &COMMAND_RIGHTS);
    let document = definition(
        workflow_id(36),
        grant_id(36),
        "a long command",
        command_node(&host, "long", "sleep 120"),
    );
    install(&mut control, &host, &document).await;
    enable(&mut control, &host, &document).await;
    let running = run_from_another_task(&host, &document, "evt-replaced");
    let live = live_command_session(&mut control).await;

    let scratch = host
        ._temp
        .environment()
        .state_dir()
        .join("workflow-scratch");
    let made = std::fs::read_dir(&scratch)
        .expect("the directories commands run in")
        .next()
        .expect("the command's directory")
        .expect("it is readable")
        .path();
    let moved = scratch.join("moved-away");
    std::fs::rename(&made, &moved).expect("the command's directory is moved");
    std::fs::create_dir(&made).expect("another directory is put in its place");
    std::fs::write(made.join("precious"), b"not the command's").expect("a file in it");

    host.controller
        .automation()
        .journal()
        .cancel_run(
            only_run(&host),
            "run cancelled by request",
            kr_ipc::now_ms().get(),
        )
        .expect("the run is cancelled");
    let _ = running.await;
    let _ = closed_session(&mut control, live.session_id).await;
    until("what the dispatch owned to be released", || {
        owed_rows(&host) == 0
    })
    .await;
    assert!(
        made.join("precious").exists(),
        "a directory that is not the one the command ran in is not removed"
    );
    host.clients.abort();
}

/// KR-REQ-25.14: a command declared for a workspace runs in the tree the project service recorded
/// for it and nowhere else. A tree that was moved aside, with another directory put at its path,
/// is refused where the command would start, as the project service refuses a workspace whose
/// tree changed (`SOURCE_CHANGED`) and not as a refusal of the grant, the node pauses, and nothing
/// runs in the other directory. The control is the same node before the directory is replaced.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_command_runs_only_in_the_workspace_that_was_recorded() {
    let host = working_host().await;
    let mut control = client(&host).await;
    let workspace = adopted_workspace(&mut control, host.environment_id, host.work()).await;
    let tree = host.work().join("source");
    host.issue(grant_id(37), &COMMAND_RIGHTS);
    let mut document = definition(
        workflow_id(37),
        grant_id(37),
        "a command in a workspace",
        command_node(&host, "command", "touch ran-here"),
    );
    document.resource_scope = WorkflowResourceScope {
        environment_id: Nullable::null(),
        workspace_id: Nullable::some(workspace),
        session_id: Nullable::null(),
    };
    install(&mut control, &host, &document).await;
    enable(&mut control, &host, &document).await;

    let run: WorkflowRunResult = typed(
        &start(&mut control, &host, &document, "evt-in-place")
            .await
            .expect("the run is admitted"),
    );
    assert_eq!(run.status, WorkflowRunStatus::Completed, "{run:?}");
    assert!(
        tree.join("ran-here").exists(),
        "the command ran in the tree"
    );
    std::fs::remove_file(tree.join("ran-here")).expect("the mark is removed");

    std::fs::rename(&tree, host.work().join("moved-away")).expect("the tree is moved aside");
    std::fs::create_dir(&tree).expect("another directory is put at its path");
    let refused = failure(start(&mut control, &host, &document, "evt-replaced").await);
    assert_eq!(refused.code, ErrorCode::SourceChanged, "{refused:?}");
    assert!(
        !tree.join("ran-here").exists(),
        "nothing ran in a directory that is not the recorded tree"
    );
    assert_eq!(
        node_statuses(&host),
        [NodeStatus::Success.as_str(), NodeStatus::Paused.as_str()]
    );
    assert_eq!(
        all_sessions(&mut control).await.len(),
        1,
        "no second session"
    );
    until("the refused node to leave nothing owed", || {
        owed_rows(&host) == 0
    })
    .await;
    host.clients.abort();
}

/// Runs `document` from another task, so the test can act while the node is between its checks and
/// its effect, and answers what the run came to.
fn run_from_another_task(
    host: &Host,
    document: &WorkflowDefinition,
    event: &str,
) -> tokio::task::JoinHandle<std::result::Result<ParamsValue, ProtocolError>> {
    let environment_id = host.environment_id;
    let endpoint = host.endpoint.clone();
    let document = document.clone();
    let event = event.to_owned();
    tokio::spawn(async move {
        let mut control = LocalClient::connect(&endpoint, LocalClientKind::Cli, build())
            .await
            .expect("connects to the control endpoint");
        control
            .mutate(
                Method::WorkflowRun,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget::environment(environment_id),
                &WorkflowRunParams {
                    workflow_id: document.workflow_id,
                    revision: document.revision,
                    event_id: event,
                    event_type: "manual".to_owned(),
                    event_payload: Nullable::null(),
                },
            )
            .await
            .unwrap_or_else(|error| {
                Err(ProtocolError::new(
                    ErrorCode::OutcomeUnknown,
                    format!("the daemon did not answer: {error}"),
                ))
            })
    })
}

/// How many times the scenario of the case below is shown before a machine on which it keeps being
/// lost is reported. It only ends a hang: a showing that is not lost decides the case at once.
const SCENARIO_ATTEMPTS: usize = 5;

/// Another writer holding the registry's write lock, and how long the registry's own writes wait
/// for a lock before they give up.
struct HeldRegistry {
    connection: rusqlite::Connection,
    /// The registry's wait for a lock another connection holds. It is the product's figure, read
    /// from a connection opened as the registry opens its own, and nothing here changes it.
    bound: std::time::Duration,
}

impl HeldRegistry {
    /// Lets the other writer finish, and says when, with how long the registry's writes wait for a
    /// lock.
    fn release(self) -> Freed {
        self.connection
            .execute_batch("COMMIT")
            .expect("the other writer finishes");
        Freed {
            at: std::time::Instant::now(),
            waits: self.bound,
        }
    }
}

/// The moment the registry was freed, and how long its writes wait for a lock.
struct Freed {
    at: std::time::Instant,
    waits: std::time::Duration,
}

/// Holds the registry's write lock, as another writer would, so that a create that has passed
/// every check the engine and the runner make waits for it.
fn hold_the_registry(host: &Host) -> HeldRegistry {
    let connection =
        kr_flush::release::open_connection(&host._temp.environment().registry_database(), None)
            .expect("opens the registry");
    let bound = connection
        .query_row("PRAGMA busy_timeout", [], |row| row.get::<_, i64>(0))
        .map(|millis| std::time::Duration::from_millis(u64::try_from(millis).unwrap_or(0)))
        .expect("reads how long a write waits");
    connection
        .execute_batch("BEGIN IMMEDIATE")
        .expect("another writer holds the registry");
    HeldRegistry { connection, bound }
}

/// KR-REQ-25.14: the moment the engine stops waiting for a node is asked where
/// the node's session comes into being, and not only before the runner is called. The create waits
/// for the registry, as it does behind another writer, until the node's wait has ended; when it
/// reaches its launch it is refused there, its reservation fails, and nothing is left counting
/// against the session limit. No session is made for a `create_session` node, and no command runs
/// for a `shell_command` node. The control is the same node with the registry free, which makes
/// its session (the cases above).
///
/// The scenario needs the create to be waiting at the registry when the node's wait ends, and it
/// needs that write still to be waiting when the registry is freed. A machine whose disk is slow
/// enough can lose either: the engine writes to its journal before it starts the create, and may
/// reach the end of the wait first, and the create's write waits for a lock only as long as every
/// write of the registry does, which is the product's figure. Neither is an outcome of the clause.
/// The case therefore looks at what happened before it judges anything. The node must have been
/// settled as cancelled, which is what the engine records for a dispatch that was live, and the
/// create must reserve once the registry is free. A showing in which nothing was reserved is
/// dropped with its host and the node shown again in a new one; a node settled as unknown that
/// went on to reserve is a failure of the product, and so is any status but those two.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_wait_that_ends_before_the_session_comes_into_being_makes_no_session() {
    for number in [30_u8, 31] {
        let mut lost = String::new();
        let mut shown = false;
        for attempt in 1..=SCENARIO_ATTEMPTS {
            match the_wait_ends_while_the_create_waits_for_the_registry(number).await {
                Ok(()) => {
                    shown = true;
                    break;
                }
                Err(reason) => {
                    eprintln!(
                        "node {number} was not shown (attempt {attempt} of {SCENARIO_ATTEMPTS}): \
                         {reason}"
                    );
                    lost = reason;
                }
            }
        }
        assert!(
            shown,
            "node {number} could not be shown in {SCENARIO_ATTEMPTS} attempts; the last: {lost}"
        );
    }
}

/// One showing of [`a_wait_that_ends_before_the_session_comes_into_being_makes_no_session`] for
/// the node numbered `number`, in a host of its own: a `create_session` node for 30 and a
/// `shell_command` node for 31. Returns what was seen, with nothing judged, when the create
/// reserved nothing after the registry was freed.
async fn the_wait_ends_while_the_create_waits_for_the_registry(
    number: u8,
) -> std::result::Result<(), String> {
    // The door is open: it only counts the launches that reach the supervisor.
    let door = Door::shut();
    door.let_through();
    let host = door.host().await;
    let mut control = client(&host).await;
    let marker = host.work().join("a-command-ran");
    let (grant, node) = if number == 30 {
        (
            vec![ActionRight::SessionCreate],
            create_session_node(&host, None),
        )
    } else {
        (
            COMMAND_RIGHTS.to_vec(),
            command_node(&host, "command", &the_command_that_touches(&marker)),
        )
    };
    host.issue(grant_id(number), &grant);
    let mut document = definition(workflow_id(number), grant_id(number), "a node", node);
    document.deadlines = WorkflowDeadlines {
        run_deadline_ms: U64::new(60_000),
        action_wait_ms: U64::new(1_500),
    };
    install(&mut control, &host, &document).await;
    enable(&mut control, &host, &document).await;

    // Another writer holds the registry. The run passes every check the engine and the runner
    // make, and the create waits for it until the node's wait has ended.
    let settled_before = node_statuses(&host).len();
    let registry = hold_the_registry(&host);
    let running = run_from_another_task(&host, &document, "evt-too-late");
    // A node that has not begun is `pending` and one waiting for its action is `running`: the
    // wait has ended once the engine has settled the node, and only then is the registry freed.
    until("the engine to stop waiting for the node", || {
        node_statuses(&host).len() > settled_before
            && node_statuses(&host).last().is_some_and(|status| {
                status != NodeStatus::Pending.as_str() && status != NodeStatus::Running.as_str()
            })
    })
    .await;
    let freed = registry.release();
    let run: WorkflowRunResult = typed(
        &running
            .await
            .expect("the run answers")
            .expect("the run is answered"),
    );
    assert_eq!(run.status, WorkflowRunStatus::Cancelled, "{run:?}");

    // The engine asks a dispatch that is live to stop, and records the node as cancelled; a
    // dispatch that was not live it records as unknown, which is what a create the engine never
    // started is, and what one that had ended is. The engine reaches the end of the wait before
    // the create when its own writes to the journal outlast the wait.
    let status = node_statuses(&host).last().cloned().unwrap_or_default();
    assert!(
        status == NodeStatus::Cancelled.as_str() || status == NodeStatus::Unknown.as_str(),
        "the node was settled as {status:?}"
    );
    // A create whose write was still waiting takes the registry at its next look, which is a
    // hundred milliseconds away at most, and commits one transaction; a write that had given up
    // reserved nothing and never will. The registry's own wait is what the product gives a write
    // to get its lock, so it is the time a reservation is looked for in, from the moment the
    // registry was freed. With nothing reserved by then the scenario was lost, and is not judged.
    while reservation_phases(&host, grant_id(number)).is_empty() {
        if freed.at.elapsed() > freed.waits {
            end(host);
            return Err(format!(
                "the node was settled as {status:?} and nothing was reserved in the {:?} after the \
                 registry was freed",
                freed.waits
            ));
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    // A create that went on to reserve was live, and a live one is stopped and recorded as
    // cancelled: unknown here is the host losing track of a dispatch that was running.
    assert_eq!(
        status,
        NodeStatus::Cancelled.as_str(),
        "the node was settled as {status:?} although its create went on to reserve"
    );

    // The create reaches its launch, is refused there, and leaves a reservation that failed and
    // nothing else.
    until("the refused create to have failed its reservation", || {
        reservation_phases(&host, grant_id(number)) == ["failed"]
    })
    .await;
    let receipts = receipts_of(&mut control, &document, run.run_id).await;
    assert!(
        !receipts.is_empty() && receipts.iter().all(|receipt| receipt.output.0.is_none()),
        "the node produced nothing: {receipts:?}"
    );
    let sessions = all_sessions(&mut control).await;
    assert!(
        sessions.iter().all(|session| session.closure.0.is_some()),
        "no session is live for the node: {sessions:?}"
    );
    assert_eq!(
        door.launches(),
        0,
        "the refusal was the launch transition's: no worker was asked for"
    );
    assert!(!marker.exists(), "the command never ran");
    until("what the command's dispatch owned to be released", || {
        owed_rows(&host) == 0
    })
    .await;
    end(host);
    Ok(())
}

/// Ends the tasks that serve a host's clients and its workers' rendezvous, so a showing that is
/// dropped leaves nothing serving.
fn end(host: Host) {
    host.clients.abort();
    if let Some(rendezvous) = &host._rendezvous {
        rendezvous.abort();
    }
}

/// A grant is withdrawn while a node's launch waits at the supervisor's door, after the launch
/// transition admitted it. The worker is started, connects and is refused its claim; the node
/// pauses on the refusal, its reservation fails, and what it would have started never starts.
async fn a_grant_withdrawn_at_the_door_starts_nothing(
    number: u8,
    rights: &[ActionRight],
    node: impl FnOnce(&Host, &Path) -> WorkflowNode,
) {
    let door = Door::shut();
    let host = door.host().await;
    let mut control = client(&host).await;
    let marker = host.work().join("a-command-ran");
    host.issue(grant_id(number), rights);
    let document = definition(
        workflow_id(number),
        grant_id(number),
        "a node",
        node(&host, &marker),
    );
    install(&mut control, &host, &document).await;
    enable(&mut control, &host, &document).await;

    let running = run_from_another_task(&host, &document, "evt-at-the-door");
    door.until_a_launch_arrives().await;
    host.controller
        .sharing()
        .grants()
        .revoke(grant_id(number), kr_ipc::now_ms().get(), || Ok(()))
        .expect("the grant is withdrawn");
    door.let_through();

    let refused = running
        .await
        .expect("the run answers")
        .expect_err("the withdrawn grant stops the node");
    assert_eq!(refused.code, ErrorCode::PermissionDenied, "{refused:?}");
    assert_eq!(node_statuses(&host), [NodeStatus::Paused.as_str()]);
    until("the refused launch to have failed its reservation", || {
        reservation_phases(&host, grant_id(number)) == ["failed"]
    })
    .await;
    assert!(!marker.exists(), "the command never ran");
    assert!(
        all_sessions(&mut control)
            .await
            .iter()
            .all(|session| session.closure.0.is_some()),
        "no session is live"
    );
    host.clients.abort();
}

/// KR-REQ-19.04 and KR-REQ-25.14: the command is released to start at the worker's claim, which
/// comes after the launch transition, so the grant is asked there as well.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_grant_withdrawn_before_the_worker_claims_its_launch_runs_no_command() {
    a_grant_withdrawn_at_the_door_starts_nothing(32, &COMMAND_RIGHTS, |host, marker| {
        command_node(host, "command", &the_command_that_touches(marker))
    })
    .await;
}

/// KR-REQ-19.04 and KR-REQ-25.14: a session that names the shell it runs starts a program the
/// definition chose, and is held to its grant at the claim as a command is.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_grant_withdrawn_before_the_worker_claims_its_launch_starts_no_named_shell() {
    a_grant_withdrawn_at_the_door_starts_nothing(
        38,
        &[ActionRight::SessionCreate, ActionRight::TerminalInput],
        |host, _| create_session_node(host, Some("/bin/sh")),
    )
    .await;
}

/// A node's launch has passed the launch transition and waits at the supervisor's door; the node's
/// wait ends there, and the door opens afterwards. The engine's request to stop is asked of a node
/// whose admission has passed, and the worker's claim, which comes after it, is refused: no program
/// starts and no session is made. What the node settles as is the runner's answer to the request.
async fn a_wait_that_ends_at_the_door_makes_no_session(
    number: u8,
    rights: &[ActionRight],
    node: impl FnOnce(&Host, &Path) -> WorkflowNode,
    settles: NodeStatus,
) {
    const WAIT_MS: u64 = 300_000;
    let door = Door::shut();
    // The clock the engine reads is the machine's until the case moves it: the node's wait ends
    // when the case says, with the launch at the door, and not when the machine has run for as
    // long as the wait, whatever else it was doing.
    let moved = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let host = door
        .host_on(Clocks {
            wall: WallClock::from_fn({
                let moved = Arc::clone(&moved);
                move || kr_ipc::now_ms().get() + moved.load(std::sync::atomic::Ordering::SeqCst)
            }),
            ..Clocks::system()
        })
        .await;
    let mut control = client(&host).await;
    let marker = host.work().join("a-command-ran");
    host.issue(grant_id(number), rights);
    let mut document = definition(
        workflow_id(number),
        grant_id(number),
        "a node",
        node(&host, &marker),
    );
    document.deadlines = WorkflowDeadlines {
        run_deadline_ms: U64::new(1_800_000),
        action_wait_ms: U64::new(WAIT_MS),
    };
    install(&mut control, &host, &document).await;
    enable(&mut control, &host, &document).await;

    let running = run_from_another_task(&host, &document, "evt-at-the-door");
    door.until_a_launch_arrives().await;
    moved.store(WAIT_MS + 1, std::sync::atomic::Ordering::SeqCst);
    until("the engine to stop waiting for the node", || {
        node_statuses(&host).last().is_some_and(|status| {
            status != NodeStatus::Pending.as_str() && status != NodeStatus::Running.as_str()
        })
    })
    .await;
    door.let_through();
    let run: WorkflowRunResult = typed(
        &running
            .await
            .expect("the run answers")
            .expect("the run is answered"),
    );
    assert_eq!(run.status, WorkflowRunStatus::Cancelled, "{run:?}");
    assert_eq!(
        node_statuses(&host),
        [settles.as_str()],
        "what the node settles as is the runner's answer to the request to stop"
    );
    until("the refused launch to have failed its reservation", || {
        reservation_phases(&host, grant_id(number)) == ["failed"]
    })
    .await;
    // The platform started a worker and the reservation failed with no claim committed, so the
    // worker was not admitted and then reported failed, and the launch did not fail before it
    // started.
    assert_eq!(door.workers_started(), 1, "a worker was started");
    assert_eq!(
        reservation_claims(&host, grant_id(number)),
        [false],
        "no claim of the worker was committed"
    );
    assert!(!marker.exists(), "the command never ran");
    assert!(
        all_sessions(&mut control)
            .await
            .iter()
            .all(|session| session.closure.0.is_some()),
        "no session is live"
    );
    host.clients.abort();
}

/// KR-REQ-25.14 and KR-REQ-25.19: a `create_session` node whose admission passed cannot be
/// stopped, so its wait ending at the door leaves it unknown, and the claim that follows makes no
/// session. The control is the case below, a command, which is stopped and so settles cancelled.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_wait_that_ends_at_the_door_leaves_a_created_session_unknown_and_makes_none() {
    a_wait_that_ends_at_the_door_makes_no_session(
        39,
        &[ActionRight::SessionCreate],
        |host, _| create_session_node(host, None),
        NodeStatus::Unknown,
    )
    .await;
}

/// KR-REQ-25.14 and KR-REQ-25.19: a command whose launch waits at the door when its node's wait
/// ends is stopped, settles cancelled, and never runs.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_wait_that_ends_at_the_door_cancels_a_command_that_never_runs() {
    a_wait_that_ends_at_the_door_makes_no_session(
        40,
        &COMMAND_RIGHTS,
        |host, marker| command_node(host, "command", &the_command_that_touches(marker)),
        NodeStatus::Cancelled,
    )
    .await;
}

/// KR-REQ-25.19: a `create_session` node whose session passed its admission cannot be stopped. The
/// worker's claim is committed, the node's wait ends while the rendezvous waits there, and the
/// node settles unknown; the session comes into being once the rendezvous goes on, and stays:
/// nothing closes a session a node created.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_created_session_is_kept_when_its_node_is_asked_to_stop_after_its_admission() {
    let host = working_host().await;
    let mut control = client(&host).await;
    host.issue(grant_id(33), &[ActionRight::SessionCreate]);
    let mut document = definition(
        workflow_id(33),
        grant_id(33),
        "a session",
        create_session_node(&host, None),
    );
    // Long enough for the worker to claim its launch under load, and short enough to end while the
    // rendezvous is held.
    document.deadlines = WorkflowDeadlines {
        run_deadline_ms: U64::new(120_000),
        action_wait_ms: U64::new(15_000),
    };
    install(&mut control, &host, &document).await;
    enable(&mut control, &host, &document).await;

    let (claimed, resume) = host.controller.pause_rendezvous_after_claim();
    let running = run_from_another_task(&host, &document, "evt-held");
    tokio::time::timeout(std::time::Duration::from_secs(60), claimed)
        .await
        .expect("the worker claimed its launch")
        .expect("the worker's claim was committed");
    until("the node's wait to end", || {
        node_statuses(&host) == [NodeStatus::Unknown.as_str()]
    })
    .await;
    resume.send(()).expect("the rendezvous goes on");
    let _ = running.await;

    let until_live = std::time::Instant::now() + std::time::Duration::from_secs(60);
    let session = loop {
        let sessions = all_sessions(&mut control).await;
        if let Some(session) = sessions.into_iter().find(|session| {
            session.closure.0.is_none() && session.state == kr_protocol::session::SessionState::Live
        }) {
            break session;
        }
        assert!(
            std::time::Instant::now() < until_live,
            "the session came into being"
        );
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    };
    assert_eq!(session.root, None);
    assert_eq!(owed_rows(&host), 0, "the node owns nothing to release");
    host.clients.abort();
}

/// A test that ends while its daemon has recorded a worker and not yet written the worker's
/// descriptor still ends the worker. The descriptor is renamed within its directory, where nothing
/// lists it, and the case ends its own host: a thread renames the descriptor back once the teardown
/// has read the directory and found the worker unnamed, as a daemon slow to write it would leave
/// it, and the teardown waits for it, asks the worker to close, and the worker ends. The case
/// fails if the teardown never said it had looked, so a descriptor that came back by any other
/// order does not pass it; a teardown that did not wait fails with its own account of a worker it
/// did not ask.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_worker_whose_descriptor_is_written_after_the_teardown_began_is_still_closed() {
    let host = working_host().await;
    let mut control = client(&host).await;
    host.issue(grant_id(100), &[ActionRight::SessionCreate]);
    let mut document = definition(
        workflow_id(100),
        grant_id(100),
        "a session",
        create_session_node(&host, None),
    );
    document.deadlines = WorkflowDeadlines {
        run_deadline_ms: U64::new(120_000),
        action_wait_ms: U64::new(60_000),
    };
    install(&mut control, &host, &document).await;
    enable(&mut control, &host, &document).await;
    let _running = run_from_another_task(&host, &document, "evt-late");

    let until_published = std::time::Instant::now() + std::time::Duration::from_secs(90);
    let environment = host._temp.environment();
    let published = loop {
        let sessions = all_sessions(&mut control).await;
        let live = sessions.into_iter().find(|session| {
            session.closure.0.is_none() && session.state == kr_protocol::session::SessionState::Live
        });
        if let Some(live) = live
            && let Some(entry) = kr_ipc::descriptor::read_all(&environment)
                .expect("the descriptors are readable")
                .into_iter()
                .find(|entry| {
                    entry
                        .descriptor
                        .as_ref()
                        .is_ok_and(|descriptor| descriptor.session_id == live.session_id)
                })
        {
            break entry.path;
        }
        assert!(
            std::time::Instant::now() < until_published,
            "the session came into being with a descriptor"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    };
    let held = published.with_extension("held");
    std::fs::rename(&published, &held).expect("the descriptor is renamed out of the listing");
    host.clients.abort();
    // The thread gives the descriptor back only once the teardown says it looked and found the
    // worker unnamed, and says whether that came. It stops when the teardown is over, which is
    // read before each wait so that a signal set before then is never missed.
    let teardown_over = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let restoring = {
        let teardown_over = Arc::clone(&teardown_over);
        std::thread::spawn(move || {
            loop {
                let over = teardown_over.load(std::sync::atomic::Ordering::SeqCst);
                if teardown::wait_until_a_worker_is_found_unnamed(
                    &environment,
                    std::time::Duration::from_millis(100),
                ) {
                    return Some(std::fs::rename(&held, &published));
                }
                if over {
                    return None;
                }
            }
        })
    };
    // The teardown runs here, in the case, so that what the thread saw decides the result and not
    // only what the teardown did. Its own failure is kept and given back after the thread's.
    let torn_down = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || drop(host)));
    teardown_over.store(true, std::sync::atomic::Ordering::SeqCst);
    let restored = restoring
        .join()
        .expect("the thread that gives the descriptor back did not panic");
    let teardown_said = match &torn_down {
        Ok(()) => "the teardown ended without a failure".to_owned(),
        Err(payload) => payload
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| payload.downcast_ref::<&str>().copied())
            .map_or_else(
                || "the teardown failed".to_owned(),
                |said| format!("the teardown failed: {said}"),
            ),
    };
    match restored {
        None => panic!(
            "the teardown never said that it had read the descriptors and found the worker unnamed, \
             so the descriptor was held back for all of it and this case did not show that the \
             teardown waits for one; {teardown_said}"
        ),
        Some(Err(error)) => panic!(
            "the descriptor could not be given back after the teardown found the worker unnamed: \
             {error}; {teardown_said}"
        ),
        Some(Ok(())) => {}
    }
    if let Err(payload) = torn_down {
        std::panic::resume_unwind(payload);
    }
}

/// A reading of the descriptor directory that fails after one that succeeded does not lose the
/// worker the first one named: the worker is still asked, and the failure is part of what is said
/// of the workers no descriptor named. The directory is made readable by others once the teardown
/// has read it and found a worker unnamed, which the directory's reader refuses, as a listing
/// that fails on a loaded machine would; the worker it named is this test's own process, whose
/// endpoint nothing listens on, so the ask fails at its first step and is still an ask.
#[cfg(unix)]
#[test]
fn a_listing_that_fails_after_one_that_succeeded_still_asks_the_worker_the_first_named() {
    use std::os::unix::fs::PermissionsExt as _;

    /// A process of this case's own that goes with the case.
    struct Sleeper(std::process::Child);
    impl Drop for Sleeper {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    let host = kr_ipc::testing::TempHost::create();
    let environment = host.environment();
    let named = kr_ipc::identity::current_process_start_identity()
        .expect("this process's identity is readable");
    kr_ipc::descriptor::publish(
        &environment,
        &kr_protocol::worker::WorkerDescriptor {
            session_id: kr_protocol::ids::SessionId::new(Uuid::from_bytes([1; 16])),
            session_epoch: kr_protocol::ids::SessionEpoch::V1,
            environment_id: host.environment_id(),
            display_number: kr_protocol::session::DisplayNumber::new(1),
            boot_identity: kr_ipc::identity::boot_identity().expect("the boot is readable"),
            process_start_identity: named.clone(),
            protocol_version: kr_protocol::hello::PROTOCOL_VERSION,
            endpoint: host.root().join("no-worker.sock").display().to_string(),
            worker_public_key: kr_protocol::scalars::AuthorisationKey::from_bytes([1; 32]),
            worker_profile: kr_protocol::identity::WorkerProfile::HeadlessUser,
            published_at_ms: kr_protocol::scalars::TimestampMs::new(1),
        },
    )
    .expect("the descriptor is published");
    let unnamed = Sleeper(
        std::process::Command::new("sleep")
            .arg("60")
            .spawn()
            .expect("a process that no descriptor names starts"),
    );
    let unnamed_identity = kr_ipc::identity::process_start_identity(unnamed.0.id())
        .expect("the child's identity is readable");
    let breaking = {
        let environment = host.environment();
        std::thread::spawn(move || {
            let looked = teardown::wait_until_a_worker_is_found_unnamed(
                &environment,
                std::time::Duration::from_secs(60),
            );
            if looked {
                std::fs::set_permissions(
                    environment.descriptors_dir(),
                    std::fs::Permissions::from_mode(0o755),
                )
                .expect("the descriptor directory is opened to others");
            }
            looked
        })
    };
    let asked = teardown::ask_to_close(
        &environment,
        &[
            (named.clone(), "the named worker".to_owned()),
            (unnamed_identity.clone(), "the unnamed worker".to_owned()),
        ],
    );
    assert!(
        breaking
            .join()
            .expect("the thread that breaks the listing did not panic"),
        "the first listing found the unnamed worker, so the directory was made unreadable after it"
    );
    let outcome = asked
        .workers
        .iter()
        .find(|(identity, _)| *identity == named)
        .map(|(_, outcome)| outcome);
    assert!(
        matches!(outcome, Some(teardown::Outcome::Failed(_))),
        "the worker the first listing named was asked and the ask failed at its first step; \
         asked: {} workers, said of the others: {}",
        asked.workers.len(),
        asked.not_asked
    );
    assert!(
        asked
            .workers
            .iter()
            .all(|(identity, _)| *identity != unnamed_identity),
        "the worker no descriptor named was not asked"
    );
    assert!(
        asked.not_asked.contains("could not be listed again"),
        "the failed listing is part of what is said of the others: {}",
        asked.not_asked
    );
}

/// A daemon with real sessions whose configuration document names `suites` (a name, its command,
/// and the output paths it declares), started before anything else is done.
async fn working_host_with_suites(suites: &[(&str, &str, &[&str])]) -> Host {
    working_host_with_suites_after(suites, Clocks::system(), |_| {}).await
}

/// [`working_host_with_suites`], on the clocks the test gives the daemon, with
/// `before_the_daemon_starts` given the environment's state directory after the configuration is
/// written and before the daemon starts.
async fn working_host_with_suites_after(
    suites: &[(&str, &str, &[&str])],
    clocks: Clocks,
    before_the_daemon_starts: impl FnOnce(&Path),
) -> Host {
    working_host_with_suites_in(
        teardown::Tree::create(),
        suites,
        clocks,
        before_the_daemon_starts,
    )
    .await
}

/// [`working_host_with_suites_after`] on a tree the test made, for a suite whose command names a
/// path inside it.
async fn working_host_with_suites_in(
    temp: teardown::Tree,
    suites: &[(&str, &str, &[&str])],
    clocks: Clocks,
    before_the_daemon_starts: impl FnOnce(&Path),
) -> Host {
    let worker = temp.root().join("kr-worker");
    kr_ipc::testing::place_and_start_once(&beside_this_test("kr-worker"), &worker, &["--version"]);
    let mut document = kr_protocol::hostinfo::configuration::ConfigurationDocument::empty();
    document.automation.test_suites = kr_protocol::scalars::Nullable::some(
        suites
            .iter()
            .map(|(name, command, outputs)| {
                (
                    (*name).to_owned(),
                    kr_protocol::hostinfo::configuration::TestSuite {
                        command: (*command).to_owned(),
                        outputs: outputs.iter().map(|path| (*path).to_owned()).collect(),
                    },
                )
            })
            .collect(),
    );
    write_configuration(&temp.environment(), &document);
    let environment = temp.environment();
    std::fs::create_dir_all(environment.state_dir()).expect("the state directory");
    before_the_daemon_starts(environment.state_dir());
    working_host_on_clocks(temp, clocks, |supervisor| supervisor).await
}

/// Captures the workspace into a version, through a workflow run, and returns the version.
async fn captured(
    control: &mut LocalClient,
    host: &Host,
    workspace: WorkspaceId,
    number: u8,
) -> kr_protocol::changeset::VersionRef {
    host.issue(grant_id(number), &[ActionRight::ChangesetCreate]);
    let document = definition(
        workflow_id(number),
        grant_id(number),
        "a capture",
        capture_node(workspace),
    );
    install(control, host, &document).await;
    enable(control, host, &document).await;
    let run: WorkflowRunResult = typed(
        &start(control, host, &document, "evt-capture")
            .await
            .expect("the capture runs"),
    );
    assert_eq!(run.status, WorkflowRunStatus::Completed, "{run:?}");
    match receipts_of(control, &document, run.run_id).await[0]
        .output
        .0
        .clone()
    {
        Some(kr_protocol::automation::NodeOutput::CaptureChangeset { version }) => version,
        other => panic!("a capture names its version, not {other:?}"),
    }
}

/// Runs a `run_tests` node for `suite` against `version`, and answers the run, its node and the
/// version as the daemon reads it afterwards.
async fn tests_run(
    control: &mut LocalClient,
    host: &Host,
    number: u8,
    suite: &str,
    version: kr_protocol::changeset::VersionRef,
) -> (
    WorkflowRunResult,
    kr_protocol::automation::NodeReceiptSummary,
    kr_protocol::changeset::ChangesetReadResult,
) {
    tests_run_within(control, host, number, suite, version, None).await
}

/// [`tests_run`] with the deadlines the definition names, where it names any.
async fn tests_run_within(
    control: &mut LocalClient,
    host: &Host,
    number: u8,
    suite: &str,
    version: kr_protocol::changeset::VersionRef,
    deadlines: Option<WorkflowDeadlines>,
) -> (
    WorkflowRunResult,
    kr_protocol::automation::NodeReceiptSummary,
    kr_protocol::changeset::ChangesetReadResult,
) {
    let document = tests_definition(control, host, number, suite, version, deadlines).await;
    let run: WorkflowRunResult = typed(
        &start(control, host, &document, "evt-tests")
            .await
            .expect("the run is admitted"),
    );
    tests_run_settled(control, host, &document, run, version).await
}

/// The definition of a `run_tests` node for `suite` against `version`, installed and enabled, with
/// the deadlines it names where it names any.
async fn tests_definition(
    control: &mut LocalClient,
    host: &Host,
    number: u8,
    suite: &str,
    version: kr_protocol::changeset::VersionRef,
    deadlines: Option<WorkflowDeadlines>,
) -> WorkflowDefinition {
    host.issue(grant_id(number), &COMMAND_RIGHTS);
    let mut document = definition(
        workflow_id(number),
        grant_id(number),
        "tests",
        WorkflowNode {
            node_id: "tests".to_owned(),
            action_kind: WorkflowActionKind::RunTests,
            action_params: serde_json::to_string(&kr_protocol::automation::RunTestsParams {
                suite: suite.to_owned(),
                version,
            })
            .expect("a test node's typed parameters"),
            declared_environment: Nullable::some(host.environment_id),
        },
    );
    if let Some(deadlines) = deadlines {
        document.deadlines = deadlines;
    }
    install(control, host, &document).await;
    enable(control, host, &document).await;
    document
}

/// What a run of [`tests_definition`] came to, once what the tests owned has been released: the run,
/// its node and the version as the daemon reads it afterwards.
async fn tests_run_settled(
    control: &mut LocalClient,
    host: &Host,
    document: &WorkflowDefinition,
    run: WorkflowRunResult,
    version: kr_protocol::changeset::VersionRef,
) -> (
    WorkflowRunResult,
    kr_protocol::automation::NodeReceiptSummary,
    kr_protocol::changeset::ChangesetReadResult,
) {
    let receipt = receipts_of(control, document, run.run_id).await.remove(0);
    until("what the tests owned to be released", || {
        owed_rows(host) == 0
    })
    .await;
    (run, receipt, version_as_read(control, version).await)
}

/// What the daemon recorded of a suite's run, for the message of an assertion about the run or its
/// node. A node's summary says "unknown" and not why; the reason is in the result's attestation and
/// in the evidence line, so a run that paused because the host could not establish what was tested
/// (a file-event watcher that did not report the host's own change, for one) says so in the failure.
fn the_suite_said(read: &kr_protocol::changeset::ChangesetReadResult) -> String {
    let results: Vec<String> = read
        .results
        .iter()
        .map(|result| format!("{:?}: {}", result.tested_source, result.attestation))
        .collect();
    let evidence: Vec<&str> = read
        .evidence
        .iter()
        .map(|evidence| evidence.detail.as_str())
        .collect();
    format!("what the daemon recorded of the suite: results {results:?}, evidence {evidence:?}")
}

/// A version as `changeset.read` answers for it: its results and the evidence against it.
async fn version_as_read(
    control: &mut LocalClient,
    version: kr_protocol::changeset::VersionRef,
) -> kr_protocol::changeset::ChangesetReadResult {
    typed(
        &control
            .request(
                Method::ChangesetRead,
                &kr_protocol::changeset::ChangesetReadParams {
                    change_set_id: version.change_set_id,
                    version: Nullable::some(version.version),
                },
            )
            .await
            .expect("the call reaches the daemon")
            .expect("changeset.read succeeds"),
    )
}

/// KR-REQ-25.20 and KR-REQ-25.14: a suite that passes against a version succeeds, and the host
/// records what it observed: the session the suite ran in, its exit status, and that the copy it
/// ran in still held exactly the version. The edit a person makes in the main workspace after the
/// capture changes neither the version nor its copy, and a capture after it is a later version; the
/// evidence stays against the earlier one. The copy is released once the session has closed.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_suite_that_passes_against_a_version_is_recorded_as_the_host_observed_it() {
    let host = working_host_with_suites(&[(
        "passes",
        "grep -q 'changed after the commit' README.md",
        &[],
    )])
    .await;
    let mut control = client(&host).await;
    let workspace = adopted_workspace(&mut control, host.environment_id, host.work()).await;
    let version = captured(&mut control, &host, workspace, 60).await;

    // The person goes on working: the copy the suite runs in is the version, not the tree.
    std::fs::write(
        host.work().join("source/README.md"),
        "edited after the capture\n",
    )
    .expect("an edit in the main workspace");

    let (run, receipt, read) = tests_run(&mut control, &host, 61, "passes", version).await;
    assert_eq!(
        run.status,
        WorkflowRunStatus::Completed,
        "{run:?}: {}",
        the_suite_said(&read)
    );
    assert_eq!(
        receipt.status,
        NodeStatus::Success,
        "{receipt:?}: {}",
        the_suite_said(&read)
    );
    assert_eq!(
        receipt.output.0,
        Some(kr_protocol::automation::NodeOutput::RunTests {
            suite: "passes".to_owned(),
            version,
        })
    );
    assert_eq!(read.results.len(), 1, "{read:?}");
    let result = &read.results[0];
    assert_eq!(result.tested_source, TestedSource::UnmodifiedVersion);
    assert_eq!(result.tested_version.0, Some(version));
    assert_eq!(result.receipt.exit_status.0, Some(U64::new(0)));
    assert!(
        result.receipt.detail.contains(&run.run_id.to_string())
            && result.receipt.detail.contains("session"),
        "the result names the session, the run and the node it was observed in: {result:?}"
    );
    let command = "grep -q 'changed after the commit' README.md";
    assert!(
        result.profile.contains(&kr_changeset::objects::hex_of(
            kr_changeset::objects::digest_of(command.as_bytes())
        )),
        "the result names the command that ran by its digest: {}",
        result.profile
    );
    assert!(
        !result.profile.contains("grep"),
        "and never by its text: {}",
        result.profile
    );
    assert!(
        read.evidence.iter().any(|evidence| evidence.kind
            == kr_protocol::changeset::EvidenceKind::TestResult
            && evidence.detail.contains("exited with status 0")),
        "{:?}",
        read.evidence
    );
    assert!(
        read.materialisations
            .iter()
            .all(|copy| copy.released_at_ms.0.is_some()),
        "the copy was released: {:?}",
        read.materialisations
    );

    // The edit is a later version, and the evidence stays against the version the suite ran on.
    host.issue(grant_id(62), &[ActionRight::ChangesetCreate]);
    let later = definition(
        workflow_id(62),
        grant_id(62),
        "a later capture",
        capture_node(workspace),
    );
    install(&mut control, &host, &later).await;
    enable(&mut control, &host, &later).await;
    let run: WorkflowRunResult = typed(
        &start(&mut control, &host, &later, "evt-later")
            .await
            .expect("the later capture runs"),
    );
    let Some(kr_protocol::automation::NodeOutput::CaptureChangeset { version: second }) =
        receipts_of(&mut control, &later, run.run_id).await[0]
            .output
            .0
            .clone()
    else {
        panic!("the later capture names its version");
    };
    assert_ne!(
        second, version,
        "an edit after the capture makes a later version"
    );
    assert!(
        version_as_read(&mut control, second)
            .await
            .evidence
            .iter()
            .all(|evidence| evidence.kind != kr_protocol::changeset::EvidenceKind::TestResult),
        "the tests are evidence about the version they ran on and not the later one"
    );
    host.clients.abort();
}

/// KR-REQ-25.20: a suite that fails is a failed node with its status, and the host records the
/// status it observed. A caller's word that tests passed is nowhere in the path. A suite the
/// configuration does not name fails the node before anything is made.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_suite_that_fails_is_recorded_with_the_status_the_host_observed() {
    let host =
        working_host_with_suites(&[("fails", "exit 3", &[]), ("killed", "kill -KILL $$", &[])])
            .await;
    let mut control = client(&host).await;
    let workspace = adopted_workspace(&mut control, host.environment_id, host.work()).await;
    let version = captured(&mut control, &host, workspace, 63).await;

    let (run, receipt, read) = tests_run(&mut control, &host, 64, "fails", version).await;
    assert_eq!(
        run.status,
        WorkflowRunStatus::Failed,
        "{run:?}: {}",
        the_suite_said(&read)
    );
    assert_eq!(
        receipt.status,
        NodeStatus::Failed,
        "{receipt:?}: {}",
        the_suite_said(&read)
    );
    assert_eq!(read.results.len(), 1, "{read:?}");
    assert_eq!(read.results[0].receipt.exit_status.0, Some(U64::new(3)));
    assert!(
        read.evidence.iter().any(|evidence| evidence.kind
            == kr_protocol::changeset::EvidenceKind::TestResult
            && evidence.detail.contains("exited with status 3")
            && !evidence.detail.contains("passed")),
        "{:?}",
        read.evidence
    );

    // A suite a signal ended is a failed node, whatever the copy holds, and the result says that
    // something stopped it and that it had no status.
    let (run, receipt, read) = tests_run(&mut control, &host, 69, "killed", version).await;
    assert_eq!(
        run.status,
        WorkflowRunStatus::Failed,
        "{run:?}: {}",
        the_suite_said(&read)
    );
    assert_eq!(
        receipt.status,
        NodeStatus::Failed,
        "{receipt:?}: {}",
        the_suite_said(&read)
    );
    let killed = read
        .results
        .iter()
        .find(|result| result.command == "killed")
        .expect("the signal is recorded as the host observed it");
    assert!(killed.receipt.stopped && killed.receipt.exit_status.0.is_none());
    assert!(
        read.evidence
            .iter()
            .any(|evidence| evidence.detail.contains("was ended by signal")),
        "{:?}",
        read.evidence
    );

    let sessions_before = all_sessions(&mut control).await.len();
    let (run, receipt, read) = tests_run(&mut control, &host, 65, "no-such-suite", version).await;
    assert_eq!(
        run.status,
        WorkflowRunStatus::Failed,
        "{run:?}: {}",
        the_suite_said(&read)
    );
    assert_eq!(
        receipt.status,
        NodeStatus::Failed,
        "{receipt:?}: {}",
        the_suite_said(&read)
    );
    assert_eq!(read.results.len(), 2, "no further result: {read:?}");
    assert_eq!(
        all_sessions(&mut control).await.len(),
        sessions_before,
        "a suite the configuration does not name makes no session"
    );
    host.clients.abort();
}

/// KR-REQ-25.20 and KR-REQ-25.19: a suite that outlives the node's wait is asked to stop and its
/// session is closed, and a suite that was stopped has no result to record: nothing is recorded
/// against the version, the node is cancelled, and the copy it ran in is released.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_suite_that_outlives_its_wait_is_stopped_and_records_no_result() {
    const WAIT_MS: u64 = 300_000;
    // The clock the engine reads is the machine's until the case moves it: the node's wait ends
    // once the suite's session is running, and not when the machine has run for as long as the
    // wait, however long it took to start the session.
    let moved = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let host = working_host_with_suites_after(
        &[("long", "sleep 120", &[])],
        Clocks {
            wall: WallClock::from_fn({
                let moved = Arc::clone(&moved);
                move || kr_ipc::now_ms().get() + moved.load(std::sync::atomic::Ordering::SeqCst)
            }),
            ..Clocks::system()
        },
        |_| {},
    )
    .await;
    let mut control = client(&host).await;
    let workspace = adopted_workspace(&mut control, host.environment_id, host.work()).await;
    let version = captured(&mut control, &host, workspace, 70).await;

    let document = tests_definition(
        &mut control,
        &host,
        71,
        "long",
        version,
        Some(WorkflowDeadlines {
            run_deadline_ms: U64::new(2 * WAIT_MS),
            action_wait_ms: U64::new(WAIT_MS),
        }),
    )
    .await;
    let running = run_from_another_task(&host, &document, "evt-tests");
    // The suite has started once its session has a root process and has not closed: a session is
    // listed from its reservation, before its worker has claimed it, and a node asked to stop then
    // makes none. The harness allows a worker's launch as long as `MANAGER_HUNG_AFTER`, and the
    // worker then reports itself.
    let started = std::time::Instant::now();
    loop {
        let sessions = all_sessions(&mut control).await;
        if sessions
            .iter()
            .any(|session| session.closure.0.is_none() && session.root_process.0.is_some())
        {
            break;
        }
        assert!(
            started.elapsed() < MANAGER_HUNG_AFTER + LIVENESS,
            "waited {} s for the suite's session to start: {sessions:?}",
            (MANAGER_HUNG_AFTER + LIVENESS).as_secs()
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    moved.store(WAIT_MS + 1, std::sync::atomic::Ordering::SeqCst);
    let run: WorkflowRunResult = typed(
        &running
            .await
            .expect("the run answers")
            .expect("the run is answered"),
    );
    let (_, receipt, read) = tests_run_settled(&mut control, &host, &document, run, version).await;
    assert_eq!(
        receipt.status,
        NodeStatus::Cancelled,
        "{receipt:?}: {}",
        the_suite_said(&read)
    );
    // The suite had started: its session was closed because its node was asked to stop.
    let sessions = all_sessions(&mut control).await;
    assert_eq!(sessions.len(), 1, "{sessions:?}");
    let closed = closed_session(&mut control, sessions[0].session_id).await;
    assert_eq!(
        closed.closure.0.expect("closed").reason,
        kr_protocol::session::ClosureReason::CloseRequested
    );
    assert!(
        read.results.is_empty(),
        "a suite that was stopped attests nothing: {read:?}"
    );
    assert!(
        read.evidence
            .iter()
            .all(|evidence| evidence.kind != kr_protocol::changeset::EvidenceKind::TestResult),
        "{:?}",
        read.evidence
    );
    assert!(
        read.materialisations
            .iter()
            .all(|copy| copy.released_at_ms.0.is_some()),
        "the copy was released: {:?}",
        read.materialisations
    );
    host.clients.abort();
}

/// KR-REQ-25.20: a suite that writes where it declares output attests the version it ran on, with
/// the output as a reference; one that writes anywhere else has changed the source, so its pass
/// attests nothing and the node is left unknown with the version the copy held recorded beside it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_suite_that_writes_only_its_declared_output_still_attests_the_version() {
    let host = working_host_with_suites(&[
        (
            "builds",
            "mkdir -p build/out && echo built > build/out/artefact",
            &["build/out"],
        ),
        (
            "strays",
            "mkdir -p build/out && echo built > build/out/artefact && echo stray > stray.txt",
            &["build/out"],
        ),
    ])
    .await;
    let mut control = client(&host).await;
    let workspace = adopted_workspace(&mut control, host.environment_id, host.work()).await;
    let version = captured(&mut control, &host, workspace, 66).await;

    let (run, receipt, read) = tests_run(&mut control, &host, 67, "builds", version).await;
    assert_eq!(
        run.status,
        WorkflowRunStatus::Completed,
        "{run:?}: {}",
        the_suite_said(&read)
    );
    assert_eq!(
        receipt.status,
        NodeStatus::Success,
        "{receipt:?}: {}",
        the_suite_said(&read)
    );
    assert_eq!(
        read.results[0].tested_source,
        TestedSource::UnmodifiedVersion
    );
    assert!(
        read.results[0]
            .outputs
            .iter()
            .any(|output| output.label == "build/out" && output.kind == "directory listing"),
        "{:?}",
        read.results[0].outputs
    );

    let (_, receipt, read) = tests_run(&mut control, &host, 68, "strays", version).await;
    assert_eq!(
        receipt.status,
        NodeStatus::Unknown,
        "{receipt:?}: {}",
        the_suite_said(&read)
    );
    let result = read
        .results
        .iter()
        .find(|result| result.tested_source == TestedSource::Indeterminate)
        .expect("the second run is recorded as indeterminate");
    assert!(result.derived_output_version.0.is_some());
    assert_eq!(result.tested_version.0, None, "it attests no version");
    host.clients.abort();
}

/// The command of the suite that shows its shell's environment: it writes its home and its search
/// path, one to a line, to the file `written`, whose path is quoted for the shell that reads it.
#[cfg(unix)]
fn the_command_that_writes_its_environment_to(written: &Path) -> String {
    format!(
        "printf '%s\\n%s\\n' \"$HOME\" \"$PATH\" > {}",
        kr_worker::testing::shell_quoted(written)
    )
}

/// The command of a node that makes a file, run with a folder whose name holds a quote and a space,
/// makes the file where it was told to: it reads the path as one word.
#[cfg(unix)]
#[test]
fn the_command_that_touches_a_marker_reads_a_path_with_a_quote_and_a_space() {
    let temp = teardown::Tree::create();
    let folder = temp.root().join("it's a folder");
    std::fs::create_dir(&folder).expect("a folder whose name holds a quote and a space");
    let marker = folder.join("a command ran");
    let output = std::process::Command::new("/bin/sh")
        .args(["-c", &the_command_that_touches(&marker)])
        .env("PATH", "/usr/bin:/bin")
        .output()
        .expect("a shell");
    assert!(output.status.success(), "{output:?}");
    assert!(marker.is_file(), "the command made the marker: {output:?}");
}

/// The text of a startup file that appends the name it was read as and the home it was read under
/// to the file `record`, whose path is quoted for the shell that reads it.
#[cfg(unix)]
fn the_startup_file_that_records_into(name: &str, record: &Path) -> String {
    format!(
        "echo \"{name} $HOME\" >> {}\n",
        kr_worker::testing::shell_quoted(record)
    )
}

/// The shell texts of the two cases that follow, run with a folder whose name holds a quote and a
/// space, write where they were told to: each reads the path as one word.
#[cfg(unix)]
#[test]
fn the_shell_texts_of_the_environment_cases_read_a_path_with_a_quote_and_a_space() {
    let temp = teardown::Tree::create();
    let folder = temp.root().join("it's a folder");
    std::fs::create_dir(&folder).expect("a folder whose name holds a quote and a space");
    let shell = |text: &str| {
        let output = std::process::Command::new("/bin/sh")
            .args(["-c", text])
            .env("HOME", "/home with a space")
            .env("PATH", "/usr/bin:/bin")
            .output()
            .expect("a shell");
        assert!(output.status.success(), "{text}: {output:?}");
    };

    let written = folder.join("shell environment");
    shell(&the_command_that_writes_its_environment_to(&written));
    assert_eq!(
        std::fs::read_to_string(&written).expect("the command wrote its environment"),
        "/home with a space\n/usr/bin:/bin\n"
    );

    let record = folder.join("startup read.log");
    let startup = folder.join("startup file");
    std::fs::write(
        &startup,
        the_startup_file_that_records_into(".profile", &record),
    )
    .expect("a startup file");
    shell(&format!(". {}", kr_worker::testing::shell_quoted(&startup)));
    assert_eq!(
        std::fs::read_to_string(&record).expect("the startup file recorded its read"),
        ".profile /home with a space\n"
    );
}

/// A suite's command runs in a shell that the worker starts with `-c`: not as a login shell and not
/// as an interactive one, so it reads no startup file. What it shows is that the environment the
/// daemon gives a session reaches the command: its home is one the case made inside its own tree,
/// and its search path names no folder of the person's home. The login shell that reads startup
/// files is the one of a session made by a create-session node, which
/// `a_login_shell_of_a_workflows_session_reads_the_startup_files_of_the_cases_own_tree` observes.
///
/// The suite writes what its shell has beside the case's tree, because a declared output of a
/// suite is kept as a digest and a length and cannot be read back.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_suites_shell_has_a_home_inside_the_cases_own_tree() {
    let temp = teardown::Tree::create();
    let root = temp.root().to_path_buf();
    let written = root.join("shell-environment");
    let command = the_command_that_writes_its_environment_to(&written);
    let host = working_host_with_suites_in(
        temp,
        &[("environment", command.as_str(), &[])],
        Clocks::system(),
        |_| (),
    )
    .await;
    let mut control = client(&host).await;
    let workspace = adopted_workspace(&mut control, host.environment_id, host.work()).await;
    let version = captured(&mut control, &host, workspace, 66).await;

    let (run, receipt, _) = tests_run(&mut control, &host, 67, "environment", version).await;
    assert_eq!(run.status, WorkflowRunStatus::Completed, "{run:?}");
    assert_eq!(receipt.status, NodeStatus::Success, "{receipt:?}");
    let text = std::fs::read_to_string(&written)
        .unwrap_or_else(|error| panic!("the suite's shell wrote nothing: {error}"));
    let mut lines = text.lines();
    let home = Path::new(lines.next().expect("the home line"));
    let search_path = lines.next().expect("the search path line");
    assert!(
        home.starts_with(&root),
        "the shell's home {} is not inside the case's tree {}",
        home.display(),
        root.display()
    );
    // What the system adds to a login shell's search path is its own; the person's profile is what
    // would put a folder of the account's home or of a removable volume on it.
    let account_home = kr_ipc::paths::passwd_entry()
        .and_then(|entry| entry.home)
        .filter(|home| home != "/");
    for folder in search_path.split(':') {
        assert!(
            !Path::new(folder).starts_with("/Volumes")
                && account_home
                    .as_deref()
                    .is_none_or(|home| !Path::new(folder).starts_with(home)),
            "the shell's search path holds {folder}, which the person's profile may have put \
             there: {search_path}"
        );
    }
    host.clients.abort();
}

/// The startup files of the shells an account may have, each of which appends the name it was
/// read as and the home it was read under to the case's record. `.bashrc` is here because a native
/// shell on Linux is interactive and not a login shell, and an interactive bash reads that file.
const STARTUP_RECORDERS: [&str; 8] = [
    ".zshenv",
    ".zprofile",
    ".zshrc",
    ".zlogin",
    ".profile",
    ".bash_profile",
    ".bashrc",
    ".config/fish/config.fish",
];

/// A create-session node that names no shell gets the account's own shell, and a node that asks for
/// the login startup gets it started as a login shell on every platform, which reads the startup
/// files of the home the daemon gives the session. The case puts a recorder in every startup file
/// of that home, inside its own tree, and asserts that the shell read one there and that its home
/// is inside the tree: a shell given the person's home would read the person's files and these
/// would stay unread. It asks for the login startup because a host's default one may be the
/// interactive startup of a plain `sh`, which reads none of these files.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_login_shell_of_a_workflows_session_reads_the_startup_files_of_the_cases_own_tree() {
    let host = working_host().await;
    let root = host.tree().to_path_buf();
    let home = StartedEnvironment::within(&root).home().to_path_buf();
    let record = home.join("startup-read.log");
    for name in STARTUP_RECORDERS {
        let file = home.join(name);
        std::fs::create_dir_all(file.parent().expect("a folder")).expect("a folder in the tree");
        std::fs::write(&file, the_startup_file_that_records_into(name, &record))
            .expect("a recorder in the tree");
    }
    let mut control = client(&host).await;
    host.issue(grant_id(190), &[ActionRight::SessionCreate]);
    let document = definition(
        workflow_id(190),
        grant_id(190),
        "a login shell",
        create_session_node_with(
            &host,
            None,
            kr_protocol::session::LaunchProfile {
                startup: kr_protocol::session::ShellStartup::Login,
                ..kr_protocol::session::LaunchProfile::default()
            },
        ),
    );
    install(&mut control, &host, &document).await;
    enable(&mut control, &host, &document).await;
    let run: WorkflowRunResult = typed(
        &start(&mut control, &host, &document, "evt-190")
            .await
            .expect("the run is admitted"),
    );
    assert_eq!(run.status, WorkflowRunStatus::Completed, "{run:?}");

    // The shell reads its startup files a moment after the session exists: wait for the first
    // record, which is a condition and not a delay.
    let waited = std::time::Instant::now();
    let read = loop {
        match std::fs::read_to_string(&record) {
            Ok(text) if text.contains('\n') => break text,
            _ if waited.elapsed() > std::time::Duration::from_secs(60) => {
                panic!(
                    "the session's shell read no startup file of {} in 60 s: it was given \
                     another home, or the account's shell reads none of {STARTUP_RECORDERS:?}",
                    home.display()
                )
            }
            _ => tokio::time::sleep(std::time::Duration::from_millis(100)).await,
        }
    };
    for line in read.lines() {
        let (name, seen_home) = line.split_once(' ').expect("a recorded line");
        assert!(
            STARTUP_RECORDERS.contains(&name),
            "a startup file this case did not write was read: {line}"
        );
        assert!(
            Path::new(seen_home).starts_with(&root),
            "the shell's home {seen_home} is not inside the case's tree {}",
            root.display()
        );
    }
    host.clients.abort();
}

/// KR-REQ-14.34: a result is bound to the run it describes. A suite that changes a tested path and
/// restores it, bytes and modification time, before it ends leaves a copy that reads as the
/// version, and its result attests nothing: the node is left unknown and no version is named. A
/// suite that makes a file and removes it again is a write too, beside a declared output as
/// elsewhere. The controls are a suite that only reads the copy and a suite that writes only its
/// declared output, which attest the version.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_suite_that_changes_a_tested_path_and_restores_it_attests_nothing() {
    let host = working_host_with_suites(&[
        ("reads", "grep -q . README.md", &[]),
        (
            "restores",
            r#"d=$(mktemp -d) && cp -p README.md "$d/ref" && echo changed > README.md && cat "$d/ref" > README.md && touch -r "$d/ref" README.md && rm -r "$d""#,
            &[],
        ),
        ("makes-and-removes", "echo x > stray.py && rm stray.py", &[]),
        ("builds", "mkdir out && echo built > out/artefact", &["out"]),
        (
            "scratches-beside-its-output",
            "mkdir out && echo built > out/artefact && echo x > conftest.py && rm conftest.py",
            &["out"],
        ),
    ])
    .await;
    let mut control = client(&host).await;
    let workspace = adopted_workspace(&mut control, host.environment_id, host.work()).await;
    let version = captured(&mut control, &host, workspace, 80).await;

    let (run, receipt, read) = tests_run(&mut control, &host, 81, "reads", version).await;
    assert_eq!(
        run.status,
        WorkflowRunStatus::Completed,
        "{run:?}: {}",
        the_suite_said(&read)
    );
    assert_eq!(
        receipt.status,
        NodeStatus::Success,
        "{receipt:?}: {}",
        the_suite_said(&read)
    );
    let result = read
        .results
        .iter()
        .find(|result| result.command == "reads")
        .expect("the suite's result is recorded");
    assert_eq!(result.tested_source, TestedSource::UnmodifiedVersion);
    assert_eq!(result.tested_version.0, Some(version));

    // A suite that writes only where it declares output is attested, and one that makes a file
    // beside that output and removes it again, at the copy's root where the output is, is not.
    let (_, receipt, read) = tests_run(&mut control, &host, 84, "builds", version).await;
    assert_eq!(
        receipt.status,
        NodeStatus::Success,
        "{receipt:?}: {}",
        the_suite_said(&read)
    );
    let result = read
        .results
        .iter()
        .find(|result| result.command == "builds")
        .expect("the suite's result is recorded");
    assert_eq!(result.tested_source, TestedSource::UnmodifiedVersion);

    // Each of the three is judged on its own, and every one that is attested is named, so that a
    // build with no binding shows all three failing and not only the first.
    let mut attested = Vec::new();
    for (number, suite) in [
        (82, "restores"),
        (83, "makes-and-removes"),
        (85, "scratches-beside-its-output"),
    ] {
        let (_, receipt, read) = tests_run(&mut control, &host, number, suite, version).await;
        let result = read
            .results
            .iter()
            .find(|result| result.command == suite)
            .expect("the suite's result is recorded");
        assert_eq!(
            result.receipt.exit_status.0,
            Some(U64::new(0)),
            "{suite} passed, and what it passed against is what is not established"
        );
        if receipt.status != NodeStatus::Unknown
            || result.tested_source != TestedSource::Indeterminate
            || result.tested_version.0.is_some()
        {
            attested.push(format!("{suite}: {receipt:?} {result:?}"));
        }
    }
    assert!(
        attested.is_empty(),
        "a suite that wrote in its copy attested the version: {attested:#?}"
    );
    host.clients.abort();
}

/// KR-REQ-25.14 and KR-REQ-24.10: a command that is running when the daemon stops is
/// not forgotten. The node it belonged to settles unknown, nothing runs it again, and the new
/// daemon's sweep finds what the dispatch wrote down, closes the session, removes the directory the
/// command ran in and releases the row, without waiting for the run to end. A `create_session`
/// node's session, which no sweep owns, is there after the restart as it was before it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_command_a_stopped_daemon_left_running_is_closed_and_released_by_the_next_one() {
    let (host, apart) = working_host_apart().await;
    let mut control = client(&host).await;
    host.issue(grant_id(26), &COMMAND_RIGHTS);
    host.issue(grant_id(27), &[ActionRight::SessionCreate]);

    // A session a node created and left running.
    let created = definition(
        workflow_id(27),
        grant_id(27),
        "a session",
        create_session_node(&host, None),
    );
    install(&mut control, &host, &created).await;
    enable(&mut control, &host, &created).await;
    let made: WorkflowRunResult = typed(
        &start(&mut control, &host, &created, "evt-session")
            .await
            .expect("the run is admitted"),
    );
    let Some(kr_protocol::automation::NodeOutput::CreateSession { session_id: kept }) =
        receipts_of(&mut control, &created, made.run_id).await[0]
            .output
            .0
            .clone()
    else {
        panic!("the node names its session");
    };

    // A command that runs far longer than this test.
    let long = definition(
        workflow_id(26),
        grant_id(26),
        "a long command",
        command_node(&host, "long", "sleep 600"),
    );
    install(&mut control, &host, &long).await;
    enable(&mut control, &host, &long).await;
    let running = run_from_another_task(&host, &long, "evt-long");
    let command_session = {
        let until = std::time::Instant::now() + std::time::Duration::from_secs(30);
        loop {
            let live = all_sessions(&mut control).await;
            if let Some(session) = live.into_iter().find(|session| {
                session.root == Some(kr_protocol::session::SessionRoot::Command)
                    && session.closure.0.is_none()
            }) {
                break session.session_id;
            }
            assert!(std::time::Instant::now() < until, "the command's session");
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    };
    assert_eq!(owed_rows(&host), 1, "the dispatch wrote down what it owns");
    // The dispatch wrote down its session's worker. A dispatch that ended before it had is the
    // same row without the worker, and the next daemon's sweep takes the worker from the registry,
    // which keeps the process the launcher started.
    let ledger = ledger_reader(&host);
    let worker_of_the_row = || -> Option<String> {
        ledger
            .query_row("SELECT worker_process FROM owned", [], |row| row.get(0))
            .expect("reads the row")
    };
    until("the dispatch to write its session's worker down", || {
        worker_of_the_row().is_some()
    })
    .await;
    let boot: Option<String> = ledger
        .query_row("SELECT boot FROM owned", [], |row| row.get(0))
        .expect("reads the row");
    assert!(
        boot.is_some(),
        "the dispatch wrote the boot it began in down"
    );
    ledger
        .execute("UPDATE owned SET worker_process = NULL", [])
        .expect("the row loses its worker");
    drop(control);

    let host = restarted(host, apart).await;
    running.abort();
    let mut control = client(&host).await;
    let closed = closed_session(&mut control, command_session).await;
    assert_eq!(
        closed.closure.0.expect("closed").reason,
        kr_protocol::session::ClosureReason::CloseRequested,
        "the sweep of the next daemon closed it"
    );
    until("the sweep to release what the command owned", || {
        owed_rows(&host) == 0
    })
    .await;
    assert!(
        worker_of_the_row().is_some(),
        "the sweep took the worker from the registry before it released the row"
    );
    let scratch = host
        ._temp
        .environment()
        .state_dir()
        .join("workflow-scratch");
    assert!(
        std::fs::read_dir(&scratch).map_or(true, |mut entries| entries.next().is_none()),
        "the directory the command ran in is gone"
    );
    let sessions = all_sessions(&mut control).await;
    let still = sessions
        .iter()
        .find(|session| session.session_id == kept)
        .expect("the created session is listed");
    assert!(
        still.closure.0.is_none(),
        "a session a create_session node made is not any sweep's to close: {still:?}"
    );
    host.clients.abort();
}

/// How long a grant that ends has left when the worker's claim reads it, in the case below.
const GRANT_LEFT_MS: u64 = 100;

/// KR-REQ-19.04 and KR-REQ-25.14: a session a workflow starts is held to its grant's own end where
/// its process is created, whatever the node's wait still allows. The grant ends while the worker's
/// rendezvous is held after its claim, which the grant still stood at, and the worker, going on,
/// creates no process: a command leaves no mark, a shell a `create_session` node names starts none,
/// and the reservation fails. The control is a grant with no end, whose command starts through the
/// same hold.
///
/// The daemon's clocks stand still, the wall clock an hour ahead of the machine's so that no
/// reading a worker takes from the machine's clock is later than it. A grant that ends has a tenth
/// of a second left at every reading, the claim's included, however long the machine takes to get
/// there. The moment the worker is given to start by is that time on the machine's boot clock,
/// which the worker reads as well, and the daemon's clocks never reach it: the case lets the worker
/// go on once the boot clock has passed that moment, so only the worker's own check can refuse the
/// start.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_session_does_not_start_after_its_grants_end_though_its_wait_has_time_left() {
    let wall = kr_ipc::now_ms().get() + 60 * 60_000;
    let host = working_host_through_on(
        Clocks {
            continuous: Arc::new(kr_transport::clock::ManualClock::new()),
            wall: WallClock::from_fn(move || wall),
        },
        |supervisor| supervisor,
    )
    .await;
    let mut control = client(&host).await;
    let local = kr_protocol::ids::DeviceId::new(host.environment_id.get());
    for (number, ends, shell) in [(50_u8, true, false), (51, false, false), (55, true, true)] {
        issue_grant(
            &host,
            grant_id(number),
            local,
            &COMMAND_RIGHTS,
            if ends {
                GrantExpiry::At {
                    expires_at_ms: kr_protocol::scalars::TimestampMs::new(wall + GRANT_LEFT_MS),
                }
            } else {
                GrantExpiry::Never
            },
        );
        let marker = host.work().join(format!("a-command-ran-{number}"));
        let node = if shell {
            create_session_node(&host, Some("/bin/sh"))
        } else {
            command_node(&host, "command", &the_command_that_touches(&marker))
        };
        let mut document = definition(workflow_id(number), grant_id(number), "a node", node);
        document.deadlines = WorkflowDeadlines {
            run_deadline_ms: U64::new(600_000),
            action_wait_ms: U64::new(300_000),
        };
        install(&mut control, &host, &document).await;
        enable(&mut control, &host, &document).await;

        let (claimed, resume) = host.controller.pause_rendezvous_after_claim();
        let running = run_from_another_task(&host, &document, "evt-grant-end");
        tokio::time::timeout(std::time::Duration::from_secs(60), claimed)
            .await
            .expect("the worker claimed its launch")
            .expect("the worker's claim was committed");
        if ends {
            // The claim read the boot clock before this reading, so the moment the worker was
            // given is no later than this reading and the time the grant had left.
            let claimed_at = kr_ipc::clock::boot_elapsed_ms();
            until(
                "the machine's boot clock to pass the moment the worker was given",
                || kr_ipc::clock::boot_elapsed_ms() > claimed_at + GRANT_LEFT_MS,
            )
            .await;
        }
        resume.send(()).expect("the rendezvous goes on");
        let _ = running.await;

        if ends {
            until("the refused start to have failed its reservation", || {
                reservation_phases(&host, grant_id(number)) == ["failed"]
            })
            .await;
            let settled = node_statuses(&host);
            assert_eq!(
                settled.last().map(String::as_str),
                Some(NodeStatus::Paused.as_str()),
                "the worker's refusal to start pauses the node: {settled:?}"
            );
            assert!(
                !marker.exists(),
                "no process was created after the grant's end"
            );
            assert!(
                all_sessions(&mut control)
                    .await
                    .iter()
                    .all(|session| session.closure.0.is_some()),
                "no session is live"
            );
        } else {
            let sessions = all_sessions(&mut control).await;
            let session = sessions
                .iter()
                .max_by_key(|session| session.display_number.get())
                .expect("the command's session");
            let closed = closed_session(&mut control, session.session_id).await;
            assert_eq!(
                closed.closure.0.expect("closed").reason,
                kr_protocol::session::ClosureReason::RootExit
            );
            assert!(marker.exists(), "a grant with no end let the command run");
        }
    }
    until("what each dispatch owned to be released", || {
        owed_rows(&host) == 0
    })
    .await;
    host.clients.abort();
}

/// A run is cancelled while a node's launch waits at the supervisor's door, after the launch
/// transition admitted it. The worker starts, connects and is refused its claim: the node's session
/// is never made, the reservation fails, and what it would have started never starts.
async fn a_run_cancelled_at_the_door_starts_nothing(
    number: u8,
    rights: &[ActionRight],
    node: impl FnOnce(&Host, &Path) -> WorkflowNode,
) {
    let door = Door::shut();
    let host = door.host().await;
    let mut control = client(&host).await;
    let marker = host.work().join("a-command-ran");
    host.issue(grant_id(number), rights);
    let document = definition(
        workflow_id(number),
        grant_id(number),
        "a node",
        node(&host, &marker),
    );
    install(&mut control, &host, &document).await;
    enable(&mut control, &host, &document).await;

    let running = run_from_another_task(&host, &document, "evt-cancelled-at-the-door");
    door.until_a_launch_arrives().await;
    host.controller
        .automation()
        .journal()
        .cancel_run(
            only_run(&host),
            "run cancelled by request",
            kr_ipc::now_ms().get(),
        )
        .expect("the run is cancelled");
    let answered: WorkflowRunResult = typed(
        &running
            .await
            .expect("the run answers")
            .expect("the cancelled run is answered"),
    );
    assert_eq!(
        answered.status,
        WorkflowRunStatus::Cancelled,
        "{answered:?}"
    );
    door.let_through();

    until("the refused claim to have failed the reservation", || {
        reservation_phases(&host, grant_id(number)) == ["failed"]
    })
    .await;
    assert!(!marker.exists(), "the command never ran");
    assert!(
        all_sessions(&mut control)
            .await
            .iter()
            .all(|session| session.closure.0.is_some()),
        "no session is live"
    );
    until("what the node owned to be released", || {
        owed_rows(&host) == 0
    })
    .await;
    host.clients.abort();
}

/// KR-REQ-25.19: the command of a node whose run was cancelled before its worker's claim never
/// starts. The control is every case that lets a command's launch through the door uncancelled.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_run_cancelled_before_the_worker_claims_its_launch_runs_no_command() {
    a_run_cancelled_at_the_door_starts_nothing(52, &COMMAND_RIGHTS, |host, marker| {
        command_node(host, "command", &the_command_that_touches(marker))
    })
    .await;
}

/// KR-REQ-25.19: a `create_session` node whose run was cancelled after its launch transition and
/// before its worker's claim makes no session: the claim is refused, and the node is left unknown
/// because its session had passed its first admission.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_run_cancelled_before_the_worker_claims_its_launch_creates_no_session() {
    a_run_cancelled_at_the_door_starts_nothing(
        53,
        &[ActionRight::SessionCreate, ActionRight::TerminalInput],
        |host, _| create_session_node(host, Some("/bin/sh")),
    )
    .await;
}

/// The rows of the resource ledger that were released.
fn released_rows(host: &Host) -> i64 {
    let ledger = ledger_reader(host);
    ledger
        .query_row(
            "SELECT COUNT(*) FROM owned WHERE state = 'released'",
            [],
            |row| row.get(0),
        )
        .expect("counts the released rows")
}

/// KR-REQ-25.19: a run cancelled while its node waits to write down what it will own is not a
/// dispatch that is dropped half way. The engine stops waiting for the node, the node's task goes
/// on once the ledger is free, writes its row, finds it was asked to stop, makes no session and
/// releases the row: nothing stays owed and the command never runs.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_run_cancelled_while_its_node_writes_down_what_it_owns_leaves_nothing_owed() {
    let host = working_host().await;
    let mut control = client(&host).await;
    let marker = host.work().join("a-command-ran");
    host.issue(grant_id(54), &COMMAND_RIGHTS);
    let document = definition(
        workflow_id(54),
        grant_id(54),
        "a command",
        command_node(&host, "command", &the_command_that_touches(&marker)),
    );
    install(&mut control, &host, &document).await;
    enable(&mut control, &host, &document).await;

    // Another writer holds the ledger, so the node's row waits for it.
    let ledger = rusqlite::Connection::open(
        host._temp
            .environment()
            .state_dir()
            .join(kr_automation::resources::RESOURCES_DB_NAME),
    )
    .expect("opens the resource ledger");
    ledger
        .execute_batch("BEGIN IMMEDIATE")
        .expect("another writer holds the ledger");
    let running = run_from_another_task(&host, &document, "evt-cancelled-at-the-ledger");
    until("the node to be running", || {
        node_statuses(&host) == [NodeStatus::Running.as_str()]
    })
    .await;
    host.controller
        .automation()
        .journal()
        .cancel_run(
            only_run(&host),
            "run cancelled by request",
            kr_ipc::now_ms().get(),
        )
        .expect("the run is cancelled");
    let answered: WorkflowRunResult = typed(
        &running
            .await
            .expect("the run answers")
            .expect("the cancelled run is answered"),
    );
    assert_eq!(
        answered.status,
        WorkflowRunStatus::Cancelled,
        "{answered:?}"
    );
    ledger
        .execute_batch("COMMIT")
        .expect("the other writer finishes");

    until(
        "the node's task to have written its row and released it",
        || released_rows(&host) == 1,
    )
    .await;
    assert_eq!(owed_rows(&host), 0, "nothing stays owed");
    assert!(!marker.exists(), "the command never ran");
    assert!(
        all_sessions(&mut control)
            .await
            .iter()
            .all(|session| session.closure.0.is_some()),
        "no session is live"
    );
    host.clients.abort();
}

/// KR-REQ-25.14 and KR-REQ-25.19: a close that finds no worker to ask is asked again. A worker
/// that was claimed and then reported itself after its create had given up (the node settled
/// unknown) is not in the directory while the sweep first looks; the sweep must not take that look
/// for a close, and must close the session once the worker has reported. The command runs far
/// longer than the case, so only a close ends it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_session_whose_worker_reports_after_its_node_gave_up_is_closed_by_the_sweep() {
    let host = working_host().await;
    let mut control = client(&host).await;
    host.issue(grant_id(56), &COMMAND_RIGHTS);
    let document = definition(
        workflow_id(56),
        grant_id(56),
        "a long command",
        command_node(&host, "long", "sleep 600"),
    );
    install(&mut control, &host, &document).await;
    enable(&mut control, &host, &document).await;

    let (claimed, resume) = host.controller.pause_rendezvous_after_claim();
    let running = run_from_another_task(&host, &document, "evt-late-worker");
    tokio::time::timeout(std::time::Duration::from_secs(60), claimed)
        .await
        .expect("the worker claimed its launch")
        .expect("the worker's claim was committed");
    // The create gives up on a worker that does not report, and the node settles unknown.
    until("the dispatch to give up waiting for the worker", || {
        node_statuses(&host) == [NodeStatus::Unknown.as_str()]
    })
    .await;
    // The sweep looks while the worker has not reported: nobody is in the directory to ask.
    let looked = host.controller.automation().sweep_passes();
    until("the sweep to look twice after the node settled", || {
        host.controller.automation().sweep_passes() >= looked + 2
    })
    .await;
    let session_id = all_sessions(&mut control)
        .await
        .first()
        .expect("the session the node left")
        .session_id;
    resume.send(()).expect("the worker goes on and reports");
    let _ = running.await;

    let closed = closed_session(&mut control, session_id).await;
    assert_eq!(
        closed.closure.0.expect("closed").reason,
        kr_protocol::session::ClosureReason::CloseRequested,
        "the sweep closed it once the worker had reported"
    );
    until("the sweep to release what the command owned", || {
        owed_rows(&host) == 0
    })
    .await;
    host.clients.abort();
}

/// KR-REQ-25.14: a tree the removal will not take does not keep its row owed. A command that
/// leaves a chain of directories deeper than the removal holds handles for ends normally; its
/// node succeeds, the row is released, and the tree stays where it is, to be looked at.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_tree_the_removal_will_not_take_leaves_its_row_released() {
    let host = working_host().await;
    let mut control = client(&host).await;
    host.issue(grant_id(57), &COMMAND_RIGHTS);
    let document = definition(
        workflow_id(57),
        grant_id(57),
        "a deep tree",
        command_node(
            &host,
            "deep",
            &format!("mkdir -p {}", vec!["a"; 140].join("/")),
        ),
    );
    install(&mut control, &host, &document).await;
    enable(&mut control, &host, &document).await;
    let run: WorkflowRunResult = typed(
        &start(&mut control, &host, &document, "evt-deep")
            .await
            .expect("the run is admitted"),
    );
    assert_eq!(run.status, WorkflowRunStatus::Completed, "{run:?}");

    until("the row to be released although its tree stays", || {
        released_rows(&host) == 1
    })
    .await;
    assert_eq!(owed_rows(&host), 0, "nothing is owed");
    let scratch = host
        ._temp
        .environment()
        .state_dir()
        .join("workflow-scratch");
    assert!(
        std::fs::read_dir(&scratch).is_ok_and(|mut entries| entries.next().is_some()),
        "the tree the removal would not take is still there"
    );
    host.clients.abort();
}

/// Makes a Git worktree of a project, which is a workspace this host made, at `name` under `work`.
async fn worktree_of(
    control: &mut LocalClient,
    environment_id: EnvironmentId,
    project: kr_protocol::ids::ProjectRepositoryId,
    work: &Path,
    name: &str,
) -> WorkspaceId {
    let created: WorkspaceCreateResult = typed(
        &control
            .mutate(
                Method::WorkspaceCreate,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget::environment(environment_id),
                &WorkspaceCreateParams {
                    project_repository_id: project,
                    label: name.to_owned(),
                    kind: WorkspaceKind::Isolated,
                    isolation: Nullable::some(
                        kr_protocol::project::IsolationMechanism::GitWorktree,
                    ),
                    policy: include_everything(),
                    base_revision: Nullable::null(),
                    base_change_set_id: Nullable::null(),
                    destination: Nullable::some(DestinationRequest {
                        environment_id,
                        parent: DestinationParent::Host {
                            path: work.display().to_string(),
                        },
                        name: name.to_owned(),
                    }),
                    preview_only: false,
                },
            )
            .await
            .expect("the call reaches the daemon")
            .expect("workspace.create succeeds"),
    );
    created
        .workspace
        .0
        .expect("a creation returns the workspace")
        .workspace_id
}

/// A capture node that requires the quiesced class.
fn quiesced_capture_node(workspace: WorkspaceId) -> WorkflowNode {
    let mut node = capture_node(workspace);
    let mut params: ChangesetCaptureParams =
        serde_json::from_str(&node.action_params).expect("the node's parameters");
    params.required_consistency =
        Nullable::some(kr_protocol::changeset::SourceConsistency::QuiescedCapture);
    node.action_params = serde_json::to_string(&params).expect("the node's parameters");
    node
}

/// What the journal says a run's failed node came to.
fn why_a_node_failed(host: &Host, run_id: kr_protocol::ids::WorkflowRunId) -> String {
    journal_reader(host)
        .query_row(
            "SELECT error_json FROM node_receipts WHERE run_id = ?1",
            [run_id.to_string()],
            |row| row.get(0),
        )
        .expect("the failed node's reason")
}

/// Starts a person's session whose shell starts in `directory`, through the daemon's own create.
async fn session_in(
    control: &mut LocalClient,
    host: &Host,
    directory: &Path,
) -> kr_protocol::session::SessionCreateResult {
    typed(
        &control
            .mutate(
                Method::SessionCreate,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget::environment(host.environment_id),
                &kr_protocol::session::SessionCreateParams {
                    environment_id: host.environment_id,
                    presentation: kr_protocol::session::Presentation::Invisible,
                    shell: Nullable::some("/bin/sh".to_owned()),
                    shell_mode: kr_protocol::session::ShellMode::NativeCompat,
                    cwd: Nullable::some(directory.display().to_string()),
                    dimensions: Nullable::null(),
                    worker_profile: kr_protocol::identity::WorkerProfile::HeadlessUser,
                    environment_snapshot: Vec::new(),
                    palette: Nullable::null(),
                    launch_profile: kr_protocol::session::LaunchProfile::default(),
                    terminal: Nullable::null(),
                },
            )
            .await
            .expect("the call reaches the daemon")
            .expect("session.create succeeds"),
    )
}

/// Closes a person's session, and waits until the daemon no longer counts it as a writer.
async fn close_session(
    control: &mut LocalClient,
    host: &Host,
    created: &kr_protocol::session::SessionCreateResult,
) {
    let session = &created.session;
    let _: kr_protocol::session::SessionCloseResult = typed(
        &control
            .mutate(
                Method::SessionClose,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget {
                    environment_id: host.environment_id,
                    session_id: Nullable::some(session.session_id),
                    session_epoch: Nullable::some(session.session_epoch),
                    application_instance_id: Nullable::null(),
                    agent_binding_revision: Nullable::null(),
                },
                &kr_protocol::session::SessionCloseParams {
                    session_id: session.session_id,
                },
            )
            .await
            .expect("the call reaches the daemon")
            .expect("session.close succeeds"),
    );
    until("the closed session to stop counting as a writer", || {
        !host
            .controller
            .project()
            .service()
            .holds()
            .has_session(session.session_id)
    })
    .await;
}

/// KR-REQ-14.32 and KR-REQ-25.20: a workflow's capture of a workspace this host made, with the
/// quiesced class required, is recorded as one, and the version says what kept the writers off
/// and what it does not exclude.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_capture_of_a_workspace_the_host_made_records_a_quiesced_version() {
    let host = host().await;
    let mut control = client(&host).await;
    let (project, _checkout) =
        adopted_project(&mut control, host.environment_id, host.work()).await;
    let tree = worktree_of(
        &mut control,
        host.environment_id,
        project,
        host.work(),
        "tree",
    )
    .await;
    host.issue(grant_id(70), &[ActionRight::ChangesetCreate]);
    let document = definition(
        workflow_id(70),
        grant_id(70),
        "a capture that needs a quiesced tree",
        quiesced_capture_node(tree),
    );
    install(&mut control, &host, &document).await;
    enable(&mut control, &host, &document).await;

    let run: WorkflowRunResult = typed(
        &start(&mut control, &host, &document, "evt-quiesced")
            .await
            .expect("workflow.run answers"),
    );
    assert_eq!(run.status, WorkflowRunStatus::Completed, "{run:?}");
    let receipts = receipts_of(&mut control, &document, run.run_id).await;
    let captured = receipts[0]
        .output
        .0
        .as_ref()
        .expect("the receipt carries the version");
    let read: ChangesetReadResult = typed(
        &control
            .request(
                Method::ChangesetRead,
                &ChangesetReadParams {
                    change_set_id: first_change_set(captured),
                    version: Nullable::null(),
                },
            )
            .await
            .expect("the call reaches the daemon")
            .expect("changeset.read succeeds"),
    );
    assert_eq!(
        read.version.consistency,
        kr_protocol::changeset::SourceConsistency::QuiescedCapture,
        "{}",
        read.version.consistency_detail
    );
    assert!(
        read.version
            .consistency_detail
            .contains("does not exclude an editor"),
        "{}",
        read.version.consistency_detail
    );
    host.clients.abort();
}

/// KR-REQ-14.32 and KR-REQ-25.20: a person's session that started in the project's own checkout
/// is a writer of its repository for as long as it lives, so a workflow capture that requires the
/// quiesced class of a worktree of it fails and says a live session is why, and succeeds once the
/// session has closed. (That a session counts in a tree the host recorded only after the session
/// began is the project service's case, in kr-project's `tests/holds.rs`.)
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_live_session_in_the_projects_own_checkout_stops_a_quiesced_capture_until_it_closes() {
    let host = working_host().await;
    let mut control = client(&host).await;
    let (project, _checkout) =
        adopted_project(&mut control, host.environment_id, host.work()).await;
    let tree = worktree_of(
        &mut control,
        host.environment_id,
        project,
        host.work(),
        "tree",
    )
    .await;
    host.issue(grant_id(71), &[ActionRight::ChangesetCreate]);
    let document = definition(
        workflow_id(71),
        grant_id(71),
        "a capture that needs a quiesced tree",
        quiesced_capture_node(tree),
    );
    install(&mut control, &host, &document).await;
    enable(&mut control, &host, &document).await;

    let session = session_in(&mut control, &host, &host.work().join("source")).await;
    let refused: WorkflowRunResult = typed(
        &start(&mut control, &host, &document, "evt-with-a-session")
            .await
            .expect("workflow.run answers"),
    );
    assert_eq!(refused.status, WorkflowRunStatus::Failed, "{refused:?}");
    let why = why_a_node_failed(&host, refused.run_id);
    assert!(
        why.contains("requires a quiesced capture") && why.contains("a live session started in"),
        "{why}"
    );

    close_session(&mut control, &host, &session).await;
    let held: WorkflowRunResult = typed(
        &start(&mut control, &host, &document, "evt-without-one")
            .await
            .expect("workflow.run answers"),
    );
    assert_eq!(held.status, WorkflowRunStatus::Completed, "{held:?}");
    host.clients.abort();
}

/// KR-REQ-14.32 and KR-REQ-25.20: while a capture holds a repository, the daemon turns away a
/// person's `session.create` that would start in it and an agent-tool installation into it, with
/// `RESOURCE_UNAVAILABLE` over the wire, and both succeed when the hold is gone.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_hold_turns_away_a_session_and_an_installation_over_the_wire() {
    let host = working_host().await;
    let mut control = client(&host).await;
    let (project, _checkout) =
        adopted_project(&mut control, host.environment_id, host.work()).await;
    let tree = worktree_of(
        &mut control,
        host.environment_id,
        project,
        host.work(),
        "tree",
    )
    .await;
    let service = Arc::clone(host.controller.project().service());
    let opened = service
        .open_workspace_repository(tree)
        .expect("the worktree opens")
        .identity();
    let installation = kr_protocol::skill::AgentToolsParams {
        agent: kr_protocol::skill::AgentTarget::Codex,
        scope: kr_protocol::skill::InstallScope::Project,
        project_dir: Nullable::some(host.work().join("source").display().to_string()),
    };
    let target = ActionTarget::environment(host.environment_id);

    let hold = service
        .hold_workspace(tree, opened.work_tree, opened.git_dir)
        .expect("the records read")
        .expect("the worktree is held");
    let refused = control
        .mutate(
            Method::SessionCreate,
            ActionId::new(kr_ipc::new_uuid()),
            target.clone(),
            &kr_protocol::session::SessionCreateParams {
                environment_id: host.environment_id,
                presentation: kr_protocol::session::Presentation::Invisible,
                shell: Nullable::some("/bin/sh".to_owned()),
                shell_mode: kr_protocol::session::ShellMode::NativeCompat,
                cwd: Nullable::some(host.work().join("source").display().to_string()),
                dimensions: Nullable::null(),
                worker_profile: kr_protocol::identity::WorkerProfile::HeadlessUser,
                environment_snapshot: Vec::new(),
                palette: Nullable::null(),
                launch_profile: kr_protocol::session::LaunchProfile::default(),
                terminal: Nullable::null(),
            },
        )
        .await
        .expect("the call reaches the daemon")
        .expect_err("a session in a held repository is turned away");
    assert_eq!(refused.code, ErrorCode::ResourceUnavailable, "{refused:?}");
    let refused = control
        .mutate(
            Method::AgentToolsInstall,
            ActionId::new(kr_ipc::new_uuid()),
            target.clone(),
            &installation,
        )
        .await
        .expect("the call reaches the daemon")
        .expect_err("an installation into a held repository is turned away");
    assert_eq!(refused.code, ErrorCode::ResourceUnavailable, "{refused:?}");
    assert!(
        !host.work().join("source/.agents").exists(),
        "nothing was written into the repository"
    );

    drop(hold);
    let created = session_in(&mut control, &host, &host.work().join("source")).await;
    close_session(&mut control, &host, &created).await;
    let _: kr_protocol::skill::AgentToolsInstallResult = typed(
        &control
            .mutate(
                Method::AgentToolsInstall,
                ActionId::new(kr_ipc::new_uuid()),
                target,
                &installation,
            )
            .await
            .expect("the call reaches the daemon")
            .expect("the installation goes ahead once nothing holds the repository"),
    );
    host.clients.abort();
}

/// KR-REQ-14.32: a session whose directory does not open is refused whole, whether the name is
/// missing, is a file or lies under one, and its shell is not started in the account's home
/// directory instead. The daemon places such a name at the directory it would be in, so a shell
/// that went elsewhere would write where the daemon has no record of it: the refusal leaves no
/// session bound to the repository the name points into, and a hold on it is granted.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_session_whose_directory_does_not_open_is_refused_and_binds_no_hold() {
    let host = working_host().await;
    let mut control = client(&host).await;
    let (project, _checkout) =
        adopted_project(&mut control, host.environment_id, host.work()).await;
    let tree = worktree_of(
        &mut control,
        host.environment_id,
        project,
        host.work(),
        "tree",
    )
    .await;
    let service = Arc::clone(host.controller.project().service());
    let source = host.work().join("source");
    let file = source.join("a-file");
    std::fs::write(&file, b"a file\n").expect("a file in the repository");

    for (what, named) in [
        ("a missing name", source.join("not-there")),
        ("a file", file.clone()),
        ("a name under a file", file.join("inside")),
    ] {
        let refused = control
            .mutate(
                Method::SessionCreate,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget::environment(host.environment_id),
                &kr_protocol::session::SessionCreateParams {
                    environment_id: host.environment_id,
                    presentation: kr_protocol::session::Presentation::Invisible,
                    shell: Nullable::some("/bin/sh".to_owned()),
                    shell_mode: kr_protocol::session::ShellMode::NativeCompat,
                    cwd: Nullable::some(named.display().to_string()),
                    dimensions: Nullable::null(),
                    worker_profile: kr_protocol::identity::WorkerProfile::HeadlessUser,
                    environment_snapshot: Vec::new(),
                    palette: Nullable::null(),
                    launch_profile: kr_protocol::session::LaunchProfile::default(),
                    terminal: Nullable::null(),
                },
            )
            .await
            .expect("the call reaches the daemon")
            .expect_err(&format!(
                "{what}: a session in a directory that does not open"
            ));
        assert_eq!(
            refused.code,
            ErrorCode::ResourceUnavailable,
            "{what}: {refused:?}"
        );
        let opened = service
            .open_workspace_repository(tree)
            .expect("the worktree opens")
            .identity();
        until("the refused session to stop counting as a writer", || {
            service
                .hold_workspace(tree, opened.work_tree, opened.git_dir)
                .is_ok_and(|held| held.is_ok())
        })
        .await;
    }
    host.clients.abort();
}

/// KR-REQ-14.32: a daemon that starts counts the sessions an earlier daemon started and left
/// running, so a hold on a worktree of their repository is refused until they close.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_restarted_daemon_counts_the_sessions_it_finds_alive() {
    let (host, apart) = working_host_apart().await;
    let mut control = client(&host).await;
    let (project, _checkout) =
        adopted_project(&mut control, host.environment_id, host.work()).await;
    let tree = worktree_of(
        &mut control,
        host.environment_id,
        project,
        host.work(),
        "tree",
    )
    .await;
    let created = session_in(&mut control, &host, &host.work().join("source")).await;
    drop(control);
    host.clients.abort();

    let host = restarted(host, apart).await;
    let service = Arc::clone(host.controller.project().service());
    let opened = service
        .open_workspace_repository(tree)
        .expect("the worktree opens")
        .identity();
    assert_eq!(
        service
            .hold_workspace(tree, opened.work_tree, opened.git_dir)
            .expect("the records read")
            .expect_err("the session an earlier daemon started is alive"),
        kr_project::holds::Refusal::SessionsBound(1)
    );
    let mut control = client(&host).await;
    close_session(&mut control, &host, &created).await;
    assert!(
        service
            .hold_workspace(tree, opened.work_tree, opened.git_dir)
            .expect("the records read")
            .is_ok(),
        "and not once it has closed"
    );
    host.clients.abort();
}

/// KR-REQ-14.32: a live session whose recorded request cannot be read is placed nowhere, so a
/// daemon that starts finds it in the way of every hold until it closes, wherever it began. The
/// session here began outside every tree.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_restarted_daemon_counts_a_session_with_no_readable_request_against_every_hold() {
    let (host, apart) = working_host_apart().await;
    let mut control = client(&host).await;
    let (project, _checkout) =
        adopted_project(&mut control, host.environment_id, host.work()).await;
    let tree = worktree_of(
        &mut control,
        host.environment_id,
        project,
        host.work(),
        "tree",
    )
    .await;
    let elsewhere = host.work().join("elsewhere");
    std::fs::create_dir(&elsewhere).expect("a directory outside every tree");
    let created = session_in(&mut control, &host, &elsewhere).await;
    drop(control);
    host.clients.abort();

    let host = restarted_after(host, apart, |environment| {
        let registry = rusqlite::Connection::open(environment.registry_database())
            .expect("the registry opens while no daemon runs");
        let erased = registry
            .execute("UPDATE reservations SET create_intent = NULL", [])
            .expect("the recorded requests are erased");
        assert_eq!(erased, 1, "the one session's reservation");
    })
    .await;
    let service = Arc::clone(host.controller.project().service());
    let opened = service
        .open_workspace_repository(tree)
        .expect("the worktree opens")
        .identity();
    assert_eq!(
        service
            .hold_workspace(tree, opened.work_tree, opened.git_dir)
            .expect("the records read")
            .expect_err("a session that cannot be placed is in the way of every hold"),
        kr_project::holds::Refusal::SessionsUnplaced(1)
    );
    let mut control = client(&host).await;
    close_session(&mut control, &host, &created).await;
    assert!(
        service
            .hold_workspace(tree, opened.work_tree, opened.git_dir)
            .expect("the records read")
            .is_ok(),
        "and not once it has closed"
    );
    host.clients.abort();
}

/// How long [`a_restarted_daemon_serves_though_a_live_sessions_directory_never_answers`] waits for
/// the restarted daemon before it calls the start blocked. It only ends a start that is stuck: a
/// start that is not stuck returns once the daemon has waited out what it allows a directory, and
/// the case does not wait for this.
#[cfg(target_os = "linux")]
const HUNG_START_GUARD: std::time::Duration = std::time::Duration::from_secs(60);

/// KR-REQ-14.32: a daemon that starts does not wait without limit on the directory a live session
/// started in. The directory of one session is now under a mount that never answers, as a network
/// mount does whose server has gone: the daemon serves, that session counts against every hold
/// from then on, and a session whose directory answers is placed where it started, not counted
/// against the repository it is outside of.
///
/// The mount is a user-space filesystem that is attached and never served, which this account can
/// place with the helper its distribution installs; a host without it leaves the case out and
/// says why, unless `KR_REQUIRE_FUSE` is set. The mount is placed while no daemon runs, over the
/// directory the first session started in, whose shell stays in the directory the mount hides. It
/// and the second session's directory are below a directory of their own, away from the
/// repository and from everything the host removes when it is torn down, so that letting go of a
/// stuck start never removes anything through the mount. The first session is created first and
/// its directory sorts first, so that a daemon which opened the directories one after another
/// would wait on the mount before it reached the second. The second session is placed within the
/// time the daemon allows the whole pass, which is long beside what a local directory takes.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_restarted_daemon_serves_though_a_live_sessions_directory_never_answers() {
    use kr_ipc::testing::hung_mount::HungMount;

    let outer = tempfile::TempDir::new().expect("a directory of its own on the internal disk");
    let probe = outer.path().join("probe");
    std::fs::create_dir(&probe).expect("a place to try a mount");
    if HungMount::attach_where_possible(&probe).is_none() {
        return;
    }
    let mounted = outer.path().join("a-mounted");
    let elsewhere = outer.path().join("b-elsewhere");
    std::fs::create_dir(&mounted).expect("the directory the mount will be put on");
    std::fs::create_dir(&elsewhere).expect("a directory outside every tree");
    assert!(
        mounted < elsewhere,
        "the first session's directory sorts first"
    );

    let (host, apart) = working_host_apart().await;
    let mut control = client(&host).await;
    let (project, _checkout) =
        adopted_project(&mut control, host.environment_id, host.work()).await;
    let tree = worktree_of(
        &mut control,
        host.environment_id,
        project,
        host.work(),
        "tree",
    )
    .await;
    let hung = session_in(&mut control, &host, &mounted).await;
    let other = session_in(&mut control, &host, &elsewhere).await;
    drop(control);
    host.clients.abort();

    let mount = Arc::new(std::sync::Mutex::new(None));
    let restart = restarted_after(host, apart, {
        let (mount, mounted) = (Arc::clone(&mount), mounted.clone());
        move |_| {
            *mount.lock().expect("the mount's holder") =
                Some(HungMount::attach(&mounted).expect("the mount is placed"));
        }
    });
    let host = match tokio::time::timeout(HUNG_START_GUARD, restart).await {
        Ok(host) => host,
        Err(_) => {
            // Letting the mount go ends a call still waiting on it, so the daemon's stuck thread
            // ends and the runtime can be dropped.
            drop(mount.lock().expect("the mount's holder").take());
            panic!("a restarted daemon waits on a live session's directory that never answers");
        }
    };

    let service = Arc::clone(host.controller.project().service());
    let opened = service
        .open_workspace_repository(tree)
        .expect("the worktree opens")
        .identity();
    assert_eq!(
        service
            .hold_workspace(tree, opened.work_tree, opened.git_dir)
            .expect("the records read")
            .expect_err("the session that could not be placed is in the way of every hold"),
        kr_project::holds::Refusal::SessionsUnplaced(1),
        "and the one that could be placed is not"
    );
    drop(mount.lock().expect("the mount's holder").take());
    let mut control = client(&host).await;
    close_session(&mut control, &host, &hung).await;
    assert!(
        service
            .hold_workspace(tree, opened.work_tree, opened.git_dir)
            .expect("the records read")
            .is_ok(),
        "the session started outside every tree never counted against this one"
    );
    close_session(&mut control, &host, &other).await;
    host.clients.abort();
}

/// What a look at `path` answers, asked on a thread of its own: a mount that waits instead of
/// failing fails the case on [`HUNG_START_GUARD`] and does not hold it.
#[cfg(target_os = "linux")]
fn error_of_looking_at(path: &std::path::Path) -> std::io::Error {
    let (sender, receiver) = std::sync::mpsc::channel();
    let path = path.to_owned();
    std::thread::spawn(move || {
        let _ = sender.send(std::fs::metadata(path));
    });
    receiver
        .recv_timeout(HUNG_START_GUARD)
        .expect("a look at a mount whose server has stopped waits")
        .expect_err("a look at a mount whose server has stopped fails")
}

/// KR-REQ-14.32: a daemon that starts does not place a live session at the directory above the one
/// it started in when that directory answers with an error at once. The directory of one session
/// is now a mount whose server has stopped, as a network mount's can be: every look at it fails
/// with an error that is not a missing name, so the daemon cannot say where the session started
/// and it counts against every hold until it closes. The directory above the mount is outside
/// the repository, so a session placed there would count against nothing and a hold would be
/// granted.
///
/// The mount is the user-space filesystem of the case above with its server stopped, which this
/// account can place with the helper its distribution installs; a host without it leaves the case
/// out and says why, unless `KR_REQUIRE_FUSE` is set. It is placed while no daemon runs, over the
/// directory the session started in, below a directory of its own away from the repository and
/// from everything the host removes when it is torn down. The hold is asked on a worktree of the
/// repository that can be reached: one under the mount could not be held whatever the sessions
/// were, since the look at its own place fails.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_restarted_daemon_keeps_a_session_unplaced_whose_directory_fails_at_once() {
    use kr_ipc::testing::hung_mount::HungMount;

    let outer = tempfile::TempDir::new().expect("a directory of its own on the internal disk");
    let probe = outer.path().join("probe");
    std::fs::create_dir(&probe).expect("a place to try a mount");
    if HungMount::attach_where_possible(&probe).is_none() {
        return;
    }
    let mounted = outer.path().join("mounted");
    std::fs::create_dir(&mounted).expect("the directory the mount will be put on");

    let (host, apart) = working_host_apart().await;
    let mut control = client(&host).await;
    let (project, _checkout) =
        adopted_project(&mut control, host.environment_id, host.work()).await;
    let tree = worktree_of(
        &mut control,
        host.environment_id,
        project,
        host.work(),
        "tree",
    )
    .await;
    let failing = session_in(&mut control, &host, &mounted).await;
    drop(control);
    host.clients.abort();

    let mount = Arc::new(std::sync::Mutex::new(None));
    let host = restarted_after(host, apart, {
        let (mount, mounted) = (Arc::clone(&mount), mounted.clone());
        move |_| {
            let mut placed = HungMount::attach(&mounted).expect("the mount is placed");
            placed.stop_server();
            *mount.lock().expect("the mount's holder") = Some(placed);
            assert_ne!(
                error_of_looking_at(&mounted).kind(),
                std::io::ErrorKind::NotFound,
                "the mount fails at once with an error that is not a missing name"
            );
        }
    })
    .await;

    let service = Arc::clone(host.controller.project().service());
    let opened = service
        .open_workspace_repository(tree)
        .expect("the worktree opens")
        .identity();
    assert_eq!(
        service
            .hold_workspace(tree, opened.work_tree, opened.git_dir)
            .expect("the records read")
            .expect_err("the session that could not be placed is in the way of every hold"),
        kr_project::holds::Refusal::SessionsUnplaced(1)
    );
    drop(mount.lock().expect("the mount's holder").take());
    let mut control = client(&host).await;
    close_session(&mut control, &host, &failing).await;
    assert!(
        service
            .hold_workspace(tree, opened.work_tree, opened.git_dir)
            .expect("the records read")
            .is_ok(),
        "and not once the session has closed"
    );
    host.clients.abort();
}

/// The closure the registry holds for a session, once one is recorded.
fn recorded_closure(
    environment: &kr_ipc::paths::EnvironmentPaths,
    session_id: kr_protocol::ids::SessionId,
) -> Option<kr_protocol::session::ClosureRecord> {
    use rusqlite::OptionalExtension as _;

    let registry = rusqlite::Connection::open_with_flags(
        environment.registry_database(),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .expect("the registry opens while the daemon runs");
    let record: Vec<u8> = registry
        .query_row(
            "SELECT record FROM tombstones WHERE session_id = ?1",
            [session_id.get().as_bytes().as_slice()],
            |row| row.get(0),
        )
        .optional()
        .expect("the closures read")?;
    Some(
        kr_cbor::from_canonical_slice(&record, &kr_cbor::Limits::DEFAULT)
            .expect("the closure reads back"),
    )
}

/// KR-REQ-14.32: a session whose worker crashed counts as a writer until the daemon restarts,
/// where the host cannot account for every process the session ran. The worker here runs in no
/// service of its own, so the closure the daemon writes over its death lists a reason it could
/// not account for the session's processes and no process: that is the closure a crash leaves on
/// macOS and on a Linux host with no control group of the worker's own. The registration stays,
/// so a hold on a tree of its repository is refused, because the host cannot say that nothing
/// the session started is left writing. The restart forgets it.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_crashed_session_counts_as_a_writer_until_the_daemon_restarts() {
    let (host, apart) = working_host_apart_started_by(|_, _| {
        Box::new(kr_controller::supervision::DetachedSupervisor::new())
    })
    .await;
    let mut control = client(&host).await;
    let (project, _checkout) =
        adopted_project(&mut control, host.environment_id, host.work()).await;
    let tree = worktree_of(
        &mut control,
        host.environment_id,
        project,
        host.work(),
        "tree",
    )
    .await;
    let created = session_in(&mut control, &host, &host.work().join("source")).await;
    let session_id = created.session.session_id;
    drop(control);

    // The worker ends without a word. The daemon closes the session when it is asked to reconcile
    // it, which does nothing while the kernel still shows the worker running, so it is asked until
    // the closure is recorded.
    let environment = host._temp.environment();
    let worker: i64 = rusqlite::Connection::open(environment.registry_database())
        .expect("the registry opens while the daemon runs")
        .query_row("SELECT launcher_pid FROM reservations", [], |row| {
            row.get(0)
        })
        .expect("the one session's worker was recorded");
    rustix::process::kill_process(
        rustix::process::Pid::from_raw(i32::try_from(worker).expect("a process"))
            .expect("a process number"),
        rustix::process::Signal::KILL,
    )
    .expect("the worker this test started is ended");
    let asked = std::time::Instant::now();
    let closure = loop {
        let _ = host.controller.reconcile(session_id).await;
        if let Some(closure) = recorded_closure(&environment, session_id) {
            break closure;
        }
        assert!(
            asked.elapsed() < std::time::Duration::from_secs(60),
            "waited 60 s for the crashed session's closure"
        );
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    };
    assert!(
        !closure.surviving.is_empty()
            && closure
                .surviving
                .iter()
                .all(|resource| resource.kind == "unestablished"),
        "a worker in no service of its own leaves a closure that lists only what it could not account for: {closure:?}"
    );

    let service = Arc::clone(host.controller.project().service());
    let opened = service
        .open_workspace_repository(tree)
        .expect("the worktree opens")
        .identity();
    assert_eq!(
        service
            .hold_workspace(tree, opened.work_tree, opened.git_dir)
            .expect("the records read")
            .expect_err("the crashed session may have left something writing"),
        kr_project::holds::Refusal::SessionsBound(1)
    );
    host.clients.abort();

    let host = restarted(host, apart).await;
    let service = Arc::clone(host.controller.project().service());
    let opened = service
        .open_workspace_repository(tree)
        .expect("the worktree opens")
        .identity();
    assert!(
        service
            .hold_workspace(tree, opened.work_tree, opened.git_dir)
            .expect("the records read")
            .is_ok(),
        "and not after the daemon restarts, which forgets it"
    );
    host.clients.abort();
}

/// KR-REQ-14.32: a session whose worker ended while no daemon ran is closed by the daemon that
/// starts and is not counted as a writer, so a hold on a tree of its repository is granted at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_restarted_daemon_does_not_count_a_session_that_ended_while_it_was_down() {
    let (host, apart) = working_host_apart().await;
    let mut control = client(&host).await;
    let (project, _checkout) =
        adopted_project(&mut control, host.environment_id, host.work()).await;
    let tree = worktree_of(
        &mut control,
        host.environment_id,
        project,
        host.work(),
        "tree",
    )
    .await;
    let _created = session_in(&mut control, &host, &host.work().join("source")).await;
    drop(control);
    host.clients.abort();

    let host = restarted_after(host, apart, |environment| {
        let registry = rusqlite::Connection::open(environment.registry_database())
            .expect("the registry opens while no daemon runs");
        let worker: i64 = registry
            .query_row("SELECT launcher_pid FROM reservations", [], |row| {
                row.get(0)
            })
            .expect("the one session's worker was recorded");
        let worker = rustix::process::Pid::from_raw(i32::try_from(worker).expect("a process"))
            .expect("a process number");
        rustix::process::kill_process(worker, rustix::process::Signal::KILL)
            .expect("the worker this test started is ended");
    })
    .await;
    let service = Arc::clone(host.controller.project().service());
    let opened = service
        .open_workspace_repository(tree)
        .expect("the worktree opens")
        .identity();
    assert!(
        service
            .hold_workspace(tree, opened.work_tree, opened.git_dir)
            .expect("the records read")
            .is_ok(),
        "the session ended while no daemon ran, and nothing of it is alive"
    );
    host.clients.abort();
}

/// A suite command that writes `lines` to `path` in the copy it runs in, and ends with `status`.
fn writes_report(path: &str, lines: &[&str], status: u8) -> String {
    let directory = path
        .rsplit_once('/')
        .map_or(".", |(directory, _)| directory);
    let lines: Vec<String> = lines
        .iter()
        .map(|line| kr_worker::testing::shell_word(line))
        .collect();
    format!(
        "mkdir -p {directory} && printf '%s\\n' {} > {path}; exit {status}",
        lines.join(" ")
    )
}

/// A suite command that writes a line that holds a quote and a space writes it as it is: the shell
/// that reads the command gets each line as one word.
#[test]
fn a_suite_command_writes_a_report_line_that_holds_a_quote_and_a_space() {
    let temp = teardown::Tree::create();
    let command = writes_report(
        "reports/junit.xml",
        &["<a name=\"it's a name\"/>", "a second line"],
        3,
    );
    let output = std::process::Command::new("/bin/sh")
        .args(["-c", &command])
        .current_dir(temp.root())
        .output()
        .expect("a shell");
    assert_eq!(output.status.code(), Some(3), "{command}: {output:?}");
    assert_eq!(
        std::fs::read_to_string(temp.root().join("reports/junit.xml"))
            .expect("the command wrote its report"),
        "<a name=\"it's a name\"/>\na second line\n"
    );
}

/// The three-case JUnit report the cases below read: one failed, one skipped, one passed.
const A_JUNIT_REPORT: [&str; 7] = [
    "<testsuites>",
    "<testsuite name=\"suite\">",
    "<testcase name=\"passes\" classname=\"suite.Case\" time=\"0.5\"/>",
    "<testcase name=\"fails\" classname=\"suite.Case\"><failure message=\"nope\">trace</failure></testcase>",
    "<testcase name=\"skips\" classname=\"suite.Case\"><skipped/></testcase>",
    "</testsuite>",
    "</testsuites>",
];

/// What `changeset.test_reports` answers for a version, for one run or the newest runs.
async fn test_reports_of(
    control: &mut LocalClient,
    version: kr_protocol::changeset::VersionRef,
    run: Option<kr_protocol::ids::MaterialisationId>,
) -> kr_protocol::test_report::TestReportsResult {
    typed(
        &control
            .request(
                Method::ChangesetTestReports,
                &kr_protocol::test_report::TestReportsParams {
                    change_set_id: version.change_set_id,
                    version: Nullable::some(version.version),
                    materialisation_id: run.map_or_else(Nullable::null, Nullable::some),
                },
            )
            .await
            .expect("the call reaches the daemon")
            .expect("changeset.test_reports succeeds"),
    )
}

fn parsed_totals(report: &kr_protocol::test_report::TestReport) -> [u64; 6] {
    match &report.reading {
        kr_protocol::test_report::ReportReading::Parsed { totals, .. } => [
            totals.tests.get(),
            totals.passed.get(),
            totals.failed.get(),
            totals.errored.get(),
            totals.skipped.get(),
            totals.flaky.get(),
        ],
        other => panic!("the report was not read: {other:?}"),
    }
}

/// KR-REQ-25.06: a JUnit report a suite declares as an output is parsed after the suite ends, and
/// what was read is answered as parsed, bound to the digest of the file the run's result records.
/// A document in no documented format leaves nothing, a report that disagrees with the suite's exit
/// status is recorded beside it and the node follows the exit status as it always did, and each run
/// adds its own reports.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_suite_that_declares_a_junit_report_leaves_it_parsed_beside_its_result() {
    let host = working_host_with_suites(&[
        (
            "reports",
            &writes_report("reports/junit.xml", &A_JUNIT_REPORT, 1),
            &["reports/junit.xml"],
        ),
        (
            "disagrees",
            &writes_report("reports/junit.xml", &A_JUNIT_REPORT, 0),
            &["reports/junit.xml"],
        ),
        (
            "notes",
            &writes_report("notes/info.xml", &["<project><name>x</name></project>"], 0),
            &["notes/info.xml"],
        ),
    ])
    .await;
    let mut control = client(&host).await;
    let workspace = adopted_workspace(&mut control, host.environment_id, host.work()).await;
    let version = captured(&mut control, &host, workspace, 150).await;

    let (run, receipt, read) = tests_run(&mut control, &host, 151, "reports", version).await;
    assert_eq!(
        run.status,
        WorkflowRunStatus::Failed,
        "{run:?}: {}",
        the_suite_said(&read)
    );
    assert_eq!(
        receipt.status,
        NodeStatus::Failed,
        "the exit status decides: {receipt:?}: {}",
        the_suite_said(&read)
    );
    let first = read.results[0].materialisation_id;
    let answered = test_reports_of(&mut control, version, None).await;
    assert_eq!(answered.version, version);
    assert_eq!(answered.omitted.get(), 0);
    let [report] = &answered.reports[..] else {
        panic!("one report: {answered:?}");
    };
    assert_eq!(report.materialisation_id, first);
    assert_eq!(report.output_path, "reports/junit.xml");
    assert_eq!(
        report.format,
        kr_protocol::test_report::ReportFormat::JunitXml
    );
    assert_eq!(parsed_totals(report), [3, 1, 1, 0, 1, 0]);
    let kr_protocol::test_report::ReportReading::Parsed { cases, .. } = &report.reading else {
        unreachable!("read above");
    };
    assert_eq!(
        cases
            .iter()
            .map(|case| case.name.as_str())
            .collect::<Vec<_>>(),
        ["fails", "skips"]
    );
    // The report is the file the result records: the same path, the same digest and length.
    let output = read.results[0]
        .outputs
        .iter()
        .find(|output| output.label == "reports/junit.xml")
        .expect("the result records the declared output");
    assert_eq!(output.digest, report.output_digest);
    assert_eq!(output.byte_len, report.output_bytes);

    // The report says the suite failed a case while the suite said it passed, and the node is
    // what the suite said.
    let (run, receipt, read) = tests_run(&mut control, &host, 152, "disagrees", version).await;
    assert_eq!(
        run.status,
        WorkflowRunStatus::Completed,
        "{run:?}: {}",
        the_suite_said(&read)
    );
    assert_eq!(
        receipt.status,
        NodeStatus::Success,
        "{receipt:?}: {}",
        the_suite_said(&read)
    );
    let second = read
        .results
        .iter()
        .find(|result| result.command == "disagrees")
        .expect("the second run is recorded")
        .materialisation_id;
    let answered = test_reports_of(&mut control, version, None).await;
    assert_eq!(
        answered.reports.len(),
        2,
        "each run adds its own: {answered:?}"
    );
    assert_eq!(
        answered.reports[0].materialisation_id, second,
        "the newest run's first"
    );
    assert_eq!(parsed_totals(&answered.reports[0])[2], 1);
    let only_first = test_reports_of(&mut control, version, Some(first)).await;
    assert_eq!(only_first.reports.len(), 1);
    assert_eq!(only_first.reports[0].materialisation_id, first);

    // A declared file in no documented format is not a report.
    let (_, receipt, read) = tests_run(&mut control, &host, 153, "notes", version).await;
    assert_eq!(
        receipt.status,
        NodeStatus::Success,
        "{receipt:?}: {}",
        the_suite_said(&read)
    );
    let third = read
        .results
        .iter()
        .find(|result| result.command == "notes")
        .expect("the third run is recorded")
        .materialisation_id;
    assert!(
        test_reports_of(&mut control, version, Some(third))
            .await
            .reports
            .is_empty(),
        "a document that opens as no report format leaves no record"
    );
    host.clients.abort();
}

/// KR-REQ-25.06: a report is read from the copy whatever else the copy holds. The re-read of a copy
/// ends at the first thing it cannot represent, here a link among many beside the report's
/// directory, and the declared output is still described once, with the digest the result records.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_report_is_read_when_the_copy_holds_something_the_source_cannot_represent() {
    let links = "i=0; while [ $i -lt 50 ]; do ln -s /nowhere link$i; i=$((i+1)); done";
    let host = working_host_with_suites(&[(
        "linked",
        &format!(
            "{links}; {}",
            writes_report("out/report.xml", &A_JUNIT_REPORT, 0)
        ),
        &["out/report.xml"],
    )])
    .await;
    let mut control = client(&host).await;
    let workspace = adopted_workspace(&mut control, host.environment_id, host.work()).await;
    let version = captured(&mut control, &host, workspace, 154).await;

    let (_, _, read) = tests_run(&mut control, &host, 155, "linked", version).await;
    let result = &read.results[0];
    assert_eq!(
        result.tested_source,
        TestedSource::Indeterminate,
        "a link is something the source cannot represent: {result:?}"
    );
    assert!(
        result
            .outputs
            .iter()
            .any(|output| output.label == "out/report.xml"),
        "the declared output is in the result: {:?}",
        result.outputs
    );
    let answered = test_reports_of(&mut control, version, None).await;
    assert_eq!(answered.reports.len(), 1, "{answered:?}");
    assert_eq!(parsed_totals(&answered.reports[0]), [3, 1, 1, 0, 1, 0]);
    host.clients.abort();
}

/// KR-REQ-25.06: the answer is bounded however many runs a version has. A suite that declares the
/// most outputs it may, run three times, leaves forty-eight reports of the most cases a report
/// lists: the newest thirty-two are answered, the rest are counted, and the answer fits a frame.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_answer_for_a_version_with_many_reports_is_bounded() {
    let outputs: Vec<String> = (0..16)
        .map(|index| format!("reports/r{index}.xml"))
        .collect();
    let paths: Vec<&str> = outputs.iter().map(String::as_str).collect();
    let name = "n".repeat(200);
    let command = format!(
        "mkdir -p reports; for n in $(seq 0 15); do \
         {{ echo '<testsuite>'; i=0; while [ $i -lt 60 ]; do \
         echo \"<testcase name=\\\"{name}$i\\\" classname=\\\"{name}\\\"><failure/></testcase>\"; \
         i=$((i+1)); done; echo '</testsuite>'; }} > reports/r$n.xml; done"
    );
    let host = working_host_with_suites(&[("many", &command, &paths)]).await;
    let mut control = client(&host).await;
    let workspace = adopted_workspace(&mut control, host.environment_id, host.work()).await;
    let version = captured(&mut control, &host, workspace, 156).await;
    for number in 157..160 {
        tests_run(&mut control, &host, number, "many", version).await;
    }

    let answered = test_reports_of(&mut control, version, None).await;
    assert_eq!(
        answered.reports.len(),
        kr_protocol::test_report::MAX_REPORTS_PER_ANSWER
    );
    assert_eq!(answered.omitted.get(), 16);
    let newest = version_as_read(&mut control, version).await;
    let newest = newest
        .results
        .last()
        .expect("three results")
        .materialisation_id;
    assert_eq!(answered.reports[0].materialisation_id, newest);
    let kr_protocol::test_report::ReportReading::Parsed {
        cases,
        cases_omitted,
        ..
    } = &answered.reports[0].reading
    else {
        panic!("read: {:?}", answered.reports[0]);
    };
    assert_eq!(cases.len(), kr_protocol::test_report::MAX_REPORT_CASES);
    assert_eq!(cases_omitted.get(), 10);
    assert!(
        cases
            .iter()
            .all(|case| case.name.len() <= kr_protocol::test_report::MAX_REPORT_NAME_BYTES)
    );
    host.clients.abort();
}

/// KR-REQ-25.06: a row the change-set store does not vouch for is never answered. A report whose
/// digest is not the one its run's result records, and a report for a run the store holds no result
/// for (a change-set store restored from an older copy while this file was kept), are not served,
/// and the second is let go when the store opens again; the control serves the row that matches.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_report_the_result_does_not_vouch_for_is_never_served() {
    let host = working_host_with_suites(&[(
        "reports",
        &writes_report("reports/junit.xml", &A_JUNIT_REPORT, 0),
        &["reports/junit.xml"],
    )])
    .await;
    let mut control = client(&host).await;
    let workspace = adopted_workspace(&mut control, host.environment_id, host.work()).await;
    let version = captured(&mut control, &host, workspace, 160).await;
    let (_, _, read) = tests_run(&mut control, &host, 161, "reports", version).await;
    let run = read.results[0].materialisation_id;
    let state_dir = host._temp.environment().state_dir().to_path_buf();
    let reports = kr_controller::test_reports::Reports::open(&state_dir).expect("the store opens");

    assert_eq!(
        test_reports_of(&mut control, version, None)
            .await
            .reports
            .len(),
        1,
        "the control"
    );

    // The same run and path with another digest, as a store that held another file would.
    let mut stale = reports.of_run(run).expect("reads").remove(0);
    stale.output_digest = kr_protocol::scalars::Digest256::from_bytes([7; 32]);
    reports.record(&stale).expect("the row is replaced");
    assert!(
        test_reports_of(&mut control, version, None)
            .await
            .reports
            .is_empty()
    );

    // A report for a run that no result stands behind.
    let orphan = kr_protocol::ids::MaterialisationId::new(Uuid::from_bytes([9; 16]));
    let mut report = stale.clone();
    report.materialisation_id = orphan;
    reports.record(&report).expect("the row is written");
    assert!(
        test_reports_of(&mut control, version, Some(orphan))
            .await
            .reports
            .is_empty()
    );
    // What the change-set store holds results for is what the daemon itself answers for the
    // version; the orphan is not among it.
    let held: std::collections::HashSet<_> = version_as_read(&mut control, version)
        .await
        .results
        .iter()
        .map(|result| result.materialisation_id)
        .collect();
    assert!(held.contains(&run) && !held.contains(&orphan));
    let forgotten = reports
        .forget_runs_without_a_result(&held)
        .expect("the orphans are forgotten");
    assert_eq!(forgotten, 1);
    assert!(reports.of_run(orphan).expect("reads").is_empty());
    assert_eq!(
        reports.of_run(run).expect("reads").len(),
        1,
        "the run's own row stays"
    );
    host.clients.abort();
}

/// KR-REQ-25.06: a store of reports this daemon cannot use leaves the daemon, and the file, as they
/// are. With the file put in `state` before the daemon starts, the daemon starts; a suite that
/// ends 0 against a version is a success whose result attests it, and its evidence says that the
/// report was read and not kept; `changeset.test_reports` answers that storage is unavailable; and
/// the file holds the bytes it held, for a release that can read it to find them.
async fn a_daemon_starts_without_a_store_of_reports_it_cannot_use(
    number: u8,
    state: impl FnOnce(&Path),
) {
    // The record and its write-ahead log, as they were put there.
    let held = |state_dir: &Path| {
        let record = state_dir.join(kr_controller::test_reports::TEST_REPORTS_RECORD);
        (
            std::fs::read(&record).expect("the file was put there"),
            std::fs::read(record.with_extension("sqlite3-wal")).ok(),
        )
    };
    let before = std::cell::RefCell::new(None);
    let host = working_host_with_suites_after(
        &[(
            "reports",
            &writes_report("reports/junit.xml", &A_JUNIT_REPORT, 0),
            &["reports/junit.xml"],
        )],
        Clocks::system(),
        |state_dir| {
            state(state_dir);
            *before.borrow_mut() = Some(held(state_dir));
        },
    )
    .await;
    let mut control = client(&host).await;
    let workspace = adopted_workspace(&mut control, host.environment_id, host.work()).await;
    let version = captured(&mut control, &host, workspace, number).await;
    let (run, receipt, read) = tests_run(&mut control, &host, number + 1, "reports", version).await;
    assert_eq!(
        run.status,
        WorkflowRunStatus::Completed,
        "{run:?}: {}",
        the_suite_said(&read)
    );
    assert_eq!(
        receipt.status,
        NodeStatus::Success,
        "{receipt:?}: {}",
        the_suite_said(&read)
    );
    assert_eq!(
        read.results[0].tested_source,
        TestedSource::UnmodifiedVersion
    );
    assert!(
        read.evidence.iter().any(|evidence| evidence.kind
            == kr_protocol::changeset::EvidenceKind::TestResult
            && evidence.detail.contains("read and not kept")),
        "{:?}",
        read.evidence
    );
    let refused = control
        .request(
            Method::ChangesetTestReports,
            &kr_protocol::test_report::TestReportsParams {
                change_set_id: version.change_set_id,
                version: Nullable::some(version.version),
                materialisation_id: Nullable::null(),
            },
        )
        .await
        .expect("the call reaches the daemon")
        .expect_err("there is no store to read");
    assert_eq!(refused.code, ErrorCode::StorageUnavailable, "{refused:?}");
    assert_eq!(
        Some(held(host._temp.environment().state_dir())),
        *before.borrow(),
        "the daemon left the file, and the log beside it, as it found them"
    );
    host.clients.abort();
}

/// KR-REQ-25.06: a store of reports that is not a database does not stop the daemon.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_store_of_reports_that_is_not_a_database_does_not_stop_the_daemon() {
    a_daemon_starts_without_a_store_of_reports_it_cannot_use(164, |state_dir| {
        std::fs::write(
            state_dir.join(kr_controller::test_reports::TEST_REPORTS_RECORD),
            "this is not a database, and no release of this product wrote it\n".repeat(4),
        )
        .expect("the file is written");
    })
    .await;
}

/// KR-REQ-25.06: a store of reports of a schema this build does not read, as a later release
/// leaves it with a write-ahead log not yet folded into the file, does not stop the daemon, and a
/// rollback to that release finds the file and the log as they were.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_store_of_reports_of_a_newer_schema_does_not_stop_the_daemon() {
    a_daemon_starts_without_a_store_of_reports_it_cannot_use(166, |state_dir| {
        // Made in a place of its own with its log kept from being folded, and copied with the log
        // beside it, so that the daemon meets a file whose newest pages are in the log.
        let made = tempfile::TempDir::new().expect("a place for the file");
        let record = made
            .path()
            .join(kr_controller::test_reports::TEST_REPORTS_RECORD);
        let connection = rusqlite::Connection::open(&record).expect("the file opens");
        connection
            .execute_batch(&format!(
                "PRAGMA journal_mode = WAL;
                 PRAGMA wal_autocheckpoint = 0;
                 CREATE TABLE test_reports_schema (version INTEGER NOT NULL);
                 INSERT INTO test_reports_schema (version) VALUES ({});",
                kr_controller::test_reports::SCHEMA_VERSION + 1
            ))
            .expect("the schema is written");
        let log = record.with_extension("sqlite3-wal");
        assert!(
            std::fs::metadata(&log).expect("the log is there").len() > 0,
            "the schema is in the log and not yet in the file"
        );
        for file in [&record, &log] {
            std::fs::copy(file, state_dir.join(file.file_name().expect("a name")))
                .expect("the file is copied");
        }
        drop(connection);
    })
    .await;
}

/// KR-REQ-25.06: a store of reports with a row that names no run this build can read does not stop
/// the daemon either, and the file, which is not in write-ahead mode, stays as it was.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_store_of_reports_with_a_row_it_cannot_read_does_not_stop_the_daemon() {
    a_daemon_starts_without_a_store_of_reports_it_cannot_use(168, |state_dir| {
        let connection = rusqlite::Connection::open(
            state_dir.join(kr_controller::test_reports::TEST_REPORTS_RECORD),
        )
        .expect("the file opens");
        connection
            .execute_batch(&format!(
                "PRAGMA journal_mode = DELETE;
                 CREATE TABLE test_reports_schema (version INTEGER NOT NULL);
                 INSERT INTO test_reports_schema (version) VALUES ({});
                 CREATE TABLE test_reports (
                     materialisation_id BLOB NOT NULL,
                     output_path        TEXT NOT NULL,
                     output_digest      BLOB NOT NULL,
                     recorded_at_ms     INTEGER NOT NULL,
                     record             TEXT NOT NULL,
                     PRIMARY KEY (materialisation_id, output_path)
                 );
                 INSERT INTO test_reports
                     VALUES (x'0102', 'reports/junit.xml', x'00', 0, '{{}}');",
                kr_controller::test_reports::SCHEMA_VERSION
            ))
            .expect("the file is written");
    })
    .await;
}

/// KR-REQ-25.06: a report that cannot be kept never changes what the node, its result and its
/// evidence say: with the store of reports unable to take a row, a suite that ends 0 against the
/// version is still a success with a result that attests it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_report_that_cannot_be_kept_changes_nothing_else() {
    let host = working_host_with_suites(&[(
        "reports",
        &writes_report("reports/junit.xml", &A_JUNIT_REPORT, 0),
        &["reports/junit.xml"],
    )])
    .await;
    let mut control = client(&host).await;
    let workspace = adopted_workspace(&mut control, host.environment_id, host.work()).await;
    let version = captured(&mut control, &host, workspace, 162).await;
    rusqlite::Connection::open(
        host._temp
            .environment()
            .state_dir()
            .join("test-reports.sqlite3"),
    )
    .expect("the store opens")
    .execute("DROP TABLE test_reports", [])
    .expect("the table goes");

    let (run, receipt, read) = tests_run(&mut control, &host, 163, "reports", version).await;
    assert_eq!(
        run.status,
        WorkflowRunStatus::Completed,
        "{run:?}: {}",
        the_suite_said(&read)
    );
    assert_eq!(
        receipt.status,
        NodeStatus::Success,
        "{receipt:?}: {}",
        the_suite_said(&read)
    );
    assert_eq!(
        read.results[0].tested_source,
        TestedSource::UnmodifiedVersion
    );
    assert!(
        read.evidence
            .iter()
            .any(|evidence| evidence.kind == kr_protocol::changeset::EvidenceKind::TestResult),
        "{:?}",
        read.evidence
    );
    host.clients.abort();
}

/// KR-REQ-09.09, 09.12: the result of an automation run whose effect has run is told only while the
/// authority it ended with stands. A fence this host comes to owe once the route has answered keeps
/// the run from the caller, who is told that what became of the action is not shown; the run stands
/// (the workflow has one run and one receipt), and the same trigger asked once the fence is gone is
/// answered with the run the first attempt made.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_automation_run_is_not_shown_when_a_fence_lands_after_the_route_answers_and_the_run_stands()
 {
    let host = host().await;
    let mut control = client(&host).await;
    let workspace = adopted_workspace(&mut control, host.environment_id, host.work()).await;
    host.issue(grant_id(1), &[ActionRight::ChangesetCreate]);
    let document = definition(
        workflow_id(1),
        grant_id(1),
        "capture-on-trigger",
        capture_node(workspace),
    );
    install(&mut control, &host, &document).await;
    enable(&mut control, &host, &document).await;

    let environment_id = host.environment_id;
    let action = ActionId::new(kr_ipc::new_uuid());
    let params = WorkflowRunParams {
        workflow_id: document.workflow_id,
        revision: document.revision,
        event_id: "evt-fenced".to_owned(),
        event_type: "manual".to_owned(),
        event_payload: Nullable::null(),
    };
    let (arrived, release) = host.controller.pause_after_a_route_answers();
    let telling = tokio::spawn({
        let params = params.clone();
        async move {
            let told = control
                .mutate(
                    Method::WorkflowRun,
                    action,
                    ActionTarget::environment(environment_id),
                    &params,
                )
                .await;
            (control, told)
        }
    });
    tokio::time::timeout(std::time::Duration::from_secs(60), arrived)
        .await
        .expect("the route answers")
        .expect("the pause is armed");
    host.controller.hold_fence(true);
    release.send(()).expect("the door goes on");
    let (mut control, told) = telling.await.expect("the door tells it");
    host.controller.hold_fence(false);
    let told = failure(told.expect("the call reaches the daemon"));
    assert_eq!(told.code, ErrorCode::OutcomeUnknown, "{told:?}");
    assert!(
        told.message.contains("may have been carried out"),
        "what is told is that what became of the action is not shown: {told:?}"
    );

    let run: WorkflowRunResult = typed(
        &control
            .mutate(
                Method::WorkflowRun,
                action,
                ActionTarget::environment(environment_id),
                &params,
            )
            .await
            .expect("the call reaches the daemon")
            .expect("the same trigger is answered once the fence is gone"),
    );
    assert_eq!(run.status, WorkflowRunStatus::Completed, "{run:?}");
    let read: WorkflowReadResult = typed(
        &control
            .request(
                Method::WorkflowRead,
                &WorkflowReadParams {
                    workflow_id: Nullable::some(document.workflow_id),
                    revision: Nullable::some(document.revision),
                    run_id: Nullable::some(run.run_id),
                    causal_root_id: Nullable::some(run.causal_root_id),
                },
            )
            .await
            .expect("the call reaches the daemon")
            .expect("workflow.read succeeds"),
    );
    assert_eq!(read.runs.len(), 1, "one trigger, one run");
    assert_eq!(read.node_receipts.len(), 1, "the run's node ran once");
    host.clients.abort();
}

/// KR-REQ-18.04: a paired device cannot resume a paused revision that carries an apply node, and
/// the owner at the host can. A pause on such a revision may be the hold made on a node stored
/// before this host carried the kind out, so a device must not lift it for a node that writes. A
/// revision never paused, and a revision with no apply node, are enabled by a device as before.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_paired_device_cannot_resume_a_paused_apply_workflow_and_the_owner_can() {
    let owner = kr_crypto::keys::DeviceKeys::generate().expect("owner keys");
    let host = net_support::Host::start(&owner).await;
    let device = net_support::Device::create().await;
    let record = net_support::pair_with(
        &host,
        &device,
        &owner,
        net_support::proposal(&[
            ActionRight::AutomationManage,
            ActionRight::FilesApplyDiff,
            ActionRight::TerminalInput,
            ActionRight::SessionCreate,
            ActionRight::SessionClose,
            ActionRight::WorkspaceManage,
        ]),
    )
    .await;
    let session = net_support::connect(&host, &device, &record).await;
    let (local, _) = net_support::local_session(&host).await;
    let own_grant = record.grant.grant_id;
    let apply = definition(
        workflow_id(80),
        own_grant,
        "applies a version",
        WorkflowNode {
            node_id: "apply".to_owned(),
            action_kind: WorkflowActionKind::ApplyDiff,
            action_params: apply_params(
                WorkspaceId::new(Uuid::from_bytes([0x44; 16])),
                kr_protocol::changeset::VersionRef {
                    change_set_id: kr_protocol::ids::ChangeSetId::new(Uuid::from_bytes([0x45; 16])),
                    version: kr_protocol::ids::ChangeSetVersion::new(1),
                },
                b"",
            )
            .to_string(),
            declared_environment: Nullable::null(),
        },
    );
    let plain = definition(
        workflow_id(81),
        own_grant,
        "runs tests",
        WorkflowNode {
            node_id: "tests".to_owned(),
            action_kind: WorkflowActionKind::RunTests,
            action_params: tests_params(),
            declared_environment: Nullable::null(),
        },
    );

    async fn call(
        session: &kr_client::session::Session,
        environment_id: EnvironmentId,
        method: Method,
        document: &WorkflowDefinition,
    ) -> std::result::Result<ParamsValue, ProtocolError> {
        match method {
            Method::WorkflowInstall => {
                device_mutation(
                    session,
                    environment_id,
                    method,
                    &WorkflowInstallParams {
                        workflow_id: document.workflow_id,
                        revision: document.revision,
                        definition: document.clone(),
                        grant_reference: document.grant_reference,
                    },
                )
                .await
            }
            Method::WorkflowEnable => {
                device_mutation(
                    session,
                    environment_id,
                    method,
                    &WorkflowEnableParams {
                        workflow_id: document.workflow_id,
                        revision: document.revision,
                    },
                )
                .await
            }
            Method::WorkflowPause => {
                device_mutation(
                    session,
                    environment_id,
                    method,
                    &WorkflowPauseParams {
                        workflow_id: document.workflow_id,
                        revision: document.revision,
                        reason: Nullable::null(),
                    },
                )
                .await
            }
            other => unreachable!("{other:?} is not one of the three"),
        }
    }
    async fn is_paused(
        session: &kr_client::session::Session,
        document: &WorkflowDefinition,
    ) -> bool {
        let read: WorkflowReadResult = session
            .read(Method::WorkflowRead, &WorkflowReadParams::default())
            .await
            .expect("the workflows are read");
        read.definitions
            .iter()
            .find(|summary| summary.workflow_id == document.workflow_id)
            .expect("the definition is listed")
            .paused
    }
    let environment_id = host.environment_id;

    // Controls: a device enables a revision that was never paused, and pauses and resumes one
    // that carries no apply node.
    for document in [&apply, &plain] {
        call(&session, environment_id, Method::WorkflowInstall, document)
            .await
            .expect("a device installs under its own grant");
    }
    let first = call(&session, environment_id, Method::WorkflowEnable, &apply).await;
    assert!(
        first.is_ok(),
        "(i) a device enables an apply revision that was never paused: {first:?}"
    );
    call(&session, environment_id, Method::WorkflowEnable, &plain)
        .await
        .expect("a device enables a revision with no apply node");
    call(&session, environment_id, Method::WorkflowPause, &plain)
        .await
        .expect("a device pauses it");
    let resumed = call(&session, environment_id, Method::WorkflowEnable, &plain).await;
    assert!(
        resumed.is_ok(),
        "(iii) a device resumes a paused revision that has no apply node: {resumed:?}"
    );
    assert!(!is_paused(&session, &plain).await);

    // The apply revision is paused; the device cannot resume it.
    call(&session, environment_id, Method::WorkflowPause, &apply)
        .await
        .expect("a device pauses its own apply revision");
    assert!(is_paused(&session, &apply).await);
    let refused = call(&session, environment_id, Method::WorkflowEnable, &apply).await;
    assert!(
        refused.is_err(),
        "(ii) a device cannot resume a paused apply revision: {refused:?}"
    );
    let refusal = refused.expect_err("checked above");
    assert_eq!(refusal.code, ErrorCode::PermissionDenied, "{refusal:?}");
    assert!(refusal.message.contains("owner"), "{refusal:?}");
    assert!(is_paused(&session, &apply).await, "it is still paused");

    // The owner at the host resumes it.
    let resumed_by_the_owner = call(&local, environment_id, Method::WorkflowEnable, &apply).await;
    assert!(
        resumed_by_the_owner.is_ok(),
        "(iv) the owner at the host resumes it: {resumed_by_the_owner:?}"
    );
    assert!(
        !is_paused(&session, &apply).await,
        "the owner's enable resumed the revision"
    );
}

/// A daemon started again on the tree of `host`, once `between` has had the first daemon's
/// journal to itself.
///
/// The first daemon's client service, the connections it was serving and its dispatcher are all
/// gone before `between` runs, so nothing of it reads or writes the journal while a case rewrites
/// it; the new daemon then opens the journal as `between` left it. The case closes its own
/// connections to the first daemon before it calls this.
async fn restarted_over_its_journal(
    host: Host,
    between: impl FnOnce(&kr_ipc::paths::EnvironmentPaths),
) -> Host {
    let Host {
        controller,
        clients,
        work,
        _temp,
        environment_id,
        ..
    } = host;
    let dispatcher = Arc::downgrade(controller.automation().service());
    clients.abort();
    let _ = clients.await;
    drop(controller);
    until(
        "the first daemon's dispatcher to let go of the service",
        || dispatcher.strong_count() == 0,
    )
    .await;
    let environment = _temp.environment();
    between(&environment);
    let started = StartedEnvironment::within(_temp.root());
    let controller = start_daemon(&environment, environment_id, Clocks::system(), &started)
        .await
        .unwrap_or_else(|error| panic!("the second daemon starts: {error}"));
    let endpoint = environment.controller_endpoint().expect("an endpoint");
    let listener = Listener::bind(&endpoint).expect("binds the endpoint");
    let clients = tokio::spawn(Arc::clone(&controller).serve_clients(listener));
    Host {
        _temp,
        controller,
        environment_id,
        endpoint,
        clients,
        _rendezvous: None,
        work,
    }
}

/// The status the journal holds for one run.
fn run_status(host: &Host, run_id: kr_protocol::ids::WorkflowRunId) -> String {
    journal_reader(host)
        .query_row(
            "SELECT status FROM workflow_runs WHERE run_id = ?1",
            [run_id.to_string()],
            |row| row.get(0),
        )
        .expect("the run is in the journal")
}

/// The status the journal holds for the one node of one run.
fn run_node_status(host: &Host, run_id: kr_protocol::ids::WorkflowRunId) -> String {
    journal_reader(host)
        .query_row(
            "SELECT status FROM node_receipts WHERE run_id = ?1",
            [run_id.to_string()],
            |row| row.get(0),
        )
        .expect("the run's node is in the journal")
}

/// The proposal versions the environment's change-set store holds: the versions an apply derived
/// from the one it applied.
fn proposals_in(environment: &kr_ipc::paths::EnvironmentPaths) -> i64 {
    let store = rusqlite::Connection::open(
        environment
            .state_dir()
            .join(kr_changeset::store::CHANGESETS_DIRECTORY)
            .join(kr_changeset::store::STORE_FILE_NAME),
    )
    .expect("opens the change-set store");
    store
        .query_row(
            "SELECT COUNT(*) FROM versions WHERE derived_from IS NOT NULL",
            [],
            |row| row.get(0),
        )
        .expect("counts the proposals")
}

/// KR-REQ-18.04: a workflow revision with an apply node that a daemon from before this host
/// carried the kind out left enabled applies nothing until the owner enables it. The journal is at
/// the version before the hold, with the revision enabled, a run waiting for a place and a run
/// left running whose apply node was never dispatched. The new daemon pauses the revision when it
/// opens the journal; the run it finds running ends paused with no proposal written, and the case
/// waits for that before the owner acts, so it shows the enable that comes after the recovery. The
/// run waiting for a place keeps waiting. Once the owner enables the revision the waiting run
/// starts and writes exactly one proposal, which names that run, and the run that ended paused
/// stays paused.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stored_apply_node_applies_only_after_the_owner_enables_it() {
    let host = host().await;
    let mut control = client(&host).await;
    let workspace = adopted_workspace(&mut control, host.environment_id, host.work()).await;
    let version = a_captured_version(&mut control, &host, workspace, 90).await;
    let document = an_apply_workflow(
        &mut control,
        &host,
        91,
        None,
        &apply_params(workspace, version, TREE_AT_THE_CAPTURE),
    )
    .await;
    drop(control);
    let environment = host._temp.environment();
    let versions = versions_in(&environment);
    assert_eq!(
        proposals_in(&environment),
        0,
        "nothing has been applied yet"
    );
    let left_running = kr_protocol::ids::WorkflowRunId::new(Uuid::from_bytes([0x92; 16]));
    let waiting = kr_protocol::ids::WorkflowRunId::new(Uuid::from_bytes([0x93; 16]));

    // The journal as the daemon before the hold left it: at the base version, the revision
    // enabled, one run waiting for a place and one run running with its apply node still pending.
    let host = restarted_over_its_journal(host, |environment| {
        let journal =
            kr_automation::WorkflowStore::open(environment.state_dir()).expect("the journal opens");
        for (run_id, event_id) in [(left_running, "evt-left-running"), (waiting, "evt-waiting")] {
            journal
                .commit_trigger_and_run(
                    run_id,
                    &document,
                    event_id,
                    &kr_automation::CausalContext::new_root(),
                    kr_ipc::now_ms().get(),
                )
                .expect("the run is recorded");
        }
        drop(journal);
        let raw = rusqlite::Connection::open(
            environment
                .state_dir()
                .join(kr_automation::store::WORKFLOW_DB_NAME),
        )
        .expect("opens the journal");
        raw.execute(
            "UPDATE workflow_runs SET status = ?1, deadline_ms = 0 WHERE run_id = ?2",
            rusqlite::params![WorkflowRunStatus::Pending.as_str(), waiting.to_string()],
        )
        .expect("the run waits for a place");
        raw.execute_batch(&format!(
            "PRAGMA user_version = {};",
            kr_automation::store::WORKFLOW_BASE_SCHEMA_VERSION
        ))
        .expect("the journal stands at the base version");
    })
    .await;
    let mut control = client(&host).await;

    // The daemon has recovered the run it found running and has made a pass over the runs waiting
    // for a place.
    until("the dispatcher's first pass", || {
        host.controller.automation().dispatch_passes() >= 1
    })
    .await;
    until("the run left running to be taken up", || {
        run_status(&host, left_running) != WorkflowRunStatus::Running.as_str()
    })
    .await;
    let listed: WorkflowReadResult = typed(
        &control
            .request(Method::WorkflowRead, &WorkflowReadParams::default())
            .await
            .expect("the call reaches the daemon")
            .expect("workflow.read succeeds"),
    );
    let summary = listed
        .definitions
        .iter()
        .find(|summary| summary.workflow_id == document.workflow_id)
        .expect("the apply revision is listed");
    assert!(
        summary.enabled && summary.paused,
        "the stored apply revision is paused at the first open: {summary:?}"
    );
    assert_eq!(
        run_status(&host, left_running),
        WorkflowRunStatus::Paused.as_str(),
        "the run left running ends paused"
    );
    assert_eq!(
        run_node_status(&host, left_running),
        NodeStatus::Paused.as_str(),
        "its apply node is not dispatched"
    );
    assert_eq!(
        run_status(&host, waiting),
        WorkflowRunStatus::Pending.as_str(),
        "the run waiting for a place keeps waiting while the revision is paused"
    );
    assert_eq!(
        proposals_in(&environment),
        0,
        "no proposal is written before the owner enables the revision"
    );
    assert_eq!(versions_in(&environment), versions, "no version is written");

    // The owner enables the revision: the waiting run starts and applies once.
    enable(&mut control, &host, &document).await;
    until("the waiting run to start and settle", || {
        run_status(&host, waiting) == WorkflowRunStatus::Completed.as_str()
    })
    .await;
    assert_eq!(
        proposals_in(&environment),
        1,
        "the waiting run wrote one proposal"
    );
    let read = run_receipts(&mut control, &document, waiting).await;
    let receipt = &read.node_receipts[0];
    assert_eq!(receipt.status, NodeStatus::Success, "{receipt:?}");
    let proposal = the_proposal_a_receipt_names(&mut control, receipt).await;
    assert_eq!(
        proposal.provenance.workflow_run_id.0,
        Some(waiting),
        "the proposal names the run that was waiting"
    );
    assert_eq!(
        run_status(&host, left_running),
        WorkflowRunStatus::Paused.as_str(),
        "the run that ended paused stays paused"
    );
    assert_eq!(
        proposals_in(&environment),
        1,
        "enabling the revision does not apply the paused run's node"
    );
    host.clients.abort();
}

// A claim that the daemon admits and then gives no specification.

type CreateAnswer = std::result::Result<ParamsValue, ProtocolError>;

/// The parameters of an invisible session in `directory`.
fn the_create_in(
    environment_id: EnvironmentId,
    directory: &Path,
) -> kr_protocol::session::SessionCreateParams {
    kr_protocol::session::SessionCreateParams {
        environment_id,
        presentation: kr_protocol::session::Presentation::Invisible,
        shell: Nullable::some("/bin/sh".to_owned()),
        shell_mode: kr_protocol::session::ShellMode::NativeCompat,
        cwd: Nullable::some(directory.display().to_string()),
        dimensions: Nullable::null(),
        worker_profile: kr_protocol::identity::WorkerProfile::HeadlessUser,
        environment_snapshot: Vec::new(),
        palette: Nullable::null(),
        launch_profile: kr_protocol::session::LaunchProfile::default(),
        terminal: Nullable::null(),
    }
}

/// A create under `token` in `directory`, made on a connection of its own in another task.
fn a_create_under(
    host: &Host,
    token: Uuid,
    directory: &Path,
) -> tokio::task::JoinHandle<CreateAnswer> {
    a_create_of(host, token, the_create_in(host.environment_id, directory))
}

/// A create under `token` of `params`, made on a connection of its own in another task.
fn a_create_of(
    host: &Host,
    token: Uuid,
    params: kr_protocol::session::SessionCreateParams,
) -> tokio::task::JoinHandle<CreateAnswer> {
    let (environment_id, endpoint) = (host.environment_id, host.endpoint.clone());
    tokio::spawn(async move {
        let mut control = LocalClient::connect(&endpoint, LocalClientKind::Cli, build())
            .await
            .expect("connects to the control endpoint");
        control
            .mutate(
                Method::SessionCreate,
                ActionId::new(token),
                ActionTarget::environment(environment_id),
                &params,
            )
            .await
            .unwrap_or_else(|error| {
                Err(ProtocolError::new(
                    ErrorCode::OutcomeUnknown,
                    format!("the daemon did not answer: {error}"),
                ))
            })
    })
}

/// A create under `token` in `directory` that can be repeated: composed on a connection of its own
/// and sent from another task, with the composed request, which a repeat from another connection
/// sends as it is (the host answers an exact duplicate, window and all, and refuses the same token
/// under another window as a reused identifier).
async fn a_create_to_repeat(
    host: &Host,
    token: Uuid,
    directory: &Path,
) -> (
    tokio::task::JoinHandle<CreateAnswer>,
    kr_protocol::envelope::MutationRequest,
) {
    let mut control = LocalClient::connect(&host.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects to the control endpoint");
    let composed = control
        .compose(
            Method::SessionCreate,
            ActionId::new(token),
            ActionTarget::environment(host.environment_id),
            &the_create_in(host.environment_id, directory),
        )
        .await
        .expect("the create is composed");
    let sent = composed.clone();
    let task = tokio::spawn(async move {
        control.repeat(&sent).await.unwrap_or_else(|error| {
            Err(ProtocolError::new(
                ErrorCode::OutcomeUnknown,
                format!("the daemon did not answer: {error}"),
            ))
        })
    });
    (task, composed)
}

/// The exact request of an earlier create, sent again on a connection of its own.
async fn the_create_again(
    host: &Host,
    composed: &kr_protocol::envelope::MutationRequest,
) -> CreateAnswer {
    let mut control = LocalClient::connect(&host.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects to the control endpoint");
    control.repeat(composed).await.unwrap_or_else(|error| {
        Err(ProtocolError::new(
            ErrorCode::OutcomeUnknown,
            format!("the daemon did not answer: {error}"),
        ))
    })
}

/// A host whose creates wait `wait` for their worker, with a repository a hold can be asked for.
struct Refusing {
    host: Host,
    tree: WorkspaceId,
    source: PathBuf,
}

async fn a_host_that_refuses(wait: std::time::Duration) -> Refusing {
    let host = working_host().await;
    host.controller.shorten_the_create_wait(wait);
    let mut control = client(&host).await;
    let (project, _checkout) =
        adopted_project(&mut control, host.environment_id, host.work()).await;
    let tree = worktree_of(
        &mut control,
        host.environment_id,
        project,
        host.work(),
        "tree",
    )
    .await;
    let source = host.work().join("source");
    Refusing { host, tree, source }
}

impl Refusing {
    /// Whether a capture of the repository the session starts in is turned away.
    fn hold_is_refused(&self) -> bool {
        let service = Arc::clone(self.host.controller.project().service());
        let opened = service
            .open_workspace_repository(self.tree)
            .expect("the worktree opens")
            .identity();
        service
            .hold_workspace(self.tree, opened.work_tree, opened.git_dir)
            .expect("the records read")
            .is_err()
    }

    /// The phase the registry holds for the daemon's one reservation.
    fn phase(&self) -> String {
        rusqlite::Connection::open(self.host._temp.environment().registry_database())
            .expect("opens the registry")
            .query_row("SELECT phase FROM reservations", [], |row| row.get(0))
            .expect("the one reservation")
    }

    /// Runs `statement` against the daemon's registry, as a second writer.
    fn write(&self, statement: &str) {
        rusqlite::Connection::open(self.host._temp.environment().registry_database())
            .expect("opens the registry")
            .execute_batch(statement)
            .expect("the statement runs");
    }

    /// The process the daemon started for the one reservation, as it is while it runs.
    fn the_workers_identity(&self) -> kr_protocol::identity::ProcessStartIdentity {
        let pid: i64 =
            rusqlite::Connection::open(self.host._temp.environment().registry_database())
                .expect("opens the registry")
                .query_row("SELECT launcher_pid FROM reservations", [], |row| {
                    row.get(0)
                })
                .expect("the worker's process is recorded");
        kr_ipc::identity::process_start_identity(u32::try_from(pid).expect("a process number"))
            .expect("the worker is running")
    }

    /// Waits until the worker's process has ended, polled and not timed.
    async fn until_the_worker_ends(&self, identity: &kr_protocol::identity::ProcessStartIdentity) {
        until("the worker's process to end", || {
            matches!(
                kr_ipc::identity::process_state(identity),
                kr_ipc::identity::ProcessState::Ended
            )
        })
        .await;
    }

    /// Waits until a capture of the repository is no longer turned away.
    async fn until_the_hold_is_granted(&self, what: &str) {
        until(what, || !self.hold_is_refused()).await;
    }
}

/// Waits for the refusal to reach its pause. The create is answered instead where no refusal
/// runs, and the case fails there, by this assertion.
async fn until_the_refusal_pauses(
    arrived: tokio::sync::oneshot::Receiver<()>,
    create: &mut tokio::task::JoinHandle<CreateAnswer>,
) {
    tokio::select! {
        reached = arrived => reached.expect("the refusal reached its pause"),
        answered = &mut *create => {
            panic!("the create was answered before any refusal reached its pause: {answered:?}")
        }
    }
}

/// A process held through a descriptor, so that a signal reaches that process and never one that
/// took its number: its identity is read before the descriptor is opened and again after. It is
/// continued when this is dropped, so that a failed assertion never leaves it stopped.
#[cfg(target_os = "linux")]
struct HeldProcess {
    descriptor: rustix::fd::OwnedFd,
}

#[cfg(target_os = "linux")]
impl HeldProcess {
    fn of(identity: &kr_protocol::identity::ProcessStartIdentity) -> Self {
        let raw = i32::try_from(identity.pid.get()).expect("a process number");
        let pid = rustix::process::Pid::from_raw(raw).expect("a valid process number");
        let held = || {
            kr_ipc::identity::process_start_identity(u32::try_from(raw).expect("a process number"))
                .is_ok_and(|now| now == *identity)
        };
        assert!(held(), "the process is the one the registry recorded");
        let descriptor = rustix::process::pidfd_open(pid, rustix::process::PidfdFlags::empty())
            .expect("the kernel gives a process descriptor");
        assert!(held(), "and it still is once the descriptor is open");
        Self { descriptor }
    }

    fn stop(&self) {
        rustix::process::pidfd_send_signal(&self.descriptor, rustix::process::Signal::STOP)
            .expect("the process is stopped");
    }
}

#[cfg(target_os = "linux")]
impl Drop for HeldProcess {
    fn drop(&mut self) {
        let _ = rustix::process::pidfd_send_signal(&self.descriptor, rustix::process::Signal::CONT);
    }
}

/// A specification that does not fit one control frame is refused when the claim has been
/// admitted: the create is told the launch failed, the row is `failed`, and nothing stays that
/// marks the session as live. The registration ends with the worker's process, and not before.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_specification_that_does_not_fit_is_refused_and_leaves_nothing_behind() {
    let refusing = a_host_that_refuses(std::time::Duration::from_secs(10)).await;
    let controller = &refusing.host.controller;
    let (arrived, release) = controller.pause_the_refusal_before_it_tells();
    controller.pad_the_next_specification(2 << 20);
    let token = kr_ipc::new_uuid();
    let (mut create, composed) = a_create_to_repeat(&refusing.host, token, &refusing.source).await;
    until_the_refusal_pauses(arrived, &mut create).await;

    assert_eq!(
        refusing.phase(),
        "failed",
        "the refusal wrote its row before it told the create"
    );
    assert!(!create.is_finished(), "the create has not been told yet");
    assert!(
        refusing.hold_is_refused(),
        "the session still counts as a writer while its worker's process lives"
    );
    let identity = refusing.the_workers_identity();
    #[cfg(target_os = "linux")]
    let worker = {
        let worker = HeldProcess::of(&identity);
        worker.stop();
        worker
    };
    release.send(()).expect("the refusal goes on");
    let told = create
        .await
        .expect("the create's task ends")
        .expect_err("the create is told its launch was refused");
    assert_eq!(told.code, ErrorCode::ResourceUnavailable, "{told:?}");
    assert_eq!(refusing.phase(), "failed");
    #[cfg(target_os = "linux")]
    {
        assert!(
            matches!(
                kr_ipc::identity::process_state(&identity),
                kr_ipc::identity::ProcessState::Running
            ),
            "the stopped worker's process has not ended"
        );
        assert!(
            refusing.hold_is_refused(),
            "the registration stands until the process has ended"
        );
        drop(worker);
    }
    refusing.until_the_worker_ends(&identity).await;
    refusing
        .until_the_hold_is_granted("the registration to end with the worker's process")
        .await;

    let repeat = the_create_again(&refusing.host, &composed)
        .await
        .expect_err("a repeat of a refused create is told it failed");
    assert_eq!(repeat.code, ErrorCode::ResourceUnavailable, "{repeat:?}");
}

/// A refusal that goes on after its create has stopped waiting still ends the registration when
/// the worker's process has ended, and the create is not told twice.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refusal_after_the_create_has_stopped_ends_the_registration_when_the_worker_has_ended() {
    let refusing = a_host_that_refuses(std::time::Duration::from_secs(3)).await;
    let controller = &refusing.host.controller;
    let (arrived, release) = controller.pause_the_refusal_before_it_tells();
    controller.pad_the_next_specification(2 << 20);
    let mut create = a_create_under(&refusing.host, kr_ipc::new_uuid(), &refusing.source);
    until_the_refusal_pauses(arrived, &mut create).await;
    let identity = refusing.the_workers_identity();
    #[cfg(target_os = "linux")]
    let worker = {
        let worker = HeldProcess::of(&identity);
        worker.stop();
        worker
    };
    let answered = create
        .await
        .expect("the create's task ends")
        .expect_err("a create that has waited its time is not told the launch");
    assert_eq!(answered.code, ErrorCode::OutcomeUnknown, "{answered:?}");
    release.send(()).expect("the refusal goes on");
    assert_eq!(refusing.phase(), "failed");
    #[cfg(target_os = "linux")]
    {
        assert!(
            refusing.hold_is_refused(),
            "the registration stands while the worker's process lives"
        );
        drop(worker);
    }
    refusing.until_the_worker_ends(&identity).await;
    refusing
        .until_the_hold_is_granted("the registration to end with the worker's process")
        .await;
}

/// A refusal keeps a fence a second claim wrote: the row stays `fenced`, the create is told, and
/// the registration stays, also once the worker's process has ended.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refusal_keeps_a_fence() {
    let refusing = a_host_that_refuses(std::time::Duration::from_secs(10)).await;
    let controller = &refusing.host.controller;
    let (claimed, resume) = controller.pause_rendezvous_after_claim();
    let (arrived, release) = controller.pause_the_refusal_before_it_tells();
    controller.pad_the_next_specification(2 << 20);
    let mut create = a_create_under(&refusing.host, kr_ipc::new_uuid(), &refusing.source);
    tokio::time::timeout(std::time::Duration::from_secs(60), claimed)
        .await
        .expect("the worker claimed its launch")
        .expect("the claim was committed");
    refusing.write("UPDATE reservations SET phase = 'fenced'");
    let identity = refusing.the_workers_identity();
    resume.send(()).expect("the rendezvous goes on");
    until_the_refusal_pauses(arrived, &mut create).await;
    assert_eq!(refusing.phase(), "fenced", "the refusal left the fence");
    release.send(()).expect("the refusal goes on");
    let told = create
        .await
        .expect("the create's task ends")
        .expect_err("the create is told");
    assert_eq!(told.code, ErrorCode::ResourceUnavailable, "{told:?}");
    assert_eq!(refusing.phase(), "fenced", "and the fence is still there");
    refusing.until_the_worker_ends(&identity).await;
    assert!(
        refusing.hold_is_refused(),
        "a fence has no end: the registration stays after the worker's process has ended"
    );
}

/// A registry that refuses the refusal's write leaves the row `claimed`: the create is told, a
/// repeat is told the outcome is unknown while its worker lives, and a list that finds the worker
/// ended closes the session as a crash.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refusal_whose_registry_write_fails_leaves_the_base_result() {
    let refusing = a_host_that_refuses(std::time::Duration::from_secs(10)).await;
    let controller = &refusing.host.controller;
    refusing.write(
        "CREATE TRIGGER refuse_failed BEFORE UPDATE OF phase ON reservations
         WHEN NEW.phase = 'failed'
         BEGIN SELECT RAISE(ABORT, 'refused by this test'); END;",
    );
    let (arrived, release) = controller.pause_the_refusal_before_it_tells();
    controller.pad_the_next_specification(2 << 20);
    let token = kr_ipc::new_uuid();
    let (mut create, composed) = a_create_to_repeat(&refusing.host, token, &refusing.source).await;
    until_the_refusal_pauses(arrived, &mut create).await;
    assert_eq!(refusing.phase(), "claimed", "the write was refused");
    let identity = refusing.the_workers_identity();
    let repeat = the_create_again(&refusing.host, &composed)
        .await
        .expect_err("a repeat while the worker lives has no answer yet");
    assert_eq!(repeat.code, ErrorCode::OutcomeUnknown, "{repeat:?}");
    release.send(()).expect("the refusal goes on");
    let told = create
        .await
        .expect("the create's task ends")
        .expect_err("the create is told");
    assert_eq!(told.code, ErrorCode::ResourceUnavailable, "{told:?}");
    refusing.until_the_worker_ends(&identity).await;
    let mut control = client(&refusing.host).await;
    let started = std::time::Instant::now();
    while refusing.phase() != "closed" {
        assert!(
            started.elapsed() < LIVENESS,
            "a list closed the session as a crash within {} s",
            LIVENESS.as_secs()
        );
        let _ = all_sessions(&mut control).await;
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(
        refusing.hold_is_refused(),
        "and the registration stays: a crash closure with no journal keeps it until a restart"
    );
}

/// A refusal's watch goes on past its first bound until the worker's process has ended.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refusal_goes_on_watching_past_the_first_bound_until_the_worker_ends() {
    let refusing = a_host_that_refuses(std::time::Duration::from_secs(10)).await;
    let controller = &refusing.host.controller;
    controller.set_closure_watch_bounds(
        std::time::Duration::from_millis(500),
        std::time::Duration::from_millis(100),
    );
    let (arrived, release) = controller.pause_the_refusal_before_it_tells();
    controller.pad_the_next_specification(2 << 20);
    let mut create = a_create_under(&refusing.host, kr_ipc::new_uuid(), &refusing.source);
    until_the_refusal_pauses(arrived, &mut create).await;
    let identity = refusing.the_workers_identity();
    #[cfg(target_os = "linux")]
    let worker = {
        let worker = HeldProcess::of(&identity);
        worker.stop();
        worker
    };
    release.send(()).expect("the refusal goes on");
    create
        .await
        .expect("the create's task ends")
        .expect_err("the create is told");
    until("the refusal's watch to pass its first bound", || {
        controller.watch_phases().past_the_first_bound >= 1
    })
    .await;
    #[cfg(target_os = "linux")]
    {
        assert!(
            matches!(
                kr_ipc::identity::process_state(&identity),
                kr_ipc::identity::ProcessState::Running
            ),
            "the worker's process is still running"
        );
        assert!(refusing.hold_is_refused(), "the registration stands");
        drop(worker);
    }
    refusing.until_the_worker_ends(&identity).await;
    refusing
        .until_the_hold_is_granted("the registration to end once the worker has ended")
        .await;
    until("the watch to finish", || {
        let phases = controller.watch_phases();
        phases.finished == phases.started
    })
    .await;
}

/// Every failure after the claim is undone the same way: the create is told the launch failed,
/// and the registration ends with the worker's process.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_failure_after_the_claim_is_undone() {
    use kr_controller::service::StepAfterTheClaim;
    for step in [
        StepAfterTheClaim::RecordedRequest,
        StepAfterTheClaim::ReadRequest,
        StepAfterTheClaim::Environment,
        StepAfterTheClaim::FirstAdmissions,
        StepAfterTheClaim::PrivacyState,
    ] {
        let refusing = a_host_that_refuses(std::time::Duration::from_secs(10)).await;
        refusing
            .host
            .controller
            .fail_the_next_step_after_the_claim(step);
        let told = a_create_under(&refusing.host, kr_ipc::new_uuid(), &refusing.source)
            .await
            .expect("the create's task ends")
            .expect_err("a create whose launch was undone is told so");
        assert_eq!(
            told.code,
            ErrorCode::ResourceUnavailable,
            "{step:?}: {told:?}"
        );
        assert_eq!(refusing.phase(), "failed", "{step:?}");
        refusing
            .until_the_hold_is_granted("the registration to end with the worker's process")
            .await;
        refusing.host.clients.abort();
    }
}

// The daemon's look at where a session starts, which it keeps open until the worker has reported.

/// The parameters of an invisible session that names no directory.
fn the_create_naming_no_directory(
    environment_id: EnvironmentId,
) -> kr_protocol::session::SessionCreateParams {
    kr_protocol::session::SessionCreateParams {
        cwd: Nullable::null(),
        ..the_create_in(environment_id, Path::new("/"))
    }
}

/// Waits for the rendezvous to reach its pause after the claim. The create is answered instead
/// where it does not, and the case fails there.
async fn until_the_claim_pauses(
    claimed: tokio::sync::oneshot::Receiver<()>,
    create: &mut tokio::task::JoinHandle<CreateAnswer>,
) {
    tokio::select! {
        reached = claimed => reached.expect("the rendezvous reached its pause"),
        answered = &mut *create => {
            panic!("the create was answered before the rendezvous reached its pause: {answered:?}")
        }
    }
}

impl Refusing {
    /// The session the daemon made its one reservation for.
    fn the_session(&self) -> kr_protocol::ids::SessionId {
        let bytes: Vec<u8> =
            rusqlite::Connection::open(self.host._temp.environment().registry_database())
                .expect("opens the registry")
                .query_row("SELECT session_id FROM reservations", [], |row| row.get(0))
                .expect("the one reservation");
        kr_protocol::ids::SessionId::new(Uuid::from_bytes(bytes.try_into().expect("sixteen bytes")))
    }

    /// The identity of each directory the daemon still holds open for the look that placed the
    /// session, nearest first.
    fn held_directories(&self) -> Vec<kr_transfer::ObjectIdentity> {
        self.host
            .controller
            .project()
            .service()
            .holds()
            .directories_held(self.the_session())
    }

    /// The chain of `directory` as the daemon reads it now.
    fn chain_of(&self, directory: &Path) -> Vec<kr_transfer::ObjectIdentity> {
        self.host
            .controller
            .project()
            .service()
            .directory_chain(directory)
            .expect("the folder can be looked at")
    }

    /// Why a capture of the repository is turned away now, if it is.
    fn why_a_hold_is_refused(&self) -> Option<kr_project::holds::Refusal> {
        let service = Arc::clone(self.host.controller.project().service());
        let opened = service
            .open_workspace_repository(self.tree)
            .expect("the worktree opens")
            .identity();
        service
            .hold_workspace(self.tree, opened.work_tree, opened.git_dir)
            .expect("the records read")
            .err()
    }

    /// A folder outside every repository, made under the host's work folder.
    fn a_folder_outside_every_repository(&self, name: &str) -> PathBuf {
        let folder = self.host.work().join("outside").join(name);
        std::fs::create_dir_all(&folder).expect("the folder is made");
        folder
    }

    /// A link that leads into the user's own checkout, which the repository's captures hold, and
    /// the folder it leads to.
    fn a_link_into_the_checkout(&self) -> (PathBuf, PathBuf) {
        let inside = self.source.join("inside");
        std::fs::create_dir_all(&inside).expect("the folder is made");
        let link = self.host.work().join("link");
        std::os::unix::fs::symlink(&inside, &link).expect("the link is made");
        (inside, link)
    }
}

/// KR-REQ-14.32: a name that leads somewhere else after the host's look is refused, and the
/// session it would have started binds no hold: the worker finds a folder other than the one the
/// host placed the session by, and starts nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_name_that_changed_after_the_hosts_look_is_refused_and_binds_no_hold() {
    let refusing = a_host_that_refuses(std::time::Duration::from_secs(20)).await;
    let (_inside, link) = refusing.a_link_into_the_checkout();
    let elsewhere = refusing.host.work().join("tree");
    let (claimed, resume) = refusing.host.controller.pause_rendezvous_after_claim();
    let mut create = a_create_under(&refusing.host, kr_ipc::new_uuid(), &link);
    until_the_claim_pauses(claimed, &mut create).await;

    std::fs::remove_file(&link).expect("the link is taken away");
    std::os::unix::fs::symlink(&elsewhere, &link).expect("the link leads elsewhere");
    resume.send(()).expect("the rendezvous goes on");
    let told = create
        .await
        .expect("the create's task ends")
        .expect_err("a start that moved after the host's look is refused");
    assert_eq!(told.code, ErrorCode::ResourceUnavailable, "{told:?}");
    refusing
        .until_the_hold_is_granted("the registration of the refused start to end")
        .await;
    assert_eq!(
        refusing.why_a_hold_is_refused(),
        None,
        "no session is bound where the name now leads"
    );
    refusing.host.clients.abort();
}

/// KR-REQ-14.32: control for the case above. With no change after the look, the create succeeds
/// and the session counts where the link led.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_start_through_a_link_that_stays_puts_the_session_where_it_leads() {
    let refusing = a_host_that_refuses(std::time::Duration::from_secs(20)).await;
    let (_inside, link) = refusing.a_link_into_the_checkout();
    let (claimed, resume) = refusing.host.controller.pause_rendezvous_after_claim();
    let mut create = a_create_under(&refusing.host, kr_ipc::new_uuid(), &link);
    until_the_claim_pauses(claimed, &mut create).await;
    resume.send(()).expect("the rendezvous goes on");
    create
        .await
        .expect("the create's task ends")
        .expect("a start that did not move succeeds");
    assert_eq!(
        refusing.why_a_hold_is_refused(),
        Some(kr_project::holds::Refusal::SessionsBound(1)),
        "the session is bound where the link led"
    );
    refusing.host.clients.abort();
}

/// KR-REQ-14.32: a start folder that is moved into a repository, with a link left at its old
/// name, is refused: its own identity is unchanged and the folder above it is not.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_start_folder_moved_into_a_repository_before_the_workers_open_is_refused() {
    let refusing = a_host_that_refuses(std::time::Duration::from_secs(20)).await;
    let outside = refusing.a_folder_outside_every_repository("moving");
    let moved_to = refusing.source.join("moved");
    let (claimed, resume) = refusing.host.controller.pause_rendezvous_after_claim();
    let mut create = a_create_under(&refusing.host, kr_ipc::new_uuid(), &outside);
    until_the_claim_pauses(claimed, &mut create).await;

    std::fs::rename(&outside, &moved_to).expect("the folder is moved into the repository");
    std::os::unix::fs::symlink(&moved_to, &outside).expect("a link is left at its old name");
    resume.send(()).expect("the rendezvous goes on");
    let told = create
        .await
        .expect("the create's task ends")
        .expect_err("a start folder that moved is refused");
    assert_eq!(told.code, ErrorCode::ResourceUnavailable, "{told:?}");
    refusing
        .until_the_hold_is_granted("the registration of the refused start to end")
        .await;
    assert_eq!(
        refusing.why_a_hold_is_refused(),
        None,
        "no session is bound in the repository"
    );
    refusing.host.clients.abort();
}

/// KR-REQ-14.32: control. A start folder that is removed after the host's look fails the create
/// with the open's own failure, and nothing is bound.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_start_folder_removed_after_the_look_fails_the_create_and_binds_nothing() {
    let refusing = a_host_that_refuses(std::time::Duration::from_secs(20)).await;
    let outside = refusing.a_folder_outside_every_repository("vanishing");
    let (claimed, resume) = refusing.host.controller.pause_rendezvous_after_claim();
    let mut create = a_create_under(&refusing.host, kr_ipc::new_uuid(), &outside);
    until_the_claim_pauses(claimed, &mut create).await;

    std::fs::remove_dir(&outside).expect("the folder is removed");
    resume.send(()).expect("the rendezvous goes on");
    let told = create
        .await
        .expect("the create's task ends")
        .expect_err("a start folder that is gone fails the create");
    assert_eq!(told.code, ErrorCode::ResourceUnavailable, "{told:?}");
    refusing
        .until_the_hold_is_granted("the registration of the failed start to end")
        .await;
    assert_eq!(refusing.why_a_hold_is_refused(), None, "nothing is bound");
    refusing.host.clients.abort();
}

/// KR-REQ-14.32: a start the daemon cannot verify counts against every hold before anything runs,
/// and the worker is sent no chain to compare.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_start_that_cannot_be_verified_is_unknown_before_anything_runs() {
    let refusing = a_host_that_refuses(std::time::Duration::from_secs(20)).await;
    let outside = refusing.a_folder_outside_every_repository("unverifiable");
    let controller = &refusing.host.controller;
    controller.treat_starts_as_unverifiable();
    controller.record_the_next_specification();
    let (claimed, resume) = controller.pause_rendezvous_after_claim();
    let mut create = a_create_under(&refusing.host, kr_ipc::new_uuid(), &outside);
    until_the_claim_pauses(claimed, &mut create).await;

    assert_eq!(
        refusing.why_a_hold_is_refused(),
        Some(kr_project::holds::Refusal::SessionsUnplaced(1)),
        "a start that cannot be verified counts against every hold"
    );
    assert!(
        refusing.held_directories().is_empty(),
        "no directory is kept for a start that is not placed"
    );
    resume.send(()).expect("the rendezvous goes on");
    create
        .await
        .expect("the create's task ends")
        .expect("the worker starts as it always did, by the request's own name");
    let specification = controller
        .the_recorded_specification()
        .expect("a specification was made");
    assert!(
        specification.start_chain.is_none(),
        "the worker is sent no chain for a start that is not placed"
    );
    refusing.host.clients.abort();
}

/// KR-REQ-14.32: a start whose look fails on a step of the climb is unknown in the same way, no
/// directory is kept, no chain is sent, and the create goes on and starts.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_start_whose_look_fails_is_unknown_and_the_create_goes_on() {
    let refusing = a_host_that_refuses(std::time::Duration::from_secs(20)).await;
    let outside = refusing.a_folder_outside_every_repository("unreadable");
    let start = refusing.chain_of(&outside)[0];
    let _failing = kr_transfer::authority::testing::fail_a_climb_step(start, 0);
    let controller = &refusing.host.controller;
    controller.record_the_next_specification();
    let (claimed, resume) = controller.pause_rendezvous_after_claim();
    let mut create = a_create_under(&refusing.host, kr_ipc::new_uuid(), &outside);
    until_the_claim_pauses(claimed, &mut create).await;

    assert_eq!(
        refusing.why_a_hold_is_refused(),
        Some(kr_project::holds::Refusal::SessionsUnplaced(1)),
        "a start whose look failed counts against every hold"
    );
    assert!(refusing.held_directories().is_empty(), "nothing is kept");
    resume.send(()).expect("the rendezvous goes on");
    create
        .await
        .expect("the create's task ends")
        .expect("the create goes on and starts as it always did");
    let specification = controller
        .the_recorded_specification()
        .expect("a specification was made");
    assert!(
        specification.start_chain.is_none(),
        "no chain is sent for a start whose look failed"
    );
    refusing.host.clients.abort();
}

/// KR-REQ-14.32: a session that names no directory is expected in the default that both sides
/// read: the specification carries no `cwd` and the chain of that default, and a hold on a
/// repository is granted as before.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_start_with_no_directory_is_expected_to_start_in_the_shared_default() {
    let refusing = a_host_that_refuses(std::time::Duration::from_secs(20)).await;
    let controller = &refusing.host.controller;
    controller.record_the_next_specification();
    a_create_of(
        &refusing.host,
        kr_ipc::new_uuid(),
        the_create_naming_no_directory(refusing.host.environment_id),
    )
    .await
    .expect("the create's task ends")
    .expect("the create succeeds");
    let specification = controller
        .the_recorded_specification()
        .expect("a specification was made");
    assert!(
        specification.create.cwd.0.is_none(),
        "no cwd is sent for a start that named none"
    );
    let default =
        kr_transfer::default_start_directory().expect("the system names the default start");
    let expected: Vec<_> = refusing
        .chain_of(&default)
        .into_iter()
        .map(kr_transfer::wire_identity)
        .collect();
    assert_eq!(
        specification.start_chain,
        Some(expected),
        "the chain sent is the chain of the shared default"
    );
    assert_eq!(
        refusing.why_a_hold_is_refused(),
        None,
        "a session at the root counts nowhere"
    );
    refusing.host.clients.abort();
}

/// KR-REQ-14.32: the daemon keeps one directory open for each element of the chain it placed a
/// session by, each with that element's identity, from the look until the worker has reported or
/// the create has ended, however it ended.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_daemons_look_is_held_until_the_worker_has_reported_or_the_create_stops_waiting() {
    let wait = std::time::Duration::from_secs(20);

    // Until the worker has reported.
    {
        let refusing = a_host_that_refuses(wait).await;
        let (claimed, resume) = refusing.host.controller.pause_rendezvous_after_claim();
        let mut create = a_create_under(&refusing.host, kr_ipc::new_uuid(), &refusing.source);
        until_the_claim_pauses(claimed, &mut create).await;
        let chain = refusing.chain_of(&refusing.source);
        assert!(chain.len() > 1, "the start has folders above it");
        assert_eq!(
            refusing.held_directories(),
            chain,
            "at the pause the daemon holds one directory for each element of the chain, each with \
             that element's identity"
        );
        resume.send(()).expect("the rendezvous goes on");
        create
            .await
            .expect("the create's task ends")
            .expect("the create succeeds");
        assert!(
            refusing.held_directories().is_empty(),
            "the worker's report released the look"
        );
        refusing.host.clients.abort();
    }

    // A create that is dropped at the pause.
    {
        let refusing = a_host_that_refuses(wait).await;
        let (claimed, resume) = refusing.host.controller.pause_rendezvous_after_claim();
        let mut create = a_create_under(&refusing.host, kr_ipc::new_uuid(), &refusing.source);
        until_the_claim_pauses(claimed, &mut create).await;
        assert_eq!(
            refusing.held_directories(),
            refusing.chain_of(&refusing.source),
            "the look is held at the pause"
        );
        create.abort();
        until("the look to close with the create that was dropped", || {
            refusing.held_directories().is_empty()
        })
        .await;
        drop(resume);
        refusing.host.clients.abort();
    }

    // An error of the record of the launch, which comes after the registration is kept.
    {
        let refusing = a_host_that_refuses(wait).await;
        refusing.host.controller.fail_the_next_record_launch();
        a_create_under(&refusing.host, kr_ipc::new_uuid(), &refusing.source)
            .await
            .expect("the create's task ends")
            .expect_err("a launch that cannot be recorded fails the create");
        assert!(
            refusing.held_directories().is_empty(),
            "the error of the record released the look"
        );
        refusing.host.clients.abort();
    }

    // A rendezvous that fails.
    {
        let refusing = a_host_that_refuses(wait).await;
        refusing.host.controller.fail_the_next_step_after_the_claim(
            kr_controller::service::StepAfterTheClaim::Environment,
        );
        a_create_under(&refusing.host, kr_ipc::new_uuid(), &refusing.source)
            .await
            .expect("the create's task ends")
            .expect_err("a rendezvous that fails fails the create");
        assert!(
            refusing.held_directories().is_empty(),
            "the failed rendezvous released the look"
        );
        refusing.host.clients.abort();
    }

    // A specification that does not fit.
    {
        let refusing = a_host_that_refuses(wait).await;
        refusing.host.controller.pad_the_next_specification(2 << 20);
        a_create_under(&refusing.host, kr_ipc::new_uuid(), &refusing.source)
            .await
            .expect("the create's task ends")
            .expect_err("a specification that does not fit fails the create");
        assert!(
            refusing.held_directories().is_empty(),
            "the refusal released the look"
        );
        refusing.host.clients.abort();
    }
}

/// KR-REQ-14.32: a create that stops waiting after the launch releases the look and keeps the
/// registration: the worker may still run.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_timeout_after_the_launch_releases_the_look_and_keeps_the_registration() {
    let refusing = a_host_that_refuses(std::time::Duration::from_secs(3)).await;
    let (claimed, resume) = refusing.host.controller.pause_rendezvous_after_claim();
    let mut create = a_create_under(&refusing.host, kr_ipc::new_uuid(), &refusing.source);
    until_the_claim_pauses(claimed, &mut create).await;
    assert_eq!(
        refusing.held_directories(),
        refusing.chain_of(&refusing.source),
        "the look is held while the create waits"
    );
    create
        .await
        .expect("the create's task ends")
        .expect_err("a create that waits past its bound is told the launch is not known");
    assert!(
        refusing.held_directories().is_empty(),
        "the create stopped waiting and released the look"
    );
    assert_eq!(
        refusing.why_a_hold_is_refused(),
        Some(kr_project::holds::Refusal::SessionsBound(1)),
        "the worker may still run, so the registration stands"
    );
    drop(resume);
    refusing.host.clients.abort();
}

/// KR-REQ-14.32: the daemon compares the worker's chain while it still holds the directories of its
/// own look, element by element.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_daemons_compare_runs_while_the_hold_exists() {
    let refusing = a_host_that_refuses(std::time::Duration::from_secs(20)).await;
    let controller = &refusing.host.controller;
    controller.read_the_held_directories_at_the_next_compare();
    a_create_under(&refusing.host, kr_ipc::new_uuid(), &refusing.source)
        .await
        .expect("the create's task ends")
        .expect("the create succeeds");
    assert_eq!(
        controller.the_directories_read_at_the_compare(),
        Some(refusing.chain_of(&refusing.source)),
        "at the compare the daemon held the directory of each element of the chain"
    );
    refusing.host.clients.abort();
}

/// KR-REQ-14.32: a specification that only the chain makes too large is refused like any other,
/// and the daemon's look is held until the create ends. The request is sized with the codec that
/// writes the frame: it fits without the chain and does not fit with it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_specification_that_the_chain_makes_too_large_is_refused_like_any_other() {
    let length = kr_controller::catalogue::integrations::launch_frame_length;
    // The probe: what a specification of this daemon is, with the chain and without it.
    let probe = a_host_that_refuses(std::time::Duration::from_secs(20)).await;
    probe.host.controller.record_the_next_specification();
    a_create_under(&probe.host, kr_ipc::new_uuid(), &probe.source)
        .await
        .expect("the probe's task ends")
        .expect("the probe create succeeds");
    let with_chain = probe
        .host
        .controller
        .the_recorded_specification()
        .expect("a specification was made");
    probe.host.clients.abort();
    let mut without_chain = with_chain.clone();
    without_chain.start_chain = None;
    let bare = length(&without_chain).expect("the specification fits without the chain");
    let chain_bytes = length(&with_chain).expect("the probe fits") - bare;
    assert!(chain_bytes > 0, "the specification carries the chain");

    // The largest working directory that still fits without the chain, less half the chain.
    let fits = |chain: bool, bytes: usize| {
        let mut specification = if chain {
            with_chain.clone()
        } else {
            without_chain.clone()
        };
        specification.create.cwd = Nullable::some("x".repeat(bytes));
        length(&specification).is_some()
    };
    let (mut low, mut high) = (0, 2 << 20);
    while high - low > 1 {
        let middle = low + (high - low) / 2;
        if fits(false, middle) {
            low = middle;
        } else {
            high = middle;
        }
    }
    let padding = low - chain_bytes / 2;
    assert!(fits(false, padding), "it fits without the chain");
    assert!(!fits(true, padding), "it does not fit with the chain");

    let refusing = a_host_that_refuses(std::time::Duration::from_secs(20)).await;
    let controller = &refusing.host.controller;
    let (arrived, release) = controller.pause_the_refusal_before_it_tells();
    controller.pad_the_next_specification(padding);
    let mut create = a_create_under(&refusing.host, kr_ipc::new_uuid(), &refusing.source);
    until_the_refusal_pauses(arrived, &mut create).await;
    assert_eq!(refusing.phase(), "failed", "the refusal wrote its row");
    assert_eq!(
        refusing.held_directories(),
        refusing.chain_of(&refusing.source),
        "the look is held until the create ends"
    );
    release.send(()).expect("the refusal goes on");
    let told = create
        .await
        .expect("the create's task ends")
        .expect_err("the create is told its launch was refused");
    assert_eq!(told.code, ErrorCode::ResourceUnavailable, "{told:?}");
    assert!(refusing.held_directories().is_empty(), "nothing is held");
    refusing
        .until_the_hold_is_granted("the registration to end with the worker's process")
        .await;
    refusing.host.clients.abort();
}
