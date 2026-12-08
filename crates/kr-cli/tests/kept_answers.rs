//! Answers that did not reach their session: kept on this device, offered again, and sent only
//! when the person sends them.
//!
//! Section 11: offline answers remain drafts, and a reconnect never submits them. `kr question
//! answer` keeps an answer the session's worker could not take, or whose outcome is not known, and
//! says so. `kr question drafts` reads the questions again and says of each kept answer whether it
//! can still be sent or has been retired, and why; it sends nothing. `kr question send` is
//! the one step that sends a kept answer.
//!
//! The worker here is scripted, because what is under test is what the command does when a worker
//! behaves in ways a healthy one does not: ending the connection after the read, or moving the
//! question while an answer is kept. It speaks the real protocol on a real local socket, publishes
//! a real descriptor and proves itself with a key of its own, so `kr` finds, challenges and talks
//! to it exactly as it does a worker. It counts every answer it is sent, which is how "sends
//! nothing" is read.

#![cfg(unix)]

use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use kr_ipc::endpoint::Listener;
use kr_ipc::paths::EnvironmentPaths;
use kr_ipc::verify::WorkerIdentity;
use kr_protocol::envelope::{ControlFrame, Outcome, ParamsValue, Response};
use kr_protocol::error::{ErrorCode, ProtocolError};
use kr_protocol::frame::StreamKind;
use kr_protocol::hello::PROTOCOL_VERSION;
use kr_protocol::identity::WorkerProfile;
use kr_protocol::ids::{
    ActionId, ActorId, ApplicationInstanceId, ConnectionId, EnvironmentId, QuestionId,
    QuestionRevision, SessionEpoch, SessionId,
};
use kr_protocol::question::{
    AnswerRecord, Question, QuestionAnswerParams, QuestionChoice, QuestionKind, QuestionReadParams,
    QuestionReadResult, QuestionResolveResult, QuestionSource, QuestionState,
};
use kr_protocol::receipt::{ActionReadParams, ActionReadResult, Receipt, ReceiptState};
use kr_protocol::scalars::{CanonicalSet, Digest256, Nullable, TimestampMs, U64};
use kr_protocol::session::DisplayNumber;
use kr_protocol::worker::WorkerDescriptor;
use serde_json::Value;

mod support;

/// How the scripted worker behaves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Behaviour {
    /// Goes on serving the connection, and takes an answer to a pending question at the revision
    /// it names.
    Serves,
    /// Ends the connection as soon as a read is answered.
    EndsAfterTheRead,
    /// Takes an answer, then ends the connection without replying.
    TakesAnswersAndDropsTheReply,
    /// Refuses every read with `PERMISSION_DENIED`.
    RefusesReads,
    /// Refuses every read with `UNKNOWN_SESSION`, as though its session were not its own.
    DisownsItsSession,
    /// Answers every read, and lists no question.
    ListsNoQuestions,
    /// Replies to an answer with a frame that is not a message, and takes nothing.
    RepliesWithGarbage,
    /// Refuses an answer with `OUTCOME_UNKNOWN`: it cannot say what became of it.
    CannotSayWhatBecameOfAnswers,
    /// Takes an answer and replies with a result that is not an answered question.
    TakesAnswersAndRepliesUnreadably,
    /// Takes an answer, makes the store of kept answers read-only, and replies.
    TakesAnswersAndLocksTheStore,
    /// Is of an earlier build: it states no build in its answer to the hello, so what it replies
    /// to an answer is not a shape this command is sure to read.
    IsOfAnEarlierBuild,
    /// Refuses every answer with `DRAFT_CONFLICT`, taking nothing and keeping no receipt.
    RefusesAnswers,
    /// Reads a close or a cancellation and ends the connection without replying.
    EndsAfterReadingARequestToStop,
    /// Cannot say what became of a close or a cancellation: refuses it with `OUTCOME_UNKNOWN` and
    /// keeps a receipt in the `unknown` state.
    CannotSayWhatBecameOfRequestsToStop,
}

/// Which environment the scripted session runs in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Place {
    /// This installation's own.
    Installation,
    /// A second environment on the same host.
    SecondEnvironment,
}

/// What a scripted control daemon says of the session when it is asked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Registry {
    /// The session closed.
    Closed,
    /// The session is live.
    Live,
    /// The registry never held the session.
    NeverHeld,
}

/// What the scripted worker holds.
struct State {
    question: Question,
    behaviour: Behaviour,
    /// Every answer it was sent, whether or not it took it.
    answers_received: usize,
    /// The directory `kr` keeps answers in.
    store: PathBuf,
    /// Whether an answer reaching the worker also leaves a file in the store that no kept answer
    /// reads as, as a store damaged part way through would hold.
    spoils_store: bool,
    /// The file it left there.
    spoiled: Option<PathBuf>,
    /// The receipts it keeps of the answers that reached it, in the order it wrote them.
    receipts: Vec<(ActionId, ReceiptState)>,
    /// The identifier and the quote of every answer that reached it.
    arrivals: Vec<Arrival>,
    /// The receipts a client was shown by a read.
    shown: Vec<ActionId>,
    /// Whether a record of sends was in the store when each answer reached the worker.
    recorded_first: Vec<bool>,
    /// An earlier send that lands just before the next answer is looked at, and answers the
    /// question.
    late: Option<ActionId>,
    /// Every close and cancellation that reached it, by method and action.
    stops: Vec<(String, ActionId)>,
}

/// One answer as it reached the worker.
#[derive(Clone, Debug)]
struct Arrival {
    action_id: ActionId,
    /// The uncertain send the answer named, when it named one.
    quoted: Option<ActionId>,
    /// The revision of that send's receipt that the answer says it was shown.
    quoted_revision: Option<u64>,
}

/// A host tree with one scripted session in it, holding one question.
struct Host {
    home: PathBuf,
    state: Arc<Mutex<State>>,
    serving: tokio::task::JoinHandle<()>,
    question_id: QuestionId,
    /// The environment the session runs in.
    environment: EnvironmentPaths,
    /// Where the session's descriptor is published.
    descriptor: PathBuf,
    // Declared last: the directory is removed after every field above has let go of its files.
    temp: kr_ipc::testing::TempHost,
}

impl Drop for Host {
    fn drop(&mut self) {
        self.serving.abort();
        // The tree is removed afterwards, which a read-only store would stop.
        self.unlock_store();
    }
}

impl Host {
    async fn start(behaviour: Behaviour) -> Self {
        Self::start_in(behaviour, Place::Installation).await
    }

    async fn start_in(behaviour: Behaviour, place: Place) -> Self {
        let temp = kr_ipc::testing::TempHost::create();
        let home = temp.root().join("h");
        std::fs::create_dir(&home).expect("a home directory on the internal disk");
        let environment = match place {
            Place::Installation => temp.environment(),
            Place::SecondEnvironment => {
                let environment = temp
                    .paths()
                    .environment(EnvironmentId::new(kr_ipc::new_uuid()));
                environment.create().expect("a second environment");
                environment
            }
        };
        let session_id = SessionId::new(kr_ipc::new_uuid());
        let display = DisplayNumber::new(1);
        let endpoint = environment.worker_endpoint(display).expect("an endpoint");
        let boot = kr_ipc::identity::boot_identity().expect("a boot identity");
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
            .expect("a worker identity"),
        );
        let descriptor = WorkerDescriptor {
            session_id,
            session_epoch: SessionEpoch::V1,
            environment_id: environment.environment_id(),
            display_number: display,
            boot_identity: boot,
            process_start_identity: process,
            protocol_version: PROTOCOL_VERSION,
            endpoint: endpoint.as_text(),
            worker_public_key: *identity.public_key(),
            worker_profile: WorkerProfile::HeadlessUser,
            published_at_ms: TimestampMs::new(kr_ipc::now_ms().get()),
        };
        let listener = Listener::bind(&endpoint).expect("binds the worker's endpoint");
        kr_ipc::descriptor::publish(&environment, &descriptor).expect("publishes the descriptor");
        let question = pending_question(session_id);
        let question_id = question.question_id;
        let state = Arc::new(Mutex::new(State {
            question,
            behaviour,
            answers_received: 0,
            store: temp.paths().state_root().join("kept-answers"),
            spoils_store: false,
            spoiled: None,
            receipts: Vec::new(),
            arrivals: Vec::new(),
            shown: Vec::new(),
            recorded_first: Vec::new(),
            late: None,
            stops: Vec::new(),
        }));
        let serving = tokio::spawn(serve(
            listener,
            descriptor,
            Arc::clone(&identity),
            Arc::clone(&state),
        ));
        Self {
            descriptor: environment.descriptor_file(session_id),
            environment,
            temp,
            home,
            state,
            serving,
            question_id,
        }
    }

    fn behave(&self, behaviour: Behaviour) {
        self.state().behaviour = behaviour;
    }

    /// Has the next answer that reaches the worker leave a file in the store that cannot be read.
    fn spoil_store_on_answer(&self) {
        self.state().spoils_store = true;
    }

    /// Takes away the file the worker left in the store.
    fn mend_store(&self) {
        let mut state = self.state();
        state.spoils_store = false;
        if let Some(spoiled) = state.spoiled.take() {
            std::fs::remove_file(spoiled).expect("the spoiled file goes");
        }
    }

    /// Makes the store of kept answers read-only, creating it first when `kr` has not.
    fn lock_store(&self) {
        let store = self.state().store.clone();
        std::fs::create_dir_all(&store).expect("the store");
        std::fs::set_permissions(&store, std::fs::Permissions::from_mode(0o500))
            .expect("the store is read-only");
    }

    /// Lets `kr` write to the store of kept answers again.
    fn unlock_store(&self) {
        let store = self.state().store.clone();
        if store.is_dir() {
            std::fs::set_permissions(&store, std::fs::Permissions::from_mode(0o700))
                .expect("the store is writable again");
        }
    }

    /// Stops the worker, as a worker that ended would, and leaves its descriptor where it was.
    async fn stop_worker(&mut self) {
        self.serving.abort();
        let _ = (&mut self.serving).await;
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn answers_received(&self) -> usize {
        self.state().answers_received
    }

    /// Where this user's kept answers live: the state directory `kr` is given.
    fn kept(&self) -> PathBuf {
        self.temp
            .paths()
            .state_root()
            .join("kept-answers")
            .join(format!("{}.answer", self.question_id))
    }

    fn kr(&self, line: &[&str]) -> std::process::Output {
        std::process::Command::new(support::kr())
            .args(line)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &self.home)
            .env("KR_RUNTIME_DIR", self.temp.paths().runtime_root())
            .env("KR_STATE_DIR", self.temp.paths().state_root())
            .current_dir(self.temp.root())
            .stdin(std::process::Stdio::null())
            .output()
            .expect("kr runs")
    }

    /// Runs `kr` with `--json` and reads the one document it printed, with the status it exited
    /// with.
    fn json(&self, line: &[&str]) -> (Option<i32>, Value) {
        let mut asked = line.to_vec();
        asked.push("--json");
        let output = self.kr(&asked);
        let document = serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
            panic!(
                "kr {} printed no document ({error}): {}{}",
                asked.join(" "),
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            )
        });
        (output.status.code(), document)
    }

    fn question(&self) -> String {
        self.question_id.to_string()
    }
}

impl Host {
    /// Starts a control daemon for the session's environment that answers `session.read` for the
    /// scripted session as `registry` says, until the returned task is ended.
    fn daemon(&self, registry: Registry) -> tokio::task::JoinHandle<()> {
        self.daemon_in(&self.environment, registry)
    }

    /// Starts a control daemon for `environment` that answers `session.read` for the scripted
    /// session as `registry` says, until the returned task is ended.
    fn daemon_in(
        &self,
        environment: &EnvironmentPaths,
        registry: Registry,
    ) -> tokio::task::JoinHandle<()> {
        let endpoint = environment.controller_endpoint().expect("an endpoint");
        let listener = Listener::bind(&endpoint).expect("binds the control endpoint");
        let environment_id = environment.environment_id();
        let session_id = self.state().question.session_id;
        tokio::spawn(async move {
            while let Ok((connection, peer)) = listener.accept().await {
                tokio::spawn(serve_daemon(
                    connection,
                    peer,
                    environment_id,
                    session_id,
                    registry,
                ));
            }
        })
    }
}

/// Answers one caller of the scripted control daemon.
async fn serve_daemon(
    connection: kr_ipc::endpoint::Connection,
    peer: kr_ipc::peer::PeerIdentity,
    environment_id: kr_protocol::ids::EnvironmentId,
    session_id: SessionId,
    registry: Registry,
) {
    let (mut reader, mut writer) = kr_ipc::framed::split(connection, StreamKind::Control);
    let Ok(ControlFrame::Hello(hello)) = reader.read_message::<ControlFrame>().await else {
        return;
    };
    let connection_id = ConnectionId::new(kr_ipc::new_uuid());
    let acknowledgement = kr_protocol::local::LocalHelloAck {
        selected_version: PROTOCOL_VERSION,
        role: kr_protocol::local::LocalRole::Controller,
        connection_id,
        environment_id,
        boot_identity: kr_ipc::identity::boot_identity().expect("a boot identity"),
        peer: kr_protocol::local::LocalPeer {
            uid: kr_protocol::scalars::U64::new(u64::from(peer.uid)),
            gid: kr_protocol::scalars::U64::new(u64::from(peer.gid)),
            pid: Nullable::null(),
        },
        action_window: kr_protocol::hello::ActionWindow {
            action_window_id: kr_protocol::ids::ActionWindowId::new("window-1")
                .expect("a window identifier"),
            connection_id,
            boot_epoch: kr_protocol::ids::BootEpoch::new(1),
            issued_at_ms: TimestampMs::new(kr_ipc::now_ms().get()),
            valid_for_ms: kr_protocol::scalars::DurationMs::new(60_000),
        },
        capabilities: CanonicalSet::new(),
        max_receive: hello.max_receive,
        build: None,
    };
    if writer
        .write_message(&ControlFrame::HelloAck(Box::new(acknowledgement)))
        .await
        .is_err()
    {
        return;
    }
    while let Ok(frame) = reader.read_message::<ControlFrame>().await {
        let ControlFrame::Request(request) = frame else {
            continue;
        };
        let outcome = match (request.method.as_str(), registry) {
            ("session.read", Registry::Closed) => Outcome::Error(ProtocolError::new(
                ErrorCode::SessionClosed,
                "the session has closed",
            )),
            ("session.read", Registry::Live) => Outcome::Ok(
                ParamsValue::from_typed(&live_session(environment_id, session_id))
                    .expect("a session"),
            ),
            ("session.read", Registry::NeverHeld) => Outcome::Error(ProtocolError::new(
                ErrorCode::UnknownSession,
                "this daemon has no such session",
            )),
            (other, _) => Outcome::Error(refusal(&format!("this daemon answers no {other}"))),
        };
        let response = ControlFrame::Response(Response {
            request_id: request.request_id,
            outcome,
        });
        if writer.write_message(&response).await.is_err() {
            return;
        }
    }
}

/// The scripted session, as a daemon reads it while it is live.
fn live_session(
    environment_id: kr_protocol::ids::EnvironmentId,
    session_id: SessionId,
) -> kr_protocol::session::SessionReadResult {
    kr_protocol::session::SessionReadResult {
        session: kr_protocol::session::SessionSummary {
            session_id,
            session_epoch: SessionEpoch::V1,
            environment_id,
            display_number: DisplayNumber::new(1),
            state: kr_protocol::session::SessionState::Live,
            shell_mode: kr_protocol::session::ShellMode::NativeCompat,
            shell_path: "/bin/sh".to_owned(),
            cwd: "/".to_owned(),
            worker_profile: WorkerProfile::HeadlessUser,
            desktop: kr_protocol::identity::DesktopBinding::none(),
            created_at_ms: TimestampMs::new(1),
            dimensions: kr_protocol::session::Dimensions::new(80, 24),
            attachment_count: kr_protocol::scalars::U64::new(0),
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

/// A select question, pending at revision 1.
fn pending_question(session_id: SessionId) -> Question {
    let now = kr_ipc::now_ms().get();
    Question {
        question_id: QuestionId::new(kr_ipc::new_uuid()),
        revision: QuestionRevision::new(1),
        state: QuestionState::Pending,
        session_id,
        session_epoch: SessionEpoch::V1,
        kind: QuestionKind::Select,
        context: "two ways to go".to_owned(),
        question: "which one?".to_owned(),
        choices: vec![
            QuestionChoice {
                choice_id: "left".to_owned(),
                label: "Left".to_owned(),
            },
            QuestionChoice {
                choice_id: "right".to_owned(),
                label: "Right".to_owned(),
            },
            QuestionChoice::something_else(),
        ],
        source: QuestionSource {
            application_instance_id: ApplicationInstanceId::new(kr_ipc::new_uuid()),
            process: kr_ipc::identity::current_process_start_identity()
                .expect("a process identity"),
            executable: Nullable::some("/usr/bin/an-agent".to_owned()),
            agent_label: Nullable::null(),
            connection_id: ConnectionId::new(kr_ipc::new_uuid()),
            launch_channel: false,
            session_member: true,
            ancestry: true,
            agent_binding_revision: Nullable::null(),
        },
        created_at_ms: TimestampMs::new(now),
        expires_at_ms: TimestampMs::new(now + 60 * 60 * 1000),
        answer: Nullable::null(),
        resolved_at_ms: Nullable::null(),
        item: Nullable::null(),
    }
}

/// Serves the scripted worker's endpoint until the test ends.
async fn serve(
    listener: Listener,
    descriptor: WorkerDescriptor,
    identity: Arc<WorkerIdentity>,
    state: Arc<Mutex<State>>,
) {
    while let Ok((connection, peer)) = listener.accept().await {
        tokio::spawn(serve_one(
            connection,
            peer,
            descriptor.clone(),
            Arc::clone(&identity),
            Arc::clone(&state),
        ));
    }
}

async fn serve_one(
    connection: kr_ipc::endpoint::Connection,
    peer: kr_ipc::peer::PeerIdentity,
    descriptor: WorkerDescriptor,
    identity: Arc<WorkerIdentity>,
    state: Arc<Mutex<State>>,
) {
    let (mut reader, mut writer) = kr_ipc::framed::split(connection, StreamKind::Control);
    let Ok(ControlFrame::Hello(hello)) = reader.read_message::<ControlFrame>().await else {
        return;
    };
    let connection_id = ConnectionId::new(kr_ipc::new_uuid());
    let earlier = state
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .behaviour
        == Behaviour::IsOfAnEarlierBuild;
    let acknowledgement = kr_protocol::local::LocalHelloAck {
        selected_version: PROTOCOL_VERSION,
        role: kr_protocol::local::LocalRole::Worker,
        connection_id,
        environment_id: descriptor.environment_id,
        boot_identity: descriptor.boot_identity.clone(),
        peer: kr_protocol::local::LocalPeer {
            uid: kr_protocol::scalars::U64::new(u64::from(peer.uid)),
            gid: kr_protocol::scalars::U64::new(u64::from(peer.gid)),
            pid: Nullable::null(),
        },
        action_window: kr_protocol::hello::ActionWindow {
            action_window_id: kr_protocol::ids::ActionWindowId::new("window-1")
                .expect("a window identifier"),
            connection_id,
            boot_epoch: kr_protocol::ids::BootEpoch::new(1),
            issued_at_ms: TimestampMs::new(kr_ipc::now_ms().get()),
            valid_for_ms: kr_protocol::scalars::DurationMs::new(60_000),
        },
        capabilities: CanonicalSet::new(),
        max_receive: hello.max_receive,
        // A worker of this build states it, as every worker does.
        build: (!earlier).then(|| {
            kr_protocol::local::LocalBuild::this(
                kr_protocol::ids::BuildId::new("kr-test/0").expect("a build identifier"),
            )
        }),
    };
    if writer
        .write_message(&ControlFrame::HelloAck(Box::new(acknowledgement)))
        .await
        .is_err()
    {
        return;
    }
    while let Ok(frame) = reader.read_message::<ControlFrame>().await {
        let (answer, then_end) = match frame {
            ControlFrame::VerifyChallenge(challenge) => {
                let proof = identity
                    .answer(&challenge, &descriptor.endpoint)
                    .expect("a proof");
                if writer
                    .write_message(&ControlFrame::VerifyProof(proof))
                    .await
                    .is_err()
                {
                    return;
                }
                continue;
            }
            ControlFrame::Request(request) => {
                let behaviour = state
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .behaviour;
                let outcome = match request.method.as_str() {
                    "question.read" if behaviour == Behaviour::RefusesReads => {
                        Err(ProtocolError::new(
                            ErrorCode::PermissionDenied,
                            "this worker will not show its questions",
                        ))
                    }
                    "question.read" if behaviour == Behaviour::DisownsItsSession => {
                        Err(ProtocolError::new(
                            ErrorCode::UnknownSession,
                            "this worker has no such session",
                        ))
                    }
                    "question.read" if behaviour == Behaviour::ListsNoQuestions => {
                        ParamsValue::from_typed(&QuestionReadResult {
                            questions: Vec::new(),
                        })
                        .map_err(|error| refusal(&error.to_string()))
                    }
                    "question.read" => read(&state, &request.params),
                    "action.read" => read_receipt(&state, &request.params),
                    other => Err(refusal(&format!("this worker answers no {other}"))),
                };
                (
                    (request.request_id, outcome),
                    behaviour == Behaviour::EndsAfterTheRead,
                )
            }
            ControlFrame::Mutation(mutation) => {
                let behaviour = state
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .behaviour;
                if matches!(
                    mutation.method.as_str(),
                    "session.close" | "question.cancel"
                ) {
                    state
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .stops
                        .push((mutation.method.as_str().to_owned(), mutation.action_id));
                    // The worker's own rule holds a close back as it does an answer: an earlier close
                    // of unknown outcome stands in the way unless the new one names it after it was
                    // shown.
                    if mutation.method.as_str() == "session.close"
                        && behaviour != Behaviour::EndsAfterReadingARequestToStop
                    {
                        let arrival = arrive(&state, &mutation);
                        if let Err(error) = admit(&state, &arrival) {
                            let _ = writer
                                .write_message(&ControlFrame::Response(Response {
                                    request_id: mutation.request_id,
                                    outcome: Outcome::Error(error),
                                }))
                                .await;
                            continue;
                        }
                    }
                    match behaviour {
                        Behaviour::EndsAfterReadingARequestToStop => return,
                        Behaviour::CannotSayWhatBecameOfRequestsToStop => {
                            state
                                .lock()
                                .unwrap_or_else(PoisonError::into_inner)
                                .receipts
                                .push((mutation.action_id, ReceiptState::Unknown));
                            let _ = writer
                                .write_message(&ControlFrame::Response(Response {
                                    request_id: mutation.request_id,
                                    outcome: Outcome::Error(ProtocolError::new(
                                        ErrorCode::OutcomeUnknown,
                                        "this worker cannot say what became of the request",
                                    )),
                                }))
                                .await;
                            continue;
                        }
                        _ => {}
                    }
                    if mutation.method.as_str() == "session.close" {
                        let _ = writer
                            .write_message(&ControlFrame::Response(Response {
                                request_id: mutation.request_id,
                                outcome: match close(&state, mutation.action_id) {
                                    Ok(value) => Outcome::Ok(value),
                                    Err(error) => Outcome::Error(error),
                                },
                            }))
                            .await;
                        continue;
                    }
                    if mutation.method.as_str() == "question.cancel" {
                        let arrival = arrive(&state, &mutation);
                        let outcome = admit(&state, &arrival)
                            .and_then(|()| cancel(&state, &mutation.params, mutation.action_id));
                        let _ = writer
                            .write_message(&ControlFrame::Response(Response {
                                request_id: mutation.request_id,
                                outcome: match outcome {
                                    Ok(value) => Outcome::Ok(value),
                                    Err(error) => Outcome::Error(error),
                                },
                            }))
                            .await;
                        continue;
                    }
                }
                if mutation.method.as_str() == "question.answer" {
                    spoil(&state);
                    land_late(&state);
                    let arrival = arrive(&state, &mutation);
                    // The worker's own rule: an uncertain outcome stands in the way of a new answer
                    // unless the new one names it after it was shown.
                    if let Err(error) = admit(&state, &arrival) {
                        let _ = writer
                            .write_message(&ControlFrame::Response(Response {
                                request_id: mutation.request_id,
                                outcome: Outcome::Error(error),
                            }))
                            .await;
                        continue;
                    }
                    match behaviour {
                        Behaviour::RefusesAnswers => {
                            let _ = writer
                                .write_message(&ControlFrame::Response(Response {
                                    request_id: mutation.request_id,
                                    outcome: Outcome::Error(ProtocolError::new(
                                        ErrorCode::DraftConflict,
                                        "this worker refuses every answer",
                                    )),
                                }))
                                .await;
                            continue;
                        }
                        Behaviour::TakesAnswersAndDropsTheReply => {
                            let _ = take(&state, &mutation.params, mutation.action_id);
                            return;
                        }
                        Behaviour::RepliesWithGarbage => {
                            state
                                .lock()
                                .unwrap_or_else(PoisonError::into_inner)
                                .answers_received += 1;
                            let _ = writer.write_frame(&garbage()).await;
                            continue;
                        }
                        _ => {}
                    }
                }
                let outcome = match mutation.method.as_str() {
                    "question.answer" if behaviour == Behaviour::CannotSayWhatBecameOfAnswers => {
                        state
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .answers_received += 1;
                        state
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .receipts
                            .push((mutation.action_id, ReceiptState::Unknown));
                        Err(ProtocolError::new(
                            ErrorCode::OutcomeUnknown,
                            "this worker cannot say what became of the answer",
                        ))
                    }
                    "question.answer"
                        if behaviour == Behaviour::TakesAnswersAndRepliesUnreadably =>
                    {
                        take(&state, &mutation.params, mutation.action_id).and_then(|_| {
                            ParamsValue::from_typed(&QuestionReadResult {
                                questions: Vec::new(),
                            })
                            .map_err(|error| refusal(&error.to_string()))
                        })
                    }
                    "question.answer" if behaviour == Behaviour::TakesAnswersAndLocksTheStore => {
                        let taken = take(&state, &mutation.params, mutation.action_id);
                        let store = state
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .store
                            .clone();
                        std::fs::set_permissions(&store, std::fs::Permissions::from_mode(0o500))
                            .expect("the store is read-only");
                        taken
                    }
                    "question.answer" => take(&state, &mutation.params, mutation.action_id),
                    other => Err(refusal(&format!("this worker answers no {other}"))),
                };
                ((mutation.request_id, outcome), false)
            }
            _ => continue,
        };
        let (request_id, outcome) = answer;
        let response = ControlFrame::Response(Response {
            request_id,
            outcome: match outcome {
                Ok(value) => Outcome::Ok(value),
                Err(error) => Outcome::Error(error),
            },
        });
        if writer.write_message(&response).await.is_err() || then_end {
            return;
        }
    }
}

/// Lands an earlier send that was in flight, when the worker is set to: its receipt is applied and
/// the question is answered, as though that send had reached the worker first.
fn land_late(state: &Mutex<State>) {
    let mut state = state.lock().unwrap_or_else(PoisonError::into_inner);
    let Some(landed) = state.late.take() else {
        return;
    };
    state.receipts.push((landed, ReceiptState::Applied));
    state.question.state = QuestionState::Answered;
    state.question.revision = QuestionRevision::new(state.question.revision.get() + 1);
}

/// Leaves a file in the store that no kept answer reads as, when the worker is set to.
fn spoil(state: &Mutex<State>) {
    let mut state = state.lock().unwrap_or_else(PoisonError::into_inner);
    if !state.spoils_store || state.spoiled.is_some() {
        return;
    }
    let spoiled = state.store.join(format!("{}.answer", kr_ipc::new_uuid()));
    std::fs::write(&spoiled, b"not an answer").expect("a spoiled file");
    std::fs::set_permissions(&spoiled, std::fs::Permissions::from_mode(0o600)).expect("owner-only");
    state.spoiled = Some(spoiled);
}

/// A whole frame whose payload is not a message.
fn garbage() -> Vec<u8> {
    let payload = [0xff_u8, 0x00, 0xff, 0x00];
    let mut frame = u32::try_from(payload.len())
        .expect("a short payload")
        .to_be_bytes()
        .to_vec();
    frame.extend_from_slice(&payload);
    frame
}

fn refusal(message: &str) -> ProtocolError {
    ProtocolError::new(ErrorCode::InvalidArgument, message)
}

/// Answers `question.read` from what the worker holds.
fn read(state: &Mutex<State>, params: &ParamsValue) -> Result<ParamsValue, ProtocolError> {
    let params: QuestionReadParams = params
        .to_typed()
        .map_err(|error| refusal(&error.to_string()))?;
    let state = state.lock().unwrap_or_else(PoisonError::into_inner);
    let question = &state.question;
    let named = params
        .question_id
        .as_ref()
        .is_none_or(|question_id| *question_id == question.question_id);
    let shown = named
        && params.session_id == question.session_id
        && (params.include_resolved || !question.state.is_resolved());
    let questions = if shown {
        vec![question.clone()]
    } else {
        Vec::new()
    };
    ParamsValue::from_typed(&QuestionReadResult { questions })
        .map_err(|error| refusal(&error.to_string()))
}

/// Notes an answer as it reaches the worker: its identifier, the send it names, and whether the
/// store held a record of sends then.
fn arrive(state: &Mutex<State>, mutation: &kr_protocol::envelope::MutationRequest) -> Arrival {
    let quoted = match mutation.expected.clone().into_value() {
        kr_cbor::CanonicalValue::Map(map) => map
            .get(kr_protocol::action::SUPERSEDES_ACTION_KEY)
            .and_then(|value| kr_cbor::from_canonical_value::<ActionId>(value).ok()),
        _ => None,
    };
    let quoted_revision = match mutation.expected.clone().into_value() {
        kr_cbor::CanonicalValue::Map(map) => map
            .get(kr_protocol::action::SUPERSEDES_REVISION_KEY)
            .and_then(|value| kr_cbor::from_canonical_value::<u64>(value).ok()),
        _ => None,
    };
    let arrival = Arrival {
        action_id: mutation.action_id,
        quoted,
        quoted_revision,
    };
    let mut state = state.lock().unwrap_or_else(PoisonError::into_inner);
    let recorded = std::fs::read_dir(&state.store)
        .map(|entries| {
            entries
                .flatten()
                .any(|entry| entry.path().extension().is_some_and(|ext| ext == "send"))
        })
        .unwrap_or(false);
    state.recorded_first.push(recorded);
    state.arrivals.push(arrival.clone());
    arrival
}

/// Refuses an answer while an uncertain send stands that it does not name after it was shown.
fn admit(state: &Mutex<State>, arrival: &Arrival) -> Result<(), ProtocolError> {
    let state = state.lock().unwrap_or_else(PoisonError::into_inner);
    let uncertain = state
        .receipts
        .iter()
        .rev()
        .find(|(_, held)| *held == ReceiptState::Unknown)
        .map(|(id, _)| *id);
    match (uncertain, arrival.quoted) {
        (None, _) => Ok(()),
        (Some(uncertain), Some(named))
            if named == uncertain
                && state.shown.contains(&uncertain)
                && arrival.quoted_revision == Some(served_revision(&state, uncertain)) =>
        {
            Ok(())
        }
        // A request that names nothing is refused in the worker's own words, which name the action
        // that stands.
        (Some(uncertain), None) => Err(ProtocolError::new(
            ErrorCode::DraftConflict,
            format!(
                "action {uncertain} for this subject has an uncertain outcome; a later request has \
                 to name it and the revision it was read at"
            ),
        )),
        _ => Err(ProtocolError::new(
            ErrorCode::DraftConflict,
            "an earlier action has an uncertain outcome that this one does not name",
        )),
    }
}

/// The revision of an action's receipt that the worker serves: a cancellation's and a close's
/// receipts each stand at a different revision from an answer's, so a request that quotes the
/// wrong one is told apart.
fn served_revision(state: &State, action_id: ActionId) -> u64 {
    let method = state
        .stops
        .iter()
        .find(|(_, id)| *id == action_id)
        .map(|(method, _)| method.as_str());
    match method {
        Some("question.cancel") => 5,
        Some("session.close") => 7,
        _ => 3,
    }
}

/// Answers `action.read` from the receipts the worker keeps.
fn read_receipt(state: &Mutex<State>, params: &ParamsValue) -> Result<ParamsValue, ProtocolError> {
    let params: ActionReadParams = params
        .to_typed()
        .map_err(|error| refusal(&error.to_string()))?;
    let mut state = state.lock().unwrap_or_else(PoisonError::into_inner);
    let held = state
        .receipts
        .iter()
        .enumerate()
        .find(|(_, (id, _))| *id == params.action_id)
        .map(|(at, (_, held))| (at, *held));
    let Some((at, held)) = held else {
        return Err(refusal(&format!(
            "no receipt for action {}",
            params.action_id
        )));
    };
    state.shown.push(params.action_id);
    ParamsValue::from_typed(&ActionReadResult {
        receipt: Receipt {
            action_id: params.action_id,
            actor_id: ActorId::new("local:test").expect("an actor"),
            method: match state
                .stops
                .iter()
                .find(|(_, id)| *id == params.action_id)
                .map(|(method, _)| method.as_str())
            {
                Some("question.cancel") => kr_protocol::method::Method::QuestionCancel.into(),
                Some("session.close") => kr_protocol::method::Method::SessionClose.into(),
                _ => kr_protocol::method::Method::QuestionAnswer.into(),
            },
            method_version: kr_protocol::method::MethodVersion::V1,
            revision: U64::new(served_revision(&state, params.action_id)),
            state: held,
            reason: Nullable::null(),
            payload_digest: Digest256::from_bytes([0; 32]),
            accepted_deadline_ms: Nullable::null(),
            error: Nullable::null(),
            error_withheld: false,
            updated_at_ms: TimestampMs::new(10 + u64::try_from(at).unwrap_or(0)),
        },
        result: Nullable::null(),
    })
    .map_err(|error| refusal(&error.to_string()))
}

/// Answers `question.answer`: takes an answer to the pending question at the revision it names.
fn take(
    state: &Mutex<State>,
    params: &ParamsValue,
    action_id: ActionId,
) -> Result<ParamsValue, ProtocolError> {
    let params: QuestionAnswerParams = params
        .to_typed()
        .map_err(|error| refusal(&error.to_string()))?;
    let mut state = state.lock().unwrap_or_else(PoisonError::into_inner);
    state.answers_received += 1;
    let question = &mut state.question;
    if question.state.is_resolved() {
        return Err(ProtocolError::new(
            ErrorCode::QuestionResolved,
            "the question is already resolved",
        ));
    }
    if params.question_id != question.question_id || params.expected_revision != question.revision {
        return Err(ProtocolError::new(
            ErrorCode::StaleSession,
            "the question is at another revision",
        ));
    }
    let now = TimestampMs::new(kr_ipc::now_ms().get());
    question.answer = Nullable::some(AnswerRecord {
        answer: params.answer,
        actor_id: ActorId::new("local:test").expect("an actor"),
        device_id: Nullable::null(),
        question_revision: question.revision,
        answered_at_ms: now,
    });
    question.state = QuestionState::Answered;
    question.revision = QuestionRevision::new(question.revision.get() + 1);
    question.resolved_at_ms = Nullable::some(now);
    let whole = QuestionResolveResult::whole(question.clone());
    state.receipts.push((action_id, ReceiptState::Applied));
    ParamsValue::from_typed(&whole).map_err(|error| refusal(&error.to_string()))
}

/// Answers `question.cancel`: cancels the pending question at the revision it names.
fn cancel(
    state: &Mutex<State>,
    params: &ParamsValue,
    action_id: ActionId,
) -> Result<ParamsValue, ProtocolError> {
    let params: kr_protocol::question::QuestionCancelParams = params
        .to_typed()
        .map_err(|error| refusal(&error.to_string()))?;
    let mut state = state.lock().unwrap_or_else(PoisonError::into_inner);
    let question = &mut state.question;
    if question.state.is_resolved() {
        return Err(ProtocolError::new(
            ErrorCode::QuestionResolved,
            "the question is already resolved",
        ));
    }
    if params.question_id != question.question_id || params.expected_revision != question.revision {
        return Err(ProtocolError::new(
            ErrorCode::StaleSession,
            "the question is at another revision",
        ));
    }
    let now = TimestampMs::new(kr_ipc::now_ms().get());
    question.state = QuestionState::Cancelled;
    question.revision = QuestionRevision::new(question.revision.get() + 1);
    question.resolved_at_ms = Nullable::some(now);
    let whole = QuestionResolveResult::whole(question.clone());
    state.receipts.push((action_id, ReceiptState::Applied));
    ParamsValue::from_typed(&whole).map_err(|error| refusal(&error.to_string()))
}

/// Answers `session.close`: the session is closing.
fn close(state: &Mutex<State>, action_id: ActionId) -> Result<ParamsValue, ProtocolError> {
    let mut state = state.lock().unwrap_or_else(PoisonError::into_inner);
    state.receipts.push((action_id, ReceiptState::Applied));
    ParamsValue::from_typed(&kr_protocol::session::SessionCloseResult {
        session_id: state.question.session_id,
        state: kr_protocol::session::SessionState::Closing,
        durability: kr_protocol::session::Durability::Durable,
        closure: Nullable::null(),
        session: None,
    })
    .map_err(|error| refusal(&error.to_string()))
}

/// KR-REQ-11.63: an answer the worker could not take is kept on this device, the person is told,
/// and the worker is sent nothing. The control is a worker that takes it: sent, and nothing kept.
///
/// KR-ACC-018, the part about offline drafts: an answer the worker could not take stays a draft on
/// this device, the person is told so, and the worker is sent nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_answer_the_worker_could_not_take_is_kept_and_nothing_is_sent() {
    let host = Host::start(Behaviour::EndsAfterTheRead).await;
    let question = host.question();
    let output = host.kr(&["question", "answer", &question, "--choice", "left"]);
    assert_eq!(output.status.code(), Some(3), "the answer did not go");
    let said = String::from_utf8_lossy(&output.stderr);
    assert!(said.contains("kept on this device"), "{said}");
    assert!(said.contains("kr question send"), "{said}");
    assert!(host.kept().is_file(), "the answer is kept");
    let (status, document) = host.json(&["question", "answer", &question, "--choice", "left"]);
    assert_eq!(status, Some(3), "{document}");
    assert_eq!(document["ok"], Value::Bool(false), "{document}");
    assert_eq!(document["kept"], Value::Bool(true), "{document}");
    assert_eq!(document["question_id"], Value::String(question.clone()));
    // The worker ended the connection after the read, which the command sees either before it
    // writes the answer or while it waits for the reply. Either way it keeps the answer, and it
    // says only what it knows.
    let message = document["message"].as_str().expect("a message");
    match document["code"].as_str() {
        Some("RESOURCE_UNAVAILABLE") => {
            assert!(
                message.contains("this command did not send it"),
                "{message}"
            );
        }
        Some("OUTCOME_UNKNOWN") => {
            assert!(message.contains("is not known"), "{message}");
            assert!(!message.contains("did not send"), "{message}");
        }
        other => panic!("a kept answer carries {other:?}: {document}"),
    }
    assert_eq!(host.answers_received(), 0, "nothing was sent");
    assert_eq!(host.state().question.state, QuestionState::Pending);

    // The control: a worker that takes it.
    let host = Host::start(Behaviour::Serves).await;
    let question = host.question();
    let (status, document) = host.json(&["question", "answer", &question, "--choice", "left"]);
    assert_eq!(status, Some(0), "{document}");
    assert_eq!(document["state"], "answered", "{document}");
    assert_eq!(host.answers_received(), 1);
    assert!(!host.kept().exists(), "an answer that went is not kept");
}

/// KR-REQ-10.49: an answer or a cancellation is not sent to a worker whose reply this command may
/// not read. A worker of an earlier build keeps the whole question in its reply and a later one may
/// hold it back, and a command that sent the action and then could not read the reply would leave
/// its person unsure whether it was taken. Nothing is sent, and the refusal says so and says what
/// to use. The control, a worker that states this build, takes the answer and the cancellation.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_10_49_nothing_is_sent_to_a_worker_whose_reply_this_command_may_not_read() {
    let host = Host::start(Behaviour::IsOfAnEarlierBuild).await;
    let question = host.question();
    for line in [
        vec!["question", "answer", &question, "--choice", "left"],
        vec!["question", "cancel", &question],
    ] {
        let (status, document) = host.json(&line);
        assert_ne!(status, Some(0), "{line:?}: {document}");
        assert_eq!(document["ok"], Value::Bool(false), "{line:?}: {document}");
        assert_eq!(
            document["code"],
            Value::String("UNSUPPORTED_SCHEMA".to_owned()),
            "{line:?}: {document}"
        );
        let message = document["message"].as_str().expect("a message");
        assert!(message.contains("earlier build"), "{message}");
        assert!(message.contains("nothing was sent"), "{message}");
        assert_eq!(host.answers_received(), 0, "{line:?}: nothing was sent");
        assert_eq!(host.state().question.state, QuestionState::Pending);
    }
    assert!(
        !host.kept().exists(),
        "a refused answer is not kept as one a host could not take"
    );

    // The control: a worker that states this build.
    let host = Host::start(Behaviour::Serves).await;
    let question = host.question();
    let (status, document) = host.json(&["question", "answer", &question, "--choice", "left"]);
    assert_eq!(status, Some(0), "{document}");
    assert_eq!(host.answers_received(), 1);
}

/// KR-REQ-11.63: an answer that cannot be recorded on this device is not sent, since a reconnect
/// could not ask the host what became of it; the command says so, and keeps nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_answer_that_cannot_be_recorded_is_not_sent_and_says_so() {
    let host = Host::start(Behaviour::EndsAfterTheRead).await;
    let question = host.question();
    host.lock_store();
    let (status, document) = host.json(&["question", "answer", &question, "--choice", "left"]);
    host.unlock_store();
    assert_eq!(status, Some(1), "{document}");
    assert!(document.get("kept").is_none(), "{document}");
    let message = document["message"].as_str().expect("a message");
    assert!(message.contains("this command sent no answer"), "{message}");
    assert!(!message.contains("was not sent"), "{message}");
    assert!(!host.kept().exists(), "nothing is kept");
    assert_eq!(host.answers_received(), 0, "nothing was sent");
}

/// KR-REQ-11.63: a kept answer whose question is still pending at the revision it answered is
/// offered by `kr question drafts`, which sends nothing however often it runs; `kr question send`
/// is what sends it, once, and then it is no longer kept.
///
/// KR-ACC-018, the part about reconnect: once the worker can be reached again a kept answer is
/// offered however often the drafts are read, nothing is submitted by reading them, and it is sent
/// once, by the person's send.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_kept_answer_is_offered_by_drafts_and_sent_only_by_send() {
    let host = Host::start(Behaviour::EndsAfterTheRead).await;
    let question = host.question();
    let (status, _) = host.json(&["question", "answer", &question, "--choice", "left"]);
    assert_eq!(status, Some(3));
    host.state().behaviour = Behaviour::Serves;

    for run in ["first", "second"] {
        let (status, document) = host.json(&["question", "drafts"]);
        assert_eq!(status, Some(0), "{run}: {document}");
        let drafts = document["drafts"].as_array().expect("a list");
        assert_eq!(drafts.len(), 1, "{run}: {document}");
        assert_eq!(drafts[0]["question_id"], Value::String(question.clone()));
        assert_eq!(drafts[0]["state"], "offered", "{run}: {document}");
        assert_eq!(host.answers_received(), 0, "the {run} run sent nothing");
        assert!(host.kept().is_file(), "and the answer is still kept");
    }
    let shown = host.kr(&["question", "drafts"]);
    let shown = String::from_utf8_lossy(&shown.stdout);
    assert!(shown.contains("offered"), "{shown}");
    assert_eq!(host.answers_received(), 0);

    let (status, document) = host.json(&["question", "send", &question]);
    assert_eq!(status, Some(0), "{document}");
    assert_eq!(document["state"], "answered", "{document}");
    assert_eq!(host.answers_received(), 1, "sent once");
    assert!(!host.kept().exists(), "and no longer kept");
    let (status, document) = host.json(&["question", "drafts"]);
    assert_eq!(status, Some(0));
    assert_eq!(document["drafts"], Value::Array(Vec::new()), "{document}");
    assert_eq!(host.answers_received(), 1);
}

/// KR-REQ-11.63: a kept answer whose question moved while it was kept is retired unsent, says why,
/// and is no longer kept, so `kr question send` has nothing to send. The control, a question that
/// did not move, is offered in the test above.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_kept_answer_whose_question_moved_is_retired_unsent() {
    let host = Host::start(Behaviour::EndsAfterTheRead).await;
    let question = host.question();
    let (status, _) = host.json(&["question", "answer", &question, "--choice", "left"]);
    assert_eq!(status, Some(3));
    {
        let mut state = host.state();
        state.behaviour = Behaviour::Serves;
        state.question.revision = QuestionRevision::new(2);
    }

    let shown = host.kr(&["question", "drafts"]);
    assert_eq!(shown.status.code(), Some(0));
    let shown = String::from_utf8_lossy(&shown.stdout);
    assert!(shown.contains("retired"), "{shown}");
    assert!(shown.contains("moved to revision 2"), "{shown}");
    assert!(shown.contains("this command did not send it"), "{shown}");
    assert_eq!(host.answers_received(), 0, "nothing was sent");
    assert!(!host.kept().exists(), "a retired answer is no longer kept");

    let (status, document) = host.json(&["question", "drafts"]);
    assert_eq!(status, Some(0));
    assert_eq!(document["drafts"], Value::Array(Vec::new()), "{document}");
    let (status, document) = host.json(&["question", "send", &question]);
    assert_ne!(status, Some(0), "{document}");
    assert_eq!(host.answers_received(), 0, "and nothing sends it");
    assert_eq!(host.state().question.state, QuestionState::Pending);

    // `kr question send` meeting the moved question retires the answer too, and says it did not
    // send it.
    let host = kept_answer().await;
    let question = host.question();
    host.state().question.revision = QuestionRevision::new(2);
    let (status, document) = host.json(&["question", "send", &question]);
    assert_eq!(status, Some(8), "{document}");
    assert_eq!(document["code"], "STALE_SESSION", "{document}");
    let message = document["message"].as_str().expect("a message");
    assert!(message.contains("moved to revision 2"), "{message}");
    assert!(
        message.contains("this command did not send the kept answer"),
        "{message}"
    );
    assert!(!host.kept().exists(), "a retired answer is no longer kept");
    assert_eq!(host.answers_received(), 0, "nothing was sent");
}

/// A kept answer is decided on only by a worker whose frames this command reads. A worker of
/// another release answers in a shape this command is not sure to read, so a question that looks
/// to have moved on in its reply retires nothing: the answer stays kept and nothing is sent. The
/// control is the same question read by a worker that states this build, which retires the answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_worker_of_another_release_retires_no_kept_answer() {
    let host = kept_answer().await;
    let question = host.question();
    {
        let mut state = host.state();
        state.behaviour = Behaviour::IsOfAnEarlierBuild;
        state.question.revision = QuestionRevision::new(2);
    }

    let (status, document) = host.json(&["question", "drafts"]);
    assert_eq!(status, Some(8), "{document}");
    assert_eq!(document["code"], "UNSUPPORTED_SCHEMA", "{document}");
    assert!(host.kept().is_file(), "the answer is still kept");
    let (status, document) = host.json(&["question", "send", &question]);
    assert_eq!(status, Some(8), "{document}");
    assert_eq!(document["code"], "UNSUPPORTED_SCHEMA", "{document}");
    let message = document["message"].as_str().expect("a message");
    assert!(message.contains("still kept"), "{message}");
    assert!(host.kept().is_file(), "and still kept after a send");
    assert_eq!(host.answers_received(), 0, "nothing was sent");

    host.behave(Behaviour::Serves);
    let shown = host.kr(&["question", "drafts"]);
    let shown = String::from_utf8_lossy(&shown.stdout);
    assert!(shown.contains("retired"), "{shown}");
    assert!(!host.kept().exists(), "a worker that is read retires it");
    assert_eq!(host.answers_received(), 0);
}

/// KR-REQ-11.63, KR-REQ-23.24: an answer the worker took and whose reply was lost is kept as an
/// answer whose outcome is not known, and is never called unsent. The next `kr question drafts`
/// finds the question answered and retires it, so it is never sent twice, and nothing makes a
/// replacement for it by itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_answer_whose_reply_was_lost_is_kept_as_unknown_and_never_sent_twice() {
    let host = Host::start(Behaviour::TakesAnswersAndDropsTheReply).await;
    let question = host.question();
    let (status, document) = host.json(&["question", "answer", &question, "--choice", "left"]);
    assert_eq!(status, Some(3), "{document}");
    assert_eq!(document["code"], "OUTCOME_UNKNOWN", "{document}");
    assert_eq!(document["kept"], Value::Bool(true), "{document}");
    let message = document["message"].as_str().expect("a message");
    assert!(message.contains("is not known"), "{message}");
    assert!(!message.contains("did not send"), "{message}");
    assert!(host.kept().is_file());
    assert_eq!(host.answers_received(), 1, "the worker took it");

    host.behave(Behaviour::Serves);
    let (status, document) = host.json(&["question", "drafts"]);
    assert_eq!(status, Some(0), "{document}");
    assert_eq!(document["drafts"][0]["state"], "taken", "{document}");
    assert!(document["drafts"][0]["action_id"].is_string(), "{document}");
    assert!(!host.kept().exists(), "a taken answer is no longer kept");
    assert_eq!(host.answers_received(), 1, "and it was not sent again");

    // Found taken by `kr question drafts` for a person, or by `kr question send`, an answer that
    // arrived is never called unsent: what is said is that the host took it and that this command
    // did not send it.
    for sends in [false, true] {
        let host = Host::start(Behaviour::TakesAnswersAndDropsTheReply).await;
        let question = host.question();
        let (status, _) = host.json(&["question", "answer", &question, "--choice", "left"]);
        assert_eq!(status, Some(3));
        host.behave(Behaviour::Serves);
        let line = if sends {
            vec!["question", "send", question.as_str()]
        } else {
            vec!["question", "drafts"]
        };
        let output = host.kr(&line);
        let said = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(said.contains("took an earlier send"), "{line:?}: {said}");
        assert!(
            said.contains(if sends {
                "this command sent nothing"
            } else {
                "this command did not send"
            }),
            "{line:?}: {said}"
        );
        assert!(!said.contains("was not sent"), "{line:?}: {said}");
        assert!(
            !host.kept().exists(),
            "{line:?}: a taken answer is no longer kept"
        );
        assert_eq!(
            host.answers_received(),
            1,
            "{line:?}: and it was not sent again"
        );
    }
}

/// KR-REQ-11.63: a descriptor that cannot be read, or is not the owner's alone, says nothing about
/// the session, so `kr question drafts` fails and retires nothing. The control: the same
/// descriptor put right is offered again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_descriptor_that_cannot_be_read_retires_nothing() {
    let host = Host::start(Behaviour::EndsAfterTheRead).await;
    let question = host.question();
    let (status, _) = host.json(&["question", "answer", &question, "--choice", "left"]);
    assert_eq!(status, Some(3));
    host.behave(Behaviour::Serves);
    let published = std::fs::read(&host.descriptor).expect("the descriptor");

    // Not a descriptor at all.
    std::fs::write(&host.descriptor, b"not a descriptor").expect("overwritten");
    let (status, document) = host.json(&["question", "drafts"]);
    assert_ne!(status, Some(0), "{document}");
    assert!(
        host.kept().is_file(),
        "an unreadable descriptor retires nothing"
    );

    // A descriptor, readable by others.
    std::fs::write(&host.descriptor, &published).expect("put back");
    std::fs::set_permissions(&host.descriptor, std::fs::Permissions::from_mode(0o644))
        .expect("widened");
    let (status, document) = host.json(&["question", "drafts"]);
    assert_ne!(status, Some(0), "{document}");
    assert!(
        host.kept().is_file(),
        "an untrusted descriptor retires nothing"
    );

    // Put right, it is offered again.
    std::fs::set_permissions(&host.descriptor, std::fs::Permissions::from_mode(0o600))
        .expect("narrowed");
    let (status, document) = host.json(&["question", "drafts"]);
    assert_eq!(status, Some(0), "{document}");
    assert_eq!(document["drafts"][0]["state"], "offered", "{document}");
    assert_eq!(host.answers_received(), 0, "nothing was ever sent");
}

/// A fresh scripted session whose worker could not take an answer, which is kept, and which then
/// serves again.
async fn kept_answer() -> Host {
    let host = Host::start(Behaviour::EndsAfterTheRead).await;
    let (status, document) =
        host.json(&["question", "answer", &host.question(), "--choice", "left"]);
    assert_eq!(status, Some(3), "{document}");
    assert!(host.kept().is_file(), "the answer is kept");
    host.behave(Behaviour::Serves);
    host
}

/// KR-REQ-11.63: a session is gone only when its environment's daemon says so. With its descriptor
/// missing, a kept answer is retired unsent when the daemon's registry records the session closed
/// or never held it, and nothing is retired while there is no daemon to ask or the daemon reports
/// the session live, even though its worker cannot be found.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_missing_descriptor_retires_a_kept_answer_only_on_the_daemons_word() {
    for (registry, retired) in [
        (None, false),
        (Some(Registry::Live), false),
        (Some(Registry::NeverHeld), true),
        (Some(Registry::Closed), true),
    ] {
        let host = kept_answer().await;
        std::fs::remove_file(&host.descriptor).expect("the descriptor goes");
        let daemon = registry.map(|registry| host.daemon(registry));
        let (status, document) = host.json(&["question", "drafts"]);
        if retired {
            assert_eq!(status, Some(0), "{registry:?}: {document}");
            assert_eq!(
                document["drafts"][0]["state"], "retired",
                "{registry:?}: {document}"
            );
            assert_eq!(
                document["drafts"][0]["reason_code"], "UNKNOWN_SESSION",
                "{registry:?}: {document}"
            );
            assert!(
                !host.kept().exists(),
                "{registry:?}: a retired answer is not kept"
            );
        } else {
            assert_ne!(status, Some(0), "{registry:?}: {document}");
            let message = document["message"].as_str().expect("a message");
            assert!(message.contains("published no descriptor"), "{message}");
            if registry == Some(Registry::Live) {
                assert!(message.contains("reports it live"), "{message}");
            }
            assert!(host.kept().is_file(), "{registry:?}: nothing is retired");
        }
        assert_eq!(host.answers_received(), 0, "{registry:?}: nothing was sent");
        if let Some(daemon) = daemon {
            daemon.abort();
        }
    }
}

/// KR-REQ-11.63: a worker that cannot be reached retires its kept answer only on a closure its
/// daemon keeps. Its descriptor left behind says nothing either way, so with no daemon to ask, a
/// daemon that reports the session live, or one with no record of it, nothing is retired, and
/// `kr question drafts` names the worker it could not reach and what its daemon said.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unreachable_worker_retires_a_kept_answer_only_on_a_recorded_closure() {
    for (registry, retired) in [
        (None, false),
        (Some(Registry::Live), false),
        (Some(Registry::NeverHeld), false),
        (Some(Registry::Closed), true),
    ] {
        let mut host = kept_answer().await;
        host.stop_worker().await;
        assert!(host.descriptor.is_file(), "the descriptor is left behind");
        let daemon = registry.map(|registry| host.daemon(registry));
        let (status, document) = host.json(&["question", "drafts"]);
        if retired {
            assert_eq!(status, Some(0), "{registry:?}: {document}");
            assert_eq!(
                document["drafts"][0]["state"], "retired",
                "{registry:?}: {document}"
            );
            assert_eq!(
                document["drafts"][0]["reason_code"], "UNKNOWN_SESSION",
                "{registry:?}: {document}"
            );
            assert!(
                !host.kept().exists(),
                "{registry:?}: a retired answer is not kept"
            );
        } else {
            assert_eq!(status, Some(3), "{registry:?}: {document}");
            let message = document["message"].as_str().expect("a message");
            assert!(message.contains("worker could not be reached"), "{message}");
            assert!(message.contains("no kept answer was retired"), "{message}");
            match registry {
                Some(Registry::Live) => assert!(message.contains("reports it live"), "{message}"),
                Some(Registry::NeverHeld) => {
                    assert!(message.contains("has no record of it"), "{message}");
                }
                _ => assert!(message.contains("cannot be established"), "{message}"),
            }
            assert!(host.kept().is_file(), "{registry:?}: nothing is retired");
        }
        assert_eq!(host.answers_received(), 0, "{registry:?}: nothing was sent");
        if let Some(daemon) = daemon {
            daemon.abort();
        }
    }
}

/// KR-REQ-11.63: only a session's daemon says whether the session ended, so a worker that refuses
/// to read its questions with `UNKNOWN_SESSION` retires nothing. With a daemon that holds the
/// session live the answer is listed as unlisted and still kept; with no daemon to ask nothing is
/// decided. The control is the same worker serving again, whose kept answer is offered.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_worker_that_disowns_its_session_retires_nothing() {
    let host = kept_answer().await;
    host.behave(Behaviour::DisownsItsSession);
    let (status, document) = host.json(&["question", "drafts"]);
    assert_ne!(status, Some(0), "{document}");
    assert_eq!(document["code"], "RESOURCE_UNAVAILABLE", "{document}");
    assert!(host.kept().is_file(), "with no daemon, nothing is retired");

    let daemon = host.daemon(Registry::Live);
    let (status, document) = host.json(&["question", "drafts"]);
    assert_eq!(status, Some(0), "{document}");
    assert_eq!(document["drafts"][0]["state"], "unlisted", "{document}");
    assert!(
        host.kept().is_file(),
        "a live session's answer is not retired"
    );
    daemon.abort();

    host.behave(Behaviour::Serves);
    let (status, document) = host.json(&["question", "drafts"]);
    assert_eq!(status, Some(0), "{document}");
    assert_eq!(document["drafts"][0]["state"], "offered", "{document}");
    assert_eq!(host.answers_received(), 0, "nothing was sent");
}

/// KR-REQ-11.63: a live session that no longer lists a kept answer's question has not said the
/// session ended; only its environment's daemon says that. The answer is neither retired nor sent
/// while the daemon holds the session live or cannot be asked, by `kr question drafts` or by
/// `kr question send`. The control is a daemon that records the session closed, which retires it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_kept_answer_whose_question_is_not_listed_is_retired_only_on_the_daemons_word() {
    for (registry, retired) in [
        (Some(Registry::Live), false),
        (None, false),
        (Some(Registry::Closed), true),
    ] {
        let host = kept_answer().await;
        let question = host.question();
        host.behave(Behaviour::ListsNoQuestions);
        let daemon = registry.map(|registry| host.daemon(registry));
        let (status, document) = host.json(&["question", "drafts"]);
        if retired {
            assert_eq!(status, Some(0), "{registry:?}: {document}");
            assert_eq!(document["drafts"][0]["state"], "retired", "{document}");
            assert_eq!(document["drafts"][0]["reason_code"], "UNKNOWN_SESSION");
            assert!(
                !host.kept().exists(),
                "a closed session's answer is retired"
            );
        } else {
            assert!(
                host.kept().is_file(),
                "{registry:?}: drafts retires nothing: {document}"
            );
            if registry == Some(Registry::Live) {
                // Held live: listed as unlisted, and still kept.
                assert_eq!(status, Some(0), "{document}");
                assert_eq!(document["drafts"][0]["state"], "unlisted", "{document}");
                assert_eq!(document["drafts"][0]["reason_code"], "RESOURCE_UNAVAILABLE");
                let shown = host.kr(&["question", "drafts"]);
                let shown = String::from_utf8_lossy(&shown.stdout);
                assert!(shown.contains("unlisted"), "{shown}");
                assert!(shown.contains("still kept"), "{shown}");
            } else {
                // No daemon to ask: nothing is decided.
                assert_ne!(status, Some(0), "{document}");
            }
            let (status, document) = host.json(&["question", "send", &question]);
            assert_ne!(status, Some(0), "{registry:?}: {document}");
            let message = document["message"].as_str().expect("a message");
            assert!(
                message.contains("this command did not send it"),
                "{message}"
            );
            assert!(
                host.kept().is_file(),
                "{registry:?}: send retires nothing: {document}"
            );
        }
        assert_eq!(host.answers_received(), 0, "{registry:?}: nothing was sent");
        if let Some(daemon) = daemon {
            daemon.abort();
        }
    }
}

/// KR-REQ-11.63: a descriptor directory that cannot be trusted says nothing about whether a
/// session published a descriptor, so while it cannot be read nothing is retired, even by a daemon
/// with no record of the session. The control: the same directory put right, with no descriptor in
/// it, proves the descriptor absent, and that daemon's word retires the answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_descriptor_directory_that_cannot_be_trusted_retires_nothing() {
    let host = kept_answer().await;
    let daemon = host.daemon(Registry::NeverHeld);
    let directory = host.environment.descriptors_dir();
    std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o755)).expect("widened");
    for published in [true, false] {
        if !published {
            std::fs::remove_file(&host.descriptor).expect("the descriptor goes");
        }
        let (status, document) = host.json(&["question", "drafts"]);
        assert_ne!(status, Some(0), "published {published}: {document}");
        let message = document["message"].as_str().expect("a message");
        assert!(
            message.contains("has published a descriptor cannot be read"),
            "{message}"
        );
        assert!(
            host.kept().is_file(),
            "published {published}: nothing is retired"
        );
    }

    std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700)).expect("narrowed");
    let (status, document) = host.json(&["question", "drafts"]);
    assert_eq!(status, Some(0), "{document}");
    assert_eq!(document["drafts"][0]["state"], "retired", "{document}");
    assert_eq!(document["drafts"][0]["reason_code"], "UNKNOWN_SESSION");
    assert!(!host.kept().exists(), "a retired answer is not kept");
    assert_eq!(host.answers_received(), 0, "and it was never sent");
    daemon.abort();
}

/// KR-REQ-11.63: a kept answer's session is looked for, and asked after, only in the environment
/// it ran in. A session in a second environment is found and offered there; while that environment
/// cannot be identified nothing is retired; with its descriptor gone, this installation's own
/// daemon recording a closure retires nothing, and the session's own environment's daemon does.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_kept_answer_is_asked_after_only_in_its_own_environment() {
    let host = Host::start_in(Behaviour::EndsAfterTheRead, Place::SecondEnvironment).await;
    assert_ne!(
        host.environment.environment_id(),
        host.temp.environment_id(),
        "the session is not in this installation's own environment"
    );
    let question = host.question();
    let (status, document) = host.json(&["question", "answer", &question, "--choice", "left"]);
    assert_eq!(status, Some(3), "{document}");
    host.behave(Behaviour::Serves);
    let (status, document) = host.json(&["question", "drafts"]);
    assert_eq!(status, Some(0), "{document}");
    assert_eq!(document["drafts"][0]["state"], "offered", "{document}");

    // Its environment's identity cannot be read.
    let marker = host
        .environment
        .state_dir()
        .join(kr_ipc::paths::ENVIRONMENT_MARKER);
    std::fs::set_permissions(&marker, std::fs::Permissions::from_mode(0o644)).expect("widened");
    let (status, document) = host.json(&["question", "drafts"]);
    assert_ne!(status, Some(0), "{document}");
    let message = document["message"].as_str().expect("a message");
    assert!(message.contains("cannot be looked for"), "{message}");
    assert!(host.kept().is_file(), "nothing is retired");
    std::fs::set_permissions(&marker, std::fs::Permissions::from_mode(0o600)).expect("narrowed");

    // Its descriptor gone, another environment's daemon is not asked.
    std::fs::remove_file(&host.descriptor).expect("the descriptor goes");
    let installation = host.daemon_in(&host.temp.environment(), Registry::Closed);
    let (status, document) = host.json(&["question", "drafts"]);
    assert_ne!(status, Some(0), "{document}");
    assert!(
        host.kept().is_file(),
        "another environment's daemon retires nothing"
    );
    installation.abort();

    // Its own environment's daemon is.
    let own = host.daemon(Registry::Closed);
    let (status, document) = host.json(&["question", "drafts"]);
    assert_eq!(status, Some(0), "{document}");
    assert_eq!(document["drafts"][0]["state"], "retired", "{document}");
    assert_eq!(document["drafts"][0]["reason_code"], "UNKNOWN_SESSION");
    assert!(!host.kept().exists(), "a retired answer is not kept");
    assert_eq!(host.answers_received(), 0, "and it was never sent");
    own.abort();
}

/// KR-REQ-11.63: a worker that cannot say what became of an answer leaves its fate unknown, so the
/// answer is kept and never called unsent or refused, whether it was answered or sent from what
/// was kept.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_answer_a_worker_cannot_account_for_is_kept_as_unknown() {
    let host = Host::start(Behaviour::CannotSayWhatBecameOfAnswers).await;
    let question = host.question();
    for line in [
        vec!["question", "answer", question.as_str(), "--choice", "left"],
        vec!["question", "send", question.as_str()],
    ] {
        let (status, document) = host.json(&line);
        assert_ne!(status, Some(0), "{line:?}: {document}");
        assert_eq!(document["code"], "OUTCOME_UNKNOWN", "{line:?}: {document}");
        let message = document["message"].as_str().expect("a message");
        assert!(message.contains("is not known"), "{message}");
        assert!(!message.contains("did not send"), "{message}");
        assert!(!message.contains("did not take"), "{message}");
        assert!(host.kept().is_file(), "{line:?}: the answer is kept");
    }
}

/// KR-REQ-11.63: a kept answer sent to a worker whose reply cannot be read is still kept, under the
/// reply's own code, and is not called unsent, because the answer went out before the reply came
/// back.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_kept_answer_whose_reply_cannot_be_read_is_still_kept_as_unknown() {
    let host = Host::start(Behaviour::EndsAfterTheRead).await;
    let question = host.question();
    let (status, _) = host.json(&["question", "answer", &question, "--choice", "left"]);
    assert_eq!(status, Some(3));
    host.behave(Behaviour::RepliesWithGarbage);
    let (status, document) = host.json(&["question", "send", &question]);
    assert_eq!(status, Some(3), "{document}");
    assert_eq!(document["code"], "INVALID_ARGUMENT", "{document}");
    let message = document["message"].as_str().expect("a message");
    assert!(message.contains("is not known"), "{message}");
    assert!(!message.contains("did not send"), "{message}");
    assert!(host.kept().is_file(), "the answer is still kept");
    assert_eq!(host.answers_received(), 1);
}

/// KR-REQ-11.63: a worker that took an answer took it, even when its reply cannot be read, so the
/// answer is never called unsent and is not kept to be sent again. `kr question answer` says the
/// worker took it and keeps nothing; `kr question send` says so of a kept answer, and the next
/// `kr question drafts` finds the question answered and retires the copy without sending it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_answer_a_worker_took_is_never_called_unsent_when_its_reply_cannot_be_read() {
    let host = Host::start(Behaviour::TakesAnswersAndRepliesUnreadably).await;
    let question = host.question();
    let (status, document) = host.json(&["question", "answer", &question, "--choice", "left"]);
    assert_eq!(status, Some(1), "{document}");
    assert_eq!(document["code"], "INVALID_ARGUMENT", "{document}");
    let message = document["message"].as_str().expect("a message");
    assert!(message.contains("worker took the answer"), "{message}");
    assert!(message.contains("still kept"), "{message}");
    assert!(!message.contains("did not send"), "{message}");
    assert!(!message.contains("not known"), "{message}");
    assert!(
        host.kept().is_file(),
        "the pair stays, for the next reading to find taken"
    );
    assert_eq!(host.answers_received(), 1);

    let host = kept_answer().await;
    let question = host.question();
    host.behave(Behaviour::TakesAnswersAndRepliesUnreadably);
    let (status, document) = host.json(&["question", "send", &question]);
    assert_eq!(status, Some(1), "{document}");
    assert_eq!(document["code"], "INVALID_ARGUMENT", "{document}");
    assert!(document.get("kept").is_none(), "{document}");
    let message = document["message"].as_str().expect("a message");
    assert!(message.contains("worker took the answer"), "{message}");
    assert!(message.contains("still kept"), "{message}");
    assert!(!message.contains("did not send"), "{message}");
    assert_eq!(host.answers_received(), 1, "the worker took it");

    host.behave(Behaviour::Serves);
    let (status, document) = host.json(&["question", "drafts"]);
    assert_eq!(status, Some(0), "{document}");
    assert_eq!(document["drafts"][0]["state"], "taken", "{document}");
    assert!(!host.kept().exists(), "the copy is retired");
    assert_eq!(host.answers_received(), 1, "and it was not sent again");
}

/// KR-REQ-11.63: what an attempt established about an answer is reported whatever the store says
/// afterwards. A worker that took the answer, where the store can no longer be read, is still
/// reported as having taken it, by `kr question answer` and by `kr question send`, and an answer
/// whose fate is unknown is still reported as unknown; the store's state is said beside it. The
/// control is the same store mended, where the copy is retired as answered and never sent again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_an_attempt_established_is_reported_when_the_store_cannot_be_read_afterwards() {
    let host = Host::start(Behaviour::TakesAnswersAndRepliesUnreadably).await;
    let question = host.question();
    host.spoil_store_on_answer();
    let (status, document) = host.json(&["question", "answer", &question, "--choice", "left"]);
    host.mend_store();
    assert_eq!(status, Some(1), "{document}");
    assert_eq!(document["code"], "INVALID_ARGUMENT", "{document}");
    let message = document["message"].as_str().expect("a message");
    assert!(message.contains("worker took the answer"), "{message}");
    assert!(message.contains("cannot be read"), "{message}");
    assert!(!message.contains("did not send"), "{message}");
    assert!(host.kept().is_file(), "the pair stays");
    assert_eq!(host.answers_received(), 1);

    let host = kept_answer().await;
    let question = host.question();
    host.behave(Behaviour::TakesAnswersAndRepliesUnreadably);
    host.spoil_store_on_answer();
    let (status, document) = host.json(&["question", "send", &question]);
    host.mend_store();
    assert_eq!(status, Some(1), "{document}");
    assert_eq!(document["code"], "INVALID_ARGUMENT", "{document}");
    let message = document["message"].as_str().expect("a message");
    assert!(message.contains("worker took the answer"), "{message}");
    assert!(message.contains("cannot be read"), "{message}");
    assert!(!message.contains("did not send"), "{message}");
    host.behave(Behaviour::Serves);
    let (status, document) = host.json(&["question", "drafts"]);
    assert_eq!(status, Some(0), "{document}");
    assert_eq!(document["drafts"][0]["state"], "taken", "{document}");
    assert_eq!(host.answers_received(), 1, "and it was not sent again");

    let host = kept_answer().await;
    let question = host.question();
    host.behave(Behaviour::TakesAnswersAndDropsTheReply);
    host.spoil_store_on_answer();
    let (status, document) = host.json(&["question", "send", &question]);
    host.mend_store();
    assert_eq!(status, Some(1), "{document}");
    assert_eq!(document["code"], "OUTCOME_UNKNOWN", "{document}");
    assert!(document.get("kept").is_none(), "{document}");
    let message = document["message"].as_str().expect("a message");
    assert!(message.contains("is not known"), "{message}");
    assert!(message.contains("cannot be read"), "{message}");
    assert!(!message.contains("did not send"), "{message}");
    assert!(host.kept().is_file(), "the copy is still there");
}

/// KR-REQ-11.63: an answer to a question that ended before it reached the worker is not sent, and
/// an answer kept earlier for the same question, which the host never took, is reported as still
/// kept, never as removed. The control is the same answer with nothing kept before it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_answer_to_a_question_that_ended_says_an_earlier_answer_is_still_kept() {
    let host = Host::start(Behaviour::EndsAfterTheRead).await;
    let question = host.question();
    let (status, document) = host.json(&["question", "answer", &question, "--choice", "left"]);
    assert_eq!(status, Some(3), "{document}");
    assert!(host.kept().is_file());
    {
        // Somebody else answered it, so the host has no send of this device's.
        let mut state = host.state();
        state.behaviour = Behaviour::Serves;
        state.question.state = QuestionState::Answered;
    }

    let (status, document) = host.json(&["question", "answer", &question, "--choice", "left"]);
    assert_eq!(status, Some(8), "{document}");
    assert_eq!(document["code"], "QUESTION_RESOLVED", "{document}");
    let message = document["message"].as_str().expect("a message");
    assert!(message.contains("did not send this answer"), "{message}");
    assert!(message.contains("still kept"), "{message}");
    assert!(!message.contains("no longer kept"), "{message}");
    assert!(host.kept().is_file(), "the earlier answer is still kept");
    assert_eq!(
        host.answers_received(),
        0,
        "neither answer reached the worker"
    );

    // With nothing kept before it, nothing is said of an earlier answer.
    let host = Host::start(Behaviour::Serves).await;
    let question = host.question();
    let (status, _) = host.json(&["question", "answer", &question, "--choice", "left"]);
    assert_eq!(status, Some(0));
    let (status, document) = host.json(&["question", "answer", &question, "--choice", "left"]);
    assert_eq!(status, Some(8), "{document}");
    let message = document["message"].as_str().expect("a message");
    assert!(message.contains("did not send this answer"), "{message}");
    assert!(!message.contains("kept"), "{message}");
    assert_eq!(host.answers_received(), 1);
}

/// KR-REQ-11.63: an answer `kr question send` sent and its worker took is never called unsent, even
/// when the copy kept on this device cannot be removed afterwards. The command says the worker took
/// it and that the copy is still kept, and the next `kr question drafts` retires the copy without
/// sending it again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sent_answer_whose_kept_copy_cannot_be_removed_is_never_called_unsent() {
    let host = kept_answer().await;
    let question = host.question();
    host.behave(Behaviour::TakesAnswersAndLocksTheStore);
    let (status, document) = host.json(&["question", "send", &question]);
    host.unlock_store();
    assert_eq!(status, Some(1), "{document}");
    assert_eq!(document["code"], "STORAGE_UNAVAILABLE", "{document}");
    let message = document["message"].as_str().expect("a message");
    assert!(message.contains("worker took the answer"), "{message}");
    assert!(message.contains("still kept"), "{message}");
    assert!(!message.contains("did not send"), "{message}");
    assert!(host.kept().is_file(), "the copy could not be removed");
    assert_eq!(host.answers_received(), 1, "the worker took it");

    host.behave(Behaviour::Serves);
    let (status, document) = host.json(&["question", "drafts"]);
    assert_eq!(status, Some(0), "{document}");
    assert_eq!(document["drafts"][0]["state"], "taken", "{document}");
    assert!(!host.kept().exists(), "the copy is retired");
    assert_eq!(host.answers_received(), 1, "and it was not sent again");
}

/// KR-REQ-11.63: a worker that refuses the read `kr question send` makes first is reported with its
/// own code, and the answer is still kept, which the refusal says; `kr question drafts` retires
/// nothing either. The control is the same worker serving again, which takes it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refused_read_keeps_its_code_and_the_answer() {
    let host = Host::start(Behaviour::EndsAfterTheRead).await;
    let question = host.question();
    let (status, _) = host.json(&["question", "answer", &question, "--choice", "left"]);
    assert_eq!(status, Some(3));

    host.behave(Behaviour::RefusesReads);
    let (status, document) = host.json(&["question", "send", &question]);
    assert_eq!(status, Some(8), "{document}");
    assert_eq!(document["code"], "PERMISSION_DENIED", "{document}");
    let message = document["message"].as_str().expect("a message");
    assert!(message.contains("still kept"), "{message}");
    assert!(
        message.contains("this command did not send it"),
        "{message}"
    );
    assert!(host.kept().is_file());
    let (status, document) = host.json(&["question", "drafts"]);
    assert_eq!(status, Some(8), "{document}");
    assert_eq!(document["code"], "PERMISSION_DENIED", "{document}");
    assert!(host.kept().is_file(), "and drafts retires nothing");
    assert_eq!(host.answers_received(), 0);

    host.behave(Behaviour::Serves);
    let (status, document) = host.json(&["question", "send", &question]);
    assert_eq!(status, Some(0), "{document}");
    assert_eq!(host.answers_received(), 1);
}

/// Runs `kr question answer` for the host's question and returns its status and document.
fn answer_it(host: &Host) -> (Option<i32>, Value) {
    host.json(&["question", "answer", &host.question(), "--choice", "left"])
}

/// KR-REQ-11.63: a worker that cannot be asked at the first read is not taken for a session that
/// lacks the question. There is no question to answer then, so nothing is kept and nothing is
/// sent, and the command reports why the worker could not be asked: it could not be reached, it
/// refused the read (as a worker whose membership lease ended does), or its read failed another
/// way. The search goes on past a worker that was asked and lists no question. The control is a
/// worker that was asked and lists no question, which is what makes a question unknown.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_worker_that_cannot_be_asked_is_not_taken_for_one_that_lacks_the_question() {
    let mut host = Host::start(Behaviour::Serves).await;
    host.stop_worker().await;
    let (status, document) = answer_it(&host);
    assert_eq!(status, Some(3), "{document}");
    assert!(document.get("kept").is_none(), "{document}");
    let message = document["message"].as_str().expect("a message");
    assert!(message.contains("could not reach session"), "{message}");
    assert!(
        !host.kept().exists(),
        "a question that was not shown keeps nothing"
    );
    assert_eq!(host.answers_received(), 0);

    // The worker refuses to show its questions.
    let host = Host::start(Behaviour::RefusesReads).await;
    let (status, document) = answer_it(&host);
    assert_eq!(status, Some(8), "{document}");
    assert_eq!(document["code"], "PERMISSION_DENIED", "{document}");
    assert!(document.get("kept").is_none(), "{document}");
    assert!(!host.kept().exists());
    assert_eq!(host.answers_received(), 0);

    // The worker is reached and its read fails.
    let host = Host::start(Behaviour::DisownsItsSession).await;
    let (status, document) = answer_it(&host);
    assert_eq!(status, Some(8), "{document}");
    assert_eq!(document["code"], "UNKNOWN_SESSION", "{document}");
    assert!(!host.kept().exists());
    assert_eq!(host.answers_received(), 0);

    // A worker that was asked and lists nothing does not end the search: the session after it
    // could not be reached, and the question may be there.
    let host = Host::start(Behaviour::ListsNoQuestions).await;
    leave_a_descriptor_behind(&host);
    let (status, document) = answer_it(&host);
    assert_eq!(status, Some(3), "{document}");
    let message = document["message"].as_str().expect("a message");
    assert!(message.contains("could not reach session"), "{message}");
    assert!(!host.kept().exists());
    assert_eq!(host.answers_received(), 0);

    // The control: every worker was asked, and none lists the question.
    let host = Host::start(Behaviour::ListsNoQuestions).await;
    let (status, document) = answer_it(&host);
    assert_eq!(status, Some(2), "{document}");
    assert_eq!(document["code"], "INVALID_ARGUMENT", "{document}");
    assert!(!host.kept().exists());
    assert_eq!(host.answers_received(), 0);
}

/// Publishes the descriptor of a second session whose worker is not there, as an ended worker
/// leaves one behind.
fn leave_a_descriptor_behind(host: &Host) {
    let session_id = SessionId::new(kr_ipc::new_uuid());
    let display = DisplayNumber::new(2);
    let boot = kr_ipc::identity::boot_identity().expect("a boot identity");
    let process = kr_ipc::identity::current_process_start_identity().expect("a process identity");
    let identity = WorkerIdentity::generate(
        session_id,
        SessionEpoch::V1,
        boot.clone(),
        process.clone(),
        PROTOCOL_VERSION,
    )
    .expect("a worker identity");
    let descriptor = WorkerDescriptor {
        session_id,
        session_epoch: SessionEpoch::V1,
        environment_id: host.environment.environment_id(),
        display_number: display,
        boot_identity: boot,
        process_start_identity: process,
        protocol_version: PROTOCOL_VERSION,
        endpoint: host
            .environment
            .worker_endpoint(display)
            .expect("an endpoint")
            .as_text(),
        worker_public_key: *identity.public_key(),
        worker_profile: WorkerProfile::HeadlessUser,
        published_at_ms: TimestampMs::new(kr_ipc::now_ms().get()),
    };
    kr_ipc::descriptor::publish(&host.environment, &descriptor).expect("publishes the descriptor");
}

/// KR-REQ-11.63: when a worker of an earlier build was not read and another worker could not be
/// reached, the refusal names both, so the person is not told the question is in the first alone.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_worker_that_cannot_be_reached_is_named_beside_one_of_an_earlier_build() {
    let host = Host::start(Behaviour::IsOfAnEarlierBuild).await;
    leave_a_descriptor_behind(&host);
    let question = host.question();
    let (status, document) = host.json(&["question", "answer", &question, "--choice", "left"]);
    assert_eq!(status, Some(8), "{document}");
    assert_eq!(document["code"], "UNSUPPORTED_SCHEMA", "{document}");
    let message = document["message"].as_str().expect("a message");
    assert!(message.contains("earlier build"), "{message}");
    assert!(
        message.contains("Session 2 could not be asked either"),
        "{message}"
    );
    assert!(message.contains("could not reach session"), "{message}");
    assert!(!host.kept().exists());
    assert_eq!(host.answers_received(), 0);
}

/// KR-REQ-11.63: a session whose descriptor cannot be read cannot be asked, so a question no other
/// session lists is not unknown: the worker behind the descriptor may hold it. The control is the
/// same host without the unreadable descriptor, where every session was asked.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_descriptor_that_cannot_be_read_is_not_taken_for_a_session_without_the_question() {
    let host = Host::start(Behaviour::ListsNoQuestions).await;
    let (status, document) = answer_it(&host);
    assert_eq!(status, Some(2), "{document}");

    let unreadable = host
        .environment
        .descriptor_file(SessionId::new(kr_ipc::new_uuid()));
    std::fs::write(&unreadable, b"not a descriptor").expect("a file that is not a descriptor");
    std::fs::set_permissions(&unreadable, std::fs::Permissions::from_mode(0o600))
        .expect("readable by its owner alone, as a descriptor is");
    let (status, document) = answer_it(&host);
    assert_eq!(status, Some(3), "{document}");
    assert!(document.get("kept").is_none(), "{document}");
    let message = document["message"].as_str().expect("a message");
    assert!(message.contains("cannot be read"), "{message}");
    assert!(!host.kept().exists());
    assert_eq!(host.answers_received(), 0);
}

/// KR-REQ-11.63: a reply that is not a message came after the answer went out, so the answer is
/// recorded and stays kept with its fate unknown, and is never called unsent. The next reading asks
/// the host what became of it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_malformed_reply_leaves_the_answer_kept_with_its_fate_unknown() {
    let host = Host::start(Behaviour::RepliesWithGarbage).await;
    let question = host.question();
    let (status, document) = host.json(&["question", "answer", &question, "--choice", "left"]);
    assert_eq!(status, Some(3), "{document}");
    assert_eq!(document["ok"], Value::Bool(false), "{document}");
    assert_eq!(document["kept"], Value::Bool(true), "{document}");
    assert_eq!(document["code"], "INVALID_ARGUMENT", "{document}");
    let message = document["message"].as_str().expect("a message");
    assert!(message.contains("is not known"), "{message}");
    assert!(!message.contains("did not send"), "{message}");
    assert!(!message.contains("was not kept"), "{message}");
    assert!(host.kept().is_file(), "the pair stays");
    assert_eq!(host.sends().len(), 1, "and names the send");
    assert_eq!(host.answers_received(), 1);
}

/// The records of sends this build keeps beside the answers, as the tests below read them.
impl Host {
    /// Where the answers and their records are kept.
    fn store_dir(&self) -> PathBuf {
        self.temp.paths().state_root().join("kept-answers")
    }

    fn drafts(&self) -> kr_client::answers::AnswerDrafts {
        kr_client::answers::AnswerDrafts::open(self.store_dir()).expect("the store opens")
    }

    /// The record of sends kept for the question.
    fn record(&self) -> PathBuf {
        self.store_dir().join(format!("{}.send", self.question_id))
    }

    /// The sends the record names, when there is one.
    fn sends(&self) -> Vec<ActionId> {
        match std::fs::read(self.record()) {
            Ok(bytes) => {
                let record: kr_client::sends::SendRecord =
                    kr_cbor::from_canonical_slice(&bytes, &kr_cbor::Limits::DEFAULT)
                        .expect("a record of sends");
                record.sends
            }
            Err(_) => Vec::new(),
        }
    }

    fn arrivals(&self) -> Vec<Arrival> {
        self.state().arrivals.clone()
    }

    /// The closes and cancellations that reached the worker, by method and action.
    fn stops(&self) -> Vec<(String, ActionId)> {
        self.state().stops.clone()
    }

    /// Records the answer `yes` under the send `id` and nothing more, as an attempt does before it
    /// sends: what a crash right after leaves.
    fn record_pair(&self, id: ActionId) {
        // Read once: the guard of the worker's state is not held while another is asked for.
        let (session_id, revision) = {
            let state = self.state();
            (state.question.session_id, state.question.revision)
        };
        let draft = kr_client::answers::AnswerDraft {
            version: kr_client::answers::ANSWER_FORMAT,
            target: kr_protocol::envelope::ActionTarget {
                environment_id: self.environment.environment_id(),
                session_id: Nullable::some(session_id),
                session_epoch: Nullable::some(SessionEpoch::V1),
                application_instance_id: Nullable::null(),
                agent_binding_revision: Nullable::null(),
            },
            session_id,
            question_id: self.question_id,
            question_revision: revision,
            answer: kr_protocol::question::QuestionAnswer::Choice {
                choice_id: "left".to_owned(),
            },
            drafted_at_ms: TimestampMs::new(kr_ipc::now_ms().get()),
        };
        let drafts = self.drafts();
        let basis = drafts.basis(self.question_id).expect("the pair reads");
        let carried = basis.sends().to_vec();
        let writers = kr_ipc::install::hold_writers(
            &kr_ipc::install::Writing::in_roots(
                self.temp.paths().runtime_root(),
                self.temp.paths().state_root(),
            ),
            &mut || {},
        )
        .expect("writers");
        let leave = kr_client::answers::Leave {
            answers: writers
                .permit(&kr_client::answers::WRITTEN)
                .expect("permitted"),
            sends: writers
                .permit(&kr_client::sends::WRITTEN)
                .expect("permitted"),
        };
        drafts
            .begin(&draft, &basis, &carried, id, &leave)
            .expect("recorded");
    }
}

fn action(byte: u8) -> ActionId {
    ActionId::new(kr_protocol::scalars::Uuid::from_bytes([byte; 16]))
}

/// KR-REQ-11.63: the identifier an answer goes out under is recorded on this device before the
/// answer reaches the worker, and it is the one the worker saw.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_identifier_of_an_answer_is_recorded_before_it_reaches_the_worker() {
    let host = Host::start(Behaviour::TakesAnswersAndDropsTheReply).await;
    let question = host.question();
    let output = host.kr(&["question", "answer", &question, "--choice", "left"]);
    assert_eq!(output.status.code(), Some(3), "the reply was lost");
    assert_eq!(host.state().recorded_first, vec![true]);
    let arrivals = host.arrivals();
    assert_eq!(arrivals.len(), 1);
    assert_eq!(host.sends(), vec![arrivals[0].action_id]);
    assert!(host.kept().is_file());
}

/// KR-REQ-11.63: a crash between the record and the send leaves a draft the worker has no record
/// of. A reconnect offers it, reports that the host has no record of the earlier send, and sends
/// nothing; sending it is one command that names the earlier outcome and then goes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_draft_whose_send_the_host_has_no_record_of_is_offered_and_not_sent() {
    let host = Host::start(Behaviour::Serves).await;
    host.record_pair(action(9));
    let (status, document) = host.json(&["question", "drafts"]);
    assert_eq!(status, Some(0), "{document}");
    let drafts = document["drafts"].as_array().expect("drafts");
    assert_eq!(drafts.len(), 1, "{document}");
    assert_eq!(drafts[0]["state"], "offered", "{document}");
    assert_eq!(drafts[0]["earlier"][0]["state"], "no_record", "{document}");
    assert_eq!(host.arrivals().len(), 0, "a reconnect sends nothing");

    let question = host.question();
    let (status, document) = host.json(&["question", "send", &question]);
    assert_eq!(status, Some(0), "{document}");
    assert_eq!(document["earlier"][0]["state"], "no_record", "{document}");
    assert_eq!(host.arrivals().len(), 1);
    assert!(!host.kept().exists());
    assert!(!host.record().exists());
}

/// KR-REQ-11.63: an answer whose reply was lost after the worker took it is found taken at the next
/// reconnect: nothing is sent again, the copy is retired, and a new answer to the question says the
/// host took an earlier send rather than that the question was already answered.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_answer_whose_reply_was_lost_after_the_worker_took_it_is_found_taken() {
    let host = Host::start(Behaviour::TakesAnswersAndDropsTheReply).await;
    let question = host.question();
    let output = host.kr(&["question", "answer", &question, "--choice", "left"]);
    assert_eq!(output.status.code(), Some(3));
    assert_eq!(host.state().question.state, QuestionState::Answered);

    host.behave(Behaviour::Serves);
    // A new answer meets the question the earlier send answered, and is told so.
    let (status, document) = host.json(&["question", "answer", &question, "--choice", "right"]);
    assert_eq!(status, Some(1), "{document}");
    let message = document["message"].as_str().expect("a message");
    assert!(
        message.contains("took an earlier send of this answer"),
        "{message}"
    );
    assert!(!message.contains("already"), "{message}");
    assert_eq!(host.arrivals().len(), 1, "nothing was sent again");

    assert!(!host.kept().exists(), "the taken copy is no longer kept");
    assert!(!host.record().exists());

    // `drafts` finds the copy retired as taken, and sends nothing.
    let host = Host::start(Behaviour::TakesAnswersAndDropsTheReply).await;
    let question = host.question();
    host.kr(&["question", "answer", &question, "--choice", "left"]);
    let went = host.arrivals()[0].action_id;
    host.behave(Behaviour::Serves);
    let (status, document) = host.json(&["question", "drafts"]);
    assert_eq!(status, Some(0), "{document}");
    assert_eq!(document["drafts"][0]["state"], "taken", "{document}");
    assert_eq!(
        document["drafts"][0]["action_id"],
        Value::String(went.to_string()),
        "{document}"
    );
    assert_eq!(host.arrivals().len(), 1, "a reconnect sends nothing");
    assert!(!host.kept().exists(), "the taken copy is no longer kept");
    assert!(!host.record().exists());
}

/// KR-ACC-009, KR-REQ-11.63, KR-REQ-23.24: an uncertain outcome is shown before a new send names
/// it. `drafts` offers the answer with the uncertain send, and `send` names it in the one command:
/// the output and the document name the earlier outcome, and the worker saw the quote, with the
/// revision of the receipt it had shown.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_uncertain_send_is_named_by_the_next_send_and_shown_first() {
    let host = Host::start(Behaviour::CannotSayWhatBecameOfAnswers).await;
    let question = host.question();
    let output = host.kr(&["question", "answer", &question, "--choice", "left"]);
    assert_eq!(output.status.code(), Some(3));
    let uncertain = host.arrivals()[0].action_id;
    assert_eq!(host.sends(), vec![uncertain]);

    host.behave(Behaviour::Serves);
    let (_, document) = host.json(&["question", "drafts"]);
    assert_eq!(document["drafts"][0]["state"], "offered", "{document}");
    assert_eq!(
        document["drafts"][0]["earlier"][0]["state"], "unknown",
        "{document}"
    );
    assert_eq!(host.arrivals().len(), 1, "a reconnect sends nothing");

    // The human notice is issued before the send, on standard error.
    let output = host.kr(&["question", "send", &question]);
    assert_eq!(output.status.code(), Some(0));
    let said = String::from_utf8_lossy(&output.stderr);
    assert!(
        said.contains("ended with an outcome the host could not establish"),
        "{said}"
    );
    let arrivals = host.arrivals();
    assert_eq!(arrivals.len(), 2);
    assert_eq!(
        arrivals[1].quoted,
        Some(uncertain),
        "the send names the uncertain one"
    );
    assert_eq!(
        arrivals[1].quoted_revision,
        Some(3),
        "and the revision of its receipt that the worker had shown"
    );
    assert!(!host.kept().exists());
}

/// KR-REQ-11.63, KR-REQ-23.24: the same, with `--json`: the document names the earlier outcome before the new
/// result, and a failed send carries it too.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_earlier_outcome_is_named_in_the_document_of_a_send_and_of_a_failed_one() {
    let host = Host::start(Behaviour::CannotSayWhatBecameOfAnswers).await;
    let question = host.question();
    host.kr(&["question", "answer", &question, "--choice", "left"]);
    let uncertain = host.arrivals()[0].action_id;

    host.behave(Behaviour::RefusesAnswers);
    let (status, document) = host.json(&["question", "send", &question]);
    assert_ne!(status, Some(0), "{document}");
    assert_eq!(document["ok"], Value::Bool(false), "{document}");
    assert_eq!(document["earlier"][0]["state"], "unknown", "{document}");
    assert_eq!(
        document["earlier"][0]["action_id"],
        Value::String(uncertain.to_string()),
        "{document}"
    );

    host.behave(Behaviour::Serves);
    let (status, document) = host.json(&["question", "send", &question]);
    assert_eq!(status, Some(0), "{document}");
    assert_eq!(document["ok"], Value::Bool(true), "{document}");
    assert_eq!(document["earlier"][0]["state"], "unknown", "{document}");
}

/// KR-REQ-11.63: an earlier send that lands while a later one is on its way is reported as the one
/// the host took, and the report says that this command's own send went out and was refused. It
/// does not say that nothing was sent.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_send_the_host_refused_because_an_earlier_one_landed_is_not_called_unsent() {
    let host = Host::start(Behaviour::CannotSayWhatBecameOfAnswers).await;
    let question = host.question();
    let (status, _) = host.json(&["question", "answer", &question, "--choice", "left"]);
    assert_eq!(status, Some(3));
    let earlier = host.arrivals()[0].action_id;
    // Asked first, the worker has no receipt of it; the send lands while the next answer is on its
    // way.
    host.state().receipts.clear();
    host.state().late = Some(earlier);
    host.behave(Behaviour::Serves);

    let (status, document) = host.json(&["question", "answer", &question, "--choice", "right"]);
    assert_eq!(status, Some(1), "{document}");
    assert_eq!(document["code"], "QUESTION_RESOLVED", "{document}");
    let message = document["message"].as_str().expect("a message");
    assert!(
        message.contains(&format!("took a send of this answer (action {earlier})")),
        "{message}"
    );
    assert!(message.contains("this command's own send"), "{message}");
    assert!(!message.contains("sent nothing"), "{message}");
    // It says what is known, the send the host took and the send it refused, and claims neither
    // that a reply was lost nor which of the two went out first.
    for claim in ["reply was lost", "earlier", "after it"] {
        assert!(!message.contains(claim), "{claim}: {message}");
    }
    assert_eq!(
        host.arrivals().len(),
        2,
        "the second send reached the worker"
    );
    assert!(
        !host.kept().exists(),
        "the answer the host took is no longer kept"
    );
}

/// KR-REQ-11.63: a replacement answer the worker refuses keeps the pair while an earlier send is
/// unsettled, and the earlier send stays named; and sends the worker refuses in its own word leave
/// the record at once, so eight of them leave none.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refused_replacement_keeps_the_earlier_send_and_refused_sends_leave_the_record() {
    let host = Host::start(Behaviour::CannotSayWhatBecameOfAnswers).await;
    let question = host.question();
    host.kr(&["question", "answer", &question, "--choice", "left"]);
    let uncertain = host.arrivals()[0].action_id;

    host.behave(Behaviour::RefusesAnswers);
    let output = host.kr(&["question", "answer", &question, "--choice", "right"]);
    assert_ne!(output.status.code(), Some(0));
    // The replacement is what is kept, and the earlier send is still named; the refused one is not.
    assert!(host.kept().is_file());
    assert_eq!(host.sends(), vec![uncertain]);

    // Settle the uncertain one as refused, and keep the answer offline-looking: sends the worker
    // refuses leave nothing in the record.
    host.state().receipts.clear();
    for _ in 0..8 {
        let output = host.kr(&["question", "send", &question]);
        assert_ne!(output.status.code(), Some(0));
    }
    assert_eq!(
        host.sends(),
        vec![uncertain],
        "refused sends do not fill the record"
    );
    host.behave(Behaviour::Serves);
    let output = host.kr(&["question", "send", &question]);
    assert_eq!(output.status.code(), Some(0), "a ninth send is made");
}

/// KR-REQ-11.63: a record of sends that names no answer on disk is swept by `drafts`, and a record
/// that cannot be read closes the answer it sits beside.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_record_that_describes_no_answer_is_swept_and_one_that_cannot_be_read_closes_its_answer()
{
    let host = Host::start(Behaviour::Serves).await;
    host.record_pair(action(9));
    // The answer goes, as an older release removes one, and the record stays.
    std::fs::remove_file(host.kept()).expect("the answer goes");
    assert!(host.record().exists());
    let (status, document) = host.json(&["question", "drafts"]);
    assert_eq!(status, Some(0), "{document}");
    assert_eq!(document["drafts"], Value::Array(Vec::new()), "{document}");
    assert!(!host.record().exists(), "the orphan record was swept");

    // A record that cannot be read closes its answer: it is neither listed nor sent.
    host.record_pair(action(8));
    std::fs::write(host.record(), b"not a record").expect("damaged");
    let (status, document) = host.json(&["question", "drafts"]);
    assert_ne!(status, Some(0), "{document}");
    assert_eq!(host.arrivals().len(), 0);
    let question = host.question();
    let (status, document) = host.json(&["question", "send", &question]);
    assert_ne!(status, Some(0), "{document}");
    assert_eq!(host.arrivals().len(), 0, "nothing was sent");
}

/// KR-REQ-23.24, the client's half, for a cancellation: a cancellation whose outcome the worker could
/// not establish ends with `OUTCOME_UNKNOWN`, names its action and the command that reads it back,
/// and is sent once. A plain run again is refused by the worker, which holds the earlier outcome
/// against it, so nothing replaces it by itself. Only `--after-unknown` with that action reads the
/// receipt, shows it, and sends a new action that names the action and the revision shown; a
/// receipt that is not an unknown outcome is not named, and sends nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cancellation_of_unknown_outcome_is_sent_again_only_by_the_persons_later_request() {
    let host = Host::start(Behaviour::CannotSayWhatBecameOfRequestsToStop).await;
    let question = host.question();
    let session = host.state().question.session_id;

    let (status, stopped) = host.json(&["question", "cancel", &question]);
    assert_eq!(status, Some(1), "{stopped}");
    assert_eq!(stopped["code"], "OUTCOME_UNKNOWN", "{stopped}");
    let first = host.stops()[0].1;
    let said = stopped["message"].as_str().expect("a message");
    assert!(
        said.contains(&first.to_string()),
        "names the action: {said}"
    );
    assert!(
        said.contains(&format!("kr action read {first} --session {session}")),
        "and the command that reads it back: {said}"
    );
    assert!(
        said.contains(&format!("--after-unknown {first}")),
        "and the later request: {said}"
    );
    assert_eq!(host.stops().len(), 1, "it was sent once");

    // The worker serves again. A plain run is not the person's later request: it quotes nothing,
    // and the worker refuses it while the earlier outcome stands.
    host.behave(Behaviour::Serves);
    let (status, plain) = host.json(&["question", "cancel", &question]);
    assert_ne!(status, Some(0), "{plain}");
    assert!(
        plain["message"].as_str().is_some_and(|said| {
            said.contains(&format!(
                "kr question cancel {question} --after-unknown {first}"
            ))
        }),
        "and the refusal says the command that makes the later request: {plain}"
    );
    assert_eq!(host.stops().len(), 2, "this run sent one request");
    assert_eq!(host.arrivals()[0].quoted, None, "and it quoted nothing");
    assert_eq!(
        host.state().question.state,
        QuestionState::Pending,
        "the worker held the earlier outcome against it"
    );

    // The earlier outcome is shown before a new action goes. Where standard error takes nothing it
    // cannot be shown, so nothing is sent.
    #[cfg(target_os = "linux")]
    {
        let sent = host.stops().len();
        let full = std::fs::OpenOptions::new()
            .write(true)
            .open("/dev/full")
            .expect("/dev/full");
        let output = std::process::Command::new(support::kr())
            .args([
                "question",
                "cancel",
                &question,
                "--after-unknown",
                &first.to_string(),
            ])
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &host.home)
            .env("KR_RUNTIME_DIR", host.temp.paths().runtime_root())
            .env("KR_STATE_DIR", host.temp.paths().state_root())
            .current_dir(host.temp.root())
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::from(full))
            .output()
            .expect("kr runs");
        assert_ne!(output.status.code(), Some(0));
        assert_eq!(host.stops().len(), sent, "nothing was sent");
    }

    // The person's later request.
    let output = host.kr(&[
        "question",
        "cancel",
        &question,
        "--after-unknown",
        &first.to_string(),
    ]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let shown = String::from_utf8_lossy(&output.stderr);
    assert!(
        shown.contains(&first.to_string()) && shown.contains("revision 5"),
        "the earlier outcome is shown first: {shown}"
    );
    assert!(host.state().shown.contains(&first), "the receipt was read");
    let last = host.stops().last().expect("a request").1;
    assert_ne!(last, first, "a new action");
    assert_eq!(host.state().question.state, QuestionState::Cancelled);
    let arrivals = host.arrivals();
    assert_eq!(arrivals.len(), 2);
    assert_eq!(
        arrivals[1].quoted,
        Some(first),
        "it names the earlier action"
    );
    assert_eq!(
        arrivals[1].quoted_revision,
        Some(5),
        "and the revision of the receipt that was shown"
    );

    // An action that is not an outcome nobody knows is not one a later cancellation names.
    let sent = host.stops().len();
    let (status, refused) = host.json(&[
        "question",
        "cancel",
        &question,
        "--after-unknown",
        &last.to_string(),
    ]);
    assert_eq!(status, Some(2), "{refused}");
    assert_eq!(refused["code"], "INVALID_ARGUMENT", "{refused}");
    assert_eq!(host.stops().len(), sent, "and nothing was sent");
}

/// KR-REQ-23.24, the client's half, for a close: a connection that ends after the close was read, and
/// a worker that cannot say what became of it, each end `kr close` with `OUTCOME_UNKNOWN`, naming
/// the action it was sent as and the command that reads it back. It is sent once, under that action,
/// and nothing is sent again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_close_whose_outcome_is_not_known_names_its_action_and_is_sent_once() {
    for behaviour in [
        Behaviour::EndsAfterReadingARequestToStop,
        Behaviour::CannotSayWhatBecameOfRequestsToStop,
    ] {
        let host = Host::start(behaviour).await;
        let session = host.state().question.session_id;
        let (status, stopped) = host.json(&["close", "1"]);
        assert_eq!(status, Some(1), "{behaviour:?}: {stopped}");
        assert_eq!(
            stopped["code"], "OUTCOME_UNKNOWN",
            "{behaviour:?}: {stopped}"
        );
        let stops = host.stops();
        assert_eq!(stops.len(), 1, "{behaviour:?}: it was sent once");
        assert_eq!(stops[0].0, "session.close");
        let said = stopped["message"].as_str().expect("a message");
        assert!(
            said.contains(&format!(
                "kr action read {} --session {session} --environment {}",
                stops[0].1,
                host.environment.environment_id()
            )),
            "{behaviour:?}: {said}"
        );
        assert!(
            said.contains(&format!(
                "kr close {session} --environment {} --after-unknown {}",
                host.environment.environment_id(),
                stops[0].1
            )),
            "and the later request: {behaviour:?}: {said}"
        );
    }
}

/// KR-REQ-23.24, the client's half, for a close sent again: `kr close --after-unknown` with the
/// action of a close whose outcome the worker could not establish reads that receipt, shows it on
/// standard error, and sends a new action that names it and the revision shown, which the worker
/// admits under its own rule. A worker that cannot say what became of that one either ends `kr`
/// again, naming the new action and the later request that names it; nothing is sent where standard
/// error takes nothing, and none for a session with no live worker.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_close_of_unknown_outcome_is_sent_again_only_by_the_persons_later_request() {
    let host = Host::start(Behaviour::CannotSayWhatBecameOfRequestsToStop).await;
    let session = host.state().question.session_id;
    let (status, stopped) = host.json(&["close", "1"]);
    assert_eq!(status, Some(1), "{stopped}");
    let first = host.stops()[0].1;

    // The earlier outcome is shown before a new action goes. Where standard error takes nothing it
    // cannot be shown, so nothing is sent.
    #[cfg(target_os = "linux")]
    {
        let full = std::fs::OpenOptions::new()
            .write(true)
            .open("/dev/full")
            .expect("/dev/full");
        let output = std::process::Command::new(support::kr())
            .args(["close", "1", "--after-unknown", &first.to_string()])
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &host.home)
            .env("KR_RUNTIME_DIR", host.temp.paths().runtime_root())
            .env("KR_STATE_DIR", host.temp.paths().state_root())
            .current_dir(host.temp.root())
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::from(full))
            .output()
            .expect("kr runs");
        assert_ne!(output.status.code(), Some(0));
        assert_eq!(host.stops().len(), 1, "nothing was sent");
    }

    // The person's later request. The worker cannot say what became of this one either.
    let output = host.kr(&["close", "1", "--after-unknown", &first.to_string()]);
    assert_eq!(output.status.code(), Some(1));
    let shown = String::from_utf8_lossy(&output.stderr);
    assert!(
        shown.contains(&first.to_string()) && shown.contains("revision 7"),
        "the earlier outcome is shown first: {shown}"
    );
    assert!(host.state().shown.contains(&first), "the receipt was read");
    let stops = host.stops();
    assert_eq!(stops.len(), 2, "one request was sent");
    let second = stops[1].1;
    assert_ne!(second, first, "a new action");
    let arrival = host.arrivals().pop().expect("an arrival");
    assert_eq!(arrival.quoted, Some(first), "it names the earlier action");
    assert_eq!(
        arrival.quoted_revision,
        Some(7),
        "and the revision of the receipt that was shown"
    );
    assert!(
        shown.contains(&format!(
            "kr close {session} --environment {} --after-unknown {second}",
            host.environment.environment_id()
        )),
        "it ends again, naming the new action and the request that names it: {shown}"
    );

    // Where no descriptor is found, the command cannot read an earlier close from a worker.
    std::fs::remove_file(&host.descriptor).expect("the descriptor goes");
    let output = host.kr(&["close", "1", "--after-unknown", &second.to_string()]);
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(host.stops().len(), 2, "and nothing was sent");
}
