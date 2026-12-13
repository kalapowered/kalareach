//! The catalogue's admissions and the workers this daemon hosts.
//!
//! A real daemon launches real workers here, through the platform's own supervisor, and hands each
//! its plugin admissions: the first snapshot with its specification, and every later one as a
//! round on its authority connection. What these tests watch is the member set the catalogue's
//! reclaim asks: a worker is pending until it answers a round at the current admission revision,
//! it leaves when its session closes or its process is known to have ended, and a worker the host
//! stopped trusting is never sent a round. `plugin.list` counts only from reports its own refresh
//! received, so its counts are known exactly when every member answered at the revision it
//! renders.
//!
//! A worker that cannot answer is one this test has stopped with a signal, after checking that the
//! process is still the one the daemon started; it is resumed before the test lets go of it.
//! Everything a launched process opens is on the internal disk, under the test's own tree.

#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use kr_controller::service::{Controller, ControllerSetup};
use kr_controller::supervision::{LaunchOutcome, WorkerLaunch, WorkerSupervisor};
use kr_crypto::store::{StoreSelection, open_store_in};
use kr_ipc::client::LocalClient;
use kr_ipc::endpoint::{Connection, Listener};
use kr_ipc::framed::split;
use kr_ipc::identity::ProcessState;
use kr_ipc::testing::started_environment::StartedEnvironment;
use kr_ipc::verify::{ControllerIdentity, WorkerIdentity};
use kr_plugin_catalogue::transport::RepositoryTransport;
use kr_plugin_catalogue::{
    CapabilityCeiling, Catalogue, Enrolment, InstallationGrant, RepositoryId, RepositoryKind,
};
use kr_protocol::admission::{LiveRelease, ReleaseOrigin};
use kr_protocol::catalogue as wire;
use kr_protocol::envelope::{ActionTarget, ControlFrame};
use kr_protocol::frame::StreamKind;
use kr_protocol::hello::PROTOCOL_VERSION;
use kr_protocol::identity::ProcessStartIdentity;
use kr_protocol::ids::{
    ActionId, BuildId, EnvironmentId, PluginId, PublisherId, SessionEpoch, SessionId,
};
use kr_protocol::local::{LocalClientKind, LocalHello};
use kr_protocol::method::Method;
use kr_protocol::scalars::{Nullable, U64};
use kr_protocol::session::{Presentation, SessionCreateParams, SessionCreateResult, ShellMode};
use kr_protocol::worker::ReservationId;

mod teardown;

/// The catalogue's own builder of signed generations, for a release whose manifest names another
/// platform. This suite uses one of its helpers.
#[allow(dead_code)]
#[path = "../../kr-plugin-catalogue/tests/support/mod.rs"]
mod generations;

/// How long a test waits for something the daemon does on its own: a round after a worker is
/// recorded, the pass a change asks for, a closure. Generous, because a loaded machine is slow and
/// none of these is timed by the product itself.
const PATIENCE: Duration = Duration::from_secs(40);

/// How long a case may hold the daemon's own pass inside its computation before the pass's bound
/// (five seconds, which the product sets and a case cannot lengthen) may have ended that
/// computation. A case that holds it longer fails with its own words and does not run the
/// sequence it names.
const HOLD_WITHIN_PASS_BOUND: Duration = Duration::from_secs(3);

/// How long after a pass began a case may let go of a computation it holds inside that pass. The
/// pass's bound runs from the pass's own start, and a hold begins after whatever the computation
/// did before it, so a case that holds a computation measures from the pass's start: half a
/// second short of the five seconds that the product sets, which is what the release needs to
/// reach the computation before its bound may end it.
const PASS_BOUND_FROM_ITS_START: Duration = Duration::from_millis(4500);

/// The variable that makes a placed copy of this binary a program a person starts in a session:
/// it sleeps for as many seconds as it names.
const STAND_IN: &str = "KR_BINDING_STAND_IN";

/// The variable that names a file the stand-in writes its process identifier to once it runs.
const STAND_IN_RUNNING: &str = "KR_BINDING_STAND_IN_RUNNING";

/// The stand-in program's body. Run by the test harness with nothing set, it does nothing.
#[test]
fn the_stand_in_program() {
    if let Ok(seconds) = std::env::var(STAND_IN) {
        if let Some(running) = std::env::var_os(STAND_IN_RUNNING) {
            std::fs::write(running, std::process::id().to_string()).expect("says it is running");
        }
        std::thread::sleep(Duration::from_secs(seconds.parse().unwrap_or(60)));
    }
}

fn build() -> BuildId {
    BuildId::new("kr-test/0").expect("a build identifier")
}

/// The package the development catalogue publishes and every test here installs and enables.
fn plugin() -> PluginId {
    PluginId::new("kalareach/example-declarative").expect("an identifier")
}

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/plugins/catalogue/development")
}

/// Returns the worker binary beside this test's own.
fn worker_beside_this_test() -> PathBuf {
    let mut directory = std::env::current_exe().expect("the test binary");
    directory.pop();
    if directory.file_name().is_some_and(|name| name == "deps") {
        directory.pop();
    }
    let worker = directory.join("kr-worker");
    assert!(
        worker.is_file(),
        "this test starts worker processes and there is none at {}; build it with \
         `cargo build -p kr-worker`, or run the whole workspace's tests, which build it",
        worker.display()
    );
    worker
}

fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).expect("a destination");
    let mut stack = vec![from.to_path_buf()];
    while let Some(path) = stack.pop() {
        for entry in std::fs::read_dir(&path).expect("readable").flatten() {
            let source = entry.path();
            if source.is_dir() {
                stack.push(source);
                continue;
            }
            let relative = source.strip_prefix(from).expect("inside the tree");
            let destination = to.join(relative);
            std::fs::create_dir_all(destination.parent().expect("a parent")).expect("writable");
            std::fs::copy(&source, &destination).expect("copyable");
        }
    }
}

fn directory_url(path: &Path) -> url::Url {
    url::Url::from_directory_path(std::fs::canonicalize(path).expect("an existing directory"))
        .expect("an absolute path")
}

/// One worker the daemon asked the supervisor for.
#[derive(Clone, Debug)]
struct Launched {
    reservation_id: ReservationId,
    session_id: SessionId,
    process: Option<ProcessStartIdentity>,
}

/// The tree's own supervisor, recording what it started.
#[derive(Debug)]
struct Recording {
    inner: Box<dyn WorkerSupervisor>,
    launched: Arc<Mutex<Vec<Launched>>>,
}

impl WorkerSupervisor for Recording {
    fn start(&self, launch: &WorkerLaunch) -> LaunchOutcome {
        let outcome = self.inner.start(launch);
        let process = match &outcome {
            LaunchOutcome::Started(identity) => Some(identity.clone()),
            _ => None,
        };
        self.launched
            .lock()
            .expect("the record is not poisoned")
            .push(Launched {
                reservation_id: launch.reservation_id,
                session_id: launch.session_id,
                process,
            });
        outcome
    }

    fn describe(&self) -> &'static str {
        "the platform's supervisor, recording what it starts"
    }
}

/// A daemon hosting real workers, with the example package installed and enabled.
struct Hosted {
    controller: Option<Arc<Controller>>,
    serving: Vec<tokio::task::JoinHandle<kr_controller::error::Result<()>>>,
    endpoint: kr_ipc::paths::Endpoint,
    environment_id: EnvironmentId,
    worker: PathBuf,
    launched: Arc<Mutex<Vec<Launched>>>,
    /// The example package's installed release.
    example: LiveRelease,
    /// The second catalogue's package's installed release, where this daemon holds a second
    /// catalogue.
    second: Option<LiveRelease>,
    _repository: tempfile::TempDir,
    /// Last, so it goes last: it ends every worker the daemon started.
    tree: teardown::Tree,
}

impl Hosted {
    async fn start() -> Self {
        Self::start_from(&fixture(), true).await
    }

    /// A daemon whose repository publishes what `source` holds, with the example package installed
    /// and enabled from it. Where `workers` is false there is no worker program, for a test that
    /// starts no session.
    async fn start_from(source: &Path, workers: bool) -> Self {
        Self::start_with(source, workers, false).await
    }

    /// [`Self::start`] with a second catalogue enrolled, whose package is installed and enabled
    /// too: the example package's and the second's come through two enrolments.
    async fn start_with_second() -> Self {
        Self::start_with(&fixture(), true, true).await
    }

    async fn start_with(source: &Path, workers: bool, second: bool) -> Self {
        let tree = teardown::Tree::create();
        let worker = tree.root().join("kr-worker");
        if workers {
            // On the internal disk, and started once here, where nothing is timed.
            kr_ipc::testing::place_and_start_once(
                &worker_beside_this_test(),
                &worker,
                &["--version"],
            );
        }
        let repository = tempfile::tempdir().expect("a directory on the internal disk");
        let published = repository.path().join("development");
        copy_tree(source, &published);
        let example = install_from(&tree, "development", &published, &plugin()).await;
        let second = if second {
            Some(install_the_second(&tree, repository.path()).await)
        } else {
            None
        };
        let environment = tree.environment();
        let mut hosted = Self {
            controller: None,
            serving: Vec::new(),
            endpoint: environment.controller_endpoint().expect("an endpoint"),
            environment_id: tree.environment_id(),
            worker,
            launched: Arc::default(),
            example,
            second,
            _repository: repository,
            tree,
        };
        hosted.run().await;
        hosted
    }

    /// Starts the daemon on the tree, serving its clients and its workers' rendezvous.
    async fn run(&mut self) {
        let environment = self.tree.environment();
        let environment_id = self.environment_id;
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
            boot_identity: kr_ipc::identity::boot_identity().expect("a boot identity"),
            supervisor: Box::new(Recording {
                inner: self.tree.supervisor(kr_controller::supervision::detect(
                    &self.tree.environment(),
                    &self.worker,
                )),
                launched: Arc::clone(&self.launched),
            }),
            worker_program: self.worker.clone(),
            build_id: build(),
            release: "0".to_owned(),
            shell_packages: None,
            terminal: Box::new(kr_controller::supervision::NoTerminal),
        })
        .await
        .expect("the daemon starts");
        // Its sessions run a login shell: they are given a home inside the tree, not the person's.
        controller
            .set_host_environment(StartedEnvironment::within(self.tree.root()).host_variables());
        let listener = Listener::bind(&self.endpoint).expect("binds the endpoint");
        self.serving.push(tokio::spawn(
            Arc::clone(&controller).serve_clients(listener),
        ));
        let rendezvous = Listener::bind(&environment.rendezvous_endpoint().expect("an endpoint"))
            .expect("binds the rendezvous");
        self.serving.push(tokio::spawn(
            Arc::clone(&controller).serve_rendezvous(rendezvous),
        ));
        self.controller = Some(controller);
    }

    /// Stops the daemon and starts another on the same tree, the way a restart of the host does:
    /// every durable record stays, nothing held in memory does, and the workers go on running.
    async fn restart(&mut self) {
        self.restart_after(|_| ()).await;
    }

    /// [`Self::restart`], with `between` run once the daemon has stopped and before the next one
    /// starts: the workers are still running, and nothing holds the environment's records.
    async fn restart_after(&mut self, between: impl FnOnce(&kr_ipc::paths::EnvironmentPaths)) {
        for serving in self.serving.drain(..) {
            serving.abort();
            let _ = serving.await;
        }
        let controller = self.controller.take().expect("a daemon");
        let deadline = tokio::time::Instant::now() + PATIENCE;
        while Arc::strong_count(&controller) > 1 {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the stopped daemon is still held in {} places",
                Arc::strong_count(&controller) - 1
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        drop(controller);
        between(&self.tree.environment());
        self.run().await;
    }

    fn controller(&self) -> &Arc<Controller> {
        self.controller.as_ref().expect("a daemon")
    }

    async fn client(&self) -> LocalClient {
        LocalClient::connect(&self.endpoint, LocalClientKind::Cli, build())
            .await
            .expect("connects")
    }

    fn target(&self, session: Option<(SessionId, SessionEpoch)>) -> ActionTarget {
        ActionTarget {
            environment_id: self.environment_id,
            session_id: Nullable::from(session.map(|(session_id, _)| session_id)),
            session_epoch: Nullable::from(session.map(|(_, epoch)| epoch)),
            application_instance_id: Nullable::null(),
            agent_binding_revision: Nullable::null(),
        }
    }

    /// Creates a session with a real worker, and returns it once it is live.
    async fn session(&self) -> SessionCreateResult {
        self.client()
            .await
            .mutate(
                Method::SessionCreate,
                ActionId::new(kr_ipc::new_uuid()),
                self.target(None),
                &SessionCreateParams {
                    environment_id: self.environment_id,
                    presentation: Presentation::Invisible,
                    shell: Nullable::some("/bin/sh".to_owned()),
                    shell_mode: ShellMode::NativeCompat,
                    cwd: Nullable::some(self.tree.root().display().to_string()),
                    dimensions: Nullable::null(),
                    worker_profile: kr_protocol::identity::WorkerProfile::HeadlessUser,
                    environment_snapshot: Vec::new(),
                    palette: Nullable::null(),
                    launch_profile: kr_protocol::session::LaunchProfile::default(),
                    terminal: Nullable::null(),
                },
            )
            .await
            .expect("reaches the daemon")
            .expect("the session is created")
            .to_typed()
            .expect("decodes")
    }

    async fn close(&self, created: &SessionCreateResult) {
        let session = &created.session;
        let _: kr_protocol::session::SessionCloseResult = self
            .client()
            .await
            .mutate(
                Method::SessionClose,
                ActionId::new(kr_ipc::new_uuid()),
                self.target(Some((session.session_id, session.session_epoch))),
                &kr_protocol::session::SessionCloseParams {
                    session_id: session.session_id,
                },
            )
            .await
            .expect("reaches the daemon")
            .expect("closes")
            .to_typed()
            .expect("decodes");
    }

    /// Returns true while `session_id` is listed among the sessions that are not closed.
    async fn listed(&self, session_id: SessionId) -> bool {
        let listed: kr_protocol::session::SessionListResult = self
            .client()
            .await
            .request(
                Method::SessionList,
                &kr_protocol::session::SessionListParams {
                    environment_id: Nullable::some(self.environment_id),
                    include_closed: false,
                },
            )
            .await
            .expect("reaches the daemon")
            .expect("lists")
            .to_typed()
            .expect("decodes");
        listed
            .sessions
            .iter()
            .any(|session| session.session_id == session_id)
    }

    /// Makes one change that raises the admission revision, through the daemon's own endpoint.
    async fn change(&self, method: Method) {
        let params = wire::PluginEnableParams {
            environment_id: self.environment_id,
            plugin_id: plugin(),
        };
        self.client()
            .await
            .mutate(
                method,
                ActionId::new(kr_ipc::new_uuid()),
                self.target(None),
                &params,
            )
            .await
            .expect("reaches the daemon")
            .expect("the change commits");
    }

    /// Removes the example package, and returns how many live bindings the removal counted.
    async fn remove(&self) -> Nullable<U64> {
        let removed: wire::PluginRemoveResult = self
            .client()
            .await
            .mutate(
                Method::PluginRemove,
                ActionId::new(kr_ipc::new_uuid()),
                self.target(None),
                &wire::PluginRemoveParams {
                    environment_id: self.environment_id,
                    plugin_id: plugin(),
                },
            )
            .await
            .expect("reaches the daemon")
            .expect("removed")
            .to_typed()
            .expect("decodes");
        removed.affected_bindings
    }

    /// The example package as `plugin.list` reports it now.
    async fn summary(&self) -> wire::PluginSummary {
        self.summary_of(&plugin()).await
    }

    /// `plugin` as `plugin.list` reports it now.
    async fn summary_of(&self, plugin: &PluginId) -> wire::PluginSummary {
        let listed: wire::PluginListResult = self
            .client()
            .await
            .request(
                Method::PluginList,
                &wire::PluginListParams {
                    environment_id: self.environment_id,
                },
            )
            .await
            .expect("reaches the daemon")
            .expect("listed")
            .to_typed()
            .expect("decodes");
        listed
            .plugins
            .into_iter()
            .find(|summary| summary.plugin_id == *plugin)
            .expect("the package is installed")
    }

    /// The example package's live bindings as `plugin.list` counts them now: known only when every
    /// worker answered its refresh at the revision the answer renders.
    async fn counted(&self) -> Nullable<U64> {
        self.summary().await.live_bindings
    }

    /// The directory of the example package's copy in the catalogue's store.
    fn package_copy(&self) -> PathBuf {
        self.tree
            .environment()
            .state_dir()
            .join("catalogue/repositories")
            .join(&self.example.origin.enrolment_key)
            .join("packages")
            .join(
                kr_plugin_sdk::digest::PayloadDigest::from_bytes(
                    *self.example.package_digest.as_bytes(),
                )
                .to_string(),
            )
    }

    /// Asks `plugin.list` until it counts `wanted` live bindings, or until the patience runs out,
    /// and returns the last count.
    async fn counted_as(&self, wanted: u64) -> Nullable<U64> {
        self.counted_for(&plugin(), wanted).await
    }

    /// [`Self::counted_as`] for `plugin`.
    async fn counted_for(&self, plugin: &PluginId, wanted: u64) -> Nullable<U64> {
        let deadline = tokio::time::Instant::now() + PATIENCE;
        loop {
            let counted = self.summary_of(plugin).await.live_bindings;
            if counted == Nullable::some(U64::new(wanted))
                || tokio::time::Instant::now() >= deadline
            {
                return counted;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    /// A draft for `session_id` holding one uploaded file that the person is to put in the
    /// terminal themselves, as the daemon's transfer service holds it, and the path the person is
    /// given for it.
    fn a_draft_with_a_path(
        &self,
        session_id: SessionId,
    ) -> (
        kr_protocol::transfer::DraftRecord,
        kr_protocol::transfer::AttachmentReadGrant,
    ) {
        use kr_protocol::scalars::{Bytes, Digest256};
        use kr_protocol::transfer::{
            AgentDraftAddAttachmentParams, AttachmentContribution, ChunkDescriptor,
            DraftCreateParams, InsertionMethod, UploadBeginParams, UploadChunkParams,
            UploadFinishParams,
        };
        let service = self.controller().transfer().service();
        let actor =
            kr_protocol::ids::ActorId::new(format!("local:{}", kr_ipc::paths::current_uid()))
                .expect("a principal");
        let bytes = vec![13_u8; 64];
        let digest = Digest256::from_bytes(kr_cbor::sha256(&bytes));
        let length = U64::new(bytes.len() as u64);
        let begun = service
            .upload_begin(
                &actor,
                &UploadBeginParams {
                    environment_id: self.environment_id,
                    session_id: Nullable::some(session_id),
                    device_id: Nullable::null(),
                    declared_byte_len: length,
                    declared_digest: digest,
                    declared_media_type: "image/png".to_owned(),
                    original_file_name: "shot.png".to_owned(),
                },
                None,
                None,
            )
            .expect("reserves the upload");
        service
            .upload_chunk(
                &actor,
                &UploadChunkParams {
                    transfer_id: begun.transfer_id,
                    chunk: ChunkDescriptor {
                        index: U64::new(0),
                        byte_len: length,
                        digest,
                    },
                    bytes: Bytes::new(bytes),
                },
                None,
            )
            .expect("takes the chunk");
        let handle = service
            .upload_finish(
                &actor,
                &UploadFinishParams {
                    transfer_id: begun.transfer_id,
                    declared_byte_len: length,
                    declared_digest: digest,
                },
                None,
            )
            .expect("publishes the attachment")
            .handle;
        let created = service
            .draft_create(
                &actor,
                &DraftCreateParams {
                    environment_id: self.environment_id,
                    device_id: Nullable::null(),
                    session_id: Nullable::some(session_id),
                    application_instance_id: Nullable::null(),
                    text: "have a look at this".to_owned(),
                },
                None,
                None,
                None,
            )
            .expect("creates the draft")
            .draft;
        let bound = service
            .draft_add_attachment(
                &actor,
                &AgentDraftAddAttachmentParams {
                    draft_id: created.draft_id,
                    expected_revision: created.revision,
                    transfer_id: handle.transfer_id,
                    contribution: AttachmentContribution {
                        operation_id: "attach".to_owned(),
                        accepted_media_types: vec!["image/png".to_owned()],
                        max_byte_len: U64::new(1024 * 1024),
                        max_count: U64::new(4),
                        insertion_method: InsertionMethod::ManualTerminalWorkflow,
                        external_destination: Nullable::null(),
                        model_media_capability: false,
                    },
                },
                None,
                None,
            )
            .expect("binds the attachment");
        let grant = bound
            .attachment
            .read_grant
            .0
            .expect("the person is given the path the file can be read at");
        (bound.draft, grant)
    }

    /// The draft as the daemon's transfer service holds it now.
    fn the_draft(&self, draft_id: kr_protocol::ids::DraftId) -> kr_protocol::transfer::DraftRecord {
        let actor =
            kr_protocol::ids::ActorId::new(format!("local:{}", kr_ipc::paths::current_uid()))
                .expect("a principal");
        self.controller()
            .transfer()
            .service()
            .draft(&actor, draft_id)
            .expect("reads the draft")
    }

    /// Types `line` into a session's terminal as a person at an attached terminal does: an
    /// attachment that may type, on the session's own worker, the input lease, and the bytes.
    /// Returns the connection, which holds the attachment.
    async fn type_into(&self, created: &SessionCreateResult, line: &str) -> LocalClient {
        let session = &created.session;
        let endpoint = self
            .tree
            .environment()
            .worker_endpoint(session.display_number)
            .expect("the worker's endpoint");
        let mut client = LocalClient::connect(&endpoint, LocalClientKind::Cli, build())
            .await
            .expect("connects to the session's worker");
        let target = self.target(Some((session.session_id, session.session_epoch)));
        let mut requested = kr_protocol::scalars::CanonicalSet::new();
        requested.insert(kr_protocol::attachment::AttachmentCapability::ObserveTerminal);
        requested.insert(kr_protocol::attachment::AttachmentCapability::Input);
        let attached: kr_protocol::attachment::SessionAttachResult = client
            .mutate(
                Method::SessionAttach,
                ActionId::new(kr_ipc::new_uuid()),
                target.clone(),
                &kr_protocol::attachment::SessionAttachParams {
                    session_id: session.session_id,
                    mode: kr_protocol::attachment::AttachMode::Terminal,
                    claim_geometry: false,
                    dimensions: Nullable::some(kr_protocol::session::Dimensions::new(80, 24)),
                    terminal_profile_id: Nullable::some("xterm-256color".to_owned()),
                    requested,
                },
            )
            .await
            .expect("reaches the worker")
            .expect("the attachment is accepted")
            .to_typed()
            .expect("decodes");
        let acquired: kr_protocol::input::InputAcquireResult = client
            .mutate(
                Method::InputAcquire,
                ActionId::new(kr_ipc::new_uuid()),
                target,
                &kr_protocol::input::InputAcquireParams {
                    session_id: session.session_id,
                    attachment_id: attached.attachment.attachment_id,
                    expected_epoch: Nullable::null(),
                },
            )
            .await
            .expect("reaches the worker")
            .expect("the lease is acquired")
            .to_typed()
            .expect("decodes");
        client
            .request(
                Method::InputWrite,
                &kr_protocol::input::InputWriteParams {
                    session_id: session.session_id,
                    attachment_id: attached.attachment.attachment_id,
                    epoch: acquired.lease.epoch,
                    sequence: kr_protocol::ids::InputSequence::new(0),
                    input: kr_protocol::input::InputContent::Bytes {
                        bytes: kr_protocol::scalars::Bytes::new(line.as_bytes().to_vec()),
                    },
                },
            )
            .await
            .expect("reaches the worker")
            .expect("the line reaches the terminal");
        client
    }

    /// The members a reclaim that needs room would wait for now.
    async fn pending(&self) -> Vec<String> {
        self.controller()
            .pending_admissions()
            .await
            .expect("the admission revision is readable")
    }

    /// Asks `plugin.list` until its counts are known, or until the patience runs out.
    async fn counted_once_known(&self) -> Nullable<U64> {
        let deadline = tokio::time::Instant::now() + PATIENCE;
        loop {
            let counted = self.counted().await;
            if counted.is_present() || tokio::time::Instant::now() >= deadline {
                return counted;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    /// The worker the daemon launched for `session_id`, once the supervisor has reported it.
    async fn launched_for(&self, session_id: Option<SessionId>) -> Launched {
        let deadline = tokio::time::Instant::now() + PATIENCE;
        loop {
            let found = self
                .launched
                .lock()
                .expect("the record is not poisoned")
                .iter()
                .find(|launched| session_id.is_none_or(|wanted| launched.session_id == wanted))
                .cloned();
            if let Some(launched) = found {
                return launched;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "the supervisor started nothing for {session_id:?}"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Claims `launched`'s reservation a second time, from this test's own process, which the
    /// launcher did not start: the daemon refuses the claim and fences the reservation.
    async fn claim_again(&self, launched: &Launched) {
        let identity = WorkerIdentity::generate(
            launched.session_id,
            SessionEpoch::V1,
            kr_ipc::identity::boot_identity().expect("a boot identity"),
            kr_ipc::identity::current_process_start_identity().expect("this process"),
            PROTOCOL_VERSION,
        )
        .expect("a session key");
        let rendezvous = self
            .tree
            .environment()
            .rendezvous_endpoint()
            .expect("an endpoint");
        let connection = Connection::connect(&rendezvous).await.expect("connects");
        let (mut reader, mut writer) = split(connection, StreamKind::Control);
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
            .write_message(&ControlFrame::Rendezvous(
                identity
                    .rendezvous(launched.reservation_id)
                    .expect("a signed claim"),
            ))
            .await
            .expect("the claim is written");
        let answer = tokio::time::timeout(PATIENCE, reader.read_message::<ControlFrame>())
            .await
            .expect("the daemon answers or ends the connection");
        assert!(
            !matches!(answer, Ok(ControlFrame::LaunchSpec(_))),
            "a claim from a process the launcher did not start is refused"
        );
    }
}

/// Enrols the catalogue published at `published` under the identifier `repository`, synchronises
/// it, and installs and enables its package `plugin`, as the owner acting directly, before any
/// daemon opens the catalogue, and returns the release installed, as a worker reports a binding
/// of it.
async fn install_from(
    tree: &teardown::Tree,
    repository: &str,
    published: &Path,
    plugin: &PluginId,
) -> LiveRelease {
    let environment = tree.environment();
    let mut catalogue = Catalogue::open(
        &environment.state_dir().join("catalogue"),
        Arc::new(RepositoryTransport::local_only(
            "this test reads its repository from disk",
        )),
    )
    .expect("an openable catalogue");
    let id = RepositoryId::new(repository).expect("an identifier");
    catalogue
        .enrol(
            Enrolment::new(
                id.clone(),
                RepositoryKind::Local,
                directory_url(&published.join("metadata")),
                directory_url(&published.join("targets")),
                std::fs::read(published.join("root.json")).expect("a trust root"),
                kr_plugin_sdk::limits::RepositoryBudgets::defaults(),
                CapabilityCeiling::default_ceiling(),
            )
            .expect("an enrollable repository"),
            true,
        )
        .expect("the owner adopted the root");
    catalogue.sync(&id).await.expect("a generation");
    let version = kr_plugin_sdk::version::PackageVersion::parse("0.1.0").expect("a version");
    let digest = catalogue
        .index(&id)
        .expect("activated")
        .find(plugin, &version)
        .expect("the catalogue's package")
        .manifest_digest;
    catalogue
        .install(
            &id,
            tree.environment_id(),
            plugin,
            &version,
            digest,
            InstallationGrant::none(),
        )
        .await
        .expect("installed");
    catalogue
        .set_enabled(tree.environment_id(), plugin, true)
        .await
        .expect("enabled");
    let installation = catalogue
        .installations()
        .expect("readable")
        .into_iter()
        .find(|installation| installation.plugin_id == *plugin)
        .expect("the package is installed");
    LiveRelease {
        plugin_id: installation.plugin_id,
        publisher_id: PublisherId::new(installation.publisher_id.as_str()).expect("a publisher"),
        version: installation.version.to_string(),
        package_digest: kr_protocol::scalars::Digest256::from_bytes(
            *installation.package_digest.as_bytes(),
        ),
        origin: ReleaseOrigin {
            repository_id: installation.repository.to_string(),
            enrolment_key: installation.enrolment.as_str().to_owned(),
        },
    }
}

/// The publisher of the package the second catalogue publishes. It is not the example package's
/// publisher: a repository whose root differs cannot list a publisher that another holds.
const SECOND_PUBLISHER: &str = "example-vendor";

/// The name of the package the second catalogue publishes.
const SECOND_NAME: &str = "example-second";

/// The package the second catalogue publishes.
fn second_plugin() -> PluginId {
    PluginId::new(format!("{SECOND_PUBLISHER}/{SECOND_NAME}")).expect("an identifier")
}

/// The program the second package recognises, as the example package recognises `example-agent`.
const SECOND_PROGRAM: &str = "second-agent";

/// Publishes a second catalogue, signed with keys of its own, under `home`: one package, the
/// example package with a publisher and a name of its own that recognises [`SECOND_PROGRAM`].
/// Enrols it as `second` and installs and enables the package, as [`install_from`] does, and
/// returns its release.
async fn install_the_second(tree: &teardown::Tree, home: &Path) -> LiveRelease {
    use kr_plugin_sdk::ids::{PluginName, PublisherId as PackagePublisher};
    use kr_plugin_sdk::matching::DistributionMatch;

    let presentation = kr_plugin_sdk::example::example_presentation_json();
    let mut manifest = kr_plugin_sdk::example::example_manifest_for(presentation.as_bytes());
    manifest.publisher_id = PackagePublisher::new(SECOND_PUBLISHER).expect("a publisher");
    manifest.plugin_name = PluginName::new(SECOND_NAME).expect("a plugin name");
    let rule = manifest
        .match_rules
        .first_mut()
        .expect("the example recognises its program");
    rule.id = PluginName::new(SECOND_PROGRAM).expect("a rule id");
    rule.executable.file_stem = SECOND_PROGRAM.to_owned();
    rule.distribution = Nullable(Some(DistributionMatch::Npm {
        package: format!("@kalareach/{SECOND_PROGRAM}"),
    }));
    let package = home.join("second-package");
    std::fs::create_dir_all(&package).expect("a package directory");
    let mut json = serde_json::to_string_pretty(&manifest).expect("a serialisable manifest");
    json.push('\n');
    std::fs::write(package.join(kr_plugin_sdk::package::MANIFEST_FILE), json).expect("a manifest");
    std::fs::write(
        package.join(kr_plugin_sdk::package::PRESENTATION_FILE),
        presentation,
    )
    .expect("a presentation");
    let generation = generations::Generation::build(
        &home.join("second"),
        generations::GenerationSpec {
            package: Some(package),
            ..generations::GenerationSpec::default()
        },
    )
    .await;
    install_from(tree, "second", &generation.directory(), &second_plugin()).await
}

/// Sends `signal` to a worker the daemon started, after checking that the process is still that
/// worker.
fn signal(process: &ProcessStartIdentity, signal: rustix::process::Signal) {
    assert_eq!(
        kr_ipc::identity::process_state(process),
        ProcessState::Running,
        "the process is still the worker the daemon started"
    );
    let pid = rustix::process::Pid::from_raw(i32::try_from(process.pid.get()).expect("a pid"))
        .expect("a process");
    rustix::process::kill_process(pid, signal).expect("signalled");
}

/// A worker stopped by this test, resumed when this is dropped however the test ends, so the tree
/// can ask it to close.
struct Stopped(ProcessStartIdentity);

impl Stopped {
    fn stop(process: &ProcessStartIdentity) -> Self {
        signal(process, rustix::process::Signal::STOP);
        Self(process.clone())
    }
}

impl Drop for Stopped {
    fn drop(&mut self) {
        if kr_ipc::identity::process_state(&self.0) == ProcessState::Running
            && let Ok(pid) = i32::try_from(self.0.pid.get())
            && let Some(pid) = rustix::process::Pid::from_raw(pid)
        {
            let _ = rustix::process::kill_process(pid, rustix::process::Signal::CONT);
        }
    }
}

/// Ends a worker the daemon started, and waits until the kernel says it has ended.
async fn end(process: &ProcessStartIdentity) {
    signal(process, rustix::process::Signal::KILL);
    let deadline = tokio::time::Instant::now() + PATIENCE;
    while kr_ipc::identity::process_state(process) != ProcessState::Ended {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the worker did not end"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// KR-REQ-23.29: `plugin.list` and `plugin.remove` count live bindings from the hosted workers' own
/// answers.
///
/// A worker is a member from its claim, and once it is recorded a round reconciles it: the next
/// `plugin.list` counts its bindings, none yet, and a removal counts what its refresh found.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_recorded_worker_is_reconciled_and_counted_from_its_answer() {
    let hosted = Hosted::start().await;
    let _session = hosted.session().await;
    assert_eq!(
        hosted.counted_once_known().await,
        Nullable::some(U64::new(0)),
        "a recorded worker answers a round and is counted"
    );
    assert!(
        hosted.pending().await.is_empty(),
        "a reconciled worker holds no reclaim"
    );
    assert_eq!(
        hosted.remove().await,
        Nullable::some(U64::new(0)),
        "a removal counts the bindings its refresh found"
    );
}

/// KR-REQ-23.29: after `plugin.disable`, `plugin.list` counts nothing and `plugin.remove` counts
/// nothing while a hosted worker has not answered at the new admission revision.
///
/// A change leaves a worker pending until it answers at the new revision. A refresh whose caller
/// goes away part way through a round, as a paired device's read does when its connection drops,
/// leaves that round to finish on its own: once the worker answers again the member is reconciled.
/// A removal while it cannot answer counts nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_worker_is_pending_after_a_change_until_it_answers_at_the_new_revision() {
    let hosted = Hosted::start().await;
    let created = hosted.session().await;
    let worker = hosted
        .launched_for(Some(created.session.session_id))
        .await
        .process
        .expect("started");
    assert!(hosted.counted_once_known().await.is_present());

    assert!(hosted.pending().await.is_empty());
    let member = format!("session {}", created.session.session_id);

    let stopped = Stopped::stop(&worker);
    hosted.change(Method::PluginDisable).await;
    assert_eq!(
        hosted.pending().await,
        vec![member.clone()],
        "a worker reconciled at the revision before a change is pending at the new one"
    );
    // Each read's refresh stops waiting at its bound with the round still out.
    for _ in 0..2 {
        assert_eq!(
            hosted.counted().await,
            Nullable::null(),
            "a worker that has not answered at the new revision is not counted"
        );
        assert_eq!(hosted.pending().await, vec![member.clone()]);
    }

    // Once no round is out, a refresh sends one, and its caller goes away part way through it.
    let session_id = created.session.session_id;
    let deadline = tokio::time::Instant::now() + PATIENCE;
    while hosted.controller().admission_round_out(session_id) {
        assert!(tokio::time::Instant::now() < deadline, "the round ends");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let gone = tokio::time::timeout(
        Duration::from_millis(500),
        hosted.controller().refresh_admissions(),
    )
    .await;
    assert!(gone.is_err(), "the refresh's caller went away part way");
    assert!(
        hosted.controller().admission_round_out(session_id),
        "the refresh's round is still out on its own"
    );
    drop(stopped);
    assert_eq!(
        hosted.counted_once_known().await,
        Nullable::some(U64::new(0)),
        "the worker answers at the new revision and is reconciled"
    );
    assert!(hosted.pending().await.is_empty());

    let stopped = Stopped::stop(&worker);
    assert_eq!(
        hosted.remove().await,
        Nullable::null(),
        "a removal whose refresh a worker did not answer counts nothing"
    );
    drop(stopped);
}

/// KR-REQ-23.29: `plugin.list` counts bindings from the workers whose sessions are live.
///
/// A session that closes takes its worker out of the member set: the workers left answer, and the
/// counts are known again.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_closed_session_takes_its_worker_out_of_the_member_set() {
    let hosted = Hosted::start().await;
    let first = hosted.session().await;
    let _second = hosted.session().await;
    let worker = hosted
        .launched_for(Some(first.session.session_id))
        .await
        .process
        .expect("started");
    assert!(hosted.counted_once_known().await.is_present());
    hosted.close(&first).await;
    // The closure is written once the worker has ended: counted only after that, so the closed
    // session's worker cannot be the one answering.
    let deadline = tokio::time::Instant::now() + PATIENCE;
    while kr_ipc::identity::process_state(&worker) != ProcessState::Ended
        || hosted.listed(first.session.session_id).await
    {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the closed session's worker ends and its session is closed"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(
        hosted.counted_once_known().await,
        Nullable::some(U64::new(0)),
        "the closed session's worker is no longer asked, and the one left answers"
    );
}

/// KR-REQ-23.29: a worker this host stopped trusting keeps `plugin.list`'s count unknown until its
/// process has ended.
///
/// A second claim that lands after a worker's claim is committed and before its specification is
/// made fences the member the first claim added: the worker it launched, holding its first
/// snapshot, is never sent a round and keeps the counts unknown until its process has ended, and
/// then it leaves.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_worker_fenced_between_its_claim_and_its_specification_leaves_once_its_process_ends() {
    let hosted = Hosted::start().await;
    let (arrived, release) = hosted.controller().pause_rendezvous_after_claim();
    let client = hosted.client().await;
    let environment_id = hosted.environment_id;
    let target = hosted.target(None);
    let creating = tokio::spawn(async move {
        let mut client = client;
        client
            .mutate(
                Method::SessionCreate,
                ActionId::new(kr_ipc::new_uuid()),
                target,
                &SessionCreateParams {
                    environment_id,
                    presentation: Presentation::Invisible,
                    shell: Nullable::some("/bin/sh".to_owned()),
                    shell_mode: ShellMode::NativeCompat,
                    cwd: Nullable::some("/".to_owned()),
                    dimensions: Nullable::null(),
                    worker_profile: kr_protocol::identity::WorkerProfile::HeadlessUser,
                    environment_snapshot: Vec::new(),
                    palette: Nullable::null(),
                    launch_profile: kr_protocol::session::LaunchProfile::default(),
                    terminal: Nullable::null(),
                },
            )
            .await
    });
    tokio::time::timeout(PATIENCE, arrived)
        .await
        .expect("the worker's claim is committed in time")
        .expect("the rendezvous arrived");
    let launched = hosted.launched_for(None).await;
    hosted.claim_again(&launched).await;
    release.send(()).expect("the rendezvous goes on");
    let _ = tokio::time::timeout(PATIENCE, creating).await;
    let worker = launched.process.expect("started");
    let member = format!("session {}", launched.session_id);

    for _ in 0..2 {
        assert_eq!(
            hosted.counted().await,
            Nullable::null(),
            "a fenced worker keeps the counts unknown while its process runs"
        );
        assert_eq!(hosted.pending().await, vec![member.clone()]);
    }
    end(&worker).await;
    // A change asks for a pass, which asks the kernel about the fenced member.
    hosted.change(Method::PluginDisable).await;
    assert_eq!(
        hosted.counted_once_known().await,
        Nullable::some(U64::new(0)),
        "a fenced member leaves once its process has ended"
    );
    assert!(hosted.pending().await.is_empty());
}

/// KR-REQ-23.29: the binding count stays unknown across a daemon restart while an untrusted worker
/// runs.
///
/// A daemon that restarts seeds its member set from the registry before it serves anything: a
/// worker the host stopped trusting is a member again, pending and never sent a round, until its
/// process has ended.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_11_12_a_fenced_worker_is_a_member_again_after_a_restart_until_its_process_ends() {
    let mut hosted = Hosted::start().await;
    let created = hosted.session().await;
    let launched = hosted.launched_for(Some(created.session.session_id)).await;
    let worker = launched.process.clone().expect("started");
    assert!(hosted.counted_once_known().await.is_present());
    hosted.claim_again(&launched).await;
    let member = format!("session {}", launched.session_id);
    assert_eq!(hosted.counted().await, Nullable::null(), "fenced, pending");
    assert_eq!(hosted.pending().await, vec![member.clone()]);

    hosted.restart().await;
    for _ in 0..2 {
        assert_eq!(
            hosted.counted().await,
            Nullable::null(),
            "the restarted daemon holds the fenced worker pending"
        );
        assert_eq!(hosted.pending().await, vec![member.clone()]);
    }
    end(&worker).await;
    hosted.change(Method::PluginDisable).await;
    assert_eq!(
        hosted.counted_once_known().await,
        Nullable::some(U64::new(0)),
        "it leaves once its process has ended"
    );
    assert!(hosted.pending().await.is_empty());
}

/// KR-REQ-23.29: an installation past the owner's package limit is left out of the admissions new
/// bindings use, by the limit's name, and the hosted worker answers at the new revision.
///
/// A configuration that lowers a package limit below an admitted package moves the admissions with
/// no catalogue change: the admission revision rises, the package is left out by the limit's name,
/// and the hosted worker is reconciled again at the new revision.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_lowered_package_limit_moves_the_admissions_to_a_new_revision() {
    use kr_protocol::hostinfo::configuration::{Change, ConfiguredEnrolmentBudgets};
    let hosted = Hosted::start().await;
    let _session = hosted.session().await;
    assert!(hosted.counted_once_known().await.is_present());
    let snapshot = || async {
        hosted
            .controller()
            .catalogue()
            .snapshot_within(&[], tokio::time::Instant::now() + PATIENCE)
            .await
            .expect("computed")
    };
    let before = snapshot().await;
    assert!(
        before
            .packages
            .iter()
            .any(|package| package.plugin_id == plugin())
    );
    let names_the_package = |warnings: &[String]| {
        warnings
            .iter()
            .any(|warning| warning.contains(plugin().as_str()))
    };
    assert!(
        !names_the_package(&hosted.controller().catalogue_warnings().await),
        "an admitted package is nothing the doctor warns about"
    );

    hosted
        .controller()
        .apply_configuration(&Change::Enrolment(ConfiguredEnrolmentBudgets {
            package_bytes: Nullable::some(1),
            ..ConfiguredEnrolmentBudgets::default()
        }))
        .await
        .expect("the owner's limit");
    let after = snapshot().await;
    assert!(
        after.revision > before.revision,
        "{} {}",
        after.revision,
        before.revision
    );
    assert!(after.packages.is_empty(), "{:?}", after.packages);
    assert!(
        after
            .left_out
            .iter()
            .any(|left| left.plugin_id == plugin() && left.detail.contains("package_bytes")),
        "{:?}",
        after.left_out
    );
    let warnings = hosted.controller().catalogue_warnings().await;
    assert!(
        warnings.iter().any(|warning| warning.contains(plugin().as_str())
            && warning.contains("package_bytes")),
        "the doctor names the package it cannot admit and the limit it is past: {warnings:?}"
    );
    assert_eq!(
        hosted.counted_once_known().await,
        Nullable::some(U64::new(0)),
        "the worker answers at the new revision"
    );
    assert!(hosted.pending().await.is_empty());

    // Disabled as well, the package is the owner's decision twice over and nothing to warn about.
    hosted
        .controller()
        .apply_configuration(&Change::Enrolment(ConfiguredEnrolmentBudgets::default()))
        .await
        .expect("the limit back as it was");
    hosted.change(Method::PluginDisable).await;
    assert!(
        !names_the_package(&hosted.controller().catalogue_warnings().await),
        "a disabled package is nothing the doctor warns about"
    );
}

/// A lowered package limit whose admission revision cannot be raised does not come into force:
/// the acceptance says so, and the budgets and the admissions stay as they were. Another acceptance
/// of the same configuration, once the store answers, raises the revision and leaves the package
/// out by the limit's name.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_package_limit_whose_revision_cannot_be_raised_stays_out_of_force_until_an_acceptance_raises_it()
 {
    use kr_protocol::hostinfo::configuration::{Change, ConfiguredEnrolmentBudgets};
    let hosted = Hosted::start().await;
    let catalogue = hosted.controller().catalogue();
    let snapshot = || async {
        catalogue
            .snapshot_within(&[], tokio::time::Instant::now() + PATIENCE)
            .await
            .expect("computed")
    };
    let admitted = |snapshot: &kr_controller::catalogue::admissions::Snapshot| {
        snapshot
            .packages
            .iter()
            .any(|package| package.plugin_id == plugin())
    };
    let before = snapshot().await;
    assert!(admitted(&before));
    let in_force = catalogue.budgets_in_force();
    let lowered = Change::Enrolment(ConfiguredEnrolmentBudgets {
        package_bytes: Nullable::some(1),
        ..ConfiguredEnrolmentBudgets::default()
    });

    catalogue.fail_next_revision_raise();
    let refused = hosted
        .controller()
        .apply_configuration(&lowered)
        .await
        .expect_err("the acceptance says the budgets are not in force");
    assert!(
        refused.to_string().contains("enrolment budgets"),
        "{refused}"
    );
    assert_eq!(catalogue.budgets_in_force(), in_force, "nothing moved");
    let during = snapshot().await;
    assert_eq!(during.revision, before.revision);
    assert!(admitted(&during), "the admissions are as they were");

    hosted
        .controller()
        .apply_configuration(&lowered)
        .await
        .expect("the same configuration accepted again");
    assert_eq!(catalogue.budgets_in_force().package_bytes, 1);
    let after = snapshot().await;
    assert!(after.revision > before.revision);
    assert!(!admitted(&after));
    assert!(
        after
            .left_out
            .iter()
            .any(|left| left.plugin_id == plugin() && left.detail.contains("package_bytes")),
        "{:?}",
        after.left_out
    );
}

/// The budgets and their admission revision move in one step with every read of the catalogue: an
/// acceptance that lowers a package limit while a read holds the catalogue puts nothing in force
/// until that read is done, so no snapshot pairs the old revision with the new limits.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_lowered_package_limit_comes_into_force_with_its_revision_in_one_step() {
    use kr_controller::catalogue::TestingPoint;
    use kr_protocol::hostinfo::configuration::{Change, ConfiguredEnrolmentBudgets};
    let hosted = Hosted::start().await;
    let catalogue = hosted.controller().catalogue();
    let before = catalogue
        .snapshot_within(&[], tokio::time::Instant::now() + PATIENCE)
        .await
        .expect("computed");
    let in_force = catalogue.budgets_in_force();

    // A read that holds the catalogue until the test lets it go: the first one to reach it, which
    // may be the cadence's own. Every later read, the rounds the acceptance asks for among them,
    // goes through.
    let (held, holding) = std::sync::mpsc::channel::<()>();
    let (release, released) = std::sync::mpsc::channel::<()>();
    let (held, released) = (Mutex::new(held), Mutex::new(released));
    let first = std::sync::atomic::AtomicBool::new(true);
    catalogue.at_testing_point(move |point| {
        if point == TestingPoint::Records && first.swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            let _ = held.lock().expect("the channel").send(());
            let _ = released.lock().expect("the channel").recv_timeout(PATIENCE);
        }
    });
    let reading = {
        let controller = Arc::clone(hosted.controller());
        tokio::spawn(async move {
            controller
                .catalogue()
                .installed_within(tokio::time::Instant::now() + PATIENCE)
                .await
                .map(|_| ())
        })
    };
    tokio::task::spawn_blocking(move || holding.recv_timeout(PATIENCE))
        .await
        .expect("the wait ends")
        .expect("the read holds the catalogue");

    let accepting = {
        let controller = Arc::clone(hosted.controller());
        tokio::spawn(async move {
            controller
                .apply_configuration(&Change::Enrolment(ConfiguredEnrolmentBudgets {
                    package_bytes: Nullable::some(1),
                    ..ConfiguredEnrolmentBudgets::default()
                }))
                .await
                .map(|_| ())
        })
    };
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(
        catalogue.budgets_in_force(),
        in_force,
        "nothing is put in force while a read holds the catalogue"
    );
    assert!(!accepting.is_finished());

    release.send(()).expect("the read goes on");
    reading
        .await
        .expect("the read ends")
        .expect("the read answers");
    accepting
        .await
        .expect("the acceptance ends")
        .expect("the limit is in force");
    assert_eq!(catalogue.budgets_in_force().package_bytes, 1);
    let after = catalogue
        .snapshot_within(&[], tokio::time::Instant::now() + PATIENCE)
        .await
        .expect("computed");
    assert!(after.revision > before.revision);
    assert!(
        after
            .packages
            .iter()
            .all(|package| package.plugin_id != plugin())
    );
}

/// KR-REQ-23.29: `plugin.list` counts the binding of a program a worker adopted while it runs, and
/// none once it has exited.
///
/// A worker reconciled with an empty report adopts a program a person started in its session,
/// with no change to the catalogue: the program is the one the example package recognises, which
/// has no connector table, so it is adopted by the package's match rule alone and bound. The next
/// `plugin.list` counts that binding, and once the program has exited the next one counts none.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_program_adopted_with_no_catalogue_change_is_counted_while_it_runs() {
    let hosted = Hosted::start().await;
    let created = hosted.session().await;
    assert_eq!(
        hosted.counted_once_known().await,
        Nullable::some(U64::new(0)),
        "reconciled with an empty report"
    );

    // The program the example package recognises, placed on the internal disk and started once
    // where nothing is timed.
    let program = hosted.tree.root().join("example-agent");
    kr_ipc::testing::place_and_start_once(
        &std::env::current_exe().expect("this test's own binary"),
        &program,
        &["--exact", "the_stand_in_program", "--test-threads", "1"],
    );
    let running = hosted.tree.root().join("stand-in-running");
    let _typing = hosted
        .type_into(
            &created,
            &format!(
                "{STAND_IN}=60 {STAND_IN_RUNNING}='{}' '{}' --exact the_stand_in_program \
                 --test-threads 1\n",
                running.display(),
                program.display()
            ),
        )
        .await;
    let deadline = tokio::time::Instant::now() + PATIENCE;
    let pid = loop {
        if let Ok(said) = std::fs::read_to_string(&running)
            && let Ok(pid) = said.trim().parse::<u32>()
        {
            break pid;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the program the line started runs"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    let started = kr_ipc::identity::process_start_identity(pid).expect("the program is identified");

    assert_eq!(
        hosted.counted_as(1).await,
        Nullable::some(U64::new(1)),
        "the adopted program's binding is counted"
    );
    end(&started).await;
    assert_eq!(
        hosted.counted_as(0).await,
        Nullable::some(U64::new(0)),
        "and once it has exited, none is"
    );
}

/// KR-REQ-14.03: a path typed in a session's terminal is a terminal operation, and nothing the
/// daemon does afterwards reads the draft the path came from as an attachment the agent accepted.
///
/// The person is given the path of an uploaded file for a manual terminal workflow and types it on
/// the same line that starts the program the example package recognises, in the session's own
/// shell. The shell wrote the path where this test reads it, so it reached the terminal; the daemon
/// then counted the program's binding from the worker's report, so it went on to act on what the
/// terminal did. The draft is as it was: the binding is recorded, with no evidence and no failure,
/// the person's path still holds, and the file is still at it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_14_03_a_path_typed_in_the_terminal_is_never_read_as_an_accepted_attachment() {
    let hosted = Hosted::start().await;
    let created = hosted.session().await;
    assert_eq!(
        hosted.counted_once_known().await,
        Nullable::some(U64::new(0)),
        "reconciled with an empty report"
    );
    let (draft, grant) = hosted.a_draft_with_a_path(created.session.session_id);
    let before = hosted.the_draft(draft.draft_id);
    assert_eq!(before.attachments.len(), 1);
    assert_eq!(
        before.attachments[0].state,
        kr_protocol::transfer::InsertionState::Recorded
    );

    let program = hosted.tree.root().join("example-agent");
    kr_ipc::testing::place_and_start_once(
        &std::env::current_exe().expect("this test's own binary"),
        &program,
        &["--exact", "the_stand_in_program", "--test-threads", "1"],
    );
    let running = hosted.tree.root().join("stand-in-running");
    let typed = hosted.tree.root().join("typed-path");
    let _typing = hosted
        .type_into(
            &created,
            &format!(
                "printf '%s' '{}' > '{}'; {STAND_IN}=60 {STAND_IN_RUNNING}='{}' '{}' --exact \
                 the_stand_in_program --test-threads 1\n",
                grant.host_path,
                typed.display(),
                running.display(),
                program.display()
            ),
        )
        .await;
    let deadline = tokio::time::Instant::now() + PATIENCE;
    let pid = loop {
        if let Ok(said) = std::fs::read_to_string(&running)
            && let Ok(pid) = said.trim().parse::<u32>()
        {
            break pid;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the program the line started runs"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert_eq!(
        std::fs::read_to_string(&typed).expect("the shell ran the line"),
        grant.host_path,
        "the path reached the terminal"
    );
    let started = kr_ipc::identity::process_start_identity(pid).expect("the program is identified");

    assert_eq!(
        hosted.counted_as(1).await,
        Nullable::some(U64::new(1)),
        "the daemon has acted on the terminal's program"
    );
    let after = hosted.the_draft(draft.draft_id);
    assert_eq!(
        after.attachments[0].state,
        kr_protocol::transfer::InsertionState::Recorded,
        "a path typed in the terminal is not an accepted attachment"
    );
    assert_eq!(after, before, "the draft is as it was");
    hosted
        .controller()
        .transfer()
        .service()
        .read_grant(grant.grant_id)
        .expect("the path the person was given still holds");
    assert_eq!(
        std::fs::read(&grant.host_path).expect("the file is at the path"),
        vec![13_u8; 64]
    );
    end(&started).await;
}

/// KR-REQ-23.29: a `plugin.disable` ends the package's bindings: the host asks again until the
/// worker reports the binding closed.
///
/// A binding due to end closes at the first snapshot after every request it admitted settles, and
/// only a round brings a snapshot. A worker answers the round of a disabling with its binding
/// ending while such a request is open; the release is still installed, and the worker is
/// reconciled, so the cadence asks it again, with no `plugin.list` and no other change, until an
/// answer omits the binding.
///
/// The worker here holds no request: the test makes its accepted report list a binding of the
/// example release due to end, as the answer given while a request was open does, and the
/// worker's own next answer is the one given after that request settled. That the worker closes
/// the binding at that snapshot is the worker's own tests' to show.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_cadence_asks_a_worker_reporting_a_binding_due_to_end_again_until_it_closes() {
    let hosted = Hosted::start().await;
    let created = hosted.session().await;
    let session_id = created.session.session_id;
    assert!(hosted.counted_once_known().await.is_present());
    hosted.change(Method::PluginDisable).await;
    let deadline = tokio::time::Instant::now() + PATIENCE;
    while !hosted.pending().await.is_empty() || hosted.controller().admission_round_out(session_id)
    {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the worker answers at the disabling's revision"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    assert!(
        hosted
            .controller()
            .report_ending_binding(session_id, hosted.example.clone()),
        "the worker has an accepted report"
    );
    assert_eq!(
        hosted.controller().reported_releases(),
        vec![(hosted.example.clone(), true)]
    );
    assert!(
        hosted.pending().await.is_empty(),
        "a report listing an installed release leaves the worker reconciled"
    );

    hosted.controller().ask_for_admissions_pass();
    let deadline = tokio::time::Instant::now() + PATIENCE;
    while !hosted.controller().reported_releases().is_empty() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the cadence asks the worker again, and its answer omits the binding"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(hosted.pending().await.is_empty());
}

/// Why `plugin.list` says the admissions leave the example package out, where it says they do.
fn left_out(summary: &wire::PluginSummary) -> (wire::PluginLeftOutReason, String) {
    match &summary.admission.0 {
        Some(wire::PluginAdmission::LeftOut { reason, detail }) => (*reason, detail.clone()),
        other => panic!("the admissions leave it out, not {other:?}"),
    }
}

/// KR-REQ-23.29: `plugin.list` says whether new bindings may use each installation, and why not.
///
/// `plugin.list` says whether the admissions in force let new bindings use each installation,
/// and why not where they do not, by kind and in words that name the package: admitted, then
/// disabled, then past a package limit the owner set, and, once a file of the store's copy is
/// gone, not whole.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn plugin_list_says_why_the_admissions_leave_an_installation_out() {
    use kr_protocol::hostinfo::configuration::{Change, ConfiguredEnrolmentBudgets};
    let admitted = Nullable::some(wire::PluginAdmission::Admitted);
    let mut hosted = Hosted::start_from(&fixture(), false).await;
    assert_eq!(hosted.summary().await.admission, admitted);

    hosted.change(Method::PluginDisable).await;
    let (reason, detail) = left_out(&hosted.summary().await);
    assert_eq!(reason, wire::PluginLeftOutReason::Disabled);
    assert!(
        detail.contains(plugin().as_str()) && detail.contains("disabled"),
        "{detail}"
    );
    hosted.change(Method::PluginEnable).await;
    assert_eq!(hosted.summary().await.admission, admitted);

    hosted
        .controller()
        .apply_configuration(&Change::Enrolment(ConfiguredEnrolmentBudgets {
            package_bytes: Nullable::some(1),
            ..ConfiguredEnrolmentBudgets::default()
        }))
        .await
        .expect("the owner's limit");
    let (reason, detail) = left_out(&hosted.summary().await);
    assert_eq!(reason, wire::PluginLeftOutReason::PastALimit);
    assert!(
        detail.contains(plugin().as_str()) && detail.contains("package_bytes"),
        "{detail}"
    );
    hosted
        .controller()
        .apply_configuration(&Change::Enrolment(ConfiguredEnrolmentBudgets::default()))
        .await
        .expect("the limit lifted");
    assert_eq!(hosted.summary().await.admission, admitted);

    // The store's copy is read when the admissions are next computed, which a daemon that starts
    // again does.
    std::fs::remove_file(hosted.package_copy().join("README.md")).expect("a file of the copy");
    hosted.restart().await;
    let (reason, detail) = left_out(&hosted.summary().await);
    assert_eq!(reason, wire::PluginLeftOutReason::Incomplete);
    assert!(
        detail.contains(plugin().as_str()) && detail.contains("README.md"),
        "{detail}"
    );
}

/// Every document of every catalogue index in the store of `environment`, with its bytes.
fn index_documents(environment: &kr_ipc::paths::EnvironmentPaths) -> Vec<(PathBuf, Vec<u8>)> {
    let repositories = environment.state_dir().join("catalogue/repositories");
    let mut documents = Vec::new();
    for repository in std::fs::read_dir(&repositories).expect("the repositories directory") {
        let index = repository.expect("an entry").path().join("index");
        let Ok(entries) = std::fs::read_dir(&index) else {
            continue;
        };
        for entry in entries {
            let path = entry.expect("an entry").path();
            let bytes = std::fs::read(&path).expect("a readable document");
            documents.push((path, bytes));
        }
    }
    documents
}

/// Replaces each document with bytes that are no index. A document may be kept read-only: it is
/// replaced, not written through.
fn damage(documents: &[(PathBuf, Vec<u8>)]) {
    for (path, _) in documents {
        std::fs::remove_file(path).expect("removable");
        std::fs::write(path, b"not an index").expect("writable");
    }
}

/// Puts each document back as it was.
fn repair(documents: &[(PathBuf, Vec<u8>)]) {
    for (path, bytes) in documents {
        std::fs::remove_file(path).expect("removable");
        std::fs::write(path, bytes).expect("writable");
    }
}

/// The documents among `documents` that belong to the catalogue enrolled under `enrolment_key`.
fn documents_of(documents: &[(PathBuf, Vec<u8>)], enrolment_key: &str) -> Vec<(PathBuf, Vec<u8>)> {
    documents
        .iter()
        .filter(|(path, _)| {
            path.components()
                .any(|part| part.as_os_str() == enrolment_key)
        })
        .cloned()
        .collect()
}

/// While the index of a catalogue cannot be read, the doctor carries one note for it however
/// many times it is asked, and no line of its own for each installation held back; the first
/// snapshot made from a readable index takes the note away.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_doctor_says_once_that_a_catalogue_index_cannot_be_read() {
    let mut hosted = Hosted::start_from(&fixture(), false).await;
    let documents = index_documents(&hosted.tree.environment());
    assert!(!documents.is_empty(), "the store holds an index");
    // The index is read when the admissions are next computed, which a daemon that starts again
    // does before it has any snapshot to serve.
    hosted.restart_after(|_| damage(&documents)).await;
    let said = |warnings: &[String]| {
        (
            warnings
                .iter()
                .filter(|warning| warning.contains("whose index cannot be read"))
                .count(),
            warnings
                .iter()
                .filter(|warning| warning.contains(plugin().as_str()))
                .count(),
        )
    };
    for ask in 1..=3 {
        let warnings = hosted.controller().catalogue_warnings().await;
        assert_eq!(
            said(&warnings),
            (1, 0),
            "ask {ask}: one note for the catalogue, none for the package: {warnings:?}"
        );
    }
    // The check the doctor prints advises the repair that works for this catalogue, which an
    // install does not: the install reads the index.
    let check = hosted.controller().catalogue_check().await;
    let advice = check.remedy().expect("a check that warns advises");
    assert!(
        advice.contains("`kr plugin repo sync <catalogue>`")
            && !advice.contains("install the package again"),
        "the advice names what repairs an index that cannot be read: {advice}"
    );

    repair(&documents);
    let warnings = hosted.controller().catalogue_warnings().await;
    assert_eq!(
        said(&warnings),
        (0, 0),
        "a readable index takes the note away: {warnings:?}"
    );
}

/// `plugin.list` answers while the index of an installation's catalogue cannot be read: the
/// installation is listed as not whole, in words that name the cause, and with no revocation;
/// once the index reads again it is listed as admitted.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn plugin_list_lists_an_installation_whose_catalogue_index_cannot_be_read_as_not_whole() {
    let mut hosted = Hosted::start_from(&fixture(), false).await;
    let documents = index_documents(&hosted.tree.environment());
    assert!(!documents.is_empty(), "the store holds an index");
    // The index is read when the admissions are next computed, which a daemon that starts again
    // does before it has any snapshot to serve.
    hosted.restart_after(|_| damage(&documents)).await;

    let summary = hosted.summary().await;
    let (reason, detail) = left_out(&summary);
    assert_eq!(reason, wire::PluginLeftOutReason::Incomplete);
    assert!(
        detail.contains(plugin().as_str()) && detail.contains("cannot be read"),
        "{detail}"
    );
    assert!(!summary.revoked, "no state: {summary:?}");

    repair(&documents);
    assert_eq!(
        hosted.summary().await.admission,
        Nullable::some(wire::PluginAdmission::Admitted)
    );
}

/// Waits until `done` holds; the patience running out is a failure that says what was waited for.
async fn until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = tokio::time::Instant::now() + PATIENCE;
    while !done() {
        assert!(tokio::time::Instant::now() < deadline, "{what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Asks for `count` passes of the cadence one after the other, and waits for each to run to its
/// end: a request made while a pass runs may be covered by that pass, so the end of a pass is what
/// is counted.
async fn passes(hosted: &Hosted, count: usize) {
    let controller = hosted.controller();
    for _ in 0..count {
        let before = controller.passes_done();
        controller.ask_for_admissions_pass();
        until("a pass of the cadence runs to its end", || {
            controller.passes_done() > before
        })
        .await;
    }
}

/// While the index of a catalogue cannot be read, the host sends each worker the set it can decide
/// and keeps asking it, a pass after a pass, with no new revision; the set is computed once for a
/// pass and not once for each worker; and once the index reads again the whole set is sent and the
/// asking stops. The control: with every index readable a pass sends no frame.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_host_whose_index_cannot_be_read_asks_each_worker_until_the_whole_set_is_sent() {
    use kr_protocol::hostinfo::configuration::{Change, ConfiguredEnrolmentBudgets};
    let hosted = Hosted::start().await;
    let members = [
        hosted.session().await.session.session_id,
        hosted.session().await.session.session_id,
    ];
    assert!(hosted.counted_once_known().await.is_present());
    let controller = Arc::clone(hosted.controller());
    let frames = || controller.frames_sent();
    let ended = || {
        members
            .iter()
            .all(|member| !controller.admission_round_out(*member))
    };

    passes(&hosted, 2).await;
    let quiet = frames();
    passes(&hosted, 1).await;
    assert_eq!(
        frames(),
        quiet,
        "the control: nothing is owed, nothing is sent"
    );

    // The index is damaged. A computation for another set of live releases holds a release back
    // and takes the whole snapshot out of the cache, so the next computation meets the index as it
    // is; then the revision rises, and a pass owes both members a round.
    let documents = index_documents(&hosted.tree.environment());
    damage(&documents);
    let other = LiveRelease {
        package_digest: kr_protocol::scalars::Digest256::from_bytes([9; 32]),
        ..hosted.example.clone()
    };
    let held = controller
        .catalogue()
        .snapshot_within(
            std::slice::from_ref(&other),
            tokio::time::Instant::now() + PATIENCE,
        )
        .await
        .expect("computed");
    assert!(held.is_partial(), "{held:?}");
    let computed = controller.catalogue().policies_carried().len();
    let passes_before = controller.passes_done();
    controller
        .apply_configuration(&Change::Enrolment(ConfiguredEnrolmentBudgets {
            package_bytes: Nullable::some(1),
            ..ConfiguredEnrolmentBudgets::default()
        }))
        .await
        .expect("the owner's limit");
    until(
        "a pass runs to its end once the limit moved the revision",
        || controller.passes_done() > passes_before,
    )
    .await;
    until("each member is sent the partial set", || {
        frames() >= quiet + 2 && ended()
    })
    .await;
    let computed_since = controller.catalogue().policies_carried().len() - computed;
    let passes_run = usize::try_from(controller.passes_done() - passes_before).expect("a count");
    assert!(
        computed_since <= passes_run,
        "{computed_since} computations for {passes_run} passes of two members"
    );

    // The fault lasts and nothing moves: each member is asked again at the next pass.
    let before = frames();
    controller.ask_for_admissions_pass();
    until("each member is asked again", || {
        frames() >= before + 2 && ended()
    })
    .await;

    // A list refresh of the two members computes the admissions once, for both rounds and for its
    // own answer.
    let computed_before = controller.catalogue().policies_carried().len();
    let _ = hosted.summary().await;
    let computed_by_the_refresh = controller.catalogue().policies_carried().len() - computed_before;
    assert!(
        computed_by_the_refresh <= 1,
        "{computed_by_the_refresh} computations for a refresh of two members"
    );
    until("no round is out", ended).await;

    // The index reads again, with no new revision: the whole set is sent, and then nothing is owed.
    repair(&documents);
    passes(&hosted, 3).await;
    until("no round is out", ended).await;
    let settled = frames();
    passes(&hosted, 2).await;
    assert_eq!(frames(), settled, "the whole set was sent and answered");
    assert_eq!(
        hosted.counted_once_known().await,
        Nullable::some(U64::new(0))
    );
    assert!(hosted.pending().await.is_empty());
}

/// A whole result that a computation made before an index became unreadable is carried by no frame
/// sent after a partial one: it would clear what the host owes the worker, and the host would stop
/// asking while the index still cannot be read. The computation of a pass stops at its package
/// checks, the index is damaged, a list refresh computes a partial result and sends its frame, and
/// the first computation is then let go: no frame that carries the whole set is sent, the worker
/// is still owed one and is asked at the next pass; once the index reads again one whole frame is
/// sent and nothing is owed. Every wait has its own bound.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_whole_result_that_began_before_a_partial_one_is_carried_by_no_frame_after_it() {
    use kr_controller::catalogue::TestingPoint;
    use kr_protocol::hostinfo::configuration::{Change, ConfiguredEnrolmentBudgets};
    let hosted = Hosted::start().await;
    let member = hosted.session().await.session.session_id;
    assert!(hosted.counted_once_known().await.is_present());
    let controller = Arc::clone(hosted.controller());
    let frames = || controller.frames_sent();
    let whole_frames = || controller.whole_frames_sent();
    let ended = || !controller.admission_round_out(member);
    passes(&hosted, 2).await;

    // The first computation to reach its package checks, which is the pass that the limit's new
    // revision asks for, holds there until the test lets it go.
    let (entered, entering) = std::sync::mpsc::channel::<()>();
    let (release, released) = std::sync::mpsc::channel::<()>();
    let (entered, released) = (Mutex::new(entered), Mutex::new(released));
    let first = std::sync::atomic::AtomicBool::new(true);
    controller.catalogue().at_testing_point(move |point| {
        if point == TestingPoint::PackageChecks
            && first.swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            let _ = entered.lock().expect("the channel").send(());
            let _ = released.lock().expect("the channel").recv_timeout(PATIENCE);
        }
    });
    let passes_before = controller.passes_done();
    let limit = {
        let controller = Arc::clone(&controller);
        tokio::spawn(async move {
            controller
                .apply_configuration(&Change::Enrolment(ConfiguredEnrolmentBudgets {
                    package_bytes: Nullable::some(1),
                    ..ConfiguredEnrolmentBudgets::default()
                }))
                .await
                .map(|_| ())
        })
    };
    tokio::task::spawn_blocking(move || entering.recv_timeout(PATIENCE))
        .await
        .expect("the wait ends")
        .expect("the pass's computation is checking its packages");
    let held_since = std::time::Instant::now();

    // The index is damaged and a list refresh computes a partial result and sends its frame.
    let documents = index_documents(&hosted.tree.environment());
    damage(&documents);
    let (whole_before, frames_before) = (whole_frames(), frames());
    let listed = hosted.summary().await;
    let (reason, _) = left_out(&listed);
    assert_eq!(
        reason,
        wire::PluginLeftOutReason::Incomplete,
        "the refresh met the index as it is"
    );
    assert!(frames() > frames_before, "the refresh sent its frame");
    assert_eq!(
        whole_frames(),
        whole_before,
        "the refresh's frame is partial"
    );

    // The first computation is let go: what it made before the damage is carried by no frame.
    assert!(
        held_since.elapsed() < HOLD_WITHIN_PASS_BOUND,
        "the pass was held for {:?}, so its own bound may have ended its computation before it \
         was let go and the case did not run the sequence it names",
        held_since.elapsed()
    );
    drop(release);
    until("the pass runs to its end", || {
        controller.passes_done() > passes_before
    })
    .await;
    until("no round is out", ended).await;
    assert_eq!(
        whole_frames(),
        whole_before,
        "no frame that carries the whole set was sent after the partial one while the index cannot be read"
    );
    let before = frames();
    passes(&hosted, 1).await;
    assert!(
        frames() > before,
        "the worker is still owed the whole set: the next pass asks it again"
    );
    until("no round is out", ended).await;

    // The index reads again, with no new revision: one whole frame is sent, and then nothing is
    // owed.
    repair(&documents);
    passes(&hosted, 3).await;
    until("no round is out", ended).await;
    assert_eq!(
        whole_frames(),
        whole_before + 1,
        "one whole frame is sent once the index reads again"
    );
    let settled = frames();
    passes(&hosted, 2).await;
    assert_eq!(frames(), settled, "the whole frame cleared what was owed");
    let _ = tokio::time::timeout(PATIENCE, limit)
        .await
        .expect("the limit's change ends");
}

/// Once a refresh sends a partial update, a whole result recorded before it may no longer
/// supply candidates. A legacy worker must stay unbound and pending until a fresh snapshot
/// verifies the package at the same revision.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_whole_result_recorded_before_a_partial_one_does_not_end_what_the_worker_is_owed() {
    use kr_controller::catalogue::{TestingPoint, admissions::Recipient};
    use kr_protocol::hostinfo::configuration::{Change, ConfiguredEnrolmentBudgets};
    let hosted = Hosted::start().await;
    let created = hosted.session().await;
    let member = created.session.session_id;
    assert!(hosted.counted_once_known().await.is_present());
    let controller = Arc::clone(hosted.controller());
    let frames = || controller.frames_sent();
    let whole_frames = || controller.whole_frames_sent();
    let ended = || !controller.admission_round_out(member);
    let descriptor = kr_ipc::descriptor::read_all(&hosted.tree.environment())
        .expect("the worker directory")
        .pop()
        .expect("one worker")
        .descriptor
        .expect("published");
    assert_eq!(descriptor.session_id, member);
    let endpoint = kr_ipc::paths::Endpoint::from_path(&descriptor.endpoint).expect("an endpoint");
    let link = kr_ipc::client::BoundLink::connect(&endpoint, build())
        .await
        .expect("the worker hello");
    let recipient = Recipient::for_link(&link);
    drop(link);
    eprintln!("catalogue recipient {recipient:?}");
    let legacy = recipient == Recipient::Legacy;

    let program = hosted.tree.root().join("example-agent");
    kr_ipc::testing::place_and_start_once(
        &std::env::current_exe().expect("the test program"),
        &program,
        &["--exact", "the_stand_in_program", "--test-threads", "1"],
    );
    let running = hosted.tree.root().join("stand-in-running");
    let _typing = hosted
        .type_into(
            &created,
            &format!(
                "{STAND_IN}=120 {STAND_IN_RUNNING}='{}' '{}' --exact the_stand_in_program \
                 --test-threads 1\n",
                running.display(),
                program.display()
            ),
        )
        .await;
    started_as(&running).await;
    assert_eq!(hosted.counted_as(1).await, Nullable::some(U64::new(1)));
    passes(&hosted, 2).await;
    let live = controller.reported_releases();
    assert_eq!(live.len(), 1);

    // The first computation to be recorded, which is the pass that the limit's new revision asks
    // for, holds there until the test lets it go: its result is whole and is in the cache.
    let (entered, entering) = std::sync::mpsc::channel::<()>();
    let (release, released) = std::sync::mpsc::channel::<()>();
    let (entered, released) = (Mutex::new(entered), Mutex::new(released));
    let first = std::sync::atomic::AtomicBool::new(true);
    controller.catalogue().at_testing_point(move |point| {
        if point == TestingPoint::Recorded && first.swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            let _ = entered.lock().expect("the channel").send(());
            let _ = released.lock().expect("the channel").recv_timeout(PATIENCE);
        }
    });
    let passes_before = controller.passes_done();
    let pass_began = std::time::Instant::now();
    let limit = {
        let controller = Arc::clone(&controller);
        tokio::spawn(async move {
            controller
                .apply_configuration(&Change::Enrolment(ConfiguredEnrolmentBudgets {
                    package_bytes: Nullable::some(1024 * 1024),
                    ..ConfiguredEnrolmentBudgets::default()
                }))
                .await
                .map(|_| ())
        })
    };
    tokio::task::spawn_blocking(move || entering.recv_timeout(PATIENCE))
        .await
        .expect("the wait ends")
        .expect("the pass's computation was recorded");

    let held = controller
        .catalogue()
        .snapshot_within(
            std::slice::from_ref(&live[0].0),
            tokio::time::Instant::now() + PATIENCE,
        )
        .await
        .expect("the cached result");
    assert!(
        held.packages
            .iter()
            .any(|package| package.plugin_id == plugin())
    );

    // The index is damaged. A computation for another set of live releases holds a release back
    // and takes the recorded whole result out of the cache; a list refresh then meets the index as
    // it is and sends its partial frame.
    let documents = index_documents(&hosted.tree.environment());
    damage(&documents);
    let other = LiveRelease {
        package_digest: kr_protocol::scalars::Digest256::from_bytes([9; 32]),
        ..hosted.example.clone()
    };
    let partial = controller
        .catalogue()
        .snapshot_within(
            std::slice::from_ref(&other),
            tokio::time::Instant::now() + PATIENCE,
        )
        .await
        .expect("computed");
    assert!(partial.is_partial(), "{partial:?}");
    assert_eq!(partial.revision, held.revision);
    assert!(partial.epoch > held.epoch);
    let (whole_before, frames_before) = (whole_frames(), frames());
    let listed = hosted.summary().await;
    let (reason, _) = left_out(&listed);
    assert_eq!(
        reason,
        wire::PluginLeftOutReason::Incomplete,
        "the refresh met the index as it is"
    );
    assert!(frames() > frames_before, "the refresh sent its frame");
    assert_eq!(
        whole_frames(),
        whole_before,
        "the refresh's frame is partial"
    );

    let remaining = if legacy { Vec::new() } else { live };
    assert_eq!(controller.reported_releases(), remaining);
    assert_eq!(
        listed.live_bindings,
        if legacy {
            Nullable::null()
        } else {
            Nullable::some(U64::new(1))
        }
    );
    assert_eq!(hosted.pending().await.len(), usize::from(legacy));

    // Release the earlier computation while the index is still unreadable.
    assert!(
        pass_began.elapsed() < PASS_BOUND_FROM_ITS_START,
        "the pass began {:?} ago, so its own bound may have ended its computation before it was \
         let go and the case did not run the sequence it names",
        pass_began.elapsed()
    );
    drop(release);
    until("the pass runs to its end", || {
        controller.passes_done() > passes_before
    })
    .await;
    until("no round is out", ended).await;
    assert_eq!(
        controller.reported_releases(),
        remaining,
        "an old candidate must not rebind the instance"
    );
    assert_eq!(
        hosted.pending().await.len(),
        usize::from(legacy),
        "an old report cannot restore known counts"
    );
    assert_eq!(
        whole_frames(),
        whole_before,
        "a stale result must not get a new frame"
    );
    let before = frames();
    passes(&hosted, 1).await;
    assert!(
        frames() > before,
        "the worker is still owed the whole set: the next pass asks it again"
    );
    until("no round is out", ended).await;

    // The index reads again, with no new revision: one whole frame of a later computation is sent,
    // and then nothing is owed.
    repair(&documents);
    passes(&hosted, 3).await;
    until("no round is out", ended).await;
    assert_eq!(
        whole_frames(),
        whole_before + 1,
        "one more whole frame is sent once the index reads again"
    );
    let settled = frames();
    passes(&hosted, 2).await;
    assert_eq!(frames(), settled, "the whole frame cleared what was owed");
    assert_eq!(
        controller
            .catalogue()
            .admission_revision()
            .await
            .expect("revision"),
        held.revision
    );
    assert!(hosted.pending().await.is_empty());
    assert_eq!(hosted.counted_as(1).await, Nullable::some(U64::new(1)));
    tokio::time::timeout(PATIENCE, limit)
        .await
        .expect("the limit's change ends")
        .expect("the change task")
        .expect("the new limit");
}

/// A reserved round can lose its snapshot while it waits for the worker's link. Its
/// report must not replace the last live report, and the next pass must retry.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_snapshot_overtaken_during_the_link_wait_does_not_reach_the_worker() {
    use kr_controller::catalogue::TestingPoint;
    let hosted = Hosted::start().await;
    let member = hosted.session().await.session.session_id;
    assert!(hosted.counted_once_known().await.is_present());
    passes(&hosted, 2).await;
    let controller = hosted.controller();
    let (entered, entering) = std::sync::mpsc::channel::<()>();
    let (release, released) = std::sync::mpsc::channel::<()>();
    let released = Mutex::new(released);
    controller.catalogue().at_testing_point(move |point| {
        if point == TestingPoint::Reserved && entered.send(()).is_ok() {
            tokio::task::block_in_place(|| {
                let _ = released.lock().expect("the channel").recv_timeout(PATIENCE);
            });
        }
    });

    // The marker makes a pass due. The worker's own next report omits it.
    assert!(controller.report_ending_binding(member, hosted.example.clone()));
    let before = controller.passes_done();
    controller.ask_for_admissions_pass();
    tokio::task::spawn_blocking(move || entering.recv_timeout(PATIENCE))
        .await
        .expect("the wait ends")
        .expect("the frame is reserved");
    assert!(controller.admission_round_out(member));
    let documents = index_documents(&hosted.tree.environment());
    damage(&documents);
    let newer = controller
        .catalogue()
        .snapshot_within(&[], tokio::time::Instant::now() + PATIENCE)
        .await
        .expect("the changed live set");
    assert!(newer.is_partial());
    drop(release);
    until("the reserved round ends", || {
        controller.passes_done() > before && !controller.admission_round_out(member)
    })
    .await;
    assert_eq!(
        controller.reported_releases(),
        vec![(hosted.example.clone(), true)],
        "the obsolete frame must not elicit a new report"
    );
    assert_eq!(hosted.pending().await.len(), 1);
    passes(&hosted, 1).await;
    assert!(
        controller.reported_releases().is_empty(),
        "a fresh partial round reaches the worker"
    );
    repair(&documents);
    assert_eq!(
        hosted.counted_once_known().await,
        Nullable::some(U64::new(0))
    );
}

/// A partial plan can include candidates from a second catalogue. If that catalogue's
/// index fails before the plan finishes, those candidates also need a new check.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_partial_plan_cannot_republish_candidates_from_another_damaged_index() {
    use kr_controller::catalogue::TestingPoint;
    let hosted = Hosted::start_with_second().await;
    let documents = index_documents(&hosted.tree.environment());
    let second = hosted.second.as_ref().expect("the second catalogue");
    damage(&documents_of(&documents, &second.origin.enrolment_key));
    let controller = hosted.controller();
    let deadline = tokio::time::Instant::now() + PATIENCE;
    let initial = controller
        .catalogue()
        .snapshot_within(&[], deadline)
        .await
        .expect("one unreadable index");
    assert!(initial.is_partial());
    assert!(
        initial
            .packages
            .iter()
            .any(|package| package.plugin_id == plugin())
    );

    let (entered, entering) = std::sync::mpsc::channel::<()>();
    let (release, released) = std::sync::mpsc::channel::<()>();
    let released = Mutex::new(released);
    controller.catalogue().at_testing_point(move |point| {
        if point == TestingPoint::PackageChecks && entered.send(()).is_ok() {
            let _ = released.lock().expect("the channel").recv_timeout(PATIENCE);
        }
    });
    let first = {
        let controller = Arc::clone(controller);
        tokio::spawn(async move { controller.catalogue().snapshot_within(&[], deadline).await })
    };
    tokio::task::spawn_blocking(move || entering.recv_timeout(PATIENCE))
        .await
        .expect("the wait ends")
        .expect("the original plan is ready");
    damage(&documents_of(
        &documents,
        &hosted.example.origin.enrolment_key,
    ));
    let latest = controller
        .catalogue()
        .snapshot_within(&[], deadline)
        .await
        .expect("two unreadable indexes");
    assert!(latest.is_partial() && latest.packages.is_empty());
    drop(release);
    let result = first
        .await
        .expect("the task ends")
        .expect("the plan is retried");
    assert!(
        result.packages.is_empty(),
        "the earlier plan must not restore the first candidate"
    );
    assert_eq!(result.withheld, latest.withheld);
    assert_eq!(result.revision, latest.revision);
    assert_eq!(result.epoch, latest.epoch);
}

/// A refresh whose one computation of the admissions fails starts no round from it: a round that
/// finds no snapshot given computes one of its own, so each worker would cost a computation after
/// the shared attempt. The first computation is held past the bound of the read, two workers are
/// recorded, and the computations that reach their package checks are counted: one, the shared
/// attempt, and none after it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_refresh_whose_shared_computation_fails_computes_nothing_for_each_worker() {
    use kr_controller::catalogue::TestingPoint;
    let hosted = Hosted::start().await;
    let members = [
        hosted.session().await.session.session_id,
        hosted.session().await.session.session_id,
    ];
    assert!(hosted.counted_once_known().await.is_present());
    let controller = Arc::clone(hosted.controller());
    let ended = || {
        members
            .iter()
            .all(|member| !controller.admission_round_out(*member))
    };
    passes(&hosted, 2).await;
    until("no round is out", ended).await;

    // A computation for another set of live releases takes the whole result out of the cache,
    // which holds one result for one set, so the refresh below has to compute its own.
    let other = LiveRelease {
        package_digest: kr_protocol::scalars::Digest256::from_bytes([9; 32]),
        ..hosted.example.clone()
    };
    let elsewhere = controller
        .catalogue()
        .snapshot_within(
            std::slice::from_ref(&other),
            tokio::time::Instant::now() + PATIENCE,
        )
        .await
        .expect("computed");
    assert!(!elsewhere.is_partial(), "{elsewhere:?}");

    // Each computation that reaches its package checks from now on is counted; the first is held
    // there until the test lets it go, which is past the bound of the read that asked for it.
    let reached = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (release, released) = std::sync::mpsc::channel::<()>();
    let released = Mutex::new(released);
    let counted = Arc::clone(&reached);
    controller.catalogue().at_testing_point(move |point| {
        if point == TestingPoint::PackageChecks
            && counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0
        {
            let _ = released.lock().expect("the channel").recv_timeout(PATIENCE);
        }
    });

    let _ = hosted.summary().await;
    assert!(
        reached.load(std::sync::atomic::Ordering::SeqCst) >= 1,
        "the control: the refresh's computation reached its package checks and was held there"
    );
    // The rounds that a refresh leaves to finish on their own begin at once, and a computation
    // for each would reach its package checks within a moment.
    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    assert_eq!(
        reached.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "one computation for the refresh and none for each worker after it"
    );
    drop(release);
    until("no round is out", ended).await;
}

/// Waits until the file `running` holds the process identifier of a stand-in program that has
/// started, and returns it.
async fn started_as(running: &Path) -> u32 {
    let mut pid = None;
    until("the program the line started runs", || {
        pid = std::fs::read_to_string(running)
            .ok()
            .and_then(|said| said.trim().parse::<u32>().ok());
        pid.is_some()
    })
    .await;
    pid.expect("the wait ended on a process identifier")
}

/// With two catalogues enrolled and the index of one of them unreadable, a worker that is new gets
/// the readable catalogue's package and binds a program it recognises; the unreadable catalogue's
/// package is held back, and a program that only it recognises is not adopted. The host asks the
/// new worker again at each pass while the fault lasts, with no new revision; once the index reads
/// again the whole set is sent, the program that was running is adopted and bound, and nothing is
/// owed.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_worker_started_while_one_index_cannot_be_read_binds_the_readable_catalogues_package() {
    let mut hosted = Hosted::start_with_second().await;
    let second = hosted.second.clone().expect("a second catalogue");
    let documents = documents_of(
        &index_documents(&hosted.tree.environment()),
        &second.origin.enrolment_key,
    );
    assert!(!documents.is_empty(), "the second catalogue holds an index");
    // The index is read when the admissions are next computed, which a daemon that starts again
    // does before it has any snapshot to serve.
    hosted.restart_after(|_| damage(&documents)).await;

    let controller = Arc::clone(hosted.controller());
    let created = hosted.session().await;
    let member = created.session.session_id;
    let frames = || controller.frames_sent();
    let ended = || !controller.admission_round_out(member);

    // Both programs run in the terminal's foreground, which is what a worker adopts from: a
    // pipeline holds them in one process group.
    let example_program = hosted.tree.root().join("example-agent");
    let second_program = hosted.tree.root().join(SECOND_PROGRAM);
    let args = ["--exact", "the_stand_in_program", "--test-threads", "1"];
    for program in [&example_program, &second_program] {
        kr_ipc::testing::place_and_start_once(
            &std::env::current_exe().expect("this test's own binary"),
            program,
            &args,
        );
    }
    let example_running = hosted.tree.root().join("example-running");
    let second_running = hosted.tree.root().join("second-running");
    let line = |running: &Path, program: &Path| {
        format!(
            "{STAND_IN}=120 {STAND_IN_RUNNING}='{}' '{}' --exact the_stand_in_program \
             --test-threads 1",
            running.display(),
            program.display()
        )
    };
    let _typing = hosted
        .type_into(
            &created,
            &format!(
                "{} | {}\n",
                line(&second_running, &second_program),
                line(&example_running, &example_program)
            ),
        )
        .await;
    started_as(&example_running).await;
    started_as(&second_running).await;

    // While the fault lasts the host sends the new worker the set it can decide at each pass, so
    // frames are sent: a pass ends by its own signal, and the count is read once both have ended.
    let sent_before = frames();
    passes(&hosted, 2).await;
    let sent_after = frames();
    assert!(
        sent_after > sent_before,
        "the new worker is sent a round at a pass while one index cannot be read: \
         {sent_before} frames before two passes, {sent_after} after"
    );

    // Asks the worker again until it reports a release of the readable catalogue, for as long as
    // the patience lasts; what it reports is then read once more, as the claim.
    let readable_reported = || {
        controller
            .reported_releases()
            .iter()
            .any(|(release, _)| release.origin.enrolment_key == hosted.example.origin.enrolment_key)
    };
    let deadline = tokio::time::Instant::now() + PATIENCE;
    while !readable_reported() && tokio::time::Instant::now() < deadline {
        let _ = hosted.counted().await;
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert!(
        readable_reported(),
        "the readable catalogue's package binds in the new worker: {:?}",
        controller.reported_releases()
    );
    assert_eq!(
        hosted.counted_as(1).await,
        Nullable::some(U64::new(1)),
        "and it is counted as one live binding"
    );
    assert_eq!(
        hosted.summary_of(&second_plugin()).await.live_bindings,
        Nullable::some(U64::new(0)),
        "the held back package binds nothing: its program is not adopted"
    );
    let (reason, _) = left_out(&hosted.summary_of(&second_plugin()).await);
    assert_eq!(reason, wire::PluginLeftOutReason::Incomplete);
    let reported = controller.reported_releases();
    assert!(
        reported
            .iter()
            .any(|(release, _)| release.origin.enrolment_key == hosted.example.origin.enrolment_key),
        "the worker reports the readable catalogue's release: {reported:?}"
    );
    assert!(
        reported
            .iter()
            .all(|(release, _)| release.origin.enrolment_key != second.origin.enrolment_key),
        "the worker reports no release of the unreadable catalogue: {reported:?}"
    );

    // The fault lasts and nothing moves: the new worker is asked again at the next pass.
    let before = frames();
    passes(&hosted, 1).await;
    until("the new worker is asked again", || {
        frames() > before && ended()
    })
    .await;

    // The index reads again, with no new revision: the whole set is sent, and then nothing is owed.
    repair(&documents);
    passes(&hosted, 3).await;
    until("no round is out", ended).await;
    let settled = frames();
    passes(&hosted, 2).await;
    assert_eq!(frames(), settled, "the whole set was sent and answered");
    assert!(hosted.pending().await.is_empty());
    assert_eq!(
        hosted.counted_for(&second_plugin(), 1).await,
        Nullable::some(U64::new(1)),
        "the program that was running is bound once the package is sent"
    );
    assert_eq!(
        hosted.counted_for(&plugin(), 1).await,
        Nullable::some(U64::new(1)),
        "and the readable catalogue's binding stays"
    );
    assert_eq!(
        hosted.summary_of(&second_plugin()).await.admission,
        Nullable::some(wire::PluginAdmission::Admitted)
    );
}

/// KR-REQ-23.29: the environment check: an installation for another platform is left out of what
/// new bindings on this host may use.
///
/// An installation whose own manifest names only another platform is listed as one this host
/// does not support.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn plugin_list_names_an_installation_this_host_does_not_support() {
    use kr_plugin_sdk::matching::{Architecture, OperatingSystem, PlatformSupport};
    let home = tempfile::tempdir().expect("a directory on the internal disk");
    let elsewhere = if kr_plugin_catalogue::this_host().os == Some(OperatingSystem::MacOs) {
        PlatformSupport {
            os: OperatingSystem::Linux,
            architectures: vec![Architecture::X86_64],
        }
    } else {
        PlatformSupport {
            os: OperatingSystem::MacOs,
            architectures: vec![Architecture::Aarch64],
        }
    };
    let generation = generations::Generation::build(
        home.path(),
        generations::GenerationSpec {
            platforms: Some(vec![elsewhere]),
            ..generations::GenerationSpec::default()
        },
    )
    .await;
    let hosted = Hosted::start_from(&generation.directory(), false).await;
    let (reason, detail) = left_out(&hosted.summary().await);
    assert_eq!(reason, wire::PluginLeftOutReason::Unsupported);
    assert!(
        detail.contains(plugin().as_str()) && detail.contains("operating system"),
        "{detail}"
    );
}

/// Writes the host's configuration document naming `policy`, at the revision after the one on
/// disk, as a person editing their own file does.
fn name_the_policy(hosted: &Hosted, policy: kr_protocol::admission::RevocationPolicy) {
    let path = kr_worker::config::document_path(&hosted.tree.environment());
    let mut document: serde_json::Value = match std::fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes).expect("a document this host wrote"),
        Err(_) => serde_json::to_value(
            kr_protocol::hostinfo::configuration::ConfigurationDocument::empty(),
        )
        .expect("an empty document"),
    };
    let revision = document["revision"].as_u64().expect("a revision") + 1;
    document["revision"] = serde_json::json!(revision);
    document["ceilings"]["disable_policy"] = serde_json::to_value(policy).expect("a policy");
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("the state directory");
    }
    kr_ipc::paths::write_owner_only_file(
        &path,
        serde_json::to_string(&document).expect("JSON").as_bytes(),
    )
    .expect("the document");
}

/// The catalogue's records, where a test reads or edits them while the daemon is stopped.
fn catalogue_records(environment: &kr_ipc::paths::EnvironmentPaths) -> std::path::PathBuf {
    environment
        .state_dir()
        .join("catalogue")
        .join(kr_plugin_catalogue::db::DATABASE_FILE)
}

/// KR-REQ-25.22: no snapshot a restarted daemon computes for a worker that outlived the last one
/// carries the policy the catalogue recorded rather than the one this host's configuration
/// decides. The document is already accepted and only the catalogue's record differs (a store
/// restored from an older copy), so no acceptance at start puts the policy in force: it is put in
/// force when the catalogue opens, before the cadence that sends the first round starts.
///
/// The record that differs is a commit made before the daemon has counted its workers, and a
/// release an upgrade left, which a surviving worker may still hold, is still there once the
/// daemon has started: a commit forgets a retired release only once the workers are counted.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_worker_that_outlives_a_restart_is_first_sent_the_policy_the_configuration_decides() {
    use kr_protocol::admission::RevocationPolicy;
    let mut hosted = Hosted::start().await;
    let _session = hosted.session().await;
    name_the_policy(&hosted, RevocationPolicy::DisableAtOnce);
    drop(hosted.controller().effective_configuration().await);
    assert!(hosted.counted_once_known().await.is_present());
    assert_eq!(
        hosted.controller().catalogue().policies_carried().last(),
        Some(&RevocationPolicy::DisableAtOnce),
        "control: the worker was handed the policy the document names"
    );

    let environment_id = hosted.tree.environment_id();
    hosted
        .restart_after(|environment| {
            let mut catalogue = Catalogue::open_environment(
                &environment.state_dir().join("catalogue"),
                std::sync::Arc::new(kr_plugin_catalogue::UnboundBroker),
                Arc::new(RepositoryTransport::local_only(
                    "this test reaches no repository",
                )),
                environment.environment_id(),
                environment.state_root(),
            )
            .expect("the catalogue's records");
            catalogue
                .set_disable_policy(kr_plugin_catalogue::DisablePolicy::WarnOnly)
                .expect("the older record");
            drop(catalogue);
            rusqlite::Connection::open(catalogue_records(environment))
                .expect("the catalogue's records")
                .execute(
                    "INSERT INTO retired_releases
                         (environment_id, plugin_id, package_digest, enrolment_key,
                          repository_id, cap)
                     VALUES (?1, 'kalareach/example', ?2, ?3, 'development', '[]')",
                    rusqlite::params![
                        environment_id.to_string(),
                        kr_plugin_sdk::digest::PayloadDigest::of(b"a release").to_string(),
                        kr_plugin_catalogue::EnrolmentKey::generate()
                            .expect("a key")
                            .as_str(),
                    ],
                )
                .expect("a retired release");
        })
        .await;
    let retired: i64 = rusqlite::Connection::open(catalogue_records(&hosted.tree.environment()))
        .expect("the catalogue's records")
        .query_row("SELECT COUNT(*) FROM retired_releases", [], |row| {
            row.get(0)
        })
        .expect("a count");
    assert_eq!(
        retired, 1,
        "the commit that put the policy in force when the catalogue opened forgot a release \
         before the workers were counted"
    );
    assert!(hosted.counted_once_known().await.is_present());
    let carried = hosted.controller().catalogue().policies_carried();
    assert!(!carried.is_empty(), "the worker was sent a round");
    assert!(
        carried
            .iter()
            .all(|policy| *policy == RevocationPolicy::DisableAtOnce),
        "no snapshot the restarted daemon computed carried the recorded policy: {carried:?}"
    );
}

/// KR-REQ-25.22: a policy that moves asks the admissions cadence for a pass at once, as a package
/// limit does, and the pass sends a worker that has not answered at the new revision a round: no
/// worker waits for the cadence's next tick to be told.
///
/// What decides the case is a count of the passes asked for ahead of a tick, which a change makes
/// and a tick does not, so no wait stands in for it: the count moves when the policy moves,
/// stays where it is when the same document is accepted again, and the pass it asked for sends the
/// stopped worker its round. The wait for that round only ends a case whose pass never came.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_policy_that_moves_sends_every_worker_a_round_at_once() {
    use kr_protocol::admission::RevocationPolicy;
    let hosted = Hosted::start().await;
    let created = hosted.session().await;
    let session_id = created.session.session_id;
    let worker = hosted
        .launched_for(Some(session_id))
        .await
        .process
        .expect("started");
    assert!(hosted.counted_once_known().await.is_present());
    assert!(hosted.pending().await.is_empty());

    let stopped = Stopped::stop(&worker);
    let asked = hosted.controller().passes_asked();
    name_the_policy(&hosted, RevocationPolicy::DisableAtNextAdmission);
    drop(hosted.controller().effective_configuration().await);
    assert!(
        hosted.controller().passes_asked() > asked,
        "the policy moving asked the cadence for a pass"
    );
    assert_eq!(
        hosted.pending().await,
        vec![format!("session {session_id}")],
        "the worker is pending at the revision the policy moved"
    );
    let deadline = tokio::time::Instant::now() + PATIENCE;
    while !hosted.controller().admission_round_out(session_id) {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the pass the policy asked for sent no round"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // The same document accepted again moves nothing and asks for nothing.
    let asked = hosted.controller().passes_asked();
    drop(hosted.controller().effective_configuration().await);
    assert_eq!(hosted.controller().passes_asked(), asked);

    drop(stopped);
    assert_eq!(
        hosted.counted_once_known().await,
        Nullable::some(U64::new(0)),
        "the worker answers at the new revision"
    );
    assert!(hosted.pending().await.is_empty());
    assert_eq!(
        hosted.controller().catalogue().policies_carried().last(),
        Some(&RevocationPolicy::DisableAtNextAdmission)
    );
}

/// Stop the first computation or exchange at a specific point. A timeout cannot release an operation unnoticed.
fn pause_at(
    controller: &Controller,
    point: kr_controller::catalogue::TestingPoint,
) -> (std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<()>) {
    let (entered, entering) = std::sync::mpsc::channel();
    let (release, released) = std::sync::mpsc::channel();
    let released = Mutex::new(released);
    let first = std::sync::atomic::AtomicBool::new(true);
    controller.catalogue().at_testing_point(move |at| {
        if at == point && first.swap(false, std::sync::atomic::Ordering::SeqCst) {
            let _ = entered.send(());
            tokio::task::block_in_place(|| {
                released
                    .lock()
                    .expect("the channel")
                    .recv_timeout(PATIENCE)
                    .expect("the test released the operation");
            });
        }
    });
    (entering, release)
}

async fn paused(entering: std::sync::mpsc::Receiver<()>) {
    tokio::task::spawn_blocking(move || entering.recv_timeout(PATIENCE))
        .await
        .expect("the wait ends")
        .expect("the operation reached its pause");
}

async fn settled(hosted: &Hosted) -> SessionId {
    let member = hosted.session().await.session.session_id;
    assert!(hosted.counted_once_known().await.is_present());
    passes(hosted, 2).await;
    assert!(hosted.pending().await.is_empty());
    assert!(!hosted.controller().admission_round_out(member));
    member
}

// A different live set forces a read even when a whole snapshot is already available.
async fn read_with_example(hosted: &Hosted) -> kr_controller::catalogue::admissions::Snapshot {
    hosted
        .controller()
        .catalogue()
        .snapshot_within(
            std::slice::from_ref(&hosted.example),
            tokio::time::Instant::now() + PATIENCE,
        )
        .await
        .expect("the snapshot of the example release")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_retry_covers_an_origin_reported_while_the_packages_were_checked() {
    use kr_controller::catalogue::{TestingPoint, admissions::Recipient, bridge::key_of};
    use kr_protocol::admission::FrameId;
    use kr_protocol::ids::ControllerGeneration;

    let hosted = Hosted::start_with_second().await;
    let member = settled(&hosted).await;
    let controller = hosted.controller();
    let docs = documents_of(
        &index_documents(&hosted.tree.environment()),
        &hosted.example.origin.enrolment_key,
    );
    assert!(!docs.is_empty());
    assert_eq!(hosted.remove().await, Nullable::some(U64::new(0)));
    passes(&hosted, 2).await;
    assert!(!read_with_example(&hosted).await.is_partial());
    damage(&docs);
    let installed = hosted.second.clone().expect("the current installation");
    // Same package and digest, previously delivered through the other origin.
    let retired = LiveRelease {
        origin: hosted.example.origin.clone(),
        ..installed.clone()
    };
    let (entering, release) = pause_at(controller, TestingPoint::PackageChecks);
    let earlier = {
        let controller = Arc::clone(controller);
        tokio::spawn(async move { controller.snapshot_of_reports().await })
    };
    paused(entering).await;
    assert!(controller.report_ending_binding(member, retired.clone()));
    let partial = controller
        .snapshot_of_reports()
        .await
        .expect("the new report");
    assert!(partial.withheld.contains(&key_of(&retired)));
    assert!(
        partial
            .packages
            .iter()
            .any(|package| package.plugin_id == installed.plugin_id)
    );
    release.send(()).expect("the operation is still paused");
    let result = earlier.await.expect("the computation ended");
    assert!(result.is_some(), "the retry must read the updated reports");
    let retried = result.expect("the retry");
    let parts = retried
        .parts(
            hosted.environment_id,
            FrameId {
                generation: ControllerGeneration::new(1),
                revision: U64::new(retried.revision),
                round: U64::new(1),
            },
            Recipient::Legacy,
        )
        .expect("the legacy frame");
    assert!(
        parts.iter().all(|part| part.packages.is_empty()),
        "a live retired origin must prevent replacement candidates"
    );
    assert!(retried.withheld.contains(&key_of(&retired)));
    assert_eq!(controller.reported_releases(), vec![(retired, true)]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_new_report_invalidates_a_frame_before_reservation_and_after_the_link_wait() {
    use kr_controller::catalogue::TestingPoint;
    let hosted = Hosted::start().await;
    let member = settled(&hosted).await;
    let controller = hosted.controller();
    let held = controller
        .snapshot_of_reports()
        .await
        .expect("a whole snapshot");
    let (entering, release) = pause_at(controller, TestingPoint::Reserved);
    let reserved = {
        let controller = Arc::clone(controller);
        let given = held.clone();
        tokio::spawn(async move {
            controller
                .single_admissions_round(member, Some(given))
                .await
        })
    };
    paused(entering).await;
    let retired = LiveRelease {
        package_digest: kr_protocol::scalars::Digest256::from_bytes([7; 32]),
        ..hosted.example.clone()
    };
    assert!(controller.report_ending_binding(member, retired.clone()));
    release.send(()).expect("the operation is still paused");
    assert_eq!(
        reserved.await.expect("round"),
        None,
        "the link must not carry a frame that omitted a new report"
    );
    let before = controller.frames_sent();
    assert_eq!(
        controller.single_admissions_round(member, Some(held)).await,
        None
    );
    assert_eq!(
        controller.frames_sent(),
        before,
        "the uncovered release must prevent reservation"
    );
    assert_eq!(controller.reported_releases(), vec![(retired, true)]);
    assert_eq!(hosted.pending().await.len(), 1);
    passes(&hosted, 1).await;
    assert!(controller.reported_releases().is_empty());
    assert!(hosted.pending().await.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_timeout_after_a_whole_reservation_keeps_the_newer_partial_update_due() {
    let hosted = Hosted::start().await;
    let member = settled(&hosted).await;
    let controller = hosted.controller();
    let link = controller
        .hold_a_worker_link_for_tests(member)
        .await
        .expect("the link");
    let round = {
        let controller = Arc::clone(controller);
        tokio::spawn(async move { controller.single_admissions_round(member, None).await })
    };
    until("a whole reservation", || {
        controller.admission_round_out(member)
    })
    .await;
    damage(&index_documents(&hosted.tree.environment()));
    assert!(read_with_example(&hosted).await.is_partial());
    assert!(controller.admission_round_out(member));
    assert_eq!(round.await.expect("round"), None);
    drop(link);
    assert_eq!(
        hosted.pending().await.len(),
        1,
        "the failed whole frame must leave the newer partial update due"
    );
    let before = controller.frames_sent();
    passes(&hosted, 1).await;
    assert!(controller.frames_sent() > before);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_partial_result_during_an_exchange_prevents_reconciliation() {
    use kr_controller::catalogue::{TestingPoint, bridge::Acceptance};
    let hosted = Hosted::start().await;
    let member = settled(&hosted).await;
    let controller = hosted.controller();
    let (entering, release) = pause_at(controller, TestingPoint::Reply);
    let round = {
        let controller = Arc::clone(controller);
        tokio::spawn(async move { controller.single_admissions_round(member, None).await })
    };
    paused(entering).await;
    damage(&index_documents(&hosted.tree.environment()));
    assert!(read_with_example(&hosted).await.is_partial());
    release.send(()).expect("the operation is still paused");
    assert_eq!(round.await.expect("round"), Some(Acceptance::Partial));
    assert_eq!(hosted.pending().await.len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_repair_prevents_a_delayed_partial_frame_from_ending_a_binding() {
    use kr_controller::catalogue::{TestingPoint, bridge::Acceptance};
    let hosted = Hosted::start().await;
    let member = settled(&hosted).await;
    let controller = hosted.controller();
    assert!(!read_with_example(&hosted).await.is_partial());
    let docs = index_documents(&hosted.tree.environment());
    damage(&docs);
    let (entering, release) = pause_at(controller, TestingPoint::Recorded);
    let delayed = {
        let controller = Arc::clone(controller);
        tokio::spawn(async move {
            controller
                .catalogue()
                .snapshot_within(&[], tokio::time::Instant::now() + PATIENCE)
                .await
        })
    };
    paused(entering).await;
    repair(&docs);
    assert_eq!(
        controller.single_admissions_round(member, None).await,
        Some(Acceptance::Reconciled)
    );
    let before = controller.frames_sent();
    release.send(()).expect("the operation is still paused");
    let partial = delayed
        .await
        .expect("the computation ended")
        .expect("the snapshot completed within its deadline");
    assert!(partial.is_partial());
    let stale = controller
        .single_admissions_round(member, Some(partial))
        .await;
    assert_eq!(
        stale, None,
        "the superseded partial snapshot must not reach the worker"
    );
    assert_eq!(
        controller.frames_sent(),
        before,
        "the repair must supersede the delayed partial frame"
    );
    assert!(hosted.pending().await.is_empty());
    passes(&hosted, 1).await;
    assert_eq!(controller.frames_sent(), before);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn equivalent_partial_checks_share_an_epoch_and_keep_the_readable_package() {
    use kr_controller::catalogue::TestingPoint;
    let hosted = Hosted::start_with_second().await;
    let controller = hosted.controller();
    let second = hosted.second.as_ref().expect("second catalogue");
    let docs = documents_of(
        &index_documents(&hosted.tree.environment()),
        &second.origin.enrolment_key,
    );
    damage(&docs);
    let (entered, entering) = std::sync::mpsc::channel::<()>();
    let (release, released) = std::sync::mpsc::channel::<()>();
    let released = Mutex::new(released);
    controller.catalogue().at_testing_point(move |point| {
        if point == TestingPoint::PackageChecks && entered.send(()).is_ok() {
            released
                .lock()
                .expect("the channel")
                .recv_timeout(PATIENCE)
                .expect("the test released the operation");
        }
    });
    let checks: Vec<_> = (0..6)
        .map(|_| {
            let controller = Arc::clone(controller);
            tokio::spawn(async move { controller.snapshot_of_reports().await })
        })
        .collect();
    tokio::task::spawn_blocking(move || {
        for _ in 0..6 {
            entering
                .recv_timeout(PATIENCE)
                .expect("all six plans reached the package checks");
        }
    })
    .await
    .expect("the wait ends");
    for _ in 0..6 {
        release
            .send(())
            .expect("the package checks are still paused");
    }
    let mut results = Vec::new();
    for check in checks {
        results.push(check.await.expect("the computation ended"));
    }
    let first = results.iter().flatten().next().expect("one result");
    assert!(
        first.is_partial()
            && first
                .packages
                .iter()
                .any(|package| package.plugin_id == plugin())
    );
    assert!(
        results.iter().all(|result| result.as_ref() == Some(first)),
        "equivalent partial checks must retain the same readable package and epoch"
    );
    repair(&docs);
    let recovered = controller.snapshot_of_reports().await.expect("repair");
    assert!(!recovered.is_partial());
    assert!(recovered.epoch > first.epoch);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_partial_refresh_marks_a_busy_worker_pending_before_the_link_returns() {
    use kr_controller::catalogue::TestingPoint;
    let hosted = Hosted::start().await;
    let member = settled(&hosted).await;
    let controller = hosted.controller();
    let (entering, release) = pause_at(controller, TestingPoint::Reserved);
    let round = {
        let controller = Arc::clone(controller);
        tokio::spawn(async move { controller.single_admissions_round(member, None).await })
    };
    paused(entering).await;
    assert!(!read_with_example(&hosted).await.is_partial());
    damage(&index_documents(&hosted.tree.environment()));
    assert!(
        controller
            .snapshot_of_reports()
            .await
            .expect("the new snapshot")
            .is_partial()
    );
    let pending = hosted.pending().await;
    release.send(()).expect("the operation is still paused");
    assert_eq!(round.await.expect("round"), None);
    assert_eq!(
        pending.len(),
        1,
        "a busy worker must owe the partial update at publication"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn another_observation_of_the_same_fault_invalidates_an_unfinished_repair() {
    use kr_controller::catalogue::TestingPoint;
    let hosted = Hosted::start().await;
    let controller = hosted.controller();
    let documents = index_documents(&hosted.tree.environment());
    damage(&documents);
    let initial = controller.snapshot_of_reports().await.expect("fault");
    assert!(initial.is_partial());
    repair(&documents);
    let (entering, release) = pause_at(controller, TestingPoint::PackageChecks);
    let checking = {
        let controller = Arc::clone(controller);
        tokio::spawn(async move { controller.snapshot_of_reports().await })
    };
    paused(entering).await;
    damage(&documents);
    let repeated = controller.snapshot_of_reports().await.expect("fault again");
    assert_eq!(repeated, initial);
    release.send(()).expect("the operation is still paused");
    let result = checking
        .await
        .expect("computation ended")
        .expect("fresh check");
    assert_eq!(
        result, repeated,
        "the later damage cancels the apparent repair"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_session_still_accepts_terminal_input_when_its_launch_snapshot_expires() {
    use kr_controller::catalogue::TestingPoint;
    let hosted = Hosted::start().await;
    let controller = Arc::clone(hosted.controller());
    let (entering, release) = pause_at(&controller, TestingPoint::LaunchReserved);
    let documents = index_documents(&hosted.tree.environment());
    let example = hosted.example.clone();
    let change = tokio::spawn(async move {
        paused(entering).await;
        damage(&documents);
        let snapshot = controller
            .catalogue()
            .snapshot_within(&[example], tokio::time::Instant::now() + PATIENCE)
            .await
            .expect("the partial snapshot");
        assert!(snapshot.is_partial());
        release.send(()).expect("the operation is still paused");
    });
    let created = hosted.session().await;
    change.await.expect("the index changed before launch");
    let marker = hosted.tree.root().join("shell-reply");
    let _typing = hosted
        .type_into(&created, "printf ready > shell-reply\n")
        .await;
    until("the terminal ran the command", || {
        std::fs::read_to_string(&marker).is_ok_and(|text| text == "ready")
    })
    .await;
    let warning = format!(
        "session {}: the admissions changed before launch",
        created.session.session_id
    );
    assert!(
        hosted
            .controller()
            .catalogue_warnings()
            .await
            .iter()
            .any(|note| note.starts_with(&warning))
    );
    hosted.close(&created).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn publication_rechecks_reports_even_without_another_catalogue_computation() {
    use kr_controller::catalogue::{TestingPoint, bridge::key_of};
    let hosted = Hosted::start().await;
    let member = settled(&hosted).await;
    let controller = hosted.controller();
    let control = read_with_example(&hosted).await;
    let (entering, release) = pause_at(controller, TestingPoint::PackageChecks);
    let checking = {
        let controller = Arc::clone(controller);
        tokio::spawn(async move { controller.snapshot_of_reports().await })
    };
    paused(entering).await;
    let retired = LiveRelease {
        package_digest: kr_protocol::scalars::Digest256::from_bytes([7; 32]),
        ..hosted.example.clone()
    };
    assert!(controller.report_ending_binding(member, retired.clone()));
    release.send(()).expect("the operation is still paused");
    let result = checking.await.expect("the computation ended");
    assert!(
        result.is_some(),
        "a new report must trigger a retry before publication"
    );
    let fresh = result.expect("the retry");
    assert_eq!(fresh.epoch, control.epoch);
    assert!(fresh.covered().contains(&key_of(&retired)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_whole_repair_supersedes_a_partial_plan_still_checking_packages() {
    use kr_controller::catalogue::{TestingPoint, bridge::Acceptance};
    let hosted = Hosted::start().await;
    let member = settled(&hosted).await;
    let controller = hosted.controller();
    let original = read_with_example(&hosted).await;
    assert!(!original.is_partial());
    let documents = index_documents(&hosted.tree.environment());
    assert!(!documents.is_empty());
    damage(&documents);
    let (entering, release) = pause_at(controller, TestingPoint::PackageChecks);
    let earlier = {
        let controller = Arc::clone(controller);
        tokio::spawn(async move { controller.snapshot_of_reports().await })
    };
    paused(entering).await;
    repair(&documents);
    let repaired = controller
        .snapshot_of_reports()
        .await
        .expect("a fresh repair");
    assert_eq!(repaired.revision, original.revision);
    assert!(!repaired.is_partial() && !repaired.packages.is_empty());
    assert_eq!(
        controller
            .single_admissions_round(member, Some(repaired.clone()))
            .await,
        Some(Acceptance::Reconciled)
    );
    let before = controller.frames_sent();
    assert!(hosted.pending().await.is_empty());
    release.send(()).expect("the earlier check is still paused");
    let later = earlier
        .await
        .expect("the computation ended")
        .expect("the retry finished within its deadline");
    assert_eq!(
        later, repaired,
        "the delayed plan must not undo the verified repair"
    );
    assert!(hosted.pending().await.is_empty());
    passes(&hosted, 1).await;
    assert_eq!(
        controller.frames_sent(),
        before,
        "an obsolete fault must not trigger another pass"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_round_reserved_before_a_disable_cannot_send_the_old_revision() {
    use kr_controller::catalogue::{TestingPoint, bridge::Acceptance};
    let hosted = Hosted::start().await;
    let member = settled(&hosted).await;
    let controller = hosted.controller();
    let original = controller
        .snapshot_of_reports()
        .await
        .expect("admissions before disable");
    assert!(!original.is_partial() && !original.packages.is_empty());
    let (entering, release) = pause_at(controller, TestingPoint::Reserved);
    let round = {
        let controller = Arc::clone(controller);
        let snapshot = original.clone();
        tokio::spawn(async move {
            controller
                .single_admissions_round(member, Some(snapshot))
                .await
        })
    };
    paused(entering).await;
    controller
        .catalogue()
        .catalogue()
        .lock()
        .await
        .set_enabled(hosted.environment_id, &plugin(), false)
        .await
        .expect("the installation is disabled");
    let revision = controller
        .catalogue()
        .admission_revision()
        .await
        .expect("the new revision");
    assert!(revision > original.revision);
    let (rejected, reason) = std::sync::mpsc::channel();
    controller.catalogue().at_testing_point(move |point| {
        if point == TestingPoint::RoundSuperseded {
            let _ = rejected.send(());
        }
    });
    release.send(()).expect("the reservation is still paused");
    let result = round.await.expect("the round ended");
    assert_eq!(
        result, None,
        "the old revision must be withheld before transmission"
    );
    assert!(
        reason.try_recv().is_ok(),
        "the revision changed before the deadline"
    );
    assert_eq!(hosted.pending().await.len(), 1);
    let current = controller
        .snapshot_of_reports()
        .await
        .expect("admissions after disable");
    assert_eq!(current.revision, revision);
    assert!(!current.is_partial() && current.packages.is_empty());
    assert_eq!(
        controller
            .single_admissions_round(member, Some(current))
            .await,
        Some(Acceptance::Reconciled)
    );
    assert!(hosted.pending().await.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_earlier_whole_plan_cannot_hide_damage_read_before_its_publication() {
    use kr_controller::catalogue::TestingPoint;
    let hosted = Hosted::start().await;
    let controller = hosted.controller();
    let _ = read_with_example(&hosted).await;
    let (entering, release_whole) = pause_at(controller, TestingPoint::PackageChecks);
    let whole = {
        let controller = Arc::clone(controller);
        tokio::spawn(async move { controller.snapshot_of_reports().await })
    };
    paused(entering).await;
    damage(&index_documents(&hosted.tree.environment()));
    let (entering, release_partial) = pause_at(controller, TestingPoint::PackageChecks);
    let partial = {
        let controller = Arc::clone(controller);
        tokio::spawn(async move { controller.snapshot_of_reports().await })
    };
    paused(entering).await;
    release_whole.send(()).expect("the first plan is waiting");
    let before = whole
        .await
        .expect("the task ends")
        .expect("the first check finished");
    assert!(!before.is_partial());
    release_partial
        .send(())
        .expect("the second plan is waiting");
    let after = partial
        .await
        .expect("the task ends")
        .expect("the second check finished");
    assert!(
        after.is_partial(),
        "the newer observation must invalidate the cache"
    );
    assert_eq!(after.revision, before.revision);
    assert!(after.epoch > before.epoch);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_round_does_not_hold_the_worker_link_while_checking_the_revision() {
    use kr_controller::catalogue::TestingPoint;
    let hosted = Hosted::start().await;
    let member = settled(&hosted).await;
    let controller = hosted.controller();
    let snapshot = controller
        .snapshot_of_reports()
        .await
        .expect("a whole snapshot");
    let (entering, release) = pause_at(controller, TestingPoint::Records);
    let round = {
        let controller = Arc::clone(controller);
        tokio::spawn(async move {
            controller
                .single_admissions_round(member, Some(snapshot))
                .await
        })
    };
    paused(entering).await;
    let link = tokio::time::timeout(
        HOLD_WITHIN_PASS_BOUND,
        controller.hold_a_worker_link_for_tests(member),
    )
    .await
    .expect("the slot is free during the revision check")
    .expect("the link");
    release.send(()).expect("the revision check is waiting");
    let result = tokio::time::timeout(HOLD_WITHIN_PASS_BOUND, round)
        .await
        .expect("the round returns without waiting on the link")
        .expect("the task ends");
    assert_eq!(result, None);
    assert_eq!(
        hosted.pending().await.len(),
        1,
        "a busy link requires a new round"
    );
    drop(link);
    let sent = controller.frames_sent();
    passes(&hosted, 1).await;
    assert!(controller.frames_sent() > sent);
    assert!(hosted.pending().await.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_round_that_cannot_read_the_revision_in_time_leaves_a_retry_due() {
    use kr_controller::catalogue::TestingPoint;
    let hosted = Hosted::start().await;
    let member = settled(&hosted).await;
    let controller = hosted.controller();
    let snapshot = controller
        .snapshot_of_reports()
        .await
        .expect("a whole snapshot");
    let (entering, release) = pause_at(controller, TestingPoint::Records);
    let round = {
        let controller = Arc::clone(controller);
        tokio::spawn(async move {
            controller
                .single_admissions_round(member, Some(snapshot))
                .await
        })
    };
    paused(entering).await;
    let (unavailable, reason) = std::sync::mpsc::channel();
    controller.catalogue().at_testing_point(move |point| {
        if point == TestingPoint::RoundUnavailable {
            let _ = unavailable.send(());
        }
    });
    let result = tokio::time::timeout(PATIENCE, round)
        .await
        .expect("a bounded round")
        .expect("the task ends");
    release
        .send(())
        .expect("the revision read is still waiting");
    assert_eq!(result, None);
    assert!(
        reason.try_recv().is_ok(),
        "the controller could not verify the revision"
    );
    assert_eq!(
        hosted.pending().await.len(),
        1,
        "a failed revision check must leave a retry due"
    );
    let sent = controller.frames_sent();
    passes(&hosted, 1).await;
    assert!(controller.frames_sent() > sent);
    assert!(hosted.pending().await.is_empty());
}
