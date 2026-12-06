use std::sync::{Arc, Mutex};
use std::time::Duration;

use kr_crypto::store::MemoryStore;
use kr_ipc::peer::PeerIdentity;
use kr_protocol::envelope::{ActionTarget, MutationRequest, ParamsValue};
use kr_protocol::error::ErrorCode;
use kr_protocol::ids::{ActionId, ActionWindowId, BuildId, ConnectionId, RequestId};
use kr_protocol::method::{Method, MethodVersion};
use kr_protocol::scalars::{DurationMs, Nullable};
use kr_protocol::session::{LaunchProfile, Presentation, SessionCreateParams, ShellMode};
use kr_transport::window::{AcceptedDeadline, DeadlineBound};

use crate::error::ControllerError;
use crate::registry::LaunchPhase;
use crate::service::{Controller, ControllerSetup};
use crate::supervision::{LaunchOutcome, WorkerLaunch, WorkerSupervisor};

/// A supervisor that records what it was asked to start, and starts nothing.
#[derive(Debug, Default)]
struct RecordingSupervisor {
    asked: Arc<Mutex<Vec<WorkerLaunch>>>,
}

impl WorkerSupervisor for RecordingSupervisor {
    fn start(&self, launch: &WorkerLaunch) -> LaunchOutcome {
        self.asked
            .lock()
            .expect("the record is not poisoned")
            .push(launch.clone());
        LaunchOutcome::NotStarted {
            detail: "this test starts no workers".to_owned(),
        }
    }

    fn describe(&self) -> &'static str {
        "a supervisor that records every launch and starts nothing"
    }
}

/// A recorded create request reads as the request it was, and a record that is not one is refused.
#[test]
fn a_recorded_create_request_reads_as_itself_and_nothing_else_does() {
    let environment_id =
        kr_protocol::ids::EnvironmentId::new(kr_protocol::scalars::Uuid::from_bytes([3; 16]));
    let recorded = kr_cbor::to_canonical_vec(&create_params(environment_id)).expect("encodes");
    let read = super::create::recorded_create(&recorded).expect("this build's own shape reads");
    assert_eq!(read, create_params(environment_id));
    assert!(super::create::recorded_create(b"not a record").is_err());
}

pub(super) fn create_params(
    environment_id: kr_protocol::ids::EnvironmentId,
) -> SessionCreateParams {
    SessionCreateParams {
        environment_id,
        presentation: Presentation::Invisible,
        shell: Nullable::null(),
        shell_mode: ShellMode::NativeCompat,
        cwd: Nullable::some("/".to_owned()),
        dimensions: Nullable::null(),
        worker_profile: kr_protocol::identity::WorkerProfile::HeadlessUser,
        environment_snapshot: Vec::new(),
        palette: Nullable::null(),
        launch_profile: LaunchProfile::default(),
        terminal: Nullable::null(),
    }
}

fn create_request(environment_id: kr_protocol::ids::EnvironmentId) -> MutationRequest {
    MutationRequest {
        request_id: RequestId::new(1),
        method: Method::SessionCreate.into(),
        method_version: MethodVersion::V1,
        action_id: ActionId::new(kr_ipc::new_uuid()),
        grant_id: Nullable::null(),
        target: ActionTarget::environment(environment_id),
        expected: ParamsValue::empty(),
        action_window_id: ActionWindowId::new("local:test").expect("a window"),
        requested_ttl_ms: DurationMs::new(30_000),
        params: ParamsValue::from_typed(&create_params(environment_id)).expect("encodes"),
    }
}

/// Starts a daemon on a tree of its own, with a supervisor that starts nothing.
/// The admission a create carries in these tests: this connection, the revision in force and
/// the deadline the host accepted.
fn carried(
    controller: &Controller,
    connection_id: ConnectionId,
    accepted: AcceptedDeadline,
) -> crate::authority::AdmittedMutation {
    crate::authority::AdmittedMutation {
        connection_id,
        admitted_revision: controller.leases.authority_revision(),
        deadline: Some(accepted.deadline),
    }
}

/// Holds this daemon's connection table the way a create's own transition reads it.
///
/// The table is a synchronous lock, so it is held on a blocking thread rather than across an
/// await: holding it in this task would stop the runtime the create needs rather than pause
/// the create.
struct HeldConnections {
    release: Option<std::sync::mpsc::Sender<()>>,
    task: Option<tokio::task::JoinHandle<()>>,
}

impl HeldConnections {
    fn hold(controller: &Arc<Controller>) -> Self {
        let (release, wait) = std::sync::mpsc::channel::<()>();
        let (held, confirmed) = std::sync::mpsc::channel::<()>();
        let controller = Arc::clone(controller);
        let task = tokio::task::spawn_blocking(move || {
            let _table = controller.admitted_write();
            held.send(()).expect("the test is waiting");
            // Held until the test releases it. The receiver ends when the sender is dropped,
            // so a test that panics does not leave the table locked for the rest of the suite.
            let _ = wait.recv();
        });
        confirmed.recv().expect("the connection table is held");
        Self {
            release: Some(release),
            task: Some(task),
        }
    }

    async fn release(mut self) {
        drop(self.release.take());
        if let Some(task) = self.task.take() {
            task.await.expect("the holding thread finishes");
        }
    }
}

async fn daemon() -> (
    kr_ipc::testing::TempHost,
    Arc<Controller>,
    Arc<Mutex<Vec<WorkerLaunch>>>,
) {
    let temp = kr_ipc::testing::TempHost::create();
    let program = temp.root().join("kr-worker");
    let (controller, asked) = daemon_running(&temp, program, None).await;
    (temp, controller, asked)
}

/// Starts a daemon told to launch `program`, which may be a relative name.
///
/// `shell_packages` is where the daemon looks for qualified shell packages. A test that says
/// where they are describes an installation of its own rather than reading the one this machine
/// happens to have.
async fn daemon_running(
    temp: &kr_ipc::testing::TempHost,
    program: std::path::PathBuf,
    shell_packages: Option<std::path::PathBuf>,
) -> (Arc<Controller>, Arc<Mutex<Vec<WorkerLaunch>>>) {
    let asked = Arc::new(Mutex::new(Vec::new()));
    let controller = daemon_supervised(
        temp,
        program,
        shell_packages,
        Box::new(RecordingSupervisor {
            asked: Arc::clone(&asked),
        }),
    )
    .await;
    (controller, asked)
}

/// Starts a daemon as [`daemon_running`] does, with the supervisor a test gives it.
async fn daemon_supervised(
    temp: &kr_ipc::testing::TempHost,
    program: std::path::PathBuf,
    shell_packages: Option<std::path::PathBuf>,
    supervisor: Box<dyn WorkerSupervisor>,
) -> Arc<Controller> {
    let environment = temp.environment();
    let environment_id = temp.environment_id();
    Controller::start(ControllerSetup {
        paths: environment.clone(),
        environment_id,
        identity: Box::new(move || {
            Ok(
                kr_ipc::verify::ControllerIdentity::open(
                    &MemoryStore::new(),
                    environment_id,
                    false,
                )
                .expect("an identity"),
            )
        }),
        secret_store: kr_crypto::store::StoreSelection::File,
        boot_identity: kr_ipc::identity::boot_identity().expect("a boot identity"),
        supervisor,
        worker_program: program,
        build_id: BuildId::new("kr-test/0").expect("a build identifier"),
        release: "0".to_owned(),
        shell_packages,
        terminal: Box::new(crate::supervision::NoTerminal),
    })
    .await
    .expect("the daemon starts")
}

/// Registers one connection, the way a caller's handshake does.
async fn admitted(controller: &Controller) -> (ConnectionId, kr_protocol::ids::ActorId) {
    let connection_id = ConnectionId::new(kr_ipc::new_uuid());
    let actor_id = kr_protocol::ids::ActorId::new("local:test").expect("a principal");
    controller
        .admit_connection(
            connection_id,
            &actor_id,
            &PeerIdentity {
                uid: kr_ipc::paths::current_uid(),
                gid: 0,
                pid: None,
            },
            kr_protocol::local::LocalClientKind::Cli,
        )
        .await
        .expect("the connection is registered");
    (connection_id, actor_id)
}

/// Waits until the create under test has written its reservation, and fails the test when it
/// has not within thirty seconds: a create that stopped before its reservation would otherwise
/// hold the test, and the job running it, for ever.
async fn reserved(controller: &Controller) {
    const BOUND: Duration = Duration::from_secs(30);
    tokio::time::timeout(BOUND, async {
        loop {
            let registry = controller.registry.lock().await;
            let reserved = registry
                .reservations_in(LaunchPhase::Reserved)
                .expect("reads the reservations");
            drop(registry);
            if !reserved.is_empty() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("the create wrote no reservation within {BOUND:?}"));
}

/// KR-REQ-09.09: a create asked for again whose token's reservation cannot be read is told that
/// what became of it is not known, on a path that does not stand behind the door's own lookup of
/// the token (a workflow node's). The host cannot say the token is new, so it does not answer with a
/// transient word, which says nothing took effect and has the create sent again as though nothing
/// had.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_create_whose_token_cannot_be_read_is_told_the_outcome_is_unknown() {
    let (temp, controller, _asked) = daemon().await;
    let environment_id = temp.environment_id();
    let (connection_id, actor_id) = admitted(&controller).await;
    let accepted = AcceptedDeadline {
        deadline: controller
            .clock
            .now()
            .checked_add(Duration::from_secs(30))
            .expect("a deadline half a minute out"),
        bound: DeadlineBound::RequestedTtl,
    };
    let request = create_request(environment_id);

    // The first attempt reserves the token and starts nothing.
    let _ = controller
        .session_create(
            &actor_id,
            &request,
            carried(&controller, connection_id, accepted),
        )
        .await
        .into_answer_for_test();
    assert!(
        controller
            .registry
            .lock()
            .await
            .reservation_for_token(&actor_id, request.action_id.get())
            .expect("reads the token")
            .is_some(),
        "the first attempt reserved the token"
    );

    // The reservation can no longer be read: its phase is one this build does not know.
    rusqlite::Connection::open(temp.environment().registry_database())
        .expect("the registry opens beside the daemon's own handle")
        .execute(
            "UPDATE reservations SET phase = 'a phase this build does not know'",
            [],
        )
        .expect("the reservation is made unreadable");
    let told = controller
        .session_create(
            &actor_id,
            &request,
            carried(&controller, connection_id, accepted),
        )
        .await
        .into_answer_for_test()
        .expect_err("a reservation that cannot be read does not answer the repeat");
    assert_eq!(told.code(), ErrorCode::OutcomeUnknown, "{told}");
}

/// A create the first attempt of which reserved its token and started nothing, and the same create
/// asked again, as a function of what the test does to the registry between the two.
///
/// Returns the daemon, so that the case can ask again, with what it needs to do so.
async fn a_create_whose_first_attempt_reserved_its_token() -> (
    kr_ipc::testing::TempHost,
    Arc<Controller>,
    MutationRequest,
    crate::authority::AdmittedMutation,
    kr_protocol::ids::ActorId,
) {
    let (temp, controller, _asked) = daemon().await;
    let environment_id = temp.environment_id();
    let (connection_id, actor_id) = admitted(&controller).await;
    let accepted = AcceptedDeadline {
        deadline: controller
            .clock
            .now()
            .checked_add(Duration::from_secs(30))
            .expect("a deadline half a minute out"),
        bound: DeadlineBound::RequestedTtl,
    };
    let request = create_request(environment_id);
    let carried = carried(&controller, connection_id, accepted);
    let _ = controller
        .session_create(&actor_id, &request, carried)
        .await
        .into_answer_for_test();
    assert!(
        controller
            .registry
            .lock()
            .await
            .reservation_for_token(&actor_id, request.action_id.get())
            .expect("reads the token")
            .is_some(),
        "the first attempt reserved the token"
    );
    (temp, controller, request, carried, actor_id)
}

/// KR-REQ-09.09: a create asked again whose session's closure cannot be read is told that what
/// became of the session is not known. The token is held and a worker was asked for, so a first
/// attempt may have made the session, and a transient word would say that nothing took effect and
/// have the create sent again as though nothing had.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_create_asked_again_whose_closure_cannot_be_read_is_told_the_outcome_is_unknown() {
    let (temp, controller, request, carried, actor_id) =
        a_create_whose_first_attempt_reserved_its_token().await;
    let registry = rusqlite::Connection::open(temp.environment().registry_database())
        .expect("the registry opens beside the daemon's own handle");
    registry
        .busy_timeout(Duration::from_secs(10))
        .expect("waits for the daemon's own writes");
    registry
        .execute("UPDATE reservations SET phase = 'spawned'", [])
        .expect("the reservation shows that a worker was asked for");
    registry
        .execute_batch("ALTER TABLE tombstones RENAME TO tombstones_aside;")
        .expect("the closures cannot be read");
    let told = controller
        .session_create(&actor_id, &request, carried)
        .await
        .into_answer_for_test()
        .expect_err("a closure that cannot be read does not answer the repeat");
    registry
        .execute_batch("ALTER TABLE tombstones_aside RENAME TO tombstones;")
        .expect("the closures can be read again");
    assert_eq!(told.code(), ErrorCode::OutcomeUnknown, "{told}");
}

/// KR-REQ-09.09: a create asked again whose reservation reads as a launch that failed, and that no
/// worker ever claimed, is told so whatever else the host cannot read: no session was started, so
/// neither the session's closure nor a second read of the reservation can say otherwise, and the
/// create is refused as it is when the registry can be read. The first attempt here is exactly that,
/// for the supervisor starts nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_create_asked_again_whose_launch_failed_is_told_so_though_the_host_cannot_read_more() {
    let (temp, controller, request, carried, actor_id) =
        a_create_whose_first_attempt_reserved_its_token().await;
    let reservation = controller
        .registry
        .lock()
        .await
        .reservation_for_token(&actor_id, request.action_id.get())
        .expect("reads the token")
        .expect("the token is reserved");
    assert_eq!(reservation.phase, LaunchPhase::Failed);
    assert!(reservation.claimed_key.is_none(), "no worker claimed it");
    let registry = rusqlite::Connection::open(temp.environment().registry_database())
        .expect("the registry opens beside the daemon's own handle");
    registry
        .busy_timeout(Duration::from_secs(10))
        .expect("waits for the daemon's own writes");

    // The closures cannot be read.
    registry
        .execute_batch("ALTER TABLE tombstones RENAME TO tombstones_aside;")
        .expect("the closures cannot be read");
    let told = controller
        .session_create(&actor_id, &request, carried)
        .await
        .into_answer_for_test()
        .expect_err("a launch that failed leaves no session to answer with");
    registry
        .execute_batch("ALTER TABLE tombstones_aside RENAME TO tombstones;")
        .expect("the closures can be read again");
    assert_eq!(
        told.code(),
        ErrorCode::ResourceUnavailable,
        "the closures cannot be read: {told}"
    );

    // The control: a worker that claimed is not shown to have made no session. With the closures
    // unreadable, the host does not know what became of it.
    registry
        .execute("UPDATE reservations SET claimed_key = zeroblob(32)", [])
        .expect("a worker claimed the reservation");
    registry
        .execute_batch("ALTER TABLE tombstones RENAME TO tombstones_aside;")
        .expect("the closures cannot be read");
    let told = controller
        .session_create(&actor_id, &request, carried)
        .await
        .into_answer_for_test()
        .expect_err("a claimed launch that failed is not shown to have made no session");
    registry
        .execute_batch("ALTER TABLE tombstones_aside RENAME TO tombstones;")
        .expect("the closures can be read again");
    registry
        .execute("UPDATE reservations SET claimed_key = NULL", [])
        .expect("the claim is taken back");
    assert_eq!(
        told.code(),
        ErrorCode::OutcomeUnknown,
        "a worker claimed: {told}"
    );

    // The reservation was read by the caller, and cannot be read a second time.
    registry
        .execute(
            "UPDATE reservations SET phase = 'a phase this build does not know'",
            [],
        )
        .expect("the reservation cannot be read again");
    let told = controller
        .replay_create(&reservation)
        .await
        .copied()
        .into_answer_for_test()
        .expect_err("a launch that failed leaves no session to answer with");
    assert_eq!(
        told.code(),
        ErrorCode::ResourceUnavailable,
        "the reservation cannot be read again: {told}"
    );
}

/// KR-REQ-09.09: a create asked again whose worker is not in the directory and whose session has
/// no closure is told what the host knows. Where the reservation shows that the launch produced no
/// worker, the session does not exist and the create is refused as ever: a reservation that failed
/// or was fenced before any worker claimed it handed nobody a launch specification. Where the first
/// attempt has not yet asked for a worker, it may still make the session, and where a worker was
/// asked for, or ran, whether the session was made and what it came to is not known: both are told
/// that. A `claimed` reservation is not among the phases here: a daemon looks for its worker again
/// before it answers, which is a different path. A fenced reservation that a worker did claim is
/// told as unknown too, for that worker was given its specification and may have started a shell.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_create_asked_again_whose_worker_is_gone_is_told_what_the_reservation_shows() {
    let (temp, controller, request, carried, actor_id) =
        a_create_whose_first_attempt_reserved_its_token().await;
    let registry = rusqlite::Connection::open(temp.environment().registry_database())
        .expect("the registry opens beside the daemon's own handle");
    registry
        .busy_timeout(Duration::from_secs(10))
        .expect("waits for the daemon's own writes");
    for (phase, owed) in [
        ("failed", ErrorCode::ResourceUnavailable),
        ("reserved", ErrorCode::OutcomeUnknown),
        ("spawned", ErrorCode::OutcomeUnknown),
        ("live", ErrorCode::OutcomeUnknown),
        ("fenced", ErrorCode::ResourceUnavailable),
        ("closed", ErrorCode::OutcomeUnknown),
    ] {
        registry
            .execute("UPDATE reservations SET phase = ?1", [phase])
            .expect("the reservation is put in the phase");
        let told = controller
            .session_create(&actor_id, &request, carried)
            .await
            .into_answer_for_test()
            .expect_err("a worker that is gone leaves no session to answer with");
        assert_eq!(told.code(), owed, "a reservation {phase}: {told}");
    }

    // The control: a worker that claimed the reservation was given its launch specification, so a
    // fenced reservation it claimed is not shown to have made no session.
    registry
        .execute(
            "UPDATE reservations SET phase = 'fenced', claimed_key = zeroblob(32)",
            [],
        )
        .expect("a worker claimed the reservation before it was fenced");
    let told = controller
        .session_create(&actor_id, &request, carried)
        .await
        .into_answer_for_test()
        .expect_err("a worker that is gone leaves no session to answer with");
    assert_eq!(
        told.code(),
        ErrorCode::OutcomeUnknown,
        "a fenced reservation a worker claimed: {told}"
    );
}

/// Creates a session on a daemon whose reading of its host has been made short by `shorten`, and
/// shows that the create is refused with `RESOURCE_UNAVAILABLE` naming `resource`, before a
/// reservation is taken and before the supervisor is asked for a worker.
///
/// The control is the same daemon with the readings it makes of its own host: the same request
/// then reaches the supervisor, under the token the refused one carried and with the first display
/// number, so the refusal was the resource's and not the request's, and it recorded and allocated
/// nothing.
///
/// Returns the text of the refusal and the paths of the environment, for a case that has more to
/// say about either.
async fn a_create_short_of(
    resource: &str,
    shorten: impl FnOnce(&mut super::resources::HostResources),
) -> (String, kr_ipc::paths::EnvironmentPaths) {
    let (temp, controller, asked) = daemon().await;
    let environment_id = temp.environment_id();
    let (connection_id, actor_id) = admitted(&controller).await;
    let accepted = AcceptedDeadline {
        deadline: controller
            .clock
            .now()
            .checked_add(Duration::from_secs(30))
            .expect("a deadline half a minute out"),
        bound: DeadlineBound::RequestedTtl,
    };

    let request = create_request(environment_id);
    let token = request.action_id.get();
    let mut resources = super::resources::HostResources::measured();
    shorten(&mut resources);
    controller.use_host_resources(resources);
    let error = controller
        .session_create(
            &actor_id,
            &request,
            carried(&controller, connection_id, accepted),
        )
        .await
        .into_answer_for_test()
        .expect_err("a host short of a resource accepted another session");
    assert_eq!(error.code(), ErrorCode::ResourceUnavailable, "{error}");
    assert!(
        error.to_string().contains(resource),
        "the refusal names the resource that is short ({resource}): {error}"
    );
    assert!(
        asked.lock().expect("the record is not poisoned").is_empty(),
        "no worker is started for a create the host has no room for"
    );
    let message = error.to_string();
    let registry = controller.registry.lock().await;
    assert_eq!(
        registry.occupancy().expect("counts"),
        0,
        "and nothing is reserved for it"
    );
    assert!(
        registry
            .reservation_for_token(&actor_id, token)
            .expect("reads the token")
            .is_none(),
        "and its token is not recorded"
    );
    drop(registry);

    controller.use_host_resources(super::resources::HostResources::measured());
    let _ = controller
        .session_create(
            &actor_id,
            &request,
            carried(&controller, connection_id, accepted),
        )
        .await
        .into_answer_for_test();
    assert_eq!(
        asked.lock().expect("the record is not poisoned").len(),
        1,
        "with the host's own readings the same request reaches the supervisor"
    );
    let registry = controller.registry.lock().await;
    let reserved = registry
        .reservation_for_token(&actor_id, token)
        .expect("reads the token")
        .expect("the request the host refused is reserved when it is made again");
    assert_eq!(
        reserved.display_number.get(),
        1,
        "the refused create took no display number"
    );
    (message, controller.paths.clone())
}

/// KR-REQ-07.14: a create is refused with `RESOURCE_UNAVAILABLE` before anything is spawned when
/// the filesystem that holds the environment's state directory has less free space than a session
/// needs. A filesystem cannot be filled without harm to the machine the test runs on, so the
/// reading is a stand-in that notes which directory it was asked about; the filesystem's own
/// reading is `resources::tests`. The refusal names the resource and the quantities, and no path:
/// it reaches a paired device as it is, and a path below the home directory names the account.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_create_is_refused_before_a_spawn_when_storage_is_short() {
    static ASKED_ABOUT: std::sync::Mutex<Option<std::path::PathBuf>> = std::sync::Mutex::new(None);
    let (message, paths) = a_create_short_of("storage", |resources| {
        resources.free_storage = |directory| {
            *ASKED_ABOUT
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(directory.to_path_buf());
            Some(1024)
        };
    })
    .await;
    let asked = ASKED_ABOUT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
        .expect("the reading was asked about a directory");
    assert_eq!(
        asked,
        paths.state_dir(),
        "the filesystem asked about is the environment's state directory's"
    );
    // A text that named only the state root, or the home directory the default roots lie in, would
    // pass a check against the state directory alone.
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .map(std::path::PathBuf::from)
        .filter(|home| home.as_os_str().len() > 1);
    for path in [
        Some(paths.state_dir()),
        Some(paths.state_root()),
        home.as_deref(),
    ]
    .into_iter()
    .flatten()
    {
        assert!(
            !message.contains(&path.display().to_string()),
            "the refusal names no path ({}): {message}",
            path.display()
        );
    }
    assert!(
        message.contains("1024")
            && message.contains(&super::resources::MINIMUM_FREE_STORAGE_BYTES.to_string()),
        "and names the quantities: {message}"
    );
}

/// KR-REQ-07.14: a create is refused with `RESOURCE_UNAVAILABLE` before anything is spawned when
/// this host cannot open a pseudo-terminal. A host cannot be made to run out of terminals without
/// harm to the machine the test runs on, so the opening fails by a stand-in.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_create_is_refused_before_a_spawn_when_no_terminal_can_be_opened() {
    a_create_short_of("terminals", |resources| {
        resources.open_terminal = || {
            Err(std::io::Error::other(
                "the host has no pseudo-terminal left",
            ))
        };
    })
    .await;
}

/// KR-REQ-07.14: a create is refused with `RESOURCE_UNAVAILABLE` before anything is spawned when
/// the account may start fewer processes than a session needs. An account cannot be brought to its
/// process limit without harm to the machine the test runs on, so the reading is a stand-in.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_create_is_refused_before_a_spawn_when_the_account_is_near_its_process_limit() {
    a_create_short_of("processes", |resources| {
        resources.process_headroom = || Ok(Some(3));
    })
    .await;
}

/// KR-REQ-08.44: an invisible session has no terminal, so probed colours are refused.
///
/// Before the reservation, because this is a request the host can never serve rather than one
/// the environment happens to have no room for: nothing is started, nothing is reserved, and
/// the caller is told which of its own fields disagree.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_invisible_creation_cannot_adopt_a_probed_palette() {
    use kr_protocol::projection::Rgb;
    use kr_protocol::session::{PalettePreset, PaletteRequest, ProbedPalette};

    let (temp, controller, asked) = daemon().await;
    let environment_id = temp.environment_id();
    let (connection_id, actor_id) = admitted(&controller).await;
    let accepted = AcceptedDeadline {
        deadline: controller
            .clock
            .now()
            .checked_add(Duration::from_secs(30))
            .expect("a deadline half a minute out"),
        bound: DeadlineBound::RequestedTtl,
    };

    let mut probed = create_request(environment_id);
    probed.params = ParamsValue::from_typed(&SessionCreateParams {
        palette: Nullable::some(PaletteRequest::Probe(ProbedPalette {
            foreground: Rgb {
                red: 0xd0,
                green: 0xd0,
                blue: 0xd0,
            },
            background: Rgb {
                red: 0x10,
                green: 0x10,
                blue: 0x18,
            },
        })),
        ..create_params(environment_id)
    })
    .expect("encodes");
    let error = controller
        .session_create(
            &actor_id,
            &probed,
            carried(&controller, connection_id, accepted),
        )
        .await
        .into_answer_for_test()
        .expect_err("an invisible session has no terminal to have probed");
    assert_eq!(
        error.code(),
        ErrorCode::InvalidArgument,
        "the refusal is about the request rather than about this host: {error}"
    );
    assert!(
        error.to_string().contains("no terminal to probe"),
        "and it says which field disagrees with which: {error}"
    );
    assert!(
        asked.lock().expect("the record is not poisoned").is_empty(),
        "no worker is started for a create the host refused"
    );
    let registry = controller.registry.lock().await;
    assert_eq!(
        registry.occupancy().expect("counts"),
        0,
        "and the refusal takes no reservation at all"
    );
    drop(registry);

    // The same session, with a preset, is exactly what section 8 says an invisible creation
    // selects. It reaches the launch, which this supervisor refuses for its own reasons.
    let mut preset = create_request(environment_id);
    preset.params = ParamsValue::from_typed(&SessionCreateParams {
        palette: Nullable::some(PaletteRequest::Preset(PalettePreset::Dark)),
        ..create_params(environment_id)
    })
    .expect("encodes");
    let outcome = controller
        .session_create(
            &actor_id,
            &preset,
            carried(&controller, connection_id, accepted),
        )
        .await
        .into_answer_for_test();
    assert!(
        outcome.is_err(),
        "this test's supervisor starts nothing, so the create cannot succeed"
    );
    let launches = asked.lock().expect("the record is not poisoned").len();
    assert_eq!(
        launches, 1,
        "but a preset is admitted and reaches the launch"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_create_that_waited_across_a_revocation_launches_nothing() {
    let (temp, controller, asked) = daemon().await;
    let environment_id = temp.environment_id();
    let (connection_id, actor_id) = admitted(&controller).await;

    let accepted = AcceptedDeadline {
        deadline: controller
            .clock
            .now()
            .checked_add(Duration::from_secs(30))
            .expect("a deadline half a minute out"),
        bound: DeadlineBound::RequestedTtl,
    };
    let mutation = create_request(environment_id);

    // The create stops here, between its reservation and the transition to `spawned`.
    let paused_pending = controller.pending.lock().await;
    let create = tokio::spawn({
        let controller = Arc::clone(&controller);
        let actor_id = actor_id.clone();
        async move {
            controller
                .session_create(
                    &actor_id,
                    &mutation,
                    carried(&controller, connection_id, accepted),
                )
                .await
                .into_answer_for_test()
        }
    });
    // The reservation is durable before the launch, so its row is what says the create has
    // reached the point this test is about.
    reserved(&controller).await;

    // The revocation completes while the create waits: the revision is advanced and every
    // registration made under the old one is withdrawn.
    controller
        .revoke_authority()
        .await
        .expect("the revocation completes");
    drop(paused_pending);

    let outcome = create.await.expect("the create finishes");
    let error = outcome.expect_err("a create whose authority was withdrawn starts nothing");
    assert_eq!(
        error.code(),
        ErrorCode::PermissionDenied,
        "the receipt says the authority behind the create was withdrawn: {error}"
    );
    assert!(
        matches!(error, ControllerError::PermissionDenied { .. }),
        "the refusal names the withdrawn registration: {error}"
    );
    assert!(
        asked.lock().expect("the record is not poisoned").is_empty(),
        "no worker is started for a create the host refused"
    );
    let registry = controller.registry.lock().await;
    assert_eq!(
        registry
            .reservations_in(LaunchPhase::Failed)
            .expect("reads the reservations")
            .len(),
        1,
        "the refused create is resolved rather than left occupying the environment"
    );
    assert_eq!(
        registry.occupancy().expect("counts"),
        0,
        "the reservation it made is released"
    );
}

/// The deadline is the last thing checked before the launch.
///
/// Reading the registration waits, and a create that queues behind a revocation taking the
/// connection table can spend the rest of its accepted lifetime there. A registration that
/// still stands is not permission to start a shell under a deadline that has since passed.
/// KR-REQ-07.10: a create's accepted deadline bounds it, and past it nothing is launched.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_create_whose_deadline_passed_while_it_waited_launches_nothing() {
    let (temp, controller, asked) = daemon().await;
    let environment_id = temp.environment_id();
    let (connection_id, actor_id) = admitted(&controller).await;

    let accepted = AcceptedDeadline {
        deadline: controller
            .clock
            .now()
            .checked_add(Duration::from_millis(300))
            .expect("a deadline a moment out"),
        bound: DeadlineBound::RequestedTtl,
    };
    let mutation = create_request(environment_id);

    // The create stops at the transition to `spawned`, which reads the connection table.
    let paused = HeldConnections::hold(&controller);
    let create = tokio::spawn({
        let controller = Arc::clone(&controller);
        let actor_id = actor_id.clone();
        async move {
            controller
                .session_create(
                    &actor_id,
                    &mutation,
                    carried(&controller, connection_id, accepted),
                )
                .await
                .into_answer_for_test()
        }
    });
    // Long enough for the deadline to pass while the create is held here. The registry lock
    // is held by the create while it waits for the connection table, so nothing here asks the
    // registry what the create has reached: the deadline is absolute, and a create that has
    // not started yet still finds it spent by the time it looks.
    tokio::time::sleep(Duration::from_millis(600)).await;
    paused.release().await;

    let outcome = create.await.expect("the create finishes");
    let error = outcome.expect_err("a create whose deadline has passed starts nothing");
    assert_eq!(
        error.code(),
        ErrorCode::PermissionDenied,
        "an expired freshness window is refused as such: {error}"
    );
    assert!(
        matches!(error, ControllerError::WindowExpired { .. }),
        "the receipt says the deadline passed: {error}"
    );
    assert!(
        asked.lock().expect("the record is not poisoned").is_empty(),
        "no worker is started for a create the host refused"
    );
    let registry = controller.registry.lock().await;
    assert_eq!(
        registry.occupancy().expect("counts"),
        0,
        "the reservation it made is released"
    );
}

/// A create whose registration survived a revocation is still refused: it was admitted under
/// the revision before it.
///
/// One device's revocation advances the revision and leaves every other connection registered,
/// at the revision now in force. What that connection may do is submit new work; what it may
/// not do is finish work admitted before the revocation, and the admission this create carries
/// is what says which this is.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_create_admitted_before_a_revision_is_refused_though_its_connection_stands() {
    let (temp, controller, asked) = daemon().await;
    let environment_id = temp.environment_id();
    let (connection_id, actor_id) = admitted(&controller).await;

    let accepted = AcceptedDeadline {
        deadline: controller
            .clock
            .now()
            .checked_add(Duration::from_secs(30))
            .expect("a deadline half a minute out"),
        bound: DeadlineBound::RequestedTtl,
    };
    // The admission this create carries, taken at the revision in force now.
    let admitted_at = carried(&controller, connection_id, accepted);

    // The revision advances and this connection keeps its registration *at the revision now in
    // force*, which is exactly what a revocation of somebody else's device leaves behind.
    {
        let mut registry = controller.registry.lock().await;
        registry
            .advance_authority_revision()
            .expect("the revision advances");
        let revision = registry
            .authority_revision()
            .expect("the revision in force");
        controller.copies.raise_revision(revision);
        let mut admitted = controller.admitted_write();
        for connection in admitted.values_mut() {
            connection.admitted_revision = revision;
        }
    }
    // So new work from that connection is admitted: what is refused below is not the
    // registration but the revision this create was admitted under.
    {
        let registry = controller.registry.lock().await;
        let fresh = crate::authority::AdmittedMutation {
            connection_id,
            admitted_revision: registry
                .authority_revision()
                .expect("the revision in force"),
            deadline: Some(accepted.deadline),
        };
        controller
            .check_admission(&registry, &fresh)
            .expect("new work from this connection is admitted at the revision in force");
    }

    let error = controller
        .session_create(&actor_id, &create_request(environment_id), admitted_at)
        .await
        .into_answer_for_test()
        .expect_err("a create admitted under the revision before is refused");
    assert!(
        matches!(error, ControllerError::PermissionDenied { .. }),
        "the authority it was admitted under was withdrawn: {error}"
    );
    assert!(
        asked.lock().expect("the record is not poisoned").is_empty(),
        "no worker is started for a create the host refused"
    );
    let registry = controller.registry.lock().await;
    assert_eq!(
        registry.occupancy().expect("counts"),
        0,
        "the reservation it made is released"
    );
}

/// A managed create with no qualified package is refused on the path every ingress takes.
///
/// The local endpoint checks its own envelope before it dispatches; a caller on the network
/// reaches `session_create` directly. The package check belongs to the create itself, so this
/// drives the create the way the network path does and expects the same named refusal, with
/// nothing reserved and nothing started.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_managed_create_that_did_not_pass_a_local_envelope_is_refused_the_same_way() {
    let temp = kr_ipc::testing::TempHost::create();
    // An installation of this test's own, with no package in it, so the refusal is this
    // request's shell rather than whatever this machine happens to have installed.
    let packages = temp.root().join("packages");
    std::fs::create_dir_all(&packages).expect("creates the package root");
    let (controller, asked) =
        daemon_running(&temp, temp.root().join("kr-worker"), Some(packages)).await;
    let environment_id = temp.environment_id();
    let (connection_id, actor_id) = admitted(&controller).await;

    let error = controller
        .session_create(
            &actor_id,
            &managed_request(environment_id),
            carried(&controller, connection_id, half_a_minute(&controller)),
        )
        .await
        .into_answer_for_test()
        .expect_err("a shell no package qualifies is refused");
    assert_eq!(
        error.code(),
        kr_protocol::error::ErrorCode::ShellIntegrationUnsupported,
        "{error}"
    );
    assert!(
        asked.lock().expect("the record is not poisoned").is_empty(),
        "nothing is started for a shell no package qualifies"
    );
    let registry = controller.registry.lock().await;
    assert_eq!(
        registry.occupancy().expect("counts"),
        0,
        "and nothing is reserved either"
    );
}

/// A worker's own report never waits behind a look at somebody else's silent process.
///
/// A look and a publication take one reservation between them, because a challenge presents a
/// generation token and one presented mid-publication fences the connection the daemon has just
/// opened. Two reservations are two different questions: a worker that reported itself must not
/// sit behind a challenge to a process that will never answer, because its create is waiting on
/// a deadline of its own.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_report_does_not_wait_for_a_look_at_another_reservation() {
    use kr_crypto::keys::AuthorisationKeyPair;
    use kr_ipc::endpoint::Listener;

    let (temp, controller, _asked) = daemon().await;
    let environment = temp.environment();
    let actor_id = kr_protocol::ids::ActorId::new("local:test").expect("a principal");

    // One claimed reservation whose worker accepts a connection and answers nothing, so a look
    // at it waits out the whole challenge.
    let silent = seed_claim(&controller, &actor_id).await;
    let silent_endpoint = environment
        .worker_endpoint(silent.display_number)
        .expect("an endpoint");
    let _silent_listener = Listener::bind(&silent_endpoint).expect("binds a silent worker");

    // Another reservation, whose worker is about to report itself.
    let ready = seed_claim(&controller, &actor_id).await;
    let keys = AuthorisationKeyPair::generate().expect("a key");
    let process = kr_ipc::identity::current_process_start_identity().expect("this process");
    let claim = kr_protocol::worker::WorkerRendezvous {
        reservation_id: kr_protocol::worker::ReservationId::new(ready.reservation_id.get()),
        session_id: ready.session_id,
        worker_public_key: *keys.public(),
        boot_identity: kr_ipc::identity::boot_identity().expect("a boot identity"),
        process_start_identity: process.clone(),
        // The claim is not verified here: `record_ready` records what an admitted claim said.
        signature: kr_crypto::sign::sign_elements(&keys, "kr-test/record-ready", Vec::new())
            .expect("a signature"),
    };
    let report = kr_protocol::worker::WorkerReady {
        session_id: ready.session_id,
        endpoint: environment
            .worker_endpoint(ready.display_number)
            .expect("an endpoint")
            .as_text(),
        root_process: process,
        shell_path: "/bin/cat".to_owned(),
        dimensions: kr_protocol::session::Dimensions::new(80, 24),
        session: Box::new(
            super::a_close_a_worker_never_answers::read_result(ready.session_id).session,
        ),
        gateway_peer_check: None,
        start_chain: None,
    };

    // The look starts first and is still inside the silent worker's challenge.
    let looking = {
        let controller = Arc::clone(&controller);
        tokio::spawn(async move { controller.recover_claims().await })
    };
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!looking.is_finished(), "the look is inside its challenge");

    // The report goes through on its own reservation, without waiting for that look.
    tokio::time::timeout(
        Duration::from_secs(2),
        controller.record_ready(ready.reservation_id, &claim, &report),
    )
    .await
    .expect("a report does not wait for another reservation's look")
    .expect("records the worker");
    assert!(
        controller
            .directory
            .lock()
            .await
            .get(ready.session_id)
            .is_some(),
        "and the session it published is there"
    );
    looking.abort();
}

/// A worker's own report and a look at *its* reservation do not overlap.
///
/// The hold is per reservation, and the point of it is this: a challenge presents a generation
/// token, and one presented while that reservation's own report is being published fences the
/// connection the daemon has just opened. The two therefore take turns, and which of them goes
/// first does not matter as long as neither is inside the other.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_report_waits_for_a_look_at_its_own_reservation() {
    use kr_crypto::keys::AuthorisationKeyPair;
    use kr_ipc::endpoint::Listener;

    let (temp, controller, _asked) = daemon().await;
    let environment = temp.environment();
    let actor_id = kr_protocol::ids::ActorId::new("local:test").expect("a principal");

    // One reservation, whose worker accepts a connection and answers nothing. A look at it
    // therefore stays inside its challenge for as long as this test needs.
    let reservation = seed_claim(&controller, &actor_id).await;
    let endpoint = environment
        .worker_endpoint(reservation.display_number)
        .expect("an endpoint");
    let _listener = Listener::bind(&endpoint).expect("binds the silent worker");

    let keys = AuthorisationKeyPair::generate().expect("a key");
    let process = kr_ipc::identity::current_process_start_identity().expect("this process");
    let claim = kr_protocol::worker::WorkerRendezvous {
        reservation_id: kr_protocol::worker::ReservationId::new(reservation.reservation_id.get()),
        session_id: reservation.session_id,
        worker_public_key: *keys.public(),
        boot_identity: kr_ipc::identity::boot_identity().expect("a boot identity"),
        process_start_identity: process.clone(),
        signature: kr_crypto::sign::sign_elements(&keys, "kr-test/record-ready", Vec::new())
            .expect("a signature"),
    };
    let report = kr_protocol::worker::WorkerReady {
        session_id: reservation.session_id,
        endpoint: endpoint.as_text(),
        root_process: process,
        shell_path: "/bin/cat".to_owned(),
        dimensions: kr_protocol::session::Dimensions::new(80, 24),
        session: Box::new(
            super::a_close_a_worker_never_answers::read_result(reservation.session_id).session,
        ),
        gateway_peer_check: None,
        start_chain: None,
    };

    // The look starts first and is inside this reservation's challenge.
    let looking = {
        let controller = Arc::clone(&controller);
        tokio::spawn(async move { controller.recover_claims().await })
    };
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!looking.is_finished(), "the look is inside its challenge");

    // The report is about the same reservation, so it waits rather than publishing underneath
    // a challenge that is still in flight.
    let held = tokio::time::timeout(
        Duration::from_secs(1),
        controller.record_ready(reservation.reservation_id, &claim, &report),
    )
    .await;
    assert!(
        held.is_err(),
        "a report does not publish while a look at its own reservation is in flight"
    );
    assert!(
        controller
            .directory
            .lock()
            .await
            .get(reservation.session_id)
            .is_none(),
        "and nothing of it reached the directory"
    );

    // The look ends, and the report goes through on its own.
    looking.abort();
    let _ = looking.await;
    tokio::time::timeout(
        Duration::from_secs(5),
        controller.record_ready(reservation.reservation_id, &claim, &report),
    )
    .await
    .expect("the report goes through once the look has let go")
    .expect("records the worker");
    assert!(
        controller
            .directory
            .lock()
            .await
            .get(reservation.session_id)
            .is_some(),
        "and the session it published is there"
    );
}

/// What a worker states in its ready report about its own check of the host reaches the
/// directory's entry for that worker, class for class, and a report that states none leaves the
/// entry with none: the doctor reads the entry, so a daemon that dropped the member would show every
/// worker as one that never stated it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_ready_report_with_a_check_reaches_the_directory() {
    use kr_protocol::worker::GatewayPeerCheck;

    let (temp, controller, _asked) = daemon().await;
    let environment = temp.environment();
    for check in [
        None,
        Some(GatewayPeerCheck::Passed),
        Some(GatewayPeerCheck::CallFailed),
        Some(GatewayPeerCheck::NamesNoProcess),
        Some(GatewayPeerCheck::NamesOtherProcess),
        Some(GatewayPeerCheck::ProbeNotMade),
        Some(GatewayPeerCheck::Other),
    ] {
        let session_id = record_a_report_stating(&controller, &environment, check).await;
        let entry = controller
            .directory
            .lock()
            .await
            .get(session_id)
            .cloned()
            .expect("the report admits the worker");
        assert_eq!(
            entry.gateway_peer_check, check,
            "the entry holds what the report stated"
        );
    }
}

/// The doctor's line about the peer check is made from the reports the daemon recorded: each class
/// a worker stated is counted once, a worker that stated nothing is not known, and a host that is
/// not a Windows host has no line.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_doctor_reads_the_checks_the_reports_stated() {
    use kr_protocol::hostinfo::DoctorStatus;
    use kr_protocol::worker::GatewayPeerCheck;

    let (temp, controller, _asked) = daemon().await;
    let environment = temp.environment();
    assert_eq!(
        controller.peer_check_line(true).await,
        None,
        "no running session, no line"
    );
    for check in [
        Some(GatewayPeerCheck::Passed),
        Some(GatewayPeerCheck::CallFailed),
        None,
    ] {
        record_a_report_stating(&controller, &environment, check).await;
    }
    let line = controller
        .peer_check_line(true)
        .await
        .expect("a Windows host with running sessions has a line");
    assert_eq!(line.status, DoctorStatus::Warning);
    let detail = line.detail();
    assert!(
        detail.contains("(SIO_AF_UNIX_GETPEERPID) failed, in 1 of the running sessions"),
        "{detail}"
    );
    assert!(
        detail.contains("passed in 1 of the running sessions"),
        "{detail}"
    );
    assert!(
        detail.contains("is not known in 1 of the running sessions"),
        "{detail}"
    );
    assert_eq!(controller.peer_check_line(false).await, None);
}

/// Records the ready report of a new worker, which states `check` of its host, and returns its
/// session.
async fn record_a_report_stating(
    controller: &Controller,
    environment: &kr_ipc::paths::EnvironmentPaths,
    check: Option<kr_protocol::worker::GatewayPeerCheck>,
) -> kr_protocol::ids::SessionId {
    let actor_id = kr_protocol::ids::ActorId::new("local:test").expect("a principal");
    let reservation = seed_claim(controller, &actor_id).await;
    let keys = kr_crypto::keys::AuthorisationKeyPair::generate().expect("a key");
    let process = kr_ipc::identity::current_process_start_identity().expect("this process");
    let claim = kr_protocol::worker::WorkerRendezvous {
        reservation_id: kr_protocol::worker::ReservationId::new(reservation.reservation_id.get()),
        session_id: reservation.session_id,
        worker_public_key: *keys.public(),
        boot_identity: kr_ipc::identity::boot_identity().expect("a boot identity"),
        process_start_identity: process.clone(),
        signature: kr_crypto::sign::sign_elements(&keys, "kr-test/record-ready", Vec::new())
            .expect("a signature"),
    };
    let report = kr_protocol::worker::WorkerReady {
        session_id: reservation.session_id,
        endpoint: environment
            .worker_endpoint(reservation.display_number)
            .expect("an endpoint")
            .as_text(),
        root_process: process,
        shell_path: "/bin/cat".to_owned(),
        dimensions: kr_protocol::session::Dimensions::new(80, 24),
        session: Box::new(
            super::a_close_a_worker_never_answers::read_result(reservation.session_id).session,
        ),
        gateway_peer_check: check,
        start_chain: None,
    };
    controller
        .record_ready(reservation.reservation_id, &claim, &report)
        .await
        .expect("records the worker");
    reservation.session_id
}

/// Records a reservation in the phase a worker's claim leaves it in.
async fn seed_claim(
    controller: &Controller,
    actor_id: &kr_protocol::ids::ActorId,
) -> crate::registry::Reservation {
    seed_claim_as(
        controller,
        actor_id,
        kr_protocol::identity::WorkerProfile::HeadlessUser,
        |_| {
            *kr_crypto::keys::AuthorisationKeyPair::generate()
                .expect("a key")
                .public()
        },
    )
    .await
}

/// As [`seed_claim`], for a session of `profile`, with the key the claim names chosen once the
/// reservation, and so the session, is known: a worker that is to answer a challenge for the
/// session has to be made for it.
pub(super) async fn seed_claim_as(
    controller: &Controller,
    actor_id: &kr_protocol::ids::ActorId,
    profile: kr_protocol::identity::WorkerProfile,
    key_of: impl FnOnce(&crate::registry::Reservation) -> kr_protocol::scalars::AuthorisationKey,
) -> crate::registry::Reservation {
    let mut registry = controller.registry.lock().await;
    // A reservation records the create request it was made for, because that is what a later
    // launch and a later publication both read the session's own context out of.
    let intent = kr_cbor::to_canonical_vec(&SessionCreateParams {
        worker_profile: profile,
        ..create_params(controller.paths.environment_id())
    })
    .expect("encodes");
    let admission = registry
        .reserve(
            actor_id,
            kr_ipc::new_uuid(),
            kr_protocol::scalars::Digest256::from_bytes([0x3c; 32]),
            &intent,
            kr_ipc::now_ms(),
        )
        .expect("reserves");
    let reservation_id = admission.reservation.reservation_id;
    registry
        .set_phase(reservation_id, LaunchPhase::Spawned)
        .expect("spawned");
    let key = key_of(&admission.reservation);
    registry
        .claim_rendezvous(reservation_id, key)
        .expect("claims")
}

/// A worker that answers the daemon's challenge as the worker of `identity`'s session and, when
/// its session is read, describes the session `described` as bound to `desktop`.
fn worker_stating(
    listener: kr_ipc::endpoint::Listener,
    identity: Arc<kr_ipc::verify::WorkerIdentity>,
    endpoint_text: String,
    described: kr_protocol::ids::SessionId,
    desktop: kr_protocol::identity::DesktopBinding,
) -> tokio::task::JoinHandle<()> {
    use kr_protocol::envelope::{ControlFrame, Outcome, Response};
    use kr_protocol::frame::StreamKind;
    use kr_protocol::scalars::CanonicalSet;

    tokio::spawn(async move {
        loop {
            let Ok((connection, peer)) = listener.accept().await else {
                return;
            };
            let identity = Arc::clone(&identity);
            let endpoint_text = endpoint_text.clone();
            let desktop = desktop.clone();
            tokio::spawn(async move {
                let (mut reader, mut writer) =
                    kr_ipc::framed::split(connection, StreamKind::Control);
                let connection_id = ConnectionId::new(kr_ipc::new_uuid());
                while let Ok(frame) = reader.read_message::<ControlFrame>().await {
                    let answers = match super::a_close_a_worker_never_answers::handshake(
                        &frame,
                        &identity,
                        &endpoint_text,
                        connection_id,
                        &peer,
                        &CanonicalSet::new(),
                    ) {
                        Some(answers) => answers,
                        None => match frame {
                            ControlFrame::Request(request)
                                if request.method == Method::SessionRead.into() =>
                            {
                                let mut read =
                                    super::a_close_a_worker_never_answers::read_result(described);
                                read.session.desktop = desktop.clone();
                                vec![ControlFrame::Response(Response {
                                    request_id: request.request_id,
                                    outcome: Outcome::Ok(
                                        ParamsValue::from_typed(&read).expect("encodes"),
                                    ),
                                })]
                            }
                            _ => Vec::new(),
                        },
                    };
                    for answer in answers {
                        if writer.write_message(&answer).await.is_err() {
                            return;
                        }
                    }
                }
            });
        }
    })
}

/// KR-REQ-24.01: the desktop identity a worker states in its ready report is recorded with its
/// row, and a daemon that starts again on the environment reads it back: the desktop session and
/// the login-session generation the worker is bound to, not what this host reads of its own
/// desktop.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_workers_desktop_identity_is_recorded_from_its_report_and_read_back_after_a_restart() {
    use kr_protocol::identity::{DesktopBinding, WorkerProfile};
    use kr_protocol::ids::DesktopSessionId;
    use kr_protocol::scalars::U64;

    let (temp, controller, _asked) = daemon().await;
    let environment = temp.environment();
    let actor_id = kr_protocol::ids::ActorId::new("local:test").expect("a principal");
    let mut worker = None;
    let reservation = seed_claim_as(
        &controller,
        &actor_id,
        WorkerProfile::DesktopBound,
        |reservation| {
            let made = Arc::new(
                kr_ipc::verify::WorkerIdentity::generate(
                    reservation.session_id,
                    kr_protocol::ids::SessionEpoch::V1,
                    kr_ipc::identity::boot_identity().expect("a boot identity"),
                    kr_ipc::identity::process_start_identity(std::process::id())
                        .expect("this process's start identity"),
                    kr_protocol::hello::PROTOCOL_VERSION,
                )
                .expect("a worker identity"),
            );
            let key = *made.public_key();
            worker = Some(made);
            key
        },
    )
    .await;
    let identity = worker.expect("the worker was made for its claim");
    let claim = identity
        .rendezvous(kr_protocol::worker::ReservationId::new(
            reservation.reservation_id.get(),
        ))
        .expect("a startup claim");
    let desktop = DesktopBinding {
        desktop_session_id: Nullable::some(
            DesktopSessionId::new("desktop-501-boot-9-login-4").expect("a desktop identity"),
        ),
        login_generation: Nullable::some(U64::new(4)),
    };
    let mut session =
        super::a_close_a_worker_never_answers::read_result(reservation.session_id).session;
    session.desktop = desktop.clone();
    let report = kr_protocol::worker::WorkerReady {
        session_id: reservation.session_id,
        endpoint: environment
            .worker_endpoint(reservation.display_number)
            .expect("an endpoint")
            .as_text(),
        root_process: identity.process_start_identity().clone(),
        shell_path: "/bin/zsh".to_owned(),
        dimensions: kr_protocol::session::INVISIBLE_DEFAULT_DIMENSIONS,
        session: Box::new(session),
        gateway_peer_check: None,
        start_chain: None,
    };
    controller
        .record_ready(reservation.reservation_id, &claim, &report)
        .await
        .expect("records the worker from its report");
    let environment_id = controller.paths.environment_id();
    drop(controller);

    let reopened = crate::registry::Registry::open(environment.registry_database(), environment_id)
        .expect("the registry opens again");
    assert_eq!(
        reopened.desktop_of(reservation.session_id).expect("reads"),
        Some(desktop),
        "the desktop the worker said it was bound to comes back"
    );
}

/// KR-REQ-24.01: a daemon that stopped after a worker took its claim and before the worker's
/// report was recorded recovers the worker by challenge, and its registry row keeps the desktop
/// the worker says it is bound to, as one recorded by the report does. A worker bound to none is
/// recovered as one bound to none.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_worker_recovered_by_its_claim_keeps_the_desktop_it_states() {
    use kr_protocol::identity::{DesktopBinding, WorkerProfile};
    use kr_protocol::ids::DesktopSessionId;
    use kr_protocol::scalars::U64;

    let bound = DesktopBinding {
        desktop_session_id: Nullable::some(
            DesktopSessionId::new("desktop-501-boot-9-login-4").expect("a desktop identity"),
        ),
        login_generation: Nullable::some(U64::new(4)),
    };
    // What the worker describes, who it describes, and what the recovered row then holds.
    for (case, profile, stated, describes_another_session, held) in [
        (
            "a worker bound to a desktop",
            WorkerProfile::DesktopBound,
            bound.clone(),
            false,
            bound.clone(),
        ),
        (
            "a worker bound to none",
            WorkerProfile::HeadlessUser,
            DesktopBinding::none(),
            false,
            DesktopBinding::none(),
        ),
        (
            // A description of another session says nothing of this worker's desktop, and what it
            // states is not taken for it.
            "a worker that describes another session",
            WorkerProfile::DesktopBound,
            bound,
            true,
            DesktopBinding::none(),
        ),
    ] {
        let (temp, controller, _asked) = daemon().await;
        let environment = temp.environment();
        let actor_id = kr_protocol::ids::ActorId::new("local:test").expect("a principal");
        let mut worker = None;
        let reservation = seed_claim_as(&controller, &actor_id, profile, |reservation| {
            let identity = Arc::new(
                kr_ipc::verify::WorkerIdentity::generate(
                    reservation.session_id,
                    kr_protocol::ids::SessionEpoch::V1,
                    kr_ipc::identity::boot_identity().expect("a boot identity"),
                    kr_ipc::identity::process_start_identity(std::process::id())
                        .expect("this process's start identity"),
                    kr_protocol::hello::PROTOCOL_VERSION,
                )
                .expect("a worker identity"),
            );
            let key = *identity.public_key();
            worker = Some(identity);
            key
        })
        .await;
        let identity = worker.expect("the worker was made for its claim");
        let endpoint = environment
            .worker_endpoint(reservation.display_number)
            .expect("an endpoint");
        let listener = kr_ipc::endpoint::Listener::bind(&endpoint).expect("binds the worker");
        let described = if describes_another_session {
            kr_protocol::ids::SessionId::new(kr_ipc::new_uuid())
        } else {
            reservation.session_id
        };
        let serving = worker_stating(listener, identity, endpoint.as_text(), described, stated);

        controller
            .recover_claims()
            .await
            .expect("the claim is recovered");

        // Read from the file by a registry opened again, as a daemon that starts after this one
        // reads it, and not through the handle that wrote the row.
        let reopened = crate::registry::Registry::open(
            environment.registry_database(),
            controller.paths.environment_id(),
        )
        .expect("the registry opens again");
        assert_eq!(
            reopened
                .desktop_of(reservation.session_id)
                .expect("the registry reads"),
            Some(held),
            "{case}: the recovered row holds what the worker stated of its own session"
        );
        serving.abort();
    }
}

/// KR-REQ-07.09: a daemon starting after a crash settles every launch its predecessor left
/// unresolved before anything could replace it, and launches nothing while it does. A launch
/// whose process is confirmed gone never started a shell and is resolved as failed; a launch
/// whose process may still be running keeps its place rather than being started again; and a
/// worker that took its claim and is gone is recorded as a session that ended abnormally,
/// never as one that did not run.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_restarted_daemon_settles_every_unresolved_launch_and_launches_nothing() {
    let temp = kr_ipc::testing::TempHost::create();
    let environment_id = temp.environment_id();
    let actor_id = kr_protocol::ids::ActorId::new("local:test").expect("a principal");
    let intent = kr_cbor::to_canonical_vec(&create_params(environment_id)).expect("encodes");
    // An identifier this host watched end, which no process can be mistaken for, and this
    // process, which is certainly running.
    let gone = kr_ipc::identity::ended_process_identity(4_000_000);
    let running =
        kr_ipc::identity::current_process_start_identity().expect("this process's identity");
    let (ended_launch, running_launch, claimed_and_gone) = {
        let mut registry =
            crate::registry::Registry::open(temp.environment().registry_database(), environment_id)
                .expect("the registry a crashed daemon left");
        let mut launched = |launcher: &kr_protocol::identity::ProcessStartIdentity| {
            let reservation = registry
                .reserve(
                    &actor_id,
                    kr_ipc::new_uuid(),
                    kr_protocol::scalars::Digest256::from_bytes([0x5d; 32]),
                    &intent,
                    kr_ipc::now_ms(),
                )
                .expect("reserves")
                .reservation;
            registry
                .record_launch(reservation.reservation_id, launcher)
                .expect("records the launcher");
            registry
                .set_phase(reservation.reservation_id, LaunchPhase::Spawned)
                .expect("spawned");
            reservation
        };
        let ended_launch = launched(&gone);
        let running_launch = launched(&running);
        let claimed_and_gone = launched(&gone);
        registry
            .claim_rendezvous(
                claimed_and_gone.reservation_id,
                *kr_crypto::keys::AuthorisationKeyPair::generate()
                    .expect("a key")
                    .public(),
            )
            .expect("the worker claimed its reservation");
        (ended_launch, running_launch, claimed_and_gone)
    };

    let (controller, asked) = daemon_running(&temp, temp.root().join("kr-worker"), None).await;
    let registry = controller.registry.lock().await;
    let phase = |reservation: &crate::registry::Reservation| {
        registry
            .reservation(reservation.reservation_id)
            .expect("reads")
            .expect("still recorded")
            .phase
    };
    assert_eq!(
        phase(&ended_launch),
        LaunchPhase::Failed,
        "a launch whose process is gone, and which never reached its claim, started nothing"
    );
    assert_eq!(
        phase(&running_launch),
        LaunchPhase::Spawned,
        "a launch that may still be running is kept rather than started again"
    );
    let closure = registry
        .closure(claimed_and_gone.session_id)
        .expect("reads")
        .expect("the claimed launch that is gone is recorded as a session that ended");
    assert_eq!(
        closure.reason,
        kr_protocol::session::ClosureReason::WorkerCrash
    );
    assert_eq!(
        registry.occupancy().expect("counts"),
        1,
        "only the launch that may still be running keeps its place"
    );
    drop(registry);
    assert!(
        asked.lock().expect("the launches").is_empty(),
        "settling what was left launched nothing"
    );
}

/// KR-REQ-24.04: a daemon rebuilds its directory from workers that answer its challenge, not
/// from what its records say. A recorded worker whose endpoint answers nobody and whose process
/// is gone is a stale hint: it is not published again, and the session is recorded as ended
/// rather than listed as running.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_recorded_worker_that_answers_nobody_is_not_published_again() {
    let temp = kr_ipc::testing::TempHost::create();
    let environment_id = temp.environment_id();
    let actor_id = kr_protocol::ids::ActorId::new("local:test").expect("a principal");
    let intent = kr_cbor::to_canonical_vec(&create_params(environment_id)).expect("encodes");
    let gone = kr_ipc::identity::ended_process_identity(4_000_001);
    let session_id = {
        let mut registry =
            crate::registry::Registry::open(temp.environment().registry_database(), environment_id)
                .expect("the registry a crashed daemon left");
        let reservation = registry
            .reserve(
                &actor_id,
                kr_ipc::new_uuid(),
                kr_protocol::scalars::Digest256::from_bytes([0x6e; 32]),
                &intent,
                kr_ipc::now_ms(),
            )
            .expect("reserves")
            .reservation;
        registry
            .record_launch(reservation.reservation_id, &gone)
            .expect("records the launcher");
        registry
            .set_phase(reservation.reservation_id, LaunchPhase::Spawned)
            .expect("spawned");
        let key = *kr_crypto::keys::AuthorisationKeyPair::generate()
            .expect("a key")
            .public();
        registry
            .claim_rendezvous(reservation.reservation_id, key)
            .expect("claims");
        // Everything a record can say about a worker, and nothing that proves it is there.
        registry
            .record_worker(
                reservation.reservation_id,
                &crate::registry::WorkerRecord {
                    session_id: reservation.session_id,
                    display_number: reservation.display_number,
                    public_key: key,
                    process_identity: gone.clone(),
                    endpoint: temp
                        .environment()
                        .worker_endpoint(reservation.display_number)
                        .expect("an endpoint")
                        .as_text(),
                    profile: kr_protocol::identity::WorkerProfile::HeadlessUser,
                    state: kr_protocol::session::SessionState::Live,
                    acknowledged_revision: kr_protocol::ids::AuthorityRevision::new(0),
                },
                &kr_protocol::identity::DesktopBinding::none(),
            )
            .expect("records the worker");
        reservation.session_id
    };

    let (controller, asked) = daemon_running(&temp, temp.root().join("kr-worker"), None).await;
    assert!(
        controller.directory.lock().await.get(session_id).is_none(),
        "a record nobody answers for is not a worker this daemon publishes"
    );
    let closure = controller
        .registry
        .lock()
        .await
        .closure(session_id)
        .expect("reads")
        .expect("the session whose worker is gone is recorded as ended");
    assert_eq!(
        closure.reason,
        kr_protocol::session::ClosureReason::WorkerCrash
    );
    assert!(
        asked.lock().expect("the launches").is_empty(),
        "and nothing was launched in its place"
    );
}

/// A create token that already has a reservation is answered from it, not refused again.
///
/// Section 9: a retry resolves to what its first attempt produced. What this pins is that the
/// package check has no say over a token the registry already knows, whatever that check would
/// answer now: an installation whose package was removed, replaced or made unreadable between
/// the two attempts must not turn a recorded action into a refusal. The reservation here is
/// recorded through the registry's own method, which is what a first attempt leaves behind.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_retry_of_an_admitted_create_is_not_refused_because_its_package_went_away() {
    let temp = kr_ipc::testing::TempHost::create();
    let packages = temp.root().join("packages");
    std::fs::create_dir_all(&packages).expect("creates the package root");
    let (controller, asked) =
        daemon_running(&temp, temp.root().join("kr-worker"), Some(packages)).await;
    let environment_id = temp.environment_id();
    let (connection_id, actor_id) = admitted(&controller).await;
    let request = managed_request(environment_id);

    // What a first attempt leaves: a reservation under this token. The package root is empty,
    // so a create that let the package check speak before reading the token would refuse this
    // retry instead of answering it.
    let create: SessionCreateParams = super::parse(&request.params).expect("decodes");
    let digest =
        kr_protocol::digest::mutation_digest(&request, &actor_id).expect("a mutation digest");
    let intent = kr_cbor::to_canonical_vec(&create).expect("encodes the intent");
    {
        let mut registry = controller.registry.lock().await;
        registry
            .reserve(
                &actor_id,
                request.action_id.get(),
                digest,
                &intent,
                kr_ipc::now_ms(),
            )
            .expect("records the first attempt's reservation");
    }

    let error = controller
        .session_create(
            &actor_id,
            &request,
            carried(&controller, connection_id, half_a_minute(&controller)),
        )
        .await
        .into_answer_for_test()
        .expect_err("the reservation has no worker behind it in this test");
    assert_ne!(
        error.code(),
        kr_protocol::error::ErrorCode::ShellIntegrationUnsupported,
        "a retry is answered from its own reservation rather than refused again: {error}"
    );
    assert_eq!(
        error.code(),
        ErrorCode::OutcomeUnknown,
        "and the answer is the reservation's, a create still under way: {error}"
    );
    assert!(
        asked.lock().expect("the record is not poisoned").is_empty(),
        "a retry starts nothing of its own"
    );
}

/// A create token that already has a reservation is answered from it when the configuration document
/// breaks afterwards, and a token the registry has not seen is refused.
///
/// The refusal for a document the host cannot use is for an action with no outcome yet: a retry of
/// one that has one is answered from it, as section 9 says, whatever the host's conditions are now.
/// This is the guard of the order in `session_create`, which a request that reaches the daemon as
/// a retry does not show: the daemon answers a repeated token before `session_create` is asked. A
/// token refused for the document is refused again for it, before a reservation that would answer
/// the repeat as a failed create.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_retry_of_an_admitted_create_is_not_refused_because_the_document_broke() {
    let (temp, controller, asked) = daemon().await;
    let environment_id = temp.environment_id();
    let (connection_id, actor_id) = admitted(&controller).await;
    let request = create_request(environment_id);
    let create: SessionCreateParams = super::parse(&request.params).expect("decodes");
    let digest =
        kr_protocol::digest::mutation_digest(&request, &actor_id).expect("a mutation digest");
    let intent = kr_cbor::to_canonical_vec(&create).expect("encodes the intent");
    {
        let mut registry = controller.registry.lock().await;
        registry
            .reserve(
                &actor_id,
                request.action_id.get(),
                digest,
                &intent,
                kr_ipc::now_ms(),
            )
            .expect("records the first attempt's reservation");
    }
    // The document breaks and the daemon accepts it, as any `kr doctor` makes it.
    kr_ipc::paths::write_owner_only_file(
        &kr_worker::config::document_path(&temp.environment()),
        br#"{"version": 99}"#,
    )
    .expect("a document this build does not read");
    let _ = controller.effective_configuration().await;

    let retried = controller
        .session_create(
            &actor_id,
            &request,
            carried(&controller, connection_id, half_a_minute(&controller)),
        )
        .await
        .into_answer_for_test()
        .expect_err("the reservation has no worker behind it in this test");
    assert_ne!(
        retried.code(),
        ErrorCode::HostNotConfigured,
        "a retry is answered from its own reservation, not refused for the document: {retried}"
    );
    assert_eq!(
        retried.code(),
        ErrorCode::OutcomeUnknown,
        "and the answer is the reservation's, a create still under way: {retried}"
    );
    let fresh = create_request(environment_id);
    let refused = controller
        .session_create(
            &actor_id,
            &fresh,
            carried(&controller, connection_id, half_a_minute(&controller)),
        )
        .await
        .into_answer_for_test()
        .expect_err("a token with no outcome yet is refused");
    assert_eq!(refused.code(), ErrorCode::HostNotConfigured, "{refused}");
    // And a repeat of the refused token is refused the same way, by the document, before a
    // reservation that would answer it as a failed create.
    let again = controller
        .session_create(
            &actor_id,
            &fresh,
            carried(&controller, connection_id, half_a_minute(&controller)),
        )
        .await
        .into_answer_for_test()
        .expect_err("the refused token is refused again");
    assert_eq!(again.code(), ErrorCode::HostNotConfigured, "{again}");
    assert!(
        asked.lock().expect("the record is not poisoned").is_empty(),
        "and nothing was started for any of the three"
    );
}

/// KR-REQ-26.13: a create that waited across the acceptance of a document the host cannot use
/// launches nothing.
///
/// The create is usable when it begins: the document in force is fine, so nothing refuses it at the
/// start. It then stops between its reservation and its launch, as one queued behind other work
/// does, and the document breaks and is accepted while it waits. The launch is the last thing it
/// does, and the document in force then is what decides it: an owner who has put the host in a
/// state that creates no new session is not given one by a create that began earlier.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_create_that_waited_across_an_unusable_document_launches_nothing() {
    let (temp, controller, asked) = daemon().await;
    let environment_id = temp.environment_id();
    let (connection_id, actor_id) = admitted(&controller).await;
    let mutation = create_request(environment_id);

    // The create stops here, between its reservation and the transition to `spawned`.
    let paused_pending = controller.pending.lock().await;
    let create = tokio::spawn({
        let controller = Arc::clone(&controller);
        let actor_id = actor_id.clone();
        async move {
            controller
                .session_create(
                    &actor_id,
                    &mutation,
                    carried(&controller, connection_id, half_a_minute(&controller)),
                )
                .await
                .into_answer_for_test()
        }
    });
    reserved(&controller).await;

    // The document breaks and the daemon accepts it, as any `kr doctor` makes it.
    kr_ipc::paths::write_owner_only_file(
        &kr_worker::config::document_path(&temp.environment()),
        br#"{"version": 99}"#,
    )
    .expect("a document this build does not read");
    let _ = controller.effective_configuration().await;
    assert!(
        controller.in_force().unusable.is_some(),
        "the daemon holds a document it cannot use"
    );
    drop(paused_pending);

    let refused = create
        .await
        .expect("the create finishes")
        .expect_err("a create that waited across the acceptance starts nothing");
    assert_eq!(refused.code(), ErrorCode::HostNotConfigured, "{refused}");
    assert!(
        asked.lock().expect("the record is not poisoned").is_empty(),
        "no worker is started for a create the host refused"
    );
    let registry = controller.registry.lock().await;
    assert_eq!(
        registry
            .reservations_in(LaunchPhase::Failed)
            .expect("reads the reservations")
            .len(),
        1,
        "the refused create is resolved rather than left occupying the environment"
    );
    assert_eq!(
        registry.occupancy().expect("counts"),
        0,
        "the reservation it made is released"
    );
}

/// A create request for a managed session whose shell no package can qualify.
fn managed_request(environment_id: kr_protocol::ids::EnvironmentId) -> MutationRequest {
    let mut request = create_request(environment_id);
    let mut params = create_params(environment_id);
    params.shell_mode = ShellMode::Managed;
    params.shell = Nullable::some("/bin/ksh".to_owned());
    request.params = ParamsValue::from_typed(&params).expect("encodes");
    request
}

/// An accepted deadline half a minute out, which nothing in these tests reaches.
fn half_a_minute(controller: &Controller) -> AcceptedDeadline {
    AcceptedDeadline {
        deadline: controller
            .clock
            .now()
            .checked_add(Duration::from_secs(30))
            .expect("a deadline half a minute out"),
        bound: DeadlineBound::RequestedTtl,
    }
}

/// What the launch needs is prepared before the create is admitted, and a preparation that
/// fails resolves the reservation rather than leaving it occupying the environment.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_create_whose_directory_cannot_be_made_releases_its_reservation() {
    let (temp, controller, asked) = daemon().await;
    let environment_id = temp.environment_id();
    let (connection_id, actor_id) = admitted(&controller).await;

    // The directory every worker's own directory goes under is replaced by a file, so making
    // one under it fails the way a full disk or a wrong permission would.
    let workers = temp.environment().workers_dir();
    std::fs::remove_dir_all(&workers).expect("clears the workers directory");
    std::fs::write(&workers, b"not a directory").expect("puts a file in its place");

    let accepted = AcceptedDeadline {
        deadline: controller
            .clock
            .now()
            .checked_add(Duration::from_secs(30))
            .expect("a deadline half a minute out"),
        bound: DeadlineBound::RequestedTtl,
    };
    let error = controller
        .session_create(
            &actor_id,
            &create_request(environment_id),
            carried(&controller, connection_id, accepted),
        )
        .await
        .into_answer_for_test()
        .expect_err("a create that cannot be prepared starts nothing");
    assert!(
        asked.lock().expect("the record is not poisoned").is_empty(),
        "no worker is started for a create the host could not prepare: {error}"
    );
    let registry = controller.registry.lock().await;
    assert_eq!(
        registry.occupancy().expect("counts"),
        0,
        "the reservation it made is released"
    );
    assert_eq!(
        registry
            .reservations_in(LaunchPhase::Failed)
            .expect("reads the reservations")
            .len(),
        1,
        "and it is resolved rather than left to recovery"
    );
}

/// KR-REQ-09.09: a create that ends before it has asked for a worker settles the reservation it
/// made, whatever ended it, and the same create asked again is told what the reservation shows. The
/// look at where the session starts is made on a thread of its own, and a thread that is lost is a
/// failure of the create, which nothing else in the host would answer for: with the reservation
/// left as `reserved`, every repeat would be told that the first attempt is still under way, and no
/// attempt is.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_create_that_ends_before_it_asks_for_a_worker_settles_its_reservation() {
    let (temp, controller, asked) = daemon().await;
    let environment_id = temp.environment_id();
    let (connection_id, actor_id) = admitted(&controller).await;
    let request = create_request(environment_id);
    let carried = carried(&controller, connection_id, half_a_minute(&controller));

    controller
        .place_lookup_panics
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let first = controller
        .session_create(&actor_id, &request, carried)
        .await
        .into_answer_for_test()
        .expect_err("a create whose look at where the session starts is lost starts nothing");
    assert!(
        asked.lock().expect("the record is not poisoned").is_empty(),
        "no worker was asked for: {first}"
    );
    let reservation = controller
        .registry
        .lock()
        .await
        .reservation_for_token(&actor_id, request.action_id.get())
        .expect("reads the token")
        .expect("the first attempt reserved the token");
    assert_eq!(
        reservation.phase,
        LaunchPhase::Failed,
        "the create that made the reservation settles it"
    );
    assert!(reservation.claimed_key.is_none(), "no worker claimed it");

    let told = controller
        .session_create(&actor_id, &request, carried)
        .await
        .into_answer_for_test()
        .expect_err("a create that started nothing leaves no session to answer with");
    assert_eq!(told.code(), ErrorCode::ResourceUnavailable, "{told}");
}

/// Makes the registry refuse the write that moves a reservation to `failed`, which is how a create
/// that started nothing settles the reservation it made.
fn refuse_the_move_to_failed(temp: &kr_ipc::testing::TempHost) {
    rusqlite::Connection::open(temp.environment().registry_database())
        .expect("opens the registry")
        .execute_batch(
            "CREATE TRIGGER refuse_failed BEFORE UPDATE OF phase ON reservations
                 WHEN NEW.phase = 'failed'
                 BEGIN SELECT RAISE(ABORT, 'refused by this test'); END;",
        )
        .expect("installs the refusal");
}

/// Lets the registry write the move to `failed` again.
fn allow_the_move_to_failed(temp: &kr_ipc::testing::TempHost) {
    rusqlite::Connection::open(temp.environment().registry_database())
        .expect("opens the registry")
        .execute_batch("DROP TRIGGER refuse_failed;")
        .expect("removes the refusal");
}

/// KR-REQ-09.09: a create that started nothing and cannot write that its launch failed still tells
/// a repeat of it that the launch failed. Nothing was launched, so the repeat is not told that the
/// first attempt is still under way, or that what became of the session is not known, until the
/// next start moves the row. The repeat tries the write again, and the row says `failed` once the
/// registry takes it.
///
/// The two ways a create ends before it asks for a worker, each with the write refused: the look at
/// where the session starts is lost, and the reservation cannot move to `spawned`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_create_that_started_nothing_and_cannot_write_that_it_failed_still_tells_a_repeat_so() {
    for lost_look in [true, false] {
        let (temp, controller, asked) = daemon().await;
        let environment_id = temp.environment_id();
        let (connection_id, actor_id) = admitted(&controller).await;
        let request = create_request(environment_id);
        let carried = carried(&controller, connection_id, half_a_minute(&controller));
        refuse_the_move_to_failed(&temp);
        if lost_look {
            controller
                .place_lookup_panics
                .store(true, std::sync::atomic::Ordering::SeqCst);
        } else {
            refuse_the_move_to_spawned(&temp);
        }

        let first = controller
            .session_create(&actor_id, &request, carried)
            .await
            .into_answer_for_test()
            .expect_err("a create that cannot go on starts nothing");
        assert!(
            asked.lock().expect("the record is not poisoned").is_empty(),
            "no worker was asked for (lost look {lost_look}): {first}"
        );

        let told = controller
            .session_create(&actor_id, &request, carried)
            .await
            .into_answer_for_test()
            .expect_err("a create that started nothing leaves no session to answer with");
        assert_eq!(
            told.code(),
            ErrorCode::ResourceUnavailable,
            "lost look {lost_look}: {told}"
        );

        allow_the_move_to_failed(&temp);
        let told = controller
            .session_create(&actor_id, &request, carried)
            .await
            .into_answer_for_test()
            .expect_err("a create that started nothing leaves no session to answer with");
        assert_eq!(
            told.code(),
            ErrorCode::ResourceUnavailable,
            "lost look {lost_look}: {told}"
        );
        let reservation = controller
            .registry
            .lock()
            .await
            .reservation_for_token(&actor_id, request.action_id.get())
            .expect("reads the token")
            .expect("the first attempt reserved the token");
        assert_eq!(
            reservation.phase,
            LaunchPhase::Failed,
            "the repeat wrote what the first attempt could not (lost look {lost_look})"
        );
        assert!(reservation.claimed_key.is_none(), "no worker claimed it");
    }
}

/// KR-REQ-09.09: a repeat that read the reservation while the first attempt was still under way, and
/// is answered after that attempt settled it as failed, is told that the launch failed. What it
/// read is older than the answer it owes: the registry shows the failure now, and a repeat told that
/// the attempt is still under way, or that what became of the session is not known, would be told
/// what is no longer so.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_repeat_that_read_the_reservation_before_it_was_settled_is_told_the_launch_failed() {
    let (temp, controller, _asked) = daemon().await;
    let environment_id = temp.environment_id();
    let (connection_id, actor_id) = admitted(&controller).await;
    let request = create_request(environment_id);
    let carried = carried(&controller, connection_id, half_a_minute(&controller));
    controller
        .place_lookup_panics
        .store(true, std::sync::atomic::Ordering::SeqCst);
    controller
        .session_create(&actor_id, &request, carried)
        .await
        .into_answer_for_test()
        .expect_err("a create whose look at where the session starts is lost starts nothing");
    let settled = controller
        .registry
        .lock()
        .await
        .reservation_for_token(&actor_id, request.action_id.get())
        .expect("reads the token")
        .expect("the first attempt reserved the token");
    assert_eq!(settled.phase, LaunchPhase::Failed);

    for read_then in [LaunchPhase::Reserved, LaunchPhase::Spawned] {
        let stale = crate::registry::Reservation {
            phase: read_then,
            ..settled.clone()
        };
        let told = controller
            .replay_create(&stale)
            .await
            .copied()
            .into_answer_for_test()
            .expect_err("a create that started nothing leaves no session to answer with");
        assert_eq!(
            told.code(),
            ErrorCode::ResourceUnavailable,
            "read as {read_then:?}: {told}"
        );
    }
}

/// KR-REQ-09.09: a create whose reservation cannot move to `spawned` has asked for no worker, and
/// settles the reservation as failed, so that it stops occupying the environment and a repeat is
/// told that the launch failed and not that the first attempt is still under way.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_create_whose_reservation_cannot_move_to_spawned_settles_it_as_failed() {
    let (temp, controller, asked) = daemon().await;
    let environment_id = temp.environment_id();
    let (connection_id, actor_id) = admitted(&controller).await;
    let request = create_request(environment_id);
    let carried = carried(&controller, connection_id, half_a_minute(&controller));
    refuse_the_move_to_spawned(&temp);

    let first = controller
        .session_create(&actor_id, &request, carried)
        .await
        .into_answer_for_test()
        .expect_err("a create whose reservation cannot move to spawned starts nothing");
    assert!(
        asked.lock().expect("the record is not poisoned").is_empty(),
        "nothing was launched: {first}"
    );
    let registry = controller.registry.lock().await;
    let reservation = registry
        .reservation_for_token(&actor_id, request.action_id.get())
        .expect("reads the token")
        .expect("the first attempt reserved the token");
    assert_eq!(reservation.phase, LaunchPhase::Failed);
    assert_eq!(
        registry.occupancy().expect("counts"),
        0,
        "the reservation stops occupying the environment"
    );
    drop(registry);

    let told = controller
        .session_create(&actor_id, &request, carried)
        .await
        .into_answer_for_test()
        .expect_err("a create that started nothing leaves no session to answer with");
    assert_eq!(told.code(), ErrorCode::ResourceUnavailable, "{told}");
}

/// Removes the directory a host that is too deep for a socket address was made under.
#[cfg(unix)]
struct DeepParent(std::path::PathBuf);

#[cfg(unix)]
impl Drop for DeepParent {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir(&self.0);
    }
}

/// KR-REQ-09.09: a create that cannot give its worker an address to meet its daemon at has asked for
/// no worker, and settles the reservation as failed, so that it stops occupying the environment and
/// a repeat is told that the launch failed and not that what became of the session is not known.
/// A daemon that is listening has an address of the same length, so this is a host whose runtime
/// directory is deeper than a socket address allows and which has not bound one.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_create_whose_worker_has_no_address_to_meet_its_daemon_at_settles_its_reservation() {
    let suffix = kr_ipc::new_uuid().to_string();
    let parent = DeepParent(std::env::temp_dir().join(format!(
        "{}{}",
        "d".repeat(kr_ipc::paths::MAX_SOCKET_PATH_LEN + 8),
        &suffix[..8]
    )));
    std::fs::create_dir_all(&parent.0).expect("makes the directory the host goes under");
    let temp = kr_ipc::testing::TempHost::create_in(&parent.0);
    let (controller, asked) = daemon_running(&temp, temp.root().join("kr-worker"), None).await;
    let environment_id = temp.environment_id();
    let (connection_id, actor_id) = admitted(&controller).await;
    let request = create_request(environment_id);
    let carried = carried(&controller, connection_id, half_a_minute(&controller));

    let first = controller
        .session_create(&actor_id, &request, carried)
        .await
        .into_answer_for_test()
        .expect_err("a worker with no address to meet its daemon at is not started");
    assert!(
        asked.lock().expect("the record is not poisoned").is_empty(),
        "no worker was asked for: {first}"
    );
    let registry = controller.registry.lock().await;
    let reservation = registry
        .reservation_for_token(&actor_id, request.action_id.get())
        .expect("reads the token")
        .expect("the first attempt reserved the token");
    assert_eq!(reservation.phase, LaunchPhase::Failed);
    assert_eq!(
        registry.occupancy().expect("counts"),
        0,
        "the reservation stops occupying the environment"
    );
    drop(registry);

    let told = controller
        .session_create(&actor_id, &request, carried)
        .await
        .into_answer_for_test()
        .expect_err("a create that started nothing leaves no session to answer with");
    assert_eq!(told.code(), ErrorCode::ResourceUnavailable, "{told}");
}

/// A host whose runtime directory is `length` bytes, with the directory it goes under, which is
/// removed after the host.
///
/// The directory the host goes under is sized so that the runtime directory comes out at `length`:
/// the tree adds `/kr-` and eight digits, `/r`, `/` and the environment's eight digits, which is
/// 23 bytes beside the directory it goes under.
#[cfg(unix)]
fn a_host_whose_runtime_directory_is(length: usize) -> (DeepParent, kr_ipc::testing::TempHost) {
    let base = std::env::temp_dir();
    let base = if base.as_os_str().len() <= 60 {
        base
    } else {
        std::path::PathBuf::from("/tmp")
    };
    let suffix = kr_ipc::new_uuid().to_string();
    // Measured without a separator at its end, which the system's directory can have and a join then
    // does not add.
    let base_len = base
        .to_str()
        .expect("the temporary directory is text")
        .trim_end_matches('/')
        .len();
    let name_len = length - 24 - base_len;
    let parent = DeepParent(base.join(format!("{}{}", "d".repeat(name_len - 8), &suffix[..8])));
    std::fs::create_dir_all(&parent.0).expect("makes the directory the host goes under");
    let temp = kr_ipc::testing::TempHost::create_in(&parent.0);
    (parent, temp)
}

/// KR-REQ-09.09: a create whose worker could not bind its own address asks for no worker, and says
/// so at once, with the platform's words, instead of waiting out its window for a worker that has
/// ended.
///
/// The runtime directory is as long as one can be with the daemon's `c.sock` and the rendezvous's
/// `r.sock` still fitting a socket address, which leaves the first worker's `w1.sock` one byte over.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_create_whose_worker_would_have_no_address_of_its_own_asks_for_no_worker() {
    let limit = kr_ipc::paths::MAX_SOCKET_PATH_LEN;
    let (_parent, temp) = a_host_whose_runtime_directory_is(limit - 7);
    let environment = temp.environment();
    assert_eq!(
        environment.runtime_dir().as_os_str().len(),
        limit - 7,
        "the runtime directory is of the length this case is about"
    );
    environment
        .controller_endpoint()
        .expect("the daemon's address fits");
    environment
        .rendezvous_endpoint()
        .expect("the rendezvous address fits");
    environment
        .worker_endpoint(kr_protocol::session::DisplayNumber::new(1))
        .expect_err("the first worker's address is one byte over");

    let (controller, asked) = daemon_running(&temp, temp.root().join("kr-worker"), None).await;
    let environment_id = temp.environment_id();
    let (connection_id, actor_id) = admitted(&controller).await;
    let request = create_request(environment_id);
    let carried = carried(&controller, connection_id, half_a_minute(&controller));

    let started = std::time::Instant::now();
    let refused = controller
        .session_create(&actor_id, &request, carried)
        .await
        .into_answer_for_test()
        .expect_err("a worker with no address of its own is not started");
    assert!(
        asked.lock().expect("the record is not poisoned").is_empty(),
        "no worker was asked for: {refused}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "the refusal did not wait out the create's window: {:?}",
        started.elapsed()
    );
    assert_eq!(refused.code(), ErrorCode::HostNotConfigured, "{refused}");
    assert!(
        refused.to_string().contains("w1.sock"),
        "the refusal names the address that does not fit: {refused}"
    );
    assert!(
        refused.to_string().contains(&format!(
            "is {} bytes, over the {limit}-byte platform limit",
            limit + 1
        )),
        "the refusal says by how much: {refused}"
    );
    let registry = controller.registry.lock().await;
    let reservation = registry
        .reservation_for_token(&actor_id, request.action_id.get())
        .expect("reads the token")
        .expect("the attempt reserved the token");
    assert_eq!(reservation.phase, LaunchPhase::Failed);
    assert_eq!(
        registry.occupancy().expect("counts"),
        0,
        "the reservation stops occupying the environment"
    );
}

/// KR-REQ-09.09: the address a create measures is the one its worker's own display number gives, which
/// grows a byte at the tenth worker, so a runtime directory that holds nine workers' addresses
/// refuses the tenth by name.
///
/// The runtime directory is a byte shorter than the one that refuses the first worker: `w1.sock` to
/// `w9.sock` fit a socket address exactly, `w10.sock` is one byte over. Each create is numbered, and a
/// refused one takes its number too, so the tenth create is the one whose number is 10.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_create_whose_tenth_worker_would_have_no_address_of_its_own_is_refused_naming_it() {
    let limit = kr_ipc::paths::MAX_SOCKET_PATH_LEN;
    let (_parent, temp) = a_host_whose_runtime_directory_is(limit - 8);
    let environment = temp.environment();
    assert_eq!(
        environment.runtime_dir().as_os_str().len(),
        limit - 8,
        "the runtime directory is of the length this case is about"
    );
    for number in 1..=9 {
        environment
            .worker_endpoint(kr_protocol::session::DisplayNumber::new(number))
            .expect("the first nine workers' addresses fit");
    }
    environment
        .worker_endpoint(kr_protocol::session::DisplayNumber::new(10))
        .expect_err("the tenth worker's address is one byte over");

    let (controller, asked) = daemon_running(&temp, temp.root().join("kr-worker"), None).await;
    let environment_id = temp.environment_id();
    let (connection_id, actor_id) = admitted(&controller).await;
    for attempt in 1..=9 {
        let request = create_request(environment_id);
        let carried = carried(&controller, connection_id, half_a_minute(&controller));
        let told = controller
            .session_create(&actor_id, &request, carried)
            .await
            .into_answer_for_test()
            .expect_err("this test starts no workers");
        assert!(
            told.to_string().contains("this test starts no workers"),
            "create {attempt} went as far as the supervisor: {told}"
        );
    }
    assert_eq!(
        asked.lock().expect("the record is not poisoned").len(),
        9,
        "the first nine creates each asked for a worker"
    );

    let request = create_request(environment_id);
    let carried = carried(&controller, connection_id, half_a_minute(&controller));
    let refused = controller
        .session_create(&actor_id, &request, carried)
        .await
        .into_answer_for_test()
        .expect_err("a worker with no address of its own is not started");
    assert_eq!(refused.code(), ErrorCode::HostNotConfigured, "{refused}");
    assert!(
        refused.to_string().contains("w10.sock"),
        "the refusal names the address that does not fit: {refused}"
    );
    assert_eq!(
        asked.lock().expect("the record is not poisoned").len(),
        9,
        "the tenth create asked for no worker: {refused}"
    );
}

/// Makes the registry refuse the write that moves a reservation to `spawned`, which a create
/// makes after it has registered the wait for its worker.
fn refuse_the_move_to_spawned(temp: &kr_ipc::testing::TempHost) {
    rusqlite::Connection::open(temp.environment().registry_database())
        .expect("opens the registry")
        .execute_batch(
            "CREATE TRIGGER refuse_spawned BEFORE UPDATE OF phase ON reservations
                 WHEN NEW.phase = 'spawned'
                 BEGIN SELECT RAISE(ABORT, 'refused by this test'); END;",
        )
        .expect("installs the refusal");
}

/// A create that fails after it registered its wait for a worker leaves no wait registered, so the
/// requests the host counts as pending go back to none.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_create_that_fails_after_registering_its_wait_leaves_nothing_registered() {
    let (temp, controller, asked) = daemon().await;
    let environment_id = temp.environment_id();
    let (connection_id, actor_id) = admitted(&controller).await;
    refuse_the_move_to_spawned(&temp);

    let error = controller
        .session_create(
            &actor_id,
            &create_request(environment_id),
            carried(&controller, connection_id, half_a_minute(&controller)),
        )
        .await
        .into_answer_for_test()
        .expect_err("a create whose reservation cannot move to spawned starts nothing");
    assert!(
        asked.lock().expect("the record is not poisoned").is_empty(),
        "nothing was launched: {error}"
    );
    assert_eq!(
        controller.pending.lock().await.len(),
        0,
        "and the wait it registered is not left behind"
    );
}

/// The same, while something else keeps taking the lock the registered waits are under: a wait is
/// removed once that lock is free, and that is decided by looking, never by a delay.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_create_leaves_nothing_registered_while_the_waits_are_contended() {
    let (temp, controller, _asked) = daemon().await;
    let environment_id = temp.environment_id();
    let (connection_id, actor_id) = admitted(&controller).await;
    refuse_the_move_to_spawned(&temp);

    let hammer = tokio::spawn({
        let controller = Arc::clone(&controller);
        async move {
            loop {
                drop(controller.pending.lock().await);
                tokio::task::yield_now().await;
            }
        }
    });
    for _ in 0..20 {
        controller
            .session_create(
                &actor_id,
                &create_request(environment_id),
                carried(&controller, connection_id, half_a_minute(&controller)),
            )
            .await
            .into_answer_for_test()
            .expect_err("a create whose reservation cannot move to spawned starts nothing");
    }
    tokio::time::timeout(Duration::from_secs(30), async {
        while !controller.pending.lock().await.is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("every wait the failed creates registered is removed");
    hammer.abort();
}

/// A create that is dropped while it ends its wait, held up by the lock the registered waits are
/// under, leaves no wait registered and no variables: the drop finishes what the create began.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_create_dropped_while_it_ends_its_wait_leaves_nothing_registered() {
    use std::future::Future as _;

    let (_temp, controller, _asked) = daemon().await;
    let (sender, _receiver) = tokio::sync::oneshot::channel();
    let reservation_id = kr_protocol::worker::ReservationId::new(kr_ipc::new_uuid());
    let mut hold = super::create::CreateHold::open(
        &controller,
        reservation_id,
        super::create::SessionEnvironment::of_creator(vec![
            kr_protocol::session::EnvironmentVariable {
                name: "SECRET_NAME".to_owned(),
                value: "secret-value".to_owned(),
            },
        ]),
        sender,
    )
    .await;
    let slot = Arc::clone(
        &controller
            .pending
            .lock()
            .await
            .get(&reservation_id)
            .expect("the wait is registered")
            .environment,
    );

    // The lock is held, so ending the wait stops at it. Polled once, it is waiting there, and
    // dropping it is the create being dropped at that point.
    let contended = controller.pending.lock().await;
    {
        let mut ending = std::pin::pin!(hold.end_wait());
        let polled =
            std::future::poll_fn(|context| std::task::Poll::Ready(ending.as_mut().poll(context)))
                .await;
        assert!(polled.is_pending(), "ending the wait waits for the lock");
    }
    assert!(
        slot.lock().expect("the slot is not poisoned").is_none(),
        "the variables were withdrawn before the wait for the lock began"
    );
    drop(contended);
    drop(hold);
    assert_eq!(
        controller.pending.lock().await.len(),
        0,
        "and dropping the create removed the wait it had registered"
    );
}

/// Returns the sessions that still have a directory under this environment's workers folder.
///
/// A directory that cannot be read is a failure rather than an empty answer: an assertion that
/// treated it as empty would pass for the wrong reason.
fn worker_dirs(temp: &kr_ipc::testing::TempHost) -> Vec<String> {
    let directory = temp.environment().workers_dir();
    let mut names: Vec<String> = std::fs::read_dir(&directory)
        .unwrap_or_else(|error| panic!("reads {}: {error}", directory.display()))
        .map(|entry| {
            entry.unwrap_or_else(|error| {
                panic!("reads an entry of {}: {error}", directory.display())
            })
        })
        .filter_map(|entry| entry.file_name().to_str().map(str::to_owned))
        .collect();
    names.sort();
    names
}

/// A launch that is confirmed not to have started gives its directory back.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_create_whose_launch_never_started_leaves_no_directory() {
    let (temp, controller, asked) = daemon().await;
    let environment_id = temp.environment_id();
    let (connection_id, actor_id) = admitted(&controller).await;
    let accepted = AcceptedDeadline {
        deadline: controller
            .clock
            .now()
            .checked_add(Duration::from_secs(30))
            .expect("a deadline half a minute out"),
        bound: DeadlineBound::RequestedTtl,
    };
    controller
        .session_create(
            &actor_id,
            &create_request(environment_id),
            carried(&controller, connection_id, accepted),
        )
        .await
        .into_answer_for_test()
        .expect_err("this supervisor starts nothing");
    assert_eq!(
        asked.lock().expect("the record is not poisoned").len(),
        1,
        "the launch was prepared and attempted"
    );
    assert!(
        worker_dirs(&temp).is_empty(),
        "and the directory it was prepared with is given back: {:?}",
        worker_dirs(&temp)
    );
}

/// The directory a create is refused before its launch goes back with the reservation.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refused_create_leaves_no_directory() {
    let (temp, controller, asked) = daemon().await;
    let environment_id = temp.environment_id();
    let (connection_id, actor_id) = admitted(&controller).await;
    let accepted = AcceptedDeadline {
        deadline: controller
            .clock
            .now()
            .checked_add(Duration::from_millis(300))
            .expect("a deadline a moment out"),
        bound: DeadlineBound::RequestedTtl,
    };
    let mutation = create_request(environment_id);
    let paused = HeldConnections::hold(&controller);
    let create = tokio::spawn({
        let controller = Arc::clone(&controller);
        let actor_id = actor_id.clone();
        async move {
            controller
                .session_create(
                    &actor_id,
                    &mutation,
                    carried(&controller, connection_id, accepted),
                )
                .await
                .into_answer_for_test()
        }
    });
    tokio::time::sleep(Duration::from_millis(600)).await;
    paused.release().await;
    create
        .await
        .expect("the create finishes")
        .expect_err("a create whose deadline has passed starts nothing");
    assert!(asked.lock().expect("the record is not poisoned").is_empty());
    assert!(
        worker_dirs(&temp).is_empty(),
        "the directory goes with the reservation: {:?}",
        worker_dirs(&temp)
    );
}

/// The sweep keeps what a reservation still claims and removes what nothing does.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_sweep_removes_only_the_directories_no_session_claims() {
    let (temp, controller, _asked) = daemon().await;
    let environment = temp.environment();
    // One directory belonging to a reservation that is still unresolved, and one belonging to
    // nothing at all.
    let reserved = {
        let mut registry = controller.registry.lock().await;
        registry
            .reserve(
                &kr_protocol::ids::ActorId::new("local:test").expect("a principal"),
                kr_ipc::new_uuid(),
                kr_protocol::scalars::Digest256::from_bytes([7; 32]),
                &[0xa0],
                kr_ipc::now_ms(),
            )
            .expect("reserves")
            .reservation
            .session_id
    };
    let stray = kr_protocol::ids::SessionId::new(kr_ipc::new_uuid());
    for session_id in [reserved, stray] {
        kr_ipc::paths::create_private_tree(
            environment.state_root(),
            &environment.worker_dir(session_id),
        )
        .expect("makes the directory");
    }

    controller
        .sweep_worker_dirs()
        .await
        .expect("the sweep runs");
    assert_eq!(
        worker_dirs(&temp),
        vec![reserved.to_string()],
        "a reservation nothing has settled keeps its directory; a session nobody knows does not"
    );
}

/// Every path a launch carries is one the worker can use from a directory of its own.
///
/// The worker is started somewhere this daemon chose, so a name this daemon was given
/// relatively would be looked for beneath that instead. This one is told to launch a relative
/// name on purpose.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_launch_carries_paths_the_worker_can_use_from_its_own_directory() {
    let temp = kr_ipc::testing::TempHost::create();
    let (controller, asked) =
        daemon_running(&temp, std::path::PathBuf::from("kr-worker-relative"), None).await;
    let environment_id = temp.environment_id();
    let (connection_id, actor_id) = admitted(&controller).await;
    let accepted = AcceptedDeadline {
        deadline: controller
            .clock
            .now()
            .checked_add(Duration::from_secs(30))
            .expect("a deadline half a minute out"),
        bound: DeadlineBound::RequestedTtl,
    };
    controller
        .session_create(
            &actor_id,
            &create_request(environment_id),
            carried(&controller, connection_id, accepted),
        )
        .await
        .into_answer_for_test()
        .expect_err("this supervisor starts nothing");

    let asked = asked.lock().expect("the record is not poisoned");
    let launch = asked.first().expect("the supervisor was asked to launch");
    for (what, path) in [
        ("the executable", &launch.program),
        ("the runtime root", &launch.runtime_directory),
        ("the state root", &launch.state_directory),
        ("the jobs directory", &launch.jobs_directory),
        ("the working directory", &launch.working_directory),
    ] {
        assert!(
            path.is_absolute(),
            "{what} is a path the worker can use from anywhere: {}",
            path.display()
        );
    }
    // The rendezvous endpoint is a socket path on Unix and a pipe name on Windows. What the
    // launch carries is whatever names the endpoint this daemon bound, unchanged.
    assert_eq!(
        launch.rendezvous,
        controller
            .paths
            .rendezvous_endpoint()
            .expect("an endpoint")
            .as_path(),
        "the launch names the endpoint this daemon bound"
    );
    #[cfg(unix)]
    assert!(
        launch.rendezvous.is_absolute(),
        "and where that is a path, it is one the worker can use from anywhere: {}",
        launch.rendezvous.display()
    );
    assert_eq!(
        launch.program,
        std::env::current_dir()
            .expect("this process has a directory")
            .join("kr-worker-relative"),
        "the relative name is resolved where the daemon was started, not where the worker runs"
    );
}

/// The check a service makes again from inside work that has already begun.
///
/// A project mutation reaches its service through a blocking task, and a clone or a
/// materialisation takes long enough that authority can go while it waits. The service asks
/// again before it acts, from memory, so the answer costs nothing and can be asked from a
/// blocking thread. What this covers is the two revocations a host performs: one that
/// withdraws every registration, and one that withdraws a device's and stamps the rest with
/// the revision it advanced to. It does not stage a queued effect; what it establishes is that
/// the check itself answers each of those correctly, and where it is called is read from
/// `project_mutation` and `ProjectModule::write`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_admission_a_service_checks_again_answers_both_revocations() {
    let (_temp, controller, _asked) = daemon().await;
    let (connection_id, _actor_id) = admitted(&controller).await;
    let admitted_revision = controller
        .admitted_revision(connection_id)
        .expect("the connection is registered");
    let live = crate::authority::AdmittedMutation {
        connection_id,
        admitted_revision,
        deadline: Some(
            controller
                .clock
                .now()
                .checked_add(Duration::from_secs(60))
                .expect("a deadline"),
        ),
    };
    controller
        .check_registration(&live)
        .expect("a live admission stands");

    // A deadline that has passed refuses a first admission, and says so as freshness rather
    // than as authority: the two are answered differently by the caller.
    let spent = crate::authority::AdmittedMutation {
        deadline: Some(controller.clock.now()),
        ..live
    };
    assert!(matches!(
        controller.check_registration(&spent),
        Err(ControllerError::WindowExpired { .. })
    ));

    // A revocation takes the registration, and the check then refuses whatever was waiting.
    controller
        .revoke_authority()
        .await
        .expect("the revocation completes");
    assert!(matches!(
        controller.check_registration(&live),
        Err(ControllerError::PermissionDenied { .. })
    ));

    // A revocation that withdraws one device leaves every other connection registered and
    // stamps it with the revision it advanced to, which is what `Network::revoke_device`
    // does. A mutation admitted before that point then finds its registration standing under a
    // later revision than the one it carries, and that is the authority it was admitted under
    // having been replaced.
    let (surviving, _actor_id) = admitted(&controller).await;
    let carried_before = crate::authority::AdmittedMutation {
        connection_id: surviving,
        admitted_revision: controller
            .admitted_revision(surviving)
            .expect("the connection is registered"),
        ..live
    };
    controller
        .check_registration(&carried_before)
        .expect("nothing has been revoked yet");
    {
        let mut registry = controller.registry.lock().await;
        registry
            .advance_authority_revision()
            .expect("the revision advances");
        let revision = registry
            .authority_revision()
            .expect("the revision in force");
        controller.copies.raise_revision(revision);
        let mut admitted = controller.admitted_write();
        for connection in admitted.values_mut() {
            connection.admitted_revision = revision;
        }
    }
    assert!(
        matches!(
            controller.check_registration(&carried_before),
            Err(ControllerError::PermissionDenied { .. })
        ),
        "a mutation admitted before the revocation is refused although its connection stands"
    );

    // And the connection's own next mutation, admitted at the revision now in force, is not.
    let carried_after = crate::authority::AdmittedMutation {
        admitted_revision: controller
            .admitted_revision(surviving)
            .expect("the connection is registered"),
        ..carried_before
    };
    controller
        .check_registration(&carried_after)
        .expect("one device's revocation is not everybody's reconnection");
}

/// A live admission, as a connection this daemon registered carries it.
fn live_admission(
    controller: &Controller,
    connection_id: ConnectionId,
) -> crate::authority::AdmittedMutation {
    crate::authority::AdmittedMutation {
        connection_id,
        admitted_revision: controller
            .admitted_revision(connection_id)
            .expect("the connection is registered"),
        deadline: Some(
            controller
                .clock
                .now()
                .checked_add(Duration::from_secs(60))
                .expect("a deadline"),
        ),
    }
}

/// A withdrawal whose fence could not be raised did not advance the revision, so every
/// registration still stands under the revision it carries. The check a service asks again
/// from inside its work refuses while that fence is owed, and so does the admission every
/// service is handed; once the fence is no longer owed, the same admission stands again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_admission_a_service_checks_again_refuses_while_a_fence_is_owed() {
    let (_temp, controller, _asked) = daemon().await;
    let (connection_id, _actor_id) = admitted(&controller).await;
    let live = live_admission(&controller, connection_id);
    controller
        .check_registration(&live)
        .expect("a live admission stands");

    controller.hold_fence(true);
    let refused = controller
        .check_registration(&live)
        .expect_err("a fence this host owes stops it");
    assert!(
        matches!(refused, ControllerError::PermissionDenied { .. }),
        "{refused:?}"
    );
    assert!(
        refused.to_string().contains("could not be raised"),
        "{refused}"
    );
    let asked = controller.admission_in_service(live);
    assert_eq!(
        asked().expect_err("the admission a service is handed").code,
        ErrorCode::PermissionDenied
    );

    controller.hold_fence(false);
    controller
        .check_registration(&live)
        .expect("the admission stands again once the fence is no longer owed");
    asked().expect("and so does the one a service holds");
}

/// A project mutation that passed the daemon's first check does not act while a fence this
/// host owes stops dispatch. The project service asks the admission it is handed from inside
/// its own work, after looking for a retained record and before it acts, and the repository
/// the mutation asked for is never made.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_project_mutation_does_not_act_while_a_fence_is_owed() {
    let (temp, controller, _asked) = daemon().await;
    let (connection_id, actor_id) = admitted(&controller).await;
    let carried = live_admission(&controller, connection_id);
    let parent = temp.root().join("projects");
    std::fs::create_dir_all(&parent).expect("a directory for the repository");
    let params = kr_protocol::project::ProjectInitParams {
        destination: kr_protocol::project::DestinationRequest {
            environment_id: temp.environment_id(),
            parent: kr_protocol::project::DestinationParent::Host {
                path: parent.display().to_string(),
            },
            name: "fenced".to_owned(),
        },
        label: "fenced".to_owned(),
        initial_branch: Nullable::null(),
    };
    let mutation = MutationRequest {
        request_id: RequestId::new(1),
        method: Method::ProjectInit.into(),
        method_version: MethodVersion::V1,
        action_id: ActionId::new(kr_ipc::new_uuid()),
        grant_id: Nullable::null(),
        target: ActionTarget::environment(temp.environment_id()),
        expected: ParamsValue::empty(),
        action_window_id: ActionWindowId::new("local:test").expect("a window"),
        requested_ttl_ms: DurationMs::new(30_000),
        params: ParamsValue::from_typed(&params).expect("encodes"),
    };

    // The daemon's first answer was given; the withdrawal's fence fails after it.
    controller.hold_fence(true);
    let refused = controller
        .project
        .write(
            &actor_id,
            &mutation,
            Method::ProjectInit,
            controller.admission_in_service(carried),
            controller.retained_in_service(carried),
            None,
        )
        .await
        .into_answer_for_test()
        .expect_err("the project service's own check refuses it");
    assert_eq!(refused.code, ErrorCode::PermissionDenied, "{refused:?}");
    assert!(
        refused.message.contains("could not be raised"),
        "{refused:?}"
    );
    assert!(!parent.join("fenced").exists(), "no repository was made");
}

/// A standing voice grant as the coordinator plans one: for a device of its own, over one
/// session, permitting status.
fn voice_plan(controller: &Controller) -> kr_voice::VoiceGrantPlan {
    kr_voice::VoiceGrantPlan {
        parent_grant_id: None,
        issuer_device_id: controller.sharing.host_device_id(),
        recipient_device_id: kr_protocol::ids::DeviceId::new(kr_ipc::new_uuid()),
        environment_id: controller.paths.environment_id(),
        session_selector: kr_protocol::grant::SessionSelector::These {
            session_ids: [kr_protocol::ids::SessionId::new(kr_ipc::new_uuid())]
                .into_iter()
                .collect(),
        },
        actions: [kr_protocol::voice::VoiceAction::Status]
            .into_iter()
            .collect(),
        rights: [
            kr_protocol::rights::ActionRight::VoiceUse,
            kr_protocol::rights::ActionRight::SessionView,
        ]
        .into_iter()
        .collect(),
        history: kr_protocol::grant::HistoryScope {
            lower_bound_ms: Nullable::null(),
            include_live_screen: true,
            named_questions: kr_protocol::scalars::CanonicalSet::from_iter([]),
            named_approvals: kr_protocol::scalars::CanonicalSet::from_iter([]),
        },
        expiry: kr_protocol::grant::GrantExpiry::Never,
        authority_revision: controller.policy().authority_revision(),
    }
}

/// A voice grant replaced through the seam is one change in the store. A cascade that finds
/// authority a worker may hold work under, a grant delegated from the voice grant that is not a
/// voice grant itself, owes a fence, and the fence is published once the change has committed and
/// not before: a replacement the store refuses leaves the standing grant, what was delegated from
/// it and the debts of this host as they were.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_voice_grant_replaced_through_the_seam_publishes_the_fence_it_owes_once_it_has_committed()
{
    use kr_voice::seams::VoiceAuthority as _;

    let (_temp, controller, _asked) = daemon().await;
    let (connection_id, _actor_id) = admitted(&controller).await;
    let authority = crate::voice::GrantAuthority::new(
        Arc::clone(&controller.sharing),
        Arc::clone(&controller.devices),
        controller.sharing.host_device_id(),
        Arc::downgrade(&controller),
    );
    let standing = voice_plan(&controller);
    let admission =
        |carried| super::voice_actions::VoiceAdmission::new(Arc::clone(&controller), carried);
    let written = authority
        .issue(
            &standing,
            &admission(live_admission(&controller, connection_id)),
        )
        .expect("a standing voice grant");
    // A grant delegated from it that is not a voice grant: withdrawing it owes a fence.
    let delegated = kr_protocol::grant::Grant {
        grant_id: kr_protocol::ids::GrantId::new(kr_ipc::new_uuid()),
        parent_grant_id: Nullable::some(written.grant_id),
        actions: [kr_protocol::rights::ActionRight::SessionView]
            .into_iter()
            .collect(),
        ..written.clone()
    };
    controller
        .sharing
        .grants()
        .issue(
            &crate::grants::GrantRecord {
                grant: delegated.clone(),
                session_id: None,
                issued_at_ms: 1,
                activated_at_ms: Some(1),
                revoked_at_ms: None,
                revoked_by_parent: None,
            },
            || Ok(()),
        )
        .expect("a delegated grant");
    // What this host owes, held or already taken up by the debt pass, which a published debt wakes:
    // the debts in memory and the rows on disk.
    let owed = |controller: &Controller| {
        let held = controller.debts();
        held.published.len()
            + held.retiring.len()
            + controller
                .sharing
                .grants()
                .fence_owed()
                .expect("the debts read")
                .len()
    };
    assert_eq!(owed(&controller), 0);
    let revision_before = controller.leases.authority_revision();

    // Under an admission that lapsed at the store, nothing changes and nothing is owed.
    let refused = authority
        .replace(
            written.grant_id,
            &voice_plan(&controller),
            5,
            &admission(crate::authority::AdmittedMutation {
                admitted_revision: kr_protocol::ids::AuthorityRevision::new(u64::MAX),
                ..live_admission(&controller, connection_id)
            }),
        )
        .expect_err("a revision this host has not reached does not stand");
    assert_eq!(
        refused.code(),
        kr_protocol::error::ErrorCode::PermissionDenied
    );
    let held = |id| {
        controller
            .sharing
            .grants()
            .record(id)
            .expect("the store answers")
            .expect("held")
    };
    assert!(held(written.grant_id).revoked_at_ms.is_none());
    assert!(held(delegated.grant_id).revoked_at_ms.is_none());
    assert_eq!(
        owed(&controller),
        0,
        "no fence is owed for a change that did not happen"
    );
    assert_eq!(
        controller.leases.authority_revision(),
        revision_before,
        "and no barrier advanced the revision for it"
    );

    // Under an admission that stands, the replacement commits and the fence is published.
    let replacement = authority
        .replace(
            written.grant_id,
            &voice_plan(&controller),
            6,
            &admission(live_admission(&controller, connection_id)),
        )
        .expect("the replacement is written");
    assert!(held(written.grant_id).revoked_at_ms.is_some());
    assert!(held(delegated.grant_id).revoked_at_ms.is_some());
    assert!(held(replacement.grant.grant_id).revoked_at_ms.is_none());
    // The fence the delegated grant's withdrawal owes is published once the change has committed,
    // which wakes the debt pass: its barrier advances the revision, and that is what is waited for,
    // by condition, because the pass may already have taken the debt up.
    super::a_floor_owed_its_record::until(
        "the barrier for the delegated grant's withdrawal advanced the revision",
        async || controller.leases.authority_revision() > revision_before,
    )
    .await;
}

/// The voice service's grant seam writes and withdraws only under the admission every service
/// asks from inside its work. While a fence is owed it writes no voice grant and withdraws
/// none, and what the caller is told is the fence's own refusal; once the fence is no longer
/// owed, the same admission writes. A registration this host withdrew after the admission stops
/// the write as well, which a deadline alone would not.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_voice_grant_seam_writes_only_under_the_admission_every_service_asks() {
    use kr_voice::seams::VoiceAuthority as _;

    let (_temp, controller, _asked) = daemon().await;
    let (connection_id, _actor_id) = admitted(&controller).await;
    let authority = crate::voice::GrantAuthority::new(
        Arc::clone(&controller.sharing),
        Arc::clone(&controller.devices),
        controller.sharing.host_device_id(),
        Arc::downgrade(&controller),
    );
    let plan = voice_plan(&controller);
    let held = |device_id| {
        controller
            .sharing
            .grants()
            .records_for_device(device_id)
            .expect("the store answers")
    };
    let admission =
        |carried| super::voice_actions::VoiceAdmission::new(Arc::clone(&controller), carried);

    // A fence owed after the admission: nothing is written, and the refusal the seam answers with
    // is the fence's own, under its own code.
    let fenced = admission(live_admission(&controller, connection_id));
    controller.hold_fence(true);
    let refused = authority
        .issue(&plan, &fenced)
        .expect_err("the fence stops the write");
    assert_eq!(refused.code(), ErrorCode::PermissionDenied, "{refused}");
    assert!(
        refused.to_string().contains("could not be raised"),
        "{refused}"
    );
    assert!(
        held(plan.recipient_device_id).is_empty(),
        "no voice grant was written"
    );

    // The same admission once the fence is no longer owed.
    controller.hold_fence(false);
    let written = authority
        .issue(
            &plan,
            &admission(live_admission(&controller, connection_id)),
        )
        .expect("the admission stands again once the fence is no longer owed");

    // A withdrawal under a fence owed is refused inside the store's own transaction, and the
    // grant stays as it was.
    controller.hold_fence(true);
    let withdrawing = admission(live_admission(&controller, connection_id));
    let told = authority
        .revoke(written.grant_id, 5, &withdrawing)
        .expect_err("the fence stops the withdrawal");
    assert!(told.to_string().contains("could not be raised"), "{told}");
    assert!(
        held(plan.recipient_device_id)
            .iter()
            .all(|record| record.revoked_at_ms.is_none()),
        "nothing was withdrawn"
    );
    controller.hold_fence(false);

    // A registration withdrawn after the admission: the deadline still has time on it, and the
    // write is refused all the same.
    let carried = live_admission(&controller, connection_id);
    controller.deregister(connection_id);
    let deregistered = admission(carried);
    let other = voice_plan(&controller);
    let told = authority
        .issue(&other, &deregistered)
        .expect_err("a withdrawn registration stops the write");
    assert_eq!(told.code(), ErrorCode::PermissionDenied, "{told}");
    assert_eq!(
        told.to_protocol_error().message,
        crate::authority::AdmissionLapse::Deregistered.to_string()
    );
    assert!(
        held(other.recipient_device_id).is_empty(),
        "no voice grant was written"
    );
}

/// A voice grant's withdrawal owes no fence while no close forwarded under it can still run at a
/// worker. Withdrawing one through the seam, as stopping a call or replacing a standing grant does,
/// writes no debt, publishes none and advances no revision. The control: a grant delegated from a
/// voice grant that is not one itself is withdrawn with it, and the debt it owes is published the
/// moment the store commits and retired by one barrier. A close that is outstanding is the other
/// case, which `a_stop_while_a_close_is_on_its_way_makes_the_worker_refuse_it` proves.
///
/// On one thread, so the spawned barrier cannot run before the publication is checked.
#[tokio::test]
async fn a_voice_grants_withdrawal_through_the_seam_fences_nothing() {
    use kr_voice::seams::VoiceAuthority as _;

    let (_temp, controller, _asked) = daemon().await;
    let (connection_id, _actor_id) = admitted(&controller).await;
    let authority = crate::voice::GrantAuthority::new(
        Arc::clone(&controller.sharing),
        Arc::clone(&controller.devices),
        controller.sharing.host_device_id(),
        Arc::downgrade(&controller),
    );
    let admission =
        |carried| super::voice_actions::VoiceAdmission::new(Arc::clone(&controller), carried);
    let revision = || {
        let controller = Arc::clone(&controller);
        async move {
            controller
                .registry
                .lock()
                .await
                .authority_revision()
                .expect("readable")
                .get()
        }
    };
    let before = revision().await;

    let plan = voice_plan(&controller);
    let voice = authority
        .issue(
            &plan,
            &admission(live_admission(&controller, connection_id)),
        )
        .expect("a voice grant");
    authority
        .revoke(
            voice.grant_id,
            5,
            &admission(live_admission(&controller, connection_id)),
        )
        .expect("withdrawn");
    assert!(
        controller
            .sharing
            .grants()
            .fence_owed()
            .expect("readable")
            .is_empty(),
        "a voice grant's withdrawal writes no debt"
    );
    assert!(
        controller.debts().published.is_empty(),
        "and publishes none"
    );
    controller.check_fence().expect("so nothing is refused");
    assert_eq!(revision().await, before, "and no barrier advances");

    // The control: a standing voice grant that may share, and a grant delegated from it that
    // carries no voice right.
    let mut sharing_plan = voice_plan(&controller);
    sharing_plan
        .rights
        .insert(kr_protocol::rights::ActionRight::SessionShare);
    let voice = authority
        .issue(
            &sharing_plan,
            &admission(live_admission(&controller, connection_id)),
        )
        .expect("a voice grant that may share");
    let delegated = kr_protocol::grant::Grant {
        grant_id: kr_protocol::ids::GrantId::new(kr_ipc::new_uuid()),
        parent_grant_id: Nullable::some(voice.grant_id),
        issuer_device_id: voice.recipient_device_id,
        recipient_device_id: kr_protocol::ids::DeviceId::new(kr_ipc::new_uuid()),
        actions: [kr_protocol::rights::ActionRight::SessionView]
            .into_iter()
            .collect(),
        ..voice.clone()
    };
    controller
        .sharing
        .grants()
        .issue(
            &crate::grants::GrantRecord {
                grant: delegated,
                session_id: None,
                issued_at_ms: 1,
                activated_at_ms: Some(1),
                revoked_at_ms: None,
                revoked_by_parent: None,
            },
            || Ok(()),
        )
        .expect("a delegated grant");
    let withdrawn = authority
        .revoke(
            voice.grant_id,
            6,
            &admission(live_admission(&controller, connection_id)),
        )
        .expect("withdrawn with what was delegated from it");
    let owed = controller.sharing.grants().fence_owed().expect("readable");
    assert_eq!(owed.len(), 1, "the delegated grant owes one debt");
    assert!(
        controller.debts().published.contains_key(&owed[0]),
        "published the moment the store committed"
    );
    controller
        .check_fence()
        .expect_err("every admission is refused until its barrier");
    withdrawn
        .fence
        .expect("the withdrawal hands back the wait for its barrier")
        .await
        .expect("the barrier is raised");
    assert_eq!(revision().await, before + 1, "one barrier retires it");
    assert!(
        controller
            .sharing
            .grants()
            .fence_owed()
            .expect("readable")
            .is_empty()
    );
    controller.check_fence().expect("and nothing is refused");
}

/// The voice admission, asked through a probe that first records whether the grant store held
/// its write lock at that moment.
///
/// A second connection to the store's database tries to take the write lock without waiting.
/// It is refused only while another writer holds that lock, and the only writer here is the
/// store itself.
#[derive(Debug)]
struct AskedUnderTheStoreLock {
    admission: super::voice_actions::VoiceAdmission,
    database: std::path::PathBuf,
    held: Mutex<Vec<bool>>,
}

impl kr_voice::Admission for AskedUnderTheStoreLock {
    fn still_admitted(&self) -> Result<(), kr_protocol::error::ProtocolError> {
        let other = rusqlite::Connection::open(&self.database).expect("opens the store's database");
        other
            .busy_timeout(Duration::ZERO)
            .expect("asks without waiting");
        let held = match other.execute_batch("BEGIN IMMEDIATE") {
            Ok(()) => {
                other
                    .execute_batch("ROLLBACK")
                    .expect("gives the lock back");
                false
            }
            Err(rusqlite::Error::SqliteFailure(error, _))
                if error.code == rusqlite::ErrorCode::DatabaseBusy =>
            {
                true
            }
            Err(error) => panic!("the probe could not ask the store: {error}"),
        };
        self.held.lock().expect("the record").push(held);
        self.admission.still_admitted()
    }
}

/// The voice grant seam asks its admission while the grant store holds its write lock: inside
/// the transaction that writes, after the wait for that lock and before the record changes. A
/// fence that becomes owed while a write waits for the lock is therefore what the admission
/// sees. Asked before the store, as the seam once asked for an issue, the probe finds the lock
/// free.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_voice_grant_seam_asks_its_admission_while_the_store_holds_its_write_lock() {
    use kr_voice::seams::VoiceAuthority as _;

    let (_temp, controller, _asked) = daemon().await;
    let (connection_id, _actor_id) = admitted(&controller).await;
    let authority = crate::voice::GrantAuthority::new(
        Arc::clone(&controller.sharing),
        Arc::clone(&controller.devices),
        controller.sharing.host_device_id(),
        Arc::downgrade(&controller),
    );
    let probe = |carried| AskedUnderTheStoreLock {
        admission: super::voice_actions::VoiceAdmission::new(Arc::clone(&controller), carried),
        database: controller.paths.registry_database(),
        held: Mutex::new(Vec::new()),
    };
    let asked = |probe: &AskedUnderTheStoreLock| probe.held.lock().expect("the record").clone();

    // An admission that stands: asked once, under the lock, and the grant is written.
    let standing = probe(live_admission(&controller, connection_id));
    let plan = voice_plan(&controller);
    let written = authority
        .issue(&plan, &standing)
        .expect("a standing admission writes");
    assert_eq!(asked(&standing), vec![true], "an issue asks under the lock");

    // A withdrawal is asked the same way.
    let withdrawing = probe(live_admission(&controller, connection_id));
    authority
        .revoke(written.grant_id, 5, &withdrawing)
        .expect("a standing admission withdraws");
    assert_eq!(
        asked(&withdrawing),
        vec![true],
        "a revocation asks under the lock"
    );

    // A fence owed: asked under the lock all the same, refused with the fence's own refusal,
    // and nothing written.
    controller.hold_fence(true);
    let fenced = probe(live_admission(&controller, connection_id));
    let other = voice_plan(&controller);
    let told = authority
        .issue(&other, &fenced)
        .expect_err("the fence stops the write");
    assert_eq!(asked(&fenced), vec![true]);
    assert!(told.to_string().contains("could not be raised"), "{told}");
    assert!(
        controller
            .sharing
            .grants()
            .records_for_device(other.recipient_device_id)
            .expect("the store answers")
            .is_empty(),
        "no voice grant was written"
    );
    controller.hold_fence(false);
}

/// A mutation forwarded to a worker is asked the admission it arrived under at the last point
/// before it is forwarded, after the lease: a fence this host owes stops it, and so does a
/// registration withdrawn after the admission. The envelope is a local one, which needs no
/// worker lease, so nothing but the admission can refuse it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_forward_to_a_worker_asks_the_admission_it_arrived_under() {
    let (_temp, controller, _asked) = daemon().await;
    let (connection_id, actor_id) = admitted(&controller).await;
    let envelope = kr_protocol::actor::ActorEnvelope {
        actor_id,
        ingress: kr_protocol::actor::ActorIngress::LocalIpc,
        device_id: Nullable::null(),
        grant_id: Nullable::null(),
        grant_revision: Nullable::some(
            controller
                .admitted_revision(connection_id)
                .expect("the connection is registered"),
        ),
        controller_generation: controller.generation,
        connection_id,
    };
    let accepted = AcceptedDeadline {
        deadline: controller
            .clock
            .now()
            .checked_add(Duration::from_secs(60))
            .expect("a deadline"),
        bound: DeadlineBound::RequestedTtl,
    };
    let session_id = kr_protocol::ids::SessionId::new(kr_ipc::new_uuid());
    controller
        .forwarded_deadline(session_id, &envelope, accepted)
        .await
        .expect("a standing admission is forwarded");

    controller.hold_fence(true);
    let refused = controller
        .forwarded_deadline(session_id, &envelope, accepted)
        .await
        .expect_err("a fence this host owes stops the forward");
    assert!(
        matches!(refused, ControllerError::PermissionDenied { .. }),
        "{refused:?}"
    );
    assert!(
        refused.to_string().contains("could not be raised"),
        "{refused}"
    );
    controller.hold_fence(false);

    controller.deregister(connection_id);
    let refused = controller
        .forwarded_deadline(session_id, &envelope, accepted)
        .await
        .expect_err("a withdrawn registration stops the forward");
    assert_eq!(
        refused.to_string(),
        crate::authority::AdmissionLapse::Deregistered.to_string()
    );
}

/// An installation is checked at its marker against the revision its connection was admitted
/// at when the daemon accepted it, not one read after the wait. A revocation of another device
/// stamps every surviving registration with the revision it advanced to; a change admitted
/// before that is refused at its marker, and nothing is written.
#[cfg(not(windows))]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_installation_admitted_before_a_revocation_is_refused_at_its_marker() {
    use kr_protocol::envelope::{ControlFrame, Outcome, Response};

    let (temp, controller, _asked) = daemon().await;
    let (connection_id, actor_id) = admitted(&controller).await;
    let admitted_at = controller
        .admitted_revision(connection_id)
        .expect("the connection is registered");
    // Another device's revocation, landing while the installation waited.
    {
        let mut registry = controller.registry.lock().await;
        registry
            .advance_authority_revision()
            .expect("the revision advances");
        let revision = registry
            .authority_revision()
            .expect("the revision in force");
        controller.copies.raise_revision(revision);
        let mut registrations = controller.admitted_write();
        for connection in registrations.values_mut() {
            connection.admitted_revision = revision;
        }
    }
    let project = tempfile::TempDir::new().expect("a project directory on the internal disk");
    let params = kr_protocol::skill::AgentToolsParams {
        agent: kr_protocol::skill::AgentTarget::Codex,
        scope: kr_protocol::skill::InstallScope::Project,
        project_dir: Nullable::some(project.path().display().to_string()),
    };
    let mutation = MutationRequest {
        request_id: RequestId::new(1),
        method: Method::AgentToolsInstall.into(),
        method_version: MethodVersion::V1,
        action_id: ActionId::new(kr_ipc::new_uuid()),
        grant_id: Nullable::null(),
        target: ActionTarget::environment(temp.environment_id()),
        expected: ParamsValue::empty(),
        action_window_id: ActionWindowId::new("local:test").expect("a window"),
        requested_ttl_ms: DurationMs::new(30_000),
        params: ParamsValue::from_typed(&params).expect("encodes"),
    };
    let accepted = AcceptedDeadline {
        deadline: controller
            .clock
            .now()
            .checked_add(Duration::from_secs(60))
            .expect("a deadline"),
        bound: DeadlineBound::RequestedTtl,
    };

    let answered = controller
        .write_method(
            &actor_id,
            &mutation,
            Method::AgentToolsInstall,
            connection_id,
            None,
            Some(accepted),
            Some(admitted_at),
        )
        .await
        .into_answer_for_test();

    let ControlFrame::Response(Response {
        outcome: Outcome::Error(refused),
        ..
    }) = answered
    else {
        panic!("the installation is refused: {answered:?}");
    };
    assert_eq!(refused.code, ErrorCode::PermissionDenied, "{refused:?}");
    assert_eq!(
        refused.message,
        crate::authority::AdmissionLapse::Revoked.to_string()
    );
    assert!(
        std::fs::read_dir(project.path())
            .expect("reads the project directory")
            .next()
            .is_none(),
        "nothing was written into the project"
    );
    let actions = temp.environment().state_dir().join("agent-tools/actions");
    assert!(
        !actions.exists()
            || std::fs::read_dir(&actions)
                .expect("reads the directory")
                .next()
                .is_none(),
        "no dispatch marker was written"
    );
}

/// KR-REQ-07.25, KR-REQ-07.26: whose environment a session is started with is decided by the door
/// the create came through, the kind a local client declared and what the session is for. It is
/// never decided by whether the request carries variables.
#[test]
fn the_origin_of_a_sessions_environment_is_the_door_and_what_the_session_is_for() {
    use super::admission::Door;
    use super::create::decide_origin;
    use kr_protocol::local::LocalClientKind;
    use kr_protocol::worker::EnvironmentOrigin;

    let environment_id =
        kr_protocol::ids::EnvironmentId::new(kr_protocol::scalars::Uuid::from_bytes([3; 16]));
    let create = |presentation: Presentation| SessionCreateParams {
        presentation,
        ..create_params(environment_id)
    };
    let origin =
        |door: Door, presentation: Presentation| decide_origin(door, &create(presentation));
    // The command line's own environment is for the sessions its person is shown.
    for presentation in [Presentation::Attach, Presentation::Terminal] {
        assert_eq!(
            origin(Door::Local(LocalClientKind::Cli), presentation).expect("decided"),
            EnvironmentOrigin::CreatorSnapshot,
            "{presentation:?}"
        );
    }
    // Every other source takes the host's: an app, a session nobody sees, a paired device.
    for presentation in [
        Presentation::Attach,
        Presentation::Terminal,
        Presentation::Invisible,
    ] {
        assert_eq!(
            origin(Door::Local(LocalClientKind::App), presentation).expect("decided"),
            EnvironmentOrigin::HostContext,
            "{presentation:?}"
        );
        assert_eq!(
            origin(Door::Network, presentation).expect("decided"),
            EnvironmentOrigin::HostContext,
            "{presentation:?}"
        );
    }
    assert_eq!(
        origin(Door::Local(LocalClientKind::Cli), Presentation::Invisible).expect("decided"),
        EnvironmentOrigin::HostContext
    );
    // A connection that declared itself the control daemon or a worker is no source at all.
    for kind in [LocalClientKind::Controller, LocalClientKind::Worker] {
        let refusal = origin(Door::Local(kind), Presentation::Terminal).expect_err("refused");
        assert_eq!(refusal.code(), ErrorCode::PermissionDenied, "{kind:?}");
    }
}

/// KR-REQ-07.26: a paired device's own environment is never the session's, so a create that comes
/// through the network door with variables is refused before anything is reserved, and one that
/// carries none is read as the host's own.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_create_a_paired_device_makes_with_variables_of_its_own_is_refused() {
    let (temp, controller, asked) = daemon().await;
    let environment_id = temp.environment_id();
    let connection_id = ConnectionId::new(kr_ipc::new_uuid());
    let actor_id = kr_protocol::ids::ActorId::new("device:test").expect("a principal");
    let revision = controller.leases.authority_revision();
    controller.admitted_write().insert(
        connection_id,
        super::AdmittedConnection::new(actor_id.clone(), revision),
    );
    let accepted = AcceptedDeadline {
        deadline: controller
            .clock
            .now()
            .checked_add(Duration::from_secs(30))
            .expect("a deadline half a minute out"),
        bound: DeadlineBound::RequestedTtl,
    };

    let mut carrying = create_request(environment_id);
    carrying.params = ParamsValue::from_typed(&SessionCreateParams {
        environment_snapshot: vec![kr_protocol::session::EnvironmentVariable {
            name: "PATH".to_owned(),
            value: "/a/phones/own".to_owned(),
        }],
        ..create_params(environment_id)
    })
    .expect("encodes");
    let error = controller
        .session_create(
            &actor_id,
            &carrying,
            carried(&controller, connection_id, accepted),
        )
        .await
        .into_answer_for_test()
        .expect_err("a device's variables are refused");
    assert_eq!(error.code(), ErrorCode::InvalidArgument, "{error}");
    assert!(!error.to_string().contains("/a/phones/own"), "{error}");
    assert!(asked.lock().expect("the record is not poisoned").is_empty());
    assert_eq!(
        controller
            .registry
            .lock()
            .await
            .occupancy()
            .expect("counts"),
        0,
        "nothing is reserved for a create that was refused"
    );

    // The control: the same create with none is served as far as this supervisor goes.
    let outcome = controller
        .session_create(
            &actor_id,
            &create_request(environment_id),
            carried(&controller, connection_id, accepted),
        )
        .await
        .into_answer_for_test();
    assert!(outcome.is_err(), "this supervisor starts nothing");
    assert_eq!(
        asked.lock().expect("the record is not poisoned").len(),
        1,
        "a create with no variables reaches the launch"
    );
}

/// What of a daemon's own environment a session started with the host's takes: the person's path,
/// their locale and who they are, and nothing else a daemon started from a terminal holds.
#[test]
fn a_session_started_with_the_hosts_environment_takes_an_allowlist_of_the_daemons_own() {
    let taken = super::create::host_context_variables(
        [
            ("PATH", "/usr/bin"),
            ("HOME", "/home/a"),
            ("USER", "a"),
            ("LOGNAME", "a"),
            ("LANG", "en_ZA.UTF-8"),
            ("LC_ALL", "C"),
            ("LC_CTYPE", "UTF-8"),
            ("TZ", "UTC"),
            ("TMPDIR", "/tmp/a"),
            ("OPENAI_API_KEY", "sk-secret"),
            ("SSH_AUTH_SOCK", "/tmp/agent"),
            ("ITERM_SESSION_ID", "w0t0"),
            ("DISPLAY", ":0"),
            ("KR_SESSION", "x"),
            ("LCX", "not the locale's"),
            ("path", "/lower/case/is/another/name"),
        ]
        .into_iter()
        .map(|(name, value)| (name.to_owned(), value.to_owned())),
    );
    let names: Vec<&str> = taken
        .iter()
        .map(|variable| variable.name.as_str())
        .collect();
    if cfg!(windows) {
        // Names are the platform's own, kept in capitals: there is no other PATH than the one.
        assert!(names.contains(&"PATH"), "{names:?}");
    } else {
        assert_eq!(
            names,
            [
                "HOME", "LANG", "LC_ALL", "LC_CTYPE", "LOGNAME", "PATH", "TMPDIR", "TZ", "USER"
            ]
        );
    }
    assert!(
        !taken
            .iter()
            .any(|variable| variable.value.contains("secret"))
    );
}

/// KR-REQ-07.25: the environment a session started with the host's is given is the daemon's own,
/// allowlisted, with the owner's configured additions over it by name; an addition wins over the
/// daemon's value of the same name, and an edit of the configuration reaches the sessions started
/// after it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_hosts_environment_is_the_daemons_with_the_owners_additions_over_it() {
    let (temp, controller, _asked) = daemon().await;
    // The person's home as this platform names it among what a session takes.
    let home = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    controller.set_host_environment(
        [
            ("PATH", "/usr/bin"),
            (home, "/home/a"),
            ("OPENAI_API_KEY", "sk-planted"),
        ]
        .into_iter()
        .map(|(name, value)| (name.to_owned(), value.to_owned())),
    );
    let names =
        |variables: Vec<kr_protocol::session::EnvironmentVariable>| -> Vec<(String, String)> {
            variables
                .into_iter()
                .map(|variable| (variable.name, variable.value))
                .collect()
        };
    let in_name_order = |mut pairs: Vec<(&str, &str)>| -> Vec<(String, String)> {
        pairs.sort_unstable();
        pairs
            .into_iter()
            .map(|(name, value)| (name.to_owned(), value.to_owned()))
            .collect()
    };
    assert_eq!(
        names(controller.host_context_environment().variables),
        in_name_order(vec![(home, "/home/a"), ("PATH", "/usr/bin")]),
        "with nothing configured it is the allowlisted environment, and no credential"
    );

    let mut document = kr_protocol::hostinfo::configuration::ConfigurationDocument::empty();
    document.preferences.environment_additions = Nullable::some(
        [("EDITOR", "hx"), ("PATH", "/opt/added/bin:/usr/bin")]
            .into_iter()
            .map(|(name, value)| (name.to_owned(), value.to_owned()))
            .collect(),
    );
    kr_ipc::paths::write_owner_only_file(
        &kr_worker::config::document_path(&temp.environment()),
        kr_protocol::hostinfo::configuration::contents(&document).as_bytes(),
    )
    .expect("the configuration document");
    // Accepted the way a person's edit outside the daemon is: when anything asks for it.
    let _ = controller.effective_configuration().await;
    assert_eq!(
        names(controller.host_context_environment().variables),
        in_name_order(vec![
            ("EDITOR", "hx"),
            (home, "/home/a"),
            ("PATH", "/opt/added/bin:/usr/bin")
        ]),
        "an addition is added, and wins over the daemon's value of its name"
    );
}

/// A supervisor that waits inside its start until the test lets it go, as a service manager that
/// is slow to answer does.
#[derive(Debug)]
struct SlowSupervisor {
    entered: std::sync::mpsc::Sender<()>,
    release: Mutex<std::sync::mpsc::Receiver<()>>,
}

impl WorkerSupervisor for SlowSupervisor {
    fn start(&self, _launch: &WorkerLaunch) -> LaunchOutcome {
        self.entered.send(()).expect("the test is waiting");
        // Ends when the test sends or drops its end, so a test that fails does not leave the
        // launch waiting for ever.
        let _ = self
            .release
            .lock()
            .expect("the receiver is not poisoned")
            .recv();
        LaunchOutcome::NotStarted {
            detail: "this test starts no workers".to_owned(),
        }
    }

    fn describe(&self) -> &'static str {
        "a supervisor that waits until the test lets it go"
    }
}

/// KR-REQ-07.58: a create that waits on the service manager to start its worker does not hold a
/// thread the daemon's other tasks run on. With one thread to run on, a task spawned on the
/// daemon's runtime while the start is waiting is still served, because the runtime hands the
/// thread's other tasks to another thread for the wait (`blocking_start`).
///
/// The service manager is asked from the create, and a manager busy starting processes answers in
/// seconds. The daemon's tasks, the rendezvous of the worker it is starting among them, run on the
/// runtime's threads, and a create that held a thread they run on through the wait would hold them
/// all back on a host with few processors. The case fails when the wait holds its thread's other
/// tasks back: the spawned task never runs and the bounded wait for it ends.
#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn a_launch_waiting_on_the_service_manager_does_not_hold_up_the_daemon() {
    let temp = kr_ipc::testing::TempHost::create();
    let (entered, entered_receiver) = std::sync::mpsc::channel();
    let (release, release_receiver) = std::sync::mpsc::channel::<()>();
    let controller = daemon_supervised(
        &temp,
        temp.root().join("kr-worker"),
        None,
        Box::new(SlowSupervisor {
            entered,
            release: Mutex::new(release_receiver),
        }),
    )
    .await;
    let environment_id = temp.environment_id();
    let (connection_id, actor_id) = admitted(&controller).await;
    let accepted = AcceptedDeadline {
        deadline: controller
            .clock
            .now()
            .checked_add(Duration::from_secs(60))
            .expect("a deadline a minute out"),
        bound: DeadlineBound::RequestedTtl,
    };
    let creating = {
        let controller = Arc::clone(&controller);
        let carried = carried(&controller, connection_id, accepted);
        tokio::spawn(async move {
            controller
                .session_create(&actor_id, &create_request(environment_id), carried)
                .await
                .into_answer_for_test()
        })
    };
    // Bounded: a create that ends before it reaches the supervisor holds the sender through the
    // controller, so the wait would otherwise never end.
    let entered =
        tokio::task::spawn_blocking(move || entered_receiver.recv_timeout(Duration::from_secs(30)))
            .await
            .expect("the wait for the launch ends");
    if entered.is_err() {
        drop(release);
        let ended = if creating.is_finished() {
            Some(creating.await)
        } else {
            None
        };
        panic!("the create did not reach the supervisor: {ended:?}");
    }

    // Work that needs this runtime's one thread, made while the launch is waiting. It is waited
    // for from this thread, which is not the runtime's: a runtime whose one thread is held has
    // no timer to end the wait with either, so the bound is a std one.
    let (served, was_served) = std::sync::mpsc::channel();
    tokio::spawn(async move {
        let _ = served.send(());
    });
    let waited = was_served.recv_timeout(Duration::from_secs(30));
    drop(release);
    assert!(
        waited.is_ok(),
        "a task of the daemon's was served while a launch waited on the service manager"
    );
    let outcome = creating.await.expect("the create finishes");
    assert!(outcome.is_err(), "this test's supervisor starts nothing");
}

/// A workflow node's create under `token`, whose admission passes and counts how often it is
/// asked.
fn a_nodes_create(
    environment_id: kr_protocol::ids::EnvironmentId,
    token: ActionId,
    asked: &Arc<std::sync::atomic::AtomicUsize>,
    answer: impl Fn() -> crate::error::Result<Option<u64>> + Send + Sync + 'static,
) -> crate::service::WorkflowCreate {
    let asked = Arc::clone(asked);
    crate::service::WorkflowCreate {
        actor_id: kr_protocol::ids::ActorId::new("workflow:test").expect("a principal"),
        token,
        digest: kr_protocol::scalars::Digest256::from_bytes([7; 32]),
        create: create_params(environment_id),
        command: None,
        admit: Arc::new(move |_| {
            asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            answer()
        }),
    }
}

/// KR-REQ-25.19 and KR-REQ-26.13: a create the document refuses commits nothing of the workflow
/// node it is for. The create is usable when it begins, stops between its reservation and its
/// launch, and the document breaks and is accepted while it waits; the launch section then
/// refuses it for the document, and the node's admission, which commits the node to the session
/// it is about to make, is not asked.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_workflow_create_the_document_refuses_commits_nothing_of_its_node() {
    let (temp, controller, started) = daemon().await;
    let asked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let order = a_nodes_create(
        temp.environment_id(),
        ActionId::new(kr_ipc::new_uuid()),
        &asked,
        || Ok(None),
    );

    let paused_pending = controller.pending.lock().await;
    let create = tokio::spawn({
        let controller = Arc::clone(&controller);
        async move { controller.workflow_session_create(order).await }
    });
    reserved(&controller).await;
    kr_ipc::paths::write_owner_only_file(
        &kr_worker::config::document_path(&temp.environment()),
        br#"{"version": 99}"#,
    )
    .expect("a document this build does not read");
    let _ = controller.effective_configuration().await;
    assert!(
        controller.in_force().unusable.is_some(),
        "the daemon holds a document it cannot use"
    );
    drop(paused_pending);

    let refused = create
        .await
        .expect("the create finishes")
        .expect_err("a create that waited across the acceptance starts nothing");
    assert_eq!(refused.code(), ErrorCode::HostNotConfigured, "{refused}");
    assert_eq!(
        asked.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "the node's admission was not asked, so the node is not committed to a session it never got"
    );
    assert!(
        started
            .lock()
            .expect("the record is not poisoned")
            .is_empty(),
        "and no worker was started"
    );
}

/// KR-REQ-25.19: a workflow node's create whose token has been used asks the node's admission as
/// well, so the node that is handed the session its first attempt made is committed to it, and
/// one whose authority has gone since is refused rather than handed it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_workflow_create_under_a_used_token_asks_the_nodes_admission() {
    let (temp, controller, _started) = daemon().await;
    let token = ActionId::new(kr_ipc::new_uuid());
    let first = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    controller
        .workflow_session_create(a_nodes_create(temp.environment_id(), token, &first, || {
            Ok(None)
        }))
        .await
        .expect_err("this test's supervisor starts nothing, so the first attempt fails");
    assert_eq!(first.load(std::sync::atomic::Ordering::SeqCst), 1);

    // The same token again, as a node run again after a restart sends it.
    let again = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let _ = controller
        .workflow_session_create(a_nodes_create(temp.environment_id(), token, &again, || {
            Ok(None)
        }))
        .await;
    assert_eq!(
        again.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "the node's admission was asked for the replay, and so commits the node"
    );

    let gone = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let refused = controller
        .workflow_session_create(a_nodes_create(temp.environment_id(), token, &gone, || {
            Err(ControllerError::PermissionDenied {
                detail: "the node's grant has gone".to_owned(),
            })
        }))
        .await
        .expect_err("a node whose authority has gone is not handed the session");
    assert_eq!(refused.code(), ErrorCode::PermissionDenied, "{refused}");
}

/// A closure a worker kept in its own journal for a session, with `surviving` left running.
#[cfg(unix)]
fn a_workers_own_closure(
    session_id: kr_protocol::ids::SessionId,
    surviving: Vec<kr_protocol::session::SurvivingResource>,
) -> kr_protocol::session::ClosureRecord {
    kr_protocol::session::ClosureRecord {
        session_id,
        session_epoch: kr_protocol::ids::SessionEpoch::V1,
        reason: kr_protocol::session::ClosureReason::RootLaunchFailed,
        root_exit_code: Nullable::null(),
        root_signal: Nullable::null(),
        terminated: Vec::new(),
        surviving,
        ownership_coverage: kr_protocol::session::OwnershipCoverage::Incomplete,
        durability: kr_protocol::session::Durability::Durable,
        closed_at_ms: kr_protocol::scalars::TimestampMs::new(1),
    }
}

/// Registers a session as a writer, as a launch that may have run does, and starts a process the
/// way a worker would be: one that lives until its standard input is closed.
#[cfg(unix)]
fn a_session_with_a_worker_running(
    controller: &Arc<Controller>,
) -> (
    kr_protocol::ids::SessionId,
    std::process::Child,
    kr_protocol::identity::ProcessStartIdentity,
) {
    let session_id = kr_protocol::ids::SessionId::new(kr_ipc::new_uuid());
    controller
        .project()
        .service()
        .holds()
        .begin_session(session_id, kr_project::holds::SessionPlace::Unknown)
        .expect("nothing holds anything")
        .keep();
    let worker = std::process::Command::new("cat")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .spawn()
        .expect("a process that waits for its input");
    let identity =
        kr_ipc::identity::process_start_identity(worker.id()).expect("the process has an identity");
    (session_id, worker, identity)
}

/// Writes the journal a worker kept for a session: with a closure that lists `surviving`, with a
/// closure that lists nothing, or with no closure in it. `earlier` puts it back to the shape an
/// earlier release wrote, which the daemon brings forward before it reads it.
#[cfg(unix)]
fn a_workers_journal(
    temp: &kr_ipc::testing::TempHost,
    session_id: kr_protocol::ids::SessionId,
    closure: Option<Vec<kr_protocol::session::SurvivingResource>>,
    earlier: bool,
) {
    let path = temp.environment().journal_database(session_id);
    std::fs::create_dir_all(path.parent().expect("a directory")).expect("the directory");
    let mut journal = kr_worker::journal::Journal::open(&path).expect("the worker's journal opens");
    if let Some(surviving) = closure {
        journal
            .record_closure(&a_workers_own_closure(session_id, surviving))
            .expect("the closure is recorded");
    }
    drop(journal);
    if earlier {
        rusqlite::Connection::open(&path)
            .expect("opens the store")
            .execute_batch(
                "DROP TABLE privacy;
                 DROP TABLE outbox;
                 DROP TABLE outbox_cursors;
                 DROP TABLE journal_gaps;
                 UPDATE schema_version SET version = 3;",
            )
            .expect("puts it back to the earlier shape");
    }
}

/// Runs the watch of a failed create over a worker that ends after the watch has looked at it
/// once, and says whether the session still counts as a writer when the watch is done.
#[cfg(unix)]
async fn still_counted_after_the_worker_ends(
    controller: &Arc<Controller>,
    session_id: kr_protocol::ids::SessionId,
    mut worker: std::process::Child,
    identity: kr_protocol::identity::ProcessStartIdentity,
    never_claimed: bool,
) -> bool {
    let holds = Arc::clone(controller.project().service().holds());
    let watching = controller.watch_for_a_worker_to_end(
        session_id,
        identity,
        never_claimed,
        crate::service::close::WatchEnd::AtTheBound,
    );
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
    assert!(
        !watching.is_finished() && holds.has_session(session_id),
        "the worker is running, so the session may still write"
    );
    drop(worker.stdin.take());
    worker.wait().expect("the worker ends");
    // The watch looks every 200 ms and gives up after a minute; one that has not seen the worker
    // end long before that is not looking.
    tokio::time::timeout(Duration::from_secs(30), watching)
        .await
        .expect("the watch saw the worker end")
        .expect("the watch finishes");
    holds.has_session(session_id)
}

/// The registration of a session whose create no claim took ends once the kernel says the
/// worker's process has ended, whatever the worker's journal holds, because a worker that no claim
/// took starts no session.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_registration_of_a_create_no_claim_took_ends_when_its_worker_ends() {
    let (_temp, controller, _started) = daemon().await;
    let (session_id, worker, identity) = a_session_with_a_worker_running(&controller);
    assert!(
        !still_counted_after_the_worker_ends(&controller, session_id, worker, identity, true).await
    );
}

/// A watch that waits for its worker takes its first bound from the controller and goes on past it
/// while the worker runs. The clock is paused, so that the watch is read after a stated time and
/// not after a measured one: a watch that kept the default bound of a minute is still inside its
/// first phase when the shortened one has passed.
#[cfg(all(unix, feature = "testing"))]
#[tokio::test(flavor = "current_thread")]
async fn a_watch_that_waits_for_its_worker_goes_on_past_the_first_bound_it_was_given() {
    let (_temp, controller, _started) = daemon().await;
    let (session_id, mut worker, identity) = a_session_with_a_worker_running(&controller);
    controller.set_closure_watch_bounds(Duration::from_millis(500), Duration::from_millis(100));
    tokio::time::pause();
    let watching = controller.watch_for_a_worker_to_end(
        session_id,
        identity,
        true,
        crate::service::close::WatchEnd::WhenTheWorkerEnds,
    );
    // The watch reads the clock when it first runs, so it runs before the clock moves. The sleep
    // lets the paused clock run to its end one timer at a time, so the watch looks at each of its
    // times on the way.
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
    tokio::time::sleep(Duration::from_millis(700)).await;
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
    let phases = controller.watch_phases();
    assert!(
        phases.past_the_first_bound >= 1,
        "the watch is past the first bound it was given: {} started, {} past it, {} finished",
        phases.started,
        phases.past_the_first_bound,
        phases.finished
    );
    assert!(
        !watching.is_finished(),
        "and it goes on while the worker runs"
    );
    tokio::time::resume();
    drop(worker.stdin.take());
    worker.wait().expect("the worker ends");
    tokio::time::timeout(Duration::from_secs(30), watching)
        .await
        .expect("the watch saw the worker end")
        .expect("the watch finishes");
}

/// A worker that was claimed and that kept no journal shows nothing about what its session left
/// running (it starts its shell even when it cannot open a journal), so the registration stays; a
/// journal with no closure in it, and one whose closure lists a survivor, keep it too; a journal
/// whose closure lists nothing, or only programs the session started outside its job, lets it go.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_registration_of_a_claimed_failed_create_follows_what_the_workers_journal_shows() {
    let survivor = vec![kr_protocol::session::SurvivingResource {
        kind: "process".to_owned(),
        detail: "a process the shell's startup files started".to_owned(),
    }];
    let external = kr_protocol::session::SurvivingResource {
        kind: kr_worker::ownership::EXTERNAL.to_owned(),
        detail: "a program the session's worker started outside its job".to_owned(),
    };
    let external_and_survivor = vec![external.clone(), survivor[0].clone()];
    for (journal, earlier, counted, what) in [
        (None, false, true, "no journal"),
        (Some(None), false, true, "a journal with no closure in it"),
        (
            Some(Some(survivor)),
            false,
            true,
            "a closure that lists a survivor",
        ),
        (
            Some(Some(vec![external])),
            false,
            false,
            "a closure that lists only a program started outside the session's job",
        ),
        (
            Some(Some(external_and_survivor)),
            false,
            true,
            "a closure that lists such a program and a survivor",
        ),
        (
            Some(Some(Vec::new())),
            false,
            false,
            "a closure that lists nothing",
        ),
        (
            Some(Some(Vec::new())),
            true,
            false,
            "a closure that lists nothing in a journal an earlier release wrote",
        ),
    ] {
        let (temp, controller, _started) = daemon().await;
        let (session_id, worker, identity) = a_session_with_a_worker_running(&controller);
        if let Some(closure) = journal {
            a_workers_journal(&temp, session_id, closure, earlier);
        }
        assert_eq!(
            still_counted_after_the_worker_ends(&controller, session_id, worker, identity, false)
                .await,
            counted,
            "{what}"
        );
    }
}

/// KR-REQ-24.18: the look at a worker whose process the kernel has just said ended does not ask
/// the daemon's evidence that a worker may remain. A session closed over a worker this daemon could
/// not confirm ended has a closure in the registry that lists it, which is that evidence for every
/// other reader for as long as it stands; the registration still ends with the launch's process
/// when the journal the worker kept shows a closure that lists nothing, and the look has brought
/// that journal forward to read it.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_registration_of_a_session_closed_over_an_unaccounted_worker_ends_with_its_launchs_process()
 {
    let (temp, controller, _started) = daemon().await;
    // The daemon's first collection pass takes a closed session the registry holds no record of
    // and would bring the journal forward under this case.
    super::a_migration_and_a_recovery_of_one_session::after_the_first_pass(&controller).await;
    let (session_id, worker, identity) = a_session_with_a_worker_running(&controller);
    a_workers_journal(&temp, session_id, Some(Vec::new()), true);
    let closure = a_workers_own_closure(
        session_id,
        vec![kr_protocol::session::SurvivingResource {
            kind: crate::archive::UNACCOUNTED_WORKER.to_owned(),
            detail: "the worker's end could not be confirmed".to_owned(),
        }],
    );
    controller
        .registry
        .lock()
        .await
        .record_closure(&closure)
        .expect("the closure is recorded");
    assert!(
        controller.worker_may_remain(session_id, None, Some(&closure), None),
        "every gated reader is told a worker may remain"
    );
    assert_eq!(
        controller.archive().bring_forward(session_id),
        crate::archive::Forward::HeldBack,
        "and the daemon's archive leaves the journal as it is"
    );

    assert!(
        !still_counted_after_the_worker_ends(&controller, session_id, worker, identity, false)
            .await,
        "the registration ends with the launch's process"
    );
    assert_eq!(
        kr_worker::journal::Journal::recorded_schema_version(
            temp.environment().journal_database(session_id)
        )
        .expect("reads the version"),
        kr_worker::persistence::migration::CURRENT,
        "and the look brought the journal forward to read it"
    );
}

/// KR-REQ-14.32: a daemon that starts registers every session it finds alive as a writer, those
/// of a closure that lists a worker it could not confirm ended as well as the open ones, so a
/// restarted daemon grants no hold while such a worker may still write in the tree. A session
/// whose request names a directory that opens is placed there; one whose request cannot be read
/// stays unplaced, counts against every hold, and is counted in the notice the start returns,
/// whichever of the two lists it is in.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_daemon_that_starts_registers_every_session_it_finds_alive_the_unaccounted_ones_too() {
    use kr_project::holds::{Reach, Refusal, SessionPlace, session_place_in};

    let (temp, controller, _started) = daemon().await;
    // The daemon's first collection pass takes a closed session the registry holds no record of
    // and would bring a journal forward under this case.
    super::a_migration_and_a_recovery_of_one_session::after_the_first_pass(&controller).await;
    let environment_id = temp.environment_id();
    let actor_id = kr_protocol::ids::ActorId::new("local:test").expect("a principal");
    let readable = kr_cbor::to_canonical_vec(&create_params(environment_id)).expect("encodes");
    // This process, which is certainly running, stands for each session's worker.
    let running =
        kr_ipc::identity::current_process_start_identity().expect("this process's identity");
    let (open, closed_in_the_root, closed_unread) = {
        let mut registry = controller.registry.lock().await;
        let mut found = |intent: &[u8], closure: bool| {
            let reservation = registry
                .reserve(
                    &actor_id,
                    kr_ipc::new_uuid(),
                    kr_protocol::scalars::Digest256::from_bytes([0x71; 32]),
                    intent,
                    kr_ipc::now_ms(),
                )
                .expect("reserves")
                .reservation;
            registry
                .record_launch(reservation.reservation_id, &running)
                .expect("records the launcher");
            registry
                .set_phase(reservation.reservation_id, LaunchPhase::Spawned)
                .expect("spawned");
            if closure {
                registry
                    .record_closure(&a_workers_own_closure(
                        reservation.session_id,
                        vec![kr_protocol::session::SurvivingResource {
                            kind: crate::archive::UNACCOUNTED_WORKER.to_owned(),
                            detail: "the worker's end could not be confirmed".to_owned(),
                        }],
                    ))
                    .expect("the closure is recorded");
            }
            reservation.session_id
        };
        (
            found(&readable, false),
            found(&readable, true),
            found(b"not a request", true),
        )
    };
    let holds = Arc::clone(controller.project().service().holds());
    assert!(
        !holds.has_session(open) && !holds.has_session(closed_unread),
        "the daemon has found none of them yet"
    );

    let notice = controller
        .register_the_sessions_found_alive()
        .await
        .expect("the registry reads");

    for (session, what) in [
        (open, "a session that is open"),
        (closed_in_the_root, "a session whose closure lists a worker"),
        (
            closed_unread,
            "a session whose closure lists a worker and whose request cannot be read",
        ),
    ] {
        assert!(
            holds.has_session(session),
            "{what} may still write, so it is registered"
        );
    }
    assert_eq!(
        holds
            .try_hold(Reach::default())
            .expect_err("a session that cannot be placed is in the way of every hold"),
        Refusal::SessionsUnplaced(1),
        "only the session whose request cannot be read is unplaced"
    );
    let SessionPlace::Chain(root) = session_place_in(Some("/")) else {
        panic!("the root of the file system opens");
    };
    assert_eq!(
        holds
            .try_hold(Reach {
                covers: root,
                ancestors: kr_project::holds::Identities::new(),
            })
            .expect_err("the sessions that started in the root are in the way of a hold there"),
        Refusal::SessionsBound(2),
        "the open session and the one whose closure lists a worker, each placed where its request \
         says"
    );
    assert_eq!(
        notice.as_deref(),
        Some(
            "kr-controller: 1 live session with no readable request could not be placed, so it \
             counts against every capture until it closes or its worker ends"
        ),
        "the session whose request cannot be read is counted, though its closure is recorded"
    );
}

/// A supervisor that says it started a worker, which is a process the test keeps and ends itself.
#[cfg(unix)]
#[derive(Debug)]
struct StartsAWorkerTheTestEnds {
    worker: Arc<Mutex<Option<std::process::Child>>>,
}

#[cfg(unix)]
impl WorkerSupervisor for StartsAWorkerTheTestEnds {
    fn start(&self, _launch: &WorkerLaunch) -> LaunchOutcome {
        let child = std::process::Command::new("cat")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .spawn()
            .expect("a process that waits for its input");
        let identity = kr_ipc::identity::process_start_identity(child.id())
            .expect("the process has an identity");
        *self.worker.lock().expect("the record is not poisoned") = Some(child);
        LaunchOutcome::Started(identity)
    }

    fn describe(&self) -> &'static str {
        "a supervisor whose worker is a process the test ends"
    }
}

/// A worker whose claim the host refused is told no launch specification and starts no session, so
/// the registration of the create that waited for it ends with the worker's process, though the
/// create is told it failed and no journal was ever written.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refused_claim_leaves_no_registration_once_its_worker_has_ended() {
    let temp = kr_ipc::testing::TempHost::create();
    let worker = Arc::new(Mutex::new(None));
    let controller = daemon_supervised(
        &temp,
        temp.root().join("kr-worker"),
        None,
        Box::new(StartsAWorkerTheTestEnds {
            worker: Arc::clone(&worker),
        }),
    )
    .await;
    let asked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let create = tokio::spawn({
        let controller = Arc::clone(&controller);
        let order = a_nodes_create(
            temp.environment_id(),
            ActionId::new(kr_ipc::new_uuid()),
            &asked,
            || Ok(None),
        );
        async move { controller.workflow_session_create(order).await }
    });

    // The create has started its worker and waits for it to report.
    let (reservation_id, session_id) = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let waiting = {
                let registry = controller.registry.lock().await;
                registry
                    .reservations_in(LaunchPhase::Spawned)
                    .expect("reads the reservations")
                    .into_iter()
                    .find(|reservation| reservation.launcher_identity.is_some())
            };
            if let Some(reservation) = waiting {
                return (reservation.reservation_id, reservation.session_id);
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the create started a worker within the bound");
    let holds = Arc::clone(controller.project().service().holds());
    assert!(
        holds.has_session(session_id),
        "a process may be running, so the session counts"
    );

    // The host refuses the worker's claim, which resolves the create with the refusal.
    let pending = controller
        .pending
        .lock()
        .await
        .remove(&reservation_id)
        .expect("the create is waiting for its worker");
    pending
        .ready
        .send(Err(kr_protocol::error::ProtocolError::new(
            ErrorCode::PermissionDenied,
            "the node's grant has gone",
        )))
        .expect("the create is still waiting");
    create
        .await
        .expect("the create finishes")
        .expect_err("a refused claim is a failed create");

    // The worker ends, and the session stops counting without any journal to read.
    let mut ended = worker
        .lock()
        .expect("the record is not poisoned")
        .take()
        .expect("the supervisor started the worker");
    drop(ended.stdin.take());
    ended.wait().expect("the worker ends");
    tokio::time::timeout(Duration::from_secs(30), async {
        while holds.has_session(session_id) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the registration ended once the worker had");
}

/// KR-REQ-09.09: a create that launches a managed shell waits for its worker for as long as the
/// worker takes to give its reason, and the wait of a caller that is not the create outlasts that.
/// The worker waits for the shell to qualify and then, when it gives up on it, for the shell it
/// started to end before it reports why; a create whose wait ended first would be answered that the
/// outcome is not known, where the worker's reason is due.
#[test]
fn a_managed_create_waits_for_the_workers_reason_for_as_long_as_the_worker_takes_to_give_it() {
    use crate::service::create::{CREATE_WAIT, RENDEZVOUS_TIMEOUT, worker_wait};

    let worker = RENDEZVOUS_TIMEOUT
        + kr_worker::runtime::QUALIFICATION_DEADLINE
        + kr_worker::runtime::SHELL_END_BOUND;
    assert!(
        worker_wait(ShellMode::Managed) >= worker,
        "the create gives up after {:?}, before its worker's reason can arrive after {worker:?}",
        worker_wait(ShellMode::Managed)
    );
    assert!(
        CREATE_WAIT > worker_wait(ShellMode::Managed),
        "a caller of another door gives up no later than the create does"
    );
    assert_eq!(worker_wait(ShellMode::NativeCompat), RENDEZVOUS_TIMEOUT);
}

/// The claim of `reservation` as the daemon admitted it, and the process that made it: the refusal
/// reads only the claim's identifiers and does not verify its signature again.
fn an_admitted_claim(
    reservation: &crate::registry::Reservation,
) -> (
    kr_protocol::worker::WorkerRendezvous,
    kr_protocol::identity::ProcessStartIdentity,
) {
    use kr_crypto::keys::AuthorisationKeyPair;

    let keys = AuthorisationKeyPair::generate().expect("a key");
    let process = kr_ipc::identity::current_process_start_identity().expect("this process");
    let claim = kr_protocol::worker::WorkerRendezvous {
        reservation_id: kr_protocol::worker::ReservationId::new(reservation.reservation_id.get()),
        session_id: reservation.session_id,
        worker_public_key: *keys.public(),
        boot_identity: kr_ipc::identity::boot_identity().expect("a boot identity"),
        process_start_identity: process.clone(),
        signature: kr_crypto::sign::sign_elements(&keys, "kr-test/refusal", Vec::new())
            .expect("a signature"),
    };
    (claim, process)
}

/// The refusal of a claim whose row it wrote gives back the worker's folder and ends the bridge's
/// member for the session. A refusal of a row that is no longer `claimed` does neither: the row was
/// fenced by a second claim, and the folder and the member are that question's until it is
/// answered. Nor does a refusal whose write the registry refused: the row stays `claimed`, and so
/// do the folder and the member.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refusal_cleans_up_only_where_it_wrote_its_row() {
    /// What the refusal meets when it comes to write its row.
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Row {
        /// A row that is still `claimed`, and a registry that takes the write.
        Written,
        /// A row that a second claim fenced.
        Fenced,
        /// A row that is still `claimed`, and a registry that refuses the write.
        WriteRefused,
    }
    let (temp, controller, _asked) = daemon().await;
    let actor_id = kr_protocol::ids::ActorId::new("local:test").expect("a principal");
    for row in [Row::Written, Row::Fenced, Row::WriteRefused] {
        let reservation = seed_claim(&controller, &actor_id).await;
        let session_id = reservation.session_id;
        let (claim, process) = an_admitted_claim(&reservation);
        let folder = controller.paths.worker_dir(session_id);
        std::fs::create_dir_all(&folder).expect("the worker's folder is made");
        std::fs::write(folder.join("kept"), b"x").expect("the folder holds a file");
        controller
            .plugin_bridge
            .claimed(session_id, Some(process.clone()));
        match row {
            Row::Written => {}
            Row::Fenced => {
                controller
                    .registry
                    .lock()
                    .await
                    .fence(reservation.reservation_id)
                    .expect("the row is fenced");
            }
            Row::WriteRefused => refuse_the_move_to_failed(&temp),
        }

        let told = controller
            .refuse_unstarted_claim(
                &claim,
                process,
                crate::error::ControllerError::supervision("the specification does not fit"),
            )
            .await;
        assert!(told.to_string().contains("does not fit"), "{told}");

        let phase = controller
            .registry
            .lock()
            .await
            .reservation(reservation.reservation_id)
            .expect("reads")
            .expect("the row is there")
            .phase;
        match row {
            Row::Written => {
                assert_eq!(phase, LaunchPhase::Failed, "the claim is undone");
                assert!(
                    !controller.plugin_bridge.holds(session_id),
                    "the member ends where the refusal wrote its row"
                );
                // Where a worker still holds its folder on Windows the removal can fail, and what
                // is left is empty and is taken by the daemon's sweep at its start.
                #[cfg(unix)]
                assert!(
                    !folder.exists(),
                    "the folder is given back where the refusal wrote its row"
                );
            }
            Row::Fenced | Row::WriteRefused => {
                let (kept, said) = if row == Row::Fenced {
                    (LaunchPhase::Fenced, "a fence is kept")
                } else {
                    (
                        LaunchPhase::Claimed,
                        "a refused write leaves the row as it was",
                    )
                };
                assert_eq!(phase, kept, "{said}");
                assert!(
                    controller.plugin_bridge.holds(session_id),
                    "the member stays where the refusal wrote nothing"
                );
                assert!(
                    folder.exists(),
                    "the folder stays where the refusal wrote nothing"
                );
            }
        }
    }
}

/// The refusal of a claim that got no specification takes the reservation's own hold before it
/// takes the registry's lock, as recovery does: a look that holds the reservation reads the row and
/// then the create's entry, and the refusal does not write between the two. While another holder
/// has the reservation the refusal waits at the hold, with the row still `claimed`; once it is
/// given back the row is written.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refusal_waits_for_the_reservation_hold_before_it_writes_its_row() {
    let (_temp, controller, _asked) = daemon().await;
    let actor_id = kr_protocol::ids::ActorId::new("local:test").expect("a principal");
    let reservation = seed_claim(&controller, &actor_id).await;
    let (claim, process) = an_admitted_claim(&reservation);

    let held = controller
        .hold_reservation(reservation.reservation_id)
        .await;
    let refusing = {
        let controller = Arc::clone(&controller);
        tokio::spawn(async move {
            controller
                .refuse_unstarted_claim(
                    &claim,
                    process,
                    crate::error::ControllerError::supervision("the specification does not fit"),
                )
                .await
        })
    };
    let started = std::time::Instant::now();
    while controller.reservations.waiting() == 0 {
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "the refusal waits for the reservation's hold"
        );
        assert!(!refusing.is_finished(), "the refusal waits for the hold");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    // A refusal that took the registry's lock before it waited for the hold would keep the lock
    // while it waits, and the lock would not come free. The refusal is at the hold by now, so the
    // case asks for the lock a counted number of times, with no wait between the asks, and fails
    // on the count: the answer is a state of the lock, not a wait that ends.
    let mut free = None;
    for _ in 0..100_000 {
        if let Ok(guard) = controller.registry.try_lock() {
            free = Some(guard);
            break;
        }
        std::hint::spin_loop();
    }
    assert!(
        free.is_some(),
        "the registry's lock is free while the refusal waits for the hold"
    );
    let registry = free.expect("the lock was taken");
    assert_eq!(
        registry
            .reservation(reservation.reservation_id)
            .expect("reads")
            .expect("the row is there")
            .phase,
        LaunchPhase::Claimed,
        "the row is not written while another holder has the reservation"
    );
    drop(registry);

    drop(held);
    tokio::time::timeout(Duration::from_secs(30), refusing)
        .await
        .expect("the refusal ends within its bound")
        .expect("the refusal's task ends");
    assert_eq!(
        controller
            .registry
            .lock()
            .await
            .reservation(reservation.reservation_id)
            .expect("reads")
            .expect("the row is there")
            .phase,
        LaunchPhase::Failed,
        "and it is written once the hold is given back"
    );
}

/// A reservation whose worker has been started and has not yet claimed: `spawned`, with `launcher`
/// recorded as the process the service manager started, and no key.
async fn seed_unclaimed_launch(
    controller: &Controller,
    actor_id: &kr_protocol::ids::ActorId,
    launcher: &kr_protocol::identity::ProcessStartIdentity,
) -> crate::registry::Reservation {
    let mut registry = controller.registry.lock().await;
    let intent = kr_cbor::to_canonical_vec(&create_params(controller.paths.environment_id()))
        .expect("encodes");
    let admission = registry
        .reserve(
            actor_id,
            kr_ipc::new_uuid(),
            kr_protocol::scalars::Digest256::from_bytes([0x3c; 32]),
            &intent,
            kr_ipc::now_ms(),
        )
        .expect("reserves");
    let reservation_id = admission.reservation.reservation_id;
    registry
        .set_phase(reservation_id, LaunchPhase::Spawned)
        .expect("spawned");
    registry
        .record_launch(reservation_id, launcher)
        .expect("the launcher is recorded");
    registry
        .reservation(reservation_id)
        .expect("reads")
        .expect("the row is there")
}

/// A worker's claim that comes when no create waits for it is refused before it commits: the
/// create has stopped waiting and taken the environment back, or the daemon that made it has
/// ended. The row becomes `failed` and holds no key, and the worker's folder is given back. The
/// order is forced, not raced: the case presents the claim itself, as the worker's own process,
/// when nothing waits, so no timer decides which of the create and the claim comes first.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_claim_that_finds_no_create_waiting_is_refused_before_it_commits() {
    let (_temp, controller, _asked) = daemon().await;
    let actor_id = kr_protocol::ids::ActorId::new("local:test").expect("a principal");
    let process = kr_ipc::identity::current_process_start_identity().expect("this process");
    let reservation = seed_unclaimed_launch(&controller, &actor_id, &process).await;
    let worker = kr_ipc::verify::WorkerIdentity::generate(
        reservation.session_id,
        kr_protocol::ids::SessionEpoch::V1,
        kr_ipc::identity::boot_identity().expect("a boot identity"),
        process,
        kr_protocol::hello::PROTOCOL_VERSION,
    )
    .expect("a worker identity");
    let claim = worker
        .rendezvous(kr_protocol::worker::ReservationId::new(
            reservation.reservation_id.get(),
        ))
        .expect("a signed claim");
    let peer = PeerIdentity {
        uid: kr_ipc::paths::current_uid(),
        gid: 0,
        pid: Some(std::process::id()),
    };
    let folder = controller.paths.worker_dir(reservation.session_id);
    std::fs::create_dir_all(&folder).expect("the worker's folder is made");
    let nothing_waits = tokio::time::timeout(Duration::from_secs(30), controller.pending.lock())
        .await
        .expect("the list of waiting creates is free within its bound")
        .is_empty();
    assert!(nothing_waits, "no create waits for the worker");

    let answered = tokio::time::timeout(
        Duration::from_secs(30),
        controller.admit_rendezvous(&claim, &peer),
    )
    .await
    .expect("the claim is answered within its bound");
    let Err(refusal) = answered else {
        panic!("a claim that finds no create waiting is not given a specification");
    };
    assert!(
        refusal.to_string().contains("is not waiting for it"),
        "{refusal}"
    );
    let row = controller
        .registry
        .lock()
        .await
        .reservation(reservation.reservation_id)
        .expect("reads")
        .expect("the row is there");
    assert_eq!(
        row.phase,
        LaunchPhase::Failed,
        "the claim was refused for want of a waiting create"
    );
    assert!(
        row.claimed_key.is_none(),
        "and nothing was committed on the row"
    );
    assert!(!folder.exists(), "and the worker's folder is given back");
}

/// A create whose wait lapses with no claim is told that the worker did not report itself in
/// time, as a launch that failed, and not that its outcome is unknown: no claim took the
/// environment, so nothing of the launch can still be under way. The worker started here never
/// connects, so no claim can come and no timer decides which answer the create gets.
#[cfg(all(unix, feature = "testing"))]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_create_whose_wait_lapses_with_no_claim_is_told_the_worker_did_not_report_itself() {
    let temp = kr_ipc::testing::TempHost::create();
    let worker = Arc::new(Mutex::new(None));
    let controller = daemon_supervised(
        &temp,
        temp.root().join("kr-worker"),
        None,
        Box::new(StartsAWorkerTheTestEnds {
            worker: Arc::clone(&worker),
        }),
    )
    .await;
    controller.shorten_the_create_wait(Duration::from_millis(100));
    let asked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let order = a_nodes_create(
        temp.environment_id(),
        ActionId::new(kr_ipc::new_uuid()),
        &asked,
        || Ok(None),
    );
    let answered = tokio::time::timeout(
        Duration::from_secs(30),
        controller.workflow_session_create(order),
    )
    .await
    .expect("the create answers within its bound");
    let Err(error) = answered else {
        panic!("a create whose worker never reports itself is not made");
    };
    let told = error.to_protocol_error();
    assert_eq!(told.code, ErrorCode::ResourceUnavailable, "{told:?}");
    assert!(
        told.message.contains("did not report itself in time"),
        "{told:?}"
    );
    assert!(
        !told.message.contains("may still be under way"),
        "no claim took the environment, so the outcome is known: {told:?}"
    );

    let mut ended = worker
        .lock()
        .expect("the record is not poisoned")
        .take()
        .expect("the supervisor started the worker");
    drop(ended.stdin.take());
    ended.wait().expect("the worker ends");
}

/// The refusal of a claim writes the row and only then tells the create. The order is read from
/// the daemon's own state at the refusal's pause, which comes after the row is written and before
/// the create is told: the create's entry in the list of waiting creates is removed by the telling,
/// so an entry that is still there says the create has not been told, whatever the create's task
/// has had time to do. The case commits the claim itself, on the reservation of a real create
/// whose worker never connects, so no worker and no timer takes part.
#[cfg(all(unix, feature = "testing"))]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refusal_writes_its_row_before_it_tells_the_create() {
    const BOUND: Duration = Duration::from_secs(30);
    let temp = kr_ipc::testing::TempHost::create();
    let worker = Arc::new(Mutex::new(None));
    let controller = daemon_supervised(
        &temp,
        temp.root().join("kr-worker"),
        None,
        Box::new(StartsAWorkerTheTestEnds {
            worker: Arc::clone(&worker),
        }),
    )
    .await;
    let asked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mut create = tokio::spawn({
        let controller = Arc::clone(&controller);
        let order = a_nodes_create(
            temp.environment_id(),
            ActionId::new(kr_ipc::new_uuid()),
            &asked,
            || Ok(None),
        );
        async move { controller.workflow_session_create(order).await }
    });

    // The create has started its worker and waits for it to report.
    let spawned = tokio::time::timeout(BOUND, async {
        loop {
            let waiting = {
                let registry = controller.registry.lock().await;
                registry
                    .reservations_in(LaunchPhase::Spawned)
                    .expect("reads the reservations")
                    .into_iter()
                    .find(|reservation| reservation.launcher_identity.is_some())
            };
            if let Some(reservation) = waiting {
                return reservation;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the create started a worker within the bound");
    let reservation_id = spawned.reservation_id;
    let launcher = spawned
        .launcher_identity
        .clone()
        .expect("the launcher is recorded");
    let claimed = controller
        .registry
        .lock()
        .await
        .claim_rendezvous(
            reservation_id,
            *kr_crypto::keys::AuthorisationKeyPair::generate()
                .expect("a key")
                .public(),
        )
        .expect("the claim commits");
    let (claim, _process) = an_admitted_claim(&claimed);
    let (arrived, release) = controller.pause_the_refusal_before_it_tells();
    let refusing = tokio::spawn({
        let controller = Arc::clone(&controller);
        async move {
            controller
                .refuse_unstarted_claim(
                    &claim,
                    launcher,
                    crate::error::ControllerError::supervision("the specification does not fit"),
                )
                .await
        }
    });
    tokio::time::timeout(BOUND, arrived)
        .await
        .expect("the refusal reaches its pause within the bound")
        .expect("the pause is armed");

    // At the pause: the row is written, and the create has not been told.
    let phase = controller
        .registry
        .lock()
        .await
        .reservation(reservation_id)
        .expect("reads")
        .expect("the row is there")
        .phase;
    assert_eq!(
        phase,
        LaunchPhase::Failed,
        "the refusal wrote its row before it told the create"
    );
    assert!(
        controller
            .pending
            .lock()
            .await
            .contains_key(&reservation_id),
        "the create's entry is still there at the pause, so it has not been told"
    );
    assert!(
        !create.is_finished(),
        "and the create's task has not finished"
    );

    // After the release the create is told its launch failed.
    release.send(()).expect("the refusal goes on");
    tokio::time::timeout(BOUND, refusing)
        .await
        .expect("the refusal ends within the bound")
        .expect("the refusal's task ends");
    let told = tokio::time::timeout(BOUND, &mut create)
        .await
        .expect("the create answers within the bound")
        .expect("the create's task ends");
    let Err(error) = told else {
        panic!("a create whose claim was refused is not made");
    };
    assert_eq!(
        error.to_protocol_error().code,
        ErrorCode::ResourceUnavailable
    );

    let mut ended = worker
        .lock()
        .expect("the record is not poisoned")
        .take()
        .expect("the supervisor started the worker");
    drop(ended.stdin.take());
    ended.wait().expect("the worker ends");
}

/// A refusal that comes after its create was dropped writes the row, finds no create to tell, and
/// starts the one watch that ends the session's registration when the worker's process has ended:
/// the dropped create removed its entry and started no watch over the worker's end, so none else
/// would. The case drops the create by aborting its task, which drops the create's own future, and
/// commits the claim itself on the create's reservation, so no worker and no timer takes part.
#[cfg(all(unix, feature = "testing"))]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refusal_after_its_create_was_dropped_starts_the_watch_that_ends_the_registration() {
    const BOUND: Duration = Duration::from_secs(30);
    let temp = kr_ipc::testing::TempHost::create();
    let worker = Arc::new(Mutex::new(None));
    let controller = daemon_supervised(
        &temp,
        temp.root().join("kr-worker"),
        None,
        Box::new(StartsAWorkerTheTestEnds {
            worker: Arc::clone(&worker),
        }),
    )
    .await;
    let asked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let create = tokio::spawn({
        let controller = Arc::clone(&controller);
        let order = a_nodes_create(
            temp.environment_id(),
            ActionId::new(kr_ipc::new_uuid()),
            &asked,
            || Ok(None),
        );
        async move { controller.workflow_session_create(order).await }
    });

    // The create has started its worker and waits for it to report.
    let spawned = tokio::time::timeout(BOUND, async {
        loop {
            let waiting = {
                let registry = controller.registry.lock().await;
                registry
                    .reservations_in(LaunchPhase::Spawned)
                    .expect("reads the reservations")
                    .into_iter()
                    .find(|reservation| reservation.launcher_identity.is_some())
            };
            if let Some(reservation) = waiting {
                return reservation;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the create started a worker within the bound");
    let (reservation_id, session_id) = (spawned.reservation_id, spawned.session_id);
    let launcher = spawned
        .launcher_identity
        .clone()
        .expect("the launcher is recorded");
    let holds = Arc::clone(controller.project().service().holds());
    assert!(
        holds.has_session(session_id),
        "a process may be running, so the session counts"
    );
    let claimed = controller
        .registry
        .lock()
        .await
        .claim_rendezvous(
            reservation_id,
            *kr_crypto::keys::AuthorisationKeyPair::generate()
                .expect("a key")
                .public(),
        )
        .expect("the claim commits");
    let (claim, _process) = an_admitted_claim(&claimed);

    // The create is dropped: its task is aborted and joined, and its entry goes with it.
    create.abort();
    let Err(joined) = tokio::time::timeout(BOUND, create)
        .await
        .expect("the create's task is joined within the bound")
    else {
        panic!("a create whose task was aborted does not finish");
    };
    assert!(joined.is_cancelled(), "the create was dropped");
    tokio::time::timeout(BOUND, async {
        while controller
            .pending
            .lock()
            .await
            .contains_key(&reservation_id)
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the dropped create's entry was removed within the bound");
    let watches_before = controller.watch_phases().started;

    // The refusal settles after the create has gone.
    let refused = tokio::time::timeout(
        BOUND,
        controller.refuse_unstarted_claim(
            &claim,
            launcher,
            ControllerError::supervision("the specification does not fit"),
        ),
    )
    .await
    .expect("the refusal ends within the bound");
    assert!(
        refused
            .to_string()
            .contains("the specification does not fit"),
        "the refusal returns the error it was given: {refused}"
    );
    assert_eq!(
        controller
            .registry
            .lock()
            .await
            .reservation(reservation_id)
            .expect("reads")
            .expect("the row is there")
            .phase,
        LaunchPhase::Failed,
        "the refusal wrote its row"
    );
    assert!(
        !controller
            .pending
            .lock()
            .await
            .contains_key(&reservation_id),
        "no create is left to tell"
    );
    assert_eq!(
        controller.watch_phases().started,
        watches_before + 1,
        "the refusal started the one watch over the worker's end"
    );

    // The worker ends, and the watch ends the session's registration and finishes.
    let mut ended = worker
        .lock()
        .expect("the record is not poisoned")
        .take()
        .expect("the supervisor started the worker");
    drop(ended.stdin.take());
    ended.wait().expect("the worker ends");
    tokio::time::timeout(BOUND, async {
        while holds.has_session(session_id) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the registration ended once the worker had");
    let every_watch_finished = tokio::time::timeout(BOUND, async {
        loop {
            let phases = controller.watch_phases();
            if phases.finished == phases.started {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .is_ok();
    assert!(every_watch_finished, "every watch finished");
}
