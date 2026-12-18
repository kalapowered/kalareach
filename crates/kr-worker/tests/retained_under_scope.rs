//! Section 23 and section 10 at the worker: what a caller is shown of an action's retained result
//! is decided for the caller as it is when it reads, and what the worker keeps does not change.
//!
//! Every test drives a real worker service over its real endpoint, with a control daemon that
//! proved its generation and forwards a paired device's mutations and reads as the daemon does:
//! the device's envelope, the rights its grant carried and the history scope of that grant. The
//! question is asked by an application bound to the session, as an agent asks.

#![cfg(unix)]

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use kr_ipc::client::{BoundLink, Client, Codec, LocalClient};
use kr_ipc::endpoint::Listener;
use kr_ipc::verify::{ControllerIdentity, WorkerIdentity};
use kr_protocol::actor::{ActorEnvelope, ActorIngress};
use kr_protocol::envelope::{
    ActionTarget, ControlFrame, MutationRequest, Outcome, ParamsValue, Request,
};
use kr_protocol::error::{ErrorCode, ProtocolError};
use kr_protocol::grant::HistoryScope;
use kr_protocol::hello::PROTOCOL_VERSION;
use kr_protocol::identity::{DesktopBinding, WorkerProfile};
use kr_protocol::ids::{
    ActionId, ActionWindowId, ActorId, BuildId, ConnectionId, ControllerGeneration, DeviceId,
    GrantId, QuestionId, RequestId, SessionEpoch, SessionId,
};
use kr_protocol::local::{
    ControllerConnectionRole, ForwardedMutation, ForwardedRequest, LocalClientKind,
};
use kr_protocol::method::{Method, MethodVersion};
use kr_protocol::privacy::{PrivacyCompletion, PrivacyGenerationNotice, PrivacyOutstanding};
use kr_protocol::question::{
    ItemCreateParams, ItemInput, Question, QuestionAnswer, QuestionAnswerParams,
    QuestionCancelParams, QuestionCreateParams, QuestionKind, QuestionReadParams,
    QuestionReadResult, QuestionResolveResult, QuestionState, QuietItem,
};
use kr_protocol::receipt::{ActionReadParams, ActionReadResult, ReceiptResponse, ReceiptState};
use kr_protocol::rights::ActionRight;
use kr_protocol::scalars::{CanonicalSet, DurationMs, Nullable, TimestampMs, U64, Uuid};
use kr_protocol::session::{Dimensions, DisplayNumber, ShellMode};
use kr_worker::questions::Now;
use kr_worker::questions::binding::VerifiedSource;
use kr_worker::runtime::SessionRuntime;
use kr_worker::service::{ServiceBinding, WorkerService};
use kr_worker::session::{Session as TerminalSession, SessionConfig};

mod common;
#[path = "common/shutdown.rs"]
mod shutdown;

use common::LIVENESS_DEADLINE;

fn build() -> BuildId {
    BuildId::new("kr-test/0").expect("a build identifier")
}

async fn within<T>(what: &str, work: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(LIVENESS_DEADLINE, work)
        .await
        .unwrap_or_else(|_| panic!("{what} within {LIVENESS_DEADLINE:?}"))
}

fn next_request() -> RequestId {
    static NEXT: AtomicU64 = AtomicU64::new(2_000_000);
    RequestId::new(NEXT.fetch_add(1, Ordering::Relaxed))
}

// ---------------------------------------------------------------------------------------------
// The harness
// ---------------------------------------------------------------------------------------------

struct Host {
    service: Arc<WorkerService>,
    config: SessionConfig,
    session_id: SessionId,
    environment_id: kr_protocol::ids::EnvironmentId,
    journal_path: std::path::PathBuf,
    endpoint: kr_ipc::paths::Endpoint,
    controller: Arc<ControllerIdentity>,
    worker_key: kr_protocol::scalars::AuthorisationKey,
    boot: kr_protocol::identity::BootIdentity,
    _shutdown: shutdown::Shutdown,
    // Declared last: the directory is removed after every field above has let go of its files.
    _temp: kr_ipc::testing::TempHost,
}

impl Host {
    fn target(&self) -> ActionTarget {
        ActionTarget {
            environment_id: self.environment_id,
            session_id: Nullable::some(self.session_id),
            session_epoch: Nullable::some(SessionEpoch::V1),
            application_instance_id: Nullable::null(),
            agent_binding_revision: Nullable::null(),
        }
    }
}

async fn host() -> Host {
    running("exec cat").await
}

async fn running(script: &str) -> Host {
    let temp = kr_ipc::testing::TempHost::create();
    let session_id = SessionId::new(kr_ipc::new_uuid());
    let display = 1;
    let environment = temp.environment();
    let environment_id = temp.environment_id();
    let boot = kr_ipc::identity::boot_identity().expect("a boot identity");
    let current = kr_ipc::identity::current_process_start_identity().expect("a process identity");
    let identity = Arc::new(
        WorkerIdentity::generate(
            session_id,
            SessionEpoch::V1,
            boot.clone(),
            current,
            PROTOCOL_VERSION,
        )
        .expect("a session key"),
    );
    let worker_key = *identity.public_key();
    let controller = {
        let store =
            kr_crypto::store::open_store_in(&environment.secrets_dir()).expect("a secret store");
        Arc::new(
            ControllerIdentity::initialise(store.store.as_ref(), environment_id)
                .expect("a controller identity"),
        )
    };
    let config = SessionConfig {
        session_id,
        session_epoch: SessionEpoch::V1,
        environment_id,
        display_number: DisplayNumber::new(display),
        shell: kr_worker::testing::posix_script(script),
        shell_mode: ShellMode::NativeCompat,
        worker_profile: WorkerProfile::HeadlessUser,
        desktop: DesktopBinding::none(),
        dimensions: Dimensions::new(80, 24),
        journal_path: Some(environment.journal_database(session_id)),
        spool_directory: Some(environment.session_spool(session_id)),
        worker_endpoint: None,
        send_queue_bytes: 1024 * 1024,
        resident_bytes: 64 * 1024,
        time: kr_worker::action::time::TimeSources::system(),
        launch_profile: kr_protocol::session::LaunchProfile::default(),
    };
    let journal_path = config.journal_path.clone().expect("the harness journals");
    if let Some(parent) = journal_path.parent() {
        std::fs::create_dir_all(parent).expect("the journal directory");
    }
    let mut session = TerminalSession::open(config.clone()).expect("opens the session");
    session.launch().expect("launches the shell");
    let runtime = Arc::new(
        SessionRuntime::start(session, Arc::new(kr_ipc::clock::SystemSharedClock))
            .expect("starts the runtime"),
    );
    let endpoint = environment
        .worker_endpoint(DisplayNumber::new(display))
        .expect("an endpoint");
    let listener = Listener::bind(&endpoint).expect("binds the endpoint");
    let service = Arc::new(
        WorkerService::new(
            runtime,
            identity,
            endpoint.clone(),
            ServiceBinding {
                environment_id,
                boot_identity: boot.clone(),
                controller_public_key: *controller.public_key(),
                controller_generation: ControllerGeneration::new(1),
                journal_path: Some(journal_path.clone()),
                build_id: build(),
            },
        )
        .expect("a worker service"),
    );
    let serving = kr_ipc::testing::Serving::spawn(Arc::clone(&service).serve(listener));
    let shutdown = shutdown::Shutdown::new(&temp, service.runtime(), Some(serving));
    Host {
        _shutdown: shutdown,
        _temp: temp,
        config,
        service,
        session_id,
        environment_id,
        journal_path,
        endpoint,
        controller,
        worker_key,
        boot,
    }
}

/// A control daemon of generation 1, which the worker accepts.
async fn daemon(host: &Host) -> BoundLink {
    daemon_at(host, 1).await
}

async fn daemon_at(host: &Host, generation: u64) -> BoundLink {
    controller_link(host, generation, ControllerConnectionRole::Authority).await
}

async fn controller_link(
    host: &Host,
    generation: u64,
    role: ControllerConnectionRole,
) -> BoundLink {
    let mut daemon = within(
        "the daemon's connection",
        BoundLink::connect(&host.endpoint, build()),
    )
    .await
    .expect("connects as the daemon");
    within(
        "the worker's proof",
        daemon.challenge_worker(
            &host.worker_key,
            host.session_id,
            SessionEpoch::V1,
            &host.endpoint.as_text(),
        ),
    )
    .await
    .expect("the same worker answers");
    if role == ControllerConnectionRole::Attention {
        within("the attention role", async {
            daemon
                .send(&ControlFrame::ControllerRole(role))
                .await
                .expect("declare role");
            let ControlFrame::ControllerRole(accepted) = daemon.recv().await.expect("role reply")
            else {
                panic!("attention role refused");
            };
            assert_eq!(accepted, role);
        })
        .await;
    }
    let identity = Arc::clone(&host.controller);
    let boot = host.boot.clone();
    let accepted = within(
        "the worker's answer to the generation",
        daemon.present_generation(move |nonce| {
            identity
                .generation_token(ControllerGeneration::new(generation), &boot, nonce)
                .map_err(kr_ipc::IpcError::from)
        }),
    )
    .await
    .expect("the worker accepts the generation");
    assert_eq!(accepted.generation, ControllerGeneration::new(generation));
    daemon
}

/// The local owner, on the worker's own socket.
async fn owner(host: &Host) -> LocalClient {
    within(
        "a local connection",
        LocalClient::connect(&host.endpoint, LocalClientKind::Cli, build()),
    )
    .await
    .expect("connects")
}

/// A paired device, as the control daemon vouches for it.
fn device(name: &str) -> ActorEnvelope {
    ActorEnvelope {
        actor_id: ActorId::new(format!("device:{name}")).expect("a principal"),
        ingress: ActorIngress::PairedDevice,
        device_id: Nullable::some(DeviceId::new(Uuid::from_bytes([9; 16]))),
        grant_id: Nullable::some(GrantId::new(Uuid::from_bytes([8; 16]))),
        grant_revision: Nullable::null(),
        controller_generation: ControllerGeneration::new(1),
        connection_id: ConnectionId::new(Uuid::from_bytes([7; 16])),
    }
}

/// What a device's grant carries: the rights it was decided with, and its history scope.
#[derive(Clone)]
struct Grant {
    rights: Vec<ActionRight>,
    history: Option<HistoryScope>,
}

fn scope(bound: Option<u64>, named: &[QuestionId]) -> HistoryScope {
    HistoryScope {
        lower_bound_ms: Nullable(bound.map(TimestampMs::new)),
        include_live_screen: false,
        named_questions: named.iter().copied().collect(),
        named_approvals: CanonicalSet::new(),
    }
}

/// A grant that may view and answer, whose history reaches back to `bound`.
fn reaching(bound: u64) -> Grant {
    Grant {
        rights: vec![ActionRight::SessionView, ActionRight::QuestionRespond],
        history: Some(scope(Some(bound), &[])),
    }
}

async fn exchange(
    daemon: &mut Client<impl Codec>,
    frame: ControlFrame,
    request_id: RequestId,
) -> Result<ParamsValue, ProtocolError> {
    within("the worker's answer", async {
        daemon.send(&frame).await.expect("writes the frame");
        loop {
            match daemon.recv().await.expect("the worker answers") {
                ControlFrame::Response(response) if response.request_id == request_id => {
                    return match response.outcome {
                        Outcome::Ok(value) => Ok(value),
                        Outcome::Error(error) => Err(error),
                    };
                }
                ControlFrame::Receipt(receipt) if receipt.request_id == request_id => {
                    return Ok(ParamsValue::from_typed(&*receipt).expect("encodes"));
                }
                _ => {}
            }
        }
    })
    .await
}

/// The mutation a device sends, and the frame the daemon forwards it in.
fn mutation_of<T: serde::Serialize>(
    host: &Host,
    action_id: ActionId,
    method: Method,
    params: &T,
) -> MutationRequest {
    MutationRequest {
        request_id: next_request(),
        method: method.into(),
        method_version: MethodVersion::V1,
        action_id,
        grant_id: Nullable::null(),
        target: host.target(),
        expected: ParamsValue::empty(),
        action_window_id: ActionWindowId::new("forwarded").expect("a window identifier"),
        requested_ttl_ms: kr_protocol::limits::DEFAULT_MUTATION_TTL,
        params: ParamsValue::from_typed(params).expect("encodes"),
    }
}

async fn forward<T: serde::Serialize>(
    daemon: &mut Client<impl Codec>,
    host: &Host,
    actor: &ActorEnvelope,
    grant: &Grant,
    action_id: ActionId,
    method: Method,
    params: &T,
) -> Result<ParamsValue, ProtocolError> {
    forward_as(daemon, host, actor, grant, action_id, method, params, false).await
}

/// The same, for a frame that says whether its caller may be shown quiet items.
#[allow(clippy::too_many_arguments)]
async fn forward_as<T: serde::Serialize>(
    daemon: &mut Client<impl Codec>,
    host: &Host,
    actor: &ActorEnvelope,
    grant: &Grant,
    action_id: ActionId,
    method: Method,
    params: &T,
    items_readable: bool,
) -> Result<ParamsValue, ProtocolError> {
    let reach = kr_protocol::question::ItemReach {
        link: items_readable,
        file: false,
    };
    forward_reaching(daemon, host, actor, grant, action_id, method, params, reach).await
}

/// The same, for a frame that says which forms of quiet item its caller may be shown.
#[allow(clippy::too_many_arguments)]
async fn forward_reaching<T: serde::Serialize>(
    daemon: &mut Client<impl Codec>,
    host: &Host,
    actor: &ActorEnvelope,
    grant: &Grant,
    action_id: ActionId,
    method: Method,
    params: &T,
    reach: kr_protocol::question::ItemReach,
) -> Result<ParamsValue, ProtocolError> {
    let mutation = mutation_of(host, action_id, method, params);
    let request_id = mutation.request_id;
    // A device's dispatch travels with the lease the daemon took for it, after the worker has
    // acknowledged the revision over the daemon's authority connection.
    let lease = if actor.ingress == ActorIngress::PairedDevice {
        common::announced(daemon, host.environment_id, 1).await;
        Some(common::a_lease(1, 1))
    } else {
        None
    };
    let frame = ControlFrame::Forwarded(Box::new(ForwardedMutation {
        mutation,
        actor: actor.clone(),
        grant_rights: grant.rights.iter().copied().collect(),
        accepted_deadline_boot_ms: U64::new(kr_ipc::clock::boot_elapsed_ms() + 120_000),
        history: grant.history.clone(),
        screen_basis: None,
        workflow_run_id: None,
        lease,
        items_readable: reach.link,
        file_items_readable: reach.file,
    }));
    exchange(daemon, frame, request_id).await
}

/// A read the daemon forwards for a device, holding it to the history scope of its grant.
async fn forward_read<T: serde::Serialize>(
    daemon: &mut Client<impl Codec>,
    actor: &ActorEnvelope,
    grant: &Grant,
    method: Method,
    params: &T,
) -> Result<ParamsValue, ProtocolError> {
    forward_read_as(daemon, actor, grant, method, params, false).await
}

/// The same, for a frame that says whether its caller may be shown quiet items.
async fn forward_read_as<T: serde::Serialize>(
    daemon: &mut Client<impl Codec>,
    actor: &ActorEnvelope,
    grant: &Grant,
    method: Method,
    params: &T,
    items_readable: bool,
) -> Result<ParamsValue, ProtocolError> {
    let reach = kr_protocol::question::ItemReach {
        link: items_readable,
        file: false,
    };
    forward_read_reaching(daemon, actor, grant, method, params, reach).await
}

/// The same, for a frame that says which forms of quiet item its caller may be shown.
async fn forward_read_reaching<T: serde::Serialize>(
    daemon: &mut Client<impl Codec>,
    actor: &ActorEnvelope,
    grant: &Grant,
    method: Method,
    params: &T,
    reach: kr_protocol::question::ItemReach,
) -> Result<ParamsValue, ProtocolError> {
    let request_id = next_request();
    let frame = ControlFrame::ForwardedRead(Box::new(ForwardedRequest {
        request: Request {
            request_id,
            method: method.into(),
            method_version: MethodVersion::V1,
            params: ParamsValue::from_typed(params).expect("encodes"),
        },
        actor: actor.clone(),
        authority_deadline_boot_ms: Nullable::null(),
        history: grant.history.clone(),
        items_readable: reach.link,
        file_items_readable: reach.file,
    }));
    exchange(daemon, frame, request_id).await
}

fn asker() -> VerifiedSource {
    VerifiedSource {
        process: kr_ipc::identity::current_process_start_identity().expect("a process identity"),
        executable: Some("kr-test-agent".to_owned()),
        session_member: true,
        ancestry: true,
        launch_channel: true,
        connection_id: ConnectionId::new(Uuid::from_bytes([3; 16])),
    }
}

fn now() -> Now {
    Now {
        utc_ms: kr_ipc::now_ms(),
        boot_ms: kr_ipc::clock::boot_elapsed_ms(),
    }
}

/// The agent asks, and the question is pending in the worker's ledger.
fn ask(host: &Host, request: &str) -> Question {
    let (asked, _) = host
        .service
        .questions()
        .create(
            &asker(),
            &QuestionCreateParams {
                session_id: host.session_id,
                request_id: request.to_owned(),
                kind: QuestionKind::Confirm,
                context: "Two tests are failing.".to_owned(),
                question: "Push the branch anyway?".to_owned(),
                choices: Vec::new(),
                agent_name: Nullable::some("kr-test-agent".to_owned()),
                requested_expiry_ms: Nullable::some(DurationMs::new(600_000)),
                wait_ms: Nullable::null(),
            },
            now(),
            kr_worker::testing::order_stamp(0),
        )
        .expect("the agent asks");
    asked.question
}

fn yes(host: &Host, question: &Question) -> QuestionAnswerParams {
    QuestionAnswerParams {
        session_id: host.session_id,
        question_id: question.question_id,
        expected_revision: question.revision,
        answer: QuestionAnswer::Decision { decided: true },
    }
}

fn action() -> ActionId {
    ActionId::new(kr_ipc::new_uuid())
}

/// What the worker's ledger holds of a question, whatever any caller was shown.
fn held(host: &Host, question_id: QuestionId) -> Question {
    host.service
        .questions()
        .question(question_id)
        .expect("the question is in the ledger")
}

/// The bytes the journal keeps as an action's result.
fn kept(host: &Host, actor: &ActorId, action_id: ActionId) -> Option<Vec<u8>> {
    use rusqlite::OptionalExtension as _;
    rusqlite::Connection::open_with_flags(
        &host.journal_path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .expect("the journal opens")
    .query_row(
        "SELECT result FROM results WHERE actor_id = ?1 AND action_id = ?2",
        rusqlite::params![actor.as_str(), action_id.get().as_bytes().as_slice()],
        |row| row.get(0),
    )
    .optional()
    .expect("the stored result reads")
}

fn resolved(value: ParamsValue) -> QuestionResolveResult {
    value.to_typed().expect("a resolution result")
}

fn words(value: &impl serde::Serialize) -> String {
    serde_json::to_string(value).expect("encodes")
}

const CONTENT: [&str; 3] = [
    "Push the branch anyway?",
    "Two tests are failing.",
    "kr-test-agent",
];

fn shows_none_of_the_question(value: &impl serde::Serialize) {
    let text = words(value);
    for content in CONTENT {
        assert!(!text.contains(content), "{content:?} in {text}");
    }
}

// ---------------------------------------------------------------------------------------------
// Admission
// ---------------------------------------------------------------------------------------------

/// KR-REQ-10.49: a device that holds `question.respond` answers a question its history reaches,
/// and a question asked before its history's bound, and not named by its grant, is refused as one
/// the session does not hold: the question stays pending, and the refusal says nothing of it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_10_49_a_device_answers_only_a_question_its_history_reaches() {
    let host = host().await;
    let mut daemon = daemon(&host).await;
    let phone = device("phone");
    let asked = ask(&host, "before-the-bound");

    // A bound after the question was asked: it is outside the grant's history.
    let late = reaching(asked.created_at_ms.get() + 1);
    let refused = forward(
        &mut daemon,
        &host,
        &phone,
        &late,
        action(),
        Method::QuestionAnswer,
        &yes(&host, &asked),
    )
    .await
    .expect_err("a question before the bound is not the device's to answer");
    assert_eq!(refused.code, ErrorCode::PermissionDenied, "{refused}");
    shows_none_of_the_question(&refused);
    assert!(
        !refused.message.contains("pending") && !refused.message.contains("revision"),
        "{refused}"
    );
    assert_eq!(held(&host, asked.question_id).state, QuestionState::Pending);

    // It is the refusal an unknown question gets.
    let unknown = QuestionAnswerParams {
        question_id: QuestionId::new(Uuid::from_bytes([77; 16])),
        ..yes(&host, &asked)
    };
    let nothing = forward(
        &mut daemon,
        &host,
        &phone,
        &late,
        action(),
        Method::QuestionAnswer,
        &unknown,
    )
    .await
    .expect_err("no such question");
    assert_eq!(nothing.code, refused.code);

    // The same question, for a grant whose history reaches it.
    let reaches = reaching(asked.created_at_ms.get());
    let answered = resolved(
        forward(
            &mut daemon,
            &host,
            &phone,
            &reaches,
            action(),
            Method::QuestionAnswer,
            &yes(&host, &asked),
        )
        .await
        .expect("the question is answered"),
    );
    assert_eq!(answered.state, QuestionState::Answered);
    assert_eq!(
        held(&host, asked.question_id).state,
        QuestionState::Answered
    );
}

/// KR-REQ-10.49: a cancellation is admitted the way an answer is.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_10_49_a_device_cancels_only_a_question_its_history_reaches() {
    let host = host().await;
    let mut daemon = daemon(&host).await;
    let phone = device("phone");
    let asked = ask(&host, "to-cancel");
    let cancel = QuestionCancelParams {
        session_id: host.session_id,
        question_id: asked.question_id,
        expected_revision: asked.revision,
    };

    let refused = forward(
        &mut daemon,
        &host,
        &phone,
        &reaching(asked.created_at_ms.get() + 1),
        action(),
        Method::QuestionCancel,
        &cancel,
    )
    .await
    .expect_err("a question before the bound is not the device's to cancel");
    assert_eq!(refused.code, ErrorCode::PermissionDenied, "{refused}");
    assert_eq!(held(&host, asked.question_id).state, QuestionState::Pending);

    let cancelled = resolved(
        forward(
            &mut daemon,
            &host,
            &phone,
            &reaching(asked.created_at_ms.get()),
            action(),
            Method::QuestionCancel,
            &cancel,
        )
        .await
        .expect("cancelled"),
    );
    assert_eq!(cancelled.state, QuestionState::Cancelled);
}

/// KR-REQ-10.51: a grant that names a question reaches it while it is open, whatever its bound, and
/// a grant that names another does not.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_10_51_a_grant_that_names_a_pending_question_may_answer_it_and_one_that_names_another_may_not()
 {
    let host = host().await;
    let mut daemon = daemon(&host).await;
    let phone = device("phone");
    let asked = ask(&host, "named");
    let after = asked.created_at_ms.get() + 10_000;

    let names_another = Grant {
        rights: vec![ActionRight::SessionView, ActionRight::QuestionRespond],
        history: Some(scope(
            Some(after),
            &[QuestionId::new(Uuid::from_bytes([66; 16]))],
        )),
    };
    forward(
        &mut daemon,
        &host,
        &phone,
        &names_another,
        action(),
        Method::QuestionAnswer,
        &yes(&host, &asked),
    )
    .await
    .expect_err("a question the grant does not name, from before its bound");

    let names_it = Grant {
        rights: vec![ActionRight::SessionView, ActionRight::QuestionRespond],
        history: Some(scope(Some(after), &[asked.question_id])),
    };
    let answered = resolved(
        forward(
            &mut daemon,
            &host,
            &phone,
            &names_it,
            action(),
            Method::QuestionAnswer,
            &yes(&host, &asked),
        )
        .await
        .expect("a named, pending question is the grant's to answer"),
    );
    assert_eq!(answered.state, QuestionState::Answered);
}

/// KR-REQ-10.49: a grant with no retained history, and one with no scope at all, answer nothing a
/// grant must reach; only the local owner answers whatever it likes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_10_49_a_grant_with_no_history_and_a_caller_with_no_scope_answer_nothing_but_what_they_name()
 {
    let host = host().await;
    let mut daemon = daemon(&host).await;
    let phone = device("phone");
    let asked = ask(&host, "no-history");

    let no_history = Grant {
        rights: vec![ActionRight::SessionView, ActionRight::QuestionRespond],
        history: Some(scope(None, &[])),
    };
    // The live screen is not a retained history: a grant that adds it has no bound all the same.
    let no_history_and_the_live_screen = Grant {
        rights: vec![ActionRight::SessionView, ActionRight::QuestionRespond],
        history: Some(HistoryScope {
            include_live_screen: true,
            ..scope(None, &[])
        }),
    };
    let unscoped = Grant {
        rights: vec![ActionRight::SessionView, ActionRight::QuestionRespond],
        history: None,
    };
    for grant in [&no_history, &no_history_and_the_live_screen, &unscoped] {
        forward(
            &mut daemon,
            &host,
            &phone,
            grant,
            action(),
            Method::QuestionAnswer,
            &yes(&host, &asked),
        )
        .await
        .expect_err("nothing reaches it");
    }
    assert_eq!(held(&host, asked.question_id).state, QuestionState::Pending);

    // The local owner, on the worker's own socket, answers it.
    let mut local = owner(&host).await;
    let value = within(
        "the owner's answer",
        local.mutate(
            Method::QuestionAnswer,
            action(),
            host.target(),
            &yes(&host, &asked),
        ),
    )
    .await
    .expect("the call reaches the worker")
    .expect("the owner answers");
    let answered = resolved(value);
    assert_eq!(answered.state, QuestionState::Answered);
    assert!(
        answered.question().is_some(),
        "the owner is shown everything"
    );
}

/// KR-REQ-10.49: answering needs `question.respond` and nothing else, so a grant that holds no
/// `session.view` answers a question its history reaches, and is told the state of it and no word
/// of what it asked.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_10_49_a_respond_only_grant_answers_and_is_shown_no_content() {
    let host = host().await;
    let mut daemon = daemon(&host).await;
    let phone = device("phone");
    let asked = ask(&host, "respond-only");
    let respond_only = Grant {
        rights: vec![ActionRight::QuestionRespond],
        history: Some(scope(Some(0), &[])),
    };
    let first = action();
    let answered = resolved(
        forward(
            &mut daemon,
            &host,
            &phone,
            &respond_only,
            first,
            Method::QuestionAnswer,
            &yes(&host, &asked),
        )
        .await
        .expect("a grant that may respond answers"),
    );
    assert_eq!(answered.state, QuestionState::Answered);
    assert_eq!(answered.question_id, asked.question_id);
    assert_eq!(answered.question(), None, "no session.view, no content");
    shows_none_of_the_question(&answered);
    // The ledger holds it whole.
    assert_eq!(
        held(&host, asked.question_id).state,
        QuestionState::Answered
    );
}

// ---------------------------------------------------------------------------------------------
// What a first answer and a replay show
// ---------------------------------------------------------------------------------------------

/// KR-REQ-10.49: the first answer shows the question to a device whose history reaches it; a retry
/// after the grant narrowed shows only the state, and the stored result is the bytes it was and
/// a reused identifier with another payload is still a conflict.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_10_49_a_retry_after_the_grant_narrows_shows_the_state_and_changes_nothing_kept() {
    let host = host().await;
    let mut daemon = daemon(&host).await;
    let phone = device("phone");
    let asked = ask(&host, "narrowing");
    let wide = reaching(asked.created_at_ms.get());
    let first = action();
    let params = yes(&host, &asked);

    let answered = resolved(
        forward(
            &mut daemon,
            &host,
            &phone,
            &wide,
            first,
            Method::QuestionAnswer,
            &params,
        )
        .await
        .expect("answered"),
    );
    let shown = answered
        .question()
        .expect("the first answer shows the question");
    assert_eq!(shown.state, QuestionState::Answered);
    assert_eq!(shown.question, "Push the branch anyway?");
    let stored = kept(&host, &phone.actor_id, first).expect("a result is kept");

    // The same grant, read again: still shown, because its history reaches the question.
    let again = resolved(
        forward(
            &mut daemon,
            &host,
            &phone,
            &wide,
            first,
            Method::QuestionAnswer,
            &params,
        )
        .await
        .expect("a duplicate is answered"),
    );
    assert_eq!(again.question(), Some(shown));

    // The grant narrows: the question is now before its bound.
    let narrow = reaching(asked.created_at_ms.get() + 1);
    let retried = resolved(
        forward(
            &mut daemon,
            &host,
            &phone,
            &narrow,
            first,
            Method::QuestionAnswer,
            &params,
        )
        .await
        .expect("a duplicate is still answered"),
    );
    assert_eq!(retried.question(), None);
    assert_eq!(retried.state, QuestionState::Answered);
    assert_eq!(retried.question_id, asked.question_id);
    assert_eq!(retried.revision, shown.revision);
    shows_none_of_the_question(&retried);

    // Nothing kept moved: the same bytes, the same receipt revision, and a reused identifier with
    // another payload is still a conflict.
    assert_eq!(kept(&host, &phone.actor_id, first), Some(stored));
    let other = QuestionAnswerParams {
        answer: QuestionAnswer::Decision { decided: false },
        ..params
    };
    let conflict = forward(
        &mut daemon,
        &host,
        &phone,
        &wide,
        first,
        Method::QuestionAnswer,
        &other,
    )
    .await
    .expect_err("a reused identifier with another payload");
    assert_eq!(conflict.code, ErrorCode::IdConflict);
}

/// KR-REQ-10.51: a device whose grant names a pending question is shown it in the first answer it
/// gives, because it was admitted while the question was open, and not in a retry, because the
/// question has ended by then and the grant's bound decides.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_10_51_a_named_question_is_shown_to_its_first_answer_and_not_to_a_retry() {
    let host = host().await;
    let mut daemon = daemon(&host).await;
    let phone = device("phone");
    let asked = ask(&host, "named-first");
    let named = Grant {
        rights: vec![ActionRight::SessionView, ActionRight::QuestionRespond],
        history: Some(scope(
            Some(asked.created_at_ms.get() + 10_000),
            &[asked.question_id],
        )),
    };
    let first = action();
    let params = yes(&host, &asked);

    let answered = resolved(
        forward(
            &mut daemon,
            &host,
            &phone,
            &named,
            first,
            Method::QuestionAnswer,
            &params,
        )
        .await
        .expect("answered"),
    );
    assert!(answered.question().is_some(), "the first answer shows it");

    let retried = resolved(
        forward(
            &mut daemon,
            &host,
            &phone,
            &named,
            first,
            Method::QuestionAnswer,
            &params,
        )
        .await
        .expect("a duplicate is answered"),
    );
    assert_eq!(retried.question(), None, "the question has ended");
    assert_eq!(retried.state, QuestionState::Answered);
}

/// KR-REQ-10.49: a retry of a cancellation is held the same way.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_10_49_a_retried_cancellation_is_shown_as_an_answer_is() {
    let host = host().await;
    let mut daemon = daemon(&host).await;
    let phone = device("phone");
    let asked = ask(&host, "cancel-retry");
    let cancel = QuestionCancelParams {
        session_id: host.session_id,
        question_id: asked.question_id,
        expected_revision: asked.revision,
    };
    let first = action();
    let wide = reaching(0);
    let cancelled = resolved(
        forward(
            &mut daemon,
            &host,
            &phone,
            &wide,
            first,
            Method::QuestionCancel,
            &cancel,
        )
        .await
        .expect("cancelled"),
    );
    assert!(cancelled.question().is_some());
    let narrow = reaching(asked.created_at_ms.get() + 1);
    let retried = resolved(
        forward(
            &mut daemon,
            &host,
            &phone,
            &narrow,
            first,
            Method::QuestionCancel,
            &cancel,
        )
        .await
        .expect("a duplicate is answered"),
    );
    assert_eq!(retried.question(), None);
    assert_eq!(retried.state, QuestionState::Cancelled);
}

// ---------------------------------------------------------------------------------------------
// action.read
// ---------------------------------------------------------------------------------------------

async fn read_action(
    daemon: &mut Client<impl Codec>,
    actor: &ActorEnvelope,
    grant: &Grant,
    action_id: ActionId,
) -> Result<ActionReadResult, ProtocolError> {
    forward_read(
        daemon,
        actor,
        grant,
        Method::ActionRead,
        &ActionReadParams {
            action_id,
            session_id: None,
        },
    )
    .await
    .map(|value| value.to_typed().expect("a receipt and its result"))
}

/// KR-REQ-10.49 and KR-REQ-23.34: `action.read` shows the owner everything, a device whose history
/// reaches the question the same, a device whose history does not reach it the receipt's state and
/// a withheld marker, and a device the daemon sent no scope for the state alone.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_23_34_action_read_shows_each_reader_what_its_authority_reaches() {
    let host = host().await;
    let mut daemon = daemon(&host).await;
    let phone = device("phone");
    let asked = ask(&host, "read");
    let first = action();
    forward(
        &mut daemon,
        &host,
        &phone,
        &reaching(0),
        first,
        Method::QuestionAnswer,
        &yes(&host, &asked),
    )
    .await
    .expect("answered");

    let shown = |read: &ActionReadResult| -> QuestionResolveResult {
        read.result
            .as_ref()
            .expect("a result is retained")
            .to_typed()
            .expect("a resolution result")
    };

    let reaching_read = read_action(&mut daemon, &phone, &reaching(0), first)
        .await
        .expect("read");
    assert_eq!(reaching_read.receipt.state, ReceiptState::Applied);
    assert!(shown(&reaching_read).question().is_some());

    let narrow = read_action(
        &mut daemon,
        &phone,
        &reaching(asked.created_at_ms.get() + 1),
        first,
    )
    .await
    .expect("read");
    assert_eq!(narrow.receipt.state, ReceiptState::Applied);
    assert_eq!(shown(&narrow).question(), None);
    assert_eq!(shown(&narrow).state, QuestionState::Answered);
    shows_none_of_the_question(&narrow);

    let unscoped = read_action(
        &mut daemon,
        &phone,
        &Grant {
            rights: vec![ActionRight::SessionView],
            history: None,
        },
        first,
    )
    .await
    .expect("read");
    assert_eq!(unscoped.receipt.state, ReceiptState::Applied);
    assert_eq!(shown(&unscoped).question(), None);
    shows_none_of_the_question(&unscoped);

    // The owner reads what its device did, as the device. The receipt is keyed by the actor, so
    // the owner reads its own: an answer it gives itself.
    let mut local = owner(&host).await;
    let own = action();
    let value = within(
        "the owner's answer",
        local.mutate(
            Method::QuestionAnswer,
            own,
            host.target(),
            &yes(&host, &ask(&host, "owner")),
        ),
    )
    .await
    .expect("the call reaches the worker")
    .expect("answered");
    assert!(resolved(value).question().is_some());
    let owner_read: ActionReadResult = within(
        "the owner's read",
        local.request(
            Method::ActionRead,
            &ActionReadParams {
                action_id: own,
                session_id: None,
            },
        ),
    )
    .await
    .expect("the call reaches the worker")
    .expect("the owner reads")
    .to_typed()
    .expect("a receipt");
    assert!(shown(&owner_read).question().is_some());
}

/// KR-REQ-10.49: a receipt's error text is the owner's alone. A refused answer's receipt keeps its
/// state, its code and its revision for the device that sent it, and loses the message, in
/// `action.read` and in a retry that answers with the receipt.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_10_49_a_devices_receipt_keeps_its_code_and_loses_its_error_text() {
    let host = host().await;
    let mut daemon = daemon(&host).await;
    let phone = device("phone");
    let asked = ask(&host, "stale");
    let wide = reaching(0);
    // An answer to a revision that is not the question's: it is refused before it is dispatched,
    // and the refusal is what the receipt keeps.
    let stale = QuestionAnswerParams {
        expected_revision: kr_protocol::ids::QuestionRevision::new(asked.revision.get() + 5),
        ..yes(&host, &asked)
    };
    let first = action();
    let refusal = forward(
        &mut daemon,
        &host,
        &phone,
        &wide,
        first,
        Method::QuestionAnswer,
        &stale,
    )
    .await
    .expect_err("a stale revision is refused");
    assert_eq!(refusal.code, ErrorCode::DraftConflict, "{refusal}");

    let read = read_action(&mut daemon, &phone, &wide, first)
        .await
        .expect("the receipt reads");
    assert_eq!(read.receipt.state, ReceiptState::Rejected);
    assert!(read.result.0.is_none());
    let error = read.receipt.error.as_ref().expect("the error is recorded");
    assert_eq!(error.code, ErrorCode::DraftConflict);
    assert!(read.receipt.error_withheld);
    assert!(
        !error.message.contains("revision"),
        "the device is not told the question's revision: {}",
        error.message
    );

    // A retry is answered with the receipt as it stands, shown the same way.
    let retry = forward(
        &mut daemon,
        &host,
        &phone,
        &wide,
        first,
        Method::QuestionAnswer,
        &stale,
    )
    .await
    .expect("a duplicate is answered with its receipt");
    let receipt: ReceiptResponse = retry.to_typed().expect("a receipt response");
    assert_eq!(receipt.receipt.state, ReceiptState::Rejected);
    assert!(receipt.receipt.error_withheld);
    let kept_error = receipt.receipt.error.as_ref().expect("an error");
    assert_eq!(kept_error.code, ErrorCode::DraftConflict);
    assert!(!kept_error.message.contains("revision"));
}

/// KR-REQ-10.49: the local owner reads a refusal's text as it was written.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_10_49_the_owner_reads_a_refusals_text_whole() {
    let host = host().await;
    let asked = ask(&host, "owner-stale");
    let mut local = owner(&host).await;
    let stale = QuestionAnswerParams {
        expected_revision: kr_protocol::ids::QuestionRevision::new(asked.revision.get() + 5),
        ..yes(&host, &asked)
    };
    let first = action();
    within(
        "the owner's answer",
        local.mutate(Method::QuestionAnswer, first, host.target(), &stale),
    )
    .await
    .expect("the call reaches the worker")
    .expect_err("refused");
    let read: ActionReadResult = within(
        "the owner's read",
        local.request(
            Method::ActionRead,
            &ActionReadParams {
                action_id: first,
                session_id: None,
            },
        ),
    )
    .await
    .expect("the call reaches the worker")
    .expect("the owner reads")
    .to_typed()
    .expect("a receipt");
    assert!(!read.receipt.error_withheld);
    let error = read.receipt.error.as_ref().expect("an error");
    assert!(error.message.contains("revision"), "{}", error.message);
}

// ---------------------------------------------------------------------------------------------
// The ingresses a worker serves
// ---------------------------------------------------------------------------------------------

/// KR-REQ-23.34: a workflow is not an ingress a worker serves, for `action.read` or for a
/// mutation: no door at this worker answers it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_23_34_a_workflow_ingress_reaches_neither_a_read_of_a_receipt_nor_a_mutation() {
    let host = host().await;
    let mut daemon = daemon(&host).await;
    let asked = ask(&host, "workflow");
    let mut workflow = device("workflow");
    workflow.ingress = ActorIngress::Workflow;
    workflow.device_id = Nullable::null();
    let grant = reaching(0);

    let refused = forward(
        &mut daemon,
        &host,
        &workflow,
        &grant,
        action(),
        Method::QuestionAnswer,
        &yes(&host, &asked),
    )
    .await
    .expect_err("a workflow does not answer a question");
    assert_eq!(refused.code, ErrorCode::PermissionDenied, "{refused}");
    let refused = read_action(&mut daemon, &workflow, &grant, action())
        .await
        .expect_err("a workflow does not read a receipt");
    assert_eq!(refused.code, ErrorCode::PermissionDenied, "{refused}");
    assert_eq!(held(&host, asked.question_id).state, QuestionState::Pending);
}

// ---------------------------------------------------------------------------------------------
// The fence on a settled result while its removal is owed or the privacy state cannot be read
// ---------------------------------------------------------------------------------------------

async fn expect_output(runtime: &SessionRuntime, expected: &[u8]) {
    within("the shell's output", async {
        loop {
            let page = runtime
                .session()
                .history_page(0, 64)
                .expect("the output reads");
            assert!(expected.starts_with(page.bytes.as_slice()));
            if page.bytes.as_slice() == expected {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await;
}

async fn terminal_keys(host: &Host, client: &mut LocalClient) -> common::Keys {
    use kr_protocol::attachment::{
        AttachMode, AttachmentCapability, SessionAttachParams, SessionAttachResult,
    };
    let mut requested = CanonicalSet::new();
    requested.insert(AttachmentCapability::ObserveTerminal);
    requested.insert(AttachmentCapability::Input);
    let attached: SessionAttachResult = within(
        "terminal attachment",
        client.mutate(
            Method::SessionAttach,
            action(),
            host.target(),
            &SessionAttachParams {
                session_id: host.session_id,
                mode: AttachMode::Terminal,
                claim_geometry: false,
                dimensions: Nullable::some(Dimensions::new(80, 24)),
                terminal_profile_id: Nullable::some("xterm-256color".to_owned()),
                requested,
            },
        ),
    )
    .await
    .expect("the call reaches the worker")
    .expect("attaches")
    .to_typed()
    .expect("decodes");
    within(
        "the input lease",
        common::take_the_keys(
            client,
            host.environment_id,
            host.session_id,
            attached.attachment.attachment_id,
        ),
    )
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_new_controller_adopts_the_live_worker_and_continues_its_output() {
    let host =
        running("stty -echo -echonl && printf keep && read -r line && printf second && exec cat")
            .await;
    let first = daemon(&host).await;
    let runtime = host.service.runtime();
    expect_output(runtime, b"keep").await;
    drop(first);
    let _second = daemon_at(&host, 2).await;
    let mut client = owner(&host).await;
    let mut keys = terminal_keys(&host, &mut client).await;
    keys.type_bytes(runtime, b"go\n");
    expect_output(runtime, b"keepsecond").await;
    {
        let session = runtime.session();
        assert_eq!(session.retained_output_bytes(), 10);
        assert_eq!(
            session
                .history_page(4, 64)
                .expect("next page")
                .bytes
                .as_slice(),
            b"second"
        );
    }
    let (_, gate) = runtime.close(kr_protocol::session::ClosureReason::CloseRequested);
    gate.release();
    let closed = within("the worker closes", runtime.wait_closed()).await;
    assert_eq!(closed.session_id, host.session_id);
    assert_eq!(
        closed.reason,
        kr_protocol::session::ClosureReason::CloseRequested
    );
}

async fn answered_question() -> (Host, QuestionAnswerParams, ActionId, Vec<u8>) {
    let first = host().await;
    let mut daemon = daemon(&first).await;
    let asked = ask(&first, "fenced");
    let params = yes(&first, &asked);
    let answered = action();
    forward(
        &mut daemon,
        &first,
        &device("phone"),
        &reaching(0),
        answered,
        Method::QuestionAnswer,
        &params,
    )
    .await
    .expect("answered");
    let stored = kept(&first, &device("phone").actor_id, answered).expect("a result is kept");
    drop(daemon);
    (first, params, answered, stored)
}

async fn fenced_after_an_answer(
    prepare: impl FnOnce(&Host),
) -> (Host, QuestionAnswerParams, ActionId, Vec<u8>) {
    let answered = answered_question().await;
    let host = &answered.0;
    prepare(host);
    assert!(
        host.service
            .runtime()
            .session()
            .privacy_cleanup_failure()
            .is_some()
    );
    answered
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_closed_session_recovers_the_answer_only_after_its_privacy_record_reads_off() {
    let (host, _, answered, stored) = answered_question().await;
    let runtime = host.service.runtime();
    let (_, gate) = runtime.close(kr_protocol::session::ClosureReason::CloseRequested);
    gate.release();
    let closed = within("the session closes", runtime.wait_closed()).await;
    assert_eq!(
        closed.reason,
        kr_protocol::session::ClosureReason::CloseRequested
    );
    corrupt_generation(&host);
    let mut session = TerminalSession::open(host.config.clone()).expect("opens for recovery");
    assert!(session.launch().is_err());
    let actor = device("phone").actor_id;
    let journal = session.journal().expect("the journal");
    assert_eq!(
        journal
            .read(actor.clone(), answered)
            .expect("the receipt reads")
            .expect("the answer")
            .state,
        ReceiptState::Applied
    );
    assert_eq!(
        journal
            .read_result(&actor, answered)
            .expect("the result reads"),
        None
    );
    assert_eq!(kept(&host, &actor, answered), Some(stored.clone()));
    set_record(&host, 0, 0);
    session.collect_expired();
    assert!(session.privacy_cleanup_failure().is_none());
    assert_eq!(
        session
            .journal()
            .expect("the journal")
            .read_result(&actor, answered)
            .expect("the result reads"),
        Some(stored)
    );
}

/// What a device reads from the receipt and what it sees when it asks again with
/// the same payload: the question each shows, or `None` where the result is not shown.
async fn what_the_readers_show(
    host: &Host,
    daemon: &mut BoundLink,
    params: &QuestionAnswerParams,
    answered: ActionId,
) -> (Option<String>, Option<String>) {
    let phone = device("phone");
    let read = read_action(daemon, &phone, &reaching(0), answered)
        .await
        .expect("the receipt reads");
    assert_eq!(read.receipt.state, ReceiptState::Applied);
    let read_shows = read.result.as_ref().map(|result| {
        resolved(result.clone())
            .question()
            .expect("a result that is shown shows the question")
            .question
            .clone()
    });
    let again = forward(
        daemon,
        host,
        &phone,
        &reaching(0),
        answered,
        Method::QuestionAnswer,
        params,
    )
    .await
    .expect("a duplicate is answered");
    // A duplicate with no result to give is answered with the receipt as it stands.
    let replay_shows = match again.to_typed::<ReceiptResponse>() {
        Ok(response) => {
            assert_eq!(response.receipt.state, ReceiptState::Applied);
            None
        }
        Err(_) => Some(
            resolved(again)
                .question()
                .expect("a result that is shown shows the question")
                .question
                .clone(),
        ),
    };
    (read_shows, replay_shows)
}

fn the_question() -> Option<String> {
    Some("Push the branch anyway?".to_owned())
}

fn set_record(host: &Host, generation: i64, enabled: i64) {
    rusqlite::Connection::open(&host.journal_path)
        .expect("the journal")
        .execute(
            "UPDATE privacy SET generation = ?1, enabled = ?2 WHERE id = 1",
            [generation, enabled],
        )
        .expect("the record changes");
}

fn collect(host: &Host) -> bool {
    let mut session = host.service.runtime().session();
    session.collect_expired();
    session.privacy_cleanup_failure().is_none()
}

fn corrupt_generation(host: &Host) {
    rusqlite::Connection::open(&host.journal_path)
        .expect("the journal")
        .execute(
            "UPDATE privacy SET generation = 'unreadable' WHERE id = 1",
            [],
        )
        .expect("the record is made unreadable");
}

fn dispute_a_later_release(host: &Host) {
    set_record(host, -1, 0);
    let mut session = host.service.runtime().session();
    assert!(
        session
            .disable_privacy(kr_worker::privacy::PrivacyGeneration::new(2))
            .is_err()
    );
    session.collect_expired();
    assert!(session.journal().unwrap().read_privacy().is_err());
}

/// A session that cannot read its privacy state shows neither `action.read` nor a duplicate of
/// the action the result it kept, and shows both whole once the state reads as off.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_result_is_not_shown_while_the_state_cannot_be_read_and_is_shown_again_when_it_reads_off()
{
    let (host, params, answered, stored) = answered_question().await;
    let mut daemon = daemon(&host).await;
    set_record(&host, -1, 0);
    assert_eq!(
        what_the_readers_show(&host, &mut daemon, &params, answered).await,
        (None, None)
    );
    assert_eq!(
        kept(&host, &device("phone").actor_id, answered),
        Some(stored.clone())
    );
    // No later release was reported. Restore the original generation.
    set_record(&host, 0, 0);
    assert!(collect(&host));
    assert_eq!(
        what_the_readers_show(&host, &mut daemon, &params, answered).await,
        (the_question(), the_question())
    );
    assert_eq!(
        kept(&host, &device("phone").actor_id, answered),
        Some(stored),
        "nothing that was never private was removed"
    );
}

/// An off-to-off advance is a dispute, even when the row was unreadable
/// at the time. Replacing it with either off generation cannot settle it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_edited_release_does_not_disclose_a_disputed_receipt() {
    let (host, params, answered, stored) = fenced_after_an_answer(dispute_a_later_release).await;
    let mut daemon = daemon(&host).await;
    for generation in [-1, 0, 2] {
        set_record(&host, generation, 0);
        assert!(!collect(&host), "a row edit authorised a later release");
        assert_eq!(
            what_the_readers_show(&host, &mut daemon, &params, answered).await,
            (None, None)
        );
        assert_eq!(
            kept(&host, &device("phone").actor_id, answered).as_ref(),
            Some(&stored),
            "the disputed receipt must survive until a real activation"
        );
    }
}

/// A real enabling at the repaired generation removes the result.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_result_is_removed_when_a_state_that_could_not_be_read_reads_on() {
    let (host, params, answered, _) = fenced_after_an_answer(dispute_a_later_release).await;
    let mut daemon = daemon(&host).await;
    assert_eq!(
        what_the_readers_show(&host, &mut daemon, &params, answered).await,
        (None, None)
    );
    set_record(&host, 3, 1);
    host.service
        .runtime()
        .session()
        .enable_privacy(kr_worker::privacy::PrivacyGeneration::new(3), &mut [])
        .expect("privacy enabled");
    assert!(collect(&host));
    assert_eq!(
        what_the_readers_show(&host, &mut daemon, &params, answered).await,
        (None, None)
    );
    assert_eq!(kept(&host, &device("phone").actor_id, answered), None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_result_is_not_shown_while_its_removal_is_owed() {
    let (host, params, answered, stored) = fenced_after_an_answer(|host| {
        let store = rusqlite::Connection::open(&host.journal_path).expect("the journal");
        store
            .execute_batch(
                "CREATE TRIGGER refuse_removal BEFORE DELETE ON results
                 BEGIN SELECT RAISE(ABORT, 'the store refuses'); END;",
            )
            .expect("the store is made to refuse");
        host.service
            .runtime()
            .session()
            .enable_privacy(kr_worker::privacy::PrivacyGeneration::new(1), &mut [])
            .expect("privacy enabled");
    })
    .await;
    let mut daemon = daemon(&host).await;
    assert_eq!(
        what_the_readers_show(&host, &mut daemon, &params, answered).await,
        (None, None)
    );
    assert_eq!(
        kept(&host, &device("phone").actor_id, answered),
        Some(stored)
    );

    rusqlite::Connection::open(&host.journal_path)
        .expect("the journal")
        .execute_batch("DROP TRIGGER refuse_removal")
        .expect("the store accepts again");
    assert!(collect(&host));
    assert_eq!(
        what_the_readers_show(&host, &mut daemon, &params, answered).await,
        (None, None)
    );
    assert_eq!(kept(&host, &device("phone").actor_id, answered), None);
}

async fn tell_privacy(
    host: &Host,
    controller: &mut BoundLink,
    generation: u64,
    enabled: bool,
) -> PrivacyCompletion {
    within("privacy acknowledgement", async {
        controller
            .send(&ControlFrame::PrivacyGeneration(PrivacyGenerationNotice {
                environment_id: host.environment_id,
                generation: U64::new(generation),
                enabled,
            }))
            .await
            .expect("privacy notice");
        for _ in 0..32 {
            match controller.recv().await.expect("privacy reply") {
                ControlFrame::PrivacyGenerationAck(ack) => {
                    assert_eq!(ack.session_id, host.session_id);
                    assert_eq!(ack.generation.get(), generation);
                    assert_eq!(ack.enabled, enabled);
                    return ack.completion;
                }
                ControlFrame::Event(_) | ControlFrame::Notification(_) => {}
                _ => panic!("unexpected privacy reply"),
            }
        }
        panic!("missing privacy acknowledgement");
    })
    .await
}

// The authority link alone cannot complete an enabling. The attention
// link must name the generation it read from the worker's fence.
async fn start_private_interval(host: &Host, first: &mut BoundLink) {
    use kr_protocol::attention::AttentionTextRequest;

    assert_eq!(
        tell_privacy(host, first, 1, true).await,
        PrivacyCompletion::Reconciling {
            outstanding: vec![PrivacyOutstanding {
                subsystem: "attention".to_owned(),
                count: U64::new(1),
            }],
        },
        "the first controller has not yet recorded generation one"
    );
    assert_eq!(host.service.runtime().session().retained_output_bytes(), 0);
    let mut attention = controller_link(host, 1, ControllerConnectionRole::Attention).await;
    within("the attention request", async {
        let ControlFrame::AttentionBarrier(statement) =
            attention.recv().await.expect("initial fence")
        else {
            panic!("the first attention frame must state the fence");
        };
        assert!(!statement.raised);
        assert_eq!(statement.generation, Nullable::some(U64::new(1)));
        let request_id = next_request();
        attention
            .send(&ControlFrame::AttentionText(AttentionTextRequest {
                request_id,
                records: vec![],
                recorded_generation: statement.generation,
            }))
            .await
            .expect("name the generation");
        let ControlFrame::AttentionTextAnswer(answer) =
            attention.recv().await.expect("attention answer")
        else {
            panic!("the worker refused the recorded generation");
        };
        assert_eq!(answer.request_id, request_id);
        assert_eq!(answer.privacy_generation, statement.generation);
        assert!(answer.texts.is_empty());
        assert_eq!(answer.release_until_boot_ms, U64::ZERO);
    })
    .await;
    assert_eq!(
        tell_privacy(host, first, 1, true).await,
        PrivacyCompletion::Complete,
        "the attention request named generation one"
    );
}

async fn wait_for_screen(runtime: &SessionRuntime, cursor: u64, line: &str) {
    within("the completed terminal sequence", async {
        loop {
            {
                let session = runtime.session();
                assert!(session.closure().is_none());
                assert!(session.output_cursor() <= cursor, "unexpected shell output");
                if session.engine().ground_boundary() == Some(cursor) {
                    assert_eq!(session.output_cursor(), cursor);
                    assert_eq!(session.engine().settled_cursor(), cursor);
                    assert_eq!(session.engine().visible_text().lines, [line]);
                    return;
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await;
}

// Each read holds the shell at a known byte offset. Both controllers must
// authenticate the same worker, and the same root must finish the sequence.
async fn adopt_between(prefix: &[u8], suffix: &[u8], line: &str, private: bool) {
    fn octal(bytes: &[u8]) -> String {
        use std::fmt::Write as _;
        let mut escaped = String::new();
        for byte in bytes {
            write!(escaped, "\\{byte:03o}").expect("octal");
        }
        escaped
    }
    let host=running(&format!(
        "stty -echo -echonl && printf 'keep{}' && read -r line && printf '{}second' && read -r line && printf '+' && read -r line",
        octal(prefix),octal(suffix)
    )).await;
    let runtime = host.service.runtime();
    let root = runtime.session().root_identity().expect("original root");
    let first_bytes = [b"keep".as_slice(), prefix].concat();
    let whole = [first_bytes.as_slice(), suffix, b"second"].concat();
    let end = whole.len() as u64;
    let check_live = || {
        let session = runtime.session();
        assert_eq!(session.id(), host.session_id);
        assert_eq!(
            session.root_identity().as_ref(),
            Some(&root),
            "adoption replaced the root"
        );
        assert!(session.closure().is_none());
        assert!(
            session
                .journal()
                .expect("journal")
                .read_closure(host.session_id)
                .expect("closure record")
                .is_none(),
            "premature closure"
        );
    };
    let check_prefix = || {
        check_live();
        let session = runtime.session();
        assert_eq!(session.output_cursor(), first_bytes.len() as u64);
        assert_eq!(session.engine().settled_cursor(), 4);
        assert_eq!(
            session.engine().ground_boundary().is_some(),
            prefix.is_empty()
        );
        if !prefix.is_empty() {
            assert!(session.engine().output_cursor() < session.output_cursor());
        }
    };
    let mut first = daemon(&host).await;
    expect_output(runtime, &first_bytes).await;
    check_prefix();
    if private {
        start_private_interval(&host, &mut first).await;
        assert_eq!(runtime.session().retained_output_bytes(), 0);
    }
    drop(first);
    let mut second = daemon_at(&host, 2).await;
    check_prefix();
    let mut client = owner(&host).await;
    let mut keys = terminal_keys(&host, &mut client).await;
    check_prefix();
    keys.type_bytes(runtime, b"finish\n");
    wait_for_screen(runtime, end, line).await;
    check_live();
    if private {
        let page = runtime
            .session()
            .history_page(0, 64)
            .expect("private history");
        assert!(page.bytes.is_empty() && page.gap.as_ref().is_some());
        assert_eq!(runtime.session().retained_output_bytes(), 0);
        assert_eq!(
            tell_privacy(&host, &mut second, 2, false).await,
            PrivacyCompletion::Complete,
            "the second controller released privacy at generation two"
        );
    } else {
        expect_output(runtime, &whole).await;
    }
    keys.type_bytes(runtime, b"continue\n");
    wait_for_screen(runtime, end + 1, &format!("{line}+")).await;
    check_live();
    let page = runtime
        .session()
        .history_page(0, 64)
        .expect("retained history");
    assert_eq!(page.next_cursor.get(), end + 1);
    if private {
        assert_eq!(page.from_cursor.get(), end);
        let gap = page.gap.as_ref().expect("private range");
        assert_eq!(gap.from_cursor.get(), 0);
        assert_eq!(gap.to_cursor.get(), end);
        assert_eq!(page.bytes.as_slice(), b"+");
        assert_eq!(runtime.session().retained_output_bytes(), 1);
    } else {
        assert_eq!(page.from_cursor.get(), 0);
        assert!(page.gap.as_ref().is_none());
        assert_eq!(page.bytes.as_slice(), [whole.as_slice(), b"+"].concat());
    }
    let (_, gate) = runtime.close(kr_protocol::session::ClosureReason::CloseRequested);
    gate.release();
    let closed = within("the original worker closes", runtime.wait_closed()).await;
    assert_eq!(
        closed.reason,
        kr_protocol::session::ClosureReason::CloseRequested
    );
    assert_eq!(closed.session_id, host.session_id);
    let recorded = kr_worker::journal::Journal::open_read_only(&host.journal_path)
        .expect("reopen")
        .read_closure(host.session_id)
        .expect("read closure");
    assert_eq!(recorded.as_ref(), Some(&closed));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn live_adoption_continues_plain_text() {
    adopt_between(b"", b"", "keepsecond", false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn live_adoption_completes_a_utf8_scalar() {
    adopt_between(b"\xe2\x82", b"\xac", "keep€second", false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn live_adoption_completes_a_cursor_movement() {
    adopt_between(b"\x1b[3", b"C", "keep   second", false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn live_adoption_completes_an_operating_system_command() {
    adopt_between(b"\x1b]2;title", b"-tail\x07", "keepsecond", false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn live_adoption_completes_a_device_control_string() {
    adopt_between(b"\x1bPincomplete", b"-tail\x1b\\", "keepsecond", false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn live_adoption_preserves_a_private_interval_across_a_split_scalar() {
    adopt_between(b"\xe2\x82", b"\xac", "keep€second", true).await;
}

// ---------------------------------------------------------------------------------------------
// Quiet items: who reads one
// ---------------------------------------------------------------------------------------------

const ITEM_ADDRESS: &str = "https://example.com/reader-matrix-9c1e";

/// A program of the session raises a link item, and it is pending in the worker's ledger.
fn raise_item(host: &Host, request: &str) -> Question {
    let (raised, _) = host
        .service
        .questions()
        .create_item(
            &asker(),
            &ItemCreateParams {
                session_id: host.session_id,
                request_id: request.to_owned(),
                agent_name: Nullable::null(),
                item: ItemInput::Link {
                    address: ITEM_ADDRESS.to_owned(),
                },
            },
            now(),
            kr_worker::testing::order_stamp(0),
        )
        .expect("the program raises the item");
    raised.item
}

fn every_question_of(host: &Host) -> QuestionReadParams {
    QuestionReadParams {
        session_id: host.session_id,
        question_id: Nullable::null(),
        include_resolved: true,
    }
}

fn named_question_of(host: &Host, question_id: QuestionId) -> QuestionReadParams {
    QuestionReadParams {
        question_id: Nullable::some(question_id),
        ..every_question_of(host)
    }
}

/// Checks that `refused` is what a question the session does not hold answers with, once the
/// identifier each names is read as one.
fn answers_as_an_unknown_question_does(
    refused: &ProtocolError,
    named: QuestionId,
    nothing: &ProtocolError,
    unnamed: QuestionId,
) {
    assert_eq!(refused.code, nothing.code, "{refused} against {nothing}");
    assert_eq!(
        refused.message.replace(&named.to_string(), "<id>"),
        nothing.message.replace(&unnamed.to_string(), "<id>"),
    );
}

/// A reader whose frame says it may be shown items sees the item with its address, and answers
/// and cancels it. A reader whose frame does not say so, and the local owner, are told of no item
/// by the list, and answer to a named read, an answer and a cancellation exactly as for an
/// identifier the session does not hold; the item stays as it was.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_item_is_seen_by_a_reader_that_may_see_items_and_answers_as_an_unknown_question_to_every_other()
 {
    let host = host().await;
    let mut daemon = daemon(&host).await;
    let phone = device("phone");
    let wide = reaching(0);
    let item = raise_item(&host, "matrix");
    let unnamed = QuestionId::new(Uuid::from_bytes([77; 16]));

    // The reader that may see items: the list and a named read show the address.
    for params in [
        every_question_of(&host),
        named_question_of(&host, item.question_id),
    ] {
        let read: QuestionReadResult = forward_read_as(
            &mut daemon,
            &phone,
            &wide,
            Method::QuestionRead,
            &params,
            true,
        )
        .await
        .expect("an owner device that may see items reads")
        .to_typed()
        .expect("decodes");
        assert_eq!(read.questions.len(), 1);
        let Some(QuietItem::Link { address }) = read.questions[0].item.0.clone() else {
            panic!("the read shows a link item");
        };
        assert_eq!(address.0.as_deref(), Some(ITEM_ADDRESS));
    }

    // Every other reader: the list holds no item, and the three paths that name one are refused
    // as a question the session does not hold is.
    let list: QuestionReadResult = forward_read_as(
        &mut daemon,
        &phone,
        &wide,
        Method::QuestionRead,
        &every_question_of(&host),
        false,
    )
    .await
    .expect("the list reads")
    .to_typed()
    .expect("decodes");
    assert!(list.questions.is_empty(), "{list:?}");
    let refused = forward_read_as(
        &mut daemon,
        &phone,
        &wide,
        Method::QuestionRead,
        &named_question_of(&host, item.question_id),
        false,
    )
    .await
    .expect_err("a named item is not read");
    let nothing = forward_read_as(
        &mut daemon,
        &phone,
        &wide,
        Method::QuestionRead,
        &named_question_of(&host, unnamed),
        false,
    )
    .await
    .expect_err("no such question");
    answers_as_an_unknown_question_does(&refused, item.question_id, &nothing, unnamed);

    let answer = yes(&host, &item);
    let cancel = QuestionCancelParams {
        session_id: host.session_id,
        question_id: item.question_id,
        expected_revision: item.revision,
    };
    let refused = forward_as(
        &mut daemon,
        &host,
        &phone,
        &wide,
        action(),
        Method::QuestionAnswer,
        &answer,
        false,
    )
    .await
    .expect_err("an item is not answered");
    let nothing = forward_as(
        &mut daemon,
        &host,
        &phone,
        &wide,
        action(),
        Method::QuestionAnswer,
        &QuestionAnswerParams {
            question_id: unnamed,
            ..answer.clone()
        },
        false,
    )
    .await
    .expect_err("no such question");
    answers_as_an_unknown_question_does(&refused, item.question_id, &nothing, unnamed);
    let refused = forward_as(
        &mut daemon,
        &host,
        &phone,
        &wide,
        action(),
        Method::QuestionCancel,
        &cancel,
        false,
    )
    .await
    .expect_err("an item is not cancelled");
    let nothing = forward_as(
        &mut daemon,
        &host,
        &phone,
        &wide,
        action(),
        Method::QuestionCancel,
        &QuestionCancelParams {
            question_id: unnamed,
            ..cancel.clone()
        },
        false,
    )
    .await
    .expect_err("no such question");
    answers_as_an_unknown_question_does(&refused, item.question_id, &nothing, unnamed);

    // The local owner is one of them: it reads no item, though it reads every other question.
    let mut local = owner(&host).await;
    let listed: QuestionReadResult = within(
        "the owner's list",
        local.request(Method::QuestionRead, &every_question_of(&host)),
    )
    .await
    .expect("the call reaches the worker")
    .expect("the owner reads")
    .to_typed()
    .expect("decodes");
    assert!(listed.questions.is_empty(), "{listed:?}");
    let refused = within(
        "the owner's named read",
        local.request(
            Method::QuestionRead,
            &named_question_of(&host, item.question_id),
        ),
    )
    .await
    .expect("the call reaches the worker")
    .expect_err("a named item is not read");
    answers_as_an_unknown_question_does(&refused, item.question_id, &nothing, unnamed);

    // Nor does it answer or cancel one: both meet what a question the session does not hold meets.
    let attempted = within(
        "the owner's cancellation of the item",
        local.mutate(
            Method::QuestionCancel,
            action(),
            host.target(),
            &QuestionCancelParams {
                question_id: item.question_id,
                ..cancel.clone()
            },
        ),
    )
    .await
    .expect("the call reaches the worker");
    assert!(
        attempted.is_err(),
        "the owner at this machine cancelled an item"
    );
    let refused = attempted.expect_err("an item is not cancelled by the owner");
    let nothing = within(
        "the owner's cancellation of a question the session does not hold",
        local.mutate(
            Method::QuestionCancel,
            action(),
            host.target(),
            &QuestionCancelParams {
                question_id: unnamed,
                ..cancel.clone()
            },
        ),
    )
    .await
    .expect("the call reaches the worker")
    .expect_err("no such question");
    answers_as_an_unknown_question_does(&refused, item.question_id, &nothing, unnamed);
    let attempted = within(
        "the owner's answer to the item",
        local.mutate(Method::QuestionAnswer, action(), host.target(), &answer),
    )
    .await
    .expect("the call reaches the worker");
    assert!(
        attempted.is_err(),
        "the owner at this machine answered an item"
    );
    let refused = attempted.expect_err("an item is not answered by the owner");
    let nothing = within(
        "the owner's answer to a question the session does not hold",
        local.mutate(
            Method::QuestionAnswer,
            action(),
            host.target(),
            &QuestionAnswerParams {
                question_id: unnamed,
                ..answer.clone()
            },
        ),
    )
    .await
    .expect("the call reaches the worker")
    .expect_err("no such question");
    answers_as_an_unknown_question_does(&refused, item.question_id, &nothing, unnamed);
    assert_eq!(held(&host, item.question_id).state, QuestionState::Pending);

    // The reader that may see items is told what an item takes: no answer, and a cancellation.
    let unanswerable = forward_as(
        &mut daemon,
        &host,
        &phone,
        &wide,
        action(),
        Method::QuestionAnswer,
        &answer,
        true,
    )
    .await
    .expect_err("an item takes no answer");
    assert_eq!(unanswerable.code, ErrorCode::InvalidArgument);
    assert_eq!(held(&host, item.question_id).state, QuestionState::Pending);
    let dismissed = resolved(
        forward_as(
            &mut daemon,
            &host,
            &phone,
            &wide,
            action(),
            Method::QuestionCancel,
            &cancel,
            true,
        )
        .await
        .expect("the item is dismissed"),
    );
    assert_eq!(dismissed.state, QuestionState::Cancelled);
    assert_eq!(
        host.service
            .questions()
            .item_addresses_held()
            .expect("reads"),
        0,
        "the address went with the item"
    );
}

/// A reader whose frame says it may be shown files and no link is told of no link item: the list
/// holds none, and a named read, an answer and a cancellation meet what a question the session
/// does not hold meets. The item stays as it was, and a reader whose frame says it may be shown
/// links reads it, so the two members of the frame are not read for each other.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_link_item_is_unknown_to_a_reader_that_may_see_files_only() {
    let host = host().await;
    let mut daemon = daemon(&host).await;
    let phone = device("phone");
    let wide = reaching(0);
    let item = raise_item(&host, "files-only");
    let unnamed = QuestionId::new(Uuid::from_bytes([78; 16]));
    let files = kr_protocol::question::ItemReach {
        link: false,
        file: true,
    };
    let links = kr_protocol::question::ItemReach {
        link: true,
        file: false,
    };

    let list: QuestionReadResult = forward_read_reaching(
        &mut daemon,
        &phone,
        &wide,
        Method::QuestionRead,
        &every_question_of(&host),
        files,
    )
    .await
    .expect("the list reads")
    .to_typed()
    .expect("decodes");
    assert!(list.questions.is_empty(), "{list:?}");
    let refused = forward_read_reaching(
        &mut daemon,
        &phone,
        &wide,
        Method::QuestionRead,
        &named_question_of(&host, item.question_id),
        files,
    )
    .await
    .expect_err("a named link is not read by a reader of files");
    let nothing = forward_read_reaching(
        &mut daemon,
        &phone,
        &wide,
        Method::QuestionRead,
        &named_question_of(&host, unnamed),
        files,
    )
    .await
    .expect_err("no such question");
    answers_as_an_unknown_question_does(&refused, item.question_id, &nothing, unnamed);

    let answer = yes(&host, &item);
    let cancel = QuestionCancelParams {
        session_id: host.session_id,
        question_id: item.question_id,
        expected_revision: item.revision,
    };
    let refused = forward_reaching(
        &mut daemon,
        &host,
        &phone,
        &wide,
        action(),
        Method::QuestionAnswer,
        &answer,
        files,
    )
    .await
    .expect_err("a link is not answered by a reader of files");
    let nothing = forward_reaching(
        &mut daemon,
        &host,
        &phone,
        &wide,
        action(),
        Method::QuestionAnswer,
        &QuestionAnswerParams {
            question_id: unnamed,
            ..answer.clone()
        },
        files,
    )
    .await
    .expect_err("no such question");
    answers_as_an_unknown_question_does(&refused, item.question_id, &nothing, unnamed);
    let refused = forward_reaching(
        &mut daemon,
        &host,
        &phone,
        &wide,
        action(),
        Method::QuestionCancel,
        &cancel,
        files,
    )
    .await
    .expect_err("a link is not cancelled by a reader of files");
    let nothing = forward_reaching(
        &mut daemon,
        &host,
        &phone,
        &wide,
        action(),
        Method::QuestionCancel,
        &QuestionCancelParams {
            question_id: unnamed,
            ..cancel.clone()
        },
        files,
    )
    .await
    .expect_err("no such question");
    answers_as_an_unknown_question_does(&refused, item.question_id, &nothing, unnamed);
    assert_eq!(held(&host, item.question_id).state, QuestionState::Pending);

    let read: QuestionReadResult = forward_read_reaching(
        &mut daemon,
        &phone,
        &wide,
        Method::QuestionRead,
        &named_question_of(&host, item.question_id),
        links,
    )
    .await
    .expect("a reader of links reads")
    .to_typed()
    .expect("decodes");
    assert_eq!(read.questions.len(), 1);
    let Some(QuietItem::Link { address }) = read.questions[0].item.0.clone() else {
        panic!("the read shows a link item");
    };
    assert_eq!(address.0.as_deref(), Some(ITEM_ADDRESS));
}

/// A result kept while its reader could see an item is not served after the reader lost that: the
/// first answer to a dismissal shows the item, and the same request again, from a frame that does
/// not say the reader may see items, shows the state of it and the item no more.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_dismissal_kept_while_its_reader_could_see_the_item_is_not_served_after_it_could_not() {
    let host = host().await;
    let mut daemon = daemon(&host).await;
    let phone = device("phone");
    let wide = reaching(0);
    let item = raise_item(&host, "kept");
    let first = action();
    let cancel = QuestionCancelParams {
        session_id: host.session_id,
        question_id: item.question_id,
        expected_revision: item.revision,
    };
    let dismissed = resolved(
        forward_as(
            &mut daemon,
            &host,
            &phone,
            &wide,
            first,
            Method::QuestionCancel,
            &cancel,
            true,
        )
        .await
        .expect("the item is dismissed"),
    );
    assert_eq!(
        dismissed.question().map(|shown| shown.kind),
        Some(QuestionKind::Item)
    );

    let again = resolved(
        forward_as(
            &mut daemon,
            &host,
            &phone,
            &wide,
            first,
            Method::QuestionCancel,
            &cancel,
            false,
        )
        .await
        .expect("a duplicate is still answered"),
    );
    assert_eq!(again.question(), None);
    assert_eq!(again.state, QuestionState::Cancelled);
    assert_eq!(again.question_id, item.question_id);
}

/// While privacy mode is on no read shows an item, whatever the reader may see and whatever the
/// worker still holds: the guard on the read stands apart from the purge that privacy mode makes.
/// Here the purge is not made, so the address is still in memory, and no reader is shown it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_read_shows_an_item_while_privacy_mode_is_on() {
    let host = host().await;
    let mut daemon = daemon(&host).await;
    let phone = device("phone");
    let wide = reaching(0);
    let item = raise_item(&host, "private-read");
    host.service
        .runtime()
        .session()
        .enable_privacy(kr_worker::privacy::PrivacyGeneration::new(1), &mut [])
        .expect("privacy mode is turned on");
    assert_eq!(
        host.service
            .questions()
            .item_addresses_held()
            .expect("reads"),
        1,
        "the address is still held"
    );

    // The list is answered, and holds no item: the guard on the read, not the check at the send,
    // is what keeps the address out of the answer, so the answer is not a refusal.
    let listed = forward_read_as(
        &mut daemon,
        &phone,
        &wide,
        Method::QuestionRead,
        &every_question_of(&host),
        true,
    )
    .await;
    assert!(
        listed.is_ok(),
        "the list is answered while privacy mode is on, with no item in it"
    );
    let list: QuestionReadResult = listed.expect("the list reads").to_typed().expect("decodes");
    assert!(list.questions.is_empty(), "{list:?}");
    let refused = forward_read_as(
        &mut daemon,
        &phone,
        &wide,
        Method::QuestionRead,
        &named_question_of(&host, item.question_id),
        true,
    )
    .await
    .expect_err("a named item is not read");
    assert!(!words(&refused).contains(ITEM_ADDRESS), "{refused}");
}

/// An answer that was made while privacy mode was off and is sent after it turned on does not
/// carry the address: the check stands at the send, and the reader is refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_answer_made_before_privacy_mode_turned_on_does_not_leave_with_an_address_after_it() {
    let host = host().await;
    let mut daemon = daemon(&host).await;
    let phone = device("phone");
    let wide = reaching(0);
    let _item = raise_item(&host, "private-send");
    let (arrived, release) = host.service.stall_the_next_item_reply();

    let params = every_question_of(&host);
    let read = forward_read_as(
        &mut daemon,
        &phone,
        &wide,
        Method::QuestionRead,
        &params,
        true,
    );
    tokio::pin!(read);
    // The answer stops at its send, where the check stands. An answer that leaves before it has
    // reached the stop was sent without the check.
    let reached = tokio::select! {
        biased;
        reached = within("the answer reaching its send", arrived) => reached,
        outcome = &mut read => {
            panic!(
                "the answer left without stopping at its send (answered: {})",
                outcome.is_ok()
            );
        }
    };
    reached.expect("the answer arrives at the stop");
    host.service
        .runtime()
        .session()
        .enable_privacy(kr_worker::privacy::PrivacyGeneration::new(1), &mut [])
        .expect("privacy mode is turned on");
    release.send(()).expect("the answer is let go");
    let outcome = read.await;
    let refused = outcome.expect_err("the answer that carries an address is refused");
    assert_eq!(refused.code, ErrorCode::PermissionDenied, "{refused}");
    assert!(!words(&refused).contains(ITEM_ADDRESS), "{refused}");
}
