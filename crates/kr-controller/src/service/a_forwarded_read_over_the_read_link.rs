//! A read the host admitted for a caller, passed to a worker over this daemon's read link.
//!
//! The read goes as a forwarded read: the worker is sent the caller's actor, the instant the
//! caller's authority runs out and the history scope of the grant, and answers as that caller. The
//! link is taken out of its slot for the exchange and goes back only when an answer was read to its
//! end, so an answer that comes late can never be taken for the answer to the next read.
//!
//! The worker here is a stand-in on a real endpoint. It does with each forwarded read what the
//! test has told it to do: answers it, refuses it, never answers it, answers it only when a gate
//! opens, or ends the connection. Every answer carries the number of the read it answers, so a
//! test knows whose answer it holds. Each case has a deadline of its own on the real clock, and
//! every task the worker starts ends with the worker.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use kr_ipc::endpoint::{Connection, Listener};
use kr_ipc::framed::split;
use kr_ipc::peer::PeerIdentity;
use kr_ipc::verify::WorkerIdentity;
use kr_protocol::envelope::{ControlFrame, Outcome, ParamsValue, Response};
use kr_protocol::error::{ErrorCode, ProtocolError};
use kr_protocol::frame::StreamKind;
use kr_protocol::glance::SessionGlanceParams;
use kr_protocol::grant::HistoryScope;
use kr_protocol::ids::{ConnectionId, RequestId, SessionId};
use kr_protocol::local::ForwardedRequest;
use kr_protocol::method::Method;
use kr_protocol::scalars::{CanonicalSet, Nullable, TimestampMs, U64};
use kr_protocol::session::SessionReadResult;
use tokio::sync::{Notify, oneshot};

use super::a_close_a_worker_never_answers::{self as world, Silent};
use super::workers::{FORWARDED_READS, ForwardedCall};
use crate::error::{ControllerError, Result};

/// How long a case may run in all, on the real clock. Nothing is decided by it: a case that does
/// not end by itself is the one thing that runs it out.
const CASE_DEADLINE: Duration = Duration::from_secs(60);

/// The patience a read is given where a case waits for it to run out: the time-out is the read's
/// own, and this is the bound injected for it.
const SHORT_PATIENCE: Duration = Duration::from_millis(100);

/// The patience of a read that is expected to be answered. It decides nothing: only a read that
/// never ends runs it out.
const LONG_PATIENCE: Duration = Duration::from_secs(30);

/// The patience of a read that a worker holds back until the read does what the case expects of
/// it: a read that does not is ended by this, which is far under a case's own deadline.
#[cfg(unix)]
const HELD_PATIENCE: Duration = Duration::from_secs(5);

/// How many forwarded reads the worker keeps: a case that sends more has a fault of its own.
const KEPT_READS: usize = 16;

/// What the worker does with a forwarded read, in the order the reads arrive on any connection.
enum Behaviour {
    /// Answers it with its own number.
    Answer,
    /// Refuses it.
    Refuse,
    /// Answers it, and then ends the connection.
    AnswerThenEnd,
    /// Ends the connection without an answer.
    End,
    /// Answers it when the gate opens, or when its end is dropped.
    AnswerWhen(oneshot::Receiver<()>),
    /// Refuses it as the refusal of a link that no longer holds the worker's authority.
    Fence,
    /// Answers another request than the one it was sent.
    AnswerOther,
    /// Writes a frame that is no message of the protocol.
    Garbage,
    /// Ends what it sends, so that the peer finds the link ended, and keeps reading until the peer
    /// ends the link too.
    #[cfg(unix)]
    HalfClose,
}

/// What the worker has been sent and has done.
struct Script {
    behaviours: Mutex<VecDeque<Behaviour>>,
    /// The forwarded reads, with the number of the connection each came over, in arrival order.
    heard: Mutex<Vec<(usize, ForwardedRequest)>>,
    connections: AtomicUsize,
    /// How many connections the worker ended itself.
    ended: AtomicUsize,
    /// How many answers it wrote after a gate opened, whether or not anything could read them.
    gated_answers: AtomicUsize,
    /// How many reads of a session, not forwarded, the worker was sent.
    plain: AtomicUsize,
    /// Whether the worker takes a connection only when the one before it has ended.
    one_at_a_time: bool,
    /// What the worker saw of its connections, in the order it saw it: `accepted 1`, `ended 1`.
    /// Only a worker that takes one connection at a time records the end of one.
    sightings: Mutex<Vec<String>>,
    /// Told whenever one of the above changes.
    changed: Notify,
}

impl Script {
    fn new(behaviours: Vec<Behaviour>) -> Arc<Self> {
        Self::made(behaviours, false)
    }

    /// A worker that takes a connection only when the one before it has ended.
    #[cfg(unix)]
    fn one_at_a_time(behaviours: Vec<Behaviour>) -> Arc<Self> {
        Self::made(behaviours, true)
    }

    fn made(behaviours: Vec<Behaviour>, one_at_a_time: bool) -> Arc<Self> {
        Arc::new(Self {
            behaviours: Mutex::new(behaviours.into()),
            heard: Mutex::new(Vec::new()),
            connections: AtomicUsize::new(0),
            ended: AtomicUsize::new(0),
            gated_answers: AtomicUsize::new(0),
            plain: AtomicUsize::new(0),
            one_at_a_time,
            sightings: Mutex::new(Vec::new()),
            changed: Notify::new(),
        })
    }

    fn sight(&self, what: String) {
        self.sightings
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(what);
        self.changed.notify_waiters();
    }

    #[cfg(unix)]
    fn sightings(&self) -> Vec<String> {
        self.sightings
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn reads(&self) -> Vec<(usize, ForwardedRequest)> {
        self.heard
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn connections(&self) -> usize {
        self.connections.load(Ordering::SeqCst)
    }

    /// How many reads of a session that were not forwarded the worker was sent.
    fn session_reads(&self) -> usize {
        self.plain.load(Ordering::SeqCst)
    }

    /// Notes a read and takes the behaviour it is to meet: a forwarded read, or `None` for a read
    /// of a session that is not forwarded. A worker with none left answers.
    fn arrive(&self, connection: usize, read: Option<&ForwardedRequest>) -> (usize, Behaviour) {
        let arrival = {
            let mut heard = self.heard.lock().unwrap_or_else(PoisonError::into_inner);
            match read {
                Some(read) if heard.len() < KEPT_READS => heard.push((connection, read.clone())),
                Some(_) => {}
                None => {
                    self.plain.fetch_add(1, Ordering::SeqCst);
                }
            }
            heard.len() + self.plain.load(Ordering::SeqCst)
        };
        let behaviour = self
            .behaviours
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop_front()
            .unwrap_or(Behaviour::Answer);
        self.changed.notify_waiters();
        (arrival, behaviour)
    }

    /// Waits until `done` holds, and fails the case after [`CASE_DEADLINE`].
    async fn until(&self, what: &str, done: impl Fn(&Self) -> bool) {
        let waiting = async {
            loop {
                let changed = self.changed.notified();
                if done(self) {
                    return;
                }
                changed.await;
            }
        };
        tokio::time::timeout(CASE_DEADLINE, waiting)
            .await
            .unwrap_or_else(|_| panic!("{what} did not happen"));
    }
}

/// What the worker answers a read with: a live session whose working folder names the read.
fn answer_of(session_id: SessionId, arrival: usize) -> ParamsValue {
    let mut read = world::read_result(session_id);
    read.session.cwd = format!("read {arrival}");
    ParamsValue::from_typed(&read).expect("encodes")
}

/// An endpoint that proves itself as a worker and does with each forwarded read what `script`
/// says. Every connection it accepts is a task of its own, which ends when the endpoint's task
/// does.
fn scripted(
    script: Arc<Script>,
) -> impl FnOnce(Listener, Arc<WorkerIdentity>, String) -> tokio::task::JoinHandle<()> {
    move |listener, identity, endpoint_text| {
        tokio::spawn(async move {
            let mut connections = tokio::task::JoinSet::new();
            loop {
                let Ok((connection, peer)) = listener.accept().await else {
                    return;
                };
                let number = script.connections.fetch_add(1, Ordering::SeqCst) + 1;
                script.sight(format!("accepted {number}"));
                connections.spawn(serve(
                    connection,
                    peer,
                    Arc::clone(&identity),
                    endpoint_text.clone(),
                    number,
                    Arc::clone(&script),
                ));
                if script.one_at_a_time {
                    // The next connection is taken only when this one has ended.
                    let _ = connections.join_next().await;
                    script.sight(format!("ended {number}"));
                }
            }
        })
    }
}

async fn serve(
    connection: Connection,
    peer: PeerIdentity,
    identity: Arc<WorkerIdentity>,
    endpoint_text: String,
    number: usize,
    script: Arc<Script>,
) {
    let (mut reader, mut writer) = split(connection, StreamKind::Control);
    let connection_id = ConnectionId::new(kr_ipc::new_uuid());
    while let Ok(frame) = reader.read_message::<ControlFrame>().await {
        if let Some(answers) = world::handshake(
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
        let (arrival, behaviour, request_id) = match &frame {
            ControlFrame::ForwardedRead(read) => {
                let read: &ForwardedRequest = read;
                let (arrival, behaviour) = script.arrive(number, Some(read));
                (arrival, behaviour, read.request.request_id)
            }
            ControlFrame::Request(request) if request.method == Method::SessionRead.into() => {
                let (arrival, behaviour) = script.arrive(number, None);
                (arrival, behaviour, request.request_id)
            }
            _ => continue,
        };
        let answering = |outcome| {
            ControlFrame::Response(Response {
                request_id,
                outcome,
            })
        };
        let session_id = identity.session_id();
        let written = match behaviour {
            Behaviour::End => {
                script.ended.fetch_add(1, Ordering::SeqCst);
                script.changed.notify_waiters();
                return;
            }
            Behaviour::Answer => {
                let answer = answering(Outcome::Ok(answer_of(session_id, arrival)));
                writer.write_message(&answer).await
            }
            Behaviour::Refuse => {
                let refusal = answering(Outcome::Error(ProtocolError::new(
                    ErrorCode::PermissionDenied,
                    "refused by the worker",
                )));
                writer.write_message(&refusal).await
            }
            Behaviour::Fence => {
                let refusal = answering(Outcome::Error(
                    ProtocolError::new(ErrorCode::PermissionDenied, "the link is fenced")
                        .for_a_fenced_link(),
                ));
                writer.write_message(&refusal).await
            }
            Behaviour::AnswerOther => {
                let other = ControlFrame::Response(Response {
                    request_id: RequestId::new(999_999),
                    outcome: Outcome::Ok(answer_of(session_id, arrival)),
                });
                writer.write_message(&other).await
            }
            Behaviour::Garbage => {
                writer
                    .write_message("a frame that is no message of this protocol")
                    .await
            }
            Behaviour::AnswerThenEnd => {
                let answer = answering(Outcome::Ok(answer_of(session_id, arrival)));
                let _ = writer.write_message(&answer).await;
                script.ended.fetch_add(1, Ordering::SeqCst);
                script.changed.notify_waiters();
                return;
            }
            #[cfg(unix)]
            Behaviour::HalfClose => {
                // The read is heard and not answered. What the worker sends ends, and its own end of
                // the link stays open until the peer's end of it is gone.
                let _ = writer.shut_down(std::net::Shutdown::Write);
                while reader.read_message::<ControlFrame>().await.is_ok() {}
                return;
            }
            Behaviour::AnswerWhen(gate) => {
                let _ = gate.await;
                let answer = answering(Outcome::Ok(answer_of(session_id, arrival)));
                let written = writer.write_message(&answer).await;
                script.gated_answers.fetch_add(1, Ordering::SeqCst);
                script.changed.notify_waiters();
                written
            }
        };
        if written.is_err() {
            return;
        }
    }
}

/// A daemon with one worker, a stand-in that does what `behaviours` say.
async fn worker_that(behaviours: Vec<Behaviour>) -> (Silent, Arc<Script>) {
    worker_of(Script::new(behaviours)).await
}

/// A daemon with one worker that takes a connection only when the one before it has ended, a
/// stand-in that does what `behaviours` say.
#[cfg(unix)]
async fn worker_that_takes_one_link_at_a_time(behaviours: Vec<Behaviour>) -> (Silent, Arc<Script>) {
    worker_of(Script::one_at_a_time(behaviours)).await
}

async fn worker_of(script: Arc<Script>) -> (Silent, Arc<Script>) {
    let silent = world::fake_world_reached(scripted(Arc::clone(&script))).await;
    (silent, script)
}

/// Ends the stand-in, with a bound on how long that takes.
async fn end(silent: Silent) {
    silent.serving.abort();
    let _ = tokio::time::timeout(CASE_DEADLINE, silent.serving).await;
}

fn the_scope() -> HistoryScope {
    HistoryScope {
        lower_bound_ms: Nullable::some(TimestampMs::new(2_000)),
        include_live_screen: false,
        named_questions: CanonicalSet::new(),
        named_approvals: CanonicalSet::new(),
    }
}

/// What a read of the world's session says, which is the number of the read that was answered.
fn which(read: &SessionReadResult) -> &str {
    &read.session.cwd
}

/// Sends a glance of the world's own session over its read link, as the world's actor.
async fn read_within(
    silent: &Silent,
    patience: Duration,
    still_admitted: &(dyn Fn() -> Result<()> + Sync),
) -> Result<SessionReadResult> {
    let scope = the_scope();
    let call = ForwardedCall {
        method: Method::SessionGlance,
        params: &SessionGlanceParams {
            session_ids: vec![silent.session_id],
        },
        actor: &silent.actor,
        authority_deadline_boot_ms: Nullable::some(U64::new(9)),
        history: Some(&scope),
    };
    silent
        .controller
        .forwarded_over_the_read_link::<SessionGlanceParams, SessionReadResult>(
            &silent.worker,
            &call,
            still_admitted,
            patience,
        )
        .await
}

fn always() -> Result<()> {
    Ok(())
}

/// Whether the daemon holds a link in the worker's read slot.
async fn slot_holds_a_link(silent: &Silent) -> bool {
    let slot = silent
        .controller
        .read_links
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&silent.session_id)
        .map(Arc::clone);
    match slot {
        Some(slot) => slot.lock().await.is_some(),
        None => false,
    }
}

/// A read over the read link reaches the worker as a forwarded read that carries its caller: the
/// actor, the authority's deadline and the history scope. The link that carried it goes back to
/// its slot, and the next read goes over the same connection.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_forwarded_read_carries_its_caller_and_leaves_its_link_in_the_slot() {
    tokio::time::timeout(CASE_DEADLINE, async {
        let (silent, script) = worker_that(Vec::new()).await;
        let first = read_within(&silent, LONG_PATIENCE, &always)
            .await
            .expect("the worker answers");
        assert_eq!(which(&first), "read 1");
        assert!(
            slot_holds_a_link(&silent).await,
            "the link went back to its slot"
        );
        let second = read_within(&silent, LONG_PATIENCE, &always)
            .await
            .expect("the worker answers");
        assert_eq!(which(&second), "read 2");

        let reads = script.reads();
        assert_eq!(reads.len(), 2);
        assert_eq!(script.connections(), 1, "over one connection");
        assert_eq!(reads[0].0, reads[1].0);
        let read = &reads[0].1;
        assert_eq!(read.request.method, Method::SessionGlance.into());
        assert_eq!(read.actor, silent.actor);
        assert_eq!(read.authority_deadline_boot_ms, Nullable::some(U64::new(9)));
        assert_eq!(read.history, Some(the_scope()));
        end(silent).await;
    })
    .await
    .expect("the case ends in time");
}

/// A worker's refusal, read to its end, is a whole exchange: the read fails with the worker's
/// words, the link that came out of the slot goes back to it, no second write follows, and the
/// next read goes over the same connection.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refusal_the_worker_gives_leaves_its_link_in_the_slot() {
    tokio::time::timeout(CASE_DEADLINE, async {
        let (silent, script) = worker_that(vec![Behaviour::Answer, Behaviour::Refuse]).await;
        // The first read puts a link into the slot, so that the refusal comes on a link from it.
        let first = read_within(&silent, LONG_PATIENCE, &always)
            .await
            .expect("the worker answers");
        assert_eq!(which(&first), "read 1");
        let refused = read_within(&silent, LONG_PATIENCE, &always)
            .await
            .expect_err("the worker refuses");
        assert!(
            matches!(&refused, ControllerError::InvalidArgument(text)
                if text.contains("refused by the worker")),
            "{refused}"
        );
        assert_eq!(script.reads().len(), 2, "the refusal was not sent again");
        assert_eq!(script.connections(), 1, "no second link was opened");
        assert!(
            slot_holds_a_link(&silent).await,
            "the link went back to its slot"
        );
        let after = read_within(&silent, LONG_PATIENCE, &always)
            .await
            .expect("the worker answers the next read");
        assert_eq!(which(&after), "read 3");
        assert_eq!(script.connections(), 1, "over the same connection");
        end(silent).await;
    })
    .await
    .expect("the case ends in time");
}

/// A link out of the slot that fails for a reason other than the transport is not tried again: a
/// worker that fences the link, an answer to another request and a frame that does not decode each
/// end the read and the link, with no second link and no second write.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_link_that_fails_but_not_in_transport_is_not_tried_again() {
    for failing in [Behaviour::Fence, Behaviour::AnswerOther, Behaviour::Garbage] {
        tokio::time::timeout(CASE_DEADLINE, async {
            let (silent, script) = worker_that(vec![Behaviour::Answer, failing]).await;
            read_within(&silent, LONG_PATIENCE, &always)
                .await
                .expect("the worker answers");
            let failed = read_within(&silent, LONG_PATIENCE, &always).await;
            assert!(failed.is_err(), "the read fails: {failed:?}");
            assert_eq!(script.reads().len(), 2, "no second write");
            assert_eq!(script.connections(), 1, "no second link");
            assert!(!slot_holds_a_link(&silent).await, "the link was closed");
            end(silent).await;
        })
        .await
        .expect("the case ends in time");
    }
}

/// A read that runs out of patience closes its link and leaves the slot empty. The answer that
/// comes afterwards, on a connection nobody reads, is never the next read's answer: the next read
/// opens a connection of its own and is answered for itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_read_that_runs_out_of_patience_closes_its_link_and_a_late_answer_is_nobodys() {
    tokio::time::timeout(CASE_DEADLINE, async {
        let (gate, opened) = oneshot::channel();
        let (silent, script) = worker_that(vec![Behaviour::AnswerWhen(opened)]).await;
        let refused = read_within(&silent, SHORT_PATIENCE, &always)
            .await
            .expect_err("the worker has not answered in time");
        assert!(
            matches!(&refused, ControllerError::Supervision { detail }
                if detail.contains("did not answer the read in time")),
            "{refused}"
        );
        assert!(!slot_holds_a_link(&silent).await, "the link was closed");
        gate.send(()).expect("the worker still waits at its gate");
        script
            .until("the late answer was written", |script| {
                script.gated_answers.load(Ordering::SeqCst) == 1
            })
            .await;

        let next = read_within(&silent, LONG_PATIENCE, &always)
            .await
            .expect("the next read is answered");
        assert_eq!(which(&next), "read 2", "its own answer");
        assert_eq!(script.connections(), 2, "over a connection of its own");
        end(silent).await;
    })
    .await
    .expect("the case ends in time");
}

/// A read whose future is dropped part way closes its link as one that ran out of patience does,
/// and a late answer is nobody's.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_read_whose_future_is_dropped_closes_its_link_and_a_late_answer_is_nobodys() {
    tokio::time::timeout(CASE_DEADLINE, async {
        let (gate, opened) = oneshot::channel();
        let (silent, script) = worker_that(vec![Behaviour::AnswerWhen(opened)]).await;
        let silent = Arc::new(silent);
        let reading = Arc::clone(&silent);
        let task =
            tokio::spawn(
                async move { read_within(&reading, LONG_PATIENCE, &always).await.is_ok() },
            );
        script
            .until("the worker was sent the read", |script| {
                script.reads().len() == 1
            })
            .await;
        task.abort();
        assert!(
            task.await.is_err_and(|ended| ended.is_cancelled()),
            "the future was dropped part way through its exchange"
        );
        assert!(!slot_holds_a_link(&silent).await, "the link was closed");
        gate.send(()).expect("the worker still waits at its gate");
        script
            .until("the late answer was written", |script| {
                script.gated_answers.load(Ordering::SeqCst) == 1
            })
            .await;

        let next = read_within(&silent, LONG_PATIENCE, &always)
            .await
            .expect("the next read is answered");
        assert_eq!(which(&next), "read 2", "its own answer");
        assert_eq!(script.connections(), 2, "over a connection of its own");
        end(Arc::into_inner(silent).expect("the task that read ended")).await;
    })
    .await
    .expect("the case ends in time");
}

/// A link that came out of the slot and fails at once is an old one: the worker ended it since.
/// One fresh link is opened and the read goes again, and the check that the caller is still
/// admitted runs before each of the two writes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_link_the_worker_ended_since_is_replaced_once_and_the_check_runs_before_each_write() {
    tokio::time::timeout(CASE_DEADLINE, async {
        let (silent, script) = worker_that(vec![Behaviour::AnswerThenEnd]).await;
        let first = read_within(&silent, LONG_PATIENCE, &always)
            .await
            .expect("the worker answers");
        assert_eq!(which(&first), "read 1");
        script
            .until("the worker ended the connection", |script| {
                script.ended.load(Ordering::SeqCst) == 1
            })
            .await;

        let checks = AtomicUsize::new(0);
        let counting = || {
            checks.fetch_add(1, Ordering::SeqCst);
            Ok(())
        };
        let second = read_within(&silent, LONG_PATIENCE, &counting)
            .await
            .expect("the read goes again over a fresh link");
        assert_eq!(which(&second), "read 2");
        assert_eq!(script.connections(), 2, "one fresh link");
        assert_eq!(checks.load(Ordering::SeqCst), 2, "before each write");
        end(silent).await;
    })
    .await
    .expect("the case ends in time");
}

/// The old link is closed before the fresh one is opened. The worker here takes a connection only
/// when the one before it has ended, and ends the first only when it finds the daemon's end of it
/// gone, so a read that opened the second link before it closed the first is never answered: it
/// runs out of patience at the second link, which the worker does not take.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_link_the_worker_ended_since_is_closed_before_its_replacement_is_opened() {
    tokio::time::timeout(CASE_DEADLINE, async {
        let (silent, script) =
            worker_that_takes_one_link_at_a_time(vec![Behaviour::Answer, Behaviour::HalfClose])
                .await;
        let first = read_within(&silent, HELD_PATIENCE, &always)
            .await
            .expect("the worker answers");
        assert_eq!(which(&first), "read 1");
        assert!(
            slot_holds_a_link(&silent).await,
            "the link went back to its slot"
        );

        // The worker hears the second read over the same link, and ends what it sends: the link is
        // an old one. It takes the next connection only when it has seen this one end.
        // A read that opened its second link before it closed the first is not answered: it runs
        // out of patience, and the case reads what the read holds.
        let second = read_within(&silent, HELD_PATIENCE, &always).await;
        assert_eq!(
            second.as_ref().ok().map(which),
            Some("read 3"),
            "the read goes again over a fresh link: {second:?}"
        );
        assert_eq!(
            script.sightings(),
            ["accepted 1", "ended 1", "accepted 2"],
            "the first link ended before the second was taken"
        );
        assert_eq!(script.reads().len(), 3);
        assert!(
            slot_holds_a_link(&silent).await,
            "the fresh link went back to its slot"
        );
        end(silent).await;
    })
    .await
    .expect("the case ends in time");
}

/// The read is sent again only once, and only over a link that came out of the slot: a fresh link
/// that fails is the read's failure, whether it is the first link of the read or the one that
/// replaced an old link.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fresh_link_that_fails_is_not_tried_again() {
    tokio::time::timeout(CASE_DEADLINE, async {
        let (silent, script) = worker_that(vec![
            Behaviour::End,
            Behaviour::AnswerThenEnd,
            Behaviour::End,
        ])
        .await;

        // The slot is empty, so the first link is a fresh one, and it fails: the read fails, and
        // no second link is opened for it.
        let failed = read_within(&silent, LONG_PATIENCE, &always).await;
        assert!(failed.is_err(), "the fresh link failed");
        assert_eq!(script.connections(), 1, "no second link");
        assert_eq!(script.reads().len(), 1, "no second request");
        assert!(!slot_holds_a_link(&silent).await, "the link was closed");

        // A link that answers and is then ended by the worker is an old one when it is next taken
        // from the slot: the read goes again over one fresh link, which fails, and that is the
        // read's failure too.
        read_within(&silent, LONG_PATIENCE, &always)
            .await
            .expect("the worker answers");
        script
            .until("the worker ended the second connection", |script| {
                script.ended.load(Ordering::SeqCst) == 2
            })
            .await;
        let failed = read_within(&silent, LONG_PATIENCE, &always).await;
        assert!(failed.is_err(), "the replacing link failed");
        assert_eq!(script.connections(), 3, "no fourth link");
        assert_eq!(script.reads().len(), 3, "no fourth request");
        assert!(!slot_holds_a_link(&silent).await, "the link was closed");
        end(silent).await;
    })
    .await
    .expect("the case ends in time");
}

/// The caller's authority is asked immediately before a write, and a refusal is the read's: where
/// it comes before the first write, or before the write on a fresh link, nothing is sent after it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_read_the_check_refuses_is_not_sent() {
    tokio::time::timeout(CASE_DEADLINE, async {
        let (silent, script) = worker_that(vec![Behaviour::AnswerThenEnd]).await;
        let refusing = || -> Result<()> {
            Err(ControllerError::PermissionDenied {
                detail: "the grant moved".to_owned(),
            })
        };
        let refused = read_within(&silent, LONG_PATIENCE, &refusing)
            .await
            .expect_err("the check refuses");
        assert!(
            matches!(&refused, ControllerError::PermissionDenied { detail }
                if detail == "the grant moved"),
            "{refused}"
        );
        assert_eq!(script.reads().len(), 0, "nothing was sent");

        // The same where the first write goes and the one on the fresh link is refused.
        read_within(&silent, LONG_PATIENCE, &always)
            .await
            .expect("the worker answers");
        script
            .until("the worker ended the connection", |script| {
                script.ended.load(Ordering::SeqCst) == 1
            })
            .await;
        let checks = AtomicUsize::new(0);
        let refusing_the_second = || -> Result<()> {
            if checks.fetch_add(1, Ordering::SeqCst) == 0 {
                Ok(())
            } else {
                refusing()
            }
        };
        let refused = read_within(&silent, LONG_PATIENCE, &refusing_the_second)
            .await
            .expect_err("the check refuses the write on the fresh link");
        assert!(
            matches!(&refused, ControllerError::PermissionDenied { .. }),
            "{refused}"
        );
        assert_eq!(
            script.reads().len(),
            1,
            "the worker was sent one read in all"
        );
        end(silent).await;
    })
    .await
    .expect("the case ends in time");
}

/// A method that `FORWARDED_READS` does not list, an `input.write`, which the worker serves as a
/// keystroke, is refused before a link is opened or a byte is written, and a listed read goes over
/// the link as before.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_call_that_is_not_a_read_is_refused_and_the_worker_sees_nothing() {
    tokio::time::timeout(CASE_DEADLINE, async {
        let (silent, script) = worker_that(Vec::new()).await;
        let params = kr_protocol::input::InputWriteParams {
            session_id: silent.session_id,
            attachment_id: kr_protocol::ids::AttachmentId::new(
                kr_protocol::scalars::Uuid::from_bytes([9; 16]),
            ),
            epoch: kr_protocol::ids::InputLeaseEpoch::new(1),
            sequence: kr_protocol::ids::InputSequence::new(1),
            input: kr_protocol::input::InputContent::Bytes {
                bytes: kr_protocol::scalars::Bytes::new(b"x".to_vec()),
            },
        };
        let scope = the_scope();
        let call = ForwardedCall {
            method: Method::InputWrite,
            params: &params,
            actor: &silent.actor,
            authority_deadline_boot_ms: Nullable::some(U64::new(9)),
            history: Some(&scope),
        };
        let refused = silent
            .controller
            .forwarded_over_the_read_link::<kr_protocol::input::InputWriteParams, SessionReadResult>(
                &silent.worker,
                &call,
                &always,
                LONG_PATIENCE,
            )
            .await;
        assert!(
            matches!(&refused, Err(ControllerError::InvalidArgument(text))
                if text == "input.write does not go over the read link"),
            "a write does not go over the read link: {refused:?}"
        );
        assert_eq!(script.connections(), 0, "no link was opened");
        assert_eq!(script.reads().len(), 0, "nothing was sent");
        assert!(!slot_holds_a_link(&silent).await, "no link is in the slot");
        assert!(
            !silent
                .controller
                .read_links
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .contains_key(&silent.session_id),
            "the table of read links holds no entry for the session"
        );

        let read = read_within(&silent, LONG_PATIENCE, &always)
            .await
            .expect("a read goes over the link");
        assert_eq!(which(&read), "read 1");
        assert_eq!(script.connections(), 1);
        end(silent).await;
    })
    .await
    .expect("the case ends in time");
}

/// A read that `FORWARDED_READS` does not list, the subscription to a session's events, is refused
/// as a write is: before a link is opened or a byte is written.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_read_that_is_not_listed_is_refused_and_the_worker_sees_nothing() {
    tokio::time::timeout(CASE_DEADLINE, async {
        let (silent, script) = worker_that(Vec::new()).await;
        assert_eq!(
            Method::EventsSubscribe.entry().effect,
            kr_protocol::authority::EffectClass::Read,
            "the subscription to events is a read"
        );
        let params = kr_protocol::recovery::EventsSubscribeParams {
            session_id: silent.session_id,
            attachment_id: kr_protocol::ids::AttachmentId::new(
                kr_protocol::scalars::Uuid::from_bytes([9; 16]),
            ),
            streams: CanonicalSet::new(),
            from_cursor: Nullable::null(),
        };
        let scope = the_scope();
        let call = ForwardedCall {
            method: Method::EventsSubscribe,
            params: &params,
            actor: &silent.actor,
            authority_deadline_boot_ms: Nullable::some(U64::new(9)),
            history: Some(&scope),
        };
        let refused = silent
            .controller
            .forwarded_over_the_read_link::<kr_protocol::recovery::EventsSubscribeParams, SessionReadResult>(
                &silent.worker,
                &call,
                &always,
                LONG_PATIENCE,
            )
            .await;
        assert!(
            matches!(&refused, Err(ControllerError::InvalidArgument(text))
                if text == "events.subscribe does not go over the read link"),
            "{refused:?}"
        );
        assert_eq!(script.connections(), 0, "no link was opened");
        assert_eq!(script.reads().len(), 0, "nothing was sent");
        assert!(!slot_holds_a_link(&silent).await, "no link is in the slot");
        assert!(
            !silent
                .controller
                .read_links
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .contains_key(&silent.session_id),
            "the table of read links holds no entry for the session"
        );
        end(silent).await;
    })
    .await
    .expect("the case ends in time");
}

/// Every method that `FORWARDED_READS` lists has the effect `Read`.
#[test]
fn every_listed_method_has_the_effect_read() {
    for method in FORWARDED_READS {
        assert_eq!(
            method.entry().effect,
            kr_protocol::authority::EffectClass::Read,
            "{} is listed",
            method.entry().name
        );
    }
}

/// Reads the world's own session over its read link as a read of a session, which is not forwarded.
async fn session_read_within(silent: &Silent, patience: Duration) -> Result<SessionReadResult> {
    silent
        .controller
        .read_over_the_read_link(&silent.worker, patience)
        .await
}

/// A read of a session over the read link ends a failing link as a forwarded read does. A link out
/// of the slot that fails but not in the transport is not tried again: no second link, no second
/// write, the slot empty. One that the worker ended since is closed before its replacement is
/// opened, which a worker that takes one connection at a time shows. A fresh link that fails is
/// not tried again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_session_read_over_the_read_link_ends_a_failing_link_as_a_forwarded_read_does() {
    tokio::time::timeout(CASE_DEADLINE, async {
        for failing in [Behaviour::Fence, Behaviour::AnswerOther, Behaviour::Garbage] {
            let (silent, script) = worker_that(vec![Behaviour::Answer, failing]).await;
            let first = session_read_within(&silent, LONG_PATIENCE)
                .await
                .expect("the worker answers");
            assert_eq!(which(&first), "read 1");
            let failed = session_read_within(&silent, LONG_PATIENCE).await;
            assert!(failed.is_err(), "the read fails: {failed:?}");
            assert_eq!(script.session_reads(), 2, "no second write");
            assert_eq!(script.connections(), 1, "no second link");
            assert!(!slot_holds_a_link(&silent).await, "the link was closed");
            end(silent).await;
        }

        {
            let (silent, script) = worker_that(vec![Behaviour::End]).await;
            let failed = session_read_within(&silent, LONG_PATIENCE).await;
            assert!(failed.is_err(), "the fresh link failed: {failed:?}");
            assert_eq!(script.session_reads(), 1, "one write");
            assert_eq!(script.connections(), 1, "one link");
            assert!(!slot_holds_a_link(&silent).await, "the slot is empty");
            end(silent).await;
        }

        #[cfg(unix)]
        {
            let (silent, script) =
                worker_that_takes_one_link_at_a_time(vec![Behaviour::Answer, Behaviour::HalfClose])
                    .await;
            let first = session_read_within(&silent, HELD_PATIENCE)
                .await
                .expect("the worker answers");
            assert_eq!(which(&first), "read 1");
            let second = session_read_within(&silent, HELD_PATIENCE).await;
            assert_eq!(
                second.as_ref().ok().map(which),
                Some("read 3"),
                "the read goes again over a fresh link: {second:?}"
            );
            assert_eq!(
                script.sightings(),
                ["accepted 1", "ended 1", "accepted 2"],
                "the first link ended before the second was taken"
            );
            end(silent).await;
        }
    })
    .await
    .expect("the case ends in time");
}
