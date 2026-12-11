//! `session.glance` as a paired device is served it.
//!
//! The device names sessions and is told what each is doing. The host decides the call under the
//! device's pairing grant, tests each session against that grant's selectors, and asks only the
//! workers of the sessions that pass, each over the daemon's own link with the device's envelope.
//! The workers here are stand-ins on real endpoints that answer as each case says; each keeps the
//! forwarded reads it was sent, so a case sees what reached a worker and what did not. Every case
//! has a deadline of its own on the real clock, the stand-ins' bounds are injected at 100 ms, and
//! every task a stand-in starts ends with it.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use kr_ipc::endpoint::Listener;
use kr_ipc::framed::split;
use kr_ipc::verify::WorkerIdentity;
use kr_protocol::actor::ActorIngress;
use kr_protocol::envelope::{ControlFrame, Outcome, ParamsValue, Request, Response};
use kr_protocol::error::ErrorCode;
use kr_protocol::frame::StreamKind;
use kr_protocol::glance::{
    GlanceState, SessionGlanceEntry, SessionGlanceParams, SessionGlanceResult,
};
use kr_protocol::ids::{ConnectionId, RequestId, SessionEpoch, SessionId};
use kr_protocol::local::ForwardedRequest;
use kr_protocol::method::{Method, MethodVersion};
use kr_protocol::retained::{Level, RETAINED};
use kr_protocol::scalars::{CanonicalSet, DurationMs, Nullable};
use kr_protocol::session::DisplayNumber;

use super::glance::GlanceBounds;
use super::write_boundary::Recording;
use crate::service::a_close_a_worker_never_answers::{self as fake, Silent};

/// How long a case may run in all, on the real clock. Nothing is decided by it: a case that does
/// not end by itself is the one thing that runs it out.
const CASE_DEADLINE: Duration = Duration::from_secs(60);

/// The bound a case injects where it waits for a bound to end the read.
const SHORT: Duration = Duration::from_millis(100);

/// The bound of a read that is expected to be answered. It decides nothing.
const LONG: Duration = Duration::from_secs(30);

/// The bound that must not be the one to end a read: it is longer than a case may run, so that a
/// read it would have to end is left to the case's own bound.
const NEVER: Duration = Duration::from_secs(600);

/// How long a case lets a glance run that the injected bounds must end: a glance still running
/// then has no bound that works, and the case says so by an assertion of its own.
const TEN_SECONDS: Duration = Duration::from_secs(10);

/// How long a stand-in holds an answer, or a case holds the directory, so that the answer or the
/// release comes after a bound a case sets to end the read ([`SHORT`]). It is far under
/// [`TEN_SECONDS`]: where the bound is gone, the glance ends by the late answer and the case fails
/// by what it was told, not by a wait that never ends.
const LATE: Duration = Duration::from_secs(2);

/// How a stand-in answers a forwarded glance.
#[derive(Clone, Copy)]
enum Mode {
    /// With the session's one entry, working.
    Working,
    /// Never.
    Stalled,
    /// With one entry that names another session.
    Another,
    /// With the session's one entry in the state given, and the times that state may carry.
    Says(GlanceState),
}

/// The forwarded reads a stand-in was sent, in the order they came.
type Seen = Arc<Mutex<Vec<ForwardedRequest>>>;

/// What a case does while the host waits for a worker: it runs after the worker has noted a read
/// and before the worker answers it. It is awaited, so what it changes has changed by the time the
/// worker answers.
type Step = Arc<dyn Fn() -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;

/// A [`Step`] that runs the future `make` makes each time a worker meets it.
fn a_step<F, Fut>(make: F) -> Step
where
    F: Fn() -> Fut + Send + Sync + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    Arc::new(move || -> Pin<Box<dyn Future<Output = ()> + Send>> { Box::pin(make()) })
}

/// A [`Step`] that holds a worker for [`LATE`] and then tells `given` that its answer follows.
fn a_late_answer(given: &Arc<tokio::sync::Notify>) -> Step {
    let given = Arc::clone(given);
    a_step(move || {
        let given = Arc::clone(&given);
        async move {
            tokio::time::sleep(LATE).await;
            given.notify_one();
        }
    })
}

/// An endpoint that proves itself as a worker and answers each forwarded glance as `mode` says.
/// Every connection it accepts is a task of its own, which ends when the endpoint's task does.
fn glance_worker(
    mode: Mode,
    seen: Seen,
) -> impl FnOnce(Listener, Arc<WorkerIdentity>, String) -> tokio::task::JoinHandle<()> {
    glance_worker_stepping(mode, seen, None)
}

/// As [`glance_worker`], and where a `step` is given the worker runs it after it has noted each
/// forwarded glance and before it answers.
fn glance_worker_stepping(
    mode: Mode,
    seen: Seen,
    step: Option<Step>,
) -> impl FnOnce(Listener, Arc<WorkerIdentity>, String) -> tokio::task::JoinHandle<()> {
    move |listener, identity, endpoint_text| {
        tokio::spawn(async move {
            let mut connections = tokio::task::JoinSet::new();
            loop {
                let Ok((connection, peer)) = listener.accept().await else {
                    return;
                };
                let (identity, endpoint_text, seen, step) = (
                    Arc::clone(&identity),
                    endpoint_text.clone(),
                    Arc::clone(&seen),
                    step.clone(),
                );
                connections.spawn(async move {
                    let (mut reader, mut writer) = split(connection, StreamKind::Control);
                    let connection_id = ConnectionId::new(kr_ipc::new_uuid());
                    while let Ok(frame) = reader.read_message::<ControlFrame>().await {
                        if let Some(answers) = fake::handshake(
                            &frame,
                            &identity,
                            &endpoint_text,
                            connection_id,
                            &peer,
                            &CanonicalSet::new(),
                        ) {
                            for answer in answers {
                                if writer.write_message(&answer).await.is_err() {
                                    return;
                                }
                            }
                            continue;
                        }
                        // The daemon reads the session itself when a connection is opened for it.
                        if let ControlFrame::Request(request) = &frame
                            && request.method == Method::SessionRead.into()
                        {
                            let read = fake::read_result(identity.session_id());
                            let answer = ControlFrame::Response(Response {
                                request_id: request.request_id,
                                outcome: Outcome::Ok(
                                    ParamsValue::from_typed(&read).expect("encodes"),
                                ),
                            });
                            if writer.write_message(&answer).await.is_err() {
                                return;
                            }
                            continue;
                        }
                        let ControlFrame::ForwardedRead(read) = frame else {
                            continue;
                        };
                        seen.lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .push((*read).clone());
                        if let Some(step) = &step {
                            step().await;
                        }
                        let asked: SessionGlanceParams = read
                            .request
                            .params
                            .to_typed()
                            .expect("a glance's parameters");
                        let named = asked.session_ids[0];
                        let session_id = match mode {
                            Mode::Working | Mode::Says(_) => named,
                            Mode::Another => SessionId::new(kr_ipc::new_uuid()),
                            Mode::Stalled => continue,
                        };
                        let state = match mode {
                            Mode::Says(state) => state,
                            _ => GlanceState::Working,
                        };
                        let timed = |present: bool, ms: u64| {
                            if present {
                                Nullable::some(DurationMs::new(ms))
                            } else {
                                Nullable::null()
                            }
                        };
                        let result = SessionGlanceResult {
                            sessions: vec![SessionGlanceEntry {
                                session_id,
                                state,
                                age_ms: timed(
                                    !matches!(
                                        state,
                                        GlanceState::Nothing | GlanceState::NotAvailable
                                    ),
                                    1_000,
                                ),
                                stands_for_ms: timed(
                                    matches!(state, GlanceState::Working | GlanceState::NeedsYou),
                                    5_000,
                                ),
                            }],
                        };
                        let answer = ControlFrame::Response(Response {
                            request_id: read.request.request_id,
                            outcome: Outcome::Ok(
                                ParamsValue::from_typed(&result).expect("encodes"),
                            ),
                        });
                        if writer.write_message(&answer).await.is_err() {
                            return;
                        }
                    }
                });
            }
        })
    }
}

/// A daemon with one worker, a stand-in that answers as `mode` says.
async fn world(mode: Mode) -> (Silent, Seen) {
    let seen = Seen::default();
    let world = fake::fake_world_reached(glance_worker(mode, Arc::clone(&seen))).await;
    (world, seen)
}

/// A daemon with one worker, a stand-in that answers as `mode` says after it has run `step`.
async fn world_stepping(mode: Mode, step: Step) -> (Silent, Seen) {
    let seen = Seen::default();
    let world =
        fake::fake_world_reached(glance_worker_stepping(mode, Arc::clone(&seen), Some(step))).await;
    (world, seen)
}

/// A daemon on clocks the case moves by hand, with one worker as `world` has, which the daemon has
/// not reached: the worker a case reads is made with [`another_worker_stepping`].
async fn world_on(clocks: crate::service::Clocks, mode: Mode) -> (Silent, Seen) {
    let seen = Seen::default();
    let world = fake::fake_world_on(Some(clocks), glance_worker(mode, Arc::clone(&seen))).await;
    (world, seen)
}

/// A second worker for another session, in the same daemon.
async fn another_worker(
    world: &Silent,
    mode: Mode,
    level: kr_protocol::retained::Level,
) -> (SessionId, Seen, tokio::task::JoinHandle<()>) {
    let session_id = SessionId::new(kr_ipc::new_uuid());
    another_worker_stepping(world, session_id, 2, mode, level, None).await
}

/// As [`another_worker`], for the session `session_id` on the display `display`, with a `step` that
/// the worker runs after it has noted a read and before it answers. Two workers of one daemon need
/// two displays.
async fn another_worker_stepping(
    world: &Silent,
    session_id: SessionId,
    display: u64,
    mode: Mode,
    level: kr_protocol::retained::Level,
    step: Option<Step>,
) -> (SessionId, Seen, tokio::task::JoinHandle<()>) {
    let environment = world._temp.environment();
    let endpoint = environment
        .worker_endpoint(DisplayNumber::new(display))
        .expect("an endpoint");
    let identity = Arc::new(
        WorkerIdentity::generate(
            session_id,
            SessionEpoch::V1,
            kr_ipc::identity::boot_identity().expect("a boot identity"),
            kr_ipc::identity::process_start_identity(std::process::id())
                .expect("this process's start identity"),
            kr_protocol::hello::PROTOCOL_VERSION,
        )
        .expect("generates a worker identity"),
    );
    let descriptor = kr_protocol::worker::WorkerDescriptor {
        session_id,
        session_epoch: SessionEpoch::V1,
        environment_id: world.environment_id,
        display_number: DisplayNumber::new(display),
        boot_identity: identity.boot_identity().clone(),
        process_start_identity: identity.process_start_identity().clone(),
        protocol_version: kr_protocol::hello::PROTOCOL_VERSION,
        endpoint: endpoint.as_text(),
        worker_public_key: *identity.public_key(),
        worker_profile: kr_protocol::identity::WorkerProfile::HeadlessUser,
        published_at_ms: kr_ipc::now_ms(),
    };
    let seen = Seen::default();
    let listener = Listener::bind(&endpoint).expect("binds the worker endpoint");
    let serving = glance_worker_stepping(mode, Arc::clone(&seen), step)(
        listener,
        identity,
        endpoint.as_text(),
    );
    world
        .controller
        .local_access
        .note_worker(session_id, false, None);
    world.controller.directory.lock().await.insert(
        crate::directory::KnownWorker {
            level,
            release: None,
            gateway_peer_check: None,
            descriptor,
            endpoint,
        },
        None,
    );
    (session_id, seen, serving)
}

/// A device committed to `controller`'s records, paired under the grant `shape` makes of one that
/// sees every session and nothing else: `session.view`, no retained history and no expiry.
fn paired(
    controller: &crate::service::Controller,
    byte: u8,
    shape: impl FnOnce(&mut kr_protocol::grant::Grant),
) -> crate::service::net::devices::DeviceRecord {
    let revision = controller.policy().authority_revision();
    let (mut grant, _) =
        crate::service::net::tests::granted(kr_protocol::grant::GrantExpiry::Never, revision);
    shape(&mut grant);
    let device = crate::service::net::devices::DeviceRecord {
        device_id: grant.recipient_device_id,
        endpoint_id: kr_protocol::scalars::EndpointKey::from_bytes([byte; 32]),
        device_key_revision: kr_protocol::ids::DeviceKeyRevision::new(1),
        authorisation: kr_protocol::scalars::AuthorisationKey::from_bytes([byte; 32]),
        stored_envelope: None,
        notification_preview: None,
        device_name: kr_protocol::pairing::DeviceName::new("A phone").expect("a name"),
        platform: kr_protocol::pairing::DevicePlatform::Ios,
        grant,
        paired_at_ms: kr_protocol::scalars::TimestampMs::new(1),
        revoked_at_ms: None,
        committed_invitation_id: None,
        expired_at_ms: None,
    };
    controller.devices().commit(&device).expect("paired");
    device
}

/// One `session.glance` request naming `sessions`.
fn glance_request(id: u64, sessions: &[SessionId]) -> Request {
    Request {
        request_id: RequestId::new(id),
        method: Method::SessionGlance.into(),
        method_version: MethodVersion::V1,
        params: ParamsValue::from_typed(&SessionGlanceParams {
            session_ids: sessions.to_vec(),
        })
        .expect("encodes"),
    }
}

/// What the device is told: the entries of the answer, or the refusal's code.
fn told(answer: &ControlFrame) -> Result<Vec<SessionGlanceEntry>, ErrorCode> {
    match answer {
        ControlFrame::Response(Response {
            outcome: Outcome::Ok(value),
            ..
        }) => Ok(value
            .to_typed::<SessionGlanceResult>()
            .expect("a result of the declared shape")
            .sessions),
        ControlFrame::Response(Response {
            outcome: Outcome::Error(error),
            ..
        }) => Err(error.code),
        other => panic!("the read was not answered: {other:?}"),
    }
}

/// Asserts that `answer` is a whole refusal: its code is `code`, its words are exactly `words`, and
/// the words name none of `sessions`.
fn assert_refused_naming_none(
    answer: &ControlFrame,
    code: ErrorCode,
    words: &str,
    sessions: &[SessionId],
) {
    let ControlFrame::Response(Response {
        outcome: Outcome::Error(error),
        ..
    }) = answer
    else {
        panic!("the call was not refused: {answer:?}");
    };
    assert_eq!(error.code, code, "the refusal's code: {answer:?}");
    assert_eq!(error.message, words, "the refusal's words: {answer:?}");
    assert!(
        !error.message.is_empty(),
        "the refusal has its words: {answer:?}"
    );
    let words = error.message.to_lowercase();
    for session in sessions {
        let shown = session.to_string().to_lowercase();
        assert!(
            !words.contains(&shown) && !words.contains(&shown.replace('-', "")),
            "the refusal's words name no session: {answer:?}"
        );
    }
}

/// Reads on `connection` within `bounds`, with the decision the answer was made under.
async fn glance_within(
    connection: &super::RemoteConnection,
    request: &Request,
    bounds: GlanceBounds,
) -> ControlFrame {
    let entry = Method::SessionGlance.entry();
    let validated = connection.admitted_at().await.expect("admitted");
    connection
        .session_glance_within(request, entry, validated, &mut None, bounds)
        .await
}

const fn bounds(worker: Duration, batch: Duration) -> GlanceBounds {
    GlanceBounds { worker, batch }
}

fn reads(seen: &Seen) -> Vec<ForwardedRequest> {
    seen.lock().unwrap_or_else(PoisonError::into_inner).clone()
}

/// A device whose grant admits the session is told what the session's worker answered, and the
/// worker was asked once, as that device: its envelope, its grant's history and the one session.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_is_told_what_the_worker_of_a_session_its_grant_admits_answers() {
    tokio::time::timeout(CASE_DEADLINE, async {
        let (world, seen) = world(Mode::Working).await;
        let device = paired(&world.controller, 10, |_| {});
        let connection = super::RemoteConnection::for_test(&world.controller, device.clone());
        let request = glance_request(1, &[world.session_id]);
        let answer = glance_within(&connection, &request, bounds(LONG, LONG)).await;
        let entries = told(&answer).expect("the read is answered");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].session_id, world.session_id);
        assert_eq!(entries[0].state, GlanceState::Working);
        assert_eq!(entries[0].age_ms, Nullable::some(DurationMs::new(1_000)));

        let sent = reads(&seen);
        assert_eq!(sent.len(), 1, "one worker, asked once");
        assert_eq!(sent[0].request.method, Method::SessionGlance.into());
        let asked: SessionGlanceParams = sent[0].request.params.to_typed().expect("parameters");
        assert_eq!(asked.session_ids, vec![world.session_id]);
        assert_eq!(sent[0].actor.ingress, ActorIngress::PairedDevice);
        assert_eq!(sent[0].actor.device_id, Nullable::some(device.device_id));
        assert_eq!(
            sent[0].actor.grant_id,
            Nullable::some(device.grant.grant_id)
        );
        assert_eq!(sent[0].history.as_ref(), Some(&device.grant.history));
        world.serving.abort();
    })
    .await
    .expect("the case ends in time");
}

/// A session the grant's selectors do not admit has no entry, and nothing reaches its worker,
/// whether the session is there with its worker or is not there at all: the two answers are the
/// same bytes. The session the grant does admit is asked, which shows the worker is reachable.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_session_the_grant_does_not_admit_has_no_entry_and_its_worker_is_never_asked() {
    use std::sync::atomic::{AtomicBool, Ordering};

    tokio::time::timeout(CASE_DEADLINE, async {
        let (world, seen) = world(Mode::Working).await;
        let (other, other_seen, other_serving) =
            another_worker(&world, Mode::Working, Level::this()).await;
        // A device whose grant sees the second session alone.
        let device = paired(&world.controller, 11, |grant| {
            grant.session_selector = kr_protocol::grant::SessionSelector::These {
                session_ids: [other].into_iter().collect(),
            };
        });
        let connection = super::RemoteConnection::for_test(&world.controller, device);
        let absent = SessionId::new(kr_ipc::new_uuid());

        let admitted = glance_within(
            &connection,
            &glance_request(1, &[other]),
            bounds(LONG, LONG),
        )
        .await;
        assert_eq!(told(&admitted).expect("answered").len(), 1);
        assert_eq!(
            reads(&other_seen).len(),
            1,
            "the admitted session's worker was asked"
        );

        let denied_present = glance_within(
            &connection,
            &glance_request(2, &[world.session_id]),
            bounds(LONG, LONG),
        )
        .await;
        let denied_absent = glance_within(
            &connection,
            &glance_request(2, &[absent]),
            bounds(LONG, LONG),
        )
        .await;
        assert_eq!(told(&denied_present), Ok(Vec::new()));
        assert_eq!(
            format!("{denied_present:?}"),
            format!("{denied_absent:?}"),
            "a denied session that is there and one that is not give the same answer"
        );
        assert_eq!(
            reads(&seen).len(),
            0,
            "the worker of a session not admitted was never asked"
        );

        // A session not admitted never reaches the directory: with the directory held by a task
        // that lets it go by itself after [`LATE`], a glance of such sessions ends with no entry
        // before the directory is let go. A glance that read the directory first would end only
        // after it, and the task says which came first.
        let let_go = Arc::new(AtomicBool::new(false));
        let (holding, held) = tokio::sync::oneshot::channel();
        let holder = tokio::spawn({
            let controller = Arc::clone(&world.controller);
            let let_go = Arc::clone(&let_go);
            async move {
                let directory = controller.directory.lock().await;
                let _ = holding.send(());
                tokio::time::sleep(LATE).await;
                let_go.store(true, Ordering::SeqCst);
                drop(directory);
            }
        });
        tokio::time::timeout(TEN_SECONDS, held)
            .await
            .expect("the directory was held in time")
            .expect("the holder took the directory");
        let held_answer = tokio::time::timeout(
            TEN_SECONDS,
            glance_within(
                &connection,
                &glance_request(4, &[world.session_id, absent]),
                bounds(NEVER, SHORT),
            ),
        )
        .await
        .expect("the glance ended");
        let directory_was_let_go = let_go.load(Ordering::SeqCst);
        assert!(
            !directory_was_let_go,
            "a session not admitted waited for the directory"
        );
        assert_eq!(told(&held_answer), Ok(Vec::new()));
        tokio::time::timeout(TEN_SECONDS, holder)
            .await
            .expect("the directory was let go in time")
            .expect("the holder ended");

        // The list keeps the order of the call and leaves the denied one out.
        let mixed = glance_within(
            &connection,
            &glance_request(3, &[world.session_id, other, absent]),
            bounds(LONG, LONG),
        )
        .await;
        let entries = told(&mixed).expect("answered");
        assert_eq!(
            entries
                .iter()
                .map(|entry| entry.session_id)
                .collect::<Vec<_>>(),
            vec![other]
        );
        assert_eq!(reads(&seen).len(), 0);
        other_serving.abort();
        world.serving.abort();
    })
    .await
    .expect("the case ends in time");
}

/// A list of no session, of more than sixty-four and with one named twice is refused as an invalid
/// argument, and sixty-four pass.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_list_that_names_none_too_many_or_one_twice_is_refused() {
    tokio::time::timeout(CASE_DEADLINE, async {
        let (world, seen) = world(Mode::Working).await;
        let device = paired(&world.controller, 12, |_| {});
        let connection = super::RemoteConnection::for_test(&world.controller, device);
        let many = |count: usize| -> Vec<SessionId> {
            (0..count)
                .map(|_| SessionId::new(kr_ipc::new_uuid()))
                .collect()
        };
        let mut twice = many(2);
        twice.push(twice[0]);
        for (id, list) in [(1, Vec::new()), (2, many(65)), (3, twice)] {
            let answer =
                glance_within(&connection, &glance_request(id, &list), bounds(LONG, LONG)).await;
            assert_eq!(
                told(&answer),
                Err(ErrorCode::InvalidArgument),
                "{} sessions",
                list.len()
            );
        }
        let answer = glance_within(
            &connection,
            &glance_request(4, &many(64)),
            bounds(LONG, LONG),
        )
        .await;
        assert_eq!(
            told(&answer),
            Ok(Vec::new()),
            "sixty-four sessions are within the limit"
        );
        assert_eq!(reads(&seen).len(), 0);
        world.serving.abort();
    })
    .await
    .expect("the case ends in time");
}

/// One plain read of the world's session over the daemon's read link, with the long patience, so
/// that the link is open and in its slot when a glance with a short bound reads it.
async fn a_plain_read_first(world: &Silent) {
    world
        .controller
        .read_over_the_read_link(&world.worker, LONG)
        .await
        .expect("the worker answers a plain read");
}

/// A worker that answers after the bound, one that names another session and a session with no
/// worker are three different failures of a session the grant admits: the first two are told as
/// not available under the worker's own bound, and the third has no entry. Neither refuses the
/// call. The late answer, when it is given, changes nothing of what was told.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_worker_that_fails_is_told_as_not_available_and_a_session_with_no_worker_has_no_entry() {
    tokio::time::timeout(CASE_DEADLINE, async {
        let late = Arc::new(tokio::sync::Notify::new());
        let (world, _seen) =
            world_stepping(Mode::Says(GlanceState::NeedsYou), a_late_answer(&late)).await;
        let (wrong, _wrong_seen, wrong_serving) =
            another_worker(&world, Mode::Another, Level::this()).await;
        let device = paired(&world.controller, 13, |_| {});
        let connection = super::RemoteConnection::for_test(&world.controller, device);
        let without = SessionId::new(kr_ipc::new_uuid());
        a_plain_read_first(&world).await;
        let ended = tokio::time::timeout(
            TEN_SECONDS,
            glance_within(
                &connection,
                &glance_request(1, &[world.session_id, wrong, without]),
                bounds(SHORT, NEVER),
            ),
        )
        .await;
        assert!(ended.is_ok(), "the worker's own bound ended the glance");
        let answer = ended.expect("the glance ended");
        let entries = told(&answer).expect("the call is answered");
        assert_eq!(entries.len(), 2, "the session with no worker has no entry");
        for (entry, session_id) in entries.iter().zip([world.session_id, wrong]) {
            assert_eq!(
                entry.session_id, session_id,
                "the identifier is the request's own"
            );
            assert_eq!(entry.state, GlanceState::NotAvailable);
            assert_eq!(entry.age_ms, Nullable::null());
            assert_eq!(entry.stands_for_ms, Nullable::null());
        }
        // The worker's answer comes now, after the glance was told, and is waited for within a
        // bound. The next glance, whose own read is as late, is told what the first was.
        tokio::time::timeout(TEN_SECONDS, late.notified())
            .await
            .expect("the worker gave its late answer");
        let again = tokio::time::timeout(
            TEN_SECONDS,
            glance_within(
                &connection,
                &glance_request(2, &[world.session_id, wrong, without]),
                bounds(SHORT, NEVER),
            ),
        )
        .await
        .expect("the second glance ended");
        assert_eq!(
            told(&again),
            Ok(entries),
            "the late answer changed nothing of what was told: {again:?}"
        );
        wrong_serving.abort();
        world.serving.abort();
    })
    .await
    .expect("the case ends in time");
}

/// The batch's bound ends a read on its own where the worker's bound is far off: a worker that
/// answers after it, and a lookup of a worker that waits on a directory that is let go after it,
/// are told as not available. Neither late event changes what was told.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_batch_bound_ends_a_stalled_worker_and_a_stalled_lookup_alone() {
    tokio::time::timeout(CASE_DEADLINE, async {
        let late = Arc::new(tokio::sync::Notify::new());
        let (world, seen) =
            world_stepping(Mode::Says(GlanceState::NeedsYou), a_late_answer(&late)).await;
        let device = paired(&world.controller, 14, |_| {});
        let connection = super::RemoteConnection::for_test(&world.controller, device);
        let request = glance_request(1, &[world.session_id]);
        a_plain_read_first(&world).await;
        let ended = tokio::time::timeout(
            TEN_SECONDS,
            glance_within(&connection, &request, bounds(NEVER, SHORT)),
        )
        .await;
        assert!(ended.is_ok(), "the batch's bound ended a stalled worker");
        let stalled = ended.expect("the glance ended");
        assert_eq!(
            told(&stalled)
                .expect("answered")
                .iter()
                .map(|entry| entry.state)
                .collect::<Vec<_>>(),
            vec![GlanceState::NotAvailable]
        );
        // The worker's answer comes now, after the glance was told. It is waited for within a bound.
        tokio::time::timeout(TEN_SECONDS, late.notified())
            .await
            .expect("the worker gave its late answer");
        assert_eq!(reads(&seen).len(), 1, "the worker was asked once");
        // The directory is held by a task that lets it go by itself after [`LATE`], not when the
        // call ends: the lookup inside the batch waits, and the batch's bound ends it first.
        let (holding, held) = tokio::sync::oneshot::channel();
        let holder = tokio::spawn({
            let controller = Arc::clone(&world.controller);
            async move {
                let directory = controller.directory.lock().await;
                let _ = holding.send(());
                tokio::time::sleep(LATE).await;
                drop(directory);
            }
        });
        tokio::time::timeout(TEN_SECONDS, held)
            .await
            .expect("the directory was held in time")
            .expect("the holder took the directory");
        let ended = tokio::time::timeout(
            TEN_SECONDS,
            glance_within(&connection, &request, bounds(NEVER, SHORT)),
        )
        .await;
        assert!(ended.is_ok(), "the batch's bound ended a stalled lookup");
        let lookup = ended.expect("the glance ended");
        assert_eq!(
            told(&lookup)
                .expect("answered")
                .iter()
                .map(|entry| entry.state)
                .collect::<Vec<_>>(),
            vec![GlanceState::NotAvailable]
        );
        // The directory is let go, and the glance that was ended has nothing left to do with it.
        tokio::time::timeout(TEN_SECONDS, holder)
            .await
            .expect("the directory was let go in time")
            .expect("the holder ended");
        assert_eq!(
            reads(&seen).len(),
            1,
            "the glance whose lookup was ended sent the worker nothing"
        );
        world.serving.abort();
    })
    .await
    .expect("the case ends in time");
}

/// A worker whose level cannot read a glance is sent nothing and is told as not available, and the
/// worker of this level beside it in the same call is asked.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_worker_whose_level_cannot_read_a_glance_is_sent_nothing() {
    tokio::time::timeout(CASE_DEADLINE, async {
        let (world, seen) = world(Mode::Working).await;
        let (older, older_seen, older_serving) =
            another_worker(&world, Mode::Working, Level::retained(&RETAINED[0])).await;
        let device = paired(&world.controller, 16, |_| {});
        let connection = super::RemoteConnection::for_test(&world.controller, device);
        let request = glance_request(1, &[world.session_id, older]);
        let answer = glance_within(&connection, &request, bounds(LONG, LONG)).await;
        let states: Vec<_> = told(&answer)
            .expect("answered")
            .iter()
            .map(|entry| entry.state)
            .collect();
        assert_eq!(
            states,
            vec![GlanceState::Working, GlanceState::NotAvailable]
        );
        assert_eq!(reads(&seen).len(), 1, "the worker of this level was asked");
        assert_eq!(
            reads(&older_seen).len(),
            0,
            "the older worker was sent nothing"
        );
        older_serving.abort();
        world.serving.abort();
    })
    .await
    .expect("the case ends in time");
}

/// Opens `connection` for `session_id` under `grant_id` (the pairing grant where it is none), or
/// for the host where no session is named.
async fn open(
    connection: &super::RemoteConnection,
    session_id: Option<SessionId>,
    grant_id: Option<kr_protocol::ids::GrantId>,
) {
    let request = Request {
        request_id: RequestId::new(90),
        method: Method::SessionOpen.into(),
        method_version: MethodVersion::V1,
        params: ParamsValue::from_typed(&kr_protocol::session::SessionOpenParams {
            session_id: Nullable(session_id),
            grant_id: Nullable(grant_id),
        })
        .expect("encodes"),
    };
    let answer = connection.read(&request).await;
    assert!(
        matches!(
            &answer,
            ControlFrame::Response(Response {
                outcome: Outcome::Ok(_),
                ..
            })
        ),
        "the connection is opened: {answer:?}"
    );
}

/// A connection scoped to one session is told of that session alone, and no other session's worker
/// is asked; a connection scoped to the host is served the glance, which reaches workers over the
/// daemon's own link and ties the connection to no session.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_connection_scoped_to_a_session_or_to_the_host_is_served_as_its_scope_says() {
    tokio::time::timeout(CASE_DEADLINE, async {
        let (world, seen) = world(Mode::Working).await;
        let (other, other_seen, other_serving) =
            another_worker(&world, Mode::Working, Level::this()).await;
        let controller = &world.controller;
        let scoped = super::RemoteConnection::for_test(controller, paired(controller, 17, |_| {}));
        open(&scoped, Some(world.session_id), None).await;
        let answer = glance_within(
            &scoped,
            &glance_request(2, &[other, world.session_id]),
            bounds(LONG, LONG),
        )
        .await;
        let entries = told(&answer).expect("answered");
        assert_eq!(
            entries
                .iter()
                .map(|entry| entry.session_id)
                .collect::<Vec<_>>(),
            vec![world.session_id],
            "the session the connection serves, and no other"
        );
        assert_eq!(reads(&seen).len(), 1);
        assert_eq!(
            reads(&other_seen).len(),
            0,
            "another session's worker was never asked"
        );

        let hosted = super::RemoteConnection::for_test(controller, paired(controller, 18, |_| {}));
        open(&hosted, None, None).await;
        let answer = glance_within(&hosted, &glance_request(3, &[other]), bounds(LONG, LONG)).await;
        assert_eq!(told(&answer).expect("answered").len(), 1);
        assert_eq!(
            reads(&other_seen).len(),
            1,
            "a host-scoped connection reaches the worker"
        );
        other_serving.abort();
        world.serving.abort();
    })
    .await
    .expect("the case ends in time");
}

/// The members of the answer on the wire, read from the raw value and not through the type that
/// would ignore one added: an entry holds exactly its session, its state and its two times, and a
/// time that the state does not carry is null, never left out.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_raw_members_of_an_entry_are_exactly_its_own_for_each_state() {
    use kr_cbor::CanonicalValue;

    for (mode, state, age_null, stands_null) in [
        (Mode::Says(GlanceState::Working), "working", false, false),
        (Mode::Says(GlanceState::NeedsYou), "needs_you", false, false),
        (Mode::Says(GlanceState::Done), "done", false, true),
        (Mode::Says(GlanceState::Nothing), "none", true, true),
        (Mode::Stalled, "not_available", true, true),
    ] {
        tokio::time::timeout(CASE_DEADLINE, async {
            let (world, _seen) = world(mode).await;
            let device = paired(&world.controller, 19, |_| {});
            let connection = super::RemoteConnection::for_test(&world.controller, device);
            let request = glance_request(1, &[world.session_id]);
            // Only a worker that never answers is held to the short bound.
            let worker = if matches!(mode, Mode::Stalled) {
                SHORT
            } else {
                LONG
            };
            let answer = glance_within(&connection, &request, bounds(worker, LONG)).await;
            let ControlFrame::Response(Response {
                outcome: Outcome::Ok(value),
                ..
            }) = &answer
            else {
                panic!("the read was not answered: {answer:?}");
            };
            let CanonicalValue::Map(top) = value.as_value() else {
                panic!("the result is a map");
            };
            let Some(CanonicalValue::Array(sessions)) = top.get("sessions") else {
                panic!("the result holds a list of sessions");
            };
            assert_eq!(top.len(), 1, "the result holds that list and nothing else");
            let [CanonicalValue::Map(entry)] = sessions.as_slice() else {
                panic!("one entry, a map");
            };
            let mut members: Vec<&str> = entry
                .entries()
                .iter()
                .map(|(name, _)| name.as_str())
                .collect();
            members.sort_unstable();
            // In byte order, as `sort_unstable` leaves them.
            assert_eq!(members, ["age_ms", "session_id", "stands_for_ms", "state"]);
            assert_eq!(
                entry.get("state"),
                Some(&CanonicalValue::Text(state.to_owned()))
            );
            let is_null = |name| matches!(entry.get(name), Some(CanonicalValue::Null));
            assert_eq!(is_null("age_ms"), age_null, "{state}");
            assert_eq!(is_null("stands_for_ms"), stands_null, "{state}");
            world.serving.abort();
        })
        .await
        .expect("the case ends in time");
    }
}

/// The answer is written under the decision the call was made under: where the authority feed
/// refuses while the write waits, nothing of the answer goes, and a device that holds its
/// registration to the end is written the answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_answer_is_written_under_its_decision_and_the_feeds_refusal_stops_it() {
    for refuses in [false, true] {
        tokio::time::timeout(CASE_DEADLINE, async {
            let (world, _seen) = world(Mode::Working).await;
            let controller = &world.controller;
            let device = paired(controller, 15, |_| {});
            let recording = Arc::new(Recording::default());
            let connection = super::RemoteConnection::for_test_writing_to(
                controller,
                device,
                Box::new(Arc::clone(&recording)),
            );
            let answered = connection
                .answer_now(ControlFrame::Request(glance_request(
                    1,
                    &[world.session_id],
                )))
                .await
                .expect("the read is answered");
            assert!(
                answered.asked.is_some(),
                "the answer keeps the decision of the call"
            );
            let (arrived, go) = controller.pause_after_the_feed_is_read();
            let writing = tokio::spawn(async move {
                connection.write_answer(connection.output(), answered).await
            });
            tokio::task::spawn_blocking(move || arrived.recv_timeout(CASE_DEADLINE))
                .await
                .expect("the wait ends")
                .expect("the writer reaches the place it is stopped at");
            if refuses {
                controller.raise_the_unverified_withdrawal_refusal().await;
            }
            go.send(()).expect("the writer goes on");
            tokio::time::timeout(CASE_DEADLINE, writing)
                .await
                .expect("the write ends within the wait")
                .expect("the write ends");
            let frames = recording.frames();
            assert_eq!(frames.len(), 1, "one frame is written");
            assert_eq!(
                told(&frames[0]).is_ok(),
                !refuses,
                "the answer goes unless the feed refused: {frames:?}"
            );
            world.serving.abort();
        })
        .await
        .expect("the case ends in time");
    }
}

/// A call that the decision refuses before the batch is refused whole, as that decision refuses it:
/// no worker is asked, and the answer holds no entry. The control is a device whose grant carries
/// `session.view`, which the same worker answers. The call is awaited to its end, so a worker the
/// host would have asked has been asked, and has been noted, by the time it returns.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_call_the_decision_refuses_before_the_batch_is_refused_whole_and_no_worker_is_asked() {
    use kr_protocol::rights::ActionRight;

    tokio::time::timeout(CASE_DEADLINE, async {
        let (world, seen) = world(Mode::Working).await;
        let controller = &world.controller;
        let request = glance_request(1, &[world.session_id]);

        let viewing = super::RemoteConnection::for_test(controller, paired(controller, 20, |_| {}));
        let control = glance_within(&viewing, &request, bounds(LONG, LONG)).await;
        assert_eq!(
            told(&control)
                .expect("a grant that sees sessions is answered")
                .len(),
            1
        );
        assert_eq!(reads(&seen).len(), 1, "the control's worker was asked");

        let renaming = super::RemoteConnection::for_test(
            controller,
            paired(controller, 21, |grant| {
                grant.actions = [ActionRight::SessionRename].into_iter().collect();
            }),
        );
        let refused = glance_within(&renaming, &request, bounds(LONG, LONG)).await;
        assert_eq!(
            told(&refused),
            Err(ErrorCode::PermissionDenied),
            "the whole call is refused, with no entry: {refused:?}"
        );
        assert_eq!(
            reads(&seen).len(),
            1,
            "the refused call asked no worker beyond the control's"
        );
        world.serving.abort();
    })
    .await
    .expect("the case ends in time");
}

/// A call that the decision holds before the batch and refuses after it is refused whole: what the
/// worker said is not in the answer. The grant's own end comes while the worker answers. The
/// control is the same call before the end comes, which is answered with the worker's entry.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_call_the_decision_refuses_after_the_batch_is_refused_whole_and_the_workers_word_is_dropped()
 {
    use std::sync::atomic::{AtomicBool, Ordering};

    tokio::time::timeout(CASE_DEADLINE, async {
        let (_continuous, wall, clocks) = crate::service::net::tests::manual_clocks();
        let (world, _seen) = world_on(clocks, Mode::Stalled).await;
        let controller = &world.controller;
        let expires_at_ms = wall.load(Ordering::SeqCst) + 10 * 60 * 1000;
        let ending = Arc::new(AtomicBool::new(false));
        let step: Step = {
            let (ending, wall) = (Arc::clone(&ending), Arc::clone(&wall));
            a_step(move || {
                let (ending, wall) = (Arc::clone(&ending), Arc::clone(&wall));
                async move {
                    if ending.load(Ordering::SeqCst) {
                        wall.store(expires_at_ms + 1_000, Ordering::SeqCst);
                    }
                }
            })
        };
        let other = SessionId::new(kr_ipc::new_uuid());
        let (other, other_seen, other_serving) =
            another_worker_stepping(&world, other, 2, Mode::Working, Level::this(), Some(step))
                .await;
        let device = paired(controller, 22, |grant| {
            grant.expiry = kr_protocol::grant::GrantExpiry::At {
                expires_at_ms: kr_protocol::scalars::TimestampMs::new(expires_at_ms),
            };
        });
        let connection = super::RemoteConnection::for_test(controller, device);

        let control = glance_within(
            &connection,
            &glance_request(1, &[other]),
            bounds(LONG, LONG),
        )
        .await;
        assert_eq!(
            told(&control)
                .expect("the grant stands, and the call is answered")
                .len(),
            1
        );
        assert_eq!(
            reads(&other_seen).len(),
            1,
            "the control's worker was asked"
        );

        ending.store(true, Ordering::SeqCst);
        let refused = glance_within(
            &connection,
            &glance_request(2, &[other]),
            bounds(LONG, LONG),
        )
        .await;
        assert_eq!(
            reads(&other_seen).len(),
            2,
            "the worker was asked, and its answer came before the grant ended"
        );
        assert_eq!(
            told(&refused),
            Err(ErrorCode::PermissionDenied),
            "the whole call is refused, and nothing the worker said is in it: {refused:?}"
        );
        other_serving.abort();
        world.serving.abort();
    })
    .await
    .expect("the case ends in time");
}

/// A paired device whose registration is withdrawn while its worker answers is refused the whole
/// call, and nothing the worker said is in the answer: the decision after the batch does not read a
/// pairing grant's registration, so only the check made when the answer is made finds it. The
/// control is the same call before the withdrawal, which is answered with the worker's entry.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_paired_devices_registration_withdrawn_while_its_worker_answers_refuses_the_whole_call() {
    use std::sync::atomic::{AtomicBool, Ordering};

    tokio::time::timeout(CASE_DEADLINE, async {
        let (world, _seen) = world(Mode::Stalled).await;
        let controller = &world.controller;
        let device = paired(controller, 24, |_| {});
        let connection = super::RemoteConnection::for_test(controller, device);
        let connection_id = connection.connection_id;
        let withdrawing = Arc::new(AtomicBool::new(false));
        let step: Step = {
            let (withdrawing, controller) = (Arc::clone(&withdrawing), Arc::clone(controller));
            a_step(move || {
                let (withdrawing, controller) = (Arc::clone(&withdrawing), Arc::clone(&controller));
                async move {
                    if withdrawing.load(Ordering::SeqCst) {
                        let _ = controller.admitted_write().remove(&connection_id);
                    }
                }
            })
        };
        let other = SessionId::new(kr_ipc::new_uuid());
        let (other, other_seen, other_serving) =
            another_worker_stepping(&world, other, 2, Mode::Working, Level::this(), Some(step))
                .await;

        let control = glance_within(
            &connection,
            &glance_request(1, &[other]),
            bounds(LONG, LONG),
        )
        .await;
        assert_eq!(
            told(&control)
                .expect("the registration stands, and the call is answered")
                .len(),
            1
        );
        assert_eq!(
            reads(&other_seen).len(),
            1,
            "the control's worker was asked"
        );

        withdrawing.store(true, Ordering::SeqCst);
        let refused = glance_within(
            &connection,
            &glance_request(2, &[other]),
            bounds(LONG, LONG),
        )
        .await;
        assert_eq!(
            reads(&other_seen).len(),
            2,
            "the worker was asked, and the registration was withdrawn before it answered"
        );
        assert_refused_naming_none(
            &refused,
            ErrorCode::PermissionDenied,
            "the authority this connection was admitted under has been withdrawn; open a new \
             connection",
            &[other],
        );
        other_serving.abort();
        world.serving.abort();
    })
    .await
    .expect("the case ends in time");
}

/// The moment [`a_share_of`] records its share as redeemed. The grant store reads a share that has
/// no history cursor as reaching from this moment, so the scope the host holds for it is the one it
/// was issued with and this moment as its lower bound.
const SHARE_ACTIVATED_AT_MS: u64 = 2;

/// A share of `session_id` issued to `device` for viewing, active, ending at `expiry`, with a
/// history scope that the pairing grant's is not, so that a read that carries the one can be told
/// from a read that carries the other.
fn a_share_of(
    controller: &crate::service::Controller,
    device: &crate::service::net::devices::DeviceRecord,
    session_id: SessionId,
    expiry: kr_protocol::grant::GrantExpiry,
) -> kr_protocol::grant::Grant {
    let (mut grant, _) =
        crate::service::net::tests::granted(expiry, controller.policy().authority_revision());
    grant.issuer_device_id = controller.sharing().host_device_id();
    grant.recipient_device_id = device.device_id;
    grant.session_selector = kr_protocol::grant::SessionSelector::These {
        session_ids: [session_id].into_iter().collect(),
    };
    grant.actions = [kr_protocol::rights::ActionRight::SessionView]
        .into_iter()
        .collect();
    grant.history.include_live_screen = true;
    controller
        .sharing()
        .grants()
        .issue(
            &crate::grants::GrantRecord {
                grant: grant.clone(),
                session_id: Some(session_id),
                issued_at_ms: 1,
                activated_at_ms: Some(SHARE_ACTIVATED_AT_MS),
                revoked_at_ms: None,
                revoked_by_parent: None,
            },
            || Ok(()),
        )
        .expect("the share is written");
    grant
}

/// A device whose pairing grant admits no session and which holds one active share of a session,
/// with the worker of that session and the worker of another session in the daemon.
struct Guest {
    world: Silent,
    device: crate::service::net::devices::DeviceRecord,
    share: kr_protocol::grant::Grant,
    shared: SessionId,
    shared_seen: Seen,
    other: SessionId,
    other_seen: Seen,
    servings: [tokio::task::JoinHandle<()>; 2],
}

impl Guest {
    /// Ends every task the guest's workers and the daemon's worker run.
    fn end(self) {
        for serving in &self.servings {
            serving.abort();
        }
        self.world.serving.abort();
    }
}

/// Makes a [`Guest`] in `world`, the share ending at `expiry`. `during` is given the daemon and the
/// share's identity, and may return what the shared session's worker does while it answers.
async fn a_guest(
    world: Silent,
    expiry: kr_protocol::grant::GrantExpiry,
    during: impl FnOnce(&Arc<crate::service::Controller>, kr_protocol::ids::GrantId) -> Option<Step>,
) -> Guest {
    let controller = &world.controller;
    let shared = fake::open_session(controller).await;
    let device = paired(controller, 23, |grant| {
        grant.session_selector = kr_protocol::grant::SessionSelector::None;
    });
    let share = a_share_of(controller, &device, shared, expiry);
    let step = during(controller, share.grant_id);
    let (shared, shared_seen, shared_serving) =
        another_worker_stepping(&world, shared, 2, Mode::Working, Level::this(), step).await;
    let other = SessionId::new(kr_ipc::new_uuid());
    let (other, other_seen, other_serving) =
        another_worker_stepping(&world, other, 3, Mode::Working, Level::this(), None).await;
    Guest {
        world,
        device,
        share,
        shared,
        shared_seen,
        other,
        other_seen,
        servings: [shared_serving, other_serving],
    }
}

/// A guest on the connection opened for its share's session is told of that session alone, and the
/// worker is asked as the share: its identity and its history scope, not the pairing grant's. The
/// worker of the other session named in the same call is asked nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_guest_on_its_shares_connection_is_told_of_the_shared_session_alone_and_as_the_share() {
    tokio::time::timeout(CASE_DEADLINE, async {
        let (world, _seen) = world(Mode::Stalled).await;
        let guest = a_guest(world, kr_protocol::grant::GrantExpiry::Never, |_, _| None).await;
        let connection =
            super::RemoteConnection::for_test(&guest.world.controller, guest.device.clone());
        open(&connection, Some(guest.shared), Some(guest.share.grant_id)).await;
        let answer = glance_within(
            &connection,
            &glance_request(2, &[guest.other, guest.shared]),
            bounds(LONG, LONG),
        )
        .await;
        assert_eq!(
            told(&answer).map(|entries| entries
                .iter()
                .map(|entry| entry.session_id)
                .collect::<Vec<_>>()),
            Ok(vec![guest.shared]),
            "the shared session, and no other: {answer:?}"
        );
        let sent = reads(&guest.shared_seen);
        assert_eq!(sent.len(), 1, "the shared session's worker was asked once");
        assert_eq!(
            sent[0].actor.grant_id,
            Nullable::some(guest.share.grant_id),
            "as the share"
        );
        assert_eq!(
            sent[0].actor.device_id,
            Nullable::some(guest.device.device_id)
        );
        let share_as_held = guest
            .share
            .history
            .clone()
            .from_start(SHARE_ACTIVATED_AT_MS);
        assert_ne!(
            share_as_held, guest.device.grant.history,
            "the two histories differ, so that the next assertion tells them apart"
        );
        assert_eq!(
            sent[0].history.as_ref(),
            Some(&share_as_held),
            "under the share's history scope, as the host holds it for a redeemed share"
        );
        assert_eq!(
            reads(&guest.other_seen).len(),
            0,
            "the other session's worker was never asked"
        );
        guest.end();
    })
    .await
    .expect("the case ends in time");
}

/// The same guest on a connection opened for the host is told of no session, and no worker is read:
/// its pairing grant admits none, and a share is not chosen on its behalf.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_guest_on_a_host_connection_is_told_of_no_session_and_no_worker_is_read() {
    tokio::time::timeout(CASE_DEADLINE, async {
        let (world, _seen) = world(Mode::Stalled).await;
        let guest = a_guest(world, kr_protocol::grant::GrantExpiry::Never, |_, _| None).await;
        let connection =
            super::RemoteConnection::for_test(&guest.world.controller, guest.device.clone());
        open(&connection, None, None).await;
        let answer = glance_within(
            &connection,
            &glance_request(2, &[guest.shared, guest.other]),
            bounds(LONG, LONG),
        )
        .await;
        assert_eq!(
            told(&answer),
            Ok(Vec::new()),
            "no entry for a session only a share admits: {answer:?}"
        );
        assert_eq!(reads(&guest.shared_seen).len(), 0);
        assert_eq!(reads(&guest.other_seen).len(), 0);
        guest.end();
    })
    .await
    .expect("the case ends in time");
}

/// How a guest's share ends while the worker of its session answers.
#[derive(Clone, Copy)]
enum ShareEnds {
    Revoked,
    Expires,
}

/// A guest on its share's connection makes a call that is answered, and then a second call during
/// whose read the share ends as `ends` says. Returns the guest and the second call's answer.
async fn a_guest_whose_share_ends_while_the_worker_answers(
    ends: ShareEnds,
) -> (Guest, ControlFrame) {
    use std::sync::atomic::{AtomicBool, Ordering};

    let (continuous, wall, clocks) = crate::service::net::tests::manual_clocks();
    let (world, _seen) = world_on(clocks, Mode::Stalled).await;
    let expires_at_ms = wall.load(Ordering::SeqCst) + 10 * 60 * 1000;
    let ending = Arc::new(AtomicBool::new(false));
    let guest = a_guest(
        world,
        kr_protocol::grant::GrantExpiry::At {
            expires_at_ms: kr_protocol::scalars::TimestampMs::new(expires_at_ms),
        },
        {
            let ending = Arc::clone(&ending);
            move |controller, share_id| {
                let controller = Arc::clone(controller);
                Some(a_step(move || {
                    let (ending, wall, continuous, controller) = (
                        Arc::clone(&ending),
                        Arc::clone(&wall),
                        continuous.clone(),
                        Arc::clone(&controller),
                    );
                    async move {
                        if !ending.load(Ordering::SeqCst) {
                            return;
                        }
                        match ends {
                            ShareEnds::Revoked => {
                                controller
                                    .revoke_grant(
                                        share_id,
                                        crate::service::Audience::Host,
                                        None,
                                        None,
                                    )
                                    .await
                                    .expect("the share is revoked");
                            }
                            ShareEnds::Expires => {
                                wall.store(expires_at_ms + 1_000, Ordering::SeqCst);
                                continuous.advance(Duration::from_secs(11 * 60));
                            }
                        }
                    }
                }))
            }
        },
    )
    .await;
    let connection =
        super::RemoteConnection::for_test(&guest.world.controller, guest.device.clone());
    open(&connection, Some(guest.shared), Some(guest.share.grant_id)).await;
    let control = glance_within(
        &connection,
        &glance_request(2, &[guest.shared]),
        bounds(LONG, LONG),
    )
    .await;
    assert_eq!(
        told(&control)
            .expect("the share stands, and the call is answered")
            .len(),
        1
    );
    assert_eq!(
        reads(&guest.shared_seen).len(),
        1,
        "the control's worker was asked"
    );
    ending.store(true, Ordering::SeqCst);
    let refused = glance_within(
        &connection,
        &glance_request(3, &[guest.shared, guest.other]),
        bounds(LONG, LONG),
    )
    .await;
    (guest, refused)
}

/// A share that is revoked while the worker of its session answers refuses the whole call.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_share_revoked_while_its_worker_answers_refuses_the_whole_call() {
    tokio::time::timeout(CASE_DEADLINE, async {
        let (guest, refused) =
            a_guest_whose_share_ends_while_the_worker_answers(ShareEnds::Revoked).await;
        assert_eq!(
            reads(&guest.shared_seen).len(),
            2,
            "the worker was asked, and the share was revoked before it answered"
        );
        assert_eq!(
            reads(&guest.other_seen).len(),
            0,
            "the other session's worker was never asked"
        );
        assert_refused_naming_none(
            &refused,
            ErrorCode::PermissionDenied,
            "the authority this connection was admitted under has been withdrawn; open a new \
             connection",
            &[guest.shared, guest.other],
        );
        guest.end();
    })
    .await
    .expect("the case ends in time");
}

/// A share that runs out while the worker of its session answers refuses the whole call. Nothing
/// but the decision after the batch can find it: the registration stands, and the pairing grant
/// has no end.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_share_that_runs_out_while_its_worker_answers_refuses_the_whole_call() {
    tokio::time::timeout(CASE_DEADLINE, async {
        let (guest, refused) =
            a_guest_whose_share_ends_while_the_worker_answers(ShareEnds::Expires).await;
        assert_eq!(
            reads(&guest.shared_seen).len(),
            2,
            "the worker was asked, and the share ran out before it answered"
        );
        assert_eq!(
            reads(&guest.other_seen).len(),
            0,
            "the other session's worker was never asked"
        );
        assert_eq!(
            told(&refused),
            Err(ErrorCode::PermissionDenied),
            "the whole call is refused, and nothing the worker said is in it: {refused:?}"
        );
        assert_refused_naming_none(
            &refused,
            ErrorCode::PermissionDenied,
            "this grant has expired",
            &[guest.shared, guest.other],
        );
        guest.end();
    })
    .await
    .expect("the case ends in time");
}
