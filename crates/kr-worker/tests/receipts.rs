//! Section 9 at the worker: receipts, de-duplication, revalidation, action windows, the time
//! contract and the raw input stream.
//!
//! Every test here names the contract it closes. Where the contract is about the *store* the test
//! drives the journal directly, because that is where the durability order lives; where it is
//! about the *dispatch path* the test goes through the real endpoint, the real handshake and the
//! real signatures, because a check that only holds when called directly is not a check.
//!
//! The time contract's own decisions are unit-tested beside the code that makes them, in
//! `kr_worker::action::time`, because a suspension and a wall-clock rollback are not things a test
//! can arrange with the machine's real clocks. What is here is the part that has to touch this
//! machine: the platform time adapter, read through the interface the platform actually supports,
//! and the recorded readings in `fixtures/time/adapter.json` that say what each platform's answer
//! must classify to.

use std::sync::Arc;

use kr_ipc::client::{BoundLink, Client, Codec, LocalClient};
use kr_ipc::endpoint::Listener;
use kr_ipc::verify::{ControllerIdentity, WorkerIdentity};
use kr_protocol::action::{
    ActionObservation, HostTimeState, MAX_TRUSTED_UNCERTAINTY_US, MAX_WALL_CLOCK_ROLLBACK_MS,
    ObservationProvenance, ObservedResult, RetrustEvidence, TimeSyncSource, TimeSyncStatus,
    WallClockTrust,
};
use kr_protocol::envelope::{
    ActionTarget, ControlFrame, MutationRequest, Outcome, ParamsValue, Request,
};
use kr_protocol::error::ErrorCode;
use kr_protocol::hello::PROTOCOL_VERSION;
use kr_protocol::identity::{DesktopBinding, WorkerProfile};
use kr_protocol::ids::{
    ActionId, ActionWindowId, ActorId, ApplicationInstanceId, BuildId, ControllerGeneration,
    RequestId, SessionEpoch, SessionId,
};
use kr_protocol::limits::{
    DEDUPLICATION_RETENTION, DEFAULT_MUTATION_TTL, MAX_ACTION_WINDOW, MAX_CONCURRENT_ATTACHMENTS,
    MAX_CONTROL_FRAME_LEN, MAX_INPUT_FRAME_LEN, MAX_MUTATION_TTL, MAX_OUTSTANDING_MUTATIONS,
    MAX_REMOTE_DISPATCH_LEASE, MAX_SEND_QUEUE_BYTES,
};
use kr_protocol::local::{ControllerConnectionRole, LocalClientKind};
use kr_protocol::method::{Method, MethodVersion};
use kr_protocol::receipt::{ReceiptState, RejectionReason};
use kr_protocol::scalars::{Digest256, DurationMs, Nullable, TimestampMs, U64, Uuid};
use kr_protocol::session::{Dimensions, DisplayNumber, ShellMode};
use kr_worker::action::adapter::{
    PlatformTimeAdapter, TimeAdapter as _, UnixTimex, classify_unix, classify_windows,
    platform_name,
};
use kr_worker::journal::{Journal, MAX_HELD_REVOCATIONS, RETENTION_MS, Submission};
use kr_worker::runtime::SessionRuntime;
use kr_worker::service::{ServiceBinding, WorkerService};
use kr_worker::session::{Session, SessionConfig};

#[path = "common/shutdown.rs"]
mod shutdown;

// ---------------------------------------------------------------------------------------------
// The harness
// ---------------------------------------------------------------------------------------------

struct Host {
    service: Arc<WorkerService>,
    session_id: SessionId,
    journal_path: std::path::PathBuf,
    endpoint: kr_ipc::paths::Endpoint,
    controller: Arc<ControllerIdentity>,
    boot: kr_protocol::identity::BootIdentity,
    environment_id: kr_protocol::ids::EnvironmentId,
    shutdown: shutdown::Shutdown,
    // Declared last: the directory is removed after every field above has let go of its files.
    _temp: kr_ipc::testing::TempHost,
}

fn build() -> BuildId {
    BuildId::new("kr-test/0").expect("a build identifier")
}

async fn host() -> Host {
    host_prepared(|_| {}).await
}

/// Seeds a new journal before the session first reads it.
///
/// That is what a host that has run before looks like: the records are there before the session
/// opens, and the host's recovery and its own maintenance are what act on them. A test that wrote
/// them afterwards would be testing a different sequence.
async fn host_prepared(prepare: impl FnOnce(&std::path::Path)) -> Host {
    host_with(prepare, |_| kr_worker::action::time::TimeSources::system()).await
}

/// Starts a host as [`host_prepared`] does, whose session's time contract reads the clocks and
/// the clock floor `time` gives it for the environment.
async fn host_with(
    prepare: impl FnOnce(&std::path::Path),
    time: impl FnOnce(&kr_ipc::paths::EnvironmentPaths) -> kr_worker::action::time::TimeSources,
) -> Host {
    host_on(prepare, time, None).await
}

/// Starts a host as [`host_with`] does, whose action windows and deadlines are decided on `clock`
/// when one is given, so that a test moves them by hand.
async fn host_on(
    prepare: impl FnOnce(&std::path::Path),
    time: impl FnOnce(&kr_ipc::paths::EnvironmentPaths) -> kr_worker::action::time::TimeSources,
    clock: Option<Arc<dyn kr_transport::clock::ContinuousClock>>,
) -> Host {
    let temp = kr_ipc::testing::TempHost::create();
    let environment = temp.environment();
    let environment_id = temp.environment_id();
    let session_id = SessionId::new(kr_ipc::new_uuid());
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
    let store =
        kr_crypto::store::open_store_in(&environment.secrets_dir()).expect("a secret store");
    let controller = Arc::new(
        ControllerIdentity::initialise(store.store.as_ref(), environment_id)
            .expect("a controller identity"),
    );
    let journal_path = environment.journal_database(session_id);
    if let Some(parent) = journal_path.parent() {
        std::fs::create_dir_all(parent).expect("the journal directory");
    }
    let config = SessionConfig {
        time: time(&environment),
        ..session_config(&environment, session_id)
    };
    let journal_path = config
        .journal_path
        .clone()
        .expect("the harness journals its session");
    let mut session =
        Session::open_with_initial_journal(config, prepare).expect("opens the session");
    session.launch().expect("launches the shell");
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
    let service = WorkerService::new(
        Arc::clone(&runtime),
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
    .expect("a worker service");
    let service = Arc::new(match clock {
        Some(clock) => service.on_clock(clock),
        None => service,
    });
    let serving = kr_ipc::testing::Serving::spawn(Arc::clone(&service).serve(listener));
    Host {
        shutdown: shutdown::Shutdown::new(&temp, &runtime, Some(serving)),
        _temp: temp,
        service,
        session_id,
        journal_path,
        endpoint,
        controller,
        boot,
        environment_id,
    }
}

/// The configuration of the session every test here serves.
fn session_config(
    environment: &kr_ipc::paths::EnvironmentPaths,
    session_id: SessionId,
) -> SessionConfig {
    SessionConfig {
        session_id,
        session_epoch: SessionEpoch::V1,
        environment_id: environment.environment_id(),
        display_number: DisplayNumber::new(1),
        // A shell that ends only on end of input, on a signal or when the session closes it, so no
        // case here decides by how long the shell lasts.
        shell: kr_worker::testing::posix_script("while read -r _; do :; done"),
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
    }
}

async fn cli(host: &Host) -> LocalClient {
    LocalClient::connect(&host.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects")
}

async fn controller_client(host: &Host) -> BoundLink {
    controller_client_declaring(host, None).await
}

/// A connection of the control daemon's that declares `role` before it presents its generation, or
/// declares none, as the daemon's own authority connection does.
async fn controller_client_declaring(
    host: &Host,
    role: Option<ControllerConnectionRole>,
) -> BoundLink {
    let mut client = BoundLink::connect(&host.endpoint, build())
        .await
        .expect("connects");
    if let Some(role) = role {
        client
            .send(&ControlFrame::ControllerRole(role))
            .await
            .expect("declares the role");
        match client.recv().await.expect("the worker answers") {
            ControlFrame::ControllerRole(declared) => assert_eq!(declared, role),
            other => panic!("the worker answered {other:?}"),
        }
    }
    let identity = Arc::clone(&host.controller);
    let boot = host.boot.clone();
    client
        .present_generation(move |nonce| {
            identity
                .generation_token(ControllerGeneration::new(1), &boot, nonce)
                .map_err(kr_ipc::IpcError::from)
        })
        .await
        .expect("the worker accepts the generation");
    client
}

fn target(host: &Host) -> ActionTarget {
    ActionTarget {
        environment_id: host.environment_id,
        session_id: Nullable::some(host.session_id),
        session_epoch: Nullable::some(SessionEpoch::V1),
        application_instance_id: Nullable::null(),
        agent_binding_revision: Nullable::null(),
    }
}

/// A `session.close` mutation, which is the one mutation every worker serves.
fn close_mutation(
    client: &Client<impl Codec>,
    host: &Host,
    ttl_ms: u64,
    expected: ParamsValue,
) -> MutationRequest {
    MutationRequest {
        request_id: RequestId::new(91),
        method: Method::SessionClose.into(),
        method_version: MethodVersion::V1,
        action_id: ActionId::new(kr_ipc::new_uuid()),
        grant_id: Nullable::null(),
        target: target(host),
        expected,
        action_window_id: client.action_window().action_window_id.clone(),
        requested_ttl_ms: DurationMs::new(ttl_ms),
        params: ParamsValue::from_typed(&kr_protocol::session::SessionCloseParams {
            session_id: host.session_id,
        })
        .expect("encodes"),
    }
}

async fn send_mutation(client: &mut Client<impl Codec>, mutation: MutationRequest) -> Outcome {
    client
        .send(&ControlFrame::Mutation(Box::new(mutation)))
        .await
        .expect("writes the mutation");
    loop {
        match client.recv().await.expect("the worker answers") {
            ControlFrame::Response(response) => return response.outcome,
            ControlFrame::Notification(_) | ControlFrame::Event(_) => {}
            other => panic!("the worker answered {other:?}"),
        }
    }
}

async fn send_frame(client: &mut Client<impl Codec>, frame: ControlFrame) -> Outcome {
    client.send(&frame).await.expect("writes the frame");
    loop {
        match client.recv().await.expect("the worker answers") {
            ControlFrame::Response(response) => return response.outcome,
            ControlFrame::Notification(_) | ControlFrame::Event(_) => {}
            other => panic!("the worker answered {other:?}"),
        }
    }
}

/// The frame that answers `frame`, whichever kind of response it is.
async fn answer_to(client: &mut Client<impl Codec>, frame: ControlFrame) -> ControlFrame {
    client.send(&frame).await.expect("writes the frame");
    loop {
        match client.recv().await.expect("the worker answers") {
            answer @ (ControlFrame::Response(_) | ControlFrame::RetainedResponse(_)) => {
                return answer;
            }
            ControlFrame::Notification(_) | ControlFrame::Event(_) => {}
            other => panic!("the worker answered {other:?}"),
        }
    }
}

async fn send_request(client: &mut Client<impl Codec>, request: Request) -> Outcome {
    client
        .send(&ControlFrame::Request(request))
        .await
        .expect("writes the request");
    loop {
        match client.recv().await.expect("the worker answers") {
            ControlFrame::Response(response) => return response.outcome,
            ControlFrame::Notification(_) | ControlFrame::Event(_) => {}
            other => panic!("the worker answered {other:?}"),
        }
    }
}

/// Renders one byte as the two hexadecimal digits a SQLite blob literal spells it with.
fn hex_byte(value: u8) -> String {
    format!("{value:02x}")
}

fn actor(name: &str) -> ActorId {
    ActorId::new(name).expect("a principal")
}

fn action(byte: u8) -> ActionId {
    ActionId::new(Uuid::from_bytes([byte; 16]))
}

fn submission(action: u8, digest: u8, subject: u8) -> Submission {
    at(action, digest, subject, TimestampMs::new(1_000))
}

/// A submission recorded at this machine's own wall clock.
///
/// The retention period is real: a journal a live worker writes to prunes records past it, so a
/// record seeded at a fixed moment in 1970 is gone the first time the dispatch path admits
/// anything. A test that seeds the store a running worker is serving has to seed it with a time
/// that worker would call recent.
fn fresh(action: u8, digest: u8, subject: u8) -> Submission {
    at(action, digest, subject, kr_ipc::now_ms())
}

fn at(action: u8, digest: u8, subject: u8, now_ms: TimestampMs) -> Submission {
    Submission {
        actor_id: actor("device:phone"),
        action_id: crate::action(action),
        method: Method::AgentApprovalRespond.into(),
        method_version: MethodVersion::V1,
        payload_digest: Digest256::from_bytes([digest; 32]),
        subject_digest: Digest256::from_bytes([subject; 32]),
        intent: vec![0xa0],
        accepted_deadline_ms: Some(TimestampMs::new(now_ms.get() + 120_000)),
        now_ms,
    }
}

// ---------------------------------------------------------------------------------------------
// KR-REQ-09.03, 09.04: the transition contract and the monotonic revision
// ---------------------------------------------------------------------------------------------

/// KR-REQ-09.03: the journal writes only the transitions the section 9 table permits.
#[test]
fn the_journal_writes_only_the_transitions_section_nine_permits() {
    let mut journal = Journal::in_memory().expect("a journal");
    let accepted = journal
        .accept(&submission(1, 1, 1))
        .expect("the intent is committed")
        .receipt;
    assert_eq!(accepted.state, ReceiptState::Accepted);
    assert_eq!(accepted.revision.get(), 1);

    // accepted -> dispatching -> applied, each one revision later.
    let marked = journal
        .mark_dispatching(actor("device:phone"), action(1), TimestampMs::new(2_000))
        .expect("the marker is committed");
    assert_eq!(marked.state, ReceiptState::Dispatching);
    assert_eq!(marked.revision.get(), 2);
    let applied = journal
        .settle(
            actor("device:phone"),
            action(1),
            ReceiptState::Applied,
            Some(&[0xa0]),
            None,
            TimestampMs::new(3_000),
        )
        .expect("the outcome is recorded");
    assert_eq!(applied.state, ReceiptState::Applied);
    assert_eq!(applied.revision.get(), 3);

    // A terminal state moves nowhere, and past a dispatch marker there is no rejection.
    for refused in [
        ReceiptState::Dispatching,
        ReceiptState::Rejected,
        ReceiptState::Unknown,
        ReceiptState::Refused,
    ] {
        assert!(
            journal
                .settle(
                    actor("device:phone"),
                    action(1),
                    refused,
                    None,
                    None,
                    TimestampMs::new(4_000),
                )
                .is_err(),
            "applied cannot become {refused}"
        );
    }

    // accepted -> rejected, and a rejection always names its reason.
    journal
        .accept(&submission(2, 2, 2))
        .expect("a second intent");
    let rejected = journal
        .reject(
            actor("device:phone"),
            action(2),
            RejectionReason::AdmissionFailed,
            None,
            TimestampMs::new(5_000),
        )
        .expect("the rejection is recorded");
    assert_eq!(rejected.state, ReceiptState::Rejected);
    assert_eq!(
        rejected.reason.as_ref(),
        Some(&RejectionReason::AdmissionFailed)
    );

    // A marker with no outcome becomes unknown, and only reconciliation moves it on.
    journal
        .accept(&submission(3, 3, 3))
        .expect("a third intent");
    journal
        .mark_dispatching(actor("device:phone"), action(3), TimestampMs::new(6_000))
        .expect("the marker is committed");
    journal
        .settle(
            actor("device:phone"),
            action(3),
            ReceiptState::Unknown,
            None,
            None,
            TimestampMs::new(7_000),
        )
        .expect("the uncertain outcome is recorded");
    assert!(
        journal
            .settle(
                actor("device:phone"),
                action(3),
                ReceiptState::Rejected,
                None,
                None,
                TimestampMs::new(8_000),
            )
            .is_err(),
        "no transition out of unknown may imply the side effect did not happen"
    );
    let reconciled = journal
        .settle(
            actor("device:phone"),
            action(3),
            ReceiptState::Refused,
            None,
            None,
            TimestampMs::new(9_000),
        )
        .expect("authoritative reconciliation is permitted");
    assert_eq!(reconciled.state, ReceiptState::Refused);
}

/// KR-REQ-09.04: `received` is transient and never durable, and revisions only increase.
#[test]
fn received_is_never_durable_and_every_revision_increases() {
    assert!(
        !ReceiptState::Received.is_durable(),
        "a connection acknowledgement is not an acceptance"
    );
    for state in ReceiptState::ALL
        .iter()
        .copied()
        .filter(|state| *state != ReceiptState::Received)
    {
        assert!(state.is_durable(), "{state}");
    }

    let mut journal = Journal::in_memory().expect("a journal");
    journal.accept(&submission(1, 1, 1)).expect("an intent");
    // Nothing the journal writes is ever `received`: the first durable state is `accepted`.
    let events = journal.events_after(0, 16).expect("the recorded events");
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].state, ReceiptState::Accepted);
    assert_eq!(events[0].revision.get(), 1);

    let mut revisions = vec![1_u64];
    journal
        .mark_dispatching(actor("device:phone"), action(1), TimestampMs::new(2_000))
        .expect("a marker");
    journal
        .settle(
            actor("device:phone"),
            action(1),
            ReceiptState::Applied,
            None,
            None,
            TimestampMs::new(3_000),
        )
        .expect("an outcome");
    for event in journal.events_after(0, 16).expect("the recorded events") {
        if event.revision.get() > 1 {
            revisions.push(event.revision.get());
        }
    }
    assert_eq!(
        revisions,
        vec![1, 2, 3],
        "revisions increase and never repeat"
    );

    // A revision that does not increase is refused on an edge the contract permits, which is what
    // makes it a statement about the revision rather than about the edge. An uncertain outcome may
    // be reconciled to applied; it may not be reconciled at the revision it already stands at.
    journal
        .accept(&submission(4, 4, 4))
        .expect("a fourth intent");
    journal
        .mark_dispatching(actor("device:phone"), action(4), TimestampMs::new(4_000))
        .expect("a marker");
    let mut uncertain = journal
        .settle(
            actor("device:phone"),
            action(4),
            ReceiptState::Unknown,
            None,
            None,
            TimestampMs::new(5_000),
        )
        .expect("an uncertain outcome");
    let standing = uncertain.revision;
    assert!(
        uncertain.state.can_transition_to(ReceiptState::Applied),
        "the edge itself is permitted"
    );
    assert!(
        uncertain
            .advance(ReceiptState::Applied, standing, None)
            .is_err(),
        "and the revision still has to increase"
    );
    assert!(
        uncertain
            .advance(ReceiptState::Applied, U64::new(standing.get() - 1), None)
            .is_err()
    );
    assert!(
        uncertain
            .advance(ReceiptState::Applied, U64::new(standing.get() + 1), None)
            .is_ok()
    );
}

// ---------------------------------------------------------------------------------------------
// KR-REQ-09.05: observation is additive evidence
// ---------------------------------------------------------------------------------------------

fn observation(
    action_id: ActionId,
    provenance: ObservationProvenance,
    claimed_result: ObservedResult,
) -> ActionObservation {
    ActionObservation {
        action_id,
        provenance,
        subject: "agent.approval:upstream-opaque-request-id".to_owned(),
        subject_revision: Nullable::some(U64::new(3)),
        source_cursor: Nullable::some(U64::new(4_096)),
        claimed_result,
        observed_at_ms: TimestampMs::new(10_000),
    }
}

/// KR-REQ-09.05: an observation is recorded beside the receipt and never promotes an uncertain
/// outcome to applied unless the answer is authoritative.
#[test]
fn an_observation_is_additive_and_an_inferred_screen_never_promotes_an_uncertain_outcome() {
    let mut journal = Journal::in_memory().expect("a journal");
    journal.accept(&submission(1, 1, 1)).expect("an intent");
    journal
        .mark_dispatching(actor("device:phone"), action(1), TimestampMs::new(2_000))
        .expect("a marker");
    journal
        .settle(
            actor("device:phone"),
            action(1),
            ReceiptState::Unknown,
            None,
            None,
            TimestampMs::new(3_000),
        )
        .expect("an uncertain outcome");

    // A screen the host parsed says it worked. The receipt does not move, and the evidence is kept
    // with its provenance so a reader can see what it is.
    let screen = journal
        .record_observation(
            &actor("device:phone"),
            &observation(
                action(1),
                ObservationProvenance::InferredScreen,
                ObservedResult::Applied,
            ),
        )
        .expect("the observation is recorded");
    assert_eq!(screen.state, ReceiptState::Unknown);
    let kept = journal
        .observations(&actor("device:phone"), action(1))
        .expect("the observations");
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].provenance, ObservationProvenance::InferredScreen);
    assert_eq!(kept[0].claimed_result, ObservedResult::Applied);
    assert_eq!(kept[0].subject_revision.as_ref().map(|r| r.get()), Some(3));
    assert_eq!(kept[0].source_cursor.as_ref().map(|c| c.get()), Some(4_096));

    // A person's report does not either.
    let reported = journal
        .record_observation(
            &actor("device:phone"),
            &observation(
                action(1),
                ObservationProvenance::UserReport,
                ObservedResult::Applied,
            ),
        )
        .expect("the observation is recorded");
    assert_eq!(reported.state, ReceiptState::Unknown);

    // The interface that owns the subject does.
    let authoritative = journal
        .record_observation(
            &actor("device:phone"),
            &observation(
                action(1),
                ObservationProvenance::AuthoritativeInterface,
                ObservedResult::Applied,
            ),
        )
        .expect("the observation is recorded");
    assert_eq!(authoritative.state, ReceiptState::Applied);
    assert_eq!(
        journal
            .observations(&actor("device:phone"), action(1))
            .expect("the observations")
            .len(),
        3,
        "every observation is kept, including the ones that moved nothing"
    );
}

/// KR-REQ-09.05: an observation never creates a receipt for an action this host never admitted.
#[test]
fn an_observation_of_an_action_this_host_never_admitted_creates_nothing() {
    let mut journal = Journal::in_memory().expect("a journal");
    let refused = journal.record_observation(
        &actor("device:phone"),
        &observation(
            action(9),
            ObservationProvenance::AuthoritativeInterface,
            ObservedResult::Applied,
        ),
    );
    assert!(refused.is_err());
    assert!(journal.is_empty().expect("reads"));
}

// ---------------------------------------------------------------------------------------------
// KR-REQ-09.06, 23.46: cancellation
// ---------------------------------------------------------------------------------------------

/// KR-REQ-09.06 and KR-REQ-23.46: a cancellation before dispatch is atomically
/// `rejected(cancelled)`, and after a dispatch marker there is nothing here to cancel: the journal
/// refuses with an invalid-argument error that says the action cannot be cancelled here, and the
/// receipt stays as it was. For KR-REQ-23.46 this is the journal's side only; the separate upstream
/// cancellation that a dispatched action takes, and its own receipt, are not shown by this case.
#[test]
fn a_cancellation_before_dispatch_is_atomic_and_after_it_is_refused() {
    let mut journal = Journal::in_memory().expect("a journal");
    journal.accept(&submission(1, 1, 1)).expect("an intent");
    let cancelled = journal
        .cancel(actor("device:phone"), action(1), TimestampMs::new(2_000))
        .expect("the intent is cancelled");
    assert_eq!(cancelled.state, ReceiptState::Rejected);
    assert_eq!(cancelled.reason.as_ref(), Some(&RejectionReason::Cancelled));
    assert_eq!(cancelled.revision.get(), 2, "one revision, one commit");

    journal
        .accept(&submission(2, 2, 2))
        .expect("a second intent");
    journal
        .mark_dispatching(actor("device:phone"), action(2), TimestampMs::new(3_000))
        .expect("a marker");
    let refused = journal.cancel(actor("device:phone"), action(2), TimestampMs::new(4_000));
    assert!(
        matches!(refused, Err(kr_worker::WorkerError::InvalidArgument(ref detail))
            if detail.contains("cannot be cancelled here")),
        "past the marker the effect may already have happened, so cancelling it is a separate \
         upstream action with its own receipt: {refused:?}"
    );
    let unchanged = journal
        .read(actor("device:phone"), action(2))
        .expect("reads")
        .expect("a receipt");
    assert_eq!(unchanged.state, ReceiptState::Dispatching);
    assert_eq!(unchanged.revision.get(), 2);
}

/// KR-REQ-23.46: `action.cancel` reaches the caller's own undispatched intent, or another actor's
/// under host-owner authority, and nothing else.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn action_cancel_reaches_an_own_intent_or_anothers_under_owner_authority() {
    let host = host().await;
    let mut client = cli(&host).await;

    // Two intents in the journal: one belonging to this connection's own principal, one to a
    // device. Neither has been dispatched.
    let caller = {
        let mut session = host.service.runtime().session();
        let journal = session.journal_mut().expect("a journal");
        let mut own = fresh(1, 1, 1);
        own.actor_id = actor("local:501");
        journal.accept(&own).expect("the caller's own intent");
        journal
            .accept(&fresh(2, 2, 2))
            .expect("another actor's intent");
        own.actor_id
    };

    // The caller's own principal is whatever the listener authenticated, so the "own" case is
    // exercised through the identifier the worker itself recorded for this connection.
    let mine = {
        let mut session = host.service.runtime().session();
        let journal = session.journal_mut().expect("a journal");
        let mut own = fresh(3, 3, 3);
        own.actor_id = actor(&format!("local:{}", kr_ipc::paths::current_uid()));
        journal.accept(&own).expect("this connection's own intent");
        own.action_id
    };
    let _ = caller;

    let cancel = MutationRequest {
        request_id: RequestId::new(1),
        method: Method::ActionCancel.into(),
        method_version: MethodVersion::V1,
        action_id: ActionId::new(kr_ipc::new_uuid()),
        grant_id: Nullable::null(),
        target: ActionTarget {
            environment_id: host.environment_id,
            session_id: Nullable::null(),
            session_epoch: Nullable::null(),
            application_instance_id: Nullable::null(),
            agent_binding_revision: Nullable::null(),
        },
        expected: ParamsValue::empty(),
        action_window_id: client.action_window().action_window_id.clone(),
        requested_ttl_ms: DEFAULT_MUTATION_TTL,
        params: ParamsValue::from_typed(&kr_protocol::receipt::ActionCancelParams {
            action_id: mine,
        })
        .expect("encodes"),
    };
    let own = send_mutation(&mut client, cancel).await;
    assert!(
        matches!(own, Outcome::Ok(_)),
        "a caller cancels its own undispatched intent: {own:?}"
    );

    // The same connection is the host owner, so it also reaches the device's intent.
    let others = MutationRequest {
        request_id: RequestId::new(2),
        action_id: ActionId::new(kr_ipc::new_uuid()),
        action_window_id: client.action_window().action_window_id.clone(),
        params: ParamsValue::from_typed(&kr_protocol::receipt::ActionCancelParams {
            action_id: action(2),
        })
        .expect("encodes"),
        ..MutationRequest {
            request_id: RequestId::new(2),
            method: Method::ActionCancel.into(),
            method_version: MethodVersion::V1,
            action_id: ActionId::new(kr_ipc::new_uuid()),
            grant_id: Nullable::null(),
            target: ActionTarget {
                environment_id: host.environment_id,
                session_id: Nullable::null(),
                session_epoch: Nullable::null(),
                application_instance_id: Nullable::null(),
                agent_binding_revision: Nullable::null(),
            },
            expected: ParamsValue::empty(),
            action_window_id: client.action_window().action_window_id.clone(),
            requested_ttl_ms: DEFAULT_MUTATION_TTL,
            params: ParamsValue::empty(),
        }
    };
    let owner = send_mutation(&mut client, others).await;
    assert!(
        matches!(owner, Outcome::Ok(_)),
        "the authenticated operating-system owner cancels another actor's intent: {owner:?}"
    );
    {
        let mut session = host.service.runtime().session();
        let journal = session.journal_mut().expect("a journal");
        let receipt = journal
            .read(actor("device:phone"), action(2))
            .expect("reads")
            .expect("a receipt");
        assert_eq!(receipt.state, ReceiptState::Rejected);
        assert_eq!(receipt.reason.as_ref(), Some(&RejectionReason::Cancelled));
    }

    // An action nothing recorded is refused rather than reported as cancelled.
    let missing = MutationRequest {
        request_id: RequestId::new(3),
        method: Method::ActionCancel.into(),
        method_version: MethodVersion::V1,
        action_id: ActionId::new(kr_ipc::new_uuid()),
        grant_id: Nullable::null(),
        target: ActionTarget {
            environment_id: host.environment_id,
            session_id: Nullable::null(),
            session_epoch: Nullable::null(),
            application_instance_id: Nullable::null(),
            agent_binding_revision: Nullable::null(),
        },
        expected: ParamsValue::empty(),
        action_window_id: client.action_window().action_window_id.clone(),
        requested_ttl_ms: DEFAULT_MUTATION_TTL,
        params: ParamsValue::from_typed(&kr_protocol::receipt::ActionCancelParams {
            action_id: action(200),
        })
        .expect("encodes"),
    };
    let Outcome::Error(error) = send_mutation(&mut client, missing).await else {
        panic!("an action this host never admitted cannot be cancelled");
    };
    assert_eq!(error.code, ErrorCode::InvalidArgument);
}

// ---------------------------------------------------------------------------------------------
// KR-REQ-09.07, 09.08: de-duplication and the restart contract
// ---------------------------------------------------------------------------------------------

/// KR-REQ-09.07: the key is the verified actor and the action, the payload digest is stored, and a
/// reused identifier with a different payload is `ID_CONFLICT`.
/// KR-REQ-06.05: an action identifier names one submitted intent and its retained receipt.
#[test]
fn deduplication_is_keyed_by_the_verified_actor_and_the_action_with_its_digest() {
    let mut journal = Journal::in_memory().expect("a journal");
    let first = journal.accept(&submission(1, 1, 1)).expect("an intent");
    assert!(!first.deduplicated);
    assert_eq!(
        first.receipt.payload_digest,
        Digest256::from_bytes([1; 32]),
        "the digest is stored with the receipt"
    );

    // The same actor and the same identifier with the same payload: the retained receipt, and no
    // second action.
    let retry = journal.accept(&submission(1, 1, 1)).expect("the retry");
    assert!(retry.deduplicated);
    assert_eq!(retry.receipt.revision.get(), first.receipt.revision.get());
    assert_eq!(journal.len().expect("reads"), 1);

    // The same identifier with a different payload is a conflict, not a second action.
    let conflict = journal.accept(&submission(1, 9, 1));
    assert!(matches!(
        conflict,
        Err(kr_worker::WorkerError::IdConflict { .. })
    ));
    assert_eq!(
        conflict.err().map(|error| error.code()),
        Some(ErrorCode::IdConflict)
    );

    // Another actor's identical identifier is another action, because the key is both halves.
    let mut other = submission(1, 1, 1);
    other.actor_id = actor("local:501");
    let separate = journal.accept(&other).expect("another actor's action");
    assert!(!separate.deduplicated);
    assert_eq!(journal.len().expect("reads"), 2);
}

/// KR-REQ-09.08, KR-REQ-09.09, KR-ACC-009 (the worker's half): a restart turns a dispatch marker with no
/// authoritative outcome into `unknown`, and that identifier is never dispatched again.
#[test]
fn a_restart_turns_a_dispatch_marker_without_an_outcome_into_unknown_and_never_redispatches() {
    let temp = kr_ipc::testing::TempHost::create();
    let path = temp
        .environment()
        .journal_database(SessionId::new(kr_ipc::new_uuid()));
    {
        let mut journal = Journal::open(&path).expect("a journal");
        journal.accept(&submission(1, 1, 1)).expect("an intent");
        journal
            .mark_dispatching(actor("device:phone"), action(1), TimestampMs::new(2_000))
            .expect("the marker is committed before the effect");
        // An accepted intent with no marker, for the contrast: it is still open to a decision.
        journal.accept(&submission(2, 2, 2)).expect("an intent");
    }

    let mut journal = Journal::open(&path).expect("the journal reopens");
    let resolved = journal
        .resolve_unfinished_dispatches(TimestampMs::new(9_000))
        .expect("the markers are resolved");
    assert_eq!(
        resolved, 1,
        "only the marker without an outcome is resolved"
    );

    let uncertain = journal
        .read(actor("device:phone"), action(1))
        .expect("reads")
        .expect("a receipt");
    assert_eq!(uncertain.state, ReceiptState::Unknown);
    assert_eq!(
        uncertain.error.as_ref().map(|error| error.code),
        Some(ErrorCode::OutcomeUnknown)
    );
    assert!(
        !uncertain.state.can_transition_to(ReceiptState::Dispatching),
        "the identifier is never dispatched again simply because the receipt is incomplete"
    );
    assert!(
        journal
            .mark_dispatching(actor("device:phone"), action(1), TimestampMs::new(10_000))
            .is_err(),
        "and the journal refuses to write a second marker for it"
    );

    let accepted = journal
        .read(actor("device:phone"), action(2))
        .expect("reads")
        .expect("a receipt");
    assert_eq!(
        accepted.state,
        ReceiptState::Accepted,
        "an intent with no marker may still proceed after recovery, or be rejected"
    );
}

// ---------------------------------------------------------------------------------------------
// Retained receipts, and superseding an uncertain outcome
// ---------------------------------------------------------------------------------------------

/// KR-REQ-23.24: a duplicate from a still-authorised actor returns the retained receipt without
/// dispatch, and current authority is checked before it is returned.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_duplicate_returns_the_retained_receipt_and_lost_authority_returns_nothing() {
    let host = host().await;
    let mut first = controller_client(&host).await;
    let mutation = close_mutation(
        &first,
        &host,
        DEFAULT_MUTATION_TTL.get(),
        ParamsValue::empty(),
    );
    let admitted = send_mutation(&mut first, mutation.clone()).await;
    assert!(matches!(admitted, Outcome::Ok(_)), "{admitted:?}");
    assert_eq!(host.service.runtime().state().as_str(), "closing");

    // The same request again on the same connection: the retained receipt and no second effect.
    let duplicate = send_mutation(&mut first, mutation.clone()).await;
    assert!(
        matches!(duplicate, Outcome::Ok(_)),
        "a duplicate from a still-authorised actor is answered: {duplicate:?}"
    );

    // A later controller connection of the same generation fences this one. The retained action is
    // now asked for by a connection whose authority has been withdrawn.
    let _second = controller_client(&host).await;
    let refused = send_mutation(&mut first, mutation).await;
    let Outcome::Error(error) = refused else {
        panic!("a fenced connection cannot retrieve a retained receipt");
    };
    assert_eq!(
        error.code,
        ErrorCode::PermissionDenied,
        "current authority is checked before the retained receipt is returned"
    );
}

/// KR-REQ-07.55: a worker's acceptance of a close carries its own description of the session,
/// taken as the close is admitted, and an exact retry is answered from the journal with that same
/// acceptance, the description included, after the session has moved on to its closure.
///
/// KR-REQ-23.24, the retained answer to a duplicate only: an exact retry is answered with the
/// acceptance the journal kept. Not shown here: the check of current authority before it is
/// returned, or an uncertain result.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_close_is_accepted_with_the_sessions_own_description_and_a_retry_returns_it() {
    let host = host().await;
    let mut client = controller_client(&host).await;
    let mutation = close_mutation(
        &client,
        &host,
        DEFAULT_MUTATION_TTL.get(),
        ParamsValue::empty(),
    );
    let Outcome::Ok(accepted) = send_mutation(&mut client, mutation.clone()).await else {
        panic!("the close is accepted");
    };
    // The acceptance is held until this connection says it was delivered, so nothing has been
    // signalled yet and the session is still as its worker described it in the acceptance.
    let described = ParamsValue::from_typed(&host.service.runtime().session().summary())
        .expect("the description encodes")
        .into_value();
    assert_eq!(
        member(&accepted, "session"),
        Some(&described),
        "the acceptance carries the session as its own worker describes it, closing"
    );

    // The acceptance is delivered and the closure runs to its end, so the session is no longer
    // what the acceptance described: a retry answered from the session would say so.
    client
        .confirm_delivery(mutation.action_id)
        .await
        .expect("the delivery is confirmed");
    tokio::time::timeout(
        std::time::Duration::from_secs(30),
        host.service.runtime().wait_closed(),
    )
    .await
    .expect("the closure finishes");
    assert_ne!(
        ParamsValue::from_typed(&host.service.runtime().session().summary())
            .expect("the description encodes")
            .into_value(),
        described,
        "the session has moved on"
    );

    let Outcome::Ok(again) = send_mutation(&mut client, mutation).await else {
        panic!("an exact retry is answered");
    };
    assert_eq!(
        again, accepted,
        "an exact retry is answered with the acceptance the journal kept, its description included"
    );
}

/// KR-REQ-23.24: an action a worker answers from its journal is marked as retained only on a link
/// that declared itself a proxy. A proxy forwards for somebody whose receipts are not its own, and
/// the daemon's own link carries a local caller's action, which is answered the way it always was:
/// with the plain response, whether the answer is fresh or from the journal.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_forwarded_close_sent_again_is_marked_retained_only_on_a_link_that_declared_itself_a_proxy()
 {
    let host = host().await;
    let mut authority = controller_client(&host).await;
    let mut proxy = controller_client_declaring(&host, Some(ControllerConnectionRole::Proxy)).await;
    let mutation = close_mutation(
        &authority,
        &host,
        DEFAULT_MUTATION_TTL.get(),
        ParamsValue::empty(),
    );
    let forwarded = || {
        ControlFrame::Forwarded(Box::new(kr_protocol::local::ForwardedMutation {
            mutation: mutation.clone(),
            actor: kr_protocol::actor::ActorEnvelope {
                actor_id: actor("local:501"),
                ingress: kr_protocol::actor::ActorIngress::LocalIpc,
                device_id: Nullable::null(),
                grant_id: Nullable::null(),
                grant_revision: Nullable::null(),
                controller_generation: ControllerGeneration::new(1),
                connection_id: kr_protocol::ids::ConnectionId::new(Uuid::from_bytes([7; 16])),
            },
            // A local caller acts under no grant, so there are no rights to narrow it by.
            grant_rights: kr_protocol::scalars::CanonicalSet::new(),
            accepted_deadline_boot_ms: U64::new(kr_ipc::clock::boot_elapsed_ms() + 120_000),
            history: None,
            screen_basis: None,
            workflow_run_id: None,
            lease: None,
            items_readable: false,
            file_items_readable: false,
        }))
    };

    let ControlFrame::Response(fresh) = answer_to(&mut authority, forwarded()).await else {
        panic!("a fresh answer is a plain response");
    };
    let Outcome::Ok(accepted) = fresh.outcome else {
        panic!("the close is accepted");
    };
    let ControlFrame::Response(again) = answer_to(&mut authority, forwarded()).await else {
        panic!("the daemon's own link is answered with the plain response from the journal too");
    };
    assert_eq!(again.outcome, Outcome::Ok(accepted.clone()));
    let ControlFrame::RetainedResponse(retained) = answer_to(&mut proxy, forwarded()).await else {
        panic!("a proxy is told that the answer came from the journal");
    };
    assert_eq!(retained.outcome, Outcome::Ok(accepted));

    // The acceptance is delivered and the closure runs to its end, so the host stops cleanly.
    authority
        .confirm_delivery(mutation.action_id)
        .await
        .expect("the delivery is confirmed");
    tokio::time::timeout(
        std::time::Duration::from_secs(30),
        host.service.runtime().wait_closed(),
    )
    .await
    .expect("the closure finishes");
}

/// A workflow's close as the daemon forwards it: a mutation under the workflow ingress, naming the
/// run that asks, from the connection the caller picks.
fn workflow_close(
    mutation: &MutationRequest,
    ingress: kr_protocol::actor::ActorIngress,
    named: Option<kr_protocol::ids::WorkflowRunId>,
    grant: Option<kr_protocol::ids::GrantId>,
) -> ControlFrame {
    // A paired device's close is complete: its device, its grant and the right to close. Only the
    // run it names is what the worker refuses it for.
    let paired = ingress == kr_protocol::actor::ActorIngress::PairedDevice;
    ControlFrame::Forwarded(Box::new(kr_protocol::local::ForwardedMutation {
        mutation: mutation.clone(),
        actor: kr_protocol::actor::ActorEnvelope {
            actor_id: actor("workflow:grant"),
            ingress,
            device_id: if paired {
                Nullable::some(kr_protocol::ids::DeviceId::new(Uuid::from_bytes([9; 16])))
            } else {
                Nullable::null()
            },
            grant_id: if paired {
                Nullable::some(kr_protocol::ids::GrantId::new(Uuid::from_bytes([8; 16])))
            } else {
                Nullable(grant)
            },
            grant_revision: if paired {
                Nullable::some(kr_protocol::ids::AuthorityRevision::new(1))
            } else {
                Nullable::null()
            },
            controller_generation: ControllerGeneration::new(1),
            connection_id: kr_protocol::ids::ConnectionId::new(Uuid::from_bytes([8; 16])),
        },
        grant_rights: if paired {
            [kr_protocol::rights::ActionRight::SessionClose]
                .into_iter()
                .collect()
        } else {
            kr_protocol::scalars::CanonicalSet::new()
        },
        accepted_deadline_boot_ms: U64::new(kr_ipc::clock::boot_elapsed_ms() + 120_000),
        history: None,
        screen_basis: None,
        workflow_run_id: named,
        // A close needs no lease, a paired device's included.
        lease: None,
        items_readable: false,
        file_items_readable: false,
    }))
}

/// The code a refused response carries.
fn refused_with(frame: ControlFrame) -> ErrorCode {
    match frame {
        ControlFrame::Response(response) => match response.outcome {
            Outcome::Error(error) => error.code,
            Outcome::Ok(_) => panic!("the close must be refused"),
        },
        other => panic!("a refusal is a plain response, not {other:?}"),
    }
}

/// A workflow closes the session its run started, and nothing else.
///
/// The worker serves the local and paired-device ingresses, and the workflow ingress for one
/// method, `session.close`, for the run named in the session's launch provenance. The controls
/// come first, each a close the worker must not do: another run's, one that names no run, one
/// under another method, one that carries a grant, and a run named by an ingress that is not a
/// workflow's. None of them closes the session; the close of the right run does, and the same
/// close sent again before its delivery is confirmed is answered from the first one's receipt.
///
/// KR-REQ-09.07, the key's actor and the exact duplicate only: the close is recorded under the
/// principal the control daemon forwarded for the workflow, not under the daemon's own, and the
/// retry of the same action is answered with what the first close produced. Not shown here: a
/// reused identifier with a different payload, or the stored payload digest.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_workflow_closes_the_session_its_run_started_and_nothing_else() {
    let host = host().await;
    let run = kr_protocol::ids::WorkflowRunId::new(Uuid::from_bytes([0x21; 16]));
    host.service.started_for_workflow(run);
    let mut authority = controller_client(&host).await;
    let mutation = close_mutation(
        &authority,
        &host,
        DEFAULT_MUTATION_TTL.get(),
        ParamsValue::empty(),
    );
    let workflow = kr_protocol::actor::ActorIngress::Workflow;
    let other_run = kr_protocol::ids::WorkflowRunId::new(Uuid::from_bytes([0x22; 16]));
    let mut other_method = mutation.clone();
    other_method.method = Method::TerminalResize.into();
    let grant = Some(kr_protocol::ids::GrantId::new(Uuid::from_bytes([9; 16])));

    for (what, frame) in [
        (
            "another run's close",
            workflow_close(&mutation, workflow, Some(other_run), None),
        ),
        (
            "a close that names no run",
            workflow_close(&mutation, workflow, None, None),
        ),
        (
            "another method",
            workflow_close(&other_method, workflow, Some(run), None),
        ),
        (
            "a close that carries a grant",
            workflow_close(&mutation, workflow, Some(run), grant),
        ),
        (
            "a run named by the local owner",
            workflow_close(
                &mutation,
                kr_protocol::actor::ActorIngress::LocalIpc,
                Some(run),
                None,
            ),
        ),
        (
            "a run named by a paired device",
            workflow_close(
                &mutation,
                kr_protocol::actor::ActorIngress::PairedDevice,
                Some(run),
                None,
            ),
        ),
    ] {
        assert_eq!(
            refused_with(answer_to(&mut authority, frame).await),
            ErrorCode::PermissionDenied,
            "{what}"
        );
    }
    assert!(
        host.service.runtime().session().closure().is_none(),
        "no refused close closed the session"
    );

    let ControlFrame::Response(accepted) = answer_to(
        &mut authority,
        workflow_close(&mutation, workflow, Some(run), None),
    )
    .await
    else {
        panic!("the run that started the session closes it");
    };
    assert!(
        matches!(accepted.outcome, Outcome::Ok(_)),
        "{:?}",
        accepted.outcome
    );
    // The same close sent again before its delivery is confirmed is the same action, and is
    // answered from what the first one produced.
    let ControlFrame::Response(again) = answer_to(
        &mut authority,
        workflow_close(&mutation, workflow, Some(run), None),
    )
    .await
    else {
        panic!("a retry of the close is answered");
    };
    assert_eq!(
        again.outcome, accepted.outcome,
        "the retry is answered with what the first close produced"
    );
    authority
        .confirm_delivery(mutation.action_id)
        .await
        .expect("the delivery is confirmed");
    tokio::time::timeout(
        std::time::Duration::from_secs(30),
        host.service.runtime().wait_closed(),
    )
    .await
    .expect("the closure finishes");
    // The close is recorded under the workflow's own principal, as it was forwarded.
    let journal = rusqlite::Connection::open_with_flags(
        &host.journal_path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .expect("opens the journal");
    let principals: Vec<String> = journal
        .prepare("SELECT actor_id FROM receipts WHERE action_id = ?1")
        .expect("prepares the query")
        .query_map([mutation.action_id.get().as_bytes().as_slice()], |row| {
            row.get(0)
        })
        .expect("reads the receipts")
        .collect::<Result<_, _>>()
        .expect("every row reads");
    assert_eq!(
        principals,
        ["workflow:grant"],
        "the close left one receipt, under the workflow's principal"
    );
}

/// A workflow's close does not travel over a proxy link, whatever run it names. The
/// link declared itself a proxy, and the session is closed by no one over it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_workflow_close_over_a_proxy_link_is_refused() {
    let host = host().await;
    let run = kr_protocol::ids::WorkflowRunId::new(Uuid::from_bytes([0x21; 16]));
    host.service.started_for_workflow(run);
    let authority = controller_client(&host).await;
    let mut proxy = controller_client_declaring(&host, Some(ControllerConnectionRole::Proxy)).await;
    let mutation = close_mutation(
        &authority,
        &host,
        DEFAULT_MUTATION_TTL.get(),
        ParamsValue::empty(),
    );
    assert_eq!(
        refused_with(
            answer_to(
                &mut proxy,
                workflow_close(
                    &mutation,
                    kr_protocol::actor::ActorIngress::Workflow,
                    Some(run),
                    None
                )
            )
            .await
        ),
        ErrorCode::PermissionDenied,
        "a close over a proxy link"
    );
    assert!(
        host.service.runtime().session().closure().is_none(),
        "the refused close closed nothing"
    );
}

/// A session that was not started for any run is closed by no workflow, whichever run
/// asks: its launch carried no provenance for the worker to compare the run with.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_session_started_for_no_run_is_closed_by_no_workflow() {
    let host = host().await;
    let mut authority = controller_client(&host).await;
    let mutation = close_mutation(
        &authority,
        &host,
        DEFAULT_MUTATION_TTL.get(),
        ParamsValue::empty(),
    );
    let run = kr_protocol::ids::WorkflowRunId::new(Uuid::from_bytes([0x21; 16]));
    assert_eq!(
        refused_with(
            answer_to(
                &mut authority,
                workflow_close(
                    &mutation,
                    kr_protocol::actor::ActorIngress::Workflow,
                    Some(run),
                    None
                )
            )
            .await
        ),
        ErrorCode::PermissionDenied,
        "a session with no launch provenance"
    );
    assert!(
        host.service.runtime().session().closure().is_none(),
        "the refused close closed nothing"
    );
}

/// The member `name` of a map-shaped answer, where it has one.
fn member<'a>(value: &'a ParamsValue, name: &str) -> Option<&'a kr_cbor::CanonicalValue> {
    match value.as_value() {
        kr_cbor::CanonicalValue::Map(map) => map.get(name),
        _ => None,
    }
}

/// KR-REQ-23.24: an automatically issued replacement identifier after an uncertain result is
/// rejected, and an explicit later request that shows the earlier result is admitted.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_replacement_identifier_after_an_uncertain_result_is_rejected_until_it_is_shown() {
    let host = host().await;
    let mut client = cli(&host).await;
    let caller = actor(&format!("local:{}", kr_ipc::paths::current_uid()));

    // A first attempt at this subject whose outcome is uncertain. The subject digest is what two
    // requests for the same thing have in common, so it is derived from the mutation itself.
    let first = close_mutation(
        &client,
        &host,
        DEFAULT_MUTATION_TTL.get(),
        ParamsValue::empty(),
    );
    let subject = kr_protocol::action::subject_digest(&first).expect("a subject digest");
    {
        let mut session = host.service.runtime().session();
        let journal = session.journal_mut().expect("a journal");
        let mut earlier = fresh(50, 50, 50);
        earlier.actor_id = caller.clone();
        earlier.subject_digest = subject;
        earlier.method = first.method.clone();
        journal.accept(&earlier).expect("the earlier intent");
        journal
            .mark_dispatching(caller.clone(), action(50), kr_ipc::now_ms())
            .expect("a marker");
        journal
            .settle(
                caller.clone(),
                action(50),
                ReceiptState::Unknown,
                None,
                None,
                kr_ipc::now_ms(),
            )
            .expect("an uncertain outcome");
    };

    // The caller reads the earlier result the way a caller has to: over the wire, under current
    // authority, through the method section 23 provides for it. The revision it then quotes is one
    // it has actually been shown rather than one it was handed by the store.
    let read = send_request(
        &mut client,
        Request {
            request_id: RequestId::new(4),
            method: Method::ActionRead.into(),
            method_version: MethodVersion::V1,
            params: ParamsValue::from_typed(&kr_protocol::receipt::ActionReadParams {
                action_id: action(50),
                session_id: None,
            })
            .expect("encodes"),
        },
    )
    .await;
    let Outcome::Ok(value) = read else {
        panic!("the earlier result is readable: {read:?}");
    };
    let shown_receipt: kr_protocol::receipt::ActionReadResult = value.to_typed().expect("decodes");
    assert_eq!(
        shown_receipt.receipt.state,
        ReceiptState::Unknown,
        "what the caller is shown is the uncertain outcome itself"
    );
    let uncertain_revision = shown_receipt.receipt.revision.get();

    // A fresh identifier for the same subject, naming nothing. This is the service quietly
    // choosing a new identifier, and it is refused.
    let Outcome::Error(error) = send_mutation(&mut client, first.clone()).await else {
        panic!("a fresh identifier must not take an uncertain outcome's place");
    };
    assert_eq!(error.code, ErrorCode::DraftConflict);
    assert!(
        error.message.contains(&action(50).to_string()),
        "the refusal names the result the caller has to show: {}",
        error.message
    );
    assert_eq!(host.service.runtime().state().as_str(), "live");

    // The explicit later request names the earlier action and the revision it was read at.
    let mut expected = kr_cbor::CanonicalMap::new();
    expected
        .insert(
            kr_protocol::action::SUPERSEDES_ACTION_KEY.to_owned(),
            kr_cbor::to_canonical_value(&action(50)).expect("encodes"),
        )
        .expect("one key");
    expected
        .insert(
            kr_protocol::action::SUPERSEDES_REVISION_KEY.to_owned(),
            kr_cbor::CanonicalValue::integer(i128::from(uncertain_revision)).expect("a revision"),
        )
        .expect("a second key");
    let shown = MutationRequest {
        action_id: ActionId::new(kr_ipc::new_uuid()),
        expected: ParamsValue::new(kr_cbor::CanonicalValue::Map(expected)),
        ..first.clone()
    };
    let admitted = send_mutation(&mut client, shown).await;
    assert!(
        matches!(admitted, Outcome::Ok(_)),
        "an explicit later request that shows the earlier unknown result is admitted: {admitted:?}"
    );

    // And a request that quotes a revision it cannot have read is not showing anything.
    let mut wrong = kr_cbor::CanonicalMap::new();
    wrong
        .insert(
            kr_protocol::action::SUPERSEDES_ACTION_KEY.to_owned(),
            kr_cbor::to_canonical_value(&action(50)).expect("encodes"),
        )
        .expect("one key");
    wrong
        .insert(
            kr_protocol::action::SUPERSEDES_REVISION_KEY.to_owned(),
            kr_cbor::CanonicalValue::integer(i128::from(uncertain_revision + 7))
                .expect("a revision"),
        )
        .expect("a second key");
    let stale = MutationRequest {
        action_id: ActionId::new(kr_ipc::new_uuid()),
        expected: ParamsValue::new(kr_cbor::CanonicalValue::Map(wrong)),
        ..first
    };
    let Outcome::Error(error) = send_mutation(&mut client, stale).await else {
        panic!("quoting a revision the caller cannot have read shows nothing");
    };
    assert_eq!(error.code, ErrorCode::DraftConflict);
}

/// The preconditions of a request that supersedes the uncertain outcome of `action_id`, read at
/// `revision`.
fn superseding(action_id: ActionId, revision: u64) -> ParamsValue {
    let mut expected = kr_cbor::CanonicalMap::new();
    expected
        .insert(
            kr_protocol::action::SUPERSEDES_ACTION_KEY.to_owned(),
            kr_cbor::to_canonical_value(&action_id).expect("encodes"),
        )
        .expect("one key");
    expected
        .insert(
            kr_protocol::action::SUPERSEDES_REVISION_KEY.to_owned(),
            kr_cbor::CanonicalValue::integer(i128::from(revision)).expect("a revision"),
        )
        .expect("a second key");
    ParamsValue::new(kr_cbor::CanonicalValue::Map(expected))
}

/// Puts an action of `actor_id` with an uncertain outcome on the subject of `mutation` into the
/// journal, and returns the revision its receipt stands at, as the store holds it.
fn an_uncertain_outcome_for(
    host: &Host,
    actor_id: &ActorId,
    action_id: ActionId,
    mutation: &MutationRequest,
) -> u64 {
    an_uncertain_outcome_kept_as(host, actor_id, action_id, mutation, vec![0xa0])
}

/// As [`an_uncertain_outcome_for`], for a receipt whose kept envelope is `intent`.
fn an_uncertain_outcome_kept_as(
    host: &Host,
    actor_id: &ActorId,
    action_id: ActionId,
    mutation: &MutationRequest,
    intent: Vec<u8>,
) -> u64 {
    an_uncertain_outcome_kept_as_at(
        host,
        actor_id,
        action_id,
        mutation,
        intent,
        kr_ipc::now_ms(),
    )
}

/// As [`an_uncertain_outcome_kept_as`], for a receipt that settled as uncertain at `settled_at`,
/// which is what orders it among the others of its subject.
fn an_uncertain_outcome_kept_as_at(
    host: &Host,
    actor_id: &ActorId,
    action_id: ActionId,
    mutation: &MutationRequest,
    intent: Vec<u8>,
    settled_at: TimestampMs,
) -> u64 {
    an_uncertain_outcome_holding(
        host,
        actor_id,
        action_id,
        mutation,
        intent,
        Digest256::from_bytes([50; 32]),
        settled_at,
    )
}

/// As [`an_uncertain_outcome_kept_as_at`], for a receipt that holds the payload digest `payload`,
/// which is what makes a request sent again under the same identifier the same request.
fn an_uncertain_outcome_holding(
    host: &Host,
    actor_id: &ActorId,
    action_id: ActionId,
    mutation: &MutationRequest,
    intent: Vec<u8>,
    payload: Digest256,
    settled_at: TimestampMs,
) -> u64 {
    let subject = kr_protocol::action::subject_digest(mutation).expect("a subject digest");
    let mut session = host.service.runtime().session();
    let journal = session.journal_mut().expect("a journal");
    let mut earlier = fresh(0, 50, 50);
    earlier.payload_digest = payload;
    earlier.actor_id = actor_id.clone();
    earlier.action_id = action_id;
    earlier.subject_digest = subject;
    earlier.method = mutation.method.clone();
    earlier.intent = intent;
    journal.accept(&earlier).expect("the earlier intent");
    journal
        .mark_dispatching(actor_id.clone(), action_id, settled_at)
        .expect("a marker");
    journal
        .settle(
            actor_id.clone(),
            action_id,
            ReceiptState::Unknown,
            None,
            None,
            settled_at,
        )
        .expect("an uncertain outcome");
    journal
        .read(actor_id.clone(), action_id)
        .expect("readable")
        .expect("the receipt")
        .revision
        .get()
}

/// KR-REQ-23.24: a later request that supersedes an uncertain outcome is admitted for the revision
/// its caller was shown by `action.read`, and for no revision it only knows the number of.
///
/// The revision is a number anyone can write into a request. The caller quotes the right one
/// without having read the receipt and is refused, then reads it over the wire and quotes it again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_quote_of_a_revision_the_caller_was_not_shown_is_refused_until_it_has_read_it() {
    let host = host().await;
    let mut client = cli(&host).await;
    let caller = actor(&format!("local:{}", kr_ipc::paths::current_uid()));
    let first = close_mutation(
        &client,
        &host,
        DEFAULT_MUTATION_TTL.get(),
        ParamsValue::empty(),
    );
    let revision = an_uncertain_outcome_for(&host, &caller, action(51), &first);

    let unread = MutationRequest {
        action_id: ActionId::new(kr_ipc::new_uuid()),
        expected: superseding(action(51), revision),
        ..first.clone()
    };
    let Outcome::Error(error) = send_mutation(&mut client, unread).await else {
        panic!("the revision is the right number, and the caller was shown nothing");
    };
    assert_eq!(error.code, ErrorCode::DraftConflict);
    assert_eq!(host.service.runtime().state().as_str(), "live");

    let read = send_request(
        &mut client,
        Request {
            request_id: RequestId::new(4),
            method: Method::ActionRead.into(),
            method_version: MethodVersion::V1,
            params: ParamsValue::from_typed(&kr_protocol::receipt::ActionReadParams {
                action_id: action(51),
                session_id: None,
            })
            .expect("encodes"),
        },
    )
    .await;
    assert!(matches!(read, Outcome::Ok(_)), "{read:?}");
    let shown = MutationRequest {
        action_id: ActionId::new(kr_ipc::new_uuid()),
        expected: superseding(action(51), revision),
        ..first
    };
    let admitted = send_mutation(&mut client, shown).await;
    assert!(
        matches!(admitted, Outcome::Ok(_)),
        "a caller that has read the receipt may quote its revision: {admitted:?}"
    );
}

/// Puts the receipt of exactly `mutation`, with the envelope the worker keeps of it, into the
/// journal as an uncertain outcome of `actor_id`, and returns the revision it stands at.
fn an_uncertain_outcome_of(host: &Host, actor_id: &ActorId, mutation: &MutationRequest) -> u64 {
    an_uncertain_outcome_of_at(host, actor_id, mutation, kr_ipc::now_ms())
}

/// As [`an_uncertain_outcome_of`], for a receipt that settled as uncertain at `settled_at`.
fn an_uncertain_outcome_of_at(
    host: &Host,
    actor_id: &ActorId,
    mutation: &MutationRequest,
    settled_at: TimestampMs,
) -> u64 {
    an_uncertain_outcome_kept_as_at(
        host,
        actor_id,
        mutation.action_id,
        mutation,
        kr_cbor::to_canonical_vec(mutation).expect("encodes"),
        settled_at,
    )
}

/// A question that the agent `kr-test-agent` asks in the host's session under `request`.
fn asked(host: &Host, request: &str) -> kr_protocol::question::Question {
    asked_with_token(host, request).0
}

/// As [`asked`], with the token the source is given to cancel its own question.
fn asked_with_token(
    host: &Host,
    request: &str,
) -> (
    kr_protocol::question::Question,
    kr_protocol::question::CallerToken,
) {
    let source = kr_worker::questions::binding::VerifiedSource {
        process: kr_ipc::identity::current_process_start_identity().expect("a process identity"),
        executable: Some("kr-test-agent".to_owned()),
        session_member: true,
        ancestry: true,
        launch_channel: true,
        connection_id: kr_protocol::ids::ConnectionId::new(Uuid::from_bytes([7; 16])),
    };
    let params = kr_protocol::question::QuestionCreateParams {
        session_id: host.session_id,
        request_id: request.to_owned(),
        kind: kr_protocol::question::QuestionKind::Input,
        context: "The build finished.".to_owned(),
        question: "What should the release be called?".to_owned(),
        choices: Vec::new(),
        agent_name: Nullable::some("kr-test-agent".to_owned()),
        requested_expiry_ms: Nullable::some(DurationMs::new(600_000)),
        wait_ms: Nullable::null(),
    };
    let now = kr_worker::questions::Now {
        utc_ms: kr_ipc::now_ms(),
        boot_ms: kr_ipc::clock::boot_elapsed_ms(),
    };
    let (created, _) = host
        .service
        .questions()
        .create(&source, &params, now, kr_worker::testing::order_stamp(0))
        .expect("the agent asks");
    (created.question, created.caller_token)
}

/// A `question.answer` for `question`, under a fresh identifier and the preconditions `expected`.
fn answering(
    client: &Client<impl Codec>,
    host: &Host,
    question: &kr_protocol::question::Question,
    expected: ParamsValue,
) -> MutationRequest {
    MutationRequest {
        method: Method::QuestionAnswer.into(),
        params: ParamsValue::from_typed(&kr_protocol::question::QuestionAnswerParams {
            session_id: host.session_id,
            question_id: question.question_id,
            expected_revision: question.revision,
            answer: kr_protocol::question::QuestionAnswer::Input {
                text: "orchid".to_owned(),
            },
        })
        .expect("encodes"),
        ..close_mutation(client, host, DEFAULT_MUTATION_TTL.get(), expected)
    }
}

/// A `question.cancel` for `question`, under a fresh identifier and no preconditions.
fn cancelling(
    client: &Client<impl Codec>,
    host: &Host,
    question: &kr_protocol::question::Question,
) -> MutationRequest {
    MutationRequest {
        method: Method::QuestionCancel.into(),
        params: ParamsValue::from_typed(&kr_protocol::question::QuestionCancelParams {
            session_id: host.session_id,
            question_id: question.question_id,
            expected_revision: question.revision,
        })
        .expect("encodes"),
        ..close_mutation(
            client,
            host,
            DEFAULT_MUTATION_TTL.get(),
            ParamsValue::empty(),
        )
    }
}

/// Reads the receipt of `action_id` over the wire, as a person's client does, and returns the
/// revision it was shown.
async fn revision_shown_for(client: &mut Client<impl Codec>, action_id: ActionId) -> u64 {
    receipt_read_for(client, action_id).await.revision.get()
}

/// Reads the receipt of `action_id` over the wire, as a person's client does.
async fn receipt_read_for(
    client: &mut Client<impl Codec>,
    action_id: ActionId,
) -> kr_protocol::receipt::Receipt {
    let read = send_request(
        client,
        Request {
            request_id: RequestId::new(4),
            method: Method::ActionRead.into(),
            method_version: MethodVersion::V1,
            params: ParamsValue::from_typed(&kr_protocol::receipt::ActionReadParams {
                action_id,
                session_id: None,
            })
            .expect("encodes"),
        },
    )
    .await;
    let Outcome::Ok(value) = read else {
        panic!("the receipt is readable: {read:?}");
    };
    let shown: kr_protocol::receipt::ActionReadResult = value.to_typed().expect("decodes");
    shown.receipt
}

/// The question an answer or a cancellation that the worker took is recorded against, and where
/// it stands.
fn resolved(outcome: Outcome) -> kr_protocol::question::QuestionResolveResult {
    let Outcome::Ok(value) = outcome else {
        panic!("the worker took it: {outcome:?}");
    };
    value.to_typed().expect("decodes")
}

/// KR-REQ-11.63: an answer whose outcome is uncertain holds back no answer to another question of
/// the session. The host used to refuse every later answer of the actor in the session, so one lost
/// reply stopped the person answering anything else until the receipt was pruned.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_uncertain_answer_to_one_question_does_not_hold_back_the_answer_to_another() {
    let host = host().await;
    let mut client = cli(&host).await;
    let caller = actor(&format!("local:{}", kr_ipc::paths::current_uid()));
    let first = asked(&host, "first");
    let second = asked(&host, "second");
    let lost = MutationRequest {
        action_id: action(61),
        ..answering(&client, &host, &first, ParamsValue::empty())
    };
    an_uncertain_outcome_of(&host, &caller, &lost);

    let answer = answering(&client, &host, &second, ParamsValue::empty());
    let sent = kr_cbor::to_canonical_vec(&answer).expect("encodes");
    let action_id = answer.action_id;
    let taken = resolved(send_mutation(&mut client, answer).await);
    assert_eq!(taken.question_id, second.question_id);
    assert_eq!(taken.state, kr_protocol::question::QuestionState::Answered);

    // The envelope the cases plant for an uncertain answer is the one the worker keeps of a real
    // one: the whole request, the question it answers included.
    assert_eq!(
        host.service
            .runtime()
            .session()
            .journal_mut()
            .expect("a journal")
            .read_intent(&caller, action_id)
            .expect("readable"),
        Some(sent),
        "the envelope kept of an answer"
    );
}

/// A `question.answer` whose parameters do not parse is refused in validation, after its receipt is
/// written, as it was before an answer was told apart by its question.
///
/// KR-REQ-09.03, the rejected state only: a request refused in validation leaves a receipt in the
/// `rejected` state, which a later read returns. Not shown here: the other states or the
/// transitions between them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_malformed_answer_is_refused_and_leaves_a_rejected_receipt() {
    let host = host().await;
    let mut client = cli(&host).await;
    let malformed = MutationRequest {
        method: Method::QuestionAnswer.into(),
        params: ParamsValue::empty(),
        ..close_mutation(
            &client,
            &host,
            DEFAULT_MUTATION_TTL.get(),
            ParamsValue::empty(),
        )
    };
    let action_id = malformed.action_id;
    let Outcome::Error(error) = send_mutation(&mut client, malformed).await else {
        panic!("an answer with no question is refused");
    };
    assert_eq!(error.code, ErrorCode::InvalidArgument);
    assert_eq!(
        receipt_read_for(&mut client, action_id).await.state,
        ReceiptState::Rejected,
        "the refusal is recorded"
    );
}

/// KR-REQ-11.63: an answer whose outcome is uncertain still holds back a second answer to the same
/// question, which has to name the first and the revision its sender was shown.
///
/// KR-REQ-23.24, for `question.answer`: a second answer under a fresh identifier is refused naming
/// the earlier one, and is admitted once it quotes the revision its sender read. Not shown here:
/// the retained receipt of a duplicate, or the check of current authority.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_second_answer_to_a_question_with_an_uncertain_answer_has_to_quote_it() {
    let host = host().await;
    let mut client = cli(&host).await;
    let caller = actor(&format!("local:{}", kr_ipc::paths::current_uid()));
    let first = asked(&host, "first");
    let lost = MutationRequest {
        action_id: action(62),
        ..answering(&client, &host, &first, ParamsValue::empty())
    };
    let revision = an_uncertain_outcome_of(&host, &caller, &lost);

    let again = answering(&client, &host, &first, ParamsValue::empty());
    let Outcome::Error(error) = send_mutation(&mut client, again).await else {
        panic!("a new identifier does not take the uncertain answer's place");
    };
    assert_eq!(error.code, ErrorCode::DraftConflict);
    assert!(
        error.message.contains(&action(62).to_string()),
        "the refusal names the answer to show: {}",
        error.message
    );

    let shown = revision_shown_for(&mut client, action(62)).await;
    assert_eq!(shown, revision);
    let quoting = answering(&client, &host, &first, superseding(action(62), shown));
    let taken = resolved(send_mutation(&mut client, quoting).await);
    assert_eq!(taken.question_id, first.question_id);
    assert_eq!(taken.state, kr_protocol::question::QuestionState::Answered);
}

/// KR-REQ-11.63: an uncertain answer to one question is not an outcome of another question, so an
/// answer to the other question that names it quotes an outcome its subject does not have, which is
/// refused as a quote of any action that is not uncertain for the subject is.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_quote_of_an_uncertain_answer_to_another_question_shows_nothing() {
    let host = host().await;
    let mut client = cli(&host).await;
    let caller = actor(&format!("local:{}", kr_ipc::paths::current_uid()));
    let first = asked(&host, "first");
    let second = asked(&host, "second");
    let lost = MutationRequest {
        action_id: action(65),
        ..answering(&client, &host, &first, ParamsValue::empty())
    };
    an_uncertain_outcome_of(&host, &caller, &lost);
    let shown = revision_shown_for(&mut client, action(65)).await;

    let other = answering(&client, &host, &second, superseding(action(65), shown));
    let Outcome::Error(error) = send_mutation(&mut client, other).await else {
        panic!("the uncertain answer is not an outcome of the other question");
    };
    assert_eq!(error.code, ErrorCode::DraftConflict);
    assert!(
        error.message.contains(&action(65).to_string()),
        "the refusal names the quoted answer: {}",
        error.message
    );
}

/// KR-REQ-11.63: where the worker cannot read which question an uncertain answer was for, it holds
/// back every answer of the actor in the session, as it always did. Privacy mode withholds the
/// envelope a settled receipt kept, an envelope may not decode, and one may decode and not be an
/// answer.
///
/// KR-REQ-23.24, for `question.answer`: where the question an earlier uncertain answer was for
/// cannot be read, a later answer under a fresh identifier is refused naming it. Not shown here: a
/// quote that is admitted, the retained receipt of a duplicate, or the check of current
/// authority.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_uncertain_answer_whose_question_cannot_be_read_holds_back_every_answer() {
    for unreadable in ["withheld by privacy mode", "not decodable", "not an answer"] {
        let host = host().await;
        let mut client = cli(&host).await;
        let caller = actor(&format!("local:{}", kr_ipc::paths::current_uid()));
        let first = asked(&host, "first");
        let second = asked(&host, "second");
        let lost = MutationRequest {
            action_id: action(63),
            ..answering(&client, &host, &first, ParamsValue::empty())
        };
        match unreadable {
            "withheld by privacy mode" => {
                host.service
                    .runtime()
                    .session()
                    .enable_privacy(kr_worker::privacy::PrivacyGeneration::new(1), &mut [])
                    .expect("privacy mode is turned on");
                an_uncertain_outcome_of(&host, &caller, &lost);
                assert_eq!(
                    host.service
                        .runtime()
                        .session()
                        .journal_mut()
                        .expect("a journal")
                        .read_intent(&caller, action(63))
                        .expect("readable"),
                    None,
                    "privacy mode kept no envelope of the uncertain answer"
                );
            }
            "not decodable" => {
                an_uncertain_outcome_kept_as(&host, &caller, action(63), &lost, vec![0xff, 0x00]);
            }
            _ => {
                let cancellation = cancelling(&client, &host, &first);
                an_uncertain_outcome_kept_as(
                    &host,
                    &caller,
                    action(63),
                    &lost,
                    kr_cbor::to_canonical_vec(&cancellation).expect("encodes"),
                );
            }
        }

        let answer = answering(&client, &host, &second, ParamsValue::empty());
        let Outcome::Error(error) = send_mutation(&mut client, answer).await else {
            panic!("an answer that cannot be told apart from the uncertain one is held back");
        };
        assert_eq!(error.code, ErrorCode::DraftConflict, "{unreadable}");
        assert!(
            error.message.contains(&action(63).to_string()),
            "the refusal names the answer to show ({unreadable}): {}",
            error.message
        );
    }
}

/// KR-REQ-11.63: of several uncertain answers, the one an answer has to quote is the newest to its
/// own question, whether or not an answer to another question is newer still.
///
/// KR-REQ-23.24, for `question.answer`, which earlier result a later request has to show: the
/// newest uncertain answer to its own question, refused naming it until it is quoted at the
/// revision its sender read. Not shown here: the retained receipt of a duplicate, or the check of
/// current authority.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_answer_has_to_quote_the_newest_uncertain_answer_to_its_own_question() {
    let host = host().await;
    let mut client = cli(&host).await;
    let caller = actor(&format!("local:{}", kr_ipc::paths::current_uid()));
    let first = asked(&host, "first");
    let second = asked(&host, "second");
    // Oldest first, one millisecond apart: an answer to the first question, one to the second, and
    // a newer one to the first.
    let begun = kr_ipc::now_ms().get();
    for (at, (id, question)) in [(66, &first), (67, &second), (68, &first)]
        .into_iter()
        .enumerate()
    {
        let lost = MutationRequest {
            action_id: action(id),
            ..answering(&client, &host, question, ParamsValue::empty())
        };
        let settled = TimestampMs::new(begun + at as u64);
        an_uncertain_outcome_of_at(&host, &caller, &lost, settled);
    }

    let unquoted = answering(&client, &host, &second, ParamsValue::empty());
    let Outcome::Error(error) = send_mutation(&mut client, unquoted).await else {
        panic!("the uncertain answer to the second question is not shown");
    };
    assert_eq!(error.code, ErrorCode::DraftConflict);
    assert!(
        error.message.contains(&action(67).to_string()),
        "the second question's refusal names its own answer: {}",
        error.message
    );

    let unquoted = answering(&client, &host, &first, ParamsValue::empty());
    let Outcome::Error(error) = send_mutation(&mut client, unquoted).await else {
        panic!("the uncertain answer to the first question is not shown");
    };
    assert_eq!(error.code, ErrorCode::DraftConflict);
    assert!(
        error.message.contains(&action(68).to_string()),
        "the first question's refusal names its newest answer: {}",
        error.message
    );

    let shown = revision_shown_for(&mut client, action(68)).await;
    let quoting = answering(&client, &host, &first, superseding(action(68), shown));
    let taken = resolved(send_mutation(&mut client, quoting).await);
    assert_eq!(taken.question_id, first.question_id);
    assert_eq!(taken.state, kr_protocol::question::QuestionState::Answered);
}

/// The client library on the worker's own socket, as a person's client has it.
async fn session_over(host: &Host) -> kr_client::Session {
    let transport = kr_client::ipc::IpcTransport::connect(&host.endpoint, build())
        .await
        .expect("a local connection");
    kr_client::Session::start(transport.shared()).expect("a session")
}

/// The leave to write the kept answers, the way a client outside a store has it.
struct Leaving;

impl kr_client::answers::Keeper for Leaving {
    fn keep<R>(
        &self,
        work: impl FnOnce(&kr_client::answers::Leave<'_>) -> R,
    ) -> Result<R, kr_client::Shown> {
        let writers = kr_ipc::install::hold_writers(
            &kr_ipc::install::Writing::in_roots(std::env::temp_dir(), std::env::temp_dir()),
            &mut || {},
        )
        .expect("a client outside a store holds nothing");
        let leave = kr_client::answers::Leave {
            answers: writers
                .permit(&kr_client::answers::WRITTEN)
                .expect("permitted"),
            sends: writers
                .permit(&kr_client::sends::WRITTEN)
                .expect("permitted"),
        };
        Ok(work(&leave))
    }
}

/// A send of the answer to `question` under `id` whose outcome the worker could not establish, and
/// that `session` still holds unsettled: what a send leaves when its caller gave up on it.
async fn an_older_send(
    host: &Host,
    session: &kr_client::Session,
    caller: &ActorId,
    question: &kr_protocol::question::Question,
    id: ActionId,
    settled_at: TimestampMs,
) {
    let composed = session
        .compose(
            Method::QuestionAnswer,
            id,
            target(host),
            None,
            &ParamsValue::empty(),
            &kr_protocol::question::QuestionAnswerParams {
                session_id: host.session_id,
                question_id: question.question_id,
                expected_revision: question.revision,
                answer: kr_protocol::question::QuestionAnswer::Input {
                    text: "orchid".to_owned(),
                },
            },
            kr_client::answers::ANSWER_TTL,
        )
        .await
        .expect("composes");
    let request = composed.request();
    an_uncertain_outcome_holding(
        host,
        caller,
        id,
        request,
        kr_cbor::to_canonical_vec(request).expect("encodes"),
        kr_protocol::digest::mutation_digest(request, caller).expect("a digest"),
        settled_at,
    );
    // The same request again is answered from what the worker kept of it, and the connection
    // holds it until its caller says what it came to.
    session
        .send(&composed)
        .await
        .expect("the worker answers from the receipt it kept");
}

/// How the person's send of an answer whose older sends are recorded goes: the send of the kept
/// answer, or a new answer to the question.
#[derive(Clone, Copy)]
enum Sending {
    Kept,
    New,
}

/// KR-REQ-11.63: a send of a kept answer that the worker takes lets the connection forget the older
/// sends of that answer, which no reading of the worker will ever settle, and leaves the older sends
/// of another answer as they are.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_send_the_worker_takes_lets_the_connection_forget_the_older_sends_of_that_answer() {
    the_connection_after_a_taken_send(Sending::Kept).await;
}

/// KR-REQ-11.63: so does a new answer to the question that the worker takes, when older sends of an
/// answer to it are recorded.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_new_answer_the_worker_takes_lets_the_connection_forget_the_older_sends_of_that_answer() {
    the_connection_after_a_taken_send(Sending::New).await;
}

async fn the_connection_after_a_taken_send(sending: Sending) {
    use kr_client::answers::{self, AnswerDraft, AnswerDrafts, Answered, Keeper as _, Quoting};
    let host = host().await;
    let session = session_over(&host).await;
    let caller = actor(&format!("local:{}", kr_ipc::paths::current_uid()));
    let first = asked(&host, "first");
    let other = asked(&host, "other");

    let begun = kr_ipc::now_ms().get();
    for (at, (id, question)) in [(81, &first), (82, &first), (83, &other)]
        .into_iter()
        .enumerate()
    {
        let settled = TimestampMs::new(begun + at as u64);
        an_older_send(&host, &session, &caller, question, action(id), settled).await;
    }
    assert_eq!(
        session.submitted_actions().await.len(),
        3,
        "the connection holds the three older sends"
    );

    // The answer is kept on this device with the two older sends of it recorded.
    let directory = tempfile::TempDir::new().expect("a directory");
    let drafts = AnswerDrafts::open(directory.path().join("answers")).expect("the store opens");
    let draft = AnswerDraft {
        version: answers::ANSWER_FORMAT,
        target: target(&host),
        session_id: host.session_id,
        question_id: first.question_id,
        question_revision: first.revision,
        answer: kr_protocol::question::QuestionAnswer::Input {
            text: "orchid".to_owned(),
        },
        drafted_at_ms: kr_ipc::now_ms(),
    };
    let basis = drafts.basis(first.question_id).expect("the pair reads");
    Leaving
        .keep(|leave| drafts.begin(&draft, &basis, &[], action(81), leave))
        .expect("the leave")
        .expect("recorded");
    let basis = drafts.basis(first.question_id).expect("the pair reads");
    Leaving
        .keep(|leave| {
            drafts.record_send(first.question_id, &basis, &[action(81)], action(82), leave)
        })
        .expect("the leave")
        .expect("recorded");

    // The person sends it: the worker shows the older sends, takes the new one, and the connection
    // lets go of the two older sends of this answer.
    let (kept, basis) = drafts
        .entry(first.question_id)
        .expect("reads")
        .expect("the answer is kept");
    let attempt = match sending {
        Sending::Kept => {
            answers::send(&session, &Leaving, &drafts, &kept, &basis, Quoting::Sending).await
        }
        Sending::New => {
            answers::answer(
                &session,
                &Leaving,
                &drafts,
                target(&host),
                &first,
                kept.answer.clone(),
                kr_ipc::now_ms(),
                Quoting::Sending,
            )
            .await
        }
    };
    let Ok(Answered::Sent(resolved)) = attempt.outcome else {
        panic!("the worker takes the send: {:?}", attempt.outcome);
    };
    assert_eq!(
        resolved.state,
        kr_protocol::question::QuestionState::Answered
    );
    let held: Vec<ActionId> = session
        .submitted_actions()
        .await
        .iter()
        .map(|each| each.action_id)
        .collect();
    assert_eq!(
        held,
        vec![action(83)],
        "only the older send of the other answer is held"
    );
}

/// KR-REQ-11.63: a cancellation whose outcome is uncertain holds back no cancellation of another
/// question of the session. The host used to refuse every later cancellation of the actor in the
/// session, so one lost reply stopped the person withdrawing any other question.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_uncertain_cancellation_of_one_question_does_not_hold_back_the_cancellation_of_another()
{
    let host = host().await;
    let mut client = cli(&host).await;
    let caller = actor(&format!("local:{}", kr_ipc::paths::current_uid()));
    let first = asked(&host, "first");
    let second = asked(&host, "second");
    let lost = MutationRequest {
        action_id: action(71),
        ..cancelling(&client, &host, &first)
    };
    an_uncertain_outcome_of(&host, &caller, &lost);

    let cancel = cancelling(&client, &host, &second);
    let sent = kr_cbor::to_canonical_vec(&cancel).expect("encodes");
    let action_id = cancel.action_id;
    let taken = resolved(send_mutation(&mut client, cancel).await);
    assert_eq!(taken.question_id, second.question_id);
    assert_eq!(taken.state, kr_protocol::question::QuestionState::Cancelled);

    // The envelope the cases plant for an uncertain cancellation is the one the worker keeps of a
    // real one: the whole request, the question it names included.
    assert_eq!(
        host.service
            .runtime()
            .session()
            .journal_mut()
            .expect("a journal")
            .read_intent(&caller, action_id)
            .expect("readable"),
        Some(sent),
        "the envelope kept of a cancellation"
    );
}

/// KR-REQ-11.63: a cancellation whose outcome is uncertain still holds back a second cancellation of
/// the same question, which has to name the first and the revision its sender was shown.
///
/// KR-REQ-23.24, for `question.cancel`: a second cancellation under a fresh identifier is refused
/// naming the earlier one, and is admitted once it quotes the revision its sender read. Not shown
/// here: the retained receipt of a duplicate, or the check of current authority.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_second_cancellation_of_a_question_with_an_uncertain_cancellation_has_to_quote_it() {
    let host = host().await;
    let mut client = cli(&host).await;
    let caller = actor(&format!("local:{}", kr_ipc::paths::current_uid()));
    let first = asked(&host, "first");
    let lost = MutationRequest {
        action_id: action(72),
        ..cancelling(&client, &host, &first)
    };
    let revision = an_uncertain_outcome_of(&host, &caller, &lost);

    let again = cancelling(&client, &host, &first);
    let Outcome::Error(error) = send_mutation(&mut client, again).await else {
        panic!("a new identifier does not take the uncertain cancellation's place");
    };
    assert_eq!(error.code, ErrorCode::DraftConflict);
    assert!(
        error.message.contains(&action(72).to_string()),
        "the refusal names the cancellation to show: {}",
        error.message
    );

    let shown = revision_shown_for(&mut client, action(72)).await;
    assert_eq!(shown, revision);
    let quoting = MutationRequest {
        expected: superseding(action(72), shown),
        ..cancelling(&client, &host, &first)
    };
    let taken = resolved(send_mutation(&mut client, quoting).await);
    assert_eq!(taken.question_id, first.question_id);
    assert_eq!(taken.state, kr_protocol::question::QuestionState::Cancelled);
}

/// KR-REQ-11.63: an uncertain cancellation of one question is not an outcome of another question,
/// so a cancellation of the other question that names it quotes an outcome its subject does not
/// have, which is refused as a quote of any action that is not uncertain for the subject is.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_quote_of_an_uncertain_cancellation_of_another_question_shows_nothing() {
    let host = host().await;
    let mut client = cli(&host).await;
    let caller = actor(&format!("local:{}", kr_ipc::paths::current_uid()));
    let first = asked(&host, "first");
    let second = asked(&host, "second");
    let lost = MutationRequest {
        action_id: action(73),
        ..cancelling(&client, &host, &first)
    };
    an_uncertain_outcome_of(&host, &caller, &lost);
    let shown = revision_shown_for(&mut client, action(73)).await;

    let other = MutationRequest {
        expected: superseding(action(73), shown),
        ..cancelling(&client, &host, &second)
    };
    let Outcome::Error(error) = send_mutation(&mut client, other).await else {
        panic!("the uncertain cancellation is not an outcome of the other question");
    };
    assert_eq!(error.code, ErrorCode::DraftConflict);
    assert!(
        error.message.contains(&action(73).to_string()),
        "the refusal names the quoted cancellation: {}",
        error.message
    );
}

/// KR-REQ-11.63: of several uncertain cancellations, the one a cancellation has to quote is the
/// newest of its own question, whether or not a cancellation of another question is newer still.
///
/// KR-REQ-23.24, for `question.cancel`, which earlier result a later request has to show: the
/// newest uncertain cancellation of its own question, refused naming it until it is quoted at the
/// revision its sender read. Not shown here: the retained receipt of a duplicate, or the check of
/// current authority.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cancellation_has_to_quote_the_newest_uncertain_cancellation_of_its_own_question() {
    let host = host().await;
    let mut client = cli(&host).await;
    let caller = actor(&format!("local:{}", kr_ipc::paths::current_uid()));
    let first = asked(&host, "first");
    let second = asked(&host, "second");
    // Oldest first, one millisecond apart: a cancellation of the first question, one of the second,
    // and a newer one of the first.
    let begun = kr_ipc::now_ms().get();
    for (at, (id, question)) in [(74, &first), (75, &second), (76, &first)]
        .into_iter()
        .enumerate()
    {
        let lost = MutationRequest {
            action_id: action(id),
            ..cancelling(&client, &host, question)
        };
        let settled = TimestampMs::new(begun + at as u64);
        an_uncertain_outcome_of_at(&host, &caller, &lost, settled);
    }

    let unquoted = cancelling(&client, &host, &second);
    let Outcome::Error(error) = send_mutation(&mut client, unquoted).await else {
        panic!("the uncertain cancellation of the second question is not shown");
    };
    assert_eq!(error.code, ErrorCode::DraftConflict);
    assert!(
        error.message.contains(&action(75).to_string()),
        "the second question's refusal names its own cancellation: {}",
        error.message
    );

    let unquoted = cancelling(&client, &host, &first);
    let Outcome::Error(error) = send_mutation(&mut client, unquoted).await else {
        panic!("the uncertain cancellation of the first question is not shown");
    };
    assert_eq!(error.code, ErrorCode::DraftConflict);
    assert!(
        error.message.contains(&action(76).to_string()),
        "the first question's refusal names its newest cancellation: {}",
        error.message
    );

    let shown = revision_shown_for(&mut client, action(76)).await;
    let quoting = MutationRequest {
        expected: superseding(action(76), shown),
        ..cancelling(&client, &host, &first)
    };
    let taken = resolved(send_mutation(&mut client, quoting).await);
    assert_eq!(taken.question_id, first.question_id);
    assert_eq!(taken.state, kr_protocol::question::QuestionState::Cancelled);
}

/// KR-REQ-11.63: where the worker cannot read which question an uncertain cancellation was for, it
/// holds back every cancellation of the actor in the session, as it always did. Privacy mode
/// withholds the envelope a settled receipt kept, an envelope may not decode, and one may decode
/// and not be a cancellation.
///
/// KR-REQ-23.24, for `question.cancel`: where the question an earlier uncertain cancellation was
/// for cannot be read, a later cancellation under a fresh identifier is refused naming it. Not
/// shown here: a quote that is admitted, the retained receipt of a duplicate, or the check of
/// current authority.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_uncertain_cancellation_whose_question_cannot_be_read_holds_back_every_cancellation() {
    for unreadable in [
        "withheld by privacy mode",
        "not decodable",
        "not a cancellation",
    ] {
        let host = host().await;
        let mut client = cli(&host).await;
        let caller = actor(&format!("local:{}", kr_ipc::paths::current_uid()));
        let first = asked(&host, "first");
        let second = asked(&host, "second");
        let lost = MutationRequest {
            action_id: action(77),
            ..cancelling(&client, &host, &first)
        };
        match unreadable {
            "withheld by privacy mode" => {
                host.service
                    .runtime()
                    .session()
                    .enable_privacy(kr_worker::privacy::PrivacyGeneration::new(1), &mut [])
                    .expect("privacy mode is turned on");
                an_uncertain_outcome_of(&host, &caller, &lost);
                assert_eq!(
                    host.service
                        .runtime()
                        .session()
                        .journal_mut()
                        .expect("a journal")
                        .read_intent(&caller, action(77))
                        .expect("readable"),
                    None,
                    "privacy mode kept no envelope of the uncertain cancellation"
                );
            }
            "not decodable" => {
                an_uncertain_outcome_kept_as(&host, &caller, action(77), &lost, vec![0xff, 0x00]);
            }
            _ => {
                let answer = answering(&client, &host, &first, ParamsValue::empty());
                an_uncertain_outcome_kept_as(
                    &host,
                    &caller,
                    action(77),
                    &lost,
                    kr_cbor::to_canonical_vec(&answer).expect("encodes"),
                );
            }
        }

        let cancel = cancelling(&client, &host, &second);
        let Outcome::Error(error) = send_mutation(&mut client, cancel).await else {
            panic!("a cancellation that cannot be told apart from the uncertain one is held back");
        };
        assert_eq!(error.code, ErrorCode::DraftConflict, "{unreadable}");
        assert!(
            error.message.contains(&action(77).to_string()),
            "the refusal names the cancellation to show ({unreadable}): {}",
            error.message
        );
    }
}

/// A `question.cancel` whose parameters do not parse is refused in validation, after its receipt is
/// written, as it was before a cancellation was told apart by its question.
///
/// KR-REQ-09.03, the rejected state only: a request refused in validation leaves a receipt in the
/// `rejected` state, which a later read returns. Not shown here: the other states or the
/// transitions between them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_malformed_cancellation_is_refused_and_leaves_a_rejected_receipt() {
    let host = host().await;
    let mut client = cli(&host).await;
    let malformed = MutationRequest {
        method: Method::QuestionCancel.into(),
        params: ParamsValue::empty(),
        ..close_mutation(
            &client,
            &host,
            DEFAULT_MUTATION_TTL.get(),
            ParamsValue::empty(),
        )
    };
    let action_id = malformed.action_id;
    let Outcome::Error(error) = send_mutation(&mut client, malformed).await else {
        panic!("a cancellation with no question is refused");
    };
    assert_eq!(error.code, ErrorCode::InvalidArgument);
    assert_eq!(
        receipt_read_for(&mut client, action_id).await.state,
        ReceiptState::Rejected,
        "the refusal is recorded"
    );
}

/// The requests a question's source sends whose subject is the target alone, and what tells two
/// requests of one kind apart: the question a cancellation names, the request identifier a question
/// is asked under, the de-duplication identifier an alert is raised under, and the request
/// identifier a link item is raised under.
#[derive(Clone, Copy, Debug)]
enum Sourced {
    OwnCancellation,
    Question,
    Alert,
    Item,
}

/// One identity of a source's requests. `label` is the request identifier of a question and the
/// de-duplication identifier of an alert; the question and its token are what a cancellation of the
/// source's own names.
struct Identity {
    label: &'static str,
    question: kr_protocol::question::Question,
    token: kr_protocol::question::CallerToken,
}

fn identity(host: &Host, label: &'static str) -> Identity {
    let (question, token) = asked_with_token(host, &format!("of-{label}"));
    Identity {
        label,
        question,
        token,
    }
}

/// Registers this test process with the worker's broker as an agent the worker launched. The worker
/// then binds what the process sends to the session, as it binds a helper that runs under an agent.
/// It also names this test process as the link program, since no `kr-open-link` stands beside a
/// test worker.
fn bound_to_the_session(host: &Host) {
    host.service
        .questions()
        .take_this_for_the_link_program(&std::env::current_exe().expect("this test's program"));
    let process = kr_ipc::identity::current_process_start_identity().expect("a process identity");
    let instance = ApplicationInstanceId::new(Uuid::from_bytes([9; 16]));
    host.service
        .broker()
        .register_instance(
            instance,
            kr_protocol::broker::IntegrationMode::Gateway,
            None,
            Some(kr_worker::broker::ManagedProcess::new(
                instance,
                process.clone(),
                kr_worker::broker::TransportHandle {
                    transport: kr_worker::broker::BrokerTransport::PrivateSocket,
                    application_instance_id: instance,
                    executable_digest: Digest256::from_bytes([1; 32]),
                    process,
                },
                kr_worker::broker::Credential::generate().expect("a launch credential"),
                TimestampMs::new(1),
            )),
        )
        .expect("the instance is registered");
}

impl Sourced {
    const ALL: [Self; 4] = [
        Self::OwnCancellation,
        Self::Question,
        Self::Alert,
        Self::Item,
    ];

    fn method(self) -> Method {
        match self {
            Self::OwnCancellation => Method::QuestionCancelOwn,
            Self::Question => Method::QuestionCreate,
            Self::Alert => Method::AlertCreate,
            Self::Item => Method::ItemCreate,
        }
    }

    /// The request of this kind for `identity`, under a fresh action identifier and the
    /// preconditions `expected`.
    fn request(
        self,
        client: &Client<impl Codec>,
        host: &Host,
        identity: &Identity,
        expected: ParamsValue,
    ) -> MutationRequest {
        let params = match self {
            Self::OwnCancellation => {
                ParamsValue::from_typed(&kr_protocol::question::QuestionCancelOwnParams {
                    session_id: host.session_id,
                    question_id: identity.question.question_id,
                    caller_token: identity.token.clone(),
                })
            }
            Self::Question => {
                ParamsValue::from_typed(&kr_protocol::question::QuestionCreateParams {
                    session_id: host.session_id,
                    request_id: identity.label.to_owned(),
                    agent_name: Nullable::some("kr-test-agent".to_owned()),
                    context: "The build finished.".to_owned(),
                    question: "What should the release be called?".to_owned(),
                    kind: kr_protocol::question::QuestionKind::Input,
                    choices: Vec::new(),
                    requested_expiry_ms: Nullable::some(DurationMs::new(600_000)),
                    wait_ms: Nullable::null(),
                })
            }
            Self::Alert => ParamsValue::from_typed(&kr_protocol::question::AlertCreateParams {
                session_id: host.session_id,
                dedup_id: identity.label.to_owned(),
                agent_name: Nullable::some("kr-test-agent".to_owned()),
                text: "The build finished.".to_owned(),
                severity: kr_protocol::question::AlertSeverity::Info,
                safe_session_link: Nullable::null(),
            }),
            Self::Item => ParamsValue::from_typed(&kr_protocol::question::ItemCreateParams {
                session_id: host.session_id,
                request_id: identity.label.to_owned(),
                agent_name: Nullable::some("kr-test-agent".to_owned()),
                item: kr_protocol::question::ItemInput::Link {
                    address: format!("https://example.com/{}", identity.label),
                },
            }),
        };
        MutationRequest {
            method: self.method().into(),
            params: params.expect("encodes"),
            ..close_mutation(client, host, DEFAULT_MUTATION_TTL.get(), expected)
        }
    }

    /// The envelope the worker keeps of `request`: the whole request, except that a cancellation
    /// from the question's source keeps no caller token and a link item keeps no address.
    fn kept(self, request: &MutationRequest) -> Vec<u8> {
        let kept = match self {
            Self::Item => {
                let params: kr_protocol::question::ItemCreateParams =
                    request.params.to_typed().expect("decodes");
                MutationRequest {
                    params: ParamsValue::from_typed(&params.redacted()).expect("encodes"),
                    ..request.clone()
                }
            }
            Self::OwnCancellation => {
                let params: kr_protocol::question::QuestionCancelOwnParams =
                    request.params.to_typed().expect("decodes");
                MutationRequest {
                    params: ParamsValue::from_typed(
                        &kr_protocol::question::QuestionCancelOwnParams {
                            caller_token: kr_protocol::question::CallerToken::new(Vec::new()),
                            ..params
                        },
                    )
                    .expect("encodes"),
                    ..request.clone()
                }
            }
            Self::Question | Self::Alert => request.clone(),
        };
        kr_cbor::to_canonical_vec(&kept).expect("encodes")
    }

    /// Puts an uncertain outcome of `request` into the journal as `actor_id`'s, kept as the worker
    /// keeps it and recorded at `recorded_at`, and returns the revision its receipt stands at.
    fn lost(
        self,
        host: &Host,
        actor_id: &ActorId,
        request: &MutationRequest,
        recorded_at: TimestampMs,
    ) -> u64 {
        an_uncertain_outcome_kept_as_at(
            host,
            actor_id,
            request.action_id,
            request,
            self.kept(request),
            recorded_at,
        )
    }

    /// Checks that the worker took `outcome` as a request of this kind for `identity`.
    fn assert_taken(self, outcome: Outcome, identity: &Identity) {
        let Outcome::Ok(value) = outcome else {
            panic!("{self:?}: the worker took the request: {outcome:?}");
        };
        match self {
            Self::OwnCancellation => {
                let own: kr_protocol::question::QuestionOwnResult =
                    value.to_typed().expect("decodes");
                assert_eq!(own.question.question_id, identity.question.question_id);
                assert_eq!(
                    own.question.state,
                    kr_protocol::question::QuestionState::Cancelled
                );
            }
            Self::Question => {
                let created: kr_protocol::question::QuestionCreateResult =
                    value.to_typed().expect("decodes");
                assert_eq!(
                    created.question.state,
                    kr_protocol::question::QuestionState::Pending
                );
                assert_ne!(created.question.question_id, identity.question.question_id);
                assert!(!created.deduplicated);
            }
            Self::Alert => {
                let raised: kr_protocol::question::AlertCreateResult =
                    value.to_typed().expect("decodes");
                assert_eq!(raised.alert.dedup_id, identity.label);
                assert!(!raised.deduplicated);
            }
            Self::Item => {
                let raised: kr_protocol::question::ItemCreateResult =
                    value.to_typed().expect("decodes");
                assert_eq!(raised.item.kind, kr_protocol::question::QuestionKind::Item);
                assert_eq!(
                    raised.item.state,
                    kr_protocol::question::QuestionState::Pending
                );
                assert!(!raised.deduplicated);
            }
        }
    }
}

/// Checks that `outcome` is the refusal that names `action_id`: a request that shows nothing of the
/// uncertain outcome of that action, or one that quotes an action that is not uncertain for it.
fn assert_refused_naming(outcome: Outcome, action_id: ActionId, context: &str) {
    let Outcome::Error(error) = outcome else {
        panic!("{context}: the request is refused: {outcome:?}");
    };
    assert_eq!(error.code, ErrorCode::DraftConflict, "{context}");
    assert!(
        error.message.contains(&action_id.to_string()),
        "{context}: the refusal names {action_id}: {}",
        error.message
    );
}

/// Build only the stored form. No source path is needed to test journal recovery.
fn retained_file_item(client: &Client<impl Codec>, host: &Host) -> MutationRequest {
    use kr_protocol::question::{ItemCreateParams, ItemInput};

    let params = ItemCreateParams {
        session_id: host.session_id,
        request_id: "prior-item".to_owned(),
        agent_name: Nullable::null(),
        item: ItemInput::File {
            path: String::new(),
        },
    };
    let kept = ParamsValue::from_typed(&params.redacted()).expect("encodes the retained item");
    assert!(
        kept.to_typed::<ItemCreateParams>().is_err(),
        "an empty path is invalid on the wire"
    );
    MutationRequest {
        method: Method::ItemCreate.into(),
        params: kept,
        ..close_mutation(
            client,
            host,
            DEFAULT_MUTATION_TTL.get(),
            ParamsValue::empty(),
        )
    }
}

fn keep_uncertain_item(host: &Host, request: &MutationRequest) {
    let caller = actor(&format!("local:{}", kr_ipc::paths::current_uid()));
    let intent = kr_cbor::to_canonical_vec(request).expect("the retained envelope");
    let digest = kr_protocol::digest::mutation_digest(request, &caller).expect("payload digest");
    an_uncertain_outcome_holding(
        host,
        &caller,
        request.action_id,
        request,
        intent.clone(),
        digest,
        kr_ipc::now_ms(),
    );
    assert_eq!(
        host.service
            .runtime()
            .session()
            .journal_mut()
            .expect("the journal")
            .read_intent(&caller, request.action_id)
            .expect("reads the item"),
        Some(intent)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_uncertain_file_item_holds_back_only_its_own_request_id() {
    let host = host().await;
    bound_to_the_session(&host);
    let mut client = cli(&host).await;
    let lost = retained_file_item(&client, &host);
    keep_uncertain_item(&host, &lost);
    let same = identity(&host, "prior-item");
    let other = identity(&host, "other-item");
    let repeated = Sourced::Item.request(&client, &host, &same, ParamsValue::empty());
    assert_ne!(repeated.action_id, lost.action_id);
    assert_refused_naming(
        send_mutation(&mut client, repeated).await,
        lost.action_id,
        "same item request",
    );
    let fresh = Sourced::Item.request(&client, &host, &other, ParamsValue::empty());
    assert_eq!(
        kr_protocol::action::subject_digest(&fresh).expect("subject"),
        kr_protocol::action::subject_digest(&lost).expect("subject")
    );
    let outcome = send_mutation(&mut client, fresh).await;
    if let Outcome::Error(error) = &outcome {
        assert_ne!(
            error.code,
            ErrorCode::DraftConflict,
            "the unrelated link must not inherit the file item's uncertain outcome"
        );
    }
    Sourced::Item.assert_taken(outcome, &other);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unreadable_retained_file_item_still_holds_back_another_request() {
    use kr_cbor::{CanonicalMap, CanonicalValue};
    for field in ["request_id", "item"] {
        let host = host().await;
        bound_to_the_session(&host);
        let mut client = cli(&host).await;
        let mut lost = retained_file_item(&client, &host);
        let CanonicalValue::Map(params) = lost.params.into_value() else {
            panic!("item parameters are a map");
        };
        let mut entries = params.into_entries();
        entries.retain(|(key, _)| key != field);
        lost.params = ParamsValue::new(CanonicalValue::Map(
            CanonicalMap::from_sorted_entries(entries).expect("the remaining fields are ordered"),
        ));
        keep_uncertain_item(&host, &lost);
        let fresh = Sourced::Item.request(
            &client,
            &host,
            &identity(&host, "other-item"),
            ParamsValue::empty(),
        );
        assert_refused_naming(
            send_mutation(&mut client, fresh).await,
            lost.action_id,
            field,
        );
    }
}

/// KR-REQ-11.63: a question's source whose request has an uncertain outcome is held back in nothing
/// it asks of another identity. The host used to refuse every later cancellation, question and alert
/// of the actor in the session, so one lost reply stopped the source asking or reporting anything
/// else until the receipt was pruned.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_uncertain_request_of_a_source_does_not_hold_back_a_request_of_another_identity() {
    for kind in Sourced::ALL {
        let host = host().await;
        bound_to_the_session(&host);
        let mut client = cli(&host).await;
        let caller = actor(&format!("local:{}", kr_ipc::paths::current_uid()));
        let (first, second) = (identity(&host, "first"), identity(&host, "second"));
        let lost = MutationRequest {
            action_id: action(81),
            ..kind.request(&client, &host, &first, ParamsValue::empty())
        };
        kind.lost(&host, &caller, &lost, kr_ipc::now_ms());

        let request = kind.request(&client, &host, &second, ParamsValue::empty());
        let (kept, action_id) = (kind.kept(&request), request.action_id);
        kind.assert_taken(send_mutation(&mut client, request).await, &second);

        // The envelope the cases plant for an uncertain request is the one the worker keeps of a real
        // one: the whole request, the identity it carries included.
        assert_eq!(
            host.service
                .runtime()
                .session()
                .journal_mut()
                .expect("a journal")
                .read_intent(&caller, action_id)
                .expect("readable"),
            Some(kept),
            "{kind:?}: the envelope kept of the request"
        );
    }
}

/// KR-REQ-11.63: an uncertain request of one identity is not an outcome of another identity, so a
/// request of the other identity that names it quotes an outcome its subject does not have, which is
/// refused as a quote of any action that is not uncertain for the subject is.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_quote_of_an_uncertain_request_of_another_identity_shows_nothing() {
    for kind in Sourced::ALL {
        let host = host().await;
        bound_to_the_session(&host);
        let mut client = cli(&host).await;
        let caller = actor(&format!("local:{}", kr_ipc::paths::current_uid()));
        let (first, second) = (identity(&host, "first"), identity(&host, "second"));
        let lost = MutationRequest {
            action_id: action(82),
            ..kind.request(&client, &host, &first, ParamsValue::empty())
        };
        kind.lost(&host, &caller, &lost, kr_ipc::now_ms());
        let shown = revision_shown_for(&mut client, action(82)).await;

        let other = kind.request(&client, &host, &second, superseding(action(82), shown));
        assert_refused_naming(
            send_mutation(&mut client, other).await,
            action(82),
            &format!("{kind:?}"),
        );
    }
}

/// KR-REQ-11.63: of several uncertain requests, the one a request has to quote is the newest of its
/// own identity, whether or not a request of another identity is newer still.
///
/// KR-REQ-23.24, for `question.cancel_own`, `question.create`, `alert.create` and `item.create`,
/// which earlier result a later request has to show: the newest uncertain request of its own
/// identity, refused
/// naming it until it is quoted at the revision its sender read. Not shown here: the retained
/// receipt of a duplicate, or the check of current authority.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_request_has_to_quote_the_newest_uncertain_request_of_its_own_identity() {
    for kind in Sourced::ALL {
        let host = host().await;
        bound_to_the_session(&host);
        let mut client = cli(&host).await;
        let caller = actor(&format!("local:{}", kr_ipc::paths::current_uid()));
        let (first, second) = (identity(&host, "first"), identity(&host, "second"));
        // Oldest first, one millisecond apart: a request of the first identity, one of the second,
        // and a newer one of the first.
        let begun = kr_ipc::now_ms().get();
        for (at, (id, whose)) in [(83, &first), (84, &second), (85, &first)]
            .into_iter()
            .enumerate()
        {
            let lost = MutationRequest {
                action_id: action(id),
                ..kind.request(&client, &host, whose, ParamsValue::empty())
            };
            kind.lost(&host, &caller, &lost, TimestampMs::new(begun + at as u64));
        }

        let unquoted = kind.request(&client, &host, &second, ParamsValue::empty());
        assert_refused_naming(
            send_mutation(&mut client, unquoted).await,
            action(84),
            &format!("{kind:?}: the second identity's own request"),
        );
        let unquoted = kind.request(&client, &host, &first, ParamsValue::empty());
        assert_refused_naming(
            send_mutation(&mut client, unquoted).await,
            action(85),
            &format!("{kind:?}: the first identity's newest request"),
        );

        let shown = revision_shown_for(&mut client, action(85)).await;
        let quoting = kind.request(&client, &host, &first, superseding(action(85), shown));
        kind.assert_taken(send_mutation(&mut client, quoting).await, &first);
    }
}

/// KR-REQ-11.63: where the worker cannot read which identity an uncertain request had, it holds back
/// every request of that kind by the actor in the session, as it always did. Privacy mode withholds
/// the envelope a settled receipt kept, an envelope may not decode, and one may decode and not be a
/// request of the kind.
///
/// KR-REQ-23.24, for `question.cancel_own`, `question.create`, `alert.create` and `item.create`:
/// where the identity an earlier uncertain request had cannot be read, a later request of the kind
/// under a fresh identifier is refused naming it. Not shown here: a quote that is admitted, the
/// retained receipt of a duplicate, or the check of current authority.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_uncertain_request_whose_identity_cannot_be_read_holds_back_every_request_of_its_kind() {
    for kind in Sourced::ALL {
        for unreadable in [
            "withheld by privacy mode",
            "not decodable",
            "not a request of the kind",
        ] {
            let host = host().await;
            bound_to_the_session(&host);
            let mut client = cli(&host).await;
            let caller = actor(&format!("local:{}", kr_ipc::paths::current_uid()));
            let (first, second) = (identity(&host, "first"), identity(&host, "second"));
            let lost = MutationRequest {
                action_id: action(87),
                ..kind.request(&client, &host, &first, ParamsValue::empty())
            };
            match unreadable {
                "withheld by privacy mode" => {
                    host.service
                        .runtime()
                        .session()
                        .enable_privacy(kr_worker::privacy::PrivacyGeneration::new(1), &mut [])
                        .expect("privacy mode is turned on");
                    kind.lost(&host, &caller, &lost, kr_ipc::now_ms());
                    assert_eq!(
                        host.service
                            .runtime()
                            .session()
                            .journal_mut()
                            .expect("a journal")
                            .read_intent(&caller, action(87))
                            .expect("readable"),
                        None,
                        "{kind:?}: privacy mode kept no envelope of the uncertain request"
                    );
                }
                "not decodable" => {
                    an_uncertain_outcome_kept_as(
                        &host,
                        &caller,
                        action(87),
                        &lost,
                        vec![0xff, 0x00],
                    );
                }
                _ => {
                    let close = close_mutation(
                        &client,
                        &host,
                        DEFAULT_MUTATION_TTL.get(),
                        ParamsValue::empty(),
                    );
                    an_uncertain_outcome_kept_as(
                        &host,
                        &caller,
                        action(87),
                        &lost,
                        kr_cbor::to_canonical_vec(&close).expect("encodes"),
                    );
                }
            }

            let request = kind.request(&client, &host, &second, ParamsValue::empty());
            assert_refused_naming(
                send_mutation(&mut client, request).await,
                action(87),
                &format!("{kind:?}, {unreadable}"),
            );
        }
    }
}

/// A link item is raised by the link program and by no other program of the session, and by none
/// while privacy mode is on: both refusals are fixed sentences that repeat no address, and nothing
/// is raised.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_link_item_is_refused_from_any_other_program_and_while_privacy_mode_is_on() {
    let host = host().await;
    bound_to_the_session(&host);
    let mut client = cli(&host).await;

    // The caller is bound to the session, and is not the link program.
    host.service
        .questions()
        .take_this_for_the_link_program(std::path::Path::new("/nonexistent/kr-open-link"));
    let other = Sourced::Item.request(
        &client,
        &host,
        &identity(&host, "other-program"),
        ParamsValue::empty(),
    );
    let Outcome::Error(error) = send_mutation(&mut client, other).await else {
        panic!("a program that is not the link program is refused");
    };
    assert_eq!(error.code, ErrorCode::PermissionDenied, "{}", error.message);
    assert!(!error.message.contains("example.com"), "{}", error.message);
    assert_eq!(
        host.service
            .questions()
            .item_addresses_held()
            .expect("reads"),
        0
    );

    // The caller is the link program, and privacy mode is on.
    host.service
        .questions()
        .take_this_for_the_link_program(&std::env::current_exe().expect("this test's program"));
    host.service
        .runtime()
        .session()
        .enable_privacy(kr_worker::privacy::PrivacyGeneration::new(1), &mut [])
        .expect("privacy mode is turned on");
    let private = Sourced::Item.request(
        &client,
        &host,
        &identity(&host, "private"),
        ParamsValue::empty(),
    );
    let Outcome::Error(error) = send_mutation(&mut client, private).await else {
        panic!("a link is refused while privacy mode is on");
    };
    assert_eq!(error.code, ErrorCode::PermissionDenied, "{}", error.message);
    assert!(!error.message.contains("example.com"), "{}", error.message);
    assert_eq!(
        host.service
            .questions()
            .item_addresses_held()
            .expect("reads"),
        0
    );
}

/// What the receipt journal on disk holds of one receipt's two digests, read through a connection of
/// its own: the payload's and the subject's.
fn digests_on_disk(store: &std::path::Path, action_id: ActionId) -> (Vec<u8>, Option<Vec<u8>>) {
    rusqlite::Connection::open_with_flags(
        store,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .expect("opens the store")
    .query_row(
        "SELECT payload_digest, subject_digest FROM receipts WHERE action_id = ?1",
        [action_id.get().as_bytes().as_slice()],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
    .expect("the receipt is on disk")
}

/// The address of a link item is in no byte of the receipt journal, and both digests of its receipt
/// cover the request with its address emptied, as the envelope that is kept does: they are the
/// digests of the redacted request and not those of the whole one, and the same action repeated
/// with another address is that action again, answered with the first item.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_link_items_address_is_in_no_byte_or_digest_of_its_receipt() {
    let host = host().await;
    bound_to_the_session(&host);
    let mut client = cli(&host).await;
    let caller = actor(&format!("local:{}", kr_ipc::paths::current_uid()));
    let request = Sourced::Item.request(
        &client,
        &host,
        &identity(&host, "in-the-journal"),
        ParamsValue::empty(),
    );
    let action_id = request.action_id;
    let params: kr_protocol::question::ItemCreateParams =
        request.params.to_typed().expect("decodes");
    let redacted = MutationRequest {
        params: ParamsValue::from_typed(&params.redacted()).expect("encodes"),
        ..request.clone()
    };
    let another = MutationRequest {
        params: ParamsValue::from_typed(&kr_protocol::question::ItemCreateParams {
            item: kr_protocol::question::ItemInput::Link {
                address: "https://example.org/another-address".to_owned(),
            },
            ..params
        })
        .expect("encodes"),
        ..request.clone()
    };

    let kept = Sourced::Item.kept(&request);
    let first = send_mutation(&mut client, request.clone()).await;
    assert!(
        matches!(first, Outcome::Ok(_)),
        "the link program's item is raised"
    );

    // What the journal keeps: the redacted envelope, and the digests of the redacted request.
    assert_eq!(
        host.service
            .runtime()
            .session()
            .journal_mut()
            .expect("a journal")
            .read_intent(&caller, action_id)
            .expect("readable"),
        Some(kept),
        "the envelope kept of the request holds no address"
    );
    let (payload, subject) = digests_on_disk(&host.journal_path, action_id);
    let whole = kr_protocol::digest::mutation_digest(&request, &caller).expect("a digest");
    let emptied = kr_protocol::digest::mutation_digest(&redacted, &caller).expect("a digest");
    assert_ne!(whole, emptied, "the address is part of the whole request");
    assert_eq!(
        payload,
        emptied.as_bytes().to_vec(),
        "the payload digest covers the request with its address emptied"
    );
    assert_eq!(
        subject,
        Some(
            kr_protocol::action::subject_digest(&redacted)
                .expect("a digest")
                .as_bytes()
                .to_vec()
        ),
        "the subject digest covers the request with its address emptied"
    );

    // No byte of the journal or its write-ahead companions holds the address, or the host in it.
    for suffix in ["", "-wal", "-shm"] {
        let Ok(bytes) = std::fs::read(format!("{}{suffix}", host.journal_path.display())) else {
            continue;
        };
        assert!(
            !bytes
                .windows(b"example.com".len())
                .any(|window| window == b"example.com"),
            "the address is on disk (in the file with suffix {suffix:?})"
        );
    }

    // The same action with another address digests as the same request, so it is answered from the
    // receipt and not refused as an identifier that was reused for another payload.
    let repeated = send_mutation(&mut client, another).await;
    assert!(
        matches!(repeated, Outcome::Ok(_)),
        "the action repeated with another address is answered with the first item"
    );
}

/// A request of `method` that carries no parameters.
fn malformed_request(client: &Client<impl Codec>, host: &Host, method: Method) -> MutationRequest {
    MutationRequest {
        method: method.into(),
        params: ParamsValue::empty(),
        ..close_mutation(
            client,
            host,
            DEFAULT_MUTATION_TTL.get(),
            ParamsValue::empty(),
        )
    }
}

/// A question or an alert whose parameters do not parse is refused in validation, after its
/// receipt is written, as it was before a request was told apart by its identity. Where an
/// uncertain request of its method stands, no identity can be read from it, and it is held back by
/// that request as it always was.
///
/// KR-REQ-23.24, for `question.create` and `alert.create`, in the part that follows the first
/// refusal only: with an uncertain request standing, a request whose identity cannot be read is
/// refused naming it. Not shown here: a quote that is admitted, the retained receipt of a duplicate,
/// or the check of current authority.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_malformed_question_or_alert_is_refused_and_leaves_a_rejected_receipt() {
    for kind in [Sourced::Question, Sourced::Alert] {
        let host = host().await;
        let mut client = cli(&host).await;
        let caller = actor(&format!("local:{}", kr_ipc::paths::current_uid()));
        let request = malformed_request(&client, &host, kind.method());
        let action_id = request.action_id;
        let Outcome::Error(error) = send_mutation(&mut client, request).await else {
            panic!("{kind:?} with no parameters is refused");
        };
        assert_eq!(error.code, ErrorCode::InvalidArgument, "{kind:?}");
        assert_eq!(
            receipt_read_for(&mut client, action_id).await.state,
            ReceiptState::Rejected,
            "{kind:?}: the refusal is recorded"
        );

        let lost = MutationRequest {
            action_id: action(88),
            ..kind.request(
                &client,
                &host,
                &identity(&host, "first"),
                ParamsValue::empty(),
            )
        };
        kind.lost(&host, &caller, &lost, kr_ipc::now_ms());
        let held = malformed_request(&client, &host, kind.method());
        assert_refused_naming(
            send_mutation(&mut client, held).await,
            action(88),
            &format!("{kind:?}: with an uncertain request standing"),
        );
    }
}

/// An uncertain outcome to put into the journal: the request, the envelope kept of it, and the clock
/// reading its outcome is recorded at.
struct Lost<'a> {
    mutation: &'a MutationRequest,
    kept: Vec<u8>,
    recorded_at: TimestampMs,
}

/// Puts two uncertain outcomes of `actor_id` into the journal that were admitted in one order and
/// recorded in the other: `admitted_first` is admitted first and its outcome is recorded last.
fn outcomes_recorded_against_their_admission(
    host: &Host,
    actor_id: &ActorId,
    admitted_first: &Lost<'_>,
    admitted_second: &Lost<'_>,
) {
    let mut session = host.service.runtime().session();
    let journal = session.journal_mut().expect("a journal");
    for lost in [admitted_first, admitted_second] {
        let mut intent = fresh(0, 50, 50);
        intent.actor_id = actor_id.clone();
        intent.action_id = lost.mutation.action_id;
        intent.subject_digest =
            kr_protocol::action::subject_digest(lost.mutation).expect("a subject digest");
        intent.method = lost.mutation.method.clone();
        intent.intent = lost.kept.clone();
        journal.accept(&intent).expect("the intent");
        journal
            .mark_dispatching(actor_id.clone(), lost.mutation.action_id, lost.recorded_at)
            .expect("a marker");
    }
    for lost in [admitted_second, admitted_first] {
        journal
            .settle(
                actor_id.clone(),
                lost.mutation.action_id,
                ReceiptState::Unknown,
                None,
                None,
                lost.recorded_at,
            )
            .expect("an uncertain outcome");
    }
}

/// The clock readings the outcomes of the two cases below are recorded at: the one recorded first
/// and the one recorded last, as milliseconds after the case began.
const CLOCK_READINGS: [(&str, u64, u64); 2] = [
    ("at one millisecond", 0, 0),
    ("on a clock that moved back", 5, 0),
];

/// KR-REQ-23.24: of several uncertain outcomes of one subject, a request has to show the one recorded
/// last. The clock does not say which that is (two outcomes can be recorded in one millisecond, and
/// the wall clock can step back), neither does the order the actions were admitted in or the order of
/// their identifiers: the order the journal recorded the outcomes in does.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_request_has_to_show_the_uncertain_outcome_recorded_last() {
    for (clock, older_at, newer_at) in CLOCK_READINGS {
        let host = host().await;
        let mut client = cli(&host).await;
        let caller = actor(&format!("local:{}", kr_ipc::paths::current_uid()));
        let begun = kr_ipc::now_ms().get();
        let close = close_mutation(
            &client,
            &host,
            DEFAULT_MUTATION_TTL.get(),
            ParamsValue::empty(),
        );
        // Admitted first, recorded last, and the lower identifier; and the other way round.
        let newer = MutationRequest {
            action_id: action(0x20),
            ..close.clone()
        };
        let older = MutationRequest {
            action_id: action(0x80),
            ..close.clone()
        };
        outcomes_recorded_against_their_admission(
            &host,
            &caller,
            &Lost {
                mutation: &newer,
                kept: vec![0xa0],
                recorded_at: TimestampMs::new(begun + newer_at),
            },
            &Lost {
                mutation: &older,
                kept: vec![0xa0],
                recorded_at: TimestampMs::new(begun + older_at),
            },
        );

        let unquoted = MutationRequest {
            action_id: ActionId::new(kr_ipc::new_uuid()),
            ..close.clone()
        };
        assert_refused_naming(
            send_mutation(&mut client, unquoted).await,
            action(0x20),
            &format!("{clock}: a request that shows nothing"),
        );

        let shown = revision_shown_for(&mut client, action(0x80)).await;
        let quoting_older = MutationRequest {
            action_id: ActionId::new(kr_ipc::new_uuid()),
            expected: superseding(action(0x80), shown),
            ..close.clone()
        };
        assert_refused_naming(
            send_mutation(&mut client, quoting_older).await,
            action(0x20),
            &format!("{clock}: a request that shows the outcome recorded first"),
        );

        let shown = revision_shown_for(&mut client, action(0x20)).await;
        let quoting_newer = MutationRequest {
            action_id: ActionId::new(kr_ipc::new_uuid()),
            expected: superseding(action(0x20), shown),
            ..close
        };
        let admitted = send_mutation(&mut client, quoting_newer).await;
        assert!(
            matches!(admitted, Outcome::Ok(_)),
            "{clock}: a request that shows the outcome recorded last is admitted: {admitted:?}"
        );
    }
}

/// KR-REQ-23.24: the same for the outcomes an answer has to show, which are told apart by their
/// question: of several uncertain answers to one question, an answer has to show the one recorded
/// last, whatever the clock and the identifiers say.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_answer_has_to_show_the_uncertain_answer_recorded_last() {
    for (clock, older_at, newer_at) in CLOCK_READINGS {
        let host = host().await;
        let mut client = cli(&host).await;
        let caller = actor(&format!("local:{}", kr_ipc::paths::current_uid()));
        let begun = kr_ipc::now_ms().get();
        let question = asked(&host, "first");
        let newer = MutationRequest {
            action_id: action(0x21),
            ..answering(&client, &host, &question, ParamsValue::empty())
        };
        let older = MutationRequest {
            action_id: action(0x81),
            ..answering(&client, &host, &question, ParamsValue::empty())
        };
        outcomes_recorded_against_their_admission(
            &host,
            &caller,
            &Lost {
                mutation: &newer,
                kept: kr_cbor::to_canonical_vec(&newer).expect("encodes"),
                recorded_at: TimestampMs::new(begun + newer_at),
            },
            &Lost {
                mutation: &older,
                kept: kr_cbor::to_canonical_vec(&older).expect("encodes"),
                recorded_at: TimestampMs::new(begun + older_at),
            },
        );

        let unquoted = answering(&client, &host, &question, ParamsValue::empty());
        assert_refused_naming(
            send_mutation(&mut client, unquoted).await,
            action(0x21),
            &format!("{clock}: an answer that shows nothing"),
        );

        let shown = revision_shown_for(&mut client, action(0x81)).await;
        let quoting_older = answering(&client, &host, &question, superseding(action(0x81), shown));
        assert_refused_naming(
            send_mutation(&mut client, quoting_older).await,
            action(0x21),
            &format!("{clock}: an answer that shows the outcome recorded first"),
        );

        let shown = revision_shown_for(&mut client, action(0x21)).await;
        let quoting_newer = answering(&client, &host, &question, superseding(action(0x21), shown));
        let taken = resolved(send_mutation(&mut client, quoting_newer).await);
        assert_eq!(taken.question_id, question.question_id, "{clock}");
        assert_eq!(
            taken.state,
            kr_protocol::question::QuestionState::Answered,
            "{clock}"
        );
    }
}

/// The uncertain outcomes of a case in the order they were admitted in, each with whether the journal
/// still holds its events.
type Outcomes = &'static [(u8, bool)];

/// KR-REQ-23.24: an uncertain outcome that has no event in the journal's record, as the receipts of
/// a journal an earlier build wrote have none, comes after every outcome that has one, and such
/// outcomes come in the order they were admitted in. An identifier or a clock reading says nothing
/// of either.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_uncertain_outcome_with_no_recorded_event_comes_after_the_outcomes_that_have_one() {
    // The outcomes, and the one a request has to show.
    let cases: [(&str, Outcomes, u8); 2] = [
        (
            "an outcome with events comes first",
            &[(0x50, true), (0x90, false), (0x30, false)],
            0x50,
        ),
        (
            "outcomes with none come in the order they were admitted in",
            &[(0x90, false), (0x30, false)],
            0x30,
        ),
    ];
    for (what, outcomes, newest) in cases {
        let host = host().await;
        let mut client = cli(&host).await;
        let caller = actor(&format!("local:{}", kr_ipc::paths::current_uid()));
        let close = close_mutation(
            &client,
            &host,
            DEFAULT_MUTATION_TTL.get(),
            ParamsValue::empty(),
        );
        let recorded_at = kr_ipc::now_ms();
        for (byte, _) in outcomes {
            let lost = MutationRequest {
                action_id: action(*byte),
                ..close.clone()
            };
            an_uncertain_outcome_kept_as_at(
                &host,
                &caller,
                lost.action_id,
                &lost,
                vec![0xa0],
                recorded_at,
            );
        }
        let database = rusqlite::Connection::open(&host.journal_path).expect("the same database");
        for (byte, has_events) in outcomes {
            if !has_events {
                database
                    .execute(
                        "DELETE FROM receipt_events WHERE action_id = ?1",
                        [action(*byte).get().as_bytes().as_slice()],
                    )
                    .expect("the receipt reads as one an earlier build wrote");
            }
        }

        let unquoted = MutationRequest {
            action_id: ActionId::new(kr_ipc::new_uuid()),
            ..close
        };
        assert_refused_naming(
            send_mutation(&mut client, unquoted).await,
            action(newest),
            what,
        );
    }
}

/// KR-REQ-23.24: a workflow's close cannot supersede an uncertain outcome. No person is shown the
/// earlier result through that ingress, so the revision it quotes shows nothing, whatever it is.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_workflow_close_cannot_supersede_an_uncertain_outcome() {
    let host = host().await;
    let run = kr_protocol::ids::WorkflowRunId::new(Uuid::from_bytes([0x21; 16]));
    host.service.started_for_workflow(run);
    let mut authority = controller_client(&host).await;
    let first = close_mutation(
        &authority,
        &host,
        DEFAULT_MUTATION_TTL.get(),
        ParamsValue::empty(),
    );
    let revision = an_uncertain_outcome_for(&host, &actor("workflow:grant"), action(52), &first);

    let quoting = MutationRequest {
        action_id: ActionId::new(kr_ipc::new_uuid()),
        expected: superseding(action(52), revision),
        ..first
    };
    assert_eq!(
        refused_with(
            answer_to(
                &mut authority,
                workflow_close(
                    &quoting,
                    kr_protocol::actor::ActorIngress::Workflow,
                    Some(run),
                    None
                )
            )
            .await
        ),
        ErrorCode::DraftConflict,
        "a workflow's close that quotes the right revision of an uncertain outcome"
    );
    assert!(
        host.service.runtime().session().closure().is_none(),
        "the refused close closed nothing"
    );
}

/// A paired device as the daemon verified it.
fn a_paired_device(name: &str) -> kr_protocol::actor::ActorEnvelope {
    kr_protocol::actor::ActorEnvelope {
        actor_id: actor(name),
        ingress: kr_protocol::actor::ActorIngress::PairedDevice,
        device_id: Nullable::some(kr_protocol::ids::DeviceId::new(Uuid::from_bytes([9; 16]))),
        grant_id: Nullable::some(kr_protocol::ids::GrantId::new(Uuid::from_bytes([8; 16]))),
        grant_revision: Nullable::some(kr_protocol::ids::AuthorityRevision::new(1)),
        controller_generation: ControllerGeneration::new(1),
        connection_id: kr_protocol::ids::ConnectionId::new(Uuid::from_bytes([8; 16])),
    }
}

/// A close as the daemon forwards it for the paired device `name`.
fn a_paired_close(mutation: &MutationRequest, name: &str) -> ControlFrame {
    ControlFrame::Forwarded(Box::new(kr_protocol::local::ForwardedMutation {
        mutation: mutation.clone(),
        actor: a_paired_device(name),
        grant_rights: [kr_protocol::rights::ActionRight::SessionClose]
            .into_iter()
            .collect(),
        accepted_deadline_boot_ms: U64::new(kr_ipc::clock::boot_elapsed_ms() + 120_000),
        history: None,
        screen_basis: None,
        workflow_run_id: None,
        lease: None,
        items_readable: false,
        file_items_readable: false,
    }))
}

/// A read of `action_id`'s receipt as the daemon forwards it for the paired device `name`.
fn a_paired_read(name: &str, action_id: ActionId) -> ControlFrame {
    ControlFrame::ForwardedRead(Box::new(kr_protocol::local::ForwardedRequest {
        request: Request {
            request_id: RequestId::new(5),
            method: Method::ActionRead.into(),
            method_version: MethodVersion::V1,
            params: ParamsValue::from_typed(&kr_protocol::receipt::ActionReadParams {
                action_id,
                session_id: None,
            })
            .expect("encodes"),
        },
        actor: a_paired_device(name),
        authority_deadline_boot_ms: Nullable::null(),
        history: None,
        items_readable: false,
        file_items_readable: false,
    }))
}

/// Reads `count` receipts of the local owner, each of an action of its own and settled, the ones
/// from `first` on, over its connection.
async fn reads_receipts_of_its_own(
    host: &Host,
    client: &mut LocalClient,
    first: usize,
    count: usize,
) {
    let owner = actor(&format!("local:{}", kr_ipc::paths::current_uid()));
    let mut ids = Vec::with_capacity(count);
    {
        let mut session = host.service.runtime().session();
        let journal = session.journal_mut().expect("a journal");
        for index in first..first + count {
            let mut bytes = [0xee_u8; 16];
            bytes[..8].copy_from_slice(&(index as u64).to_be_bytes());
            let mut intent = fresh(0, 7, 7);
            intent.actor_id = owner.clone();
            intent.action_id = ActionId::new(Uuid::from_bytes(bytes));
            intent.payload_digest =
                Digest256::from_bytes([u8::try_from(index % 251).unwrap_or(0); 32]);
            journal.accept(&intent).expect("an intent of the owner");
            journal
                .reject(
                    owner.clone(),
                    intent.action_id,
                    RejectionReason::StalePreconditions,
                    None,
                    kr_ipc::now_ms(),
                )
                .expect("a settled action");
            ids.push(intent.action_id);
        }
    }
    for action_id in ids {
        let read = send_request(
            client,
            Request {
                request_id: RequestId::new(6),
                method: Method::ActionRead.into(),
                method_version: MethodVersion::V1,
                params: ParamsValue::from_typed(&kr_protocol::receipt::ActionReadParams {
                    action_id,
                    session_id: None,
                })
                .expect("encodes"),
            },
        )
        .await;
        assert!(matches!(read, Outcome::Ok(_)), "{read:?}");
    }
}

/// KR-REQ-23.24: an actor that reads a great many receipts gives up its own earliest before the
/// revision another actor, who holds fewer, was shown.
///
/// A paired device is shown the uncertain outcome of its own action, and the local owner then reads
/// more receipts than the worker remembers having shown. The device's request that supersedes the
/// outcome is admitted all the same, and the owner's own earliest read is the one that was let go.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_actor_that_reads_a_great_many_receipts_gives_up_its_own_before_what_another_was_shown()
{
    let host = host().await;
    let mut client = cli(&host).await;
    let mut daemon = controller_client(&host).await;
    let owner = actor(&format!("local:{}", kr_ipc::paths::current_uid()));
    let first = close_mutation(
        &client,
        &host,
        DEFAULT_MUTATION_TTL.get(),
        ParamsValue::empty(),
    );
    let owners = an_uncertain_outcome_for(&host, &owner, action(54), &first);
    let devices = an_uncertain_outcome_for(&host, &actor("device:phone"), action(53), &first);

    // The owner reads its own uncertain outcome first, so that its entry is the oldest.
    let read = send_request(
        &mut client,
        Request {
            request_id: RequestId::new(4),
            method: Method::ActionRead.into(),
            method_version: MethodVersion::V1,
            params: ParamsValue::from_typed(&kr_protocol::receipt::ActionReadParams {
                action_id: action(54),
                session_id: None,
            })
            .expect("encodes"),
        },
    )
    .await;
    assert!(matches!(read, Outcome::Ok(_)), "{read:?}");
    let read = answer_to(&mut daemon, a_paired_read("device:phone", action(53))).await;
    let ControlFrame::Response(read) = read else {
        panic!("the device's read is answered");
    };
    assert!(matches!(read.outcome, Outcome::Ok(_)), "{:?}", read.outcome);

    reads_receipts_of_its_own(&host, &mut client, 0, 1_100).await;

    // The owner's earliest read went for room, so quoting it shows nothing.
    let quoting = MutationRequest {
        action_id: ActionId::new(kr_ipc::new_uuid()),
        expected: superseding(action(54), owners),
        ..first.clone()
    };
    let Outcome::Error(error) = send_mutation(&mut client, quoting).await else {
        panic!("the owner's earliest read was let go for room");
    };
    assert_eq!(error.code, ErrorCode::DraftConflict);

    // The device's was not, because the owner's reads made room with the owner's entries.
    let superseding_close = MutationRequest {
        action_id: ActionId::new(kr_ipc::new_uuid()),
        expected: superseding(action(53), devices),
        ..first
    };
    let ControlFrame::Response(admitted) = answer_to(
        &mut daemon,
        a_paired_close(&superseding_close, "device:phone"),
    )
    .await
    else {
        panic!("the device's close is answered");
    };
    assert!(
        matches!(admitted.outcome, Outcome::Ok(_)),
        "the device was shown the revision, and what another actor read since does not undo it: {:?}",
        admitted.outcome
    );
}

/// KR-REQ-23.24: a receipt read again stays among those the worker remembers having shown.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_receipt_read_again_is_remembered_longer_than_the_receipts_read_after_it() {
    let host = host().await;
    let mut client = cli(&host).await;
    let owner = actor(&format!("local:{}", kr_ipc::paths::current_uid()));
    let first = close_mutation(
        &client,
        &host,
        DEFAULT_MUTATION_TTL.get(),
        ParamsValue::empty(),
    );
    let revision = an_uncertain_outcome_for(&host, &owner, action(55), &first);
    let read_it = |request_id| Request {
        request_id: RequestId::new(request_id),
        method: Method::ActionRead.into(),
        method_version: MethodVersion::V1,
        params: ParamsValue::from_typed(&kr_protocol::receipt::ActionReadParams {
            action_id: action(55),
            session_id: None,
        })
        .expect("encodes"),
    };

    assert!(matches!(
        send_request(&mut client, read_it(4)).await,
        Outcome::Ok(_)
    ));
    reads_receipts_of_its_own(&host, &mut client, 0, 600).await;
    assert!(matches!(
        send_request(&mut client, read_it(5)).await,
        Outcome::Ok(_)
    ));
    reads_receipts_of_its_own(&host, &mut client, 600, 600).await;

    let quoting = MutationRequest {
        action_id: ActionId::new(kr_ipc::new_uuid()),
        expected: superseding(action(55), revision),
        ..first
    };
    let admitted = send_mutation(&mut client, quoting).await;
    assert!(
        matches!(admitted, Outcome::Ok(_)),
        "the read after the first flood is the one that counts: {admitted:?}"
    );
}

// ---------------------------------------------------------------------------------------------
// KR-REQ-02.08, 23.23: what a caller may assert
// ---------------------------------------------------------------------------------------------

/// KR-REQ-02.08: the host authorises against current state, and nothing a caller puts in an
/// envelope creates permission.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_host_authorises_against_current_state_and_a_relayed_envelope_grants_nothing() {
    let host = host().await;
    let mut client = cli(&host).await;

    // A command-line caller that claims to be forwarding somebody else's verified envelope. Only
    // the control daemon forwards, and this connection said it was a command line.
    let forwarded = ControlFrame::Forwarded(Box::new(kr_protocol::local::ForwardedMutation {
        mutation: close_mutation(
            &client,
            &host,
            DEFAULT_MUTATION_TTL.get(),
            ParamsValue::empty(),
        ),
        grant_rights: [kr_protocol::rights::ActionRight::SessionClose]
            .into_iter()
            .collect(),
        actor: kr_protocol::actor::ActorEnvelope {
            actor_id: actor("device:somebody-elses-phone"),
            ingress: kr_protocol::actor::ActorIngress::PairedDevice,
            device_id: Nullable::some(kr_protocol::ids::DeviceId::new(Uuid::from_bytes([9; 16]))),
            grant_id: Nullable::some(kr_protocol::ids::GrantId::new(Uuid::from_bytes([8; 16]))),
            grant_revision: Nullable::some(kr_protocol::ids::AuthorityRevision::new(99)),
            controller_generation: ControllerGeneration::new(1),
            connection_id: kr_protocol::ids::ConnectionId::new(Uuid::from_bytes([7; 16])),
        },
        accepted_deadline_boot_ms: U64::new(u64::MAX),
        history: None,
        screen_basis: None,
        workflow_run_id: None,
        lease: None,
        items_readable: false,
        file_items_readable: false,
    }));
    client.send(&forwarded).await.expect("writes the frame");
    let answer = loop {
        match client.recv().await.expect("the worker answers") {
            ControlFrame::Response(response) => break response.outcome,
            ControlFrame::Notification(_) | ControlFrame::Event(_) => {}
            other => panic!("the worker answered {other:?}"),
        }
    };
    let Outcome::Error(error) = answer else {
        panic!("a caller cannot forward an envelope it constructed for itself");
    };
    assert_eq!(error.code, ErrorCode::PermissionDenied);
    assert_eq!(host.service.runtime().state().as_str(), "live");

    // A grant identifier from a local caller is a claim the worker cannot check, so it is refused
    // rather than read as authority.
    let claimed = MutationRequest {
        grant_id: Nullable::some(kr_protocol::ids::GrantId::new(Uuid::from_bytes([8; 16]))),
        ..close_mutation(
            &client,
            &host,
            DEFAULT_MUTATION_TTL.get(),
            ParamsValue::empty(),
        )
    };
    let Outcome::Error(error) = send_mutation(&mut client, claimed).await else {
        panic!("a local caller acts under its authenticated identity, not a grant it names");
    };
    assert_eq!(error.code, ErrorCode::InvalidArgument);
    assert_eq!(host.service.runtime().state().as_str(), "live");
}

/// KR-REQ-23.23: request and notification shapes, and an upstream identifier that never becomes a
/// KalaReach identifier.
#[test]
fn an_upstream_identifier_never_becomes_a_kalareach_identifier() {
    // Every KalaReach durable identity is sixteen bytes on the wire, so an opaque upstream string
    // cannot be one of them whatever a connector does with it.
    let upstream = "upstream-opaque-request-id";
    let decoded: std::result::Result<ActionId, _> = kr_cbor::from_canonical_slice(
        &kr_cbor::encode(&kr_cbor::CanonicalValue::text(upstream)),
        &kr_cbor::Limits::DEFAULT,
    );
    assert!(
        decoded.is_err(),
        "an upstream identifier cannot be decoded as an action identifier"
    );
    let decoded: std::result::Result<SessionId, _> = kr_cbor::from_canonical_slice(
        &kr_cbor::encode(&kr_cbor::CanonicalValue::text(upstream)),
        &kr_cbor::Limits::DEFAULT,
    );
    assert!(decoded.is_err());

    // An upstream identifier that happens to look like a UUID is still not one of ours. What makes
    // a KalaReach action identity is that the host or its client generated it for this action; an
    // upstream value is never adopted as one.
    let upstream_uuid = "e52e8d1a-6818-4be7-b4b8-f93a8b1c0c6d";
    let mut namespaced = kr_cbor::CanonicalMap::new();
    namespaced
        .insert(
            "approval_request_id".to_owned(),
            kr_cbor::CanonicalValue::text(upstream_uuid),
        )
        .expect("one key");
    let adopted: std::result::Result<ActionId, _> = kr_cbor::from_canonical_slice(
        &kr_cbor::encode(&kr_cbor::CanonicalValue::text(upstream_uuid)),
        &kr_cbor::Limits::DEFAULT,
    );
    assert!(
        adopted.is_err(),
        "an upstream identifier in uuid form is text on the wire, and an action identity is \
         sixteen bytes; the two cannot be the same value"
    );

    // In this synthetic digest input, whatever a request carries in its preconditions is covered by
    // the mutation digest, even a key the worker refuses at admission, as it refuses this one. None
    // of it is an identity of ours.
    let mut expected = kr_cbor::CanonicalMap::new();
    expected
        .insert(
            "approval_request_id".to_owned(),
            kr_cbor::CanonicalValue::text(upstream),
        )
        .expect("one key");
    let mutation = MutationRequest {
        request_id: RequestId::new(41),
        method: Method::AgentApprovalRespond.into(),
        method_version: MethodVersion::V1,
        action_id: action(1),
        grant_id: Nullable::some(kr_protocol::ids::GrantId::new(Uuid::from_bytes([2; 16]))),
        target: ActionTarget {
            environment_id: kr_protocol::ids::EnvironmentId::new(Uuid::from_bytes([3; 16])),
            session_id: Nullable::some(SessionId::new(Uuid::from_bytes([4; 16]))),
            session_epoch: Nullable::some(SessionEpoch::V1),
            application_instance_id: Nullable::null(),
            agent_binding_revision: Nullable::null(),
        },
        expected: ParamsValue::new(kr_cbor::CanonicalValue::Map(expected)),
        action_window_id: ActionWindowId::new("host-issued-window-id".to_owned())
            .expect("a window name"),
        requested_ttl_ms: DEFAULT_MUTATION_TTL,
        params: ParamsValue::empty(),
    };
    let caller = actor("device:phone");
    let digest = kr_protocol::digest::mutation_digest(&mutation, &caller).expect("a digest");

    // The correlator is not the identity. A retry on another connection carries another
    // `request_id` and the same digest, so the durable identity is the action alone.
    let retried = MutationRequest {
        request_id: RequestId::new(42),
        ..mutation.clone()
    };
    assert_eq!(
        digest,
        kr_protocol::digest::mutation_digest(&retried, &caller).expect("a digest"),
        "request_id correlates a response and is not part of the action's identity"
    );

    // Changing the upstream text changes the digest, because the digest covers the preconditions as
    // they were sent.
    let mut other = kr_cbor::CanonicalMap::new();
    other
        .insert(
            "approval_request_id".to_owned(),
            kr_cbor::CanonicalValue::text("a-different-upstream-id"),
        )
        .expect("one key");
    let changed = MutationRequest {
        expected: ParamsValue::new(kr_cbor::CanonicalValue::Map(other)),
        ..mutation
    };
    assert_ne!(
        digest,
        kr_protocol::digest::mutation_digest(&changed, &caller).expect("a digest")
    );

    // A notification carries a stream, a sequence, an event type and a payload, and no action of
    // any kind: a notification is not something a caller correlates or retries.
    let mut shape = kr_cbor::CanonicalMap::new();
    for (key, value) in [
        ("stream_id", kr_cbor::CanonicalValue::text("session.output")),
        ("event_type", kr_cbor::CanonicalValue::text("output")),
    ] {
        shape.insert(key.to_owned(), value).expect("one key");
    }
    shape
        .insert(
            "sequence".to_owned(),
            kr_cbor::CanonicalValue::integer(7).expect("a sequence"),
        )
        .expect("one key");
    shape
        .insert(
            "payload".to_owned(),
            kr_cbor::CanonicalValue::Map(kr_cbor::CanonicalMap::new()),
        )
        .expect("one key");
    let decoded: kr_protocol::envelope::Notification = kr_cbor::from_canonical_slice(
        &kr_cbor::encode(&kr_cbor::CanonicalValue::Map(shape)),
        &kr_cbor::Limits::DEFAULT,
    )
    .expect("a notification is a stream, a sequence, an event type and a payload");
    assert_eq!(decoded.sequence.get(), 7);
    assert_eq!(decoded.stream_id.as_str(), "session.output");
}

// ---------------------------------------------------------------------------------------------
// Revalidation in the serial dispatch path
// ---------------------------------------------------------------------------------------------

/// A worker states the clock floor it maps, by the floor's identity, in its answer to every hello,
/// so a control daemon can tell whether it decides UTC deadlines from the daemon's own floor. A
/// worker that maps none states no floor, whatever else it states about itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_worker_states_the_clock_floor_it_maps_in_its_hello() {
    let identity = std::sync::Mutex::new(None);
    let mut floored = host_with(
        |_| {},
        |environment| {
            let boot = kr_ipc::identity::boot_identity().expect("a boot identity");
            let floor = kr_ipc::floor::SharedFloor::create(
                &environment.utc_floor_file(),
                environment.environment_id(),
                kr_ipc::identity::boot_epoch(&boot).expect("a boot epoch"),
                0,
            )
            .expect("the environment's floor");
            *identity.lock().expect("not poisoned") = floor.identity();
            kr_worker::action::time::TimeSources::system().with_floor(Arc::new(floor))
        },
    )
    .await;
    let identity = identity
        .into_inner()
        .expect("not poisoned")
        .expect("a mapped floor has an identity");
    let client = cli(&floored).await;
    assert_eq!(
        kr_protocol::local::stated_utc_floor(&client.acknowledgement().capabilities),
        Some(*identity.as_bytes())
    );

    // The control: a worker that maps no floor states none.
    let mut unfloored = host().await;
    floored.shutdown.also_stop(&mut unfloored.shutdown);
    let client = cli(&unfloored).await;
    let stated = &client.acknowledgement().capabilities;
    assert!(
        stated.iter().all(|capability| !capability
            .as_str()
            .starts_with(kr_protocol::local::UTC_FLOOR_PREFIX)),
        "a worker that maps no floor states none: {stated:?}"
    );
}

/// KR-REQ-09.09: authority, expiry, identity, binding and preconditions are all rechecked in the
/// serial dispatch path, and a refusal commits a rejection rather than an effect.
/// KR-REQ-06.02: a mutation naming any session epoch but the current one, 1, is refused as stale.
/// KR-REQ-02.08, the part that is about current state: the worker decides again at dispatch, from
/// what it holds then. A lifetime that is spent and a precondition that is not met each refuse the
/// action, and the precondition's refusal leaves a `rejected` receipt.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_serial_path_rechecks_authority_expiry_identity_binding_and_preconditions() {
    let host = host().await;

    // Authority: a controller connection fenced by a later one of the same generation.
    let mut fenced = controller_client(&host).await;
    let _current = controller_client(&host).await;
    let stale = close_mutation(
        &fenced,
        &host,
        DEFAULT_MUTATION_TTL.get(),
        ParamsValue::empty(),
    );
    let Outcome::Error(error) = send_mutation(&mut fenced, stale).await else {
        panic!("a fenced controller cannot dispatch");
    };
    assert_eq!(error.code, ErrorCode::PermissionDenied);

    let mut client = cli(&host).await;

    // Expiry: a lifetime of zero is spent by the time the barrier is taken.
    let spent = close_mutation(&client, &host, 0, ParamsValue::empty());
    let Outcome::Error(error) = send_mutation(&mut client, spent).await else {
        panic!("an action with no lifetime left is not dispatched");
    };
    assert_eq!(error.code, ErrorCode::PermissionDenied);

    // Session identity: another session's identifier is stale rather than served.
    let other = MutationRequest {
        target: ActionTarget {
            session_id: Nullable::some(SessionId::new(Uuid::from_bytes([9; 16]))),
            ..target(&host)
        },
        params: ParamsValue::from_typed(&kr_protocol::session::SessionCloseParams {
            session_id: SessionId::new(Uuid::from_bytes([9; 16])),
        })
        .expect("encodes"),
        ..close_mutation(
            &client,
            &host,
            DEFAULT_MUTATION_TTL.get(),
            ParamsValue::empty(),
        )
    };
    let Outcome::Error(error) = send_mutation(&mut client, other).await else {
        panic!("a worker serves one session");
    };
    assert_eq!(error.code, ErrorCode::StaleSession);

    // Session epoch: an epoch that is not the current one is stale.
    let stale_epoch = MutationRequest {
        target: ActionTarget {
            session_epoch: Nullable::some(kr_protocol::ids::SessionEpoch::new(9)),
            ..target(&host)
        },
        ..close_mutation(
            &client,
            &host,
            DEFAULT_MUTATION_TTL.get(),
            ParamsValue::empty(),
        )
    };
    let Outcome::Error(error) = send_mutation(&mut client, stale_epoch).await else {
        panic!("a stale epoch is refused");
    };
    assert_eq!(error.code, ErrorCode::StaleSession);

    // Agent binding: this endpoint serves the session itself, so naming an application instance
    // and its binding revision is a request it cannot serve rather than a field it ignores.
    let bound = MutationRequest {
        target: ActionTarget {
            application_instance_id: Nullable::some(kr_protocol::ids::ApplicationInstanceId::new(
                Uuid::from_bytes([5; 16]),
            )),
            agent_binding_revision: Nullable::some(kr_protocol::ids::AgentBindingRevision::new(2)),
            ..target(&host)
        },
        ..close_mutation(
            &client,
            &host,
            DEFAULT_MUTATION_TTL.get(),
            ParamsValue::empty(),
        )
    };
    let Outcome::Error(error) = send_mutation(&mut client, bound).await else {
        panic!("an application instance is not something this endpoint acts for");
    };
    assert_eq!(error.code, ErrorCode::InvalidArgument);

    // Preconditions: a subject fact that no longer holds refuses the mutation, and the receipt it
    // leaves behind is a rejection rather than a dispatch.
    let mut expected = kr_cbor::CanonicalMap::new();
    expected
        .insert(
            "session_state".to_owned(),
            kr_cbor::CanonicalValue::text("closed"),
        )
        .expect("one key");
    let precondition = close_mutation(
        &client,
        &host,
        DEFAULT_MUTATION_TTL.get(),
        ParamsValue::new(kr_cbor::CanonicalValue::Map(expected)),
    );
    let named = precondition.action_id;
    let Outcome::Error(error) = send_mutation(&mut client, precondition).await else {
        panic!("a precondition that does not hold refuses the mutation");
    };
    assert_eq!(error.code, ErrorCode::DraftConflict);
    assert_eq!(host.service.runtime().state().as_str(), "live");
    {
        let caller = actor(&format!("local:{}", kr_ipc::paths::current_uid()));
        let mut session = host.service.runtime().session();
        let journal = session.journal_mut().expect("a journal");
        let receipt = journal
            .read(caller, named)
            .expect("reads")
            .expect("the intent was committed before it was revalidated");
        assert_eq!(receipt.state, ReceiptState::Rejected);
        assert_eq!(
            receipt.reason.as_ref(),
            Some(&RejectionReason::StalePreconditions),
            "durable acceptance does not preserve a precondition that has moved"
        );
    }
}

// ---------------------------------------------------------------------------------------------
// Retention, lifetimes and windows, and what an earlier build's journal keeps: each case below
// names its own rows
// ---------------------------------------------------------------------------------------------

/// KR-REQ-09.14: 30-day retention, a two-minute default lifetime, a five-minute cap, and no
/// refreshed deadline on a retry.
#[test]
fn the_retention_the_default_lifetime_and_the_cap_are_what_section_nine_states() {
    assert_eq!(RETENTION_MS, 30 * 24 * 60 * 60 * 1000);
    assert_eq!(DEDUPLICATION_RETENTION.get(), RETENTION_MS);
    assert_eq!(DEFAULT_MUTATION_TTL.get(), 120_000);
    assert_eq!(MAX_MUTATION_TTL.get(), 300_000);

    let mut journal = Journal::in_memory().expect("a journal");
    let first = journal.accept(&submission(1, 1, 1)).expect("an intent");
    let deadline = first
        .receipt
        .accepted_deadline_ms
        .as_ref()
        .map(|stamp| stamp.get());
    assert_eq!(deadline, Some(121_000));

    // The retry arrives a minute later and would derive a later deadline. It receives the one the
    // first admission committed.
    let mut later = submission(1, 1, 1);
    later.now_ms = TimestampMs::new(61_000);
    later.accepted_deadline_ms = Some(TimestampMs::new(61_000 + 120_000));
    let retry = journal.accept(&later).expect("the retry");
    assert!(retry.deduplicated);
    assert_eq!(
        retry
            .receipt
            .accepted_deadline_ms
            .as_ref()
            .map(|stamp| stamp.get()),
        deadline,
        "an exact retry never receives a new deadline"
    );

    // Retention itself: a record inside the period is kept, and one past it goes with its result,
    // its events and its observations. Both of these records are this run's, so the guard that
    // keeps a record whose window could still admit it is stood down by making the record read as
    // an earlier run's, which is what a record thirty days old always is.
    assert_eq!(
        journal
            .prune(TimestampMs::new(RETENTION_MS))
            .expect("prunes"),
        0
    );
    assert_eq!(journal.len().expect("reads"), 1);
}

/// KR-REQ-09.14: retention is kept while a worker runs, not only when it starts, and its schedule
/// advances only when it succeeded.
#[test]
fn a_live_journal_prunes_on_its_own_schedule() {
    let temp = kr_ipc::testing::TempHost::create();
    let path = temp
        .environment()
        .journal_database(SessionId::new(kr_ipc::new_uuid()));
    let mut journal = Journal::open(&path).expect("a journal");
    journal
        .accept(&at(1, 1, 1, TimestampMs::new(1_000)))
        .expect("an intent from an earlier run");
    journal
        .accept(&at(2, 2, 2, TimestampMs::new(2_000)))
        .expect("a second one");
    // Both read as an earlier run's, which is what a record thirty days old always is: the windows
    // that admitted it live in the memory of a host that has restarted since.
    rusqlite::Connection::open(&path)
        .expect("the same database")
        .execute(
            "UPDATE receipts SET created_boot = NULL, created_continuous_ms = NULL",
            [],
        )
        .expect("the records read as an earlier run's");

    // The first prune of a journal's life is due at once, and it forgets both records: each one is
    // past the retention period, and neither belongs to a run whose windows still exist.
    assert_eq!(
        journal
            .prune_if_due(TimestampMs::new(RETENTION_MS + 10_000), true)
            .expect("prunes"),
        2,
        "retention is kept while the worker runs rather than only when it starts"
    );
    assert_eq!(journal.len().expect("reads"), 0);

    // Within the interval nothing runs again, so the cost falls on neither the mutation path nor
    // the store.
    journal
        .accept(&at(3, 3, 3, TimestampMs::new(RETENTION_MS + 11_000)))
        .expect("a third intent");
    assert_eq!(
        journal
            .prune_if_due(TimestampMs::new(RETENTION_MS + 12_000), true)
            .expect("nothing is due"),
        0
    );
    assert_eq!(journal.len().expect("reads"), 1);

    // And a host that cannot prove what its wall clock reads collects nothing at all, whatever
    // the schedule says. Section 9 stops expiry-based collection there, because collecting against
    // an unproved clock is how a rollback deletes something that had not expired.
    assert_eq!(
        journal
            .prune_if_due(TimestampMs::new(RETENTION_MS * 3), false)
            .expect("nothing is collected"),
        0
    );
    assert_eq!(journal.len().expect("reads"), 1);
}

/// KR-REQ-09.15, KR-ACC-027: first admission needs a window bound to this connection, this boot
/// and a continuous deadline at most five minutes away; an expired or unknown window admits
/// nothing, and a replaced window is a new payload rather than a retry.
/// KR-REQ-23.20: a local IPC connection gets its action window from the host, and a window it did
/// not issue to this connection admits nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_first_admission_needs_this_connections_window_and_a_replacement_is_a_new_payload() {
    let host = host().await;
    let mut client = cli(&host).await;
    let window = client.action_window().clone();
    assert!(
        window.valid_for_ms.get() <= MAX_ACTION_WINDOW.get(),
        "a window is at most five minutes"
    );
    assert_eq!(
        window.boot_epoch,
        host.service.boot_epoch(),
        "the window is bound to this host's boot"
    );

    // A window this host never issued admits nothing.
    let invented = MutationRequest {
        action_window_id: ActionWindowId::new("never-issued".to_owned()).expect("a window name"),
        ..close_mutation(
            &client,
            &host,
            DEFAULT_MUTATION_TTL.get(),
            ParamsValue::empty(),
        )
    };
    let Outcome::Error(error) = send_mutation(&mut client, invented).await else {
        panic!("an unknown window cannot first-admit a request");
    };
    assert_eq!(error.code, ErrorCode::PermissionDenied);

    // Another connection's window admits nothing here, even though this host issued it.
    let other = cli(&host).await;
    let borrowed = MutationRequest {
        action_window_id: other.action_window().action_window_id.clone(),
        ..close_mutation(
            &client,
            &host,
            DEFAULT_MUTATION_TTL.get(),
            ParamsValue::empty(),
        )
    };
    let Outcome::Error(error) = send_mutation(&mut client, borrowed).await else {
        panic!("a window belongs to one connection");
    };
    assert_eq!(error.code, ErrorCode::PermissionDenied);
    assert_eq!(host.service.runtime().state().as_str(), "live");

    // Replacing the window changes the payload digest, so the same action identifier under a new
    // window is a different payload rather than an automatic retry.
    let original = close_mutation(
        &client,
        &host,
        DEFAULT_MUTATION_TTL.get(),
        ParamsValue::empty(),
    );
    let caller = actor(&format!("local:{}", kr_ipc::paths::current_uid()));
    let first_digest = kr_protocol::digest::mutation_digest(&original, &caller).expect("a digest");
    let replaced = MutationRequest {
        action_window_id: other.action_window().action_window_id.clone(),
        ..original.clone()
    };
    assert_ne!(
        first_digest,
        kr_protocol::digest::mutation_digest(&replaced, &caller).expect("a digest"),
        "a replaced window changes the payload"
    );

    let action_id = original.action_id;
    let admitted = send_mutation(&mut client, original).await;
    assert!(matches!(admitted, Outcome::Ok(_)), "{admitted:?}");

    // The same identifier under another window is that identifier with a different payload, which
    // is a conflict rather than a retry. That is what makes replacing a window a new first
    // admission rather than an automatic replay of this one.
    let conflict = MutationRequest {
        action_id,
        action_window_id: other.action_window().action_window_id.clone(),
        ..close_mutation(
            &client,
            &host,
            DEFAULT_MUTATION_TTL.get(),
            ParamsValue::empty(),
        )
    };
    let Outcome::Error(error) = send_mutation(&mut client, conflict).await else {
        panic!("the same identifier under another window is a different payload");
    };
    assert_eq!(error.code, ErrorCode::IdConflict);
}

/// KR-REQ-09.16: a retained receipt stays readable under current authority after its window has
/// gone, an exact retry is answered from it without redispatch, and that window first-admits
/// nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_retained_receipt_is_read_after_its_window_is_gone_without_redispatch() {
    let host = host().await;

    // A real attachment, admitted through a real window on a real connection.
    let mut first = cli(&host).await;
    let mut requested = kr_protocol::scalars::CanonicalSet::new();
    requested.insert(kr_protocol::attachment::AttachmentCapability::ObserveTerminal);
    let action_id = ActionId::new(kr_ipc::new_uuid());
    let window = first.action_window().action_window_id.clone();
    let attach = MutationRequest {
        request_id: RequestId::new(11),
        method: Method::SessionAttach.into(),
        method_version: MethodVersion::V1,
        action_id,
        grant_id: Nullable::null(),
        target: target(&host),
        expected: ParamsValue::empty(),
        action_window_id: window.clone(),
        requested_ttl_ms: DurationMs::new(DEFAULT_MUTATION_TTL.get()),
        params: ParamsValue::from_typed(&kr_protocol::attachment::SessionAttachParams {
            session_id: host.session_id,
            mode: kr_protocol::attachment::AttachMode::Terminal,
            claim_geometry: false,
            dimensions: Nullable::some(Dimensions::new(80, 24)),
            terminal_profile_id: Nullable::some("xterm-256color".to_owned()),
            requested,
        })
        .expect("encodes"),
    };
    let admitted = send_mutation(&mut first, attach.clone()).await;
    let Outcome::Ok(value) = admitted else {
        panic!("the attachment is accepted: {admitted:?}");
    };
    let original: kr_protocol::attachment::SessionAttachResult = value.to_typed().expect("decodes");

    // The connection goes, and its windows go with it: a window that outlived its connection could
    // first-admit a request through a connection that no longer exists.
    assert_eq!(
        host.service.outstanding_windows(),
        1,
        "the first connection's window is the one the worker holds before the connection goes"
    );
    drop(first);
    // The worker retires a connection's windows when it notices the connection has ended, which is
    // its own read failing rather than anything this test can announce. The new connection holds
    // the one window left once the first connection's is retired, so the case waits for that
    // count: a window that was never retired leaves two, and the wait fails.
    let mut client = cli(&host).await;
    let retired = within(std::time::Duration::from_secs(120), || {
        host.service.outstanding_windows() <= 1
    })
    .await;
    assert!(
        retired,
        "the worker retired the first connection's window when the connection ended: {} remain",
        host.service.outstanding_windows()
    );
    let attachments_before = host.service.runtime().session().attachments().len();

    // The exact same action, on a connection that never held its window. The de-duplication key is
    // the actor and the action, so it is answered from the journal: the same attachment comes back,
    // and nothing is dispatched a second time.
    let retried = send_mutation(&mut client, attach).await;
    let Outcome::Ok(value) = retried else {
        panic!("an exact retry is answered from the retained receipt: {retried:?}");
    };
    let replayed: kr_protocol::attachment::SessionAttachResult = value.to_typed().expect("decodes");
    assert_eq!(
        replayed.attachment.attachment_id, original.attachment.attachment_id,
        "the retained result comes back rather than a second attachment"
    );
    assert_eq!(
        host.service.runtime().session().attachments().len(),
        attachments_before,
        "nothing was dispatched again"
    );

    // And that window admits nothing new. A different action presenting it is refused for the
    // window itself, before anything about this request could be durable.
    let fresh_action = MutationRequest {
        action_id: ActionId::new(kr_ipc::new_uuid()),
        action_window_id: window,
        ..close_mutation(
            &client,
            &host,
            DEFAULT_MUTATION_TTL.get(),
            ParamsValue::empty(),
        )
    };
    let named = fresh_action.action_id;
    let Outcome::Error(error) = send_mutation(&mut client, fresh_action).await else {
        panic!("a window that went with its connection first-admits nothing");
    };
    assert_eq!(
        error.code,
        ErrorCode::PermissionDenied,
        "refused for the window rather than for anything else: {error:?}"
    );
    {
        let mut session = host.service.runtime().session();
        let journal = session.journal_mut().expect("a journal");
        let receipt = journal
            .read(
                actor(&format!("local:{}", kr_ipc::paths::current_uid())),
                named,
            )
            .expect("reads");
        assert!(
            receipt.is_none(),
            "a first admission refused for its window leaves no receipt behind"
        );
    }

    // The receipt the action left behind is still readable under current authority, on a
    // connection whose own window has nothing to do with it. `action.read` is a read: no window,
    // no dispatch.
    let read = send_request(
        &mut client,
        Request {
            request_id: RequestId::new(5),
            method: Method::ActionRead.into(),
            method_version: MethodVersion::V1,
            params: ParamsValue::from_typed(&kr_protocol::receipt::ActionReadParams {
                action_id,
                session_id: None,
            })
            .expect("encodes"),
        },
    )
    .await;
    let Outcome::Ok(value) = read else {
        panic!("a retained receipt is readable after its window is gone: {read:?}");
    };
    let result: kr_protocol::receipt::ActionReadResult = value.to_typed().expect("decodes");
    assert_eq!(result.receipt.state, ReceiptState::Applied);
    assert_eq!(result.receipt.action_id, action_id);
    assert!(
        result.result.as_ref().is_some(),
        "the result the action produced is retained with it"
    );
    assert_eq!(host.service.runtime().state().as_str(), "live");
}

/// KR-REQ-09.07, KR-REQ-09.08: a journal an earlier build wrote opens, migrates and keeps every
/// record it held, from the oldest version this build migrates. One older than that is refused
/// where it is opened, names the explicit import and is left as it was; the persistence suite
/// imports the two shapes the builds recording version 1 wrote.
///
/// The order matters and it is the order a reader would not guess. A `CREATE TABLE IF NOT EXISTS`
/// adds no column to a table that already exists, so creating this build's schema over an older
/// one would leave the old shape in place and then fail on the first index naming a new column,
/// and the whole journal would read as unavailable.
#[test]
fn a_journal_an_earlier_build_wrote_opens_and_keeps_its_receipts() {
    let temp = kr_ipc::testing::TempHost::create();
    // Version 1 had no `intent` column and no `session` or `host_events` table; version 2 added
    // those and nothing else. Each one is written here exactly as that build wrote it.
    for (version, extra, intent) in [(1_i64, "", ""), (2_i64, "", "intent BLOB,")] {
        let path = temp
            .environment()
            .journal_database(SessionId::new(kr_ipc::new_uuid()));
        {
            // The schema exactly as that build wrote it, with one accepted intent, one past its
            // dispatch marker, one settled with a retained result, and the events beside them.
            let connection = rusqlite::Connection::open(&path).expect("a database");
            connection
                .execute_batch(&format!(
                    "CREATE TABLE schema_version (version INTEGER NOT NULL);
                     CREATE TABLE receipts (
                         actor_id             TEXT    NOT NULL,
                         action_id            BLOB    NOT NULL,
                         method               TEXT    NOT NULL,
                         method_version       INTEGER NOT NULL,
                         revision             INTEGER NOT NULL,
                         state                TEXT    NOT NULL,
                         reason               TEXT,
                         payload_digest       BLOB    NOT NULL,
                         {extra}
                         {intent}
                         accepted_deadline_ms INTEGER,
                         error_code           TEXT,
                         error_message        TEXT,
                         created_at_ms        INTEGER NOT NULL,
                         updated_at_ms        INTEGER NOT NULL,
                         PRIMARY KEY (actor_id, action_id)
                     );
                     CREATE INDEX receipts_created_at ON receipts (created_at_ms);
                     CREATE TABLE results (
                         actor_id  TEXT NOT NULL,
                         action_id BLOB NOT NULL,
                         result    BLOB NOT NULL,
                         PRIMARY KEY (actor_id, action_id)
                     );
                     CREATE TABLE receipt_events (
                         sequence       INTEGER PRIMARY KEY AUTOINCREMENT,
                         actor_id       TEXT    NOT NULL,
                         action_id      BLOB    NOT NULL,
                         revision       INTEGER NOT NULL,
                         state          TEXT    NOT NULL,
                         recorded_at_ms INTEGER NOT NULL
                     );
                     CREATE TABLE closure (
                         session_id BLOB PRIMARY KEY,
                         record     BLOB NOT NULL
                     );"
                ))
                .expect("the earlier schema");
            connection
                .execute(
                    "INSERT INTO schema_version (version) VALUES (?1)",
                    rusqlite::params![version],
                )
                .expect("the recorded version");
            let now = i64::try_from(kr_ipc::now_ms().get()).expect("a timestamp");
            for (byte, state) in [(1_u8, "accepted"), (2, "dispatching"), (3, "applied")] {
                connection
                    .execute(
                        &format!(
                            "INSERT INTO receipts (actor_id, action_id, method, method_version,
                                 revision, state, payload_digest, {extra_names}{intent_name}
                                 created_at_ms, updated_at_ms)
                             VALUES (?1, ?2, 'session.close', 1, 1, ?3, ?4,                                  {extra_values}{intent_value} ?5, ?5)",
                            extra_names = if extra.is_empty() { "" } else { "subject_digest," },
                            extra_values = if extra.is_empty() { "" } else { "NULL," },
                            intent_name = if intent.is_empty() { "" } else { " intent," },
                            intent_value = if intent.is_empty() {
                                String::new()
                            } else {
                                format!("x'{}',", hex_byte(0xa0))
                            },
                        ),
                        rusqlite::params![
                            "device:phone",
                            [byte; 16].as_slice(),
                            state,
                            [byte; 32].as_slice(),
                            now
                        ],
                    )
                    .expect("a receipt the earlier build wrote");
            }
            connection
                .execute(
                    "INSERT INTO results (actor_id, action_id, result) VALUES (?1, ?2, ?3)",
                    rusqlite::params!["device:phone", [3_u8; 16].as_slice(), [0xa0_u8].as_slice()],
                )
                .expect("a retained result");
        }

        if version < kr_worker::persistence::migration::OLDEST_MIGRATABLE {
            let refused = Journal::open(&path).expect_err("a journal below the window is refused");
            assert!(
                refused.to_string().contains("kr host import-journals"),
                "version {version}: the refusal names the import: {refused}"
            );
            assert_eq!(
                Journal::recorded_schema_version(&path).expect("reads the version"),
                version,
                "version {version}: nothing brought it forward"
            );
            continue;
        }

        // This build opens it, migrates it and reads every record.
        let mut journal = Journal::open(&path).expect("the earlier journal opens");
        for byte in [1_u8, 2, 3] {
            assert!(
                journal
                    .read(actor("device:phone"), action(byte))
                    .expect("reads")
                    .is_some(),
                "version {version}: receipt {byte} survived the migration"
            );
        }
        assert!(
            journal
                .read_result(&actor("device:phone"), action(3))
                .expect("reads")
                .is_some(),
            "version {version}: the retained result survived"
        );
        // And the records it wrote are usable: an exact retry is de-duplicated, and a reused
        // identifier with a different payload is still a conflict.
        let mut same = fresh(3, 3, 3);
        same.actor_id = actor("device:phone");
        same.payload_digest = Digest256::from_bytes([3; 32]);
        assert!(
            journal.accept(&same).expect("the retry").deduplicated,
            "version {version}: the migrated digest still de-duplicates"
        );

        // Recovery runs on the migrated journal: the marker becomes unknown and the accepted
        // intent is rejected, because neither can be proved after a restart.
        assert_eq!(
            journal
                .resolve_unfinished_dispatches(kr_ipc::now_ms())
                .expect("resolves"),
            1,
            "version {version}"
        );
        assert_eq!(
            journal
                .reject_unrevalidated_intents(kr_ipc::now_ms())
                .expect("rejects"),
            1,
            "version {version}"
        );
    }
}

/// Creates, at `path`, the journal an earlier build wrote in the second format: the payload digest
/// and the retained intent, and no subject digest. The connection is returned for the records that
/// build kept.
fn version_2_journal(path: &std::path::Path) -> rusqlite::Connection {
    let connection = rusqlite::Connection::open(path).expect("a database");
    connection
        .execute_batch(
            "CREATE TABLE schema_version (version INTEGER NOT NULL);
             CREATE TABLE receipts (
                 actor_id             TEXT    NOT NULL,
                 action_id            BLOB    NOT NULL,
                 method               TEXT    NOT NULL,
                 method_version       INTEGER NOT NULL,
                 revision             INTEGER NOT NULL,
                 state                TEXT    NOT NULL,
                 reason               TEXT,
                 payload_digest       BLOB    NOT NULL,
                 intent               BLOB,
                 accepted_deadline_ms INTEGER,
                 error_code           TEXT,
                 error_message        TEXT,
                 created_at_ms        INTEGER NOT NULL,
                 updated_at_ms        INTEGER NOT NULL,
                 PRIMARY KEY (actor_id, action_id)
             );
             CREATE INDEX receipts_created_at ON receipts (created_at_ms);
             CREATE TABLE results (
                 actor_id  TEXT NOT NULL,
                 action_id BLOB NOT NULL,
                 result    BLOB NOT NULL,
                 PRIMARY KEY (actor_id, action_id)
             );
             CREATE TABLE receipt_events (
                 sequence       INTEGER PRIMARY KEY AUTOINCREMENT,
                 actor_id       TEXT    NOT NULL,
                 action_id      BLOB    NOT NULL,
                 revision       INTEGER NOT NULL,
                 state          TEXT    NOT NULL,
                 recorded_at_ms INTEGER NOT NULL
             );
             CREATE TABLE closure (
                 session_id BLOB PRIMARY KEY,
                 record     BLOB NOT NULL
             );
             CREATE TABLE session (
                 session_id BLOB PRIMARY KEY,
                 summary    BLOB NOT NULL
             );
             CREATE TABLE host_events (
                 sequence       INTEGER PRIMARY KEY AUTOINCREMENT,
                 kind           TEXT    NOT NULL,
                 detail         TEXT    NOT NULL,
                 output_cursor  INTEGER NOT NULL,
                 recorded_at_ms INTEGER NOT NULL
             );",
        )
        .expect("the earlier schema");
    connection
        .execute(
            "INSERT INTO schema_version (version) VALUES (2)",
            rusqlite::params![],
        )
        .expect("the recorded version");
    connection
}

/// Records, in a journal of the second format, an action of `actor_id` for `method` whose outcome
/// nobody could establish, retaining `intent`.
fn version_2_unknown(
    connection: &rusqlite::Connection,
    actor_id: &str,
    action_id: ActionId,
    method: &str,
    intent: &[u8],
) {
    let now = i64::try_from(kr_ipc::now_ms().get()).expect("a timestamp");
    connection
        .execute(
            "INSERT INTO receipts (actor_id, action_id, method, method_version, revision,
                 state, payload_digest, intent, created_at_ms, updated_at_ms)
             VALUES (?1, ?2, ?3, 1, 2, 'unknown', ?4, ?5, ?6, ?6)",
            rusqlite::params![
                actor_id,
                action_id.get().as_bytes().as_slice(),
                method,
                [action_id.get().as_bytes()[0]; 32].as_slice(),
                intent,
                now
            ],
        )
        .expect("a receipt with an uncertain outcome");
}

/// KR-REQ-09.07, KR-REQ-23.24: the subject of a migrated record is derived from the intent that
/// build retained, so a fresh identifier cannot quietly take an uncertain outcome's place across
/// an update.
#[test]
fn a_migrated_record_keeps_the_subject_its_retained_intent_describes() {
    let temp = kr_ipc::testing::TempHost::create();
    let path = temp
        .environment()
        .journal_database(SessionId::new(kr_ipc::new_uuid()));
    let session_id = SessionId::new(kr_ipc::new_uuid());
    let caller = actor("device:phone");
    // The mutation an earlier build recorded, with an outcome nobody could establish.
    let mutation = MutationRequest {
        request_id: RequestId::new(1),
        method: Method::SessionClose.into(),
        method_version: MethodVersion::V1,
        action_id: crate::action(5),
        grant_id: Nullable::null(),
        target: ActionTarget {
            environment_id: temp.environment_id(),
            session_id: Nullable::some(session_id),
            session_epoch: Nullable::some(SessionEpoch::V1),
            application_instance_id: Nullable::null(),
            agent_binding_revision: Nullable::null(),
        },
        expected: ParamsValue::empty(),
        action_window_id: kr_protocol::ids::ActionWindowId::new("kr-window-of-an-earlier-build")
            .expect("a window identifier"),
        requested_ttl_ms: DurationMs::new(DEFAULT_MUTATION_TTL.get()),
        params: ParamsValue::from_typed(&kr_protocol::session::SessionCloseParams { session_id })
            .expect("encodes"),
    };
    let intent = kr_cbor::to_canonical_vec(&mutation).expect("the intent encodes");
    let tablet = actor("device:tablet");
    {
        let connection = version_2_journal(&path);
        version_2_unknown(
            &connection,
            "device:phone",
            crate::action(5),
            "session.close",
            &intent,
        );
        // And one of another actor whose intent this build cannot read, which keeps no subject at
        // all.
        version_2_unknown(
            &connection,
            "device:tablet",
            crate::action(6),
            "session.close",
            &[0xa0],
        );
    }

    let journal = Journal::open(&path).expect("the earlier journal opens");
    let subject = kr_protocol::action::subject_digest(&mutation).expect("a subject");
    assert_eq!(
        journal
            .uncertain_for_subject(&caller, Method::SessionClose, subject)
            .expect("reads")
            .map(|(action_id, _)| action_id),
        Some(crate::action(5)),
        "the migrated record stands in the way of a fresh identifier for the same subject"
    );
    // The record whose intent could not be read keeps no subject, and the migration said so rather
    // than guessing at one. It cannot be told from any request of its actor and its method, so it
    // stands in the way of all of them, and in nothing else's way.
    let nowhere = Digest256::from_bytes([0; 32]);
    assert_eq!(
        journal
            .uncertain_for_subject(&tablet, Method::SessionClose, nowhere)
            .expect("reads")
            .map(|(action_id, _)| action_id),
        Some(crate::action(6)),
        "the record of its actor and its method"
    );
    assert_eq!(
        journal
            .uncertain_for_subject(&tablet, Method::SessionDetach, nowhere)
            .expect("reads"),
        None,
        "another method"
    );
    assert_eq!(
        journal
            .uncertain_for_subject(&actor("device:watch"), Method::SessionClose, nowhere)
            .expect("reads"),
        None,
        "another actor"
    );
    // The first record kept the subject its intent describes, so no other subject is in its way: a
    // record the migration left without one would be.
    assert_eq!(
        journal
            .uncertain_for_subject(&caller, Method::SessionClose, nowhere)
            .expect("reads"),
        None,
        "a subject the record of the phone does not have"
    );
}

// ---------------------------------------------------------------------------------------------
// What a migration leaves of an uncertain receipt: each case below names its own rows
// ---------------------------------------------------------------------------------------------

/// KR-REQ-11.63, KR-REQ-23.24: an uncertain answer a migration left with no subject, because its
/// envelope could not be read, cannot be told from an answer to any question, so it holds back
/// every answer of its actor, and no other method. An answer that names it after it was read is
/// admitted.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_uncertain_answer_a_migration_left_without_a_subject_holds_back_every_answer() {
    let name = format!("local:{}", kr_ipc::paths::current_uid());
    let host = host_prepared(|path| {
        let connection = version_2_journal(path);
        version_2_unknown(&connection, &name, action(64), "question.answer", &[0xa0]);
    })
    .await;
    let mut client = cli(&host).await;
    let first = asked(&host, "first");
    let second = asked(&host, "second");

    let answer = answering(&client, &host, &second, ParamsValue::empty());
    let Outcome::Error(error) = send_mutation(&mut client, answer).await else {
        panic!("an answer that cannot be told apart from the uncertain one is held back");
    };
    assert_eq!(error.code, ErrorCode::DraftConflict);
    assert!(
        error.message.contains(&action(64).to_string()),
        "the refusal names the answer to show: {}",
        error.message
    );

    // It was an answer: a cancellation is another method, and nothing holds it back.
    let cancel = cancelling(&client, &host, &second);
    let cancelled = resolved(send_mutation(&mut client, cancel).await);
    assert_eq!(cancelled.question_id, second.question_id);

    let shown = revision_shown_for(&mut client, action(64)).await;
    let quoting = answering(&client, &host, &first, superseding(action(64), shown));
    let taken = resolved(send_mutation(&mut client, quoting).await);
    assert_eq!(taken.question_id, first.question_id);
    assert_eq!(taken.state, kr_protocol::question::QuestionState::Answered);
}

/// A local close left dispatching at startup becomes unknown and holds its subject
/// until the owner submits a later request that names the receipt.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_close_left_dispatching_at_startup_holds_its_subject_as_unknown() {
    let caller = actor(&format!("local:{}", kr_ipc::paths::current_uid()));
    let close = Submission {
        actor_id: caller.clone(),
        method: Method::SessionClose.into(),
        ..fresh(61, 61, 61)
    };
    let host = host_prepared(|path| {
        let mut journal = Journal::open(path).expect("the worker's new journal");
        journal.accept(&close).expect("accepts the close");
        let marked = journal
            .mark_dispatching(caller.clone(), close.action_id, kr_ipc::now_ms())
            .expect("marks the close");
        assert_eq!(marked.state, ReceiptState::Dispatching);
    })
    .await;

    let session = host.service.runtime().session();
    let journal = session.journal().expect("a journal");
    let receipt = journal
        .read(caller.clone(), close.action_id)
        .expect("reads the receipt")
        .expect("the close survived startup");
    assert_eq!(receipt.state, ReceiptState::Unknown);
    assert_eq!(
        receipt.error.as_ref().map(|error| error.code),
        Some(ErrorCode::OutcomeUnknown)
    );
    assert_eq!(
        journal
            .uncertain_for_subject(&caller, Method::SessionClose, close.subject_digest)
            .expect("reads the uncertain close"),
        Some((close.action_id, receipt.revision.get()))
    );
}

/// KR-REQ-23.24: an uncertain close a migration left with no subject holds back every close of its
/// actor, as an uncertain close whose subject is known holds back the closes for that subject.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_uncertain_close_a_migration_left_without_a_subject_holds_back_every_close() {
    let name = format!("local:{}", kr_ipc::paths::current_uid());
    let host = host_prepared(|path| {
        let connection = version_2_journal(path);
        version_2_unknown(&connection, &name, action(65), "session.close", &[0xa0]);
    })
    .await;
    let mut client = cli(&host).await;
    let close = close_mutation(
        &client,
        &host,
        DEFAULT_MUTATION_TTL.get(),
        ParamsValue::empty(),
    );

    let Outcome::Error(error) = send_mutation(&mut client, close.clone()).await else {
        panic!("a close that cannot be told apart from the uncertain one is held back");
    };
    assert_eq!(error.code, ErrorCode::DraftConflict);
    assert!(
        error.message.contains(&action(65).to_string()),
        "the refusal names the close to show: {}",
        error.message
    );
    assert_eq!(host.service.runtime().state().as_str(), "live");

    let shown = revision_shown_for(&mut client, action(65)).await;
    let quoting = MutationRequest {
        action_id: ActionId::new(kr_ipc::new_uuid()),
        expected: superseding(action(65), shown),
        ..close
    };
    let admitted = send_mutation(&mut client, quoting).await;
    assert!(
        matches!(admitted, Outcome::Ok(_)),
        "a close that names the uncertain one after it was read is admitted: {admitted:?}"
    );
}

// ---------------------------------------------------------------------------------------------
// Recovery, the outstanding limit, retained records, forwarded retries and the protocol defaults:
// each case below names its own rows
// ---------------------------------------------------------------------------------------------

/// KR-REQ-09.08, KR-REQ-09.09: recovery rejects an intent whose freshness cannot be proved again,
/// and frees the capacity it was holding.
#[test]
fn recovery_rejects_an_accepted_intent_and_frees_what_it_held() {
    let temp = kr_ipc::testing::TempHost::create();
    let path = temp
        .environment()
        .journal_database(SessionId::new(kr_ipc::new_uuid()));
    let caller = actor("device:phone");
    {
        let mut journal = Journal::open(&path).expect("a journal");
        for index in 0..MAX_OUTSTANDING_MUTATIONS {
            let byte = u8::try_from(40 + index).expect("a small index");
            journal.accept(&fresh(byte, byte, byte)).expect("an intent");
        }
        assert_eq!(
            journal.outstanding(&caller).expect("reads"),
            MAX_OUTSTANDING_MUTATIONS
        );
    }

    let mut journal = Journal::open(&path).expect("the journal reopens");
    assert_eq!(
        journal
            .reject_unrevalidated_intents(kr_ipc::now_ms())
            .expect("rejects"),
        MAX_OUTSTANDING_MUTATIONS
    );
    assert_eq!(
        journal.outstanding(&caller).expect("reads"),
        0,
        "an actor whose worker restarted mid-admission is not left unable to submit anything"
    );
    let rejected = journal
        .read(caller, action(40))
        .expect("reads")
        .expect("a receipt");
    assert_eq!(rejected.state, ReceiptState::Rejected);
    assert_eq!(rejected.reason.as_ref(), Some(&RejectionReason::Expired));
}

/// A journal in an environment of its own that a worker has not opened yet, with `prepare`'s
/// records in it, and the worker's session as it opens the journal again.
fn session_over_a_journal_prepared_by(
    temp: &kr_ipc::testing::TempHost,
    prepare: impl FnOnce(&mut Journal),
) -> Session {
    let environment = temp.environment();
    let session_id = SessionId::new(kr_ipc::new_uuid());
    let path = environment.journal_database(session_id);
    std::fs::create_dir_all(path.parent().expect("a parent")).expect("the journal directory");
    {
        let mut journal = Journal::open(&path).expect("a journal");
        prepare(&mut journal);
    }
    Session::open(session_config(&environment, session_id)).expect("the worker opens its session")
}

/// KR-REQ-09.09: an accepted intent with no dispatch marker is rejected when the worker opens its
/// session again, through the start itself and not through the journal's own call: the freshness it
/// was admitted under cannot be proved after a restart, and the rejection is not undone later.
#[test]
fn a_worker_that_opens_its_session_again_rejects_an_accepted_intent_with_no_dispatch_marker() {
    let temp = kr_ipc::testing::TempHost::create();
    let caller = actor("device:phone");
    let mut session = session_over_a_journal_prepared_by(&temp, |journal| {
        journal
            .accept(&fresh(60, 60, 60))
            .expect("an accepted intent with no marker");
    });
    let journal = session.journal_mut().expect("a journal");
    let rejected = journal
        .read(caller.clone(), action(60))
        .expect("reads")
        .expect("a receipt");
    assert_eq!(rejected.state, ReceiptState::Rejected);
    assert_eq!(rejected.reason.as_ref(), Some(&RejectionReason::Expired));
    assert!(
        journal
            .mark_dispatching(caller, action(60), kr_ipc::now_ms())
            .is_err(),
        "a rejected identifier is never dispatched"
    );
}

/// KR-REQ-09.09: a dispatch marker with no confirmed outcome reads as unknown when the worker opens
/// its session again, and a repeat of the action dispatches nothing: it is answered with the
/// receipt as it stands, and the journal refuses a second marker for the identifier.
#[test]
fn a_worker_that_opens_its_session_again_reads_a_marker_with_no_outcome_as_unknown_and_a_repeat_dispatches_nothing()
 {
    let temp = kr_ipc::testing::TempHost::create();
    let caller = actor("device:phone");
    let mut session = session_over_a_journal_prepared_by(&temp, |journal| {
        journal
            .accept(&fresh(61, 61, 61))
            .expect("an accepted intent");
        journal
            .mark_dispatching(actor("device:phone"), action(61), kr_ipc::now_ms())
            .expect("the marker is committed before the effect");
    });
    let journal = session.journal_mut().expect("a journal");
    let unknown = journal
        .read(caller.clone(), action(61))
        .expect("reads")
        .expect("a receipt");
    assert_eq!(unknown.state, ReceiptState::Unknown);
    assert_eq!(
        unknown.error.as_ref().map(|error| error.code),
        Some(ErrorCode::OutcomeUnknown)
    );

    let repeated = journal
        .accept(&fresh(61, 61, 61))
        .expect("a repeat of the action is a submission the journal knows");
    assert!(
        repeated.deduplicated,
        "the repeat finds the action's receipt"
    );
    let still = journal
        .read(caller.clone(), action(61))
        .expect("reads")
        .expect("a receipt");
    assert_eq!(
        still.state,
        ReceiptState::Unknown,
        "the repeat changed nothing"
    );
    assert!(
        journal
            .mark_dispatching(caller, action(61), kr_ipc::now_ms())
            .is_err(),
        "and the journal refuses a second marker for the identifier"
    );
}

/// KR-REQ-09.09: a connection that is fenced after its mutation passed the entry check and before
/// the mutation takes the dispatch barrier is refused by the barrier's own check of current
/// authority, and nothing is carried out. The entry check cannot be what refuses it: it ran while
/// the connection stood.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_connection_fenced_after_its_mutations_entry_check_and_before_the_dispatch_barrier_is_refused_at_the_barrier()
 {
    let host = host().await;
    let mut fenced = controller_client(&host).await;
    let mutation = close_mutation(
        &fenced,
        &host,
        DEFAULT_MUTATION_TTL.get(),
        ParamsValue::empty(),
    );
    let (inside, release) = host.service.pause_before_the_boundary();
    let sending = tokio::spawn(async move {
        fenced
            .send(&ControlFrame::Mutation(Box::new(mutation)))
            .await
            .expect("writes the mutation");
        // The worker may end a fenced connection before it answers on it.
        loop {
            match fenced.recv().await {
                Ok(ControlFrame::Response(response)) => return Some(response.outcome),
                Ok(_) => {}
                Err(_) => return None,
            }
        }
    });
    assert!(
        tokio::task::spawn_blocking(move || {
            inside
                .recv_timeout(std::time::Duration::from_secs(30))
                .is_ok()
        })
        .await
        .expect("the wait ends"),
        "the mutation passed its entry check and waits for the barrier"
    );
    // A later connection of the same generation takes the authority, which fences this one.
    let _current = controller_client(&host).await;
    release.send(()).expect("the mutation goes on");
    match sending.await.expect("the mutation ends") {
        Some(Outcome::Ok(accepted)) => {
            panic!("a connection fenced before the barrier cannot dispatch: {accepted:?}")
        }
        Some(Outcome::Error(error)) => assert_eq!(error.code, ErrorCode::PermissionDenied),
        None => {}
    }
    assert_eq!(
        host.service.runtime().state().as_str(),
        "live",
        "the close was not carried out"
    );
}

/// A caller holding the outstanding limit can still cancel and still stop the session, because
/// those are what release the capacity the limit counts.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_limit_never_stops_a_caller_getting_back_under_it() {
    let host = host().await;
    let mut client = cli(&host).await;
    let caller = actor(&format!("local:{}", kr_ipc::paths::current_uid()));
    let held: Vec<ActionId> = {
        let mut session = host.service.runtime().session();
        let journal = session.journal_mut().expect("a journal");
        let mut held = Vec::new();
        for index in 0..MAX_OUTSTANDING_MUTATIONS {
            let byte = u8::try_from(110 + index).expect("a small index");
            let mut intent = fresh(byte, byte, byte);
            intent.actor_id = caller.clone();
            journal.accept(&intent).expect("an admitted intent");
            held.push(intent.action_id);
        }
        held
    };

    // The cancellation is admitted although the actor is at the limit, and it releases a slot.
    let cancel = MutationRequest {
        params: ParamsValue::from_typed(&kr_protocol::receipt::ActionCancelParams {
            action_id: held[0],
        })
        .expect("encodes"),
        target: ActionTarget {
            session_id: Nullable::null(),
            session_epoch: Nullable::null(),
            ..target(&host)
        },
        method: Method::ActionCancel.into(),
        ..close_mutation(
            &client,
            &host,
            DEFAULT_MUTATION_TTL.get(),
            ParamsValue::empty(),
        )
    };
    let cancelled = send_mutation(&mut client, cancel).await;
    assert!(
        matches!(cancelled, Outcome::Ok(_)),
        "a cancellation is what releases the capacity, so the limit cannot bound it: {cancelled:?}"
    );

    // And the authorised stop is admitted too, which section 7 requires whatever else is held.
    let close = close_mutation(
        &client,
        &host,
        DEFAULT_MUTATION_TTL.get(),
        ParamsValue::empty(),
    );
    let closed = send_mutation(&mut client, close).await;
    assert!(
        matches!(closed, Outcome::Ok(_)),
        "an authorised stop proceeds on the worker's current authority: {closed:?}"
    );
}

/// KR-REQ-09.07, KR-REQ-23.46: an identifier two actors both used names no single action, so the
/// host owner's cancellation refuses it rather than choosing one.
#[test]
fn an_identifier_two_actors_used_identifies_nothing_to_cancel() {
    let mut journal = Journal::in_memory().expect("a journal");
    journal.accept(&submission(1, 1, 1)).expect("one actor's");
    let mut other = submission(1, 2, 2);
    other.actor_id = actor("local:501");
    journal.accept(&other).expect("another actor's");

    let refused = journal.find_any(action(1));
    assert!(
        matches!(refused, Err(kr_worker::WorkerError::InvalidArgument(ref detail))
            if detail.contains("two actors") || detail.contains("2 actors")),
        "{refused:?}"
    );
    // Each actor's own lookup still finds its own, because that key is complete.
    assert!(
        journal
            .read(actor("device:phone"), action(1))
            .expect("reads")
            .is_some()
    );
    assert!(
        journal
            .read(actor("local:501"), action(1))
            .expect("reads")
            .is_some()
    );
}

/// KR-REQ-09.14, KR-REQ-23.30: a rejection owed for an acceptance leaves the receipt of a later
/// acceptance that took the same identity.
///
/// Every new receipt is written at revision 1, so the revision cannot tell two receipts of one
/// identity apart. The order: an action is accepted; its rejection is deferred; retention removes
/// the receipt; the same identity is accepted again; the deferred rejection runs against the first
/// acceptance's sequence, and the new receipt stays accepted. The second acceptance's own sequence
/// rejects it, and a duplicate of an acceptance names that acceptance's sequence.
#[test]
fn a_deferred_rejection_leaves_the_receipt_that_took_the_identity_after_retention() {
    let temp = kr_ipc::testing::TempHost::create();
    let path = temp
        .environment()
        .journal_database(SessionId::new(kr_ipc::new_uuid()));
    let mut journal = Journal::open(&path).expect("a journal");
    let phone = || actor("device:phone");
    let first = journal
        .accept(&at(1, 1, 1, TimestampMs::new(1_000)))
        .expect("the first acceptance");
    assert!(!first.deduplicated);
    assert_ne!(first.sequence, 0, "a new acceptance has an event sequence");
    assert_eq!(
        journal
            .acceptance_sequence(&phone(), action(1))
            .expect("reads"),
        first.sequence
    );
    let duplicate = journal
        .accept(&at(1, 1, 1, TimestampMs::new(1_000)))
        .expect("an exact retry");
    assert!(duplicate.deduplicated);
    assert_eq!(
        duplicate.sequence, first.sequence,
        "a duplicate names the acceptance that made the receipt"
    );

    // Retention removes the receipt with its events: the record reads as an earlier run's, which
    // is what a record past the retention period always is.
    rusqlite::Connection::open(&path)
        .expect("the same database")
        .execute(
            "UPDATE receipts SET created_boot = NULL, created_continuous_ms = NULL
             WHERE action_id = ?1",
            rusqlite::params![action(1).get().as_bytes().as_slice()],
        )
        .expect("the record reads as an earlier run's");
    assert_eq!(
        journal
            .prune(TimestampMs::new(RETENTION_MS + 2_000))
            .expect("prunes"),
        1
    );
    assert!(
        journal.read(phone(), action(1)).expect("reads").is_none(),
        "retention removed the receipt"
    );

    let second = journal
        .accept(&at(1, 1, 1, kr_ipc::now_ms()))
        .expect("the same identity is accepted again");
    assert!(!second.deduplicated);
    assert_eq!(
        first.receipt.revision, second.receipt.revision,
        "both receipts are at revision 1: the revision cannot tell them apart"
    );
    assert_ne!(
        first.sequence, second.sequence,
        "the journal allocates each sequence once"
    );

    let reason = kr_protocol::receipt::RejectionReason::AdmissionFailed;
    assert!(
        !journal
            .reject_if_accepted_at(
                phone(),
                action(1),
                first.sequence,
                reason,
                None,
                kr_ipc::now_ms()
            )
            .expect("the deferred rejection runs"),
        "the deferred rejection leaves the new receipt"
    );
    assert_eq!(
        journal
            .read(phone(), action(1))
            .expect("reads")
            .expect("a receipt")
            .state,
        ReceiptState::Accepted,
        "the new receipt stays accepted"
    );
    assert!(
        journal
            .reject_if_accepted_at(
                phone(),
                action(1),
                second.sequence,
                reason,
                None,
                kr_ipc::now_ms()
            )
            .expect("the rejection of its own acceptance runs"),
        "the new receipt's own acceptance rejects it"
    );
    assert_eq!(
        journal
            .read(phone(), action(1))
            .expect("reads")
            .expect("a receipt")
            .state,
        ReceiptState::Rejected
    );
    assert!(
        !journal
            .reject_if_accepted_at(
                phone(),
                action(1),
                second.sequence,
                reason,
                None,
                kr_ipc::now_ms()
            )
            .expect("a second run"),
        "a receipt that has moved on is left as it is"
    );
}

/// KR-REQ-09.14, KR-REQ-09.15: retention never deletes a record whose own freshness window could
/// still admit its exact original request.
#[test]
fn retention_keeps_a_record_a_live_window_could_still_admit() {
    let temp = kr_ipc::testing::TempHost::create();
    let path = temp
        .environment()
        .journal_database(SessionId::new(kr_ipc::new_uuid()));
    let mut journal = Journal::open(&path).expect("a journal");
    journal
        .accept(&fresh(1, 1, 1))
        .expect("an action admitted a moment ago");

    // The wall clock is pushed a year past the retention period, which is what a clock nobody can
    // prove looks like. The record's own window is at most five minutes old on the continuous
    // clock, so it can still admit the original request, and the record has to stay.
    let far_ahead = TimestampMs::new(kr_ipc::now_ms().get() + RETENTION_MS * 12);
    assert_eq!(
        journal.prune(far_ahead).expect("prunes"),
        0,
        "a record whose window can still admit its request is kept"
    );
    assert!(
        journal
            .read(actor("device:phone"), action(1))
            .expect("reads")
            .is_some()
    );

    // A record from an earlier run has no live window: the windows a host issues live in its
    // memory, and this one has restarted since.
    journal
        .accept(&at(2, 2, 2, TimestampMs::new(1_000)))
        .expect("an older action");
    rusqlite::Connection::open(&path)
        .expect("the same database")
        .execute(
            "UPDATE receipts SET created_boot = NULL, created_continuous_ms = NULL
             WHERE action_id = ?1",
            rusqlite::params![action(2).get().as_bytes().as_slice()],
        )
        .expect("the record reads as an earlier run's");
    assert_eq!(
        journal.prune(far_ahead).expect("prunes"),
        1,
        "an earlier run's record past the retention period is forgotten"
    );
    assert!(
        journal
            .read(actor("device:phone"), action(1))
            .expect("reads")
            .is_some(),
        "and this run's is still there"
    );
}

/// KR-REQ-09.09: a refusal the host can decide before the dispatch marker leaves a rejection, not
/// an uncertain outcome.
///
/// Section 9 has no `dispatching -> rejected` edge, on purpose: past the marker nothing may imply
/// that an uncertain side effect did not happen. The corollary is that every check the host can
/// make has to happen before the marker, because a refusal written after it would have to be
/// recorded as uncertain when nothing uncertain occurred.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refusal_the_host_could_decide_leaves_a_rejection_rather_than_an_uncertain_outcome() {
    let host = host().await;
    let mut client = cli(&host).await;
    let caller = actor(&format!("local:{}", kr_ipc::paths::current_uid()));

    let mut requested = kr_protocol::scalars::CanonicalSet::new();
    requested.insert(kr_protocol::attachment::AttachmentCapability::ObserveTerminal);
    requested.insert(kr_protocol::attachment::AttachmentCapability::Geometry);
    requested.insert(kr_protocol::attachment::AttachmentCapability::Input);
    let attached: kr_protocol::attachment::SessionAttachResult = client
        .mutate(
            Method::SessionAttach,
            ActionId::new(kr_ipc::new_uuid()),
            target(&host),
            &kr_protocol::attachment::SessionAttachParams {
                session_id: host.session_id,
                mode: kr_protocol::attachment::AttachMode::Terminal,
                claim_geometry: true,
                dimensions: Nullable::some(Dimensions::new(80, 24)),
                terminal_profile_id: Nullable::some("xterm-256color".to_owned()),
                requested,
            },
        )
        .await
        .expect("reaches the worker")
        .expect("the attachment is accepted")
        .to_typed()
        .expect("decodes");

    // A resize that quotes an epoch the session has moved past. The host knows it is stale, so it
    // never crosses the effect boundary and the receipt says `rejected`.
    let stale = kr_protocol::ids::GeometryEpoch::new(attached.geometry.epoch.get() + 7);
    let resize = MutationRequest {
        method: Method::TerminalResize.into(),
        params: ParamsValue::from_typed(&kr_protocol::attachment::TerminalResizeParams {
            attachment_id: attached.attachment.attachment_id,
            dimensions: Dimensions::new(100, 30),
            expected_geometry_epoch: stale,
        })
        .expect("encodes"),
        ..close_mutation(
            &client,
            &host,
            DEFAULT_MUTATION_TTL.get(),
            ParamsValue::empty(),
        )
    };
    let named = resize.action_id;
    let Outcome::Error(error) = send_mutation(&mut client, resize).await else {
        panic!("a resize at an epoch the session has moved past is refused");
    };
    // The refusal the session itself makes, decided before the marker rather than inside the
    // effect: a caller working from a size that has already changed does not own the one it is
    // describing.
    assert_eq!(error.code, ErrorCode::GeometryNotOwner);
    {
        let mut session = host.service.runtime().session();
        let journal = session.journal_mut().expect("a journal");
        let receipt = journal
            .read(caller.clone(), named)
            .expect("reads")
            .expect("the intent was committed before it was revalidated");
        assert_eq!(
            receipt.state,
            ReceiptState::Rejected,
            "the host could decide this, so it never wrote a dispatch marker"
        );
        assert_eq!(
            receipt.reason.as_ref(),
            Some(&RejectionReason::StalePreconditions)
        );
    }

    // The same for an input release from an attachment that holds no lease.
    let release = MutationRequest {
        method: Method::InputRelease.into(),
        params: ParamsValue::from_typed(&kr_protocol::input::InputReleaseParams {
            session_id: host.session_id,
            attachment_id: attached.attachment.attachment_id,
            epoch: kr_protocol::ids::InputLeaseEpoch::new(9),
            after_input: None,
            fenced_report: false,
        })
        .expect("encodes"),
        ..close_mutation(
            &client,
            &host,
            DEFAULT_MUTATION_TTL.get(),
            ParamsValue::empty(),
        )
    };
    let named = release.action_id;
    let Outcome::Error(error) = send_mutation(&mut client, release).await else {
        panic!("a release from an attachment that holds no lease is refused");
    };
    assert_eq!(error.code, ErrorCode::LeaseLost);
    rejected(&host, &caller, named);

    // Three refusals that used to be decided inside the effect, each one something this host can
    // decide from what it already holds: an attachment whose parameters the table would refuse, a
    // lease acquired by an attachment that cannot supply the encoding the application reads, and a
    // geometry transfer to an attachment holding no eligible claim. A refusal the host can decide
    // is a rejection, whatever code path happens to notice it.
    let semantic_claiming_geometry = MutationRequest {
        method: Method::SessionAttach.into(),
        params: ParamsValue::from_typed(&kr_protocol::attachment::SessionAttachParams {
            session_id: host.session_id,
            mode: kr_protocol::attachment::AttachMode::Semantic,
            claim_geometry: true,
            dimensions: Nullable::null(),
            terminal_profile_id: Nullable::null(),
            requested: kr_protocol::scalars::CanonicalSet::new(),
        })
        .expect("encodes"),
        ..close_mutation(
            &client,
            &host,
            DEFAULT_MUTATION_TTL.get(),
            ParamsValue::empty(),
        )
    };
    let named = semantic_claiming_geometry.action_id;
    let Outcome::Error(error) = send_mutation(&mut client, semantic_claiming_geometry).await else {
        panic!("a semantic attachment cannot claim geometry");
    };
    assert_eq!(error.code, ErrorCode::InvalidArgument);
    rejected(&host, &caller, named);

    // A second terminal attachment that declares a profile with no enhanced keyboard, while the
    // application has negotiated one. It may watch; it may not take the keys.
    let plain: kr_protocol::attachment::SessionAttachResult = client
        .mutate(
            Method::SessionAttach,
            ActionId::new(kr_ipc::new_uuid()),
            target(&host),
            &kr_protocol::attachment::SessionAttachParams {
                session_id: host.session_id,
                mode: kr_protocol::attachment::AttachMode::Terminal,
                claim_geometry: false,
                dimensions: Nullable::some(Dimensions::new(80, 24)),
                terminal_profile_id: Nullable::some("dumb".to_owned()),
                requested: {
                    let mut requested = kr_protocol::scalars::CanonicalSet::new();
                    requested.insert(kr_protocol::attachment::AttachmentCapability::Input);
                    requested
                        .insert(kr_protocol::attachment::AttachmentCapability::ObserveTerminal);
                    // Granted the geometry right without claiming the size: eligibility is the
                    // claim rather than the capability, which is what the transfer below turns on.
                    requested.insert(kr_protocol::attachment::AttachmentCapability::Geometry);
                    requested
                },
            },
        )
        .await
        .expect("reaches the worker")
        .expect("a plain terminal may still attach")
        .to_typed()
        .expect("decodes");
    // The application negotiates the Kitty keyboard protocol, which is what makes the plain
    // terminal's ordinary encoding insufficient: the two mean different keys.
    host.service
        .runtime()
        .session()
        .ingest_output(b"\x1b[>5u")
        .expect("the session accepts output");
    let acquire = MutationRequest {
        method: Method::InputAcquire.into(),
        params: ParamsValue::from_typed(&kr_protocol::input::InputAcquireParams {
            session_id: host.session_id,
            attachment_id: plain.attachment.attachment_id,
            expected_epoch: Nullable::null(),
        })
        .expect("encodes"),
        ..close_mutation(
            &client,
            &host,
            DEFAULT_MUTATION_TTL.get(),
            ParamsValue::empty(),
        )
    };
    let named = acquire.action_id;
    let Outcome::Error(error) = send_mutation(&mut client, acquire).await else {
        panic!("an attachment that cannot supply the encoding does not take the lease");
    };
    assert_eq!(error.code, ErrorCode::InputIncompatible);
    rejected(&host, &caller, named);

    // And a transfer to that attachment, which holds no eligible geometry claim.
    let transfer = MutationRequest {
        method: Method::TerminalGeometryTransfer.into(),
        params: ParamsValue::from_typed(&kr_protocol::attachment::TerminalGeometryTransferParams {
            attachment_id: plain.attachment.attachment_id,
            expected_geometry_epoch: host.service.runtime().session().geometry().epoch,
        })
        .expect("encodes"),
        ..close_mutation(
            &client,
            &host,
            DEFAULT_MUTATION_TTL.get(),
            ParamsValue::empty(),
        )
    };
    let named = transfer.action_id;
    let Outcome::Error(error) = send_mutation(&mut client, transfer).await else {
        panic!("a transfer to an attachment with no eligible claim is refused");
    };
    assert_eq!(error.code, ErrorCode::InvalidArgument);
    rejected(&host, &caller, named);

    // A size no terminal serves, from the attachment that owns the geometry. The dimensions are a
    // refusal this host can decide from the request alone.
    let resize = MutationRequest {
        method: Method::TerminalResize.into(),
        params: ParamsValue::from_typed(&kr_protocol::attachment::TerminalResizeParams {
            attachment_id: attached.attachment.attachment_id,
            dimensions: Dimensions::new(0, 0),
            expected_geometry_epoch: host.service.runtime().session().geometry().epoch,
        })
        .expect("encodes"),
        ..close_mutation(
            &client,
            &host,
            DEFAULT_MUTATION_TTL.get(),
            ParamsValue::empty(),
        )
    };
    let named = resize.action_id;
    let Outcome::Error(error) = send_mutation(&mut client, resize).await else {
        panic!("a size no terminal serves is refused");
    };
    assert_eq!(error.code, ErrorCode::InvalidArgument);
    rejected(&host, &caller, named);

    // Two things wrong at once, which is where the order of the checks shows. Moving a refusal
    // before the marker must not change which refusal it is, so each of these is answered the way
    // the effect answers it: the size is looked at before whose size it is, and a lease takeover's
    // quoted epoch is looked at before what the attachment can encode.
    let both = MutationRequest {
        method: Method::TerminalResize.into(),
        params: ParamsValue::from_typed(&kr_protocol::attachment::TerminalResizeParams {
            attachment_id: attached.attachment.attachment_id,
            dimensions: Dimensions::new(0, 0),
            expected_geometry_epoch: kr_protocol::ids::GeometryEpoch::new(
                host.service.runtime().session().geometry().epoch.get() + 4,
            ),
        })
        .expect("encodes"),
        ..close_mutation(
            &client,
            &host,
            DEFAULT_MUTATION_TTL.get(),
            ParamsValue::empty(),
        )
    };
    let named = both.action_id;
    let Outcome::Error(error) = send_mutation(&mut client, both).await else {
        panic!("a size no terminal serves is refused whatever epoch it quotes");
    };
    assert_eq!(
        error.code,
        ErrorCode::InvalidArgument,
        "an impossible size is an impossible size before it is anybody's to set"
    );
    rejected(&host, &caller, named);

    let stale_takeover = MutationRequest {
        method: Method::InputAcquire.into(),
        params: ParamsValue::from_typed(&kr_protocol::input::InputAcquireParams {
            session_id: host.session_id,
            attachment_id: plain.attachment.attachment_id,
            expected_epoch: Nullable::some(kr_protocol::ids::InputLeaseEpoch::new(9)),
        })
        .expect("encodes"),
        ..close_mutation(
            &client,
            &host,
            DEFAULT_MUTATION_TTL.get(),
            ParamsValue::empty(),
        )
    };
    let named = stale_takeover.action_id;
    let Outcome::Error(error) = send_mutation(&mut client, stale_takeover).await else {
        panic!("a takeover of a lease that has moved is refused");
    };
    assert_eq!(
        error.code,
        ErrorCode::LeaseLost,
        "the lease it named is gone, whatever this attachment could have encoded"
    );
    rejected(&host, &caller, named);

    // A precondition the caller stated, against a request that is also impossible. Moving a
    // refusal in front of the marker must not move it in front of what the caller asked this host
    // to check first: the generic `expected` comparison is the caller's own precondition, and it
    // is answered before the size is.
    let mut expected = kr_cbor::CanonicalMap::new();
    expected
        .insert(
            "geometry_epoch".to_owned(),
            kr_cbor::CanonicalValue::integer(i128::from(
                host.service
                    .runtime()
                    .session()
                    .geometry()
                    .epoch
                    .get()
                    .saturating_add(6),
            ))
            .expect("an epoch"),
        )
        .expect("a precondition this request states");
    let stale_precondition = MutationRequest {
        method: Method::TerminalResize.into(),
        expected: ParamsValue::new(kr_cbor::CanonicalValue::Map(expected)),
        params: ParamsValue::from_typed(&kr_protocol::attachment::TerminalResizeParams {
            attachment_id: attached.attachment.attachment_id,
            dimensions: Dimensions::new(0, 0),
            expected_geometry_epoch: host.service.runtime().session().geometry().epoch,
        })
        .expect("encodes"),
        ..close_mutation(
            &client,
            &host,
            DEFAULT_MUTATION_TTL.get(),
            ParamsValue::empty(),
        )
    };
    let named = stale_precondition.action_id;
    let Outcome::Error(error) = send_mutation(&mut client, stale_precondition).await else {
        panic!("a precondition that does not hold is refused");
    };
    assert_eq!(
        error.code,
        ErrorCode::DraftConflict,
        "the caller's own precondition is answered before the size it asked for"
    );
    rejected(&host, &caller, named);

    // The same two rules for the lease and for a cancellation: what the effect answers is answered
    // after the caller's own precondition, not before it.
    let mut expected = kr_cbor::CanonicalMap::new();
    expected
        .insert(
            "geometry_epoch".to_owned(),
            kr_cbor::CanonicalValue::integer(i128::from(
                host.service
                    .runtime()
                    .session()
                    .geometry()
                    .epoch
                    .get()
                    .saturating_add(9),
            ))
            .expect("an epoch"),
        )
        .expect("a precondition this request states");
    let release = MutationRequest {
        method: Method::InputRelease.into(),
        expected: ParamsValue::new(kr_cbor::CanonicalValue::Map(expected)),
        params: ParamsValue::from_typed(&kr_protocol::input::InputReleaseParams {
            session_id: host.session_id,
            attachment_id: attached.attachment.attachment_id,
            epoch: kr_protocol::ids::InputLeaseEpoch::new(9),
            after_input: None,
            fenced_report: false,
        })
        .expect("encodes"),
        ..close_mutation(
            &client,
            &host,
            DEFAULT_MUTATION_TTL.get(),
            ParamsValue::empty(),
        )
    };
    let named = release.action_id;
    let Outcome::Error(error) = send_mutation(&mut client, release).await else {
        panic!("a release under a precondition that does not hold is refused");
    };
    assert_eq!(
        error.code,
        ErrorCode::DraftConflict,
        "the caller's own precondition is answered before the lease it names"
    );
    rejected(&host, &caller, named);

    let mut expected = kr_cbor::CanonicalMap::new();
    expected
        .insert(
            "geometry_epoch".to_owned(),
            kr_cbor::CanonicalValue::integer(i128::from(
                host.service
                    .runtime()
                    .session()
                    .geometry()
                    .epoch
                    .get()
                    .saturating_add(9),
            ))
            .expect("an epoch"),
        )
        .expect("a precondition this request states");
    let cancel = MutationRequest {
        method: Method::ActionCancel.into(),
        expected: ParamsValue::new(kr_cbor::CanonicalValue::Map(expected)),
        params: ParamsValue::from_typed(&kr_protocol::receipt::ActionCancelParams {
            action_id: ActionId::new(kr_ipc::new_uuid()),
        })
        .expect("encodes"),
        ..close_mutation(
            &client,
            &host,
            DEFAULT_MUTATION_TTL.get(),
            ParamsValue::empty(),
        )
    };
    let named = cancel.action_id;
    let Outcome::Error(error) = send_mutation(&mut client, cancel).await else {
        panic!("a cancellation under a precondition that does not hold is refused");
    };
    assert_eq!(
        error.code,
        ErrorCode::DraftConflict,
        "the caller's own precondition is answered before the receipt it names"
    );
    rejected(&host, &caller, named);

    // The same size reported as a viewport, which is refused for the same reason and in the same
    // place rather than inside the effect.
    let viewport = MutationRequest {
        method: Method::AttachmentViewport.into(),
        params: ParamsValue::from_typed(&kr_protocol::attachment::AttachmentViewportParams {
            attachment_id: attached.attachment.attachment_id,
            dimensions: Dimensions::new(0, 0),
            position: Nullable::null(),
            column: U64::ZERO,
        })
        .expect("encodes"),
        ..close_mutation(
            &client,
            &host,
            DEFAULT_MUTATION_TTL.get(),
            ParamsValue::empty(),
        )
    };
    let named = viewport.action_id;
    let Outcome::Error(error) = send_mutation(&mut client, viewport).await else {
        panic!("a viewport no terminal serves is refused");
    };
    assert_eq!(error.code, ErrorCode::InvalidArgument);
    rejected(&host, &caller, named);

    // An intent this host has already settled is not a pending action. The first cancellation
    // takes it back; the second is refused before the marker rather than failing a transition
    // inside the effect.
    let doomed = {
        let mut session = host.service.runtime().session();
        let journal = session.journal_mut().expect("a journal");
        let mut submission = fresh(70, 70, 70);
        submission.actor_id = caller.clone();
        journal.accept(&submission).expect("an admitted intent");
        crate::action(70)
    };
    let cancel = |client: &LocalClient| MutationRequest {
        method: Method::ActionCancel.into(),
        params: ParamsValue::from_typed(&kr_protocol::receipt::ActionCancelParams {
            action_id: doomed,
        })
        .expect("encodes"),
        ..close_mutation(
            client,
            &host,
            DEFAULT_MUTATION_TTL.get(),
            ParamsValue::empty(),
        )
    };
    let first = cancel(&client);
    let cancelled = send_mutation(&mut client, first).await;
    assert!(matches!(cancelled, Outcome::Ok(_)), "{cancelled:?}");
    let again = cancel(&client);
    let named = again.action_id;
    let Outcome::Error(error) = send_mutation(&mut client, again).await else {
        panic!("an intent already cancelled has nothing left to cancel");
    };
    assert_eq!(error.code, ErrorCode::InvalidArgument);
    rejected(&host, &caller, named);
}

/// Asserts that this action's receipt says the host decided the refusal before it dispatched.
#[track_caller]
fn rejected(host: &Host, caller: &ActorId, action_id: ActionId) {
    let mut session = host.service.runtime().session();
    let journal = session.journal_mut().expect("a journal");
    let receipt = journal
        .read(caller.clone(), action_id)
        .expect("reads")
        .expect("the intent was committed before it was revalidated");
    assert_eq!(
        receipt.state,
        ReceiptState::Rejected,
        "the host could decide this, so it never wrote a dispatch marker: {:?}",
        receipt.error.as_ref().map(|error| error.message.clone())
    );
    assert_eq!(
        receipt.reason.as_ref(),
        Some(&RejectionReason::StalePreconditions),
        "a refusal the host decided is a stale precondition rather than an expiry"
    );
    assert!(!receipt.state.has_dispatch_marker());
}

/// KR-REQ-23.46, the part about an action past its dispatch marker: `action.cancel`, sent over a
/// local connection to `WorkerService::mutation`, refuses an action once it is dispatching or
/// applied, whether it is the caller's own or another actor's reached under owner authority, and
/// leaves that action's receipt as it was.
///
/// The refusal is the `action.cancel` arm of `WorkerService::decidable` and is decided before the
/// cancellation's own dispatch marker, so the cancellation's receipt reads `rejected`. The case
/// does not claim whose intent a caller may cancel, which the owner-authority cases above show,
/// and it does not claim how a dispatched action is cancelled: that is a separate upstream action
/// with its own receipt.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn action_cancel_refuses_an_action_once_it_is_past_its_dispatch_marker() {
    let host = host().await;
    let mut client = cli(&host).await;
    let caller = actor(&format!("local:{}", kr_ipc::paths::current_uid()));
    let device = actor("device:phone");

    // Two of the caller's own actions, one that holds a dispatch marker and one that is applied,
    // and one dispatching action of another actor.
    {
        let mut session = host.service.runtime().session();
        let journal = session.journal_mut().expect("a journal");
        for (owner, byte) in [(&caller, 80), (&caller, 81), (&device, 82)] {
            let mut submission = fresh(byte, byte, byte);
            submission.actor_id = owner.clone();
            journal.accept(&submission).expect("an admitted intent");
            journal
                .mark_dispatching(owner.clone(), action(byte), kr_ipc::now_ms())
                .expect("the marker is committed");
        }
        journal
            .settle(
                caller.clone(),
                action(81),
                ReceiptState::Applied,
                Some(&[0xa0]),
                None,
                kr_ipc::now_ms(),
            )
            .expect("the outcome is recorded");
    }
    let read = |owner: &ActorId, id: ActionId| {
        let mut session = host.service.runtime().session();
        let journal = session.journal_mut().expect("a journal");
        journal
            .read(owner.clone(), id)
            .expect("reads")
            .expect("a receipt")
    };

    for (owner, past_the_marker, state) in [
        (&caller, action(80), ReceiptState::Dispatching),
        (&caller, action(81), ReceiptState::Applied),
        (&device, action(82), ReceiptState::Dispatching),
    ] {
        let before = read(owner, past_the_marker);
        assert_eq!(before.state, state);
        let cancel = MutationRequest {
            method: Method::ActionCancel.into(),
            params: ParamsValue::from_typed(&kr_protocol::receipt::ActionCancelParams {
                action_id: past_the_marker,
            })
            .expect("encodes"),
            ..close_mutation(
                &client,
                &host,
                DEFAULT_MUTATION_TTL.get(),
                ParamsValue::empty(),
            )
        };
        let named = cancel.action_id;
        let Outcome::Error(error) = send_mutation(&mut client, cancel).await else {
            panic!("an action in state {state} is not a pending action, so it is not cancelled");
        };
        assert_eq!(error.code, ErrorCode::InvalidArgument, "{state}");
        let own = read(&caller, named);
        assert_eq!(
            own.state,
            ReceiptState::Rejected,
            "{state}: the host decided the refusal, so it never wrote a marker for the cancellation"
        );
        assert_eq!(
            own.reason.as_ref(),
            Some(&RejectionReason::StalePreconditions),
            "{state}"
        );
        assert!(!own.state.has_dispatch_marker(), "{state}");

        let after = read(owner, past_the_marker);
        assert_eq!(after.state, before.state, "{state}");
        assert_eq!(after.revision.get(), before.revision.get(), "{state}");
    }
}

/// KR-REQ-09.16, KR-REQ-23.24: a forwarded retry whose accepted deadline has passed is still
/// answered from the journal, because a receipt outlives the freshness that admitted it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_forwarded_retry_is_answered_after_its_deadline_and_never_first_admitted() {
    let host = host().await;
    let mut daemon = controller_client(&host).await;
    let actor_envelope = |actor_id: ActorId| kr_protocol::actor::ActorEnvelope {
        actor_id,
        ingress: kr_protocol::actor::ActorIngress::LocalIpc,
        device_id: Nullable::null(),
        grant_id: Nullable::null(),
        grant_revision: Nullable::null(),
        controller_generation: ControllerGeneration::new(1),
        connection_id: kr_protocol::ids::ConnectionId::new(Uuid::from_bytes([7; 16])),
    };
    let forwarded = |deadline: u64, mutation: MutationRequest| {
        ControlFrame::Forwarded(Box::new(kr_protocol::local::ForwardedMutation {
            mutation,
            actor: actor_envelope(actor("local:501")),
            // A local caller acts under no grant, so there are no rights to narrow it by.
            grant_rights: kr_protocol::scalars::CanonicalSet::new(),
            accepted_deadline_boot_ms: U64::new(deadline),
            history: None,
            screen_basis: None,
            workflow_run_id: None,
            lease: None,
            items_readable: false,
            file_items_readable: false,
        }))
    };

    // Admitted with a live deadline, well past the present reading of the machine's clock.
    let mutation = MutationRequest {
        method: Method::SessionAttach.into(),
        params: ParamsValue::from_typed(&kr_protocol::attachment::SessionAttachParams {
            session_id: host.session_id,
            mode: kr_protocol::attachment::AttachMode::Terminal,
            claim_geometry: false,
            dimensions: Nullable::some(Dimensions::new(80, 24)),
            terminal_profile_id: Nullable::some("xterm-256color".to_owned()),
            requested: {
                let mut requested = kr_protocol::scalars::CanonicalSet::new();
                requested.insert(kr_protocol::attachment::AttachmentCapability::ObserveTerminal);
                requested
            },
        })
        .expect("encodes"),
        ..close_mutation(
            &daemon,
            &host,
            DEFAULT_MUTATION_TTL.get(),
            ParamsValue::empty(),
        )
    };
    let live = kr_ipc::clock::boot_elapsed_ms() + 120_000;
    let admitted = send_frame(&mut daemon, forwarded(live, mutation.clone())).await;
    assert!(matches!(admitted, Outcome::Ok(_)), "{admitted:?}");

    // The same mutation again, with a deadline that has already passed. The action is retained, so
    // the retry is answered rather than refused for being stale.
    let retried = send_frame(&mut daemon, forwarded(1, mutation.clone())).await;
    assert!(
        matches!(retried, Outcome::Ok(_)),
        "a retained action is answered after its deadline: {retried:?}"
    );

    // A *first* admission with the same spent deadline is refused, because there is no lifetime
    // left to admit one under.
    let first = MutationRequest {
        action_id: ActionId::new(kr_ipc::new_uuid()),
        ..mutation
    };
    let Outcome::Error(error) = send_frame(&mut daemon, forwarded(1, first)).await else {
        panic!("a first admission with no lifetime left is refused");
    };
    assert_eq!(error.code, ErrorCode::PermissionDenied);
}

/// A connection that offers to hold no outstanding mutation is refused at the handshake rather
/// than read as one that holds one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_connection_that_admits_no_mutation_is_refused_at_the_handshake() {
    let host = host().await;
    let connection = kr_ipc::endpoint::Connection::connect(&host.endpoint)
        .await
        .expect("connects");
    let (mut reader, mut writer) =
        kr_ipc::framed::split(connection, kr_protocol::frame::StreamKind::Control);
    writer
        .write_message(&ControlFrame::Hello(kr_protocol::local::LocalHello {
            offered_versions: vec![PROTOCOL_VERSION],
            build_id: build(),
            client: LocalClientKind::Cli,
            capabilities: kr_protocol::scalars::CanonicalSet::new(),
            max_receive: kr_protocol::hello::ReceiveLimits {
                max_outstanding_mutations: U64::new(0),
                ..kr_protocol::hello::ReceiveLimits::default()
            },
            origin: None,
        }))
        .await
        .expect("writes the hello");
    let frame: ControlFrame = reader.read_message().await.expect("the host answers");
    let ControlFrame::Response(response) = frame else {
        panic!("a connection that admits nothing is refused: {frame:?}");
    };
    let Outcome::Error(error) = response.outcome else {
        panic!("a connection that admits nothing is refused");
    };
    assert_eq!(error.code, ErrorCode::InvalidArgument);
}

/// KR-REQ-09.22: the protocol defaults, asserted from the one place that defines them.
#[test]
fn the_protocol_defaults_are_what_section_nine_states() {
    assert_eq!(MAX_CONTROL_FRAME_LEN, 1024 * 1024);
    assert_eq!(MAX_INPUT_FRAME_LEN, 64 * 1024);
    assert_eq!(MAX_OUTSTANDING_MUTATIONS, 8);
    assert_eq!(MAX_CONCURRENT_ATTACHMENTS, 32);
    assert_eq!(MAX_SEND_QUEUE_BYTES, 8 * 1024 * 1024);
    assert_eq!(MAX_REMOTE_DISPATCH_LEASE.get(), 5_000);
    assert_eq!(MAX_ACTION_WINDOW.get(), 300_000);

    // The frame bounds the codec enforces are the same figures, read from the same constants
    // rather than repeated beside them.
    use kr_protocol::frame::StreamKind;
    assert_eq!(StreamKind::Control.max_frame_len(), MAX_CONTROL_FRAME_LEN);
    assert_eq!(
        StreamKind::TerminalInput.max_frame_len(),
        MAX_INPUT_FRAME_LEN
    );
    // And the limits a host offers in `hello` are the same figures too.
    let offered = kr_protocol::hello::ReceiveLimits::default();
    assert_eq!(
        offered.max_control_frame_len.get(),
        MAX_CONTROL_FRAME_LEN as u64
    );
    assert_eq!(
        offered.max_input_frame_len.get(),
        MAX_INPUT_FRAME_LEN as u64
    );
    assert_eq!(
        offered.max_outstanding_mutations.get(),
        MAX_OUTSTANDING_MUTATIONS as u64
    );
    assert_eq!(
        offered.max_send_queue_bytes.get(),
        MAX_SEND_QUEUE_BYTES as u64
    );
}

/// KR-REQ-09.22: a ninth outstanding mutation is refused rather than admitted.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_ninth_outstanding_mutation_is_refused() {
    let host = host().await;
    let mut client = cli(&host).await;
    let caller = actor(&format!("local:{}", kr_ipc::paths::current_uid()));
    {
        let mut session = host.service.runtime().session();
        let journal = session.journal_mut().expect("a journal");
        // Eight intents this host accepted and has not settled. That is what a worker holds after
        // it restarted with admitted intents that were never dispatched.
        for index in 0..MAX_OUTSTANDING_MUTATIONS {
            let byte = u8::try_from(100 + index).expect("a small index");
            let mut held = fresh(byte, byte, byte);
            held.actor_id = caller.clone();
            journal.accept(&held).expect("an admitted intent");
        }
        assert_eq!(
            journal.outstanding(&caller).expect("reads"),
            MAX_OUTSTANDING_MUTATIONS
        );
    }
    // An ordinary mutation, which the limit bounds. The two that release capacity do not count,
    // and `the_limit_never_stops_a_caller_getting_back_under_it` is where that is proved.
    let ninth = bounded_mutation(&client, &host);
    let Outcome::Error(error) = send_mutation(&mut client, ninth).await else {
        panic!("a ninth outstanding mutation is refused");
    };
    assert_eq!(error.code, ErrorCode::QuotaExceeded);
    assert_eq!(host.service.runtime().state().as_str(), "live");

    // Settling one of them makes room again.
    {
        let mut session = host.service.runtime().session();
        let journal = session.journal_mut().expect("a journal");
        journal
            .reject(
                caller.clone(),
                action(100),
                RejectionReason::Expired,
                None,
                kr_ipc::now_ms(),
            )
            .expect("one is settled");
    }
    let again = bounded_mutation(&client, &host);
    let admitted = send_mutation(&mut client, again).await;
    assert!(matches!(admitted, Outcome::Ok(_)), "{admitted:?}");
}

/// An ordinary mutation the outstanding-mutation limit bounds.
fn bounded_mutation(client: &Client<impl Codec>, host: &Host) -> MutationRequest {
    let mut requested = kr_protocol::scalars::CanonicalSet::new();
    requested.insert(kr_protocol::attachment::AttachmentCapability::ObserveTerminal);
    MutationRequest {
        method: Method::SessionAttach.into(),
        params: ParamsValue::from_typed(&kr_protocol::attachment::SessionAttachParams {
            session_id: host.session_id,
            mode: kr_protocol::attachment::AttachMode::Terminal,
            claim_geometry: false,
            dimensions: Nullable::some(Dimensions::new(80, 24)),
            terminal_profile_id: Nullable::some("xterm-256color".to_owned()),
            requested,
        })
        .expect("encodes"),
        ..close_mutation(
            client,
            host,
            DEFAULT_MUTATION_TTL.get(),
            ParamsValue::empty(),
        )
    }
}

// ---------------------------------------------------------------------------------------------
// KR-REQ-09.15: a window that has run out admits nothing for the first time, however old it is
// ---------------------------------------------------------------------------------------------

/// KR-REQ-09.15: a window that has run out admits no request for the first time at the worker's
/// endpoint, and neither does it when a whole retention period has passed on the host's continuous
/// clock since: the request is refused and the worker records nothing for it, not even a rejected
/// intent. Expiry is read on that clock, which this host's test moves by hand; a window the host
/// issues after the expiry admits what the old one does not.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_expired_window_first_admits_nothing_at_the_endpoint_even_after_retention() {
    use kr_transport::clock::ManualClock;

    let clock = ManualClock::new();
    let host = host_on(
        |_| {},
        |_| kr_worker::action::time::TimeSources::system(),
        Some(Arc::new(clock.clone())),
    )
    .await;
    let mut client = cli(&host).await;
    let window = client.action_window().action_window_id.clone();
    let recorded = || -> i64 {
        rusqlite::Connection::open_with_flags(
            &host.journal_path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .expect("opens the journal")
        .query_row("SELECT COUNT(*) FROM receipts", [], |row| row.get(0))
        .expect("counts the receipts")
    };
    let before = recorded();

    // The window runs out, and a request under it is refused now and once a day across the whole
    // retention period: retention keeps receipts, and a window is not a receipt.
    let one_day = std::time::Duration::from_secs(24 * 60 * 60);
    let retention = std::time::Duration::from_millis(DEDUPLICATION_RETENTION.get());
    clock.advance(std::time::Duration::from_millis(
        MAX_ACTION_WINDOW.get() + 1_000,
    ));
    let mut elapsed = std::time::Duration::ZERO;
    loop {
        let request = MutationRequest {
            action_window_id: window.clone(),
            ..close_mutation(
                &client,
                &host,
                DEFAULT_MUTATION_TTL.get(),
                ParamsValue::empty(),
            )
        };
        let Outcome::Error(error) = send_mutation(&mut client, request).await else {
            panic!("an expired window first-admitted a request {elapsed:?} after it ran out");
        };
        assert_eq!(error.code, ErrorCode::PermissionDenied);
        if elapsed >= retention {
            break;
        }
        clock.advance(one_day);
        elapsed += one_day;
    }
    assert_eq!(
        host.service.runtime().state().as_str(),
        "live",
        "nothing was done for a request that was never admitted"
    );
    assert_eq!(
        recorded(),
        before,
        "an expired window first-admitted a request: the worker recorded an intent for it"
    );

    // The control: a window the host issued after the expiry admits the same request, and the
    // worker records it.
    let mut later = cli(&host).await;
    let request = close_mutation(
        &later,
        &host,
        DEFAULT_MUTATION_TTL.get(),
        ParamsValue::empty(),
    );
    let admitted = send_mutation(&mut later, request).await;
    assert!(matches!(admitted, Outcome::Ok(_)), "{admitted:?}");
    assert_eq!(recorded(), before + 1);
}

// ---------------------------------------------------------------------------------------------
// KR-REQ-09.19: the platform time adapter
// ---------------------------------------------------------------------------------------------

/// KR-REQ-09.19: the adapter reads this machine's own time service, and records the source, the
/// status and a bounded uncertainty rather than an invented certainty.
#[test]
fn the_platform_time_adapter_reads_this_machines_own_time_service() {
    let reading = PlatformTimeAdapter::new().read();
    // What the machine's service answered, so that a log of this case shows it: a case that
    // accepts every status would otherwise pass without saying whether the service answered.
    println!(
        "the platform time adapter read: platform {}, interface {}, source {}, status {}, \
         uncertainty {:?} us, qualified {}",
        reading.platform,
        reading.api,
        reading.source.as_str(),
        reading.status.as_str(),
        reading.uncertainty_us.as_ref().map(|bound| bound.get()),
        reading.is_qualified(),
    );
    assert_eq!(reading.platform, platform_name());
    assert!(
        matches!(reading.platform.as_str(), "macos" | "linux" | "windows"),
        "this build qualifies three platforms and names anything else as unqualified: {}",
        reading.platform
    );
    assert!(
        reading.api == "ntp_adjtime(2)" || reading.api == "w32tm /query /status",
        "the reading names the interface it came from: {}",
        reading.api
    );
    assert!(TimeSyncSource::ALL.contains(&reading.source));
    assert!(TimeSyncStatus::ALL.contains(&reading.status));
    assert!(reading.wall_clock_ms.get() > 0);
    match reading.status {
        TimeSyncStatus::Unavailable => {
            assert!(
                reading.uncertainty_us.as_ref().is_none(),
                "a reading that could not be taken carries no bound"
            );
            assert!(!reading.is_qualified());
        }
        _ => {
            // Whatever the machine says, a qualified reading has to have a bound: nothing here
            // reports a synchronised clock with no statement of how wrong it may be.
            if reading.is_qualified() {
                assert!(reading.uncertainty_us.as_ref().is_some());
                assert!(
                    reading.uncertainty_us.as_ref().expect("a bound").get()
                        <= MAX_TRUSTED_UNCERTAINTY_US
                );
                assert!(reading.source.is_disciplined());
            }
        }
    }
}

/// KR-REQ-09.19: every recorded platform reading classifies the way `fixtures/time/adapter.json`
/// states, for all three platforms, from one classifier.
#[test]
fn every_recorded_platform_reading_classifies_the_way_the_fixture_states() {
    let path =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/time/adapter.json");
    let text = std::fs::read_to_string(&path).expect("the time fixture is committed");
    let fixture: serde_json::Value = serde_json::from_str(&text).expect("the fixture parses");
    assert_eq!(fixture["version"], 1);
    assert_eq!(
        fixture["bounds"]["max_trusted_uncertainty_us"].as_u64(),
        Some(MAX_TRUSTED_UNCERTAINTY_US)
    );
    assert_eq!(
        fixture["bounds"]["max_wall_clock_rollback_ms"].as_u64(),
        Some(MAX_WALL_CLOCK_ROLLBACK_MS)
    );

    let stamp = TimestampMs::new(1_700_000_000_000);
    let platforms = fixture["platforms"]
        .as_array()
        .expect("the fixture lists platforms");
    let mut named = Vec::new();
    let mut cases = 0_usize;
    for platform in platforms {
        let name = platform["platform"].as_str().expect("a platform name");
        let api = platform["api"].as_str().expect("an interface name");
        named.push(name.to_owned());
        for case in platform["cases"].as_array().expect("cases") {
            cases += 1;
            let reading = if let Some(raw) = case.get("raw") {
                classify_unix(
                    name,
                    api,
                    UnixTimex {
                        time_state: i32::try_from(
                            raw["time_state"].as_i64().expect("a time state"),
                        )
                        .expect("a small state"),
                        status: i32::try_from(raw["status"].as_i64().expect("a status word"))
                            .expect("a status word"),
                        maxerror_us: raw["maxerror_us"].as_i64().expect("a bound"),
                        esterror_us: raw["esterror_us"].as_i64().expect("an estimate"),
                    },
                    stamp,
                )
            } else {
                classify_windows(
                    name,
                    api,
                    case["report"].as_str().expect("a service report"),
                    stamp,
                )
            };
            let expect = &case["expect"];
            let label = case["name"].as_str().unwrap_or("a case");
            assert_eq!(
                reading.source.as_str(),
                expect["source"].as_str().expect("an expected source"),
                "{name}: {label}"
            );
            assert_eq!(
                reading.status.as_str(),
                expect["status"].as_str().expect("an expected status"),
                "{name}: {label}"
            );
            assert_eq!(
                reading.uncertainty_us.as_ref().map(|bound| bound.get()),
                expect["uncertainty_us"].as_u64(),
                "{name}: {label}"
            );
            if let Some(estimate) = expect.get("estimated_error_us").and_then(|v| v.as_u64()) {
                assert_eq!(
                    reading.estimated_error_us.as_ref().map(|bound| bound.get()),
                    Some(estimate),
                    "{name}: {label}"
                );
            }
            assert_eq!(
                reading.is_qualified(),
                expect["qualified"].as_bool().expect("a qualification"),
                "{name}: {label}"
            );
        }
    }
    assert_eq!(named, vec!["macos", "linux", "windows"]);
    assert!(cases >= 12, "the fixture covers each platform's states");
    assert!(
        named.contains(&platform_name().to_owned()),
        "this machine's platform is one the fixture records"
    );
}

/// KR-REQ-09.19: automatic retrust needs qualified evidence from the configured host time
/// authority; otherwise the owner retrusts explicitly, and an ordinary paired peer never can.
#[test]
fn retrust_needs_the_host_time_authority_or_the_owner_and_never_a_paired_peer() {
    let qualified = classify_unix(
        "macos",
        "ntp_adjtime(2)",
        UnixTimex {
            time_state: kr_worker::action::adapter::unix_model::TIME_OK,
            status: kr_worker::action::adapter::unix_model::STA_PLL,
            maxerror_us: 62_192,
            esterror_us: 500,
        },
        TimestampMs::new(1_700_000_000_000),
    );
    assert!(
        RetrustEvidence::HostTimeAuthority {
            authority: "time.example".to_owned(),
            reading: qualified,
        }
        .qualifies_for("time.example")
        .is_ok()
    );

    let unsynchronised = classify_unix(
        "linux",
        "ntp_adjtime(2)",
        UnixTimex {
            time_state: kr_worker::action::adapter::unix_model::TIME_ERROR,
            status: kr_worker::action::adapter::unix_model::STA_UNSYNC,
            maxerror_us: 16_000_000,
            esterror_us: 16_000_000,
        },
        TimestampMs::new(1_700_000_000_000),
    );
    assert!(
        RetrustEvidence::HostTimeAuthority {
            authority: "time.example".to_owned(),
            reading: unsynchronised,
        }
        .qualifies_for("time.example")
        .is_err(),
        "an authority that cannot say what the time is is not evidence"
    );

    assert!(
        RetrustEvidence::OwnerRetrust {
            action_digest: Digest256::from_bytes([7; 32]),
        }
        .qualifies_for("time.example")
        .is_ok()
    );
    assert!(
        RetrustEvidence::PairedPeer {
            device_id: kr_protocol::ids::DeviceId::new(Uuid::from_bytes([5; 16])),
        }
        .qualifies_for("time.example")
        .is_err(),
        "an ordinary paired peer's clock is not a trusted time authority"
    );
}

// ---------------------------------------------------------------------------------------------
// KR-REQ-09.20, 09.23: the raw input stream and a slow client
// ---------------------------------------------------------------------------------------------

/// KR-REQ-09.20: every input frame carries the lease epoch and an increasing sequence on this
/// connection's own stream, and nothing about a keystroke is journalled.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_input_frame_carries_the_epoch_and_an_increasing_sequence_on_one_connection() {
    let host = host().await;
    let mut client = cli(&host).await;
    let attachment = attach(&mut client, &host).await;
    let epoch = acquire(&mut client, &host, attachment).await;

    for sequence in 0..3_u64 {
        let result = write_input(&mut client, &host, attachment, epoch, sequence, b"a")
            .await
            .expect("an in-order write is accepted");
        assert_eq!(result.sequence.get(), sequence);
    }

    // A sequence that has already been consumed does not follow, so it is refused rather than
    // applied twice. Its own position is what the refusal names.
    for replayed in [0_u64, 1, 2] {
        let error = write_input(&mut client, &host, attachment, epoch, replayed, b"a")
            .await
            .expect_err("a consumed sequence is refused");
        assert_eq!(error.code, ErrorCode::InvalidArgument, "{replayed}");
        assert!(
            error.message.contains("does not follow"),
            "{replayed}: {}",
            error.message
        );
    }

    // A stale epoch is refused and never acquires the lease implicitly.
    let stale = kr_protocol::ids::InputLeaseEpoch::new(epoch.get().saturating_sub(1));
    let error = write_input(&mut client, &host, attachment, stale, 3, b"a")
        .await
        .expect_err("a stale epoch is refused");
    assert_eq!(error.code, ErrorCode::LeaseLost);

    // Nothing a keystroke did is in the journal: input is a stream, not a mutation. The two
    // receipts here are the attachment and the lease, which are mutations; neither is a keystroke.
    let mut session = host.service.runtime().session();
    let journal = session.journal_mut().expect("a journal");
    assert_eq!(
        journal.len().expect("reads"),
        2,
        "the attach and the acquire leave receipts; the three writes leave none"
    );
}

/// KR-REQ-09.20: a reconnection acquires a new stream identity and discards what the old one had
/// not delivered, rather than replaying it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_reconnect_discards_unsent_keystrokes_rather_than_replaying_them() {
    let host = host().await;
    let mut first = cli(&host).await;
    let attachment = attach(&mut first, &host).await;
    let epoch = acquire(&mut first, &host, attachment).await;
    write_input(&mut first, &host, attachment, epoch, 0, b"x")
        .await
        .expect("the holder writes");

    // The client goes away and comes back. Its new attachment takes the lease, which advances the
    // epoch, and the new stream starts at sequence zero rather than continuing the old one.
    drop(first);
    let mut second = cli(&host).await;
    let reattached = attach(&mut second, &host).await;
    let next = acquire(&mut second, &host, reattached).await;
    assert!(
        next.get() > epoch.get(),
        "a reconnection acquires a new stream identity"
    );

    let error = write_input(&mut second, &host, reattached, next, 1, b"y")
        .await
        .expect_err("the new stream starts at zero rather than continuing the old positions");
    assert_eq!(error.code, ErrorCode::InvalidArgument);
    write_input(&mut second, &host, reattached, next, 0, b"y")
        .await
        .expect("the new stream's first position is accepted");

    // And the old stream cannot write again, so nothing it held is replayed. Its attachment went
    // with its connection, which is a stronger answer than a lost lease: there is no longer an
    // attachment for the old position to belong to.
    let error = write_input(&mut second, &host, attachment, epoch, 1, b"z")
        .await
        .expect_err("the previous stream identity is gone");
    assert_eq!(error.code, ErrorCode::AmbiguousAttachment);

    // The epoch it held is not the current one either, so even an attachment that survived a
    // reconnection could not continue the old stream.
    let survivor = attach(&mut second, &host).await;
    let error = write_input(&mut second, &host, survivor, epoch, 0, b"z")
        .await
        .expect_err("the previous epoch is invalid at once");
    assert_eq!(error.code, ErrorCode::LeaseLost);
}

// ---------------------------------------------------------------------------------------------
// KR-REQ-09.20: the connection identity of the input stream
// ---------------------------------------------------------------------------------------------

/// KR-REQ-09.20, the connection identity of the input stream: the lease record names the
/// connection that holds it, and a client that comes back as a connection of its own takes the
/// lease with another identity, a later epoch and a sequence that starts again at zero. It takes
/// the lease while the first connection still holds it, as a host that has not yet counted the
/// first connection gone sees it, and the record is read in the answer to the acquisition and from
/// the worker's own lease. When the first connection then goes, and the worker has taken its
/// attachment away, the lease still names the second and the second's first input is accepted.
/// Not shown here: that the old stream's unsent keystrokes are discarded, which the case above
/// shows.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_lease_names_the_connection_that_holds_it_and_a_reconnect_is_another() {
    let host = host().await;
    let lease_connection = |host: &Host| {
        host.service
            .runtime()
            .session()
            .lease()
            .connection_id
            .as_ref()
            .copied()
    };
    let mut first = cli(&host).await;
    let first_connection = first.acknowledgement().connection_id;
    let attachment = attach(&mut first, &host).await;
    let held = acquire_lease(&mut first, &host, attachment).await;
    assert_eq!(
        held.connection_id.as_ref(),
        Some(&first_connection),
        "the lease records the connection that took it"
    );
    for sequence in 0..2_u64 {
        write_input(&mut first, &host, attachment, held.epoch, sequence, b"a")
            .await
            .expect("an in-order write is accepted");
    }
    assert_eq!(
        lease_connection(&host),
        Some(first_connection),
        "and the worker's own lease says so too"
    );

    // The client comes back as a connection of its own while the first still holds the lease.
    let mut second = cli(&host).await;
    let second_connection = second.acknowledgement().connection_id;
    assert_ne!(
        second_connection, first_connection,
        "a reconnect is a connection identity of its own"
    );
    let reattached = attach(&mut second, &host).await;
    let next = acquire_lease(&mut second, &host, reattached).await;
    assert_eq!(
        next.connection_id.as_ref(),
        Some(&second_connection),
        "the new stream is under the new connection's identity"
    );
    assert!(
        next.epoch.get() > held.epoch.get(),
        "and under a later epoch"
    );
    assert_eq!(
        next.next_sequence.get(),
        0,
        "and starts again at sequence zero"
    );
    assert_eq!(lease_connection(&host), Some(second_connection));

    // The first connection goes. The worker takes its attachment away when it handles the end of
    // the connection, so the case waits until that attachment has left the table and only then
    // reads the lease: a read taken before the worker has handled the end would show the second
    // connection's lease whatever the end did to it. Both attachments are there until it does, so
    // the wait below ends only because the worker removed the first.
    {
        let session = host.service.runtime().session();
        let attachments = session.attachments();
        assert!(
            [attachment, reattached].iter().all(|wanted| attachments
                .iter()
                .any(|summary| summary.attachment_id == *wanted)),
            "both connections' attachments are in the worker's table before the first connection goes"
        );
    }
    drop(first);
    let gone = within(std::time::Duration::from_secs(120), || {
        let session = host.service.runtime().session();
        let attachments = session.attachments();
        attachments
            .iter()
            .all(|summary| summary.attachment_id != attachment)
            && attachments
                .iter()
                .any(|summary| summary.attachment_id == reattached)
    })
    .await;
    assert!(
        gone,
        "the worker took the first connection's attachment away and kept the second's"
    );
    assert_eq!(
        lease_connection(&host),
        Some(second_connection),
        "the first connection going leaves the lease with the second"
    );
    write_input(&mut second, &host, reattached, next.epoch, 0, b"b")
        .await
        .expect("the new stream's first position is accepted once the first connection is gone");
}

async fn attach(client: &mut Client<impl Codec>, host: &Host) -> kr_protocol::ids::AttachmentId {
    let mut requested = kr_protocol::scalars::CanonicalSet::new();
    requested.insert(kr_protocol::attachment::AttachmentCapability::ObserveTerminal);
    requested.insert(kr_protocol::attachment::AttachmentCapability::Input);
    let outcome = client
        .mutate(
            Method::SessionAttach,
            ActionId::new(kr_ipc::new_uuid()),
            target(host),
            &kr_protocol::attachment::SessionAttachParams {
                session_id: host.session_id,
                mode: kr_protocol::attachment::AttachMode::Terminal,
                claim_geometry: false,
                dimensions: Nullable::some(Dimensions::new(80, 24)),
                terminal_profile_id: Nullable::some("xterm-256color".to_owned()),
                requested,
            },
        )
        .await
        .expect("reaches the worker")
        .expect("the attachment is accepted");
    let result: kr_protocol::attachment::SessionAttachResult = outcome.to_typed().expect("decodes");
    result.attachment.attachment_id
}

async fn acquire(
    client: &mut Client<impl Codec>,
    host: &Host,
    attachment_id: kr_protocol::ids::AttachmentId,
) -> kr_protocol::ids::InputLeaseEpoch {
    acquire_lease(client, host, attachment_id).await.epoch
}

/// Takes the input lease and returns the lease record the worker answers with.
async fn acquire_lease(
    client: &mut Client<impl Codec>,
    host: &Host,
    attachment_id: kr_protocol::ids::AttachmentId,
) -> kr_protocol::input::InputLeaseState {
    let outcome = client
        .mutate(
            Method::InputAcquire,
            ActionId::new(kr_ipc::new_uuid()),
            target(host),
            &kr_protocol::input::InputAcquireParams {
                session_id: host.session_id,
                attachment_id,
                expected_epoch: Nullable::null(),
            },
        )
        .await
        .expect("reaches the worker")
        .expect("the lease is acquired");
    let result: kr_protocol::input::InputAcquireResult = outcome.to_typed().expect("decodes");
    result.lease
}

async fn write_input(
    client: &mut Client<impl Codec>,
    host: &Host,
    attachment_id: kr_protocol::ids::AttachmentId,
    epoch: kr_protocol::ids::InputLeaseEpoch,
    sequence: u64,
    bytes: &[u8],
) -> std::result::Result<kr_protocol::input::InputWriteResult, kr_protocol::error::ProtocolError> {
    client
        .request(
            Method::InputWrite,
            &kr_protocol::input::InputWriteParams {
                session_id: host.session_id,
                attachment_id,
                epoch,
                sequence: kr_protocol::ids::InputSequence::new(sequence),
                input: kr_protocol::input::InputContent::Bytes {
                    bytes: kr_protocol::scalars::Bytes::new(bytes.to_vec()),
                },
            },
        )
        .await
        .expect("reaches the worker")
        .map(|value| value.to_typed().expect("decodes"))
}

// ---------------------------------------------------------------------------------------------
// KR-REQ-09.23: the bound on an input batch
// ---------------------------------------------------------------------------------------------

/// KR-REQ-09.23: an input batch beyond the frame bound is refused rather than truncated, so the
/// parser is never told about bytes the host decided not to carry.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_input_batch_beyond_the_frame_bound_is_refused_rather_than_truncated() {
    let host = host().await;
    let mut client = cli(&host).await;
    let attachment = attach(&mut client, &host).await;
    let epoch = acquire(&mut client, &host, attachment).await;
    let oversized = vec![b'a'; MAX_INPUT_FRAME_LEN + 1];
    let error = write_input(&mut client, &host, attachment, epoch, 0, &oversized)
        .await
        .expect_err("a batch beyond the input frame bound is refused");
    assert_eq!(error.code, ErrorCode::InvalidArgument);
    assert!(
        error.message.contains(&MAX_INPUT_FRAME_LEN.to_string()),
        "the refusal names the bound: {}",
        error.message
    );
}

// ---------------------------------------------------------------------------------------------
// KR-REQ-09.14, 09.17, 09.18: the host's own time contract, while it is live
// ---------------------------------------------------------------------------------------------

/// Writes a record into `path` that a host which ran thirty days ago would have left.
///
/// Two things make it collectable: its wall-clock stamp is past the retention period, and it reads
/// as an earlier run's, which is what a thirty-day-old record always is. The windows that could
/// have admitted it live in the memory of a host that has restarted since.
fn record_from_an_earlier_run(path: &std::path::Path, action: u8) {
    let mut journal = Journal::open(path).expect("a journal");
    journal
        .accept(&at(action, action, action, TimestampMs::new(1_000)))
        .expect("an intent from an earlier run");
    rusqlite::Connection::open(path)
        .expect("the same database")
        .execute(
            "UPDATE receipts SET created_boot = NULL, created_continuous_ms = NULL",
            [],
        )
        .expect("the record reads as an earlier run's");
}

/// Writes down that this host's owner confirmed its wall clock.
///
/// Retention is expiry-based collection, and the host time contract stops that while the wall clock
/// cannot be proved. Whether *this machine's* clock is provable is not what a collection test is
/// about, and it differs by machine: a macOS host disciplined by `timed` qualifies, while a Linux
/// continuous-integration runner reports `ntp_adjtime(2)` with neither a discipline flag nor an
/// unsynchronised one - a clock somebody set that nothing claims to be keeping - which this
/// contract reads as unproved however small the kernel's error bound happens to be. A test that
/// inherited that from the machine would pass on one and fail on the other while the code under it
/// behaved identically.
///
/// So a collection test says what it needs instead: a host whose owner confirmed its clock, which
/// is the route section 9 leaves open to a host with no configured time authority. It is written
/// into the journal rather than asked for afterwards because the first maintenance tick runs the
/// moment the host comes up, and it survives every later observation precisely because the
/// confirmation is the owner's.
fn owner_confirmed_clock(path: &std::path::Path) {
    let mut journal = Journal::open(path).expect("a journal");
    journal
        .record_host_time(&HostTimeState {
            checkpoint: Nullable::null(),
            trust: WallClockTrust::Trusted,
            owner_confirmed: true,
            proven: Nullable::null(),
            tombstones: Vec::new(),
        })
        .expect("the owner's confirmation is written down");
}

/// What this host's time contract says about its wall clock, for a message that has to explain a
/// collection that did not run.
fn clock_state(session: &Session) -> String {
    let time = session.time();
    format!(
        "{:?}, may_collect_expired={}, reading={:?}",
        time.trust(),
        time.may_collect_expired(),
        time.checkpoint().map(|checkpoint| checkpoint.reading)
    )
}

/// Waits for `condition` to hold, and says whether it did.
async fn within(timeout: std::time::Duration, mut condition: impl FnMut() -> bool) -> bool {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        if condition() {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
}

/// KR-REQ-09.14: a live host collects records past the retention period on its own, and on a
/// schedule rather than on a caller's request.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_live_host_collects_records_past_the_retention_period_on_its_own() {
    // Nothing in this test asks the host to collect anything. The record is there before the
    // session opens, and what removes it is the host's own maintenance while it serves.
    let host = host_prepared(|path| {
        record_from_an_earlier_run(path, 40);
        owner_confirmed_clock(path);
    })
    .await;
    let gone = within(std::time::Duration::from_secs(10), || {
        host.service
            .runtime()
            .session()
            .journal()
            .expect("a journal")
            .len()
            .expect("reads")
            == 0
    })
    .await;
    assert!(
        gone,
        "a live host collects what the retention period covers; this host's clock is {}",
        clock_state(&host.service.runtime().session())
    );

    // And it is a schedule, not something every request drags along: a second record that arrives
    // after the collection has run is still there, because the next collection is an interval
    // away rather than one mutation away.
    {
        let mut session = host.service.runtime().session();
        let journal = session.journal_mut().expect("a journal");
        journal
            .accept(&at(41, 41, 41, TimestampMs::new(2_000)))
            .expect("a second record from an earlier run");
    }
    let mut client = cli(&host).await;
    let refused = close_mutation(&client, &host, 0, ParamsValue::empty());
    let refused = send_mutation(&mut client, refused).await;
    assert!(matches!(refused, Outcome::Error(_)), "a zero lifetime");
    assert_eq!(
        host.service
            .runtime()
            .session()
            .journal()
            .expect("a journal")
            .len()
            .expect("reads"),
        2,
        "collection runs on the host's interval rather than on a mutation's back"
    );
}

/// KR-REQ-09.18: a host whose recorded clock cannot be proved stops collecting and keeps serving.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_clock_that_cannot_be_proved_stops_collection_and_not_the_session() {
    // The state a host wrote down in an earlier boot, having proved its wall clock had reached a
    // point thirty days beyond what this one reads. Time does not go backwards, so the only
    // reading of that is a clock this host cannot prove: section 9 marks trust unresolved and
    // stops expiry-based collection, and leaves everything bounded by this boot's continuous
    // clock working.
    let host = host_prepared(|path| {
        record_from_an_earlier_run(path, 42);
        let future = kr_ipc::now_ms().get() + 30 * 86_400_000;
        let state = kr_protocol::action::HostTimeState {
            checkpoint: Nullable::null(),
            trust: kr_protocol::action::WallClockTrust::Trusted,
            owner_confirmed: false,
            proven: Nullable::some(kr_protocol::action::ProvenWallClock {
                boot_identity: kr_protocol::identity::BootIdentity {
                    source: kr_protocol::identity::BootIdentitySource::MacosBootSessionUuid,
                    value: kr_protocol::scalars::Bytes::new(vec![9; 16]),
                },
                wall_clock_ms: TimestampMs::new(future),
                continuous_ms: U64::new(0),
            }),
            tombstones: Vec::new(),
        };
        Journal::open(path)
            .expect("a journal")
            .record_host_time(&state)
            .expect("the recorded state");
    })
    .await;

    // The clock is unresolved, and it was the host's own observation that decided that.
    let unresolved = within(std::time::Duration::from_secs(10), || {
        host.service.runtime().session().time().trust()
            == kr_protocol::action::WallClockTrust::Unresolved
    })
    .await;
    assert!(unresolved, "a clock behind what was proved is not evidence");
    assert!(
        !host
            .service
            .runtime()
            .session()
            .time()
            .may_collect_expired()
    );
    assert_eq!(
        host.service
            .runtime()
            .session()
            .journal()
            .expect("a journal")
            .len()
            .expect("reads"),
        1,
        "collecting against a clock this host cannot prove is how a rollback deletes what had \
         not expired"
    );

    // And the session still serves. A fresh action is bounded by this boot's continuous clock,
    // which nothing about the wall clock bears on, so it is admitted and applied as usual.
    let mut client = cli(&host).await;
    let attach = bounded_mutation(&client, &host);
    let attached = send_mutation(&mut client, attach).await;
    assert!(
        matches!(attached, Outcome::Ok(_)),
        "an unresolved wall clock does not stop a fresh action: {attached:?}"
    );

    // What the host observed is written down, so a restart does not start by trusting the clock
    // this one rejected.
    let row: Vec<u8> = rusqlite::Connection::open(&host.journal_path)
        .expect("the same database")
        .query_row("SELECT state FROM host_time WHERE id = 1", [], |row| {
            row.get(0)
        })
        .expect("the recorded state");
    let state: kr_protocol::action::HostTimeState =
        kr_cbor::from_canonical_slice(&row, &kr_cbor::Limits::DEFAULT).expect("decodes");
    assert_eq!(state.trust, kr_protocol::action::WallClockTrust::Unresolved);
}

// ---------------------------------------------------------------------------------------------
// What a restarted host reads back of its clocks: the case below names its own row
// ---------------------------------------------------------------------------------------------

/// KR-REQ-09.17: what a host writes down about its clocks is what the next one reads back.
#[test]
fn a_restarted_host_reads_back_what_it_recorded_about_its_clocks() {
    let temp = kr_ipc::testing::TempHost::create();
    let environment = temp.environment();
    let session_id = SessionId::new(kr_ipc::new_uuid());
    let path = environment.journal_database(session_id);
    std::fs::create_dir_all(path.parent().expect("a parent")).expect("the journal directory");

    let first = Session::open(session_config(&environment, session_id)).expect("opens");
    let recorded = first.time().checkpoint().expect("a checkpoint");
    let trust = first.time().trust();
    drop(first);

    // The row is there, written by the session that took the mark rather than by anything a
    // caller asked for.
    let row: Vec<u8> = rusqlite::Connection::open(&path)
        .expect("the same database")
        .query_row("SELECT state FROM host_time WHERE id = 1", [], |row| {
            row.get(0)
        })
        .expect("the recorded state");
    let state: kr_protocol::action::HostTimeState =
        kr_cbor::from_canonical_slice(&row, &kr_cbor::Limits::DEFAULT).expect("decodes");
    assert_eq!(state.trust, trust);
    assert_eq!(
        state
            .checkpoint
            .as_ref()
            .map(|mark| mark.reading.platform.as_str()),
        Some(platform_name())
    );

    // A second host on the same journal starts from what the first one wrote rather than from
    // whatever its own clock happens to say.
    let second = Session::open(session_config(&environment, session_id)).expect("reopens");
    assert_eq!(second.time().trust(), trust);
    let restored = second.time().checkpoint().expect("a checkpoint");
    assert_eq!(restored.boot_identity, recorded.boot_identity);
}

// ---------------------------------------------------------------------------------------------
// KR-REQ-09.17, 09.18: a worker that runs for weeks on a continuous clock nothing corrects
// ---------------------------------------------------------------------------------------------

const AN_HOUR: std::time::Duration = std::time::Duration::from_secs(3_600);
const THIRTY_DAYS: std::time::Duration = std::time::Duration::from_secs(30 * 86_400);

/// A machine whose wall clock its time service keeps and whose continuous clock nothing keeps, so
/// the continuous clock runs a few parts per million fast against it.
///
/// Windows counts continuous time from an oscillator the time service never corrects, and so does
/// the daemon's own clock on macOS (`mach_continuous_time`); the clock the worker reads on macOS
/// keeps the wall clock's pace. A real clock cannot be made fast, so the three clocks the worker's
/// contract reads are driven by hand, and everything else about the worker is real: its session,
/// its journal and its restart.
struct DriftingMachine {
    continuous: kr_ipc::clock::ManualSharedClock,
    active: kr_worker::action::time::ManualActiveClock,
    wall: kr_worker::action::time::ManualWallClock,
    /// What the platform's time service says, which a test can change.
    adapter: kr_worker::action::adapter::RecordedTimeAdapter,
    ppm: u64,
}

impl DriftingMachine {
    fn fast_by(ppm: u64) -> Self {
        let synchronised = classify_unix(
            "macos",
            "ntp_adjtime(2)",
            UnixTimex {
                time_state: kr_worker::action::adapter::unix_model::TIME_OK,
                status: kr_worker::action::adapter::unix_model::STA_PLL,
                maxerror_us: 62_192,
                esterror_us: 500,
            },
            TimestampMs::new(1_700_000_000_000),
        );
        Self {
            continuous: kr_ipc::clock::ManualSharedClock::new(),
            active: kr_worker::action::time::ManualActiveClock::new(),
            wall: kr_worker::action::time::ManualWallClock::new(1_700_000_000_000),
            adapter: kr_worker::action::adapter::RecordedTimeAdapter::new(synchronised),
            ppm,
        }
    }

    fn sources(&self) -> kr_worker::action::time::TimeSources {
        kr_worker::action::time::TimeSources {
            continuous: Arc::new(self.continuous.clone()),
            active: Arc::new(self.active.clone()),
            wall: Arc::new(self.wall.clone()),
            adapter: Arc::new(self.adapter.clone()),
            floor: None,
        }
    }

    /// The platform's time service stops keeping the clock: it reports nothing it can vouch for.
    fn time_service_stops(&self) {
        self.adapter.set(kr_worker::action::adapter::unavailable(
            "macos",
            "ntp_adjtime(2)",
            TimestampMs::new(1_700_000_000_000),
        ));
    }

    /// The clocks as [`Self::sources`] gives them, with the host's clock floor mapped.
    fn sources_on(
        &self,
        floor: &Arc<kr_ipc::floor::SharedFloor>,
    ) -> kr_worker::action::time::TimeSources {
        kr_worker::action::time::TimeSources {
            floor: Some(Arc::clone(floor)),
            ..self.sources()
        }
    }

    /// The owner establishes the host's clock at what this machine reads now, as the daemon
    /// publishes it in the floor.
    fn owner_establishes(&self, floor: &kr_ipc::floor::SharedFloor) {
        use kr_ipc::clock::SharedClock as _;
        use kr_worker::action::time::WallClock as _;
        floor.establish(self.wall.now_ms().get(), self.continuous.boot_elapsed_ms());
    }

    /// The daemon states its record's confirmation again at what this machine reads now.
    fn daemon_restates(&self, floor: &kr_ipc::floor::SharedFloor) {
        use kr_ipc::clock::SharedClock as _;
        use kr_worker::action::time::WallClock as _;
        assert!(floor.restate(self.wall.now_ms().get(), self.continuous.boot_elapsed_ms()));
    }

    /// The machine runs awake for `duration`: the wall clock counts it, the other two count it
    /// fast.
    fn runs(&self, duration: std::time::Duration) {
        let millis = u64::try_from(duration.as_millis()).expect("a duration in milliseconds");
        let counted = std::time::Duration::from_millis(millis + millis * self.ppm / 1_000_000);
        self.continuous.advance(counted);
        self.active.advance(counted);
        self.wall.advance(duration);
    }

    /// The wall clock is stepped back by `by`, and nothing else moves.
    fn steps_back(&self, by: std::time::Duration) {
        use kr_worker::action::time::WallClock as _;
        let by = u64::try_from(by.as_millis()).expect("a duration in milliseconds");
        self.wall.set(self.wall.now_ms().get() - by);
    }
}

/// A journal that holds one record past the retention period, for a worker to collect or not.
fn a_journal_with_a_record_past_retention() -> (
    kr_ipc::testing::TempHost,
    kr_ipc::paths::EnvironmentPaths,
    SessionId,
) {
    let temp = kr_ipc::testing::TempHost::create();
    let environment = temp.environment();
    let session_id = SessionId::new(kr_ipc::new_uuid());
    let path = environment.journal_database(session_id);
    std::fs::create_dir_all(path.parent().expect("a parent")).expect("the journal directory");
    record_from_an_earlier_run(&path, 70);
    (temp, environment, session_id)
}

/// Starts a worker on `session_id`'s journal that reads `machine`'s clocks.
fn a_worker_on(
    machine: &DriftingMachine,
    environment: &kr_ipc::paths::EnvironmentPaths,
    session_id: SessionId,
) -> Session {
    Session::open(SessionConfig {
        time: machine.sources(),
        ..session_config(environment, session_id)
    })
    .expect("opens")
}

/// Starts a worker on `session_id`'s journal that reads `machine`'s clocks and maps `floor`.
fn a_worker_on_floor(
    machine: &DriftingMachine,
    floor: &Arc<kr_ipc::floor::SharedFloor>,
    environment: &kr_ipc::paths::EnvironmentPaths,
    session_id: SessionId,
) -> Session {
    Session::open(SessionConfig {
        time: machine.sources_on(floor),
        ..session_config(environment, session_id)
    })
    .expect("opens")
}

/// Thirty days pass, and the worker looks at its clocks every hour, as its maintenance does
/// (every minute in a live host).
fn thirty_days_looking_every_hour(session: &mut Session, machine: &DriftingMachine) {
    for _ in 0..(THIRTY_DAYS.as_secs() / AN_HOUR.as_secs()) {
        machine.runs(AN_HOUR);
        session.observe_time();
    }
}

/// KR-REQ-09.17: a continuous clock that runs 50 parts per million fast, which the time service
/// never corrects, costs a worker that runs for weeks no trust in its wall clock, so it goes on
/// collecting what retention covers.
#[test]
fn a_continuous_clock_running_fast_costs_a_worker_that_runs_for_weeks_no_trust() {
    // Looking every hour, and not looking until the end: the worst case for a clock that drifts,
    // because nothing renews the point the drift is measured from.
    for every_hour in [true, false] {
        let (_temp, environment, session_id) = a_journal_with_a_record_past_retention();
        let machine = DriftingMachine::fast_by(50);
        let mut session = a_worker_on(&machine, &environment, session_id);
        if every_hour {
            thirty_days_looking_every_hour(&mut session, &machine);
        } else {
            machine.runs(THIRTY_DAYS);
        }
        session.observe_time();
        assert_eq!(
            session.time().trust(),
            WallClockTrust::Trusted,
            "a healthy clock, looked at every hour: {every_hour}"
        );
        assert_eq!(
            session.collect_expired(),
            1,
            "a worker that trusts its clock collects, looked at every hour: {every_hour}"
        );
    }
}

/// KR-REQ-09.18: a rollback beyond what the rate allowance forgives still stops a worker
/// collecting, at the end of the same thirty days. Collecting on a clock that went back is how a
/// rollback deletes what had not expired.
#[test]
fn a_rollback_beyond_the_allowance_still_stops_a_worker_collecting() {
    // How far the wall clock goes back: past five seconds for a worker that looked an hour ago,
    // and past five seconds and the allowance's thirty days (about four minutes and twenty
    // seconds) for one that had not looked since the start.
    for (every_hour, rollback) in [
        (true, std::time::Duration::from_secs(10)),
        (false, std::time::Duration::from_secs(6 * 60)),
    ] {
        let (_temp, environment, session_id) = a_journal_with_a_record_past_retention();
        let machine = DriftingMachine::fast_by(50);
        let mut session = a_worker_on(&machine, &environment, session_id);
        if every_hour {
            thirty_days_looking_every_hour(&mut session, &machine);
        } else {
            machine.runs(THIRTY_DAYS);
        }
        machine.steps_back(rollback);
        session.observe_time();
        assert_eq!(
            session.time().trust(),
            WallClockTrust::Unresolved,
            "a rollback of {rollback:?}, looked at every hour: {every_hour}"
        );
        assert_eq!(session.collect_expired(), 0);
        assert_eq!(
            session.journal().expect("a journal").len().expect("reads"),
            1,
            "what retention covers is kept while the clock cannot be proved"
        );
    }
}

/// KR-REQ-09.17, 09.18: a worker that restarts after thirty days keeps neither a false distrust of
/// a healthy clock nor a rollback it missed: the one it saw before it stopped, and the one the
/// clock made while it was down.
#[test]
fn a_restarted_worker_keeps_neither_a_false_distrust_nor_a_missed_rollback() {
    let ten_seconds = std::time::Duration::from_secs(10);

    // A healthy clock stays trusted across the restart, and the restarted worker collects.
    let (_temp, environment, session_id) = a_journal_with_a_record_past_retention();
    let machine = DriftingMachine::fast_by(50);
    let mut session = a_worker_on(&machine, &environment, session_id);
    thirty_days_looking_every_hour(&mut session, &machine);
    drop(session);
    machine.runs(AN_HOUR);
    let mut session = a_worker_on(&machine, &environment, session_id);
    assert_eq!(session.time().trust(), WallClockTrust::Trusted);
    assert_eq!(session.collect_expired(), 1);

    // A rollback the worker saw is still one after it restarts, although the time service has put
    // the clock right in the meantime.
    let (_temp, environment, session_id) = a_journal_with_a_record_past_retention();
    let machine = DriftingMachine::fast_by(50);
    let mut session = a_worker_on(&machine, &environment, session_id);
    thirty_days_looking_every_hour(&mut session, &machine);
    machine.steps_back(ten_seconds);
    session.observe_time();
    assert_eq!(session.time().trust(), WallClockTrust::Unresolved);
    drop(session);
    machine.wall.advance(ten_seconds);
    let mut session = a_worker_on(&machine, &environment, session_id);
    assert_eq!(session.time().trust(), WallClockTrust::Unresolved);
    assert_eq!(session.collect_expired(), 0);

    // A rollback the clock made while the worker was down is found when it comes back.
    let (_temp, environment, session_id) = a_journal_with_a_record_past_retention();
    let machine = DriftingMachine::fast_by(50);
    let mut session = a_worker_on(&machine, &environment, session_id);
    thirty_days_looking_every_hour(&mut session, &machine);
    drop(session);
    machine.runs(AN_HOUR);
    machine.steps_back(ten_seconds);
    let mut session = a_worker_on(&machine, &environment, session_id);
    assert_eq!(session.time().trust(), WallClockTrust::Unresolved);
    assert_eq!(session.collect_expired(), 0);
    assert_eq!(
        session.journal().expect("a journal").len().expect("reads"),
        1
    );
}

/// KR-REQ-09.19: the owner's one establishment of the host's clock ends a worker's distrust too.
/// The worker saw the wall clock go back and stopped collecting; the owner then establishes the
/// host's clock, which the daemon publishes in the clock floor every worker maps; the worker's own
/// clock still agrees with what the owner established, so it trusts its clock again, collects what
/// retention covers, and keeps trusting it through the restart that follows.
#[test]
fn the_owners_establishment_of_the_host_clock_ends_a_workers_distrust() {
    let (_temp, environment, session_id) = a_journal_with_a_record_past_retention();
    let machine = DriftingMachine::fast_by(0);
    let floor = Arc::new(kr_ipc::floor::SharedFloor::in_process(0));
    let mut session = a_worker_on_floor(&machine, &floor, &environment, session_id);
    machine.runs(AN_HOUR);
    machine.steps_back(std::time::Duration::from_secs(60));
    session.observe_time();
    assert_eq!(session.time().trust(), WallClockTrust::Unresolved);
    assert_eq!(session.collect_expired(), 0);

    machine.owner_establishes(&floor);
    machine.runs(std::time::Duration::from_secs(30));
    session.observe_time();
    assert_eq!(
        session.time().trust(),
        WallClockTrust::Trusted,
        "the worker's clock agrees with what the owner established"
    );
    assert_eq!(
        session.collect_expired(),
        1,
        "a worker that trusts its clock collects what retention covers"
    );

    // What the worker wrote down is what a restart reads back: trusted, and confirmed by the owner.
    drop(session);
    let session = a_worker_on_floor(&machine, &floor, &environment, session_id);
    assert_eq!(session.time().trust(), WallClockTrust::Trusted);
    assert!(
        session.time().durable_state().0.owner_confirmed,
        "the owner is why it trusts its clock"
    );
}

/// KR-REQ-09.19: a worker that followed the owner's establishment is trusting its clock because
/// the owner confirmed it, so the platform's time service later saying nothing it can vouch for
/// does not take that back, as it does not for the daemon. Without an establishment it does: the
/// same worker, with the same service failure, distrusts its clock.
#[test]
fn a_worker_that_followed_the_owner_keeps_a_clock_its_time_service_stops_keeping() {
    let (_temp, environment, session_id) = a_journal_with_a_record_past_retention();
    let machine = DriftingMachine::fast_by(0);
    let floor = Arc::new(kr_ipc::floor::SharedFloor::in_process(0));
    let mut session = a_worker_on_floor(&machine, &floor, &environment, session_id);
    machine.runs(AN_HOUR);
    machine.owner_establishes(&floor);
    session.observe_time();
    machine.time_service_stops();
    session.observe_time();
    assert_eq!(
        session.time().trust(),
        WallClockTrust::Trusted,
        "the owner confirmed this clock"
    );

    // The control: with no establishment, the same failure of the time service is a distrust.
    let (_temp, environment, session_id) = a_journal_with_a_record_past_retention();
    let machine = DriftingMachine::fast_by(0);
    let floor = Arc::new(kr_ipc::floor::SharedFloor::in_process(0));
    let mut session = a_worker_on_floor(&machine, &floor, &environment, session_id);
    machine.runs(AN_HOUR);
    machine.time_service_stops();
    session.observe_time();
    assert_eq!(session.time().trust(), WallClockTrust::Unresolved);
}

/// KR-REQ-09.19: a worker follows an establishment once, and not when its own wall clock has been
/// stepped back since. The owner cannot speak for a rollback they did not see: the establishment
/// is spent, and the clock reading right again later does not bring it back. Only the next one
/// ends the distrust. A step forward is not held against it, as it is not held against a worker
/// that never distrusted its clock. A rollback after an establishment the worker followed stays a
/// rollback, and the clock put right again does not undo it.
#[test]
fn a_worker_follows_an_establishment_once_and_not_when_its_clock_was_stepped_back_since() {
    let an_hour = std::time::Duration::from_secs(3_600);
    let a_minute = std::time::Duration::from_secs(60);
    let (_temp, environment, session_id) = a_journal_with_a_record_past_retention();
    let machine = DriftingMachine::fast_by(0);
    let floor = Arc::new(kr_ipc::floor::SharedFloor::in_process(0));
    let mut session = a_worker_on_floor(&machine, &floor, &environment, session_id);
    machine.runs(AN_HOUR);
    machine.steps_back(a_minute);
    session.observe_time();
    assert_eq!(session.time().trust(), WallClockTrust::Unresolved);

    machine.owner_establishes(&floor);
    machine.steps_back(an_hour);
    session.observe_time();
    assert_eq!(session.time().trust(), WallClockTrust::Unresolved);
    machine.wall.advance(an_hour);
    session.observe_time();
    assert_eq!(
        session.time().trust(),
        WallClockTrust::Unresolved,
        "an establishment the worker met and could not follow is spent"
    );

    machine.runs(std::time::Duration::from_secs(1));
    machine.owner_establishes(&floor);
    session.observe_time();
    assert_eq!(session.time().trust(), WallClockTrust::Trusted);

    // A step forward after an establishment is not held against it.
    machine.runs(AN_HOUR);
    machine.steps_back(a_minute);
    session.observe_time();
    assert_eq!(session.time().trust(), WallClockTrust::Unresolved);
    machine.runs(std::time::Duration::from_secs(1));
    machine.owner_establishes(&floor);
    machine.wall.advance(an_hour);
    session.observe_time();
    assert_eq!(
        session.time().trust(),
        WallClockTrust::Trusted,
        "a clock that reads later than the owner established is not a rollback"
    );

    // A rollback after that establishment stays a rollback, and the clock put right again does not
    // undo it.
    machine.runs(AN_HOUR);
    machine.steps_back(a_minute);
    session.observe_time();
    assert_eq!(session.time().trust(), WallClockTrust::Unresolved);
    machine.wall.advance(a_minute);
    session.observe_time();
    assert_eq!(
        session.time().trust(),
        WallClockTrust::Unresolved,
        "an establishment the worker has followed is not followed again"
    );
    assert_eq!(session.collect_expired(), 0);
}

/// KR-REQ-09.19: how far behind the owner's reading a worker's clock may be and still be the clock
/// the owner established: the rollback tolerance, and the rate allowance for the time between. A
/// continuous clock running 50 parts per million fast carries the owner's reading eight and a half
/// seconds past the wall clock in two days, which the allowance covers; a step back of exactly the
/// tolerance is followed and one millisecond more is not.
#[test]
fn a_worker_follows_within_the_tolerance_and_the_rate_allowance_and_no_further() {
    let a_minute = std::time::Duration::from_secs(60);
    let distrusting = |ppm: u64| {
        let (temp, environment, session_id) = a_journal_with_a_record_past_retention();
        let machine = DriftingMachine::fast_by(ppm);
        let floor = Arc::new(kr_ipc::floor::SharedFloor::in_process(0));
        let mut session = a_worker_on_floor(&machine, &floor, &environment, session_id);
        machine.runs(AN_HOUR);
        machine.steps_back(a_minute);
        session.observe_time();
        assert_eq!(session.time().trust(), WallClockTrust::Unresolved);
        (temp, machine, floor, session)
    };

    let (_temp, machine, floor, mut session) = distrusting(50);
    machine.owner_establishes(&floor);
    machine.runs(std::time::Duration::from_secs(2 * 86_400));
    session.observe_time();
    assert_eq!(
        session.time().trust(),
        WallClockTrust::Trusted,
        "eight and a half seconds of a fast continuous clock are inside the allowance"
    );

    let (_temp, machine, floor, mut session) = distrusting(0);
    machine.owner_establishes(&floor);
    machine.steps_back(std::time::Duration::from_millis(5_000));
    session.observe_time();
    assert_eq!(session.time().trust(), WallClockTrust::Trusted);

    let (_temp, machine, floor, mut session) = distrusting(0);
    machine.owner_establishes(&floor);
    machine.steps_back(std::time::Duration::from_millis(5_001));
    session.observe_time();
    assert_eq!(
        session.time().trust(),
        WallClockTrust::Unresolved,
        "one millisecond more than the tolerance is a clock the owner did not establish"
    );
}

/// A wall clock that, once armed, runs a closure right after the next reading it gives: how a
/// test moves the world between a worker's reading of its clock and what the worker does next.
struct WallThatMovesAfterItsNextReading {
    inner: kr_worker::action::time::ManualWallClock,
    after: std::sync::Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl std::fmt::Debug for WallThatMovesAfterItsNextReading {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("WallThatMovesAfterItsNextReading")
    }
}

impl kr_worker::action::time::WallClock for WallThatMovesAfterItsNextReading {
    fn now_ms(&self) -> TimestampMs {
        let reading = self.inner.now_ms();
        let after = self
            .after
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(after) = after {
            after();
        }
        reading
    }
}

/// A continuous clock that, once armed, runs a closure right after its nth reading from then on:
/// how a test moves the world after a worker has read the wall clock and stamped the reading with
/// the continuous clock, and before it does anything else.
struct ContinuousThatMovesAfterItsNthReading {
    inner: kr_ipc::clock::ManualSharedClock,
    after: std::sync::Mutex<Option<Armed>>,
}

/// How many more readings to wait for, and what to run after the last of them.
type Armed = (u32, Box<dyn FnOnce() + Send>);

impl std::fmt::Debug for ContinuousThatMovesAfterItsNthReading {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("ContinuousThatMovesAfterItsNthReading")
    }
}

impl kr_ipc::clock::SharedClock for ContinuousThatMovesAfterItsNthReading {
    fn boot_elapsed_ms(&self) -> u64 {
        let reading = self.inner.boot_elapsed_ms();
        let due = {
            let mut armed = self
                .after
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match armed.take() {
                Some((1, what)) => Some(what),
                Some((remaining, what)) => {
                    *armed = Some((remaining - 1, what));
                    None
                }
                None => None,
            }
        };
        if let Some(what) = due {
            what();
        }
        reading
    }

    fn order_elapsed_ms(&self) -> u64 {
        self.boot_elapsed_ms()
    }
}

/// KR-REQ-09.19: a worker whose clock reading predates the owner's establishment does not spend
/// the establishment on it. The worker reads its clock at the start of an observation; while it
/// waits, the owner corrects the wall clock and establishes it; the worker then finds the
/// establishment and judges it against a reading taken after it, which agrees, and trusts its clock.
#[test]
fn a_worker_judges_an_establishment_against_a_reading_taken_after_it() {
    use kr_ipc::clock::SharedClock as _;
    use kr_worker::action::time::WallClock as _;

    let (_temp, environment, session_id) = a_journal_with_a_record_past_retention();
    let machine = DriftingMachine::fast_by(0);
    let floor = Arc::new(kr_ipc::floor::SharedFloor::in_process(0));
    let continuous = Arc::new(ContinuousThatMovesAfterItsNthReading {
        inner: machine.continuous.clone(),
        after: std::sync::Mutex::new(None),
    });
    let mut session = Session::open(SessionConfig {
        time: kr_worker::action::time::TimeSources {
            continuous: Arc::clone(&continuous) as Arc<dyn kr_ipc::clock::SharedClock>,
            ..machine.sources_on(&floor)
        },
        ..session_config(&environment, session_id)
    })
    .expect("opens");
    machine.runs(AN_HOUR);
    machine.steps_back(std::time::Duration::from_secs(60));
    session.observe_time();
    assert_eq!(session.time().trust(), WallClockTrust::Unresolved);

    // The worker reads the continuous clock, then the wall clock and the continuous clock again to
    // stamp the reading: the owner acts right after that second reading of the continuous clock.
    let (right, inner) = (machine.wall.clone(), machine.continuous.clone());
    let published = Arc::clone(&floor);
    *continuous
        .after
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((
        2,
        Box::new(move || {
            right.advance(std::time::Duration::from_secs(60));
            inner.advance(std::time::Duration::from_secs(1));
            published.establish(right.now_ms().get(), inner.boot_elapsed_ms());
        }),
    ));
    session.observe_time();
    assert_eq!(
        session.time().trust(),
        WallClockTrust::Trusted,
        "the reading the worker took before the owner corrected the clock is not the one it is judged on"
    );
}

/// KR-REQ-09.19: a reading is stamped with the continuous clock after the wall clock is read, so
/// an owner who acts between the two costs that reading a refusal and never an acceptance. The
/// worker reads the wall clock a minute low; the owner corrects it and confirms it; the worker
/// stamps the reading, which now looks like one taken after the owner spoke, a minute behind the
/// owner's word. The worker holds it against the confirmation, and the owner's next action frees
/// it. (Were the stamp taken first, the reading would predate the owner's word, and the worker
/// would follow the confirmation.)
#[test]
fn an_owner_acting_inside_a_reading_costs_that_reading_a_refusal() {
    use kr_ipc::clock::SharedClock as _;
    use kr_worker::action::time::WallClock as _;

    let (_temp, environment, session_id) = a_journal_with_a_record_past_retention();
    let machine = DriftingMachine::fast_by(0);
    let floor = Arc::new(kr_ipc::floor::SharedFloor::in_process(0));
    let wall = Arc::new(WallThatMovesAfterItsNextReading {
        inner: machine.wall.clone(),
        after: std::sync::Mutex::new(None),
    });
    let mut session = Session::open(SessionConfig {
        time: kr_worker::action::time::TimeSources {
            wall: Arc::clone(&wall) as Arc<dyn kr_worker::action::time::WallClock>,
            ..machine.sources_on(&floor)
        },
        ..session_config(&environment, session_id)
    })
    .expect("opens");
    machine.runs(AN_HOUR);
    machine.steps_back(std::time::Duration::from_secs(60));
    session.observe_time();
    assert_eq!(session.time().trust(), WallClockTrust::Unresolved);

    let right = machine.wall.clone();
    let continuous = machine.continuous.clone();
    let published = Arc::clone(&floor);
    *wall
        .after
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Box::new(move || {
        right.advance(std::time::Duration::from_secs(60));
        continuous.advance(std::time::Duration::from_millis(200));
        published.establish(right.now_ms().get(), continuous.boot_elapsed_ms());
    }));
    session.observe_time();
    assert_eq!(
        session.time().trust(),
        WallClockTrust::Unresolved,
        "the reading taken just before the owner acted is stamped just after"
    );

    machine.runs(std::time::Duration::from_secs(1));
    machine.owner_establishes(&floor);
    session.observe_time();
    assert_eq!(
        session.time().trust(),
        WallClockTrust::Trusted,
        "and the owner's next action frees the worker"
    );
}

/// KR-REQ-09.19: an owner who acts inside a reading held up for a second, after the worker read
/// the wall clock a minute low, is followed in that look. The held-up try is not kept against the
/// owner's word, and the second try reads the corrected clock after it. (Kept, the stale reading
/// would be stamped after the owner spoke and refuse the confirmation, as in the narrow case.)
#[test]
fn an_owner_acting_inside_a_held_up_reading_is_followed_when_the_reading_was_low() {
    use kr_ipc::clock::SharedClock as _;
    use kr_worker::action::time::WallClock as _;

    let (_temp, environment, session_id) = a_journal_with_a_record_past_retention();
    let machine = DriftingMachine::fast_by(0);
    let floor = Arc::new(kr_ipc::floor::SharedFloor::in_process(0));
    let wall = Arc::new(WallThatMovesAfterItsNextReading {
        inner: machine.wall.clone(),
        after: std::sync::Mutex::new(None),
    });
    let mut session = Session::open(SessionConfig {
        time: kr_worker::action::time::TimeSources {
            wall: Arc::clone(&wall) as Arc<dyn kr_worker::action::time::WallClock>,
            ..machine.sources_on(&floor)
        },
        ..session_config(&environment, session_id)
    })
    .expect("opens");
    machine.runs(AN_HOUR);
    machine.steps_back(std::time::Duration::from_secs(60));
    session.observe_time();
    assert_eq!(session.time().trust(), WallClockTrust::Unresolved);

    let right = machine.wall.clone();
    let continuous = machine.continuous.clone();
    let published = Arc::clone(&floor);
    *wall
        .after
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Box::new(move || {
        right.advance(std::time::Duration::from_secs(60));
        continuous.advance(std::time::Duration::from_secs(1));
        published.establish(right.now_ms().get(), continuous.boot_elapsed_ms());
    }));
    session.observe_time();
    assert_eq!(
        session.time().trust(),
        WallClockTrust::Trusted,
        "the held-up reading is no reading taken after the owner spoke"
    );
}

/// KR-REQ-09.19: an owner who acts inside a reading held up for a second, after the worker read a
/// peak, costs that reading a refusal. The worker trusts its clock; the wall clock steps ten
/// minutes ahead and the look's first try reads that peak; the owner sets the clock right and
/// confirms it inside that try, after the reading; the second try reads the corrected clock, ten
/// minutes behind the peak. The peak is stamped at the end of the held-up try, after the owner's
/// word, so the step back is one the owner did not see: the worker stays unresolved. The owner's
/// next action is followed.
#[test]
fn an_owner_acting_inside_a_held_up_reading_costs_that_reading_a_refusal() {
    use kr_ipc::clock::SharedClock as _;
    use kr_worker::action::time::WallClock as _;

    let (_temp, environment, session_id) = a_journal_with_a_record_past_retention();
    let machine = DriftingMachine::fast_by(0);
    let floor = Arc::new(kr_ipc::floor::SharedFloor::in_process(0));
    let wall = Arc::new(WallThatMovesAfterItsNextReading {
        inner: machine.wall.clone(),
        after: std::sync::Mutex::new(None),
    });
    let mut session = Session::open(SessionConfig {
        time: kr_worker::action::time::TimeSources {
            wall: Arc::clone(&wall) as Arc<dyn kr_worker::action::time::WallClock>,
            ..machine.sources_on(&floor)
        },
        ..session_config(&environment, session_id)
    })
    .expect("opens");
    machine.runs(AN_HOUR);
    session.observe_time();
    assert_eq!(session.time().trust(), WallClockTrust::Trusted);

    machine.wall.advance(std::time::Duration::from_secs(600));
    let right = machine.wall.clone();
    let continuous = machine.continuous.clone();
    let published = Arc::clone(&floor);
    *wall
        .after
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Box::new(move || {
        right.set(right.now_ms().get() - 600_000);
        continuous.advance(std::time::Duration::from_secs(1));
        published.establish(right.now_ms().get(), continuous.boot_elapsed_ms());
    }));
    session.observe_time();
    assert_eq!(
        session.time().trust(),
        WallClockTrust::Unresolved,
        "the peak stands after the owner's word, so the step back is not one the owner saw"
    );

    machine.runs(std::time::Duration::from_secs(1));
    machine.owner_establishes(&floor);
    session.observe_time();
    assert_eq!(
        session.time().trust(),
        WallClockTrust::Trusted,
        "and the owner's next action is followed"
    );
}

/// KR-REQ-09.18, KR-REQ-09.19: an older confirmation does not clear a rollback the worker found
/// after it. The owner establishes the clock; a second passes and the wall clock steps forward ten
/// minutes, and a worker that begins afterwards takes that reading for its mark, which is later
/// than the owner's word by the second; before its first look the wall clock goes back a minute.
/// The worker finds that rollback against its own mark, and the confirmation (the clock is not
/// behind it, only behind the worker's mark) does not end it. The control is the same sequence
/// without the step back, which follows the confirmation and is trusted because the owner
/// confirmed it.
#[test]
fn an_older_confirmation_does_not_clear_a_rollback_the_worker_found_after_it() {
    use kr_worker::action::time::WallClock as _;

    let began_after = |steps_back: bool| {
        let (_temp, environment, session_id) = a_journal_with_a_record_past_retention();
        let machine = DriftingMachine::fast_by(0);
        let floor = Arc::new(kr_ipc::floor::SharedFloor::in_process(0));
        machine.owner_establishes(&floor);
        machine
            .continuous
            .advance(std::time::Duration::from_secs(1));
        machine.active.advance(std::time::Duration::from_secs(1));
        machine.wall.advance(std::time::Duration::from_secs(600));
        let wall = Arc::new(WallThatMovesAfterItsNextReading {
            inner: machine.wall.clone(),
            after: std::sync::Mutex::new(None),
        });
        if steps_back {
            // The first reading of the new contract is the peak; the clock goes back right after
            // it, before the worker's first look.
            let inner = machine.wall.clone();
            *wall
                .after
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Box::new(move || {
                inner.set(inner.now_ms().get() - 60_000);
            }));
        }
        let session = Session::open(SessionConfig {
            time: kr_worker::action::time::TimeSources {
                wall: Arc::clone(&wall) as Arc<dyn kr_worker::action::time::WallClock>,
                ..machine.sources_on(&floor)
            },
            ..session_config(&environment, session_id)
        })
        .expect("opens");
        (
            session.time().trust(),
            session.time().durable_state().0.owner_confirmed,
        )
    };
    assert_eq!(
        began_after(true),
        (WallClockTrust::Unresolved, false),
        "the rollback it found after the owner spoke is not cleared by what the owner said"
    );
    assert_eq!(
        began_after(false),
        (WallClockTrust::Trusted, true),
        "the control: a clock that only rose follows the confirmation"
    );
}

/// KR-REQ-09.19: the daemon's restatement of the owner's confirmation is not a new action of the
/// owner. A worker that found a rollback, and one that restored a record, spend it without
/// following it, so a restatement over a lost withdrawal clears no distrust a worker found; a
/// worker that begins with nothing recorded and has found none takes it for what the daemon's
/// record holds. Only an action of the owner ends the distrust of the one that restored its
/// record.
#[test]
fn a_restatement_is_followed_by_a_worker_that_begins_and_by_no_other() {
    let (_temp, environment, session_id) = a_journal_with_a_record_past_retention();
    let machine = DriftingMachine::fast_by(0);
    let floor = Arc::new(kr_ipc::floor::SharedFloor::in_process(0));
    let mut running = a_worker_on_floor(&machine, &floor, &environment, session_id);
    machine.runs(AN_HOUR);
    machine.steps_back(std::time::Duration::from_secs(60));
    running.observe_time();
    assert_eq!(running.time().trust(), WallClockTrust::Unresolved);

    machine.wall.advance(std::time::Duration::from_secs(60));
    machine.daemon_restates(&floor);
    running.observe_time();
    assert_eq!(
        running.time().trust(),
        WallClockTrust::Unresolved,
        "a worker that found a rollback spends a restatement without following it"
    );

    // One that restores that record does the same, now and for a later restatement.
    drop(running);
    let mut restored = a_worker_on_floor(&machine, &floor, &environment, session_id);
    restored.observe_time();
    machine.daemon_restates(&floor);
    restored.observe_time();
    assert_eq!(restored.time().trust(), WallClockTrust::Unresolved);

    // A worker that begins with nothing recorded, on a time service that vouches for nothing,
    // takes the restatement.
    machine.time_service_stops();
    let (_other, other_environment, other_session) = a_journal_with_a_record_past_retention();
    let mut beginning = a_worker_on_floor(&machine, &floor, &other_environment, other_session);
    beginning.observe_time();
    assert_eq!(beginning.time().trust(), WallClockTrust::Trusted);

    // And the owner's own action ends the distrust of the one that restored its record.
    machine.runs(std::time::Duration::from_secs(1));
    machine.owner_establishes(&floor);
    restored.observe_time();
    assert_eq!(restored.time().trust(), WallClockTrust::Trusted);
}

/// KR-REQ-09.19: a worker that begins before the daemon states its record still takes the
/// restatement. Its first look finds nothing, and so does a look between the two stores of the
/// publication; neither ends what it can take. The restatement it meets next is the daemon's
/// record, and the worker, whose time service vouches for nothing, trusts its clock because of it.
#[test]
fn a_worker_that_looked_before_the_daemon_stated_its_record_takes_the_restatement() {
    use kr_worker::action::time::WallClock as _;

    let (_temp, environment, session_id) = a_journal_with_a_record_past_retention();
    let machine = DriftingMachine::fast_by(0);
    machine.time_service_stops();
    let floor = Arc::new(kr_ipc::floor::SharedFloor::in_process(0));
    let mut session = a_worker_on_floor(&machine, &floor, &environment, session_id);
    assert_eq!(session.time().trust(), WallClockTrust::Unresolved);
    session.observe_time();
    machine.runs(AN_HOUR);
    floor.leave_half_published(machine.wall.now_ms().get());
    session.observe_time();
    assert_eq!(session.time().trust(), WallClockTrust::Unresolved);

    machine.runs(AN_HOUR);
    machine.daemon_restates(&floor);
    session.observe_time();
    assert_eq!(
        session.time().trust(),
        WallClockTrust::Trusted,
        "the restatement is the first confirmation it meets"
    );
    assert!(session.time().durable_state().0.owner_confirmed);
}

/// What a worker is and holds after a look at its clocks in which the wall clock reads ten
/// minutes ahead and, right after the look's first reading of it, `by` passes on the continuous
/// clock, the wall clock goes back a minute (or does not, when `steps_back` is false) and the
/// daemon states its record at the reading it then has.
fn a_look_with_a_restatement_inside(
    by: std::time::Duration,
    steps_back: bool,
) -> (WallClockTrust, bool) {
    use kr_ipc::clock::SharedClock as _;
    use kr_worker::action::time::WallClock as _;

    let (_temp, environment, session_id) = a_journal_with_a_record_past_retention();
    let machine = DriftingMachine::fast_by(0);
    let floor = Arc::new(kr_ipc::floor::SharedFloor::in_process(0));
    let wall = Arc::new(WallThatMovesAfterItsNextReading {
        inner: machine.wall.clone(),
        after: std::sync::Mutex::new(None),
    });
    let mut session = Session::open(SessionConfig {
        time: kr_worker::action::time::TimeSources {
            wall: Arc::clone(&wall) as Arc<dyn kr_worker::action::time::WallClock>,
            ..machine.sources_on(&floor)
        },
        ..session_config(&environment, session_id)
    })
    .expect("opens");
    assert_eq!(session.time().trust(), WallClockTrust::Trusted);
    machine.wall.advance(std::time::Duration::from_secs(600));
    let (inner, continuous, stated) = (
        machine.wall.clone(),
        machine.continuous.clone(),
        Arc::clone(&floor),
    );
    *wall
        .after
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Box::new(move || {
        continuous.advance(by);
        if steps_back {
            inner.set(inner.now_ms().get() - 60_000);
        }
        assert!(stated.restate(inner.now_ms().get(), continuous.boot_elapsed_ms()));
    }));
    session.observe_time();
    (
        session.time().trust(),
        session.time().durable_state().0.owner_confirmed,
    )
}

/// KR-REQ-09.18, KR-REQ-09.19: a restatement does not clear a rollback that falls between the two
/// readings of one look. The worker has met nothing yet; the wall clock runs ten minutes ahead and
/// the worker's look reads that peak and raises its mark; right after that reading, which takes
/// 200 ms more of the continuous clock (inside the bracket), the clock goes back a minute, and the
/// daemon, which did not see the peak, states its record at the lower reading, later than the
/// mark. The worker judges the restatement against a reading taken after it and answers to its
/// own mark whatever the mark's age, so it distrusts its clock instead of replacing the peak. The
/// control is the same look without the step back, which takes the restatement.
#[test]
fn a_restatement_does_not_clear_a_rollback_between_the_two_readings_of_one_look() {
    let by = std::time::Duration::from_millis(200);
    assert_eq!(
        a_look_with_a_restatement_inside(by, true),
        (WallClockTrust::Unresolved, false),
        "a rollback between the two readings of a look is not cleared by a restatement"
    );
    assert_eq!(
        a_look_with_a_restatement_inside(by, false),
        (WallClockTrust::Trusted, true),
        "the control: without the step back the worker takes the restatement"
    );
}

/// KR-REQ-09.18, KR-REQ-09.19: the same order of events with the look held up for a second, so
/// that its first try is wider than the bracket and the second try reads after the step back. The
/// peak the first try read is in the worker's mark, stamped at the end of that try, so the second
/// try finds the rollback and the restatement does not clear it. The control is the same look
/// without the step back, which takes the restatement.
#[test]
fn a_restatement_does_not_clear_a_rollback_between_the_two_readings_of_a_held_up_look() {
    let by = std::time::Duration::from_secs(1);
    assert_eq!(
        a_look_with_a_restatement_inside(by, true),
        (WallClockTrust::Unresolved, false),
        "a rollback inside a held-up reading is not cleared by a restatement"
    );
    assert_eq!(
        a_look_with_a_restatement_inside(by, false),
        (WallClockTrust::Trusted, true),
        "the control: without the step back the worker takes the restatement"
    );
}

/// KR-REQ-09.18, KR-REQ-09.19: a rollback a worker finds ends what it can take, so a restatement
/// does not clear it, although the clock is right again by the worker's second reading of the
/// look. The worker has met nothing; its clock goes back a minute, and the daemon, which did not
/// see the earlier reading, states its record at the lower reading. The worker's first reading of
/// its look finds the rollback against its mark, and the clock is put right before its second, so
/// that neither the mark nor the restatement shows the rollback any more: only what the worker
/// found remains. The control is the same look without the step back, which takes the
/// restatement.
#[test]
fn a_restatement_does_not_clear_a_rollback_the_worker_finds_in_its_look() {
    use kr_worker::action::time::WallClock as _;

    let looked = |steps_back: bool| {
        let (_temp, environment, session_id) = a_journal_with_a_record_past_retention();
        let machine = DriftingMachine::fast_by(0);
        let floor = Arc::new(kr_ipc::floor::SharedFloor::in_process(0));
        let wall = Arc::new(WallThatMovesAfterItsNextReading {
            inner: machine.wall.clone(),
            after: std::sync::Mutex::new(None),
        });
        let mut session = Session::open(SessionConfig {
            time: kr_worker::action::time::TimeSources {
                wall: Arc::clone(&wall) as Arc<dyn kr_worker::action::time::WallClock>,
                ..machine.sources_on(&floor)
            },
            ..session_config(&environment, session_id)
        })
        .expect("opens");
        assert_eq!(session.time().trust(), WallClockTrust::Trusted);
        machine.runs(AN_HOUR);
        if steps_back {
            machine.steps_back(std::time::Duration::from_secs(60));
        }
        machine.daemon_restates(&floor);
        if steps_back {
            let right = machine.wall.clone();
            *wall
                .after
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Box::new(move || {
                right.set(right.now_ms().get() + 60_000);
            }));
        }
        session.observe_time();
        (
            session.time().trust(),
            session.time().durable_state().0.owner_confirmed,
        )
    };
    assert_eq!(
        looked(true),
        (WallClockTrust::Unresolved, false),
        "the rollback it found in its look is not cleared by a restatement"
    );
    assert_eq!(
        looked(false),
        (WallClockTrust::Trusted, true),
        "the control: without the rollback it takes the restatement"
    );
}

/// KR-REQ-09.18, KR-REQ-09.19: a restatement does not clear a rollback for a worker whose time
/// service vouches for nothing either. Such a worker has a checkpoint and no mark, and finds a
/// rollback against the checkpoint, so what spends a restatement has to compare against the same
/// reading. The worker begins with nothing recorded; the clock goes back a minute right after the
/// first reading of its next look, and the daemon, which did not see the clock before, states its
/// record at the lower reading. The worker's second reading agrees with that, but is a minute
/// behind its checkpoint, so it does not take the restatement. The control is the same look
/// without the step back, which takes it.
#[test]
fn a_restatement_does_not_clear_a_rollback_for_a_worker_with_no_mark() {
    use kr_ipc::clock::SharedClock as _;
    use kr_worker::action::time::WallClock as _;

    let looked = |steps_back: bool| {
        let (_temp, environment, session_id) = a_journal_with_a_record_past_retention();
        let machine = DriftingMachine::fast_by(0);
        machine.time_service_stops();
        let floor = Arc::new(kr_ipc::floor::SharedFloor::in_process(0));
        let wall = Arc::new(WallThatMovesAfterItsNextReading {
            inner: machine.wall.clone(),
            after: std::sync::Mutex::new(None),
        });
        let mut session = Session::open(SessionConfig {
            time: kr_worker::action::time::TimeSources {
                wall: Arc::clone(&wall) as Arc<dyn kr_worker::action::time::WallClock>,
                ..machine.sources_on(&floor)
            },
            ..session_config(&environment, session_id)
        })
        .expect("opens");
        assert_eq!(session.time().trust(), WallClockTrust::Unresolved);
        let (inner, continuous, stated) = (
            machine.wall.clone(),
            machine.continuous.clone(),
            Arc::clone(&floor),
        );
        *wall
            .after
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Box::new(move || {
            if steps_back {
                inner.set(inner.now_ms().get() - 60_000);
            }
            assert!(stated.restate(inner.now_ms().get(), continuous.boot_elapsed_ms()));
        }));
        session.observe_time();
        (
            session.time().trust(),
            session.time().durable_state().0.owner_confirmed,
        )
    };
    assert_eq!(
        looked(true),
        (WallClockTrust::Unresolved, false),
        "a restatement does not clear a rollback against the checkpoint"
    );
    assert_eq!(
        looked(false),
        (WallClockTrust::Trusted, true),
        "the control: without the step back the worker takes the restatement"
    );
}

/// KR-REQ-09.18, KR-REQ-09.19: a restatement a worker takes does not lower its mark. It adds
/// nothing to what the worker has proved, so a clock four seconds behind the worker's mark, which
/// is inside the tolerance, leaves the mark where it was; the owner's own action sets it to what
/// the owner said (the test beside it that follows the next establishment shows that).
#[test]
fn a_restatement_a_worker_takes_does_not_lower_its_mark() {
    let (_temp, environment, session_id) = a_journal_with_a_record_past_retention();
    let machine = DriftingMachine::fast_by(0);
    let floor = Arc::new(kr_ipc::floor::SharedFloor::in_process(0));
    let mut session = a_worker_on_floor(&machine, &floor, &environment, session_id);
    machine.runs(AN_HOUR);
    machine.steps_back(std::time::Duration::from_secs(4));
    machine.daemon_restates(&floor);
    session.observe_time();
    assert_eq!(session.time().trust(), WallClockTrust::Trusted);
    assert!(session.time().durable_state().0.owner_confirmed);
    assert_eq!(
        recorded_mark(&environment.journal_database(session_id)),
        1_700_000_000_000 + kr_ipc::clock::credited(3_600_000),
        "the mark is where the worker's own clock had carried it, not four seconds below"
    );
}

/// KR-REQ-09.18, KR-REQ-09.19: a confirmation is followed only if every reading the worker took
/// at or after the time the owner made it agrees with it, and the worker has found no rollback
/// against a reading it proved after that time. Each look below moves the wall clock between the
/// worker's two readings, through a wall clock that runs a closure after its next reading, so the
/// clock is right again by the second reading and only what the worker kept of the first refuses.
///
/// The owner confirms the clock after the worker began and the clock goes back a minute: the
/// worker's mark is older than the confirmation, but its first reading is a minute behind what the
/// owner said, after the owner said it. The owner confirmed the clock before the worker began,
/// which was on a clock ten minutes ahead of that, and the daemon publishes it late while the
/// worker looks: the first reading agrees with the confirmation, but the worker's mark is later
/// than it and the first reading is behind the mark. The owner sets the clock ten minutes forward
/// and confirms it, and the clock goes back a minute: the first reading is behind the owner's word
/// and not behind the mark. The control is the owner correcting a clock that had run ahead: the
/// first reading is as far behind the worker's own mark, but it agrees with the confirmation, so
/// the owner's word stands.
///
/// Two looks put the fall between the readings instead. The owner's word is a second ahead of the
/// worker's first reading, and the second is four and nine tenths of a second below the first:
/// inside the tolerance of the worker's mark, but more than the tolerance behind the owner's word.
/// And the owner confirmed the clock before the worker began, on a clock ten minutes ahead of
/// that, which falls a minute between the readings: every reading agrees with the confirmation,
/// but the second is behind a mark the worker proved after the owner spoke.
#[test]
fn a_confirmation_does_not_clear_a_rollback_the_first_reading_of_a_look_finds_after_it() {
    use kr_ipc::clock::SharedClock as _;
    use kr_worker::action::time::WallClock as _;

    enum Look {
        AnOwnerCorrectedAClockThatRanAhead,
        ARollbackCameAfterTheOwnerSpoke,
        AnOwnerSpokeBeforeTheWorkerBegan,
        AnOwnerSetTheClockForward,
        TheClockFellInsideTheMarksToleranceBetweenTheReadings,
        AnOwnerSpokeBeforeTheWorkerBeganAndTheClockFellBetweenTheReadings,
    }
    let looked = |look: Look| {
        let (_temp, environment, session_id) = a_journal_with_a_record_past_retention();
        let machine = DriftingMachine::fast_by(0);
        let floor = Arc::new(kr_ipc::floor::SharedFloor::in_process(0));
        let wall = Arc::new(WallThatMovesAfterItsNextReading {
            inner: machine.wall.clone(),
            after: std::sync::Mutex::new(None),
        });
        let spoke = (
            machine.wall.now_ms().get(),
            machine.continuous.boot_elapsed_ms(),
        );
        if matches!(
            look,
            Look::AnOwnerSpokeBeforeTheWorkerBegan
                | Look::AnOwnerSpokeBeforeTheWorkerBeganAndTheClockFellBetweenTheReadings
        ) {
            machine.wall.advance(std::time::Duration::from_secs(600));
        }
        machine.runs(std::time::Duration::from_secs(1));
        let mut session = Session::open(SessionConfig {
            time: kr_worker::action::time::TimeSources {
                wall: Arc::clone(&wall) as Arc<dyn kr_worker::action::time::WallClock>,
                ..machine.sources_on(&floor)
            },
            ..session_config(&environment, session_id)
        })
        .expect("opens");
        machine.runs(AN_HOUR);
        let after_the_first_reading = |what: Box<dyn FnOnce() + Send>| {
            *wall
                .after
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(what);
        };
        let clock_put_right = machine.wall.clone();
        match look {
            Look::AnOwnerCorrectedAClockThatRanAhead => {
                machine.wall.advance(std::time::Duration::from_secs(600));
                session.observe_time();
                machine.runs(std::time::Duration::from_secs(1));
                machine.steps_back(std::time::Duration::from_secs(600));
                machine.owner_establishes(&floor);
                machine.runs(std::time::Duration::from_secs(5));
            }
            Look::ARollbackCameAfterTheOwnerSpoke => {
                machine.owner_establishes(&floor);
                machine.runs(std::time::Duration::from_secs(5));
                machine.steps_back(std::time::Duration::from_secs(60));
                after_the_first_reading(Box::new(move || {
                    clock_put_right.set(clock_put_right.now_ms().get() + 60_000);
                }));
            }
            Look::AnOwnerSpokeBeforeTheWorkerBegan => {
                machine.steps_back(std::time::Duration::from_secs(60));
                let published = Arc::clone(&floor);
                after_the_first_reading(Box::new(move || {
                    clock_put_right.set(clock_put_right.now_ms().get() + 60_000);
                    published.establish(spoke.0, spoke.1);
                }));
            }
            Look::AnOwnerSetTheClockForward => {
                machine.wall.advance(std::time::Duration::from_secs(600));
                machine.owner_establishes(&floor);
                machine.runs(std::time::Duration::from_secs(5));
                machine.steps_back(std::time::Duration::from_secs(60));
                after_the_first_reading(Box::new(move || {
                    clock_put_right.set(clock_put_right.now_ms().get() + 60_000);
                }));
            }
            Look::TheClockFellInsideTheMarksToleranceBetweenTheReadings => {
                machine.wall.advance(std::time::Duration::from_secs(1));
                machine.owner_establishes(&floor);
                machine.steps_back(std::time::Duration::from_secs(1));
                after_the_first_reading(Box::new(move || {
                    clock_put_right.set(clock_put_right.now_ms().get() - 4_900);
                }));
            }
            Look::AnOwnerSpokeBeforeTheWorkerBeganAndTheClockFellBetweenTheReadings => {
                floor.establish(spoke.0, spoke.1);
                after_the_first_reading(Box::new(move || {
                    clock_put_right.set(clock_put_right.now_ms().get() - 60_000);
                }));
            }
        }
        session.observe_time();
        (
            session.time().trust(),
            session.time().durable_state().0.owner_confirmed,
        )
    };
    let mut wrong = Vec::new();
    for (look, expected, why) in [
        (
            Look::ARollbackCameAfterTheOwnerSpoke,
            (WallClockTrust::Unresolved, false),
            "the rollback came after the owner spoke, and the clock put right again does not undo it",
        ),
        (
            Look::AnOwnerSpokeBeforeTheWorkerBegan,
            (WallClockTrust::Unresolved, false),
            "a confirmation older than the worker's mark is older than the rollback it found",
        ),
        (
            Look::AnOwnerSetTheClockForward,
            (WallClockTrust::Unresolved, false),
            "a reading behind the owner's word, taken after it, refutes it although the mark is lower",
        ),
        (
            Look::TheClockFellInsideTheMarksToleranceBetweenTheReadings,
            (WallClockTrust::Unresolved, false),
            "the second reading refutes the owner's word by itself",
        ),
        (
            Look::AnOwnerSpokeBeforeTheWorkerBeganAndTheClockFellBetweenTheReadings,
            (WallClockTrust::Unresolved, false),
            "a clock that falls between the readings, behind a mark proved after the owner spoke, is a rollback",
        ),
        (
            Look::AnOwnerCorrectedAClockThatRanAhead,
            (WallClockTrust::Trusted, true),
            "the control: a clock that agrees with the owner's word is the owner's clock",
        ),
    ] {
        let found = looked(look);
        if found != expected {
            wrong.push(format!("{why}: expected {expected:?}, found {found:?}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// KR-REQ-09.18, KR-REQ-09.19: a confirmation the daemon publishes late does not clear a rollback
/// the worker found after the owner made it. The owner confirms the clock and the daemon stops
/// before it publishes; the wall clock runs ten minutes ahead of what the owner said; a worker
/// begins and proves that clock, and the wall clock then goes back a minute, still ahead of the
/// owner's word, which the worker finds against its mark. The clock is right again, with the
/// worker restarted or not, and the daemon then completes the publication of the old
/// confirmation: every reading agrees with it, but the worker proved its clock after the owner
/// spoke, so the confirmation cannot have seen the rollback, and only the next action of the owner
/// ends the distrust. The control is that next action.
#[test]
fn a_confirmation_published_late_does_not_clear_a_rollback_found_after_it() {
    use kr_ipc::clock::SharedClock as _;
    use kr_worker::action::time::WallClock as _;

    let the_clock_recovers = |restarts: bool, owner_acts_after: bool| {
        let (_temp, environment, session_id) = a_journal_with_a_record_past_retention();
        let machine = DriftingMachine::fast_by(0);
        let floor = Arc::new(kr_ipc::floor::SharedFloor::in_process(0));
        let (confirmed_wall, confirmed_boot) = (
            machine.wall.now_ms().get(),
            machine.continuous.boot_elapsed_ms(),
        );
        machine.wall.advance(std::time::Duration::from_secs(600));
        machine.runs(std::time::Duration::from_secs(1));
        let mut session = a_worker_on_floor(&machine, &floor, &environment, session_id);
        machine.runs(AN_HOUR);
        session.observe_time();
        machine.steps_back(std::time::Duration::from_secs(60));
        session.observe_time();
        assert_eq!(session.time().trust(), WallClockTrust::Unresolved);
        machine.wall.advance(std::time::Duration::from_secs(60));
        if restarts {
            drop(session);
            session = a_worker_on_floor(&machine, &floor, &environment, session_id);
        }
        machine.runs(std::time::Duration::from_secs(1));
        if owner_acts_after {
            machine.owner_establishes(&floor);
        } else {
            floor.establish(confirmed_wall, confirmed_boot);
        }
        session.observe_time();
        session.time().trust()
    };
    let mut wrong = Vec::new();
    for restarts in [false, true] {
        for (owner_acts_after, expected) in [
            (false, WallClockTrust::Unresolved),
            (true, WallClockTrust::Trusted),
        ] {
            let trust = the_clock_recovers(restarts, owner_acts_after);
            if trust != expected {
                wrong.push(format!(
                    "restarted: {restarts}, owner acts after: {owner_acts_after}: {trust:?}"
                ));
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "a confirmation older than the rollback leaves the worker distrusting, and the next action of the owner ends it; these did not: {wrong:?}"
    );
}

/// KR-REQ-09.18, KR-REQ-09.19: a later look does not forget the rollback an earlier look found.
/// The clock runs ten minutes ahead and the worker proves it; the owner sets it right and confirms
/// it, and the daemon stops before it publishes; the clock goes back a minute more, which the
/// worker finds, a minute behind the owner's word; the clock is put right again and the daemon
/// completes the publication. The worker's next look reads a clock that agrees with the
/// confirmation, and finds it behind its mark all the same, as it did before; the reading that
/// refuted the confirmation is still what the worker holds against it. The control is the same
/// without the second step back, where the owner's correction is followed.
#[test]
fn a_later_look_does_not_forget_the_rollback_an_earlier_look_found() {
    use kr_ipc::clock::SharedClock as _;
    use kr_worker::action::time::WallClock as _;

    let looked = |rolls_back_after_the_owner_spoke: bool| {
        let (_temp, environment, session_id) = a_journal_with_a_record_past_retention();
        let machine = DriftingMachine::fast_by(0);
        let floor = Arc::new(kr_ipc::floor::SharedFloor::in_process(0));
        let mut session = a_worker_on_floor(&machine, &floor, &environment, session_id);
        machine.wall.advance(std::time::Duration::from_secs(600));
        session.observe_time();
        machine.runs(std::time::Duration::from_secs(1));
        machine.steps_back(std::time::Duration::from_secs(600));
        let (confirmed_wall, confirmed_boot) = (
            machine.wall.now_ms().get(),
            machine.continuous.boot_elapsed_ms(),
        );
        machine.runs(std::time::Duration::from_secs(1));
        if rolls_back_after_the_owner_spoke {
            machine.steps_back(std::time::Duration::from_secs(60));
        }
        session.observe_time();
        if rolls_back_after_the_owner_spoke {
            machine.wall.advance(std::time::Duration::from_secs(60));
        }
        machine.runs(std::time::Duration::from_secs(1));
        floor.establish(confirmed_wall, confirmed_boot);
        session.observe_time();
        session.time().trust()
    };
    assert_eq!(
        looked(true),
        WallClockTrust::Unresolved,
        "the reading a minute behind the owner's word still refutes it, although a later look agrees"
    );
    assert_eq!(
        looked(false),
        WallClockTrust::Trusted,
        "the control: the owner's correction, published late, is followed"
    );
}

/// KR-REQ-09.18, KR-REQ-09.19: a reading the worker kept when it refused one confirmation is held
/// against the next. The owner confirms the clock (A); the worker looks, and its second reading of
/// the look, a fifth of a second after its first (inside the bracket), finds the clock a minute low,
/// so it refuses A. The owner had made a second confirmation (B) between the worker's two readings,
/// which the daemon publishes after the look, when the clock is right again: B follows the reading
/// the worker proved its mark at, so only the low reading the worker kept refuses it. The control
/// is a confirmation the owner makes after the clock is right again.
#[test]
fn a_confirmation_the_worker_refused_leaves_the_next_to_answer_to_the_same_readings() {
    use kr_ipc::clock::SharedClock as _;
    use kr_worker::action::time::WallClock as _;

    let looked = |b_was_made_before_the_clock_fell: bool| {
        let (_temp, environment, session_id) = a_journal_with_a_record_past_retention();
        let machine = DriftingMachine::fast_by(0);
        let floor = Arc::new(kr_ipc::floor::SharedFloor::in_process(0));
        let wall = Arc::new(WallThatMovesAfterItsNextReading {
            inner: machine.wall.clone(),
            after: std::sync::Mutex::new(None),
        });
        let mut session = Session::open(SessionConfig {
            time: kr_worker::action::time::TimeSources {
                wall: Arc::clone(&wall) as Arc<dyn kr_worker::action::time::WallClock>,
                ..machine.sources_on(&floor)
            },
            ..session_config(&environment, session_id)
        })
        .expect("opens");
        machine.runs(AN_HOUR);
        machine.owner_establishes(&floor);
        machine.runs(std::time::Duration::from_secs(1));
        // The worker's first reading is the one its mark is proved at; B is made a tenth of a second
        // after it, and the clock falls a minute a fifth of a second after it, before the second
        // reading.
        let (proved_wall, proved_at) = (
            machine.wall.now_ms().get(),
            machine.continuous.boot_elapsed_ms(),
        );
        let (inner, continuous) = (machine.wall.clone(), machine.continuous.clone());
        *wall
            .after
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Box::new(move || {
            continuous.advance(std::time::Duration::from_millis(200));
            inner.advance(std::time::Duration::from_millis(200));
            inner.set(inner.now_ms().get() - 60_000);
        }));
        session.observe_time();
        assert_eq!(
            session.time().trust(),
            WallClockTrust::Unresolved,
            "the clock a minute low at the second reading refuses A"
        );
        machine.wall.advance(std::time::Duration::from_secs(60));
        machine.runs(std::time::Duration::from_secs(1));
        if b_was_made_before_the_clock_fell {
            floor.establish(proved_wall + 100, proved_at + 100);
        } else {
            machine.owner_establishes(&floor);
        }
        session.observe_time();
        session.time().trust()
    };
    assert_eq!(
        looked(true),
        WallClockTrust::Unresolved,
        "B was made before the clock fell, and the worker kept the reading after it"
    );
    assert_eq!(
        looked(false),
        WallClockTrust::Trusted,
        "the control: an action made after the clock was right again ends the distrust"
    );
}

/// KR-REQ-09.17, KR-REQ-09.19: a worker follows a confirmation once, so the mark it sets stays
/// the furthest it has proved. The owner confirms the clock and the worker follows it; the wall
/// clock then steps forward an hour, which the confirmation does not mind, and the worker proves
/// that reading; and the clock goes back three seconds at each of the next three looks, every one
/// of them inside the tolerance. Six seconds behind its mark, at the second of them, is a rollback,
/// as it is for a worker that never met a confirmation. A worker that took the same confirmation
/// again at every look would set its mark to the lower reading each time, and never find it.
#[test]
fn a_worker_follows_a_confirmation_once_so_a_clock_that_slips_after_it_is_found() {
    let (_temp, environment, session_id) = a_journal_with_a_record_past_retention();
    let machine = DriftingMachine::fast_by(0);
    let floor = Arc::new(kr_ipc::floor::SharedFloor::in_process(0));
    let mut session = a_worker_on_floor(&machine, &floor, &environment, session_id);
    machine.runs(AN_HOUR);
    machine.owner_establishes(&floor);
    session.observe_time();
    assert!(session.time().durable_state().0.owner_confirmed);
    machine.wall.advance(AN_HOUR);
    session.observe_time();
    for _ in 0..3 {
        machine.runs(std::time::Duration::from_secs(1));
        machine.steps_back(std::time::Duration::from_secs(3));
        session.observe_time();
    }
    assert_eq!(
        session.time().trust(),
        WallClockTrust::Unresolved,
        "a clock six seconds behind its mark is a rollback, as it is for any worker"
    );
}

/// KR-REQ-09.18, KR-REQ-09.19: a worker that restarts on a journal recording its clock as
/// distrusted takes no confirmation made before it restarted as the answer, even when it finds the
/// rollback again at once. The worker proves its clock; the owner, whose clock is ten minutes
/// behind the worker's, confirms it, and the daemon stops before it publishes; the wall clock goes
/// back to what the owner said, which the worker finds as a rollback; the worker restarts, finds it
/// again against its mark, and the daemon then completes the publication, which the clock agrees
/// with. The restart came after the owner spoke, so the owner's word waits for the next action.
#[test]
fn a_worker_that_restarts_and_finds_the_rollback_again_still_needs_a_later_confirmation() {
    use kr_ipc::clock::SharedClock as _;
    use kr_worker::action::time::WallClock as _;

    let (_temp, environment, session_id) = a_journal_with_a_record_past_retention();
    let machine = DriftingMachine::fast_by(0);
    let floor = Arc::new(kr_ipc::floor::SharedFloor::in_process(0));
    let mut session = a_worker_on_floor(&machine, &floor, &environment, session_id);
    machine.runs(AN_HOUR);
    session.observe_time();
    machine.runs(std::time::Duration::from_secs(1));
    machine.steps_back(std::time::Duration::from_secs(600));
    let (confirmed_wall, confirmed_boot) = (
        machine.wall.now_ms().get(),
        machine.continuous.boot_elapsed_ms(),
    );
    machine.runs(std::time::Duration::from_secs(1));
    session.observe_time();
    assert_eq!(session.time().trust(), WallClockTrust::Unresolved);

    drop(session);
    machine.runs(std::time::Duration::from_secs(1));
    let mut session = a_worker_on_floor(&machine, &floor, &environment, session_id);
    assert_eq!(session.time().trust(), WallClockTrust::Unresolved);
    machine.runs(std::time::Duration::from_secs(1));
    floor.establish(confirmed_wall, confirmed_boot);
    session.observe_time();
    assert_eq!(
        session.time().trust(),
        WallClockTrust::Unresolved,
        "the confirmation is older than the restart, however well the clock agrees with it"
    );
}

/// KR-REQ-09.18, KR-REQ-09.19: a worker that still trusts its clock distrusts it when the clock is
/// behind what the owner confirmed. The wall clock steps forward ten minutes, which the worker's
/// own mark has not seen; the owner confirms that reading; the wall clock then goes back a minute.
/// The worker's own mark finds no rollback, and the confirmation shows one, as the daemon's record
/// would: the worker distrusts its clock, and collects nothing.
#[test]
fn a_trusted_worker_distrusts_a_clock_stepped_back_behind_the_owners_confirmation() {
    let (_temp, environment, session_id) = a_journal_with_a_record_past_retention();
    let machine = DriftingMachine::fast_by(0);
    let floor = Arc::new(kr_ipc::floor::SharedFloor::in_process(0));
    let mut session = a_worker_on_floor(&machine, &floor, &environment, session_id);
    assert_eq!(session.time().trust(), WallClockTrust::Trusted);
    machine.wall.advance(std::time::Duration::from_secs(600));
    machine.owner_establishes(&floor);
    machine.steps_back(std::time::Duration::from_secs(60));
    session.observe_time();
    assert_eq!(
        session.time().trust(),
        WallClockTrust::Unresolved,
        "the owner confirmed a reading this clock is now a minute behind"
    );
    assert_eq!(session.collect_expired(), 0);
}

/// The mark a worker's journal holds for its contract, in UTC milliseconds.
fn recorded_mark(journal: &std::path::Path) -> u64 {
    let row: Vec<u8> = rusqlite::Connection::open(journal)
        .expect("the same database")
        .query_row("SELECT state FROM host_time WHERE id = 1", [], |row| {
            row.get(0)
        })
        .expect("the recorded state");
    let state: kr_protocol::action::HostTimeState =
        kr_cbor::from_canonical_slice(&row, &kr_cbor::Limits::DEFAULT).expect("decodes");
    state.proven.0.expect("a recorded mark").wall_clock_ms.get()
}

/// KR-REQ-09.19: every establishment a worker follows leaves its new mark in the journal, even
/// when nothing else about its trust changed. A worker that trusts its clock and has followed one
/// is stepped back four seconds, which is inside the tolerance, and follows the next: a restart
/// reads the mark that establishment set, not the higher one before it, which would measure the
/// next rollback from a reading the owner had put right.
#[test]
fn every_establishment_a_worker_follows_leaves_its_mark_in_the_journal() {
    let (_temp, environment, session_id) = a_journal_with_a_record_past_retention();
    let machine = DriftingMachine::fast_by(0);
    let floor = Arc::new(kr_ipc::floor::SharedFloor::in_process(0));
    let mut session = a_worker_on_floor(&machine, &floor, &environment, session_id);
    machine.runs(AN_HOUR);
    machine.owner_establishes(&floor);
    session.observe_time();
    let journal = environment.journal_database(session_id);
    let first = recorded_mark(&journal);

    machine.steps_back(std::time::Duration::from_secs(4));
    machine.owner_establishes(&floor);
    session.observe_time();
    assert_eq!(session.time().trust(), WallClockTrust::Trusted);
    assert_eq!(
        recorded_mark(&journal),
        first - 4_000,
        "the second establishment's mark is what the journal holds"
    );
}

/// KR-REQ-09.19: a worker that begins after the owner confirmed the clock trusts it, although its
/// own time service does not vouch for it, because the confirmation in force answers that doubt.
/// A worker that begins after the daemon withdrew the confirmation (its own record distrusts the
/// clock) does not.
#[test]
fn a_worker_that_begins_after_the_owner_confirmed_the_clock_trusts_it() {
    let machine = DriftingMachine::fast_by(0);
    machine.time_service_stops();
    let floor = Arc::new(kr_ipc::floor::SharedFloor::in_process(0));

    let (_temp, environment, session_id) = a_journal_with_a_record_past_retention();
    let session = a_worker_on_floor(&machine, &floor, &environment, session_id);
    assert_eq!(
        session.time().trust(),
        WallClockTrust::Unresolved,
        "the time service vouches for nothing and the owner has confirmed nothing"
    );

    machine.runs(AN_HOUR);
    machine.owner_establishes(&floor);
    let (_temp, environment, session_id) = a_journal_with_a_record_past_retention();
    let mut session = a_worker_on_floor(&machine, &floor, &environment, session_id);
    assert_eq!(session.time().trust(), WallClockTrust::Trusted);
    assert_eq!(
        session.collect_expired(),
        1,
        "and collects what retention covers"
    );

    floor.withdraw();
    let (_temp, environment, session_id) = a_journal_with_a_record_past_retention();
    let session = a_worker_on_floor(&machine, &floor, &environment, session_id);
    assert_eq!(
        session.time().trust(),
        WallClockTrust::Unresolved,
        "the daemon's record distrusts the clock, so there is nothing to follow"
    );
}

/// KR-REQ-09.19: an establishment made before a worker restarted is not one for the clock that
/// worker has come to doubt. A worker that restarts on a journal recording its clock as unresolved
/// stays distrusted although the owner established the clock while it was down: the owner may have
/// done so before the clock went wrong. The next establishment ends it.
#[test]
fn a_worker_started_after_an_establishment_does_not_follow_it() {
    let (_temp, environment, session_id) = a_journal_with_a_record_past_retention();
    let machine = DriftingMachine::fast_by(0);
    let floor = Arc::new(kr_ipc::floor::SharedFloor::in_process(0));
    let mut session = a_worker_on_floor(&machine, &floor, &environment, session_id);
    machine.runs(AN_HOUR);
    machine.steps_back(std::time::Duration::from_secs(60));
    session.observe_time();
    assert_eq!(session.time().trust(), WallClockTrust::Unresolved);
    drop(session);

    machine.owner_establishes(&floor);
    let mut session = a_worker_on_floor(&machine, &floor, &environment, session_id);
    assert_eq!(session.time().trust(), WallClockTrust::Unresolved);
    session.observe_time();
    assert_eq!(
        session.time().trust(),
        WallClockTrust::Unresolved,
        "the establishment was made before this worker began"
    );
    assert_eq!(session.collect_expired(), 0);

    // An establishment made at the very reading the worker restarted at is not an answer either.
    machine.owner_establishes(&floor);
    session.observe_time();
    assert_eq!(session.time().trust(), WallClockTrust::Unresolved);

    machine.runs(std::time::Duration::from_secs(1));
    machine.owner_establishes(&floor);
    session.observe_time();
    assert_eq!(session.time().trust(), WallClockTrust::Trusted);
    assert_eq!(session.collect_expired(), 1);

    // A worker that trusted its clock when it stopped does not take an establishment made before
    // it restarted for its own reason to trust the clock, either.
    let (_temp, environment, session_id) = a_journal_with_a_record_past_retention();
    let machine = DriftingMachine::fast_by(0);
    let floor = Arc::new(kr_ipc::floor::SharedFloor::in_process(0));
    let session = a_worker_on_floor(&machine, &floor, &environment, session_id);
    drop(session);
    machine.runs(std::time::Duration::from_secs(1));
    machine.owner_establishes(&floor);
    machine.runs(std::time::Duration::from_secs(1));
    let mut session = a_worker_on_floor(&machine, &floor, &environment, session_id);
    session.observe_time();
    assert_eq!(session.time().trust(), WallClockTrust::Trusted);
    assert!(
        !session.time().durable_state().0.owner_confirmed,
        "a clock its own time service vouches for is not the owner's"
    );
}

/// KR-REQ-09.12, 09.13: a fence report bigger than one acknowledgement is delivered a page at a
/// time from the journal, every page encodes inside one control frame, and the pages together name
/// every affected action however many there are.
#[test]
fn a_fence_report_too_big_for_one_acknowledgement_is_delivered_a_page_at_a_time() {
    let mut journal = Journal::in_memory().expect("a journal");
    // More than one page, and more than a worker could hold names for in memory: the names are in
    // the journal, so the only bound is the page.
    let affected = kr_protocol::action::MAX_NAMED_FENCED_ACTIONS * 17 + 40;
    for index in 0..affected {
        let action_id = ActionId::new(Uuid::from_bytes(index_bytes(index)));
        journal
            .accept(&Submission {
                action_id,
                ..fresh(1, 1, 1)
            })
            .expect("an admitted intent");
    }
    let (fenced, outcome) = journal.fence_for_revocation(4, None, kr_ipc::now_ms(), 0, 1);
    outcome.expect("the fence runs");
    assert_eq!(
        fenced.named(),
        affected as u64,
        "every affected action is named"
    );

    // The daemon takes the names a page at a time, from where the previous page ended, until the
    // journal says nothing remains. What it ends up with is everything the fence named.
    let mut taken: Vec<kr_protocol::action::FencedAction> = Vec::new();
    let mut from = 0;
    loop {
        let page = journal.evidence_page(4, from).expect("a page");
        let evidence = page.evidence();
        let frame = kr_cbor::to_canonical_vec(&ControlFrame::AuthorityRevisionAck(
            kr_protocol::worker::AuthorityRevisionAck {
                session_id: SessionId::new(kr_ipc::new_uuid()),
                revision: kr_protocol::ids::AuthorityRevision::new(4),
                fence: Some(evidence.clone()),
            },
        ))
        .expect("the acknowledgement encodes");
        let names = page.rejected.len() + page.possibly_executed.len();
        assert!(
            frame.len() < MAX_CONTROL_FRAME_LEN,
            "a page of {names} names encodes to {} bytes",
            frame.len()
        );
        assert!(names <= kr_protocol::action::MAX_NAMED_FENCED_ACTIONS);
        assert_eq!(evidence.omitted.get(), 0, "nothing is omitted: it is paged");
        taken.extend(page.rejected.iter().cloned());
        from += names as u64;
        if page.remaining == 0 {
            break;
        }
    }
    assert_eq!(
        taken.len(),
        affected,
        "the pages together name every action the fence took back"
    );
    for index in 0..affected {
        let action_id = ActionId::new(Uuid::from_bytes(index_bytes(index)));
        assert!(
            taken.iter().any(
                |named| named.action_id == action_id && named.actor_id == actor("device:phone")
            ),
            "action {index} is named under the actor whose action it was"
        );
        let receipt = journal
            .read(actor("device:phone"), action_id)
            .expect("reads")
            .expect("a receipt");
        assert_eq!(receipt.state, ReceiptState::Rejected);
        assert_eq!(receipt.reason.as_ref(), Some(&RejectionReason::Revoked));
    }
}

/// KR-REQ-09.12, 09.13: a revocation's names survive collection, the worker's own restart and
/// every newer revocation, until the daemon has taken them.
#[test]
fn fence_evidence_outlives_collection_and_a_restart_and_every_revocation_until_it_is_taken() {
    let temp = kr_ipc::testing::TempHost::create();
    let path = temp
        .environment()
        .journal_database(SessionId::new(kr_ipc::new_uuid()));
    std::fs::create_dir_all(path.parent().expect("a parent")).expect("the journal directory");
    let caller = actor("device:phone");
    {
        let mut journal = Journal::open(&path).expect("a journal");
        let mut old = at(21, 21, 21, TimestampMs::new(1_000));
        old.actor_id = caller.clone();
        journal.accept(&old).expect("an admitted intent");
        let (fenced, outcome) = journal.fence_for_revocation(4, None, kr_ipc::now_ms(), 0, 1);
        outcome.expect("the fence runs");
        assert_eq!(fenced.rejected, 1);
        // The record it named is now old enough to collect, and from an earlier run. Collection
        // takes the receipt; the revocation's name for it is not the receipt.
        rusqlite::Connection::open(&path)
            .expect("the same database")
            .execute(
                "UPDATE receipts SET created_boot = NULL, created_continuous_ms = NULL",
                [],
            )
            .expect("the record reads as an earlier run's");
        assert_eq!(
            journal
                .prune(TimestampMs::new(RETENTION_MS + 2_000))
                .expect("prunes"),
            1
        );
        let page = journal.evidence_page(4, 0).expect("a page");
        assert_eq!(
            page.rejected,
            vec![kr_protocol::action::FencedAction {
                actor_id: caller.clone(),
                action_id: crate::action(21),
            }],
            "what the revocation owes a caller is not deleted with the receipt"
        );
    }

    // And it survives the worker restarting, because it is in the journal rather than in memory.
    let mut journal = Journal::open(&path).expect("the journal reopens");
    assert_eq!(
        journal.evidence_page(4, 0).expect("a page").rejected.len(),
        1
    );

    // Newer revocations keep them, because a page of them may still be owed: the daemon takes the
    // names a page at a time, and a revision that advanced between two pages would otherwise take
    // the rest of the answer with it. Two revisions pass here, which is what used to be enough to
    // lose them.
    for revision in [5, 6] {
        let (_, outcome) = journal.fence_for_revocation(revision, None, kr_ipc::now_ms(), 0, 1);
        outcome.expect("the fence runs");
        assert_eq!(
            journal.evidence_page(4, 0).expect("a page").rejected.len(),
            1,
            "revision 4's name is still answerable after revision {revision}"
        );
    }

    // The daemon says it has the name, which is what finishes revocation 4. An announcement asks
    // for the page after the names it already holds, and that is the count; the generation is
    // which controller holds them.
    journal
        .note_evidence_delivered(4, 1, 1)
        .expect("the delivery is recorded");
    let (_, outcome) = journal.fence_for_revocation(7, None, kr_ipc::now_ms(), 0, 1);
    outcome.expect("the fence runs");
    let page = journal.evidence_page(4, 0).expect("a page");
    assert!(
        page.rejected.is_empty(),
        "a revocation the daemon has taken the names of keeps none"
    );
    assert_eq!(
        page.omitted, 0,
        "nothing is missing: the daemon holds what this journal forgot"
    );
}

/// KR-REQ-09.12, 09.13: names that go because a daemon stopped taking them are reported as
/// missing rather than as a fence that named nothing.
///
/// Keeping every revocation's names for a daemon that never asks again would grow the journal a
/// revocation at a time. The bound is what stops it; what the bound may not do is let the page
/// that replaces them read as complete. Every announcement is recorded here the way the service
/// records it, because a record per announcement is what the bound has to survive.
#[test]
fn names_a_daemon_never_took_are_bounded_and_the_page_says_how_many_went() {
    let temp = kr_ipc::testing::TempHost::create();
    let path = temp
        .environment()
        .journal_database(SessionId::new(kr_ipc::new_uuid()));
    std::fs::create_dir_all(path.parent().expect("a parent")).expect("the journal directory");
    let caller = actor("device:phone");
    let revisions = MAX_HELD_REVOCATIONS as u64 + 2;
    {
        let mut journal = Journal::open(&path).expect("a journal");
        // One undispatched intent per revocation, so every revocation's fence names exactly one
        // action and no two revocations are about the same one. Each announcement then says what
        // the daemon holds, which for a daemon that never collects a page is nothing.
        for revision in 1..=revisions {
            let byte = u8::try_from(revision).expect("a small revision");
            let mut intent = at(byte, byte, byte, TimestampMs::new(1_000));
            intent.actor_id = caller.clone();
            journal.accept(&intent).expect("an admitted intent");
            let (fenced, outcome) =
                journal.fence_for_revocation(revision, None, kr_ipc::now_ms(), revision - 1, 1);
            outcome.expect("the fence runs");
            assert_eq!(fenced.rejected, 1, "revision {revision} rejects its intent");
            journal
                .note_evidence_delivered(revision, 0, 1)
                .expect("the announcement is recorded");
        }
    }

    // Read back from a journal this host reopened, because what the bound keeps has to be what a
    // restarted worker answers from.
    let journal = Journal::open(&path).expect("the journal reopens");
    let held = (1..=revisions)
        .filter(|revision| {
            !journal
                .evidence_page(*revision, 0)
                .expect("a page")
                .rejected
                .is_empty()
        })
        .count();
    assert!(
        held <= MAX_HELD_REVOCATIONS,
        "at most {MAX_HELD_REVOCATIONS} revocations keep their names, and {held} did"
    );

    // The newest are kept whole, because they are the ones a person is waiting on.
    let newest = journal.evidence_page(revisions, 0).expect("a page");
    assert_eq!(newest.rejected.len(), 1);
    assert_eq!(newest.omitted, 0);

    // The oldest went, and the page says so rather than carrying nothing and reading as a fence
    // that found nothing to take back.
    let oldest = journal.evidence_page(1, 0).expect("a page");
    assert!(oldest.rejected.is_empty(), "the oldest names went");
    assert_eq!(oldest.remaining, 0);
    assert_eq!(
        oldest.omitted, 1,
        "a name that went without reaching the daemon is reported as missing"
    );
    assert_eq!(
        oldest.evidence().omitted.get(),
        1,
        "and the acknowledgement carries the figure"
    );
    assert!(
        journal.evidence_answerable(1).expect("reads"),
        "this journal can still say what that revocation is missing"
    );
}

/// KR-REQ-09.12, 09.13: a revocation this journal can no longer count for is unanswerable rather
/// than empty.
///
/// The counts outlive the names, and they are bounded too. Past that bound this journal cannot say
/// how many names a revocation is missing, and what it must not do is answer as though it had
/// named nothing: absent evidence and empty evidence are different statements.
///
/// KR-REQ-10.45, the part about the status each worker returns: a fence that ran and named nothing
/// is an empty answer, the revision below it, which a joined fence took, has nothing to say, and
/// a revocation this journal cannot count for is not answered as an empty one.
#[test]
fn a_revocation_this_journal_can_no_longer_count_for_is_not_answered_as_an_empty_one() {
    let temp = kr_ipc::testing::TempHost::create();
    let path = temp
        .environment()
        .journal_database(SessionId::new(kr_ipc::new_uuid()));
    std::fs::create_dir_all(path.parent().expect("a parent")).expect("the journal directory");
    let caller = actor("device:phone");
    // Enough revocations for the names of the oldest to go, and then for its count to go as well.
    let revisions = MAX_HELD_REVOCATIONS as u64 * 2 + 2;
    {
        let mut journal = Journal::open(&path).expect("a journal");
        for revision in 1..=revisions {
            let byte = u8::try_from(revision).expect("a small revision");
            let mut intent = at(byte, byte, byte, TimestampMs::new(1_000));
            intent.actor_id = caller.clone();
            journal.accept(&intent).expect("an admitted intent");
            let (_, outcome) =
                journal.fence_for_revocation(revision, None, kr_ipc::now_ms(), revision - 1, 1);
            outcome.expect("the fence runs");
            journal
                .note_evidence_delivered(revision, 0, 1)
                .expect("the announcement is recorded");
        }
    }
    let mut journal = Journal::open(&path).expect("the journal reopens");
    assert!(
        !journal.evidence_answerable(1).expect("reads"),
        "the oldest revocation is one this journal can no longer answer for"
    );
    // And an announcement about it does not make it answerable again. The service records what
    // the daemon holds on every announcement, and a record written now would say the names were
    // all taken, which is the opposite of what happened to them.
    journal
        .note_evidence_delivered(1, 0, 1)
        .expect("the announcement is recorded");
    assert!(
        !journal.evidence_answerable(1).expect("reads"),
        "an announcement does not resurrect a revocation this journal has forgotten"
    );
    assert!(
        journal.evidence_answerable(revisions).expect("reads"),
        "the newest is answerable, because its names are here"
    );
    assert!(
        !journal.evidence_answerable(revisions + 5).expect("reads"),
        "a revocation no fence of this journal ran is not answerable: nothing ran for it"
    );
    // One whose fence ran to its end and named nothing is the empty answer, and the revision below
    // it, which a joined fence took, still has nothing to say.
    let (fenced, outcome) =
        journal.fence_for_revocation(revisions + 5, None, kr_ipc::now_ms(), revisions, 1);
    outcome.expect("the fence runs");
    assert_eq!(fenced.named(), 0);
    assert!(
        journal.evidence_answerable(revisions + 5).expect("reads"),
        "a fence that ran and named nothing is an empty answer"
    );
    assert!(
        !journal.evidence_answerable(revisions + 4).expect("reads"),
        "the revision below it was never fenced by this journal"
    );
}

/// KR-REQ-09.12, 09.13: a fence that failed part way and ran again names nothing new, and its
/// revision is still not an empty one.
///
/// The names the first pass committed are the revision's answer. Once the daemon has taken them the
/// journal forgets them, and what it must then say is that it can no longer count for the
/// revision, not that the fence found nothing to take back.
#[test]
fn a_fence_that_ran_again_after_failing_part_way_is_not_answered_as_one_that_named_nothing() {
    let temp = kr_ipc::testing::TempHost::create();
    let path = temp
        .environment()
        .journal_database(SessionId::new(kr_ipc::new_uuid()));
    std::fs::create_dir_all(path.parent().expect("a parent")).expect("the journal directory");
    let mut journal = Journal::open(&path).expect("a journal");
    let mut intent = at(21, 21, 21, TimestampMs::new(1_000));
    intent.actor_id = actor("device:phone");
    journal.accept(&intent).expect("an admitted intent");

    // The boundary the next fence starts from cannot be written, after the intent was rejected and
    // named: the pass fails with its name committed.
    let other = rusqlite::Connection::open(&path).expect("the same database");
    other
        .execute_batch(
            "CREATE TRIGGER refuse_boundary BEFORE INSERT ON fence_state
                 BEGIN SELECT RAISE(ABORT, 'no room'); END;",
        )
        .expect("the fault is in place");
    let (fenced, outcome) = journal.fence_for_revocation(4, None, kr_ipc::now_ms(), 0, 1);
    assert_eq!(fenced.rejected, 1);
    outcome.expect_err("the boundary is refused");
    other
        .execute_batch("DROP TRIGGER refuse_boundary;")
        .expect("the fault is cleared");

    let (fenced, outcome) = journal.fence_for_revocation(4, None, kr_ipc::now_ms(), 0, 1);
    outcome.expect("the fence runs again");
    assert_eq!(fenced.named(), 0, "the name is already there");
    assert_eq!(
        journal.evidence_page(4, 0).expect("a page").rejected.len(),
        1,
        "the first pass's name is the revision's answer"
    );

    // The daemon takes the name and the next revocation forgets it.
    journal
        .note_evidence_delivered(4, 1, 1)
        .expect("the delivery is recorded");
    let (_, outcome) = journal.fence_for_revocation(5, None, kr_ipc::now_ms(), 0, 1);
    outcome.expect("the next fence runs");
    assert!(
        !journal.evidence_answerable(4).expect("reads"),
        "a revision whose fence named an action is not answered as an empty one once its names are gone"
    );
}

/// KR-REQ-09.12, 09.13: what one controller took is not what a replacement holds.
///
/// The daemon keeps the names it has collected in its own memory, so a replacement starts with
/// none of them. A journal that counted the previous controller's pages as delivered would drop
/// names the new one has never seen and cannot ask for again.
#[test]
fn a_replacement_controller_does_not_inherit_what_the_previous_one_took() {
    let temp = kr_ipc::testing::TempHost::create();
    let path = temp
        .environment()
        .journal_database(SessionId::new(kr_ipc::new_uuid()));
    std::fs::create_dir_all(path.parent().expect("a parent")).expect("the journal directory");
    let caller = actor("device:phone");
    let mut journal = Journal::open(&path).expect("a journal");
    let mut intent = at(31, 31, 31, TimestampMs::new(1_000));
    intent.actor_id = caller.clone();
    journal.accept(&intent).expect("an admitted intent");
    let (fenced, outcome) = journal.fence_for_revocation(4, None, kr_ipc::now_ms(), 0, 1);
    outcome.expect("the fence runs");
    assert_eq!(fenced.rejected, 1);

    // The controller of generation one takes the name.
    journal
        .note_evidence_delivered(4, 1, 1)
        .expect("the delivery is recorded");

    // It is replaced, and the replacement announces the next revocation before it asks about this
    // one. The fence runs for generation two, which holds nothing of what generation one took.
    let (_, outcome) = journal.fence_for_revocation(5, None, kr_ipc::now_ms(), 0, 2);
    outcome.expect("the fence runs");
    let page = journal.evidence_page(4, 0).expect("a page");
    assert_eq!(
        page.rejected.len(),
        1,
        "the name is kept for the controller that has not taken it"
    );
    assert_eq!(page.omitted, 0);

    // And when the bound takes the names, what is left says they are missing rather than that they
    // were taken: the count the previous controller's collection produced is not this one's.
    for revision in 6..=(MAX_HELD_REVOCATIONS as u64 + 8) {
        let byte = u8::try_from(revision).expect("a small revision");
        let mut later = at(byte, byte, byte, TimestampMs::new(1_000));
        later.actor_id = caller.clone();
        journal.accept(&later).expect("an admitted intent");
        let (_, outcome) =
            journal.fence_for_revocation(revision, None, kr_ipc::now_ms(), revision - 1, 2);
        outcome.expect("the fence runs");
    }
    let page = journal.evidence_page(4, 0).expect("a page");
    assert!(page.rejected.is_empty(), "the bound took the names");
    assert_eq!(
        page.omitted, 1,
        "a name the controller asking now never took is reported as missing"
    );

    // Once this controller has taken it, the next revocation forgets it.
    let mut journal = Journal::open(&path).expect("the journal reopens");
    let mut again = at(60, 60, 60, TimestampMs::new(1_000));
    again.actor_id = caller.clone();
    journal.accept(&again).expect("an admitted intent");
    let (_, outcome) = journal.fence_for_revocation(60, None, kr_ipc::now_ms(), 0, 2);
    outcome.expect("the fence runs");
    journal
        .note_evidence_delivered(60, 1, 2)
        .expect("the delivery is recorded");
    let mut last = at(61, 61, 61, TimestampMs::new(1_000));
    last.actor_id = caller.clone();
    journal.accept(&last).expect("an admitted intent");
    let (_, outcome) = journal.fence_for_revocation(61, None, kr_ipc::now_ms(), 0, 2);
    outcome.expect("the fence runs");
    assert!(
        journal
            .evidence_page(60, 0)
            .expect("a page")
            .rejected
            .is_empty(),
        "a revocation this controller has taken the names of keeps none"
    );
}

/// KR-REQ-09.12, 09.13: a journal an earlier build of this schema wrote keeps answering.
///
/// `fence_delivery` gained the generation that took a revocation's names after the first build
/// that wrote this schema version. A journal from before that has the table without the column,
/// and `CREATE TABLE IF NOT EXISTS` leaves it alone, so the column is added when the journal is
/// opened. Nought is what an older record's generation reads as, which matches no controller this
/// host accepts: what it says is that nobody has taken those names.
#[test]
fn a_delivery_record_an_earlier_build_wrote_keeps_its_names_until_this_daemon_takes_them() {
    let temp = kr_ipc::testing::TempHost::create();
    let path = temp
        .environment()
        .journal_database(SessionId::new(kr_ipc::new_uuid()));
    std::fs::create_dir_all(path.parent().expect("a parent")).expect("the journal directory");
    let caller = actor("device:phone");
    {
        let mut journal = Journal::open(&path).expect("a journal");
        let mut intent = at(41, 41, 41, TimestampMs::new(1_000));
        intent.actor_id = caller.clone();
        journal.accept(&intent).expect("an admitted intent");
        let (_, outcome) = journal.fence_for_revocation(4, None, kr_ipc::now_ms(), 0, 1);
        outcome.expect("the fence runs");
        journal
            .note_evidence_delivered(4, 1, 1)
            .expect("the delivery is recorded");
    }
    // The table as the earlier build wrote it: the same rows, without the generation.
    rusqlite::Connection::open(&path)
        .expect("the same database")
        .execute_batch(
            "CREATE TABLE fence_delivery_old (
                 revision  INTEGER PRIMARY KEY,
                 named     INTEGER NOT NULL,
                 delivered INTEGER NOT NULL
             );
             INSERT INTO fence_delivery_old (revision, named, delivered)
                 SELECT revision, named, delivered FROM fence_delivery;
             DROP TABLE fence_delivery;
             ALTER TABLE fence_delivery_old RENAME TO fence_delivery;",
        )
        .expect("the journal reads as an earlier build's");

    let mut journal = Journal::open(&path).expect("the journal reopens");
    let (_, outcome) = journal.fence_for_revocation(5, None, kr_ipc::now_ms(), 0, 1);
    outcome.expect("the fence runs");
    assert_eq!(
        journal.evidence_page(4, 0).expect("a page").rejected.len(),
        1,
        "what an earlier build recorded is not read as taken by the daemon asking now"
    );
    journal
        .note_evidence_delivered(4, 1, 1)
        .expect("the delivery is recorded");
    let (_, outcome) = journal.fence_for_revocation(6, None, kr_ipc::now_ms(), 0, 1);
    outcome.expect("the fence runs");
    assert!(
        journal
            .evidence_page(4, 0)
            .expect("a page")
            .rejected
            .is_empty(),
        "and once this daemon has taken them, they go"
    );
}

// Keep the close at admission through the refusal checks, including an assertion failure.
struct HeldClose(Option<kr_worker::runtime::CloseGate>);

impl Drop for HeldClose {
    fn drop(&mut self) {
        if let Some(gate) = self.0.take() {
            gate.release();
        }
    }
}

/// KR-REQ-09.09: a refusal moved before the marker keeps its place in the order.
///
/// A session that has begun closing refuses a resize, and so does an attachment identifier this
/// connection does not hold. Both are refusals this host can decide, and the caller is told the
/// one it was always told: the identifier is answered before the session's own state, because that
/// is the order the request is read in rather than the order the effect happens to check.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refusal_moved_before_the_marker_keeps_its_place_in_the_order() {
    let host = host().await;
    let mut client = cli(&host).await;
    let caller = actor(&format!("local:{}", kr_ipc::paths::current_uid()));

    // The session begins closing, so a resize is refused by the session as well.
    let (_, gate) = host
        .service
        .runtime()
        .close(kr_protocol::session::ClosureReason::CloseRequested);

    let _held = HeldClose(Some(gate));
    let resize = MutationRequest {
        method: Method::TerminalResize.into(),
        params: ParamsValue::from_typed(&kr_protocol::attachment::TerminalResizeParams {
            attachment_id: kr_protocol::ids::AttachmentId::new(kr_ipc::new_uuid()),
            dimensions: Dimensions::new(100, 30),
            expected_geometry_epoch: host.service.runtime().session().geometry().epoch,
        })
        .expect("encodes"),
        ..close_mutation(
            &client,
            &host,
            DEFAULT_MUTATION_TTL.get(),
            ParamsValue::empty(),
        )
    };
    let named = resize.action_id;
    let Outcome::Error(error) = send_mutation(&mut client, resize).await else {
        panic!("a resize naming an attachment this connection does not hold is refused");
    };
    assert_eq!(
        error.code,
        ErrorCode::AmbiguousAttachment,
        "the identifier is answered before the session's own state"
    );
    rejected(&host, &caller, named);
}

/// KR-REQ-09.12, 09.13: a rejection whose name the store refuses is not a rejection.
///
/// The receipt, its event and the name a revocation owes are one transaction. A rejection
/// committed without its name would be an action the result owes and cannot produce, and the next
/// pass would not find it: a pass selects intents that are still accepted, and a rejected one is
/// not. So a failure at the name has to take the rejection back with it.
#[test]
fn a_rejection_whose_name_cannot_be_written_leaves_the_receipt_where_it_was() {
    let temp = kr_ipc::testing::TempHost::create();
    let path = temp
        .environment()
        .journal_database(SessionId::new(kr_ipc::new_uuid()));
    std::fs::create_dir_all(path.parent().expect("a parent")).expect("the journal directory");
    let mut journal = Journal::open(&path).expect("a journal");
    let caller = actor("device:phone");
    let mut submission = fresh(21, 21, 21);
    submission.actor_id = caller.clone();
    journal.accept(&submission).expect("an admitted intent");
    let admitted = journal
        .read(caller.clone(), crate::action(21))
        .expect("reads")
        .expect("a receipt");
    let events_before = recorded_events(&path);

    // The store refuses the name rather than the rejection. This is the write that happens last in
    // the transaction, so what it proves is what the other two do when it fails.
    rusqlite::Connection::open(&path)
        .expect("the same database")
        .execute_batch(
            "CREATE TRIGGER refuse_name BEFORE INSERT ON fence_evidence
             BEGIN SELECT RAISE(ABORT, 'this store refused the name'); END;",
        )
        .expect("the store will refuse the name");
    let (fenced, outcome) = journal.fence_for_revocation(4, None, kr_ipc::now_ms(), 0, 1);
    assert!(outcome.is_err(), "the pass could not name what it rejected");
    assert_eq!(fenced.rejected, 0, "nothing was rejected: {fenced:?}");

    let held = journal
        .read(caller.clone(), crate::action(21))
        .expect("reads")
        .expect("a receipt");
    assert_eq!(
        held.state,
        ReceiptState::Accepted,
        "the rejection went back with the name"
    );
    assert_eq!(held.revision, admitted.revision);
    assert!(held.reason.0.is_none());
    assert_eq!(
        recorded_events(&path),
        events_before,
        "and so did the event it appended"
    );
    assert!(
        journal
            .evidence_page(4, 0)
            .expect("a page")
            .rejected
            .is_empty()
    );

    // The store accepts the name, and the next pass finds the intent exactly where it was.
    rusqlite::Connection::open(&path)
        .expect("the same database")
        .execute_batch("DROP TRIGGER refuse_name;")
        .expect("the store accepts writes again");
    let (second, outcome) = journal.fence_for_revocation(4, None, kr_ipc::now_ms(), 0, 1);
    outcome.expect("the pass finishes");
    assert_eq!(second.rejected, 1);
    let rejected = journal
        .read(caller.clone(), crate::action(21))
        .expect("reads")
        .expect("a receipt");
    assert_eq!(rejected.state, ReceiptState::Rejected);
    assert_eq!(rejected.reason.as_ref(), Some(&RejectionReason::Revoked));
    assert_eq!(
        journal.evidence_page(4, 0).expect("a page").rejected,
        vec![kr_protocol::action::FencedAction {
            actor_id: caller,
            action_id: crate::action(21),
        }]
    );
}

/// How many state changes this journal has recorded.
fn recorded_events(path: &std::path::Path) -> i64 {
    rusqlite::Connection::open(path)
        .expect("the same database")
        .query_row("SELECT COUNT(*) FROM receipt_events", [], |row| row.get(0))
        .expect("counts the events")
}

/// The identifier bytes of the `index`th action of a large fence.
fn index_bytes(index: usize) -> [u8; 16] {
    let mut bytes = [0; 16];
    bytes[..8].copy_from_slice(&(index as u64 + 1).to_be_bytes());
    bytes
}

/// KR-REQ-09.14: a collection this host could not finish is recorded against the session, and the
/// session goes on serving: maintenance is not something a caller waits for or is refused by.
#[test]
fn a_collection_that_fails_is_recorded_and_the_session_keeps_serving() {
    let temp = kr_ipc::testing::TempHost::create();
    let environment = temp.environment();
    let session_id = SessionId::new(kr_ipc::new_uuid());
    let path = environment.journal_database(session_id);
    std::fs::create_dir_all(path.parent().expect("a parent")).expect("the journal directory");
    record_from_an_earlier_run(&path, 60);
    owner_confirmed_clock(&path);
    // The store refuses the write the collection has to make. A trigger is how a test arranges
    // that deterministically; what it stands for is a full disk or a store that cannot be written.
    let refuse = "CREATE TRIGGER refuse_collection BEFORE DELETE ON receipts
                  BEGIN SELECT RAISE(ABORT, 'this store refused the write'); END;";
    rusqlite::Connection::open(&path)
        .expect("the same database")
        .execute_batch(refuse)
        .expect("the store will refuse the collection");
    let mut session = Session::open(session_config(&environment, session_id)).expect("opens");
    assert!(
        session.journal_failure().is_none(),
        "the journal opened: {:?}",
        session.journal_failure()
    );

    // The collection fails. Nothing is returned to a caller, the failure is recorded, and this
    // session is still answerable: the collection did not leave a lock behind it.
    assert_eq!(session.collect_expired(), 0);
    assert!(
        session.journal_failure().is_some(),
        "a collection this host could not finish is recorded; this host's clock is {}",
        clock_state(&session)
    );
    assert_eq!(
        session.state(),
        kr_protocol::session::SessionState::Creating
    );
    assert!(session.attachments().is_empty());
    assert_eq!(session.geometry().dimensions, Dimensions::new(80, 24));

    // And once the store accepts writes again, the collection it owed happens on the next run.
    rusqlite::Connection::open(&path)
        .expect("the same database")
        .execute_batch("DROP TRIGGER refuse_collection;")
        .expect("the store accepts writes again");
    assert_eq!(
        session.collect_expired(),
        1,
        "the record past the retention period goes on the next run"
    );
}

/// KR-REQ-09.12, 09.13: a fence that failed part way names what it did reject when it runs again,
/// and its window is a position in this journal's own order rather than a reading of the clock.
#[test]
fn a_fence_that_failed_part_way_names_what_both_passes_did() {
    let temp = kr_ipc::testing::TempHost::create();
    let path = temp
        .environment()
        .journal_database(SessionId::new(kr_ipc::new_uuid()));
    std::fs::create_dir_all(path.parent().expect("a parent")).expect("the journal directory");
    let mut journal = Journal::open(&path).expect("a journal");
    let caller = actor("device:phone");
    for byte in [11_u8, 12, 13] {
        let mut submission = fresh(byte, byte, byte);
        submission.actor_id = caller.clone();
        journal.accept(&submission).expect("an admitted intent");
    }
    // The store refuses the rejection of one of them, so the pass stops there. Which one is
    // decided by the journal's own order, so the assertion below is about the count rather than
    // about a particular identifier.
    rusqlite::Connection::open(&path)
        .expect("the same database")
        .execute_batch(
            "CREATE TRIGGER refuse_one BEFORE UPDATE OF state ON receipts
             WHEN new.state = 'rejected' AND old.action_id = x'0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d'
             BEGIN SELECT RAISE(ABORT, 'this store refused the write'); END;",
        )
        .expect("the store will refuse one rejection");
    let (first, outcome) = journal.fence_for_revocation(4, None, kr_ipc::now_ms(), 0, 1);
    assert!(outcome.is_err(), "the pass did not finish");
    assert!(
        first.rejected > 0 && first.rejected < 3,
        "the pass rejected some of them: {first:?}"
    );

    // The second pass runs from the same boundary, because the first never reached the end. What
    // it rejects, added to what the first did, is all three.
    rusqlite::Connection::open(&path)
        .expect("the same database")
        .execute_batch("DROP TRIGGER refuse_one;")
        .expect("the store accepts writes again");
    let (_, outcome) = journal.fence_for_revocation(4, None, kr_ipc::now_ms(), 0, 1);
    let reached = outcome.expect("the pass finishes");
    assert!(reached > 0, "the fence reports where the journal stood");
    let page = journal.evidence_page(4, 0).expect("a page");
    assert_eq!(
        page.rejected.len(),
        3,
        "the two passes together name every intent the revocation took back"
    );
    assert_eq!(page.remaining, 0);
    for byte in [11_u8, 12, 13] {
        let receipt = journal
            .read(caller.clone(), crate::action(byte))
            .expect("reads")
            .expect("a receipt");
        assert_eq!(receipt.state, ReceiptState::Rejected);
        assert_eq!(receipt.reason.as_ref(), Some(&RejectionReason::Revoked));
    }

    // And an action that settled after that boundary is named whatever the wall clock reads. Its
    // receipt is stamped an hour in the past, which is what a rollback between two revocations
    // leaves behind; the boundary is the journal's own order, so the action is still in the window.
    let mut later = fresh(14, 14, 14);
    later.actor_id = caller.clone();
    later.now_ms = TimestampMs::new(kr_ipc::now_ms().get().saturating_sub(3_600_000));
    journal.accept(&later).expect("an admitted intent");
    journal
        .mark_dispatching(caller.clone(), crate::action(14), later.now_ms)
        .expect("marks");
    journal
        .settle(
            caller.clone(),
            crate::action(14),
            ReceiptState::Applied,
            None,
            None,
            later.now_ms,
        )
        .expect("settles");
    let (third, outcome) = journal.fence_for_revocation(4, None, kr_ipc::now_ms(), reached, 1);
    outcome.expect("the pass finishes");
    assert_eq!(third.possibly_executed, 1);
    let page = journal.evidence_page(4, 0).expect("a page");
    assert_eq!(
        page.possibly_executed
            .iter()
            .map(|action| action.action_id)
            .collect::<Vec<_>>(),
        vec![crate::action(14)],
        "an action that ran after the previous fence is named however its stamp reads"
    );
}

/// A window the host can refuse is refused before the marker, not after it.
///
/// Both answers about where a window may go are about the request: a caller shown the live screen
/// and no retained content beyond it may not look above it, and a window whose smallest screen will
/// not cross the queue this attachment holds cannot be installed. Neither depends on anything the
/// report would change, so both belong before the marker that says the effect may have happened.
/// Raised after it, each would be an outcome nobody can read and the requests behind it would wait
/// on a receipt that never resolves.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_window_the_host_can_refuse_never_reaches_the_marker() {
    let host = host().await;
    let mut client = cli(&host).await;
    let caller = actor(&format!("local:{}", kr_ipc::paths::current_uid()));

    let mut requested = kr_protocol::scalars::CanonicalSet::new();
    requested.insert(kr_protocol::attachment::AttachmentCapability::ObserveTerminal);
    let attached: kr_protocol::attachment::SessionAttachResult = client
        .mutate(
            Method::SessionAttach,
            ActionId::new(kr_ipc::new_uuid()),
            target(&host),
            &kr_protocol::attachment::SessionAttachParams {
                session_id: host.session_id,
                mode: kr_protocol::attachment::AttachMode::Terminal,
                claim_geometry: false,
                dimensions: Nullable::some(Dimensions::new(40, 10)),
                terminal_profile_id: Nullable::some("xterm-256color".to_owned()),
                requested,
            },
        )
        .await
        .expect("reaches the worker")
        .expect("the attachment is accepted")
        .to_typed()
        .expect("decodes");
    let attachment_id = attached.attachment.attachment_id;

    // The narrowing a forwarded caller is given: the screen that is showing, and no retained
    // content beyond it.
    host.service
        .runtime()
        .session()
        .narrow_content(attachment_id, kr_worker::render::Scope::LiveScreen);

    let above = MutationRequest {
        method: Method::AttachmentViewport.into(),
        params: ParamsValue::from_typed(&kr_protocol::attachment::AttachmentViewportParams {
            attachment_id,
            dimensions: Dimensions::new(40, 10),
            position: Nullable::some(kr_protocol::attachment::ViewportPosition::Above(
                kr_protocol::scalars::U64::new(40),
            )),
            column: U64::ZERO,
        })
        .expect("encodes"),
        ..close_mutation(
            &client,
            &host,
            DEFAULT_MUTATION_TTL.get(),
            ParamsValue::empty(),
        )
    };
    let named = above.action_id;
    let Outcome::Error(error) = send_mutation(&mut client, above).await else {
        panic!("an attachment shown the live screen cannot place its window above it");
    };
    assert_eq!(error.code, ErrorCode::UnsupportedCapability);
    {
        let mut session = host.service.runtime().session();
        let journal = session.journal_mut().expect("a journal");
        let receipt = journal
            .read(caller.clone(), named)
            .expect("reads")
            .expect("the intent was committed before it was revalidated");
        assert_eq!(
            receipt.state,
            ReceiptState::Rejected,
            "the host could decide this, so it never wrote a dispatch marker"
        );
    }

    // The other answer this path can give is about the queue a window has to cross, which needs
    // a session with rows above its live page; `kr-worker/tests/snapshot.rs` asks that one of
    // `Session::viewportable` directly, which is the same call this dispatch makes before its
    // marker.
}

// ---------------------------------------------------------------------------------------------
// KR-REQ-24.27: what a receipt carries beyond its metadata, where privacy mode withholds it
// ---------------------------------------------------------------------------------------------

/// What the journal on disk holds of one receipt, read through a connection of its own: its state,
/// whether it carries the intent envelope, and whether it holds a result.
///
/// The worker is stopped just after a commit when this is read, so what a second connection sees
/// is the committed state a crash at that point leaves for the next reader of the store.
fn held_on_disk(store: &std::path::Path, action_id: ActionId) -> (String, bool, bool) {
    rusqlite::Connection::open_with_flags(
        store,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .expect("opens the store")
    .query_row(
        "SELECT state, intent IS NOT NULL,
                EXISTS (SELECT 1 FROM results
                        WHERE results.actor_id = receipts.actor_id
                          AND results.action_id = receipts.action_id)
         FROM receipts WHERE action_id = ?1",
        [action_id.get().as_bytes().as_slice()],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )
    .expect("the receipt is on disk")
}

/// Sends `mutation` and holds the worker the moment after the receipt it settles or rejects has
/// committed, and returns what the journal on disk holds of that action then.
///
/// The worker is let go afterwards and its answer is returned with the connection, so a case can
/// go on with a worker that has finished.
async fn held_on_disk_at_settlement<C: Codec + Send + 'static>(
    host: &Host,
    mut client: Client<C>,
    mutation: MutationRequest,
) -> ((String, bool, bool), Outcome, Client<C>) {
    let (arrived, release) = host
        .service
        .runtime()
        .session()
        .journal_mut()
        .expect("a journal")
        .stall_after_next_settlement();
    let action = mutation.action_id;
    let sending = tokio::spawn(async move {
        let outcome = send_mutation(&mut client, mutation).await;
        (client, outcome)
    });
    tokio::time::timeout(std::time::Duration::from_secs(60), arrived)
        .await
        .expect("the worker reaches its settlement")
        .expect("the settlement is reported");
    let held = held_on_disk(&host.journal_path, action);
    release.send(()).expect("the worker is let go");
    let (client, outcome) = sending.await.expect("the client's task ends");
    (held, outcome, client)
}

/// KR-REQ-24.27: a worker that stops the moment after an action settled under privacy mode, which
/// is where a crash leaves exactly what the commit holds, leaves neither the result the action
/// produced nor the envelope its caller sent on its disk. The control is the same stop with
/// privacy mode off, which leaves both.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_worker_that_stops_as_an_action_settles_under_privacy_mode_leaves_no_content_on_disk() {
    for private in [true, false] {
        let host = host().await;
        if private {
            host.service
                .runtime()
                .session()
                .enable_privacy(kr_worker::privacy::PrivacyGeneration::new(1), &mut [])
                .expect("privacy mode is turned on");
        }
        let client = controller_client(&host).await;
        let mutation = close_mutation(
            &client,
            &host,
            DEFAULT_MUTATION_TTL.get(),
            ParamsValue::empty(),
        );
        let action = mutation.action_id;
        let (held, outcome, mut client) = held_on_disk_at_settlement(&host, client, mutation).await;
        assert!(matches!(outcome, Outcome::Ok(_)), "the close is accepted");
        client
            .confirm_delivery(action)
            .await
            .expect("the delivery is confirmed");

        let (state, envelope, result) = held;
        assert_eq!(state, "applied", "the commit is on disk");
        assert_eq!(
            (envelope, result),
            (!private, !private),
            "what a crash right after the commit leaves (privacy mode on: {private})"
        );
    }
}

/// KR-REQ-24.27: a rejection the host decides before it dispatches commits the receipt without the
/// envelope its caller sent while privacy mode is on, and keeps it while privacy mode is off. The
/// rejection has no later step: what the commit holds is what a crash leaves.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_rejection_under_privacy_mode_commits_the_receipt_without_the_envelope() {
    for private in [true, false] {
        let host = host().await;
        let mut client = cli(&host).await;
        let attachment = attach(&mut client, &host).await;
        if private {
            host.service
                .runtime()
                .session()
                .enable_privacy(kr_worker::privacy::PrivacyGeneration::new(1), &mut [])
                .expect("privacy mode is turned on");
        }
        // An input release from an attachment that holds no lease, which the host decides before
        // it writes a marker.
        let release = MutationRequest {
            method: Method::InputRelease.into(),
            params: ParamsValue::from_typed(&kr_protocol::input::InputReleaseParams {
                session_id: host.session_id,
                attachment_id: attachment,
                epoch: kr_protocol::ids::InputLeaseEpoch::new(9),
                after_input: None,
                fenced_report: false,
            })
            .expect("encodes"),
            ..close_mutation(
                &client,
                &host,
                DEFAULT_MUTATION_TTL.get(),
                ParamsValue::empty(),
            )
        };
        let (held, outcome, _client) = held_on_disk_at_settlement(&host, client, release).await;
        let Outcome::Error(error) = outcome else {
            panic!("a release from an attachment that holds no lease is refused");
        };
        assert_eq!(error.code, ErrorCode::LeaseLost);

        let (state, envelope, result) = held;
        assert_eq!(state, "rejected", "the commit is on disk");
        assert_eq!(
            (envelope, result),
            (!private, false),
            "what a crash right after the rejection leaves (privacy mode on: {private})"
        );
    }
}

// ---------------------------------------------------------------------------------------------
// KR-REQ-12.18, KR-REQ-23.24: an operation a channel carried ends unknown for good, and does not
// stand in the way of the next request; every other unknown outcome still does
// ---------------------------------------------------------------------------------------------

/// Records an action for the approval-answer method and settles it as unknown at `at_ms`: as a
/// channel end when `channel_end` is set, as any other unknown outcome when it is not.
fn settled_unknown(
    journal: &mut Journal,
    action_byte: u8,
    subject_byte: u8,
    channel_end: bool,
    at_ms: u64,
) {
    let phone = actor("device:phone");
    journal
        .accept(&submission(action_byte, action_byte, subject_byte))
        .expect("an intent");
    journal
        .mark_dispatching(phone.clone(), action(action_byte), TimestampMs::new(at_ms))
        .expect("the marker is committed");
    let failure = kr_protocol::error::ProtocolError::new(
        ErrorCode::OutcomeUnknown,
        "nobody can establish what became of it",
    );
    let settled = if channel_end {
        journal.settle_channel_end(
            phone,
            action(action_byte),
            failure,
            kr_protocol::broker::ActionProvenance::AuthenticatedHookResponse,
            TimestampMs::new(at_ms + 1),
        )
    } else {
        journal.settle(
            phone,
            action(action_byte),
            ReceiptState::Unknown,
            None,
            Some(failure),
            TimestampMs::new(at_ms + 1),
        )
    }
    .expect("the outcome is recorded");
    assert_eq!(
        settled.state,
        ReceiptState::Unknown,
        "a channel end is an unknown receipt"
    );
}

/// The action the hold would name for the approval-answer method and the subject `subject_byte`.
fn held_by(journal: &Journal, subject_byte: u8) -> Option<ActionId> {
    journal
        .uncertain_for_subject(
            &actor("device:phone"),
            Method::AgentApprovalRespond,
            Digest256::from_bytes([subject_byte; 32]),
        )
        .expect("reads")
        .map(|(action_id, _)| action_id)
}

/// KR-REQ-12.18: a receipt that ended as a channel end stays `unknown`, and a fresh request for its
/// subject is not held back by it.
#[test]
fn a_channel_end_stays_unknown_and_does_not_stand_in_the_way_of_a_fresh_request() {
    let mut journal = Journal::in_memory().expect("a journal");
    settled_unknown(&mut journal, 1, 7, true, 2_000);
    assert_eq!(
        held_by(&journal, 7),
        None,
        "nothing will ever change what a channel end says, so it has no result to show first"
    );
    let receipt = journal
        .read(actor("device:phone"), action(1))
        .expect("reads")
        .expect("a receipt");
    assert_eq!(receipt.state, ReceiptState::Unknown);
    assert_eq!(
        receipt.error.as_ref().map(|error| error.code),
        Some(ErrorCode::OutcomeUnknown)
    );
}

/// KR-REQ-23.24: the unknown outcome of any other transport still stands in the way of a fresh
/// request for its subject, as it always did.
#[test]
fn an_unknown_outcome_that_is_not_a_channel_end_still_stands_in_the_way() {
    let mut journal = Journal::in_memory().expect("a journal");
    settled_unknown(&mut journal, 1, 7, false, 2_000);
    assert_eq!(held_by(&journal, 7), Some(action(1)));
}

/// Records an action for the approval-answer method, commits its dispatch marker as a channel's
/// operation when `channel` is set and as any other operation's when it is not, and leaves it
/// there, as a worker that stops between the marker and the end does.
fn marked_and_left(journal: &mut Journal, action_byte: u8, subject_byte: u8, channel: bool) {
    let phone = actor("device:phone");
    journal
        .accept(&submission(action_byte, action_byte, subject_byte))
        .expect("an intent");
    let marked = if channel {
        journal.mark_dispatching_while(
            phone,
            action(action_byte),
            Some(kr_protocol::broker::ActionProvenance::AuthenticatedHookResponse),
            TimestampMs::new(2_000),
            || Ok(()),
        )
    } else {
        journal.mark_dispatching(phone, action(action_byte), TimestampMs::new(2_000))
    };
    assert_eq!(
        marked.expect("the marker is committed").state,
        ReceiptState::Dispatching
    );
}

/// KR-REQ-12.18: an operation a channel carries that a restart finds between its dispatch marker
/// and its end is a channel end after the restart: its receipt reads unknown, the provenance it
/// went by is kept, and a fresh request for its subject is not held back by it.
#[test]
fn a_restart_leaves_the_receipt_of_a_channels_operation_a_channel_end() {
    let mut journal = Journal::in_memory().expect("a journal");
    marked_and_left(&mut journal, 1, 7, true);
    assert_eq!(
        journal
            .resolve_unfinished_dispatches(TimestampMs::new(9_000))
            .expect("the markers are resolved"),
        1
    );
    let receipt = journal
        .read(actor("device:phone"), action(1))
        .expect("reads")
        .expect("a receipt");
    assert_eq!(receipt.state, ReceiptState::Unknown);
    assert_eq!(
        journal
            .channel_end_provenance(&actor("device:phone"), action(1))
            .expect("reads"),
        Some(kr_protocol::broker::ActionProvenance::AuthenticatedHookResponse),
        "the mark committed with the marker survives the recovery"
    );
    assert_eq!(
        held_by(&journal, 7),
        None,
        "a channel end holds no later message of its subject back"
    );
}

/// KR-REQ-23.24: an operation of any other transport that a restart finds between its dispatch
/// marker and its end is an unknown that holds its subject, as it always did.
#[test]
fn a_restart_leaves_the_receipt_of_any_other_operation_an_unknown_that_holds() {
    let mut journal = Journal::in_memory().expect("a journal");
    marked_and_left(&mut journal, 1, 7, false);
    assert_eq!(
        journal
            .resolve_unfinished_dispatches(TimestampMs::new(9_000))
            .expect("the markers are resolved"),
        1
    );
    assert_eq!(
        journal
            .channel_end_provenance(&actor("device:phone"), action(1))
            .expect("reads"),
        None
    );
    assert_eq!(held_by(&journal, 7), Some(action(1)));
}

/// KR-REQ-12.18: the mark a channel's operation is given with its marker says where it ends
/// unknown for good, so an operation that ends any other way, with a result, loses it.
#[test]
fn an_operation_marked_as_a_channels_that_ends_another_way_loses_its_mark() {
    let mut journal = Journal::in_memory().expect("a journal");
    marked_and_left(&mut journal, 1, 7, true);
    let ended = journal
        .settle(
            actor("device:phone"),
            action(1),
            ReceiptState::Applied,
            None,
            None,
            TimestampMs::new(3_000),
        )
        .expect("the result is recorded");
    assert_eq!(ended.state, ReceiptState::Applied);
    assert_eq!(
        journal
            .channel_end_provenance(&actor("device:phone"), action(1))
            .expect("reads"),
        None,
        "a receipt that did not end unknown is not a channel end"
    );
}

/// KR-REQ-23.24: a channel end hides no other unknown outcome of its subject, whichever of the two
/// came last.
#[test]
fn a_channel_end_never_hides_another_unknown_outcome_of_the_same_subject() {
    let mut journal = Journal::in_memory().expect("a journal");
    settled_unknown(&mut journal, 1, 7, false, 2_000);
    settled_unknown(&mut journal, 2, 7, true, 4_000);
    assert_eq!(
        held_by(&journal, 7),
        Some(action(1)),
        "the channel end is newer, and the older unknown outcome still holds"
    );
    settled_unknown(&mut journal, 3, 7, false, 6_000);
    settled_unknown(&mut journal, 4, 7, true, 8_000);
    assert_eq!(
        held_by(&journal, 7),
        Some(action(3)),
        "the newest unknown outcome that is not a channel end is the one that holds"
    );
}

/// KR-REQ-12.09: an answer a channel carried records the provenance it reached the application by,
/// and the record is stored with the receipt: a journal opened again reads it, and reads none for
/// an unknown outcome that is not a channel end.
#[test]
fn a_channel_end_stores_the_provenance_its_answer_went_by() {
    let temp = kr_ipc::testing::TempHost::create();
    let path = temp
        .environment()
        .journal_database(SessionId::new(kr_ipc::new_uuid()));
    {
        let mut journal = Journal::open(&path).expect("a journal");
        settled_unknown(&mut journal, 1, 7, true, 2_000);
        settled_unknown(&mut journal, 2, 8, false, 4_000);
    }
    let journal = Journal::open(&path).expect("the journal opens again");
    assert_eq!(
        journal
            .channel_end_provenance(&actor("device:phone"), action(1))
            .expect("reads"),
        Some(kr_protocol::broker::ActionProvenance::AuthenticatedHookResponse),
        "the receipt of a channel's answer carries the provenance it went by"
    );
    assert_eq!(
        journal
            .channel_end_provenance(&actor("device:phone"), action(2))
            .expect("reads"),
        None,
        "an unknown outcome of another transport carries none"
    );
    assert_eq!(
        journal
            .channel_end_provenance(&actor("device:phone"), action(3))
            .expect("reads"),
        None,
        "a receipt nobody wrote has none"
    );
}

/// KR-REQ-12.09: the provenance stored with a channel end is kept when the same receipt is settled
/// again by a word that names none, as the upstream's late word does for an unknown outcome.
#[test]
fn a_later_settlement_of_a_channel_end_keeps_the_provenance_it_stored() {
    let mut journal = Journal::in_memory().expect("a journal");
    settled_unknown(&mut journal, 1, 7, true, 2_000);
    let settled = journal
        .settle(
            actor("device:phone"),
            action(1),
            ReceiptState::Applied,
            None,
            None,
            TimestampMs::new(3_000),
        )
        .expect("the late word settles the unknown outcome");
    assert_eq!(settled.state, ReceiptState::Applied);
    assert_eq!(
        journal
            .channel_end_provenance(&actor("device:phone"), action(1))
            .expect("reads"),
        Some(kr_protocol::broker::ActionProvenance::AuthenticatedHookResponse),
        "settling the receipt again does not erase how the answer went"
    );
}

/// KR-REQ-12.18: a journal an earlier build of this schema version wrote has no column for the
/// mark. Opening it adds the column, keeps every unknown outcome it holds as one that stands in the
/// way and as one that records no provenance, and lets the next channel end be recorded with its
/// provenance.
#[test]
fn a_journal_without_the_channel_provenance_column_gets_it_when_opened() {
    let temp = kr_ipc::testing::TempHost::create();
    let path = temp
        .environment()
        .journal_database(SessionId::new(kr_ipc::new_uuid()));
    {
        let mut journal = Journal::open(&path).expect("a journal");
        settled_unknown(&mut journal, 1, 7, false, 2_000);
    }
    {
        let connection = rusqlite::Connection::open(&path).expect("the file opens");
        connection
            .execute_batch("ALTER TABLE receipts DROP COLUMN channel_provenance;")
            .expect("the column is gone, as an earlier build left the table");
    }

    let mut journal = Journal::open(&path).expect("the earlier journal opens");
    assert_eq!(
        held_by(&journal, 7),
        Some(action(1)),
        "an unknown outcome an earlier build recorded still stands in the way"
    );
    assert_eq!(
        journal
            .channel_end_provenance(&actor("device:phone"), action(1))
            .expect("reads"),
        None,
        "an unknown outcome an earlier build recorded names no provenance"
    );
    settled_unknown(&mut journal, 2, 8, true, 4_000);
    assert_eq!(
        held_by(&journal, 8),
        None,
        "the column is there, and a channel end recorded in it does not hold"
    );
    assert_eq!(
        journal
            .channel_end_provenance(&actor("device:phone"), action(2))
            .expect("reads"),
        Some(kr_protocol::broker::ActionProvenance::AuthenticatedHookResponse),
        "and the provenance is recorded with it"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_missing_privacy_row_withholds_the_close_result_on_read_and_replay() {
    let host = host().await;
    let mut client = controller_client(&host).await;
    let mutation = close_mutation(
        &client,
        &host,
        DEFAULT_MUTATION_TTL.get(),
        ParamsValue::empty(),
    );
    let action = mutation.action_id;
    assert!(matches!(
        send_mutation(&mut client, mutation.clone()).await,
        Outcome::Ok(_)
    ));
    client.confirm_delivery(action).await.expect("confirm");
    tokio::time::timeout(
        std::time::Duration::from_secs(30),
        host.service.runtime().wait_closed(),
    )
    .await
    .expect("closed");
    assert_eq!(
        held_on_disk(&host.journal_path, action),
        ("applied".to_owned(), true, true)
    );
    let db = rusqlite::Connection::open(&host.journal_path).expect("journal");
    db.execute_batch("DELETE FROM privacy")
        .expect("missing row");
    let read = send_request(
        &mut client,
        Request {
            request_id: RequestId::new(5),
            method: Method::ActionRead.into(),
            method_version: MethodVersion::V1,
            params: ParamsValue::from_typed(&kr_protocol::receipt::ActionReadParams {
                action_id: action,
                session_id: None,
            })
            .expect("params"),
        },
    )
    .await;
    let Outcome::Ok(value) = read else {
        panic!("action.read must keep metadata")
    };
    let shown: kr_protocol::receipt::ActionReadResult = value.to_typed().expect("read");
    assert_eq!(shown.receipt.action_id, action);
    assert_eq!(shown.receipt.state, ReceiptState::Applied);
    assert!(
        shown.result.as_ref().is_none(),
        "action.read disclosed a close result"
    );
    let Outcome::Ok(duplicate) = send_mutation(&mut client, mutation).await else {
        panic!("missing retained receipt")
    };
    let kept: kr_protocol::receipt::ReceiptResponse = duplicate
        .to_typed()
        .expect("duplicate must return metadata");
    assert_eq!(kept.receipt, shown.receipt);
    assert_eq!(
        held_on_disk(&host.journal_path, action),
        ("applied".to_owned(), true, true)
    );
}
