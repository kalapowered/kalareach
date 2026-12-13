//! A read the host admitted for a caller, passed to a worker over a control daemon's link.
//!
//! The link gives the read its own request identifier and sends, beside it, the actor the host
//! verified, the instant that actor's authority runs out and the history scope of the grant the
//! read was decided under. These tests drive a real endpoint with a worker that records what it is
//! sent and answers as the test chooses.

#![cfg(unix)]

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use kr_ipc::IpcError;
use kr_ipc::client::BoundLink;
use kr_ipc::endpoint::Listener;
use kr_ipc::framed::split;
use kr_protocol::actor::{ActorEnvelope, ActorIngress};
use kr_protocol::envelope::{ControlFrame, Outcome, ParamsValue, Response};
use kr_protocol::error::{ErrorCode, ProtocolError};
use kr_protocol::frame::StreamKind;
use kr_protocol::grant::HistoryScope;
use kr_protocol::hello::{ActionWindow, PROTOCOL_VERSION, ReceiveLimits};
use kr_protocol::ids::{
    ActionWindowId, ActorId, BootEpoch, BuildId, ConnectionId, ControllerGeneration, RequestId,
    SessionId,
};
use kr_protocol::local::{LocalBuild, LocalHelloAck, LocalPeer, LocalRole};
use kr_protocol::method::Method;
use kr_protocol::scalars::{CanonicalSet, DurationMs, Nullable, TimestampMs, U64};
use kr_protocol::session::SessionReadParams;
use kr_protocol::worker::GenerationChallenge;

/// How long a case may run in all, on the real clock. Nothing is decided by it: a case that does
/// not end by itself is the one thing that runs it out.
const CASE_DEADLINE: Duration = Duration::from_secs(60);

/// How long the teardown waits for the worker's task to end after it is told to.
const TEARDOWN_BOUND: Duration = Duration::from_secs(10);

/// How many frames a worker keeps: a case that sends more than this has a fault of its own.
const KEPT_FRAMES: usize = 16;

/// What the worker answers a forwarded read with, in the order the reads come.
enum Reply {
    /// The answer to the read it was sent.
    Answer(ParamsValue),
    /// A refusal of the read it was sent.
    Refusal(ProtocolError),
    /// An answer that belongs to another request.
    ToAnother(ParamsValue),
}

/// A worker on a real endpoint that records what it is sent after its hello.
struct Worker {
    endpoint: kr_ipc::paths::Endpoint,
    heard: Arc<Mutex<Vec<ControlFrame>>>,
    served: tokio::task::JoinHandle<()>,
    // Declared last: the directory is removed after every field above has let go of its files.
    _tree: kr_ipc::testing::TempHost,
}

impl Worker {
    fn start(replies: Vec<Reply>) -> Self {
        let tree = kr_ipc::testing::TempHost::create();
        let endpoint = tree
            .environment()
            .controller_endpoint()
            .expect("an endpoint path");
        let listener = Listener::bind(&endpoint).expect("a local endpoint");
        let environment_id = tree.environment_id();
        let heard = Arc::new(Mutex::new(Vec::new()));
        let kept = Arc::clone(&heard);
        let mut replies: VecDeque<Reply> = replies.into();
        let served = tokio::spawn(async move {
            let Ok((connection, peer)) = listener.accept().await else {
                return;
            };
            let (mut reader, mut writer) = split(connection, StreamKind::Control);
            let Ok(ControlFrame::Hello(_)) = reader.read_message::<ControlFrame>().await else {
                return;
            };
            let connection_id = ConnectionId::new(kr_ipc::new_uuid());
            let acknowledgement = LocalHelloAck {
                selected_version: PROTOCOL_VERSION,
                role: LocalRole::Worker,
                connection_id,
                environment_id,
                boot_identity: kr_ipc::identity::boot_identity().expect("a boot identity"),
                peer: LocalPeer {
                    uid: U64::new(u64::from(peer.uid)),
                    gid: U64::new(u64::from(peer.gid)),
                    pid: Nullable::null(),
                },
                action_window: ActionWindow {
                    action_window_id: ActionWindowId::new("worker:forwarded").expect("a window"),
                    connection_id,
                    boot_epoch: BootEpoch::new(1),
                    issued_at_ms: TimestampMs::new(0),
                    valid_for_ms: DurationMs::new(60_000),
                },
                capabilities: CanonicalSet::new(),
                max_receive: ReceiveLimits::default(),
                build: Some(LocalBuild::this(
                    BuildId::new("kr-worker/0").expect("a build identifier"),
                )),
            };
            let _ = writer
                .write_message(&ControlFrame::HelloAck(Box::new(acknowledgement)))
                .await;
            let _ = writer
                .write_message(&ControlFrame::GenerationChallenge(GenerationChallenge {
                    nonce: kr_ipc::verify::fresh_challenge()
                        .expect("a challenge")
                        .nonce,
                }))
                .await;
            while let Ok(frame) = reader.read_message::<ControlFrame>().await {
                let ControlFrame::ForwardedRead(forwarded) = &frame else {
                    continue;
                };
                let asked = forwarded.request.request_id;
                let answer = match replies.pop_front() {
                    Some(Reply::Answer(value)) => Response {
                        request_id: asked,
                        outcome: Outcome::Ok(value),
                    },
                    Some(Reply::Refusal(error)) => Response {
                        request_id: asked,
                        outcome: Outcome::Error(error),
                    },
                    Some(Reply::ToAnother(value)) => Response {
                        request_id: RequestId::new(asked.get() + 100),
                        outcome: Outcome::Ok(value),
                    },
                    None => continue,
                };
                {
                    let mut frames = kept.lock().unwrap_or_else(PoisonError::into_inner);
                    if frames.len() < KEPT_FRAMES {
                        frames.push(frame);
                    }
                }
                if writer
                    .write_message(&ControlFrame::Response(answer))
                    .await
                    .is_err()
                {
                    return;
                }
            }
        });
        Self {
            _tree: tree,
            endpoint,
            heard,
            served,
        }
    }

    async fn connect_as_daemon(&self) -> BoundLink {
        BoundLink::connect(
            &self.endpoint,
            BuildId::new("kr-controller/0").expect("a build identifier"),
        )
        .await
        .expect("the daemon's link to the worker")
    }

    /// The forwarded reads the worker has been sent, in the order they came.
    fn forwarded(&self) -> Vec<kr_protocol::local::ForwardedRequest> {
        self.heard
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .filter_map(|frame| match frame {
                ControlFrame::ForwardedRead(forwarded) => Some((**forwarded).clone()),
                _ => None,
            })
            .collect()
    }

    /// Ends the worker's task, with a bound on how long that takes.
    async fn end(self) {
        self.served.abort();
        let _ = tokio::time::timeout(TEARDOWN_BOUND, self.served).await;
    }
}

fn the_actor() -> ActorEnvelope {
    ActorEnvelope {
        actor_id: ActorId::new("device:test").expect("a principal"),
        ingress: ActorIngress::PairedDevice,
        device_id: Nullable::null(),
        grant_id: Nullable::null(),
        grant_revision: Nullable::null(),
        controller_generation: ControllerGeneration::new(1),
        connection_id: ConnectionId::new(kr_ipc::new_uuid()),
    }
}

fn the_scope() -> HistoryScope {
    HistoryScope {
        lower_bound_ms: Nullable::some(TimestampMs::new(2_000)),
        include_live_screen: false,
        named_questions: CanonicalSet::new(),
        named_approvals: CanonicalSet::new(),
    }
}

fn the_session() -> SessionReadParams {
    SessionReadParams {
        session_id: SessionId::new(kr_ipc::new_uuid()),
    }
}

/// A read passed over the link reaches the worker as a forwarded read: with the link's own
/// request identifier, the method and the parameters it was given, and the actor, the authority's
/// deadline and the history scope beside it. Each read takes the next identifier, a worker's
/// refusal is an answer like another, and the link answers the read after it.
#[tokio::test(flavor = "multi_thread")]
async fn a_forwarded_read_carries_its_caller_and_takes_the_links_next_identifier() {
    tokio::time::timeout(CASE_DEADLINE, async {
        let answer = ParamsValue::from_typed(&the_session()).expect("encodes");
        let refusal = ProtocolError::new(ErrorCode::PermissionDenied, "refused by the worker");
        let worker = Worker::start(vec![
            Reply::Answer(answer.clone()),
            Reply::Refusal(refusal.clone()),
            Reply::Answer(answer.clone()),
        ]);
        let mut link = worker.connect_as_daemon().await;
        let actor = the_actor();
        let scope = the_scope();
        let params = the_session();

        let first = link
            .forwarded_read(
                Method::SessionRead,
                &params,
                &actor,
                Nullable::some(U64::new(9)),
                Some(&scope),
            )
            .await
            .expect("the exchange")
            .expect("the worker answers");
        assert_eq!(first, answer);
        let refused = link
            .forwarded_read(Method::SessionRead, &params, &actor, Nullable::null(), None)
            .await
            .expect("a refusal is a whole exchange")
            .expect_err("the worker refuses");
        assert_eq!(refused.code, refusal.code);
        let after = link
            .forwarded_read(Method::SessionRead, &params, &actor, Nullable::null(), None)
            .await
            .expect("the link answers the read after a refusal")
            .expect("the worker answers");
        assert_eq!(after, answer);

        let heard = worker.forwarded();
        assert_eq!(heard.len(), 3);
        let first = &heard[0];
        assert_eq!(first.request.request_id, RequestId::new(1));
        assert_eq!(first.request.method, Method::SessionRead.into());
        assert_eq!(
            first
                .request
                .params
                .to_typed::<SessionReadParams>()
                .expect("the parameters decode"),
            params
        );
        assert_eq!(first.actor, actor);
        assert_eq!(
            first.authority_deadline_boot_ms,
            Nullable::some(U64::new(9))
        );
        assert_eq!(first.history, Some(scope));
        assert!(!first.items_readable);
        assert!(!heard[1].items_readable);
        assert_eq!(heard[1].request.request_id, RequestId::new(2));
        assert_eq!(heard[1].authority_deadline_boot_ms, Nullable::null());
        assert_eq!(heard[1].history, None);
        assert_eq!(heard[2].request.request_id, RequestId::new(3));
        worker.end().await;
    })
    .await
    .expect("the case ends in time");
}

/// An answer that belongs to another request is not this read's answer: it is refused, and not
/// handed to the caller.
#[tokio::test(flavor = "multi_thread")]
async fn an_answer_to_another_request_is_refused() {
    tokio::time::timeout(CASE_DEADLINE, async {
        let worker = Worker::start(vec![Reply::ToAnother(
            ParamsValue::from_typed(&the_session()).expect("encodes"),
        )]);
        let mut link = worker.connect_as_daemon().await;
        let refused = link
            .forwarded_read(
                Method::SessionRead,
                &the_session(),
                &the_actor(),
                Nullable::null(),
                None,
            )
            .await
            .expect_err("another request's answer is not this one's");
        assert!(
            matches!(refused, IpcError::UnexpectedMessage(_)),
            "{refused}"
        );
        worker.end().await;
    })
    .await
    .expect("the case ends in time");
}
