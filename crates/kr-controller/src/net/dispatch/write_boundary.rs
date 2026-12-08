use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use kr_protocol::envelope::{ControlEvent, ControlFrame};
use kr_protocol::ids::{ActorId, AuthorityRevision, ConnectionId, DeviceId};
use kr_protocol::scalars::{DurationMs, Nullable};

use kr_protocol::method::Method;
use kr_protocol::rights::ActionRight;

use super::output::{
    Answers, Authorisation, FrameSink, RelayGrant, Relaying, RemoteOutput, Written,
};
use crate::grants::organisation::testing::TestOrganisation;
use crate::grants::policy::{HeldBound, Stands};
use crate::service::Controller;

/// How long a test waits for a write to start waiting before it fails. A write that returns
/// without waiting would otherwise hold the test, and the job running it, for ever.
const WAIT_BOUND: Duration = Duration::from_secs(30);

/// How far one frame got at the peer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Reached {
    /// The first part of the frame, and then the peer stopped making room.
    Part,
    /// All of it.
    Whole,
}

/// A control stream whose writer, and whose peer, a test holds.
///
/// It keeps the contract a real one keeps: the writer is taken first, and `admits` is read
/// after it has been taken and before every attempt to hand bytes over.
#[derive(Debug)]
struct HeldStream {
    /// The writer. A write takes a permit, and there are none until the test gives one.
    writer: tokio::sync::Semaphore,
    /// Room at the peer for the rest of a frame, when the peer stops reading part way.
    room: Option<tokio::sync::Semaphore>,
    /// One permit each time a write starts to wait: for the writer, or for the peer.
    waits: tokio::sync::Semaphore,
    reached: std::sync::Mutex<Vec<Reached>>,
    /// The frames that reached the peer whole.
    frames: std::sync::Mutex<Vec<ControlFrame>>,
    closed: AtomicBool,
}

impl HeldStream {
    fn new(peer_stops_reading: bool) -> Arc<Self> {
        Arc::new(Self {
            writer: tokio::sync::Semaphore::new(0),
            room: peer_stops_reading.then(|| tokio::sync::Semaphore::new(0)),
            waits: tokio::sync::Semaphore::new(0),
            reached: std::sync::Mutex::new(Vec::new()),
            frames: std::sync::Mutex::new(Vec::new()),
            closed: AtomicBool::new(false),
        })
    }

    fn frames(&self) -> Vec<ControlFrame> {
        self.frames
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Returns once writes have started to wait `times` times, and fails the test when they
    /// have not within [`WAIT_BOUND`].
    async fn waited(&self, times: u32) {
        tokio::time::timeout(WAIT_BOUND, self.waits.acquire_many(times))
            .await
            .unwrap_or_else(|_| {
                panic!("the write did not start to wait {times} times within {WAIT_BOUND:?}")
            })
            .expect("the count stays open")
            .forget();
    }

    fn reached(&self) -> Vec<Reached> {
        self.reached
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }
}

impl FrameSink for Arc<HeldStream> {
    fn send_while<'a>(
        &'a self,
        frame: &'a ControlFrame,
        admits: kr_transport::codec::Admission<'a>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = kr_transport::Result<bool>> + Send + 'a>>
    {
        Box::pin(async move {
            self.waits.add_permits(1);
            let _writer = self.writer.acquire().await.expect("the writer stays open");
            if !admits(&mut || {}) {
                return Ok(false);
            }
            if let Some(room) = &self.room {
                self.reached
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(Reached::Part);
                self.waits.add_permits(1);
                let _room = room.acquire().await.expect("the peer stays open");
            }
            Ok(admits(&mut || {
                self.reached
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(Reached::Whole);
                self.frames
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(frame.clone());
            }))
        })
    }

    fn close(&self) {
        self.closed.store(true, Ordering::Release);
    }
}

/// A registered connection's write boundary, writing to `stream`.
fn output(controller: &Arc<Controller>, stream: &Arc<HeldStream>) -> RemoteOutput {
    output_for(
        controller,
        stream,
        ActorId::new("device:test").expect("a principal"),
    )
}

/// The write boundary of a connection registered for `actor_id`, writing to `stream`.
fn output_for(
    controller: &Arc<Controller>,
    stream: &Arc<HeldStream>,
    actor_id: ActorId,
) -> RemoteOutput {
    RemoteOutput::writing_to(
        Box::new(Arc::clone(stream)),
        authority_for(controller, actor_id),
    )
}

/// An answer kept from an earlier submission, for a case in which it is replaced by a refusal
/// before it lands, so that the standing it carries is never asked.
fn a_kept_answer_never_asked(controller: &Arc<Controller>) -> Answers {
    Answers::Kept(controller.footing_of_a_network_request(
        ConnectionId::new(kr_ipc::new_uuid()),
        AuthorityRevision::new(0),
        &Arc::new(AtomicBool::new(false)),
    ))
}

/// The write boundary of a connection registered for a test device, writing to `stream`, to a peer
/// that said in its hello it can receive no more than `receiving`: as an authorised connection's
/// is built.
fn output_receiving(
    controller: &Arc<Controller>,
    stream: &Arc<HeldStream>,
    receiving: &kr_protocol::hello::ReceiveLimits,
) -> RemoteOutput {
    RemoteOutput::for_a_peer_receiving(
        Box::new(Arc::clone(stream)),
        authority_for(
            controller,
            ActorId::new("device:test").expect("a principal"),
        ),
        receiving,
    )
}

/// The authority of a connection registered for `actor_id`.
pub(super) fn authority_for(controller: &Arc<Controller>, actor_id: ActorId) -> Arc<Authorisation> {
    let connection_id = ConnectionId::new(kr_ipc::new_uuid());
    controller.admitted_write().insert(
        connection_id,
        crate::service::AdmittedConnection::new(actor_id, controller.policy().authority_revision()),
    );
    Arc::new(Authorisation {
        controller: Arc::clone(controller),
        devices: Arc::clone(controller.devices()),
        pending: Arc::new(crate::service::net::devices::PendingExpiry::default()),
        clock: Arc::clone(controller.lifetimes().clock_trust()),
        device_id: DeviceId::new(kr_ipc::new_uuid()),
        connection_id,
        grant_deadline: None,
        grant_expires_at_ms: None,
        expired: AtomicBool::new(false),
        recorded: AtomicBool::new(false),
        latch: Arc::new(AtomicBool::new(false)),
        attached: std::sync::Once::new(),
    })
}

/// The decision a batch was written under, taken now and bounded by nothing but events.
fn decided_now(controller: &Controller) -> RelayGrant {
    RelayGrant {
        epoch: controller.authority_epoch(),
        until: None,
        lapses_at_ms: None,
        under: Vec::new(),
        privacy_generation: None,
    }
}

/// Fails the test when a write has not ended within [`WAIT_BOUND`]: a check that is gone leaves a
/// write that waits for a decision to stop holding waiting for ever, and the case then fails
/// by its own assertion and not by the runner's limit.
async fn ends(write: impl std::future::Future<Output = Written>) -> Written {
    tokio::time::timeout(WAIT_BOUND, write)
        .await
        .unwrap_or_else(|_| panic!("the write did not end within {WAIT_BOUND:?}"))
}

fn batch() -> ControlFrame {
    ControlFrame::Event(ControlEvent::Keepalive)
}

/// The owner chooses a bounded offline policy with no synchronisation to measure from. The choice
/// is a change of the host's policy, which moves the authority epoch a batch's decision was taken
/// at, and it puts a paired device's remote access outside its bound at once.
fn lapse_the_offline_bound(controller: &Controller) {
    controller
        .update_policy(|policy| {
            policy.set_offline_validity(Some(kr_protocol::sharing::OfflineValidityPolicy {
                maximum_offline_ms: DurationMs::new(60_000),
                last_synchronised_at_ms: Nullable::null(),
            }));
        })
        .expect("the owner's choice is recorded");
}

/// Asserts that the grant the connection writes under was left as it was.
fn grant_left_alone(output: &RemoteOutput) {
    assert!(
        output.authority.has_time_left(),
        "a lapsed bound is not an expiry of the grant"
    );
    assert_eq!(
        output.authority.pending.owed(),
        0,
        "and no expiry is written"
    );
}

/// A batch decided while the bound held, and then held at the writer while the policy moved and the
/// bound lapsed, does not reach the peer when the writer comes free: the policy's move is what
/// ends its decision. Nothing of it went, so the stream is whole and the batch is decided again
/// rather than the connection ended.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_batch_held_at_the_writer_is_not_written_once_the_policy_moves() {
    let temp = kr_ipc::testing::TempHost::create();
    let controller = super::super::tests::daemon(&temp).await;
    let stream = HeldStream::new(false);
    let output = output(&controller, &stream);
    let frame = batch();

    stream.writer.add_permits(1);
    let redecide = || true;
    let relaying = Relaying {
        grant: decided_now(&controller),
        redecide: &redecide,
    };
    assert_eq!(
        output.write(&batch(), &[], Some(relaying)).await,
        Written::Sent,
        "with nothing moving, the batch goes"
    );
    // The writer is held again from here, and the wait that write made is counted.
    stream
        .writer
        .try_acquire()
        .expect("the writer came back")
        .forget();
    stream.waited(1).await;

    let relaying = Relaying {
        grant: decided_now(&controller),
        redecide: &redecide,
    };
    let (written, ()) = tokio::join!(ends(output.write(&frame, &[], Some(relaying))), async {
        stream.waited(1).await;
        lapse_the_offline_bound(&controller);
        stream.writer.add_permits(1);
    });
    assert_eq!(written, Written::Undecided);
    assert_eq!(
        stream.reached(),
        vec![Reached::Whole],
        "only the first batch went"
    );
    assert!(
        !stream.closed(),
        "the stream is whole, so the connection stands"
    );
    grant_left_alone(&output);
    drop(controller);
}

/// The same, with the writer never coming free: the watch finds the decision gone.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_batch_that_waits_for_the_writer_is_decided_again_by_the_watch() {
    let temp = kr_ipc::testing::TempHost::create();
    let controller = super::super::tests::daemon(&temp).await;
    let stream = HeldStream::new(false);
    let output = output(&controller, &stream);
    let frame = batch();

    let redecide = || true;
    let relaying = Relaying {
        grant: decided_now(&controller),
        redecide: &redecide,
    };
    let (written, ()) = tokio::join!(ends(output.write(&frame, &[], Some(relaying))), async {
        stream.waited(1).await;
        lapse_the_offline_bound(&controller);
    });
    assert_eq!(written, Written::Undecided);
    assert!(stream.reached().is_empty(), "nothing reached the peer");
    assert!(!stream.closed());
    grant_left_alone(&output);
    drop(controller);
}

/// A batch part way to a peer that stopped reading is abandoned when the policy moves, and the
/// connection is closed, which is what stops the rest of it: a frame left in pieces ends the
/// stream. Whether the peer makes room again or never does.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_batch_waiting_for_the_peer_is_abandoned_once_the_policy_moves() {
    for peer_makes_room in [true, false] {
        let temp = kr_ipc::testing::TempHost::create();
        let controller = super::super::tests::daemon(&temp).await;
        let stream = HeldStream::new(true);
        let output = output(&controller, &stream);
        let frame = batch();
        stream.writer.add_permits(1);

        let redecide = || true;
        let relaying = Relaying {
            grant: decided_now(&controller),
            redecide: &redecide,
        };
        let (written, ()) = tokio::join!(ends(output.write(&frame, &[], Some(relaying))), async {
            // Once for the writer, and once for the peer.
            stream.waited(2).await;
            lapse_the_offline_bound(&controller);
            if peer_makes_room {
                stream.room.as_ref().expect("a slow peer").add_permits(1);
            }
        });
        assert_eq!(
            written,
            Written::Withdrawn,
            "peer makes room: {peer_makes_room}"
        );
        assert_eq!(stream.reached(), vec![Reached::Part], "the rest never went");
        assert!(stream.closed(), "the connection is closed");
        grant_left_alone(&output);
        drop(controller);
    }
}

/// The decision a batch was written under for a link that relays the rows above the live screen:
/// the one of [`decided_now`], and the privacy generation in force when the link was made.
fn decided_for_rows_above(controller: &Controller) -> RelayGrant {
    RelayGrant {
        privacy_generation: Some(controller.privacy.generation_now()),
        ..decided_now(controller)
    }
}

/// Moves privacy mode to the next generation, on or off, as a change of it publishes.
fn privacy_changes(controller: &Controller, private: bool) {
    controller.privacy.state().set(crate::privacy::Published {
        generation: kr_worker::privacy::PrivacyGeneration::new(
            controller.privacy.generation_now() + 1,
        ),
        private,
        ..crate::privacy::Published::default()
    });
}

/// A batch read before privacy mode went on, and held at the writer while it did, is not written
/// when the writer comes free, for a link that relays the rows above the live screen. Nothing of
/// it went, so the stream is whole and the batch is decided again, and a decision under the old
/// generation is refused, which ends the link. The same when privacy mode goes off, which is the
/// other direction of the one rule.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_batch_held_at_the_writer_is_not_written_once_privacy_mode_changes_for_rows_above() {
    for (goes_on, label) in [(true, "on"), (false, "off")] {
        let temp = kr_ipc::testing::TempHost::create();
        let controller = super::super::tests::daemon(&temp).await;
        if !goes_on {
            privacy_changes(&controller, true);
        }
        let stream = HeldStream::new(false);
        let output = output(&controller, &stream);
        let frame = batch();
        let redecide = || true;
        let relaying = Relaying {
            grant: decided_for_rows_above(&controller),
            redecide: &redecide,
        };
        let (written, ()) = tokio::join!(ends(output.write(&frame, &[], Some(relaying))), async {
            stream.waited(1).await;
            privacy_changes(&controller, goes_on);
            stream.writer.add_permits(1);
        });
        assert_eq!(written, Written::Undecided, "privacy mode goes {label}");
        assert!(
            stream.reached().is_empty(),
            "privacy mode goes {label}: nothing reached the peer"
        );
        assert!(!stream.closed(), "the stream was whole: {label}");
        grant_left_alone(&output);
        drop(controller);
    }
}

/// The same with the writer never coming free: the watch finds the generation moved, and the link
/// is not left waiting for a peer with a frame that was read before the change.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_batch_waiting_for_the_writer_is_decided_again_when_privacy_mode_goes_on_for_rows_above()
{
    let temp = kr_ipc::testing::TempHost::create();
    let controller = super::super::tests::daemon(&temp).await;
    let stream = HeldStream::new(false);
    let output = output(&controller, &stream);
    let frame = batch();
    let redecide = || true;
    let relaying = Relaying {
        grant: decided_for_rows_above(&controller),
        redecide: &redecide,
    };
    let (written, ()) = tokio::join!(
        tokio::time::timeout(WAIT_BOUND, output.write(&frame, &[], Some(relaying))),
        async {
            stream.waited(1).await;
            privacy_changes(&controller, true);
        }
    );
    assert!(
        written.is_ok(),
        "the write ended within {WAIT_BOUND:?}: with the writer never coming free, only the watch can end it"
    );
    assert_eq!(written.ok(), Some(Written::Undecided));
    assert!(stream.reached().is_empty(), "nothing reached the peer");
    grant_left_alone(&output);
    drop(controller);
}

/// A frame that is half written when privacy mode goes on is abandoned and the connection is
/// closed, which is what stops the rest of it, whether the peer makes room again or never does.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_frame_half_written_when_privacy_mode_goes_on_is_cut_for_rows_above() {
    for peer_makes_room in [true, false] {
        let temp = kr_ipc::testing::TempHost::create();
        let controller = super::super::tests::daemon(&temp).await;
        let stream = HeldStream::new(true);
        let output = output(&controller, &stream);
        let frame = batch();
        stream.writer.add_permits(1);
        let redecide = || true;
        let relaying = Relaying {
            grant: decided_for_rows_above(&controller),
            redecide: &redecide,
        };
        let (written, ()) = tokio::join!(ends(output.write(&frame, &[], Some(relaying))), async {
            // Once for the writer, and once for the peer.
            stream.waited(2).await;
            privacy_changes(&controller, true);
            if peer_makes_room {
                stream.room.as_ref().expect("a slow peer").add_permits(1);
            }
        });
        assert_eq!(
            written,
            Written::Withdrawn,
            "peer makes room: {peer_makes_room}"
        );
        assert_eq!(stream.reached(), vec![Reached::Part], "the rest never went");
        assert!(stream.closed(), "the connection is closed");
        grant_left_alone(&output);
        drop(controller);
    }
}

/// A link that relays no rows above the live screen is not ended by a change of privacy mode, in
/// either direction: its batch is written, whole, once the writer comes free.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_batch_for_a_link_without_rows_above_is_written_after_privacy_mode_changes() {
    for goes_on in [true, false] {
        let temp = kr_ipc::testing::TempHost::create();
        let controller = super::super::tests::daemon(&temp).await;
        if !goes_on {
            privacy_changes(&controller, true);
        }
        let stream = HeldStream::new(false);
        let output = output(&controller, &stream);
        let frame = batch();
        let redecide = || true;
        let relaying = Relaying {
            grant: decided_now(&controller),
            redecide: &redecide,
        };
        let (written, ()) = tokio::join!(ends(output.write(&frame, &[], Some(relaying))), async {
            stream.waited(1).await;
            privacy_changes(&controller, goes_on);
            stream.writer.add_permits(1);
        });
        assert_eq!(written, Written::Sent, "privacy mode goes on: {goes_on}");
        assert_eq!(stream.reached(), vec![Reached::Whole]);
        assert!(!stream.closed());
        grant_left_alone(&output);
        drop(controller);
    }
}

/// A change of the host's policy while a batch of rows above the live screen waits for the writer
/// stops the batch as it stops any other: the policy's change moves the authority epoch the batch's
/// decision was taken at, whatever the privacy generation says. The change here is the owner's
/// choice of a bounded offline policy, which leaves the batch's decision no bound of its own to
/// pass (`until` is none and `under` is empty), so it is the epoch alone that ends it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_batch_of_rows_above_held_at_the_writer_is_not_written_once_the_policy_moves() {
    let temp = kr_ipc::testing::TempHost::create();
    let controller = super::super::tests::daemon(&temp).await;
    let stream = HeldStream::new(false);
    let output = output(&controller, &stream);
    let frame = batch();
    let redecide = || true;
    let relaying = Relaying {
        grant: decided_for_rows_above(&controller),
        redecide: &redecide,
    };
    let (written, ()) = tokio::join!(ends(output.write(&frame, &[], Some(relaying))), async {
        stream.waited(1).await;
        lapse_the_offline_bound(&controller);
    });
    assert_eq!(written, Written::Undecided);
    assert!(stream.reached().is_empty(), "nothing reached the peer");
    grant_left_alone(&output);
    drop(controller);
}

/// The moment a batch's decision ends passes while a batch of rows above the live screen waits for
/// the writer, and it stops the batch as it stops any other, whatever the privacy generation says.
/// Nothing of the batch went, so the stream is whole.
///
/// The decision has time left when the batch is decided, so the batch reaches the writer and waits
/// there; a decision whose moment had passed by then is refused before the writer is reached, and
/// is no case of a batch held at it. The wall clock is the test's own, so the moment passes only
/// when the test moves it. The connection's own grant is not what ends the batch here: it has no
/// expiry of its own in this case.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_batch_of_rows_above_held_at_the_writer_is_not_written_once_the_decisions_moment_passes()
{
    let temp = kr_ipc::testing::TempHost::create();
    let (_continuous, wall, clocks) = super::super::tests::manual_clocks();
    let controller = super::super::tests::daemon_on(&temp, clocks).await;
    let stream = HeldStream::new(false);
    let output = output(&controller, &stream);
    let frame = batch();
    let lapses_at_ms = wall.load(Ordering::SeqCst) + 200;
    let redecide = || true;
    let relaying = Relaying {
        grant: RelayGrant {
            lapses_at_ms: Some(lapses_at_ms),
            ..decided_for_rows_above(&controller)
        },
        redecide: &redecide,
    };
    let (written, ()) = tokio::join!(ends(output.write(&frame, &[], Some(relaying))), async {
        stream.waited(1).await;
        // The grant runs out while the batch waits, and the writer comes free after it.
        wall.store(lapses_at_ms + 200, Ordering::SeqCst);
        stream.writer.add_permits(1);
    });
    assert_eq!(written, Written::Undecided);
    assert!(stream.reached().is_empty(), "nothing reached the peer");
    assert!(
        stream.frames().is_empty(),
        "no row above was received once the grant had run out"
    );
    assert!(!stream.closed(), "the stream was whole");
    drop(controller);
}

/// The grant of a connection is revoked while a batch of rows above the live screen waits for the
/// writer, and the batch is not written: the revocation withdraws the connection's registration,
/// which sets the latch that stops a frame that already waits, whatever the privacy generation
/// says. Nothing of the batch went, and the connection is closed with the revocation. The control:
/// with no revocation the same batch goes when the writer comes free.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_batch_of_rows_above_held_at_the_writer_is_not_written_once_the_grant_is_revoked() {
    use crate::service::Reach;

    for revoked in [false, true] {
        let temp = kr_ipc::testing::TempHost::create();
        let controller = super::super::tests::daemon(&temp).await;
        let stream = HeldStream::new(false);
        let connection = paired_connection_writing_to(
            &controller,
            77,
            &[ActionRight::SessionView],
            Box::new(Arc::clone(&stream)),
        );
        let frame = batch();
        let redecide = || true;
        let relay = || Relaying {
            grant: decided_for_rows_above(&controller),
            redecide: &redecide,
        };
        let (written, ()) = tokio::join!(
            ends(connection.output().write(&frame, &[], Some(relay()))),
            async {
                stream.waited(1).await;
                if revoked {
                    let device_id = connection.device_id();
                    let debt = controller
                        .owe_debt("the revocation of a device", Reach::Device(device_id))
                        .expect("the debt is written");
                    let own = controller.publish_debts(&[(debt, Reach::Device(device_id))]);
                    tokio::time::timeout(WAIT_BOUND, controller.barrier(own))
                        .await
                        .unwrap_or_else(|_| {
                            panic!("the barrier was not raised within {WAIT_BOUND:?}")
                        })
                        .expect("the barrier is raised");
                }
                stream.writer.add_permits(1);
            }
        );
        if revoked {
            let closed_before_retry = stream.closed();
            assert!(stream.reached().is_empty(), "nothing reached the peer");
            assert!(
                stream.frames().is_empty(),
                "no row above was received once the grant was revoked"
            );

            // The barrier also advances the epoch, which can stop the old batch on its own.
            // Retry at the new epoch on the same connection, with the writer free.
            let retry = ends(connection.output().write(&frame, &[], Some(relay()))).await;
            assert!(stream.reached().is_empty(), "the retry reached the peer");
            assert!(stream.frames().is_empty(), "the peer received the retry");
            assert_eq!(retry, Written::Withdrawn);
            assert_eq!(
                written,
                Written::Withdrawn,
                "the revocation ends the batch that waits"
            );
            assert!(
                closed_before_retry,
                "the original write closed the connection"
            );
        } else {
            assert_eq!(
                written,
                Written::Sent,
                "under a grant that stands the batch goes"
            );
            assert_eq!(stream.reached(), vec![Reached::Whole]);
            assert_eq!(stream.frames().len(), 1, "and the peer received it");
            assert!(!stream.closed());
        }
        drop(connection);
        drop(controller);
    }
}

/// The pairing grant that a connection writes under runs out while a batch of rows above the live
/// screen waits for the writer, and the batch is not written: the connection's own expiry is read
/// at every attempt, whatever the batch's decision and the privacy generation say. The decision has
/// no moment of its own here (`lapses_at_ms` is none), so it is the connection's grant alone that
/// ends the batch. Nothing of it went, and the connection is closed. The control: with the clock
/// before the expiry the same batch goes when the writer comes free.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_batch_of_rows_above_held_at_the_writer_is_not_written_once_the_connections_own_grant_expires()
 {
    for lapsed in [false, true] {
        let temp = kr_ipc::testing::TempHost::create();
        let (_continuous, wall, clocks) = super::super::tests::manual_clocks();
        let controller = super::super::tests::daemon_on(&temp, clocks).await;
        let expires_at_ms = wall.load(Ordering::SeqCst) + 10 * 60 * 1000;
        let stream = HeldStream::new(false);
        let connection = paired_connection_expiring(
            &controller,
            78,
            &[ActionRight::SessionView],
            kr_protocol::grant::GrantExpiry::At {
                expires_at_ms: kr_protocol::scalars::TimestampMs::new(expires_at_ms),
            },
            Box::new(Arc::clone(&stream)),
        );
        let frame = batch();
        let redecide = || true;
        let relaying = Relaying {
            grant: decided_for_rows_above(&controller),
            redecide: &redecide,
        };
        let (written, ()) = tokio::join!(
            ends(connection.output().write(&frame, &[], Some(relaying))),
            async {
                stream.waited(1).await;
                if lapsed {
                    wall.store(expires_at_ms + 1_000, Ordering::SeqCst);
                }
                stream.writer.add_permits(1);
            }
        );
        if lapsed {
            assert_eq!(
                written,
                Written::Withdrawn,
                "the connection's own expiry ends the batch that waits"
            );
            assert!(stream.reached().is_empty(), "nothing reached the peer");
            assert!(
                stream.frames().is_empty(),
                "no row above was received once the connection's grant had run out"
            );
            assert!(stream.closed(), "and the connection is closed with it");
        } else {
            assert_eq!(written, Written::Sent, "before the expiry the batch goes");
            assert_eq!(stream.reached(), vec![Reached::Whole]);
            assert_eq!(stream.frames().len(), 1, "and the peer received it");
            assert!(!stream.closed());
        }
        drop(connection);
        drop(controller);
    }
}

/// What the attempt of [`Publishing`] saw of the change of privacy mode it started.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ChangeSeen {
    /// The change was under way: it had asked for the state's write side, which the attempt held
    /// the read side of, and had not ended.
    under_way: bool,
    /// The generation stayed as it was for [`HELD_FOR`] after the change was seen under way, and
    /// the change had not ended.
    generation_held: bool,
}

/// How long the attempt of [`Publishing`] watches the generation once it has seen the change under
/// way. A change that could publish would have moved the generation long before.
const HELD_FOR: Duration = Duration::from_millis(300);

/// A sink whose attempt, the hand-over of one frame's bytes, starts a change of privacy mode on
/// another thread and keeps the attempt going until it has seen the change under way and watched
/// the generation for a fixed bound. It says what it saw.
///
/// The attempt is synchronous by design, so its waits are bounded spins on atomics and a clock, and
/// none of them is a sleep.
struct Publishing {
    controller: Arc<Controller>,
    seen: std::sync::Mutex<Option<ChangeSeen>>,
    publisher: std::sync::Mutex<Option<std::thread::JoinHandle<()>>>,
    frames: std::sync::Mutex<Vec<ControlFrame>>,
}

/// Waits until the change that `publisher` makes has ended, and fails the test when it has not
/// within [`WAIT_BOUND`].
async fn ended(publisher: std::thread::JoinHandle<()>) {
    tokio::time::timeout(WAIT_BOUND, async {
        while !publisher.is_finished() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("the change did not end within {WAIT_BOUND:?}"));
    publisher
        .join()
        .expect("the change ended once the attempt had");
}

impl std::fmt::Debug for Publishing {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Publishing")
    }
}

impl FrameSink for Arc<Publishing> {
    fn send_while<'a>(
        &'a self,
        frame: &'a ControlFrame,
        admits: kr_transport::codec::Admission<'a>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = kr_transport::Result<bool>> + Send + 'a>>
    {
        Box::pin(async move {
            Ok(admits(&mut || {
                let controller = Arc::clone(&self.controller);
                let generation = controller.privacy.generation_now();
                let publisher = std::thread::spawn({
                    let controller = Arc::clone(&controller);
                    move || privacy_changes(&controller, true)
                });
                // The change is under way once it has asked for the state's write side, which
                // this attempt holds the read side of. A change that was never seen under way
                // before it ended was not held by the attempt.
                let until = std::time::Instant::now() + WAIT_BOUND;
                while !controller.privacy.state().observed().changing
                    && !publisher.is_finished()
                    && std::time::Instant::now() < until
                {
                    std::thread::yield_now();
                }
                let under_way =
                    controller.privacy.state().observed().changing && !publisher.is_finished();
                // A change that could publish would have moved the generation long before this
                // bound ends.
                let mut generation_held = under_way;
                let watched_until = std::time::Instant::now() + HELD_FOR;
                while generation_held && std::time::Instant::now() < watched_until {
                    generation_held = controller.privacy.generation_now() == generation
                        && !publisher.is_finished();
                    std::thread::yield_now();
                }
                *self
                    .seen
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(ChangeSeen {
                    under_way,
                    generation_held,
                });
                *self
                    .publisher
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(publisher);
                self.frames
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(frame.clone());
            }))
        })
    }

    fn close(&self) {}
}

/// No frame crosses a publication: a change of privacy mode that begins while a frame of a link that
/// relays the rows above the live screen is being handed over waits until that one attempt has
/// ended, and the next frame, which the link then finds under another generation, does not leave.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_change_of_privacy_mode_waits_for_the_attempt_that_is_handing_rows_above_over() {
    let temp = kr_ipc::testing::TempHost::create();
    let controller = super::super::tests::daemon(&temp).await;
    let sink = Arc::new(Publishing {
        controller: Arc::clone(&controller),
        seen: std::sync::Mutex::new(None),
        publisher: std::sync::Mutex::new(None),
        frames: std::sync::Mutex::new(Vec::new()),
    });
    let output = RemoteOutput::writing_to(
        Box::new(Arc::clone(&sink)),
        authority_for(
            &controller,
            ActorId::new("device:test").expect("a principal"),
        ),
    );
    let redecide = || true;
    let grant = decided_for_rows_above(&controller);
    let relaying = Relaying {
        grant: grant.clone(),
        redecide: &redecide,
    };
    assert_eq!(
        ends(output.write(&batch(), &[], Some(relaying))).await,
        Written::Sent,
        "the first frame goes under the generation the link was made under"
    );
    let seen = sink
        .seen
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .expect("the attempt ran and said what it saw");
    assert!(
        seen.under_way,
        "the change was seen under way during the attempt, waiting for the state"
    );
    assert!(
        seen.generation_held,
        "the generation stayed as it was until the attempt had ended"
    );
    let publisher = sink
        .publisher
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take()
        .expect("the attempt started a change");
    ended(publisher).await;
    assert_ne!(
        controller.privacy.generation_now(),
        grant.privacy_generation.expect("a link with rows above"),
        "privacy mode has moved on"
    );
    let relaying = Relaying {
        grant,
        redecide: &redecide,
    };
    let second = ends(output.write(&batch(), &[], Some(relaying))).await;
    assert_ne!(second, Written::Sent, "the next frame does not leave");
    assert_eq!(
        sink.frames
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len(),
        1,
        "only the first frame was handed over"
    );
    drop(controller);
}

/// A decision bounded in time stops holding when its bound passes while the batch waits. On
/// clocks the test moves by hand, so the bound passes only once the batch is waiting.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_batch_held_past_its_decisions_bound_is_not_written() {
    let temp = kr_ipc::testing::TempHost::create();
    let (continuous, _wall, clocks) = super::super::tests::manual_clocks();
    let controller = super::super::tests::daemon_on(&temp, clocks).await;
    let stream = HeldStream::new(false);
    let output = output(&controller, &stream);
    let frame = batch();

    let redecide = || true;
    let relaying = Relaying {
        grant: RelayGrant {
            epoch: controller.authority_epoch(),
            until: controller
                .clock
                .now()
                .checked_add(Duration::from_millis(30)),
            lapses_at_ms: None,
            under: Vec::new(),
            privacy_generation: None,
        },
        redecide: &redecide,
    };
    let (written, ()) = tokio::join!(ends(output.write(&frame, &[], Some(relaying))), async {
        stream.waited(1).await;
        continuous.advance(Duration::from_millis(60));
        stream.writer.add_permits(1);
    });
    assert_eq!(written, Written::Undecided);
    assert!(stream.reached().is_empty());
    assert!(!stream.closed());
    drop(controller);
}

/// A decision the watch takes again and finds refused stops a waiting batch, although nothing
/// the poll reads has moved: a clock stepped forward ends a decision that way.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_batch_the_decision_no_longer_allows_is_not_written() {
    let temp = kr_ipc::testing::TempHost::create();
    let controller = super::super::tests::daemon(&temp).await;
    let stream = HeldStream::new(false);
    let output = output(&controller, &stream);
    let frame = batch();

    let allowed = AtomicBool::new(true);
    let redecide = || allowed.load(Ordering::Acquire);
    let relaying = Relaying {
        grant: decided_now(&controller),
        redecide: &redecide,
    };
    let (written, ()) = tokio::join!(ends(output.write(&frame, &[], Some(relaying))), async {
        stream.waited(1).await;
        allowed.store(false, Ordering::Release);
    });
    assert_eq!(written, Written::Undecided);
    assert!(stream.reached().is_empty());
    drop(controller);
}

/// A batch whose decision runs out at a moment in UTC is not written once another decision
/// has read a clock past that moment, although the epoch has not moved and the wall clock
/// the boundary reads may be behind: the floor that decision raised is read at every attempt.
/// Whether the batch waited for the writer, or had started and waited for the peer.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_batch_is_not_written_once_the_floor_passes_its_decision() {
    for peer_stops_reading in [false, true] {
        let temp = kr_ipc::testing::TempHost::create();
        let controller = super::super::tests::daemon(&temp).await;
        let stream = HeldStream::new(peer_stops_reading);
        let output = output(&controller, &stream);
        let frame = batch();
        if peer_stops_reading {
            stream.writer.add_permits(1);
        }
        let (lasting, lasting_record) = super::super::tests::granted(
            kr_protocol::grant::GrantExpiry::Never,
            controller.policy().authority_revision(),
        );
        let lapses_at_ms = kr_ipc::now_ms().get() + 60 * 60 * 1000;

        let redecide = || true;
        let relaying = Relaying {
            grant: RelayGrant {
                epoch: controller.authority_epoch(),
                until: None,
                lapses_at_ms: Some(lapses_at_ms),
                under: Vec::new(),
                privacy_generation: None,
            },
            redecide: &redecide,
        };
        let (written, ()) = tokio::join!(ends(output.write(&frame, &[], Some(relaying))), async {
            stream.waited(if peer_stops_reading { 2 } else { 1 }).await;
            // Another request is decided at a reading past the moment, which raises the floor.
            controller
                .decide_for_device(
                    &lasting,
                    &lasting_record,
                    super::super::tests::listing(&temp, lapses_at_ms + 1),
                )
                .expect("a grant that does not expire");
            if peer_stops_reading {
                stream.room.as_ref().expect("a slow peer").add_permits(1);
            } else {
                stream.writer.add_permits(1);
            }
        });
        if peer_stops_reading {
            assert_eq!(written, Written::Withdrawn);
            assert_eq!(stream.reached(), vec![Reached::Part]);
            assert!(stream.closed());
        } else {
            assert_eq!(written, Written::Undecided);
            assert!(stream.reached().is_empty());
            assert!(!stream.closed());
        }
        drop(controller);
    }
}

/// Records a paired device whose grant runs out at `expiry`, and returns the grant's identifier.
fn a_paired_device(
    controller: &Controller,
    expiry: kr_protocol::grant::GrantExpiry,
) -> kr_protocol::ids::GrantId {
    let (grant, _) = super::super::tests::granted(expiry, controller.policy().authority_revision());
    let record = crate::service::net::devices::DeviceRecord {
        device_id: grant.recipient_device_id,
        endpoint_id: kr_protocol::scalars::EndpointKey::from_bytes([7; 32]),
        device_key_revision: kr_protocol::ids::DeviceKeyRevision::new(1),
        authorisation: kr_protocol::scalars::AuthorisationKey::from_bytes([8; 32]),
        stored_envelope: None,
        notification_preview: None,
        device_name: kr_protocol::pairing::DeviceName::new("A phone").expect("a name"),
        platform: kr_protocol::pairing::DevicePlatform::Ios,
        grant: grant.clone(),
        paired_at_ms: kr_protocol::scalars::TimestampMs::new(1),
        revoked_at_ms: None,
        committed_invitation_id: None,
        expired_at_ms: None,
    };
    controller
        .devices()
        .commit(&record)
        .expect("the device is recorded");
    grant.grant_id
}

/// A floor raised while the policy's lock is held stops a batch as surely as one a device's
/// decision raised. A workflow's grant that runs out at the moment the batch's decision does is
/// refused at a reading past it, and the lock is then held while that refusal's write waits for
/// storage. The batch is not written, whether it waited for the writer or had started and
/// waited for the peer.
///
/// The store is held until the batch's write has returned, and the decision's write waits for
/// it that long, so the lock is held throughout: a write that took the lock could not return
/// within its bound, and the lock is still held when it has.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_batch_is_not_written_once_a_floor_raised_under_the_lock_passes_its_decision() {
    use kr_automation::authority::AuthoritySource as _;

    for peer_stops_reading in [false, true] {
        let temp = kr_ipc::testing::TempHost::create();
        // On clocks the test moves by hand: the grant runs out only at the reading the
        // decision below is given, however long the runner takes between two steps.
        let (_continuous, wall, clocks) = super::super::tests::manual_clocks();
        let controller = super::super::tests::daemon_on(&temp, clocks).await;
        controller
            .sharing()
            .grants()
            .wait_for_storage_up_to(WAIT_BOUND * 4)
            .expect("the store waits as long as the test holds it");
        let stream = HeldStream::new(peer_stops_reading);
        let output = output(&controller, &stream);
        let frame = batch();
        if peer_stops_reading {
            stream.writer.add_permits(1);
        }
        let now = wall.load(Ordering::SeqCst);
        let lapses_at_ms = now + 60 * 60 * 1000;
        let grant_id = a_paired_device(
            &controller,
            kr_protocol::grant::GrantExpiry::At {
                expires_at_ms: kr_protocol::scalars::TimestampMs::new(lapses_at_ms),
            },
        );
        let grants = crate::automation::HostGrants::for_daemon(&controller);
        // The grant's anchor in this boot is taken the first time anything asks, which writes;
        // it is asked here, before storage is held, so the decision below waits only on the
        // floor's write.
        grants
            .grant(grant_id, now)
            .expect("the grant stands before it runs out");

        // Another writer holds storage, so the write that decision owes waits with the lock
        // held.
        let storage = rusqlite::Connection::open(temp.environment().registry_database())
            .expect("opens the registry");
        storage
            .execute_batch("BEGIN IMMEDIATE;")
            .expect("storage is held");

        let redecide = || true;
        let relaying = Relaying {
            grant: RelayGrant {
                epoch: controller.authority_epoch(),
                until: None,
                lapses_at_ms: Some(lapses_at_ms),
                under: Vec::new(),
                privacy_generation: None,
            },
            redecide: &redecide,
        };
        let mut deciding = None;
        // Longer than the helper below may take to let the batch go, and far shorter than the
        // decision's write waits for the store.
        let written = async {
            tokio::time::timeout(WAIT_BOUND * 2, output.write(&frame, &[], Some(relaying)))
                .await
                .unwrap_or_else(|_| {
                    panic!(
                        "the batch's write did not return while the decision held the \
                         policy's lock"
                    )
                })
        };
        let (written, ()) = tokio::join!(written, async {
            stream.waited(if peer_stops_reading { 2 } else { 1 }).await;
            deciding = Some(std::thread::spawn(move || {
                grants.grant(grant_id, lapses_at_ms + 1)
            }));
            // What the write decides from is the floor that decision raises, and the decision
            // holds the policy's lock while its write waits for storage. The batch is released
            // once both hold; the lock alone can be taken before the floor moves.
            tokio::time::timeout(WAIT_BOUND, async {
                while controller.utc_floor().get() <= lapses_at_ms
                    || controller.policy.try_lock().is_ok()
                {
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
            })
            .await
            .unwrap_or_else(|_| {
                panic!(
                    "the decision did not raise the floor and hold the lock within \
                     {WAIT_BOUND:?}"
                )
            });
            if peer_stops_reading {
                stream.room.as_ref().expect("a slow peer").add_permits(1);
            } else {
                stream.writer.add_permits(1);
            }
        });
        // The write has returned, and the decision still holds the lock it held before the
        // batch was let go: the write never took it.
        assert!(
            controller.policy.try_lock().is_err(),
            "the decision still holds the policy's lock"
        );
        let deciding = deciding.expect("the workflow's grant was decided");
        assert!(
            !deciding.is_finished(),
            "the decision is still waiting for the store"
        );
        storage.execute_batch("ROLLBACK;").expect("storage is free");
        let _ = deciding.join();
        if peer_stops_reading {
            assert_eq!(written, Written::Withdrawn);
            assert_eq!(stream.reached(), vec![Reached::Part]);
            assert!(stream.closed());
        } else {
            assert_eq!(written, Written::Undecided);
            assert!(stream.reached().is_empty());
            assert!(!stream.closed());
        }
        drop(controller);
    }
}

/// A moment in UTC the boundary reads for itself stays read. A grant runs out while its batch
/// waits and nothing but the boundary reads the clock; the floor that reading raised is written
/// down by the next step that may write, and a decision after the wall clock was wound back,
/// on this connection or on another after a restart, finds the grant run out.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_moment_the_boundary_reads_holds_for_every_later_decision() {
    let temp = kr_ipc::testing::TempHost::create();
    let (_continuous, wall, clocks) = super::super::tests::manual_clocks();
    let controller = super::super::tests::daemon_on(&temp, clocks).await;
    let stream = HeldStream::new(false);
    let output = output(&controller, &stream);
    let frame = batch();
    let lapses_at_ms = wall.load(Ordering::SeqCst) + 200;
    let (expiring, expiring_record) = super::super::tests::granted(
        kr_protocol::grant::GrantExpiry::At {
            expires_at_ms: kr_protocol::scalars::TimestampMs::new(lapses_at_ms),
        },
        controller.policy().authority_revision(),
    );

    let redecide = || true;
    let relaying = Relaying {
        grant: RelayGrant {
            epoch: controller.authority_epoch(),
            until: None,
            lapses_at_ms: Some(lapses_at_ms),
            under: Vec::new(),
            privacy_generation: None,
        },
        redecide: &redecide,
    };
    let (written, ()) = tokio::join!(ends(output.write(&frame, &[], Some(relaying))), async {
        stream.waited(1).await;
        // Nothing but the boundary reads the wall clock from here.
        wall.store(lapses_at_ms + 200, Ordering::SeqCst);
        stream.writer.add_permits(1);
    });
    assert_eq!(written, Written::Undecided);
    assert!(stream.reached().is_empty());

    // What the relay and the record task do outside the poll.
    controller.settle_floor();
    assert!(
        super::super::tests::written_floor(&controller) >= lapses_at_ms,
        "the moment the boundary read is written down"
    );
    let wound_back = super::super::tests::listing(&temp, lapses_at_ms - 60_000);
    let refused = controller
        .decide_for_device(&expiring, &expiring_record, wound_back.clone())
        .expect_err("the moment the boundary read holds for the retry");
    assert!(
        matches!(
            refused,
            crate::config::ceilings::CeilingRefusal::Refused(
                crate::grants::Refusal::Expired { .. }
            )
        ),
        "{refused:?}"
    );

    drop(output);
    drop(controller);
    let controller = super::super::tests::daemon(&temp).await;
    controller
        .decide_for_device(&expiring, &expiring_record, wound_back)
        .expect_err("and for another connection after a restart");
    drop(controller);
}

/// KR-REQ-24.15: an offline bound the boundary finds run out on the continuous clock stops the
/// batch, and the boundary writes nothing itself: it owes the record of the time the bound has
/// spent, and the step outside the poll that settles the floor writes it down.
///
/// It shows the revalidation after a wake: an answer that was decided before a gap in which
/// nothing ran is not written after it, because the write reads the continuous clock again at
/// each poll and the answer holds only the bound's deadline across the gap.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_bound_the_boundary_finds_run_out_is_written_down_outside_the_poll() {
    let temp = kr_ipc::testing::TempHost::create();
    let (continuous, wall, clocks) = super::super::tests::manual_clocks();
    let controller = super::super::tests::daemon_on(&temp, clocks).await;
    let stream = HeldStream::new(false);
    let output = output(&controller, &stream);
    let frame = batch();
    let synchronised = wall.load(Ordering::SeqCst);
    controller
        .update_policy(|policy| {
            policy.set_offline_validity(Some(kr_protocol::sharing::OfflineValidityPolicy {
                maximum_offline_ms: DurationMs::new(200),
                last_synchronised_at_ms: Nullable::some(kr_protocol::scalars::TimestampMs::new(
                    synchronised,
                )),
            }));
        })
        .expect("the owner's choice is recorded");
    let (lasting, lasting_record) = super::super::tests::granted(
        kr_protocol::grant::GrantExpiry::Never,
        controller.policy().authority_revision(),
    );
    let decision = controller
        .decide_for_device(
            &lasting,
            &lasting_record,
            super::super::tests::listing(&temp, synchronised),
        )
        .expect("inside the bound");
    let recorded = |controller: &Controller| {
        controller
            .devices()
            .offline_anchor_for(synchronised, &controller.boot_identity)
            .expect("reads the record")
            .expect("the bound's time is recorded")
            .0
            .elapsed_ms
    };

    let redecide = || true;
    let relaying = Relaying {
        grant: RelayGrant {
            epoch: controller.authority_epoch(),
            until: decision
                .decided
                .permitted
                .offline
                .as_ref()
                .and_then(crate::grants::policy::HeldBound::continuous_deadline),
            lapses_at_ms: None,
            under: Vec::new(),
            privacy_generation: None,
        },
        redecide: &redecide,
    };
    let (written, ()) = tokio::join!(ends(output.write(&frame, &[], Some(relaying))), async {
        stream.waited(1).await;
        continuous.advance(Duration::from_millis(400));
        stream.writer.add_permits(1);
    });
    assert_eq!(written, Written::Undecided);
    assert!(stream.reached().is_empty());
    assert!(
        recorded(&controller) < 200,
        "the boundary wrote nothing itself"
    );

    // What the relay and the record task do outside the poll.
    controller.settle_floor();
    assert!(
        recorded(&controller) > 200,
        "the time the bound has spent is written down"
    );
    drop(output);
    drop(controller);
}

/// A recording of every frame a connection hands its stream, each after the stream's own check.
#[derive(Debug, Default)]
pub(super) struct Recording(std::sync::Mutex<Vec<ControlFrame>>);

impl Recording {
    pub(super) fn frames(&self) -> Vec<ControlFrame> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

impl FrameSink for Arc<Recording> {
    fn send_while<'a>(
        &'a self,
        frame: &'a ControlFrame,
        admits: kr_transport::codec::Admission<'a>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = kr_transport::Result<bool>> + Send + 'a>>
    {
        Box::pin(async move {
            Ok(admits(&mut || {
                self.0
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(frame.clone());
            }))
        })
    }

    fn close(&self) {}
}

/// The record of the paired device a grant was issued to.
pub(super) fn record_for(
    grant: &kr_protocol::grant::Grant,
) -> crate::service::net::devices::DeviceRecord {
    crate::service::net::devices::DeviceRecord {
        device_id: grant.recipient_device_id,
        endpoint_id: kr_protocol::scalars::EndpointKey::from_bytes([7; 32]),
        device_key_revision: kr_protocol::ids::DeviceKeyRevision::new(1),
        authorisation: kr_protocol::scalars::AuthorisationKey::from_bytes([8; 32]),
        stored_envelope: None,
        notification_preview: None,
        device_name: kr_protocol::pairing::DeviceName::new("A phone").expect("a name"),
        platform: kr_protocol::pairing::DevicePlatform::Ios,
        grant: grant.clone(),
        paired_at_ms: kr_protocol::scalars::TimestampMs::new(1),
        revoked_at_ms: None,
        committed_invitation_id: None,
        expired_at_ms: None,
    }
}

/// A member device of a new organisation named by `byte`, bound to a lease installed at `now`,
/// and its grant and a connection of its own, with that connection's decision of a session
/// listing.
fn member(
    controller: &Arc<Controller>,
    byte: u8,
    now: u64,
) -> (
    TestOrganisation,
    kr_protocol::grant::Grant,
    super::RemoteConnection,
    super::decision::Asked,
) {
    let organisation = TestOrganisation::new(byte, now - 60 * 60 * 1000);
    let (grant, _) = super::super::tests::leased_member(controller, &organisation, now);
    let connection = super::RemoteConnection::for_test(controller, record_for(&grant));
    let asked = connection
        .ask(None, Method::SessionList.entry(), false)
        .expect("the lease answers for the member's grant");
    (organisation, grant, connection, asked)
}

/// Whether the cell still publishes the snapshot that `bound` was decided under, read now, and it
/// still holds.
fn holds_as_decided(
    bound: &HeldBound,
    now: kr_transport::clock::ContinuousInstant,
    utc_ms: u64,
) -> Stands {
    bound.holds_as_decided_in(&bound.published(), now, utc_ms)
}

/// Runs the frame gate's check of `under` by `judge` on a thread of its own, and fails the test
/// when it has not answered within [`WAIT_BOUND`].
fn gate(
    controller: &Arc<Controller>,
    under: &[HeldBound],
    judge: fn(&HeldBound, kr_transport::clock::ContinuousInstant, u64) -> Stands,
) -> bool {
    let (answer, answered) = std::sync::mpsc::channel();
    let controller = Arc::clone(controller);
    let under = under.to_vec();
    std::thread::spawn(move || {
        let _ = answer.send(super::output::bounds_hold(&controller, &under, judge));
    });
    answered
        .recv_timeout(WAIT_BOUND)
        .expect("the gate answers without waiting")
}

/// A frame gate reads one snapshot of each bound, and never waits for the writer publishing the
/// next. With a lease's renewal stopped after its snapshot is built and before the swap, and the
/// first lease's end passed meanwhile, the gate reads the snapshot in force, which has ended;
/// stopped after the swap, it reads the renewal, which continues the lease's run. The writer
/// holds the policy's lock throughout, and the store is held with every write made to wait an
/// hour for it, so a gate that took the lock or called the store could not answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_frame_gate_reads_one_snapshot_and_never_waits_for_its_writer() {
    let temp = kr_ipc::testing::TempHost::create();
    let (continuous, wall, clocks) = super::super::tests::manual_clocks();
    // The daemon's own first passes are over before the case moves the continuous clock: one that
    // came after would raise the host's floor past the renewal's end.
    let controller = super::super::tests::daemon_on_clocks_to_move(&temp, clocks).await;
    let now = wall.load(Ordering::SeqCst);
    let (organisation, grant, _connection, asked) = member(&controller, 0x41, now);
    let under = asked.decision.bounds();
    assert!(
        gate(&controller, &under, HeldBound::stands_at),
        "the lease holds"
    );

    // A minute on, while the lease holds, a renewal is presented: it ends a minute later.
    continuous.advance(Duration::from_secs(60));
    let (built, stopped) = std::sync::mpsc::channel();
    let (swap, swapping) = std::sync::mpsc::channel::<()>();
    let (swapped, swap_seen) = std::sync::mpsc::channel();
    let (finish, finishing) = std::sync::mpsc::channel::<()>();
    let writer = {
        let controller = Arc::clone(&controller);
        let grant = grant.clone();
        std::thread::spawn(move || {
            crate::grants::policy::publishing::stop_before_the_swap(move || {
                let _ = built.send(());
                let _ = swapping.recv();
            });
            crate::grants::policy::publishing::stop_after_the_swap(move || {
                let _ = swapped.send(());
                let _ = finishing.recv();
            });
            super::super::tests::renew_member(
                &controller,
                &organisation,
                &grant,
                now + 1_000,
                &[ActionRight::SessionView],
            )
        })
    };
    stopped
        .recv_timeout(WAIT_BOUND)
        .expect("the renewal built its snapshot");
    // Past the first lease's end and inside the renewal's, with the renewal not yet swapped in.
    continuous.advance(Duration::from_secs(14 * 60 + 30));
    controller
        .sharing()
        .grants()
        .wait_for_storage_up_to(Duration::from_secs(3_600))
        .expect("every write waits an hour for the store");
    let storage = rusqlite::Connection::open(temp.environment().registry_database())
        .expect("opens the registry");
    storage
        .execute_batch("BEGIN IMMEDIATE;")
        .expect("storage is held");

    assert!(
        !gate(&controller, &under, HeldBound::stands_at),
        "before the swap the gate reads the snapshot in force, which has ended"
    );
    swap.send(()).expect("the writer waits");
    swap_seen
        .recv_timeout(WAIT_BOUND)
        .expect("the renewal swapped its snapshot in");
    assert!(
        gate(&controller, &under, HeldBound::stands_at),
        "after the swap it reads the renewal"
    );
    assert!(
        !gate(&controller, &under, holds_as_decided),
        "and a batch decided under the old snapshot is decided again"
    );
    finish.send(()).expect("the writer waits");
    storage.execute_batch("ROLLBACK;").expect("storage is free");
    writer
        .join()
        .expect("the writer ends")
        .expect("the renewal is written down")
        .expect("the renewal installs");
    drop(controller);
}

/// A response is written under the lease its request was decided under, as the lease stands
/// when it is written. Held at the writer past the lease's end on the continuous clock, it is not
/// written, and the connection stands, because the grant has not lapsed. A renewal published
/// before that end lets it go.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_response_is_written_under_its_lease_as_it_stands() {
    for renewed in [false, true] {
        let temp = kr_ipc::testing::TempHost::create();
        let (continuous, wall, clocks) = super::super::tests::manual_clocks();
        let controller = super::super::tests::daemon_on(&temp, clocks).await;
        let now = wall.load(Ordering::SeqCst);
        let (organisation, grant, _connection, asked) = member(&controller, 0x42, now);
        let under = asked.decision.bounds();
        if renewed {
            continuous.advance(Duration::from_secs(60));
            super::super::tests::renew_member(
                &controller,
                &organisation,
                &grant,
                now + 60_000,
                &[ActionRight::SessionView],
            )
            .expect("written down")
            .expect("the renewal installs");
        }
        let stream = HeldStream::new(false);
        let output = output(&controller, &stream);
        let frame = batch();
        let (written, ()) = tokio::join!(output.write(&frame, &under, None), async {
            stream.waited(1).await;
            // Fifteen and a half minutes after the first lease: past its end, and inside the
            // renewal's.
            continuous.advance(Duration::from_secs(if renewed {
                14 * 60 + 30
            } else {
                15 * 60 + 30
            }));
            stream.writer.add_permits(1);
        });
        if renewed {
            assert_eq!(written, Written::Sent, "the renewal lets it go");
            assert_eq!(stream.reached(), vec![Reached::Whole]);
        } else {
            assert_eq!(written, Written::Undecided, "past the lease's end");
            assert!(stream.reached().is_empty());
            assert!(!stream.closed(), "the connection stands");
            assert!(output.authority.has_time_left(), "the grant has not lapsed");
        }
        drop(controller);
    }
}

/// A response is not written once this host's reading of UTC reaches its lease's signed expiry,
/// although the lease's continuous deadline is ahead, and the floor that reading raised is
/// owed its record. With the floor short of the expiry, it goes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_response_is_not_written_once_the_floor_reaches_its_leases_expiry() {
    for reached in [false, true] {
        let temp = kr_ipc::testing::TempHost::create();
        let (_continuous, wall, clocks) = super::super::tests::manual_clocks();
        let controller = super::super::tests::daemon_on(&temp, clocks).await;
        let now = wall.load(Ordering::SeqCst);
        let (_organisation, _grant, _connection, asked) = member(&controller, 0x43, now);
        let under = asked.decision.bounds();
        let expires_at_ms = under[0].utc_deadline_ms().expect("a signed expiry");
        let stream = HeldStream::new(false);
        let output = output(&controller, &stream);
        let frame = batch();
        let (written, ()) = tokio::join!(output.write(&frame, &under, None), async {
            stream.waited(1).await;
            controller.utc_floor().observe(if reached {
                expires_at_ms
            } else {
                expires_at_ms - 1
            });
            stream.writer.add_permits(1);
        });
        if reached {
            assert_eq!(written, Written::Undecided);
            assert!(stream.reached().is_empty());
            assert!(
                controller.utc_floor().is_owed(),
                "the lapse is owed its record"
            );
        } else {
            assert_eq!(written, Written::Sent);
            assert!(!controller.utc_floor().is_owed());
        }
        drop(controller);
    }
}

/// A relayed batch is held to the snapshot its decision loaded: a publication in the lease's
/// cell has the batch decided again, although nothing ended and the epoch did not move. With
/// nothing published, it goes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_relayed_batch_is_decided_again_once_its_lease_publishes_anew() {
    for published in [false, true] {
        let temp = kr_ipc::testing::TempHost::create();
        let (_continuous, wall, clocks) = super::super::tests::manual_clocks();
        let controller = super::super::tests::daemon_on(&temp, clocks).await;
        let now = wall.load(Ordering::SeqCst);
        let (organisation, grant, _connection, asked) = member(&controller, 0x44, now);
        let cell = super::super::tests::member_cell(&controller, &organisation, &grant);
        let stream = HeldStream::new(false);
        let output = output(&controller, &stream);
        let frame = batch();
        let redecide = || true;
        let relaying = Relaying {
            grant: RelayGrant {
                epoch: controller.authority_epoch(),
                until: None,
                lapses_at_ms: None,
                under: asked.decision.bounds(),
                privacy_generation: None,
            },
            redecide: &redecide,
        };
        let (written, ()) = tokio::join!(ends(output.write(&frame, &[], Some(relaying))), async {
            stream.waited(1).await;
            if published {
                let held = cell.load();
                cell.publish(
                    held.identity,
                    held.continuous_deadline,
                    held.utc_deadline_ms.map(|end| end + 60_000),
                    false,
                    true,
                );
            }
            stream.writer.add_permits(1);
        });
        assert_eq!(
            written,
            if published {
                Written::Undecided
            } else {
                Written::Sent
            }
        );
        drop(controller);
    }
}

/// What is cut from a decision ends by the earliest of every bound it was decided under, on
/// both clocks: the lease's continuous deadline, and its signed expiry converted at this host's
/// reading of UTC, so a request decided a second before the lease's expiry is bounded a second
/// out. Once one has passed, the request is decided again and refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_copy_ends_by_the_earliest_bound_it_was_decided_under() {
    let temp = kr_ipc::testing::TempHost::create();
    let (_continuous, wall, clocks) = super::super::tests::manual_clocks();
    let controller = super::super::tests::daemon_on(&temp, clocks).await;
    let now = wall.load(Ordering::SeqCst);
    let (_organisation, _grant, connection, asked) = member(&controller, 0x45, now);
    let lease = asked.decision.bounds()[0].clone();
    assert_eq!(
        connection.authority_until(&asked).expect("in force"),
        lease.continuous_deadline(),
        "with UTC far from the expiry, the lease's continuous deadline bounds it"
    );

    let expires_at_ms = lease.utc_deadline_ms().expect("a signed expiry");
    wall.store(expires_at_ms - 1_000, Ordering::SeqCst);
    let bound = controller
        .clock
        .now()
        .checked_add(Duration::from_millis(1_000))
        .expect("a second out");
    assert!(
        connection
            .authority_until(&asked)
            .expect("in force")
            .is_some_and(|until| until <= bound),
        "a second before the expiry, a second out at most"
    );

    wall.store(expires_at_ms, Ordering::SeqCst);
    let refused = connection
        .authority_until(&asked)
        .expect_err("the lease has run out in UTC");
    assert!(
        refused.message.contains("lease"),
        "decided again, and refused as the lease: {refused:?}"
    );
    drop(controller);
}

/// An answer whose lease ran out before it was written is answered with the refusal its
/// request is decided to now, and the connection stands. With the lease live, the answer itself
/// goes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_answer_whose_lease_ran_out_is_answered_with_its_refusal() {
    for lapsed in [false, true] {
        let temp = kr_ipc::testing::TempHost::create();
        let (continuous, wall, clocks) = super::super::tests::manual_clocks();
        let controller = super::super::tests::daemon_on(&temp, clocks).await;
        let now = wall.load(Ordering::SeqCst);
        let (_organisation, grant, _connection, _asked) = member(&controller, 0x46, now);
        let recording = Arc::new(Recording::default());
        let connection = super::RemoteConnection::for_test_writing_to(
            &controller,
            record_for(&grant),
            Box::new(Arc::clone(&recording)),
        );
        let answered = connection
            .answer_now(ControlFrame::Request(kr_protocol::envelope::Request {
                request_id: kr_protocol::ids::RequestId::new(1),
                method: Method::SessionList.into(),
                method_version: kr_protocol::method::MethodVersion::V1,
                params: kr_protocol::envelope::ParamsValue::from_typed(
                    &kr_protocol::session::SessionListParams {
                        environment_id: Nullable::null(),
                        include_closed: false,
                    },
                )
                .expect("encodes"),
            }))
            .await
            .expect("an answer");
        assert!(
            matches!(
                answered.frame(),
                ControlFrame::Response(kr_protocol::envelope::Response {
                    outcome: kr_protocol::envelope::Outcome::Ok(_),
                    ..
                })
            ),
            "the listing was answered: {:?}",
            answered.frame()
        );
        if lapsed {
            continuous.advance(Duration::from_secs(15 * 60 + 30));
        }
        assert!(
            connection.write_answer(connection.output(), answered).await,
            "the connection stands"
        );
        let written = recording.frames();
        assert_eq!(written.len(), 1, "one answer");
        match &written[0] {
            ControlFrame::Response(kr_protocol::envelope::Response {
                outcome: kr_protocol::envelope::Outcome::Error(refusal),
                ..
            }) => assert!(lapsed, "refused while the lease holds: {refusal:?}"),
            ControlFrame::Response(kr_protocol::envelope::Response {
                outcome: kr_protocol::envelope::Outcome::Ok(_),
                ..
            }) => assert!(!lapsed, "the listing went past the lease's end"),
            other => panic!("not an answer: {other:?}"),
        }
        drop(controller);
    }
}

/// KR-REQ-24.15: an answer held at the writer when the authority feed raises a refusal on remote
/// grants is not written when the writer comes free: nothing of it went, so the stream is whole and
/// the device is written the refusal instead. With the epoch moved by a change that touches nothing
/// the answer stood on, the answer itself goes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_answer_held_at_the_writer_is_not_written_once_a_feed_refusal_rises() {
    for refused in [false, true] {
        let temp = kr_ipc::testing::TempHost::create();
        let controller = super::super::tests::daemon(&temp).await;
        let stream = HeldStream::new(false);
        let connection = paired_connection_writing_to(
            &controller,
            64,
            &[ActionRight::SessionView],
            Box::new(Arc::clone(&stream)),
        );
        let answered = connection
            .answer_now(ControlFrame::Request(listing(1)))
            .await
            .expect("an answer");
        let (stands, ()) = tokio::join!(
            connection.write_answer(connection.output(), answered),
            async {
                stream.waited(1).await;
                if refused {
                    controller.raise_the_unverified_withdrawal_refusal().await;
                } else {
                    controller.advance_authority_epoch();
                }
                // The answer, and the refusal that replaces it when the answer is not written.
                stream.writer.add_permits(2);
            }
        );
        assert!(stands, "the connection stands");
        let frames = stream.frames();
        assert_eq!(frames.len(), 1, "one frame reached the peer: {frames:?}");
        match &frames[0] {
            ControlFrame::Response(kr_protocol::envelope::Response {
                outcome: kr_protocol::envelope::Outcome::Error(refusal),
                ..
            }) => {
                assert!(refused, "refused with nothing raised: {refusal:?}");
                assert_eq!(
                    refusal.code,
                    kr_protocol::error::ErrorCode::PermissionDenied
                );
            }
            ControlFrame::Response(kr_protocol::envelope::Response {
                outcome: kr_protocol::envelope::Outcome::Ok(_),
                ..
            }) => assert!(!refused, "the answer went past the refusal"),
            other => panic!("not an answer: {other:?}"),
        }
        drop(controller);
    }
}

/// An answer to an action that is held at the writer when the authority feed raises its refusal is
/// not written, and the device is not told the action was refused unless the answer says it was
/// not carried out. A fresh answer that is a result, a transient failure or a word that the outcome
/// is unknown, or a receipt that does not say the action was refused or rejected, leaves it open
/// that the action took effect, and the device is told its outcome is unknown; a refusal of the
/// action and a receipt that says it was refused or rejected are replaced by the refusal. An answer
/// kept from an earlier submission is told as unknown whatever it was, so that a device that may
/// not read it learns nothing from the difference. The answer to a read is replaced by the refusal
/// whatever it is.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refusal_made_after_an_answer_is_told_by_what_the_answer_leaves_open() {
    use kr_protocol::envelope::{Outcome, ParamsValue, Response};
    use kr_protocol::error::{ErrorCode, ProtocolError};
    use kr_protocol::receipt::ReceiptState;

    /// What a row's answer is the answer to.
    #[derive(Clone, Copy)]
    enum To {
        Action,
        Kept,
        Read,
    }

    let receipt = |state: ReceiptState| {
        let held = kr_protocol::receipt::Receipt {
            action_id: kr_protocol::ids::ActionId::new(kr_ipc::new_uuid()),
            actor_id: ActorId::new("device:a-phone").expect("an actor"),
            method: Method::SessionRename.into(),
            method_version: kr_protocol::method::MethodVersion::V1,
            revision: kr_protocol::scalars::U64::new(1),
            state,
            reason: Nullable::null(),
            payload_digest: kr_protocol::scalars::Digest256::from_bytes([1; 32]),
            accepted_deadline_ms: Nullable::null(),
            error: Nullable::null(),
            error_withheld: false,
            updated_at_ms: kr_protocol::scalars::TimestampMs::new(1),
        };
        ControlFrame::Receipt(Box::new(kr_protocol::receipt::ReceiptResponse {
            request_id: kr_protocol::ids::RequestId::new(1),
            receipt: held,
        }))
    };
    let error = |code: ErrorCode| {
        ControlFrame::Response(Response {
            request_id: kr_protocol::ids::RequestId::new(1),
            outcome: Outcome::Error(ProtocolError::new(code, "the worker's words")),
        })
    };
    let result = ControlFrame::Response(Response {
        request_id: kr_protocol::ids::RequestId::new(1),
        outcome: Outcome::Ok(ParamsValue::empty()),
    });
    // The answer, what it answers, and the code the device is told.
    let table = [
        (result.clone(), To::Action, ErrorCode::OutcomeUnknown),
        (
            error(ErrorCode::ResourceUnavailable),
            To::Action,
            ErrorCode::OutcomeUnknown,
        ),
        (
            error(ErrorCode::OutcomeUnknown),
            To::Action,
            ErrorCode::OutcomeUnknown,
        ),
        (
            error(ErrorCode::DraftConflict),
            To::Action,
            ErrorCode::PermissionDenied,
        ),
        (
            receipt(ReceiptState::Received),
            To::Action,
            ErrorCode::OutcomeUnknown,
        ),
        (
            receipt(ReceiptState::Accepted),
            To::Action,
            ErrorCode::OutcomeUnknown,
        ),
        (
            receipt(ReceiptState::Dispatching),
            To::Action,
            ErrorCode::OutcomeUnknown,
        ),
        (
            receipt(ReceiptState::Applied),
            To::Action,
            ErrorCode::OutcomeUnknown,
        ),
        (
            receipt(ReceiptState::Unknown),
            To::Action,
            ErrorCode::OutcomeUnknown,
        ),
        (
            receipt(ReceiptState::Refused),
            To::Action,
            ErrorCode::PermissionDenied,
        ),
        (
            receipt(ReceiptState::Rejected),
            To::Action,
            ErrorCode::PermissionDenied,
        ),
        (result.clone(), To::Kept, ErrorCode::OutcomeUnknown),
        (
            error(ErrorCode::DraftConflict),
            To::Kept,
            ErrorCode::OutcomeUnknown,
        ),
        (
            receipt(ReceiptState::Refused),
            To::Kept,
            ErrorCode::OutcomeUnknown,
        ),
        (result, To::Read, ErrorCode::PermissionDenied),
        (
            error(ErrorCode::ResourceUnavailable),
            To::Read,
            ErrorCode::PermissionDenied,
        ),
    ];

    let temp = kr_ipc::testing::TempHost::create();
    let controller = super::super::tests::daemon(&temp).await;
    let (connection, recording) = paired_connection(
        &controller,
        66,
        &[ActionRight::SessionView, ActionRight::SessionRename],
    );
    let session_id = kr_protocol::ids::SessionId::new(kr_ipc::new_uuid());
    let action = connection
        .ask(Some(session_id), Method::SessionRename.entry(), false)
        .expect("the action is decided");
    let kept = connection
        .may_read_receipts(
            Some(session_id),
            Method::SessionRename,
            &action.acting,
            connection
                .admitted_at()
                .await
                .expect("the connection is admitted"),
        )
        .expect("the read of its receipt is decided");
    let read = connection
        .ask(Some(session_id), Method::SessionRead.entry(), false)
        .expect("the read is decided");
    controller.raise_the_unverified_withdrawal_refusal().await;
    for (answer, to, told) in table {
        let asked = match to {
            To::Action => action.clone(),
            To::Kept => kept.clone(),
            To::Read => read.clone(),
        };
        assert!(
            connection
                .write_answer(
                    connection.output(),
                    super::decision::Answered {
                        frame: answer.clone(),
                        asked: Some(asked),
                    }
                )
                .await,
            "the connection stands"
        );
        let frames = recording.frames();
        let Some(ControlFrame::Response(Response {
            outcome: Outcome::Error(refusal),
            ..
        })) = frames.last()
        else {
            panic!("the answer was written past the refusal: {frames:?}");
        };
        assert_eq!(refusal.code, told, "{answer:?}");
        if told == ErrorCode::OutcomeUnknown {
            assert_eq!(refusal.message, super::outcome_not_shown().message);
        }
    }
    drop(controller);
}

/// KR-REQ-09.09: the answer recorded for a paired device's key registration is what an earlier
/// attempt of the action produced, and it is given again as that however it is found: by the first
/// lookup, or by the second that finds an attempt which finished meanwhile. When the authority feed
/// raises a refusal before it is written, the device is told the outcome is unknown, and it is told
/// so whether the record holds the registration's result or its refusal, because a device that may
/// not be shown the record is not left to tell the one from the other.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_recorded_key_registration_is_told_as_unknown_when_a_feed_refusal_rises_before_it_is_written()
 {
    use kr_protocol::envelope::{MutationRequest, Outcome, ParamsValue, Response};
    use kr_protocol::error::ErrorCode;
    use kr_protocol::ids::{ActionId, DeviceKeyRevision, RequestId};
    use kr_protocol::method::MethodVersion;

    use crate::service::a_close_a_worker_never_answers as fake;

    for second_lookup in [false, true] {
        let world = fake::fake_worker(None).await;
        let controller = &world.controller;
        let (connection, recording) =
            paired_connection(controller, 77, &[ActionRight::SessionView]);
        let rotated = kr_crypto::keys::NotificationPreviewKeyPair::generate().expect("a key");
        // A registration that names another device is refused, and the refusal is recorded under
        // its action like a result is.
        let registration = MutationRequest {
            request_id: RequestId::new(81),
            method: Method::DevicePreviewKeyUpdate.into(),
            method_version: MethodVersion::V1,
            action_id: ActionId::new(kr_ipc::new_uuid()),
            grant_id: Nullable::null(),
            target: kr_protocol::envelope::ActionTarget::environment(world.environment_id),
            expected: ParamsValue::empty(),
            action_window_id: connection
                .windows
                .issue(connection.connection_id, controller.boot_epoch)
                .expect("a window")
                .action_window_id,
            requested_ttl_ms: DurationMs::new(30_000),
            params: ParamsValue::from_typed(&kr_protocol::sharing::DevicePreviewKeyUpdateParams {
                device_id: DeviceId::new(kr_ipc::new_uuid()),
                notification_preview: *rotated.public(),
                revision: DeviceKeyRevision::new(2),
            })
            .expect("encodes"),
        };
        let record_the_refusal = || async {
            controller
                .preview_key_update_action(
                    &connection.device.principal(),
                    &registration,
                    crate::authority::AdmittedMutation {
                        connection_id: connection.connection_id,
                        admitted_revision: controller.policy().authority_revision(),
                        deadline: controller
                            .continuous_now()
                            .checked_add(Duration::from_secs(30)),
                    },
                )
                .await
                .into_answer_for_test()
                .expect_err("a device registers only its own key");
        };
        let answered = if second_lookup {
            let (before, look_again) = controller.pause_before_the_second_retained_lookup();
            let (answered, ()) = tokio::join!(
                connection.answer_now(ControlFrame::Mutation(Box::new(registration.clone()))),
                async {
                    tokio::time::timeout(WAIT_BOUND, before)
                        .await
                        .expect("the registration reaches the place it is stopped at")
                        .expect("the pause is armed");
                    record_the_refusal().await;
                    look_again.send(()).expect("the registration goes on");
                }
            );
            answered
        } else {
            record_the_refusal().await;
            connection
                .answer_now(ControlFrame::Mutation(Box::new(registration.clone())))
                .await
        }
        .expect("the registration is answered");
        let ControlFrame::Response(Response {
            outcome: Outcome::Error(found),
            ..
        }) = answered.frame()
        else {
            panic!("the record holds a refusal: {:?}", answered.frame());
        };
        assert_eq!(
            found.code,
            ErrorCode::InvalidArgument,
            "the control: the recorded refusal is what is found"
        );

        controller.raise_the_unverified_withdrawal_refusal().await;
        assert!(
            connection.write_answer(connection.output(), answered).await,
            "the connection stands"
        );
        let frames = recording.frames();
        let Some(ControlFrame::Response(Response {
            outcome: Outcome::Error(told),
            ..
        })) = frames.last()
        else {
            panic!("the answer was written past the refusal: {frames:?}");
        };
        assert_eq!(told.code, ErrorCode::OutcomeUnknown, "{told:?}");
        assert_eq!(told.message, super::outcome_not_shown().message);
        world.serving.abort();
    }
}

/// An owner device's confirmation answer that this daemon kept is the answer to an action it took
/// part in, and is written as one kept from an earlier submission: when the authority feed raises
/// its refusal before it is written, the device is told the outcome is unknown whatever the answer
/// was.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_kept_owner_confirmation_answer_is_told_as_unknown_when_a_feed_refusal_rises_before_it_is_written()
 {
    use kr_protocol::envelope::{MutationRequest, Outcome, ParamsValue, Response};
    use kr_protocol::error::{ErrorCode, ProtocolError};
    use kr_protocol::ids::{ActionId, RequestId};
    use kr_protocol::method::MethodVersion;

    let temp = kr_ipc::testing::TempHost::create();
    let controller = super::super::tests::daemon(&temp).await;
    let (connection, recording) = paired_connection(
        &controller,
        78,
        &[ActionRight::SessionView, ActionRight::HostManage],
    );
    let request = MutationRequest {
        request_id: RequestId::new(82),
        method: Method::OwnerConfirmationRequest.into(),
        method_version: MethodVersion::V1,
        action_id: ActionId::new(kr_ipc::new_uuid()),
        grant_id: Nullable::null(),
        target: kr_protocol::envelope::ActionTarget::environment(temp.environment_id()),
        expected: ParamsValue::empty(),
        action_window_id: connection
            .windows
            .issue(connection.connection_id, controller.boot_epoch)
            .expect("a window")
            .action_window_id,
        requested_ttl_ms: DurationMs::new(30_000),
        params: ParamsValue::empty(),
    };
    // The answer this daemon kept is a refusal, which only a kept answer is told as unknown.
    let kept = ControlFrame::Response(Response {
        request_id: request.request_id,
        outcome: Outcome::Error(ProtocolError::new(
            ErrorCode::InvalidArgument,
            "the confirmation was refused",
        )),
    });
    let pending = connection
        .ask(None, Method::OwnerConfirmationPending.entry(), false)
        .expect("the challenges are read");
    let asked = connection
        .read_of_retained(
            Method::OwnerConfirmationRequest,
            &request,
            None,
            &pending.acting,
            connection
                .admitted_at()
                .await
                .expect("the connection is admitted"),
        )
        .expect("the read is decided")
        .expect("an owner confirmation's answer is decided");

    controller.raise_the_unverified_withdrawal_refusal().await;
    assert!(
        connection
            .write_answer(
                connection.output(),
                super::decision::Answered {
                    frame: kept,
                    asked: Some(asked),
                }
            )
            .await,
        "the connection stands"
    );
    let frames = recording.frames();
    let Some(ControlFrame::Response(Response {
        outcome: Outcome::Error(told),
        ..
    })) = frames.last()
    else {
        panic!("the answer was written past the refusal: {frames:?}");
    };
    assert_eq!(told.code, ErrorCode::OutcomeUnknown, "{told:?}");
    assert_eq!(told.message, super::outcome_not_shown().message);
    drop(controller);
}

/// KR-REQ-09.09: an answer kept from an earlier submission of an action passed the kept answer's
/// check, then waits for the stream, and is asked the standing that check asked again where its
/// bytes are handed to the transport. A fence this host comes to owe in that wait stops it: the
/// stored answer does not leave and the device is told the outcome is not shown. The control: with
/// no fence the same answer is written.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_kept_answer_that_waits_for_the_stream_is_not_written_when_a_fence_is_owed_in_the_wait() {
    use kr_protocol::envelope::{Outcome, ParamsValue, Response};
    use kr_protocol::error::ErrorCode;
    use kr_protocol::ids::RequestId;

    for owed in [false, true] {
        let temp = kr_ipc::testing::TempHost::create();
        let controller = super::super::tests::daemon(&temp).await;
        let stream = HeldStream::new(false);
        let connection = paired_connection_writing_to(
            &controller,
            67,
            &[ActionRight::SessionView, ActionRight::SessionRename],
            Box::new(Arc::clone(&stream)),
        );
        let session_id = kr_protocol::ids::SessionId::new(kr_ipc::new_uuid());
        let action = connection
            .ask(Some(session_id), Method::SessionRename.entry(), false)
            .expect("the action is decided");
        let kept = connection
            .may_read_receipts(
                Some(session_id),
                Method::SessionRename,
                &action.acting,
                connection
                    .admitted_at()
                    .await
                    .expect("the connection is admitted"),
            )
            .expect("the read of its receipt is decided");
        let answer = ControlFrame::Response(Response {
            request_id: RequestId::new(91),
            outcome: Outcome::Ok(ParamsValue::empty()),
        });
        let (stood, ()) = tokio::join!(
            connection.write_answer(
                connection.output(),
                super::decision::Answered {
                    frame: answer.clone(),
                    asked: Some(kept),
                }
            ),
            async {
                // The write waits for the stream's writer, which the peer has not freed.
                stream.waited(1).await;
                controller.hold_fence(owed);
                stream.writer.add_permits(2);
            }
        );
        controller.hold_fence(false);
        assert!(stood, "the connection stands");
        let frames = stream.frames();
        if owed {
            let [
                ControlFrame::Response(Response {
                    outcome: Outcome::Error(told),
                    ..
                }),
            ] = frames.as_slice()
            else {
                panic!("only the outcome that is not shown was written: {frames:?}");
            };
            assert_eq!(told.code, ErrorCode::OutcomeUnknown, "{told:?}");
            assert_eq!(told.message, super::outcome_not_shown().message);
        } else {
            assert_eq!(frames, [answer], "the kept answer was written");
        }
    }
}

/// KR-REQ-09.09: a reused identifier read from the route record passes the kept answer's check,
/// then waits for the stream, and is asked the standing that check asked again where its bytes are
/// handed to the transport. A fence this host comes to owe in that wait stops it: the conflict does
/// not go out, and the device is told the refusal of the check that failed, which is true because
/// the request had no effect of its own. The control: with no fence the conflict is written. The
/// record is found when a retained answer is looked up (the route names a session, or none) and,
/// where a copy of the request claims the route after that lookup found none, at the claim.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_reused_identifier_that_waits_for_the_stream_is_not_written_when_a_fence_is_owed_in_the_wait()
 {
    use kr_protocol::envelope::{Outcome, ParamsValue, Response};
    use kr_protocol::error::ErrorCode;
    use kr_protocol::ids::RequestId;
    use kr_protocol::method::Method;
    use kr_protocol::session::SessionCloseParams;

    use crate::service::a_read_that_meets_a_worker_on_its_way_out::{self as scripted, Scripted};

    for (routed_to_a_session, claimed_meanwhile) in [(true, false), (false, false), (true, true)] {
        for owed in [false, true] {
            let script = Scripted::new();
            let world = scripted::scripted(&script).await;
            let controller = &world.controller;
            let stream = HeldStream::new(false);
            let connection = super::RemoteConnection::for_test_writing_to(
                controller,
                super::tests::paired_with_every_right(controller, 93),
                Box::new(Arc::clone(&stream)),
            );
            let held = super::tests::device_mutation(
                &world,
                &connection,
                Method::AgentPromptSubmit,
                107,
                ParamsValue::empty(),
            );
            let claim_the_held_route = || async {
                connection
                    .claim_route(
                        &held,
                        routed_to_a_session.then_some(world.session_id),
                        connection
                            .admitted_at()
                            .await
                            .expect("the registration stands"),
                        &super::forwarding::OwnClaim::none(),
                    )
                    .is_ok()
            };
            let mut reused = held.clone();
            reused.request_id = RequestId::new(108);
            reused.params = ParamsValue::from_typed(&SessionCloseParams {
                session_id: world.session_id,
            })
            .expect("encodes");

            let answered = if claimed_meanwhile {
                // The request finds no route and is stopped before its effect; a copy claims the
                // route under the same identifier meanwhile.
                let (arrived, go) = controller.before_the_effect.arm();
                let (answered, ()) = tokio::join!(
                    connection.answer_now(ControlFrame::Mutation(Box::new(reused))),
                    async {
                        tokio::time::timeout(std::time::Duration::from_secs(30), arrived)
                            .await
                            .expect("the request reaches the place it is stopped at")
                            .expect("the pause is armed");
                        assert!(
                            claim_the_held_route().await,
                            "a copy claims the route of the identifier"
                        );
                        go.send(()).expect("the request goes on");
                    }
                );
                answered
            } else {
                assert!(
                    claim_the_held_route().await,
                    "the route holds the first request"
                );
                connection
                    .answer_now(ControlFrame::Mutation(Box::new(reused)))
                    .await
            }
            .expect("the request is answered");
            let (stood, ()) = tokio::join!(
                connection.write_answer(connection.output(), answered),
                async {
                    // The write waits for the stream's writer, which the peer has not freed.
                    stream.waited(1).await;
                    controller.hold_fence(owed);
                    stream.writer.add_permits(2);
                }
            );
            controller.hold_fence(false);
            assert!(stood, "the connection stands");
            let frames = stream.frames();
            let [ControlFrame::Response(Response { outcome, .. })] = frames.as_slice() else {
                panic!("one answer was written: {frames:?}");
            };
            let Outcome::Error(told) = outcome else {
                panic!("a refusal was written: {frames:?}");
            };
            let expected = if owed {
                ErrorCode::PermissionDenied
            } else {
                ErrorCode::IdConflict
            };
            assert_eq!(
                told.code, expected,
                "a route to a session: {routed_to_a_session}, claimed meanwhile: \
                 {claimed_meanwhile}, a fence owed: {owed}: {told:?}"
            );
            world.serving.abort();
        }
    }
}

/// KR-REQ-24.15: an answer decided before the feed removed this host is not written when the
/// connection's grant rests on the feed, as it is not for the other two refusals: the removal moves
/// no revision, so a decision taken before it names nothing that has changed. The device is written
/// the refusal. The control: a change of the epoch that refuses nothing leaves the answer to go.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_answer_decided_before_the_feed_removed_the_host_is_not_written_when_its_grant_rests_on_it()
 {
    for removed in [false, true] {
        let temp = kr_ipc::testing::TempHost::create();
        let controller = super::super::tests::daemon(&temp).await;
        // Personal grants rest on the feed while offline validity is bounded, and a bound that was
        // synchronised a moment ago holds throughout.
        controller
            .update_policy(|policy| {
                policy.set_offline_validity(Some(kr_protocol::sharing::OfflineValidityPolicy {
                    maximum_offline_ms: DurationMs::new(60 * 60 * 1000),
                    last_synchronised_at_ms: Nullable::some(
                        kr_protocol::scalars::TimestampMs::new(kr_ipc::now_ms().get()),
                    ),
                }));
            })
            .expect("the owner's choice is recorded");
        let stream = HeldStream::new(false);
        let connection = paired_connection_writing_to(
            &controller,
            65,
            &[ActionRight::SessionView],
            Box::new(Arc::clone(&stream)),
        );
        let answered = connection
            .answer_now(ControlFrame::Request(listing(1)))
            .await
            .expect("an answer");
        let (stands, ()) = tokio::join!(
            connection.write_answer(connection.output(), answered),
            async {
                stream.waited(1).await;
                if removed {
                    controller
                        .authority_feed_removed("https://feed.example")
                        .await
                        .expect("the removal is written down");
                } else {
                    controller.advance_authority_epoch();
                }
                // The answer, and the refusal that replaces it when the answer is not written.
                stream.writer.add_permits(2);
            }
        );
        assert!(stands, "the connection stands");
        let frames = stream.frames();
        assert_eq!(frames.len(), 1, "one frame reached the peer: {frames:?}");
        match &frames[0] {
            ControlFrame::Response(kr_protocol::envelope::Response {
                outcome: kr_protocol::envelope::Outcome::Error(refusal),
                ..
            }) => {
                assert!(removed, "refused with nothing removed: {refusal:?}");
                assert_eq!(
                    refusal.code,
                    kr_protocol::error::ErrorCode::PermissionDenied
                );
            }
            ControlFrame::Response(kr_protocol::envelope::Response {
                outcome: kr_protocol::envelope::Outcome::Ok(_),
                ..
            }) => assert!(!removed, "the answer went past the removal"),
            other => panic!("not an answer: {other:?}"),
        }
        drop(controller);
    }
}

/// A response decided under a lease that has ended is never written under a lease installed
/// after that end, which is a new run of the device's lease and can grant less: installed after
/// the end, a replacement that drops the right the response needed is not a narrowing the host
/// fences, so the response is decided again, and refused, instead. The control: a renewal
/// installed while the lease held continues its run and lets the response go.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_response_is_not_written_under_a_lease_installed_after_its_own_ended() {
    for renewed_in_time in [false, true] {
        let temp = kr_ipc::testing::TempHost::create();
        let (continuous, wall, clocks) = super::super::tests::manual_clocks();
        let controller = super::super::tests::daemon_on(&temp, clocks).await;
        let now = wall.load(Ordering::SeqCst);
        let (organisation, grant, _connection, _asked) = member(&controller, 0x47, now);
        let recording = Arc::new(Recording::default());
        let connection = super::RemoteConnection::for_test_writing_to(
            &controller,
            record_for(&grant),
            Box::new(Arc::clone(&recording)),
        );
        let answered = connection
            .answer_now(ControlFrame::Request(listing(1)))
            .await
            .expect("an answer");
        if renewed_in_time {
            continuous.advance(Duration::from_secs(60));
            super::super::tests::renew_member(
                &controller,
                &organisation,
                &grant,
                now + 60_000,
                &[ActionRight::SessionView],
            )
            .expect("written down")
            .expect("the renewal installs");
            continuous.advance(Duration::from_secs(14 * 60 + 30));
        } else {
            continuous.advance(Duration::from_secs(15 * 60 + 30));
            super::super::tests::renew_member(
                &controller,
                &organisation,
                &grant,
                now + 60_000,
                &[],
            )
            .expect("written down")
            .expect("the replacement installs");
        }
        assert!(
            connection.write_answer(connection.output(), answered).await,
            "the connection stands"
        );
        let written = recording.frames();
        assert_eq!(written.len(), 1, "one answer");
        match &written[0] {
            ControlFrame::Response(kr_protocol::envelope::Response {
                outcome: kr_protocol::envelope::Outcome::Error(refusal),
                ..
            }) => assert!(
                !renewed_in_time && refusal.message.contains("session.view"),
                "refused as the replacement decides: {refusal:?}"
            ),
            ControlFrame::Response(kr_protocol::envelope::Response {
                outcome: kr_protocol::envelope::Outcome::Ok(_),
                ..
            }) => assert!(
                renewed_in_time,
                "the listing went under a lease installed after its own ended"
            ),
            other => panic!("not an answer: {other:?}"),
        }
        drop(controller);
    }
}

/// KR-REQ-26.43: what the host measured about itself goes in a diagnostics answer only to the
/// decision the answer is written under, whichever decision it was read under. An answer read
/// under a decision that held `host.manage` and written under one that does not says the metrics
/// are withheld, as one written under the decision that holds it goes with the counts.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_diagnostics_answer_is_written_with_the_metrics_only_under_a_decision_that_manages_the_host()
 {
    use kr_protocol::metrics::{Adapter, HostMetrics, MetricOutcome};

    let temp = kr_ipc::testing::TempHost::create();
    let controller = super::super::tests::daemon(&temp).await;
    controller
        .metrics()
        .adapter_failed(Adapter::Codex, MetricOutcome::Unavailable);
    let (managing, kept_by_the_manager) = paired_connection(
        &controller,
        61,
        &[ActionRight::SessionView, ActionRight::HostManage],
    );
    let (viewing, kept_by_the_viewer) =
        paired_connection(&controller, 62, &[ActionRight::SessionView]);

    // The answer is read under the decision that holds the right, and carries the count.
    let read = managing
        .answer_now(ControlFrame::Request(diagnostics(1)))
        .await
        .expect("an answer");
    let frame = read.frame().clone();
    assert_eq!(
        failures_counted_in(&frame),
        Some(1),
        "the answer is read with the count"
    );

    for (connection, kept) in [
        (&managing, &kept_by_the_manager),
        (&viewing, &kept_by_the_viewer),
    ] {
        let asked = connection
            .ask(None, Method::HostDoctor.entry(), false)
            .expect("the grant admits the diagnostics");
        assert!(
            connection
                .write_answer(
                    connection.output(),
                    super::decision::Answered {
                        frame: frame.clone(),
                        asked: Some(asked),
                    }
                )
                .await,
            "the connection stands"
        );
        assert_eq!(kept.frames().len(), 1, "one answer");
    }
    assert_eq!(
        failures_counted_in(&kept_by_the_manager.frames()[0]),
        Some(1),
        "written under the decision that manages the host, the answer holds the count"
    );
    assert_eq!(
        metrics_in(&kept_by_the_viewer.frames()[0]),
        Some(HostMetrics::Withheld),
        "written under one that does not, it says the host withholds its metrics"
    );
    drop(controller);
}

/// A device paired with `actions`, under the endpoint and key `byte` makes, and a connection of its
/// own that records what it is written.
pub(super) fn paired_connection(
    controller: &Arc<Controller>,
    byte: u8,
    actions: &[ActionRight],
) -> (super::RemoteConnection, Arc<Recording>) {
    let recording = Arc::new(Recording::default());
    let connection =
        paired_connection_writing_to(controller, byte, actions, Box::new(Arc::clone(&recording)));
    (connection, recording)
}

/// As [`paired_connection`], writing to `sink`.
fn paired_connection_writing_to(
    controller: &Arc<Controller>,
    byte: u8,
    actions: &[ActionRight],
    sink: Box<dyn FrameSink>,
) -> super::RemoteConnection {
    paired_connection_expiring(
        controller,
        byte,
        actions,
        kr_protocol::grant::GrantExpiry::Never,
        sink,
    )
}

/// As [`paired_connection_writing_to`], with a pairing grant that `expiry` ends.
pub(super) fn paired_connection_expiring(
    controller: &Arc<Controller>,
    byte: u8,
    actions: &[ActionRight],
    expiry: kr_protocol::grant::GrantExpiry,
    sink: Box<dyn FrameSink>,
) -> super::RemoteConnection {
    let (mut grant, _) =
        super::super::tests::granted(expiry, controller.policy().authority_revision());
    grant.actions = actions.iter().copied().collect();
    let mut device = record_for(&grant);
    device.endpoint_id = kr_protocol::scalars::EndpointKey::from_bytes([byte; 32]);
    device.authorisation = kr_protocol::scalars::AuthorisationKey::from_bytes([byte; 32]);
    controller.devices().commit(&device).expect("paired");
    super::RemoteConnection::for_test_writing_to(controller, device, sink)
}

/// KR-REQ-26.43: a caller that is given no counts costs no worker a read. A diagnostics request of
/// a device that does not manage the host is answered that the metrics are withheld without any
/// worker being asked, and one of a device that does is answered with the counts, which it reads
/// from each worker.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_diagnostics_request_reads_the_workers_only_for_a_caller_that_is_given_their_counts() {
    use crate::service::a_close_a_worker_never_answers as fake;
    use kr_protocol::metrics::HostMetrics;

    let recorded: fake::Recorded = Arc::default();
    let world = fake::fake_worker(Some(Arc::clone(&recorded))).await;
    let controller = &world.controller;
    let (viewing, _) = paired_connection(controller, 62, &[ActionRight::SessionView]);
    let (managing, _) = paired_connection(
        controller,
        61,
        &[ActionRight::SessionView, ActionRight::HostManage],
    );
    let worker_reads = || {
        recorded
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .filter(|frame| {
                matches!(frame, ControlFrame::Request(request)
                    if request.method == Method::SessionRead.into())
            })
            .count()
    };

    let before = worker_reads();
    let to_the_viewer = viewing
        .answer_now(ControlFrame::Request(diagnostics(1)))
        .await
        .expect("an answer");
    assert_eq!(
        metrics_in(to_the_viewer.frame()),
        Some(HostMetrics::Withheld),
        "a device that does not manage the host is told the metrics are withheld"
    );
    assert_eq!(
        worker_reads(),
        before,
        "and no worker was asked for what it would not be given"
    );

    let to_the_manager = managing
        .answer_now(ControlFrame::Request(diagnostics(2)))
        .await
        .expect("an answer");
    assert!(
        matches!(
            metrics_in(to_the_manager.frame()),
            Some(HostMetrics::Counted(_))
        ),
        "a device that manages the host is given the counts"
    );
    assert!(worker_reads() > before, "which the workers were asked for");
    drop(world);
}

/// A diagnostics request of a paired device.
fn diagnostics(request_id: u64) -> kr_protocol::envelope::Request {
    kr_protocol::envelope::Request {
        request_id: kr_protocol::ids::RequestId::new(request_id),
        method: Method::HostDoctor.into(),
        method_version: kr_protocol::method::MethodVersion::V1,
        params: kr_protocol::envelope::ParamsValue::empty(),
    }
}

/// What a diagnostics answer says of the host's metrics.
fn metrics_in(frame: &ControlFrame) -> Option<kr_protocol::metrics::HostMetrics> {
    let ControlFrame::Response(kr_protocol::envelope::Response {
        outcome: kr_protocol::envelope::Outcome::Ok(value),
        ..
    }) = frame
    else {
        panic!("not the diagnostics' answer: {frame:?}");
    };
    value
        .to_typed::<kr_protocol::hostinfo::HostDoctorResult>()
        .expect("a diagnostics answer")
        .metrics
}

/// How many adapter failures a diagnostics answer counts, or `None` when it counts none for this
/// reader.
fn failures_counted_in(frame: &ControlFrame) -> Option<u64> {
    match metrics_in(frame)? {
        kr_protocol::metrics::HostMetrics::Counted(report) => Some(
            report
                .adapter_failure
                .iter()
                .map(|series| series.count.get())
                .sum(),
        ),
        kr_protocol::metrics::HostMetrics::Withheld => None,
    }
}

/// A session listing asked by a paired device.
fn listing(request_id: u64) -> kr_protocol::envelope::Request {
    kr_protocol::envelope::Request {
        request_id: kr_protocol::ids::RequestId::new(request_id),
        method: Method::SessionList.into(),
        method_version: kr_protocol::method::MethodVersion::V1,
        params: kr_protocol::envelope::ParamsValue::from_typed(
            &kr_protocol::session::SessionListParams {
                environment_id: Nullable::null(),
                include_closed: false,
            },
        )
        .expect("encodes"),
    }
}

/// A worker's acceptance of a close of `session_id`, with its description of the session.
fn acceptance(session_id: kr_protocol::ids::SessionId) -> kr_protocol::session::SessionCloseResult {
    let mut described =
        crate::service::a_close_a_worker_never_answers::read_result(session_id).session;
    described.state = kr_protocol::session::SessionState::Closing;
    kr_protocol::session::SessionCloseResult {
        session_id,
        state: kr_protocol::session::SessionState::Closing,
        durability: kr_protocol::session::Durability::Durable,
        closure: Nullable::null(),
        session: Some(described),
    }
}

/// The answer that carries `answer` to request 1.
fn close_answer(answer: &kr_protocol::session::SessionCloseResult) -> ControlFrame {
    ControlFrame::Response(kr_protocol::envelope::Response {
        request_id: kr_protocol::ids::RequestId::new(1),
        outcome: kr_protocol::envelope::Outcome::Ok(
            kr_protocol::envelope::ParamsValue::from_typed(answer).expect("encodes"),
        ),
    })
}

/// The one close answer `recording` was written, and whether it carried a description at all,
/// as a member of its own.
fn written_close(recording: &Recording) -> (kr_protocol::session::SessionCloseResult, bool) {
    let frames = recording.frames();
    assert_eq!(frames.len(), 1, "one answer: {frames:?}");
    let ControlFrame::Response(kr_protocol::envelope::Response {
        outcome: kr_protocol::envelope::Outcome::Ok(value),
        ..
    }) = &frames[0]
    else {
        panic!("not the close's answer: {:?}", frames[0]);
    };
    let carried = match value.as_value() {
        kr_cbor::CanonicalValue::Map(map) => map.get("session").is_some(),
        _ => false,
    };
    (value.to_typed().expect("a close answer"), carried)
}

/// How far a device's grant reaches into a session, for the tests of what a close answer shows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Reach {
    /// No `session.view`.
    NoView,
    /// `session.view`, and a history that begins after the session did.
    ViewAfterTheStart,
    /// `session.view`, and a history that reaches back to the session's start.
    ViewFromTheStart,
}

impl Reach {
    const ALL: [Self; 3] = [
        Self::NoView,
        Self::ViewAfterTheStart,
        Self::ViewFromTheStart,
    ];

    /// Whether the description of a session this reach is shown goes with the answer.
    const fn shows_the_description(self) -> bool {
        matches!(self, Self::ViewFromTheStart)
    }

    /// Shapes `grant` to this reach. A description's own date is the moment the session was
    /// created, which the acceptances here take from the clock, so a bound of the moment the test
    /// began is after the start and a bound of nothing reaches it.
    fn shape(self, grant: &mut kr_protocol::grant::Grant) {
        grant.actions = if self == Self::NoView {
            [ActionRight::SessionClose].into_iter().collect()
        } else {
            [ActionRight::SessionView, ActionRight::SessionClose]
                .into_iter()
                .collect()
        };
        grant.history.lower_bound_ms = Nullable::some(kr_protocol::scalars::TimestampMs::new(
            if self == Self::ViewAfterTheStart {
                u64::MAX / 2
            } else {
                0
            },
        ));
    }
}

/// KR-REQ-23.34: a `session.close` answer carries the worker's description of the session only
/// where the decision it is written under lets the device read the session, and the device's
/// history reaches back to the session's start, as `session.describe` decides it. With both it goes
/// whole; without `session.view`, or with a history that begins after the session did, the
/// acceptance goes and the description does not, not even as a member that says nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_close_answer_carries_the_description_only_to_a_device_that_may_read_the_session() {
    for reach in Reach::ALL {
        let may_read = reach.shows_the_description();
        let temp = kr_ipc::testing::TempHost::create();
        let controller = super::super::tests::daemon(&temp).await;
        let (mut grant, _) = super::super::tests::granted(
            kr_protocol::grant::GrantExpiry::Never,
            controller.policy().authority_revision(),
        );
        reach.shape(&mut grant);
        let device = record_for(&grant);
        controller.devices().commit(&device).expect("paired");
        let recording = Arc::new(Recording::default());
        let connection = super::RemoteConnection::for_test_writing_to(
            &controller,
            device,
            Box::new(Arc::clone(&recording)),
        );
        let session_id = kr_protocol::ids::SessionId::new(kr_ipc::new_uuid());
        let asked = connection
            .ask(Some(session_id), Method::SessionClose.entry(), false)
            .expect("the grant admits the close");
        let accepted = acceptance(session_id);

        assert!(
            connection
                .write_answer(
                    connection.output(),
                    super::decision::Answered {
                        frame: close_answer(&accepted),
                        asked: Some(asked),
                    }
                )
                .await,
            "the connection stands"
        );
        let (written, carried) = written_close(&recording);
        if may_read {
            assert_eq!(written, accepted, "the answer goes whole");
        } else {
            assert_eq!(
                written,
                kr_protocol::session::SessionCloseResult {
                    session: None,
                    ..accepted
                },
                "the acceptance goes without the description"
            );
            assert!(!carried, "and no member of it goes either");
        }
        drop(controller);
    }
}

/// KR-REQ-23.34: the description is taken out of a `session.close` answer whatever else the answer
/// holds. An answer this build cannot decode, as one from a worker built after this daemon may
/// be, goes to a device that may not read the session without its `session` member, and every
/// other member of it goes as the worker wrote it. With `session.view` it goes whole.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_close_answer_this_build_cannot_decode_goes_without_the_description_to_a_device_that_may_not_read_the_session()
 {
    for reach in Reach::ALL {
        let may_read = reach.shows_the_description();
        let temp = kr_ipc::testing::TempHost::create();
        let controller = super::super::tests::daemon(&temp).await;
        let (mut grant, _) = super::super::tests::granted(
            kr_protocol::grant::GrantExpiry::Never,
            controller.policy().authority_revision(),
        );
        reach.shape(&mut grant);
        let device = record_for(&grant);
        controller.devices().commit(&device).expect("paired");
        let recording = Arc::new(Recording::default());
        let connection = super::RemoteConnection::for_test_writing_to(
            &controller,
            device,
            Box::new(Arc::clone(&recording)),
        );
        let session_id = kr_protocol::ids::SessionId::new(kr_ipc::new_uuid());
        let asked = connection
            .ask(Some(session_id), Method::SessionClose.entry(), false)
            .expect("the grant admits the close");
        // The acceptance as a worker that added a member to it later would write it, and as it
        // goes to a device that may not read the session: the same, without the description.
        let written_by_a_newer_worker = |answer: &kr_protocol::session::SessionCloseResult| {
            let kr_cbor::CanonicalValue::Map(members) =
                kr_protocol::envelope::ParamsValue::from_typed(answer)
                    .expect("encodes")
                    .into_value()
            else {
                panic!("an acceptance is a map");
            };
            // A later worker may add a member to the session's summary as well.
            let entries = members
                .into_entries()
                .into_iter()
                .map(|(name, held)| match held {
                    kr_cbor::CanonicalValue::Map(mut summary) if name == "session" => {
                        summary
                            .insert(
                                "added_later".to_owned(),
                                kr_cbor::CanonicalValue::text("as written"),
                            )
                            .expect("a member the summary does not have");
                        (name, kr_cbor::CanonicalValue::Map(summary))
                    }
                    held => (name, held),
                })
                .collect();
            let mut members = kr_cbor::CanonicalMap::from_sorted_entries(entries)
                .expect("the members were sorted");
            members
                .insert(
                    "added_later".to_owned(),
                    kr_cbor::CanonicalValue::text("as written"),
                )
                .expect("a member the acceptance does not have");
            members
        };
        let accepted = acceptance(session_id);
        let whole = written_by_a_newer_worker(&accepted);
        let without_the_description =
            written_by_a_newer_worker(&kr_protocol::session::SessionCloseResult {
                session: None,
                ..accepted
            });
        let newer =
            kr_protocol::envelope::ParamsValue::new(kr_cbor::CanonicalValue::Map(whole.clone()));
        assert!(
            newer
                .to_typed::<kr_protocol::session::SessionCloseResult>()
                .is_err(),
            "this build cannot decode it"
        );
        assert!(
            whole
                .get("session")
                .is_some_and(|summary| kr_cbor::from_canonical_value::<
                    kr_protocol::session::SessionSummary,
                >(summary)
                .is_err()),
            "and cannot decode the summary inside it either"
        );
        let answer = ControlFrame::Response(kr_protocol::envelope::Response {
            request_id: kr_protocol::ids::RequestId::new(1),
            outcome: kr_protocol::envelope::Outcome::Ok(newer),
        });

        assert!(
            connection
                .write_answer(
                    connection.output(),
                    super::decision::Answered {
                        frame: answer,
                        asked: Some(asked),
                    }
                )
                .await,
            "the connection stands"
        );
        let frames = recording.frames();
        assert_eq!(frames.len(), 1, "one answer: {frames:?}");
        let ControlFrame::Response(kr_protocol::envelope::Response {
            outcome: kr_protocol::envelope::Outcome::Ok(written),
            ..
        }) = &frames[0]
        else {
            panic!("not the close's answer: {:?}", frames[0]);
        };
        let kr_cbor::CanonicalValue::Map(written) = written.as_value() else {
            panic!("an answer is a map");
        };
        assert_eq!(
            written.get("session").is_some(),
            may_read,
            "the description goes only to a device that may read the session"
        );
        assert_eq!(
            written,
            if may_read {
                &whole
            } else {
                &without_the_description
            },
            "every other member goes exactly as the worker wrote it, the one this build does not \
             know included"
        );
        drop(controller);
    }
}

/// KR-REQ-23.34: a close answer decided under a lease that has ended is written under the
/// decision taken again as things stand, and that decision decides what it shows. A replacement
/// lease installed after the end that keeps `session.close` and drops `session.view` lets the
/// acceptance go without the session's description. The control: a renewal installed while the
/// lease held continues its run, and the answer goes whole.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_close_answer_written_under_a_replacement_lease_without_view_goes_without_the_description()
 {
    for renewed_in_time in [false, true] {
        let temp = kr_ipc::testing::TempHost::create();
        let (continuous, wall, clocks) = super::super::tests::manual_clocks();
        let controller = super::super::tests::daemon_on(&temp, clocks).await;
        let now = wall.load(Ordering::SeqCst);
        let organisation = TestOrganisation::new(0x49, now - 60 * 60 * 1000);
        let (grant, _) = super::super::tests::leased_member(&controller, &organisation, now);
        let mut grant = kr_protocol::grant::Grant {
            actions: [ActionRight::SessionView, ActionRight::SessionClose]
                .into_iter()
                .collect(),
            ..grant
        };
        // Its history reaches back to the session's start, so the lease is what decides.
        grant.history.lower_bound_ms = Nullable::some(kr_protocol::scalars::TimestampMs::new(0));
        // The member's lease comes to admit closing as well as viewing, while it holds.
        continuous.advance(Duration::from_secs(1));
        super::super::tests::renew_member(
            &controller,
            &organisation,
            &grant,
            now + 1_000,
            &[ActionRight::SessionView, ActionRight::SessionClose],
        )
        .expect("written down")
        .expect("the renewal installs");
        let recording = Arc::new(Recording::default());
        let connection = super::RemoteConnection::for_test_writing_to(
            &controller,
            record_for(&grant),
            Box::new(Arc::clone(&recording)),
        );
        let session_id = kr_protocol::ids::SessionId::new(kr_ipc::new_uuid());
        let asked = connection
            .ask(Some(session_id), Method::SessionClose.entry(), false)
            .expect("the lease answers for the close");
        let accepted = acceptance(session_id);

        if renewed_in_time {
            continuous.advance(Duration::from_secs(60));
            super::super::tests::renew_member(
                &controller,
                &organisation,
                &grant,
                now + 61_000,
                &[ActionRight::SessionView, ActionRight::SessionClose],
            )
            .expect("written down")
            .expect("the renewal installs");
            continuous.advance(Duration::from_secs(14 * 60 + 30));
        } else {
            continuous.advance(Duration::from_secs(15 * 60 + 30));
            super::super::tests::renew_member(
                &controller,
                &organisation,
                &grant,
                now + 61_000,
                &[ActionRight::SessionClose],
            )
            .expect("written down")
            .expect("the replacement installs");
        }
        assert!(
            connection
                .write_answer(
                    connection.output(),
                    super::decision::Answered {
                        frame: close_answer(&accepted),
                        asked: Some(asked),
                    }
                )
                .await,
            "the connection stands"
        );
        let (written, carried) = written_close(&recording);
        if renewed_in_time {
            assert_eq!(written, accepted, "the renewal lets the whole answer go");
        } else {
            assert_eq!(
                written,
                kr_protocol::session::SessionCloseResult {
                    session: None,
                    ..accepted
                },
                "the replacement lets the acceptance go without the description"
            );
            assert!(!carried);
        }
        drop(controller);
    }
}

/// An answered question, asked at `created_at_ms`, with text in every place content is kept.
fn answered_question(created_at_ms: u64) -> kr_protocol::question::Question {
    use kr_protocol::ids::{ApplicationInstanceId, QuestionId, QuestionRevision, SessionEpoch};
    use kr_protocol::question::{
        AnswerRecord, QuestionAnswer, QuestionKind, QuestionSource, QuestionState,
    };
    use kr_protocol::scalars::{TimestampMs, Uuid};

    kr_protocol::question::Question {
        question_id: QuestionId::new(Uuid::from_bytes([1; 16])),
        revision: QuestionRevision::new(2),
        state: QuestionState::Answered,
        session_id: kr_protocol::ids::SessionId::new(Uuid::from_bytes([2; 16])),
        session_epoch: SessionEpoch::V1,
        kind: QuestionKind::Confirm,
        context: "Two tests are failing.".to_owned(),
        question: "Push the branch anyway?".to_owned(),
        choices: Vec::new(),
        source: QuestionSource {
            application_instance_id: ApplicationInstanceId::new(Uuid::from_bytes([3; 16])),
            process: kr_protocol::identity::ProcessStartIdentity::new(
                7,
                kr_protocol::identity::ProcessStartSource::LinuxProcStat,
                11,
            ),
            executable: Nullable::null(),
            agent_label: Nullable::some("the release agent".to_owned()),
            connection_id: ConnectionId::new(Uuid::from_bytes([4; 16])),
            launch_channel: false,
            session_member: true,
            ancestry: true,
            agent_binding_revision: Nullable::null(),
        },
        created_at_ms: TimestampMs::new(created_at_ms),
        expires_at_ms: TimestampMs::new(created_at_ms + 60_000),
        answer: Nullable::some(AnswerRecord {
            answer: QuestionAnswer::Decision { decided: true },
            actor_id: ActorId::new("device:phone").expect("a principal"),
            device_id: Nullable::null(),
            question_revision: QuestionRevision::new(1),
            answered_at_ms: TimestampMs::new(created_at_ms + 1),
        }),
        resolved_at_ms: Nullable::some(TimestampMs::new(created_at_ms + 1)),
        item: Nullable::null(),
    }
}

/// The one answer `recording` was written, as the member `name` of it, when it has one.
fn written_member(recording: &Recording, name: &str) -> Option<kr_cbor::CanonicalValue> {
    let frames = recording.frames();
    assert_eq!(frames.len(), 1, "one answer: {frames:?}");
    let ControlFrame::Response(kr_protocol::envelope::Response {
        outcome: kr_protocol::envelope::Outcome::Ok(value),
        ..
    }) = &frames[0]
    else {
        panic!("not an answer: {:?}", frames[0]);
    };
    kr_worker::history_filter::retained::member(value, name).cloned()
}

/// KR-REQ-10.49: the answer to a question's resolution shows the question only to a device whose
/// decision carries `session.view`, and shows its own record of the resolution to every device
/// that took the action: a device that may answer a question and may not view the session is told
/// the question's identity, revision and state, and the member that would hold the question is
/// null, not absent, because the member is required.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_question_resolution_shows_the_question_only_to_a_device_that_may_view_the_session() {
    for may_view in [false, true] {
        let temp = kr_ipc::testing::TempHost::create();
        let controller = super::super::tests::daemon(&temp).await;
        let (mut grant, _) = super::super::tests::granted(
            kr_protocol::grant::GrantExpiry::Never,
            controller.policy().authority_revision(),
        );
        grant.actions = if may_view {
            [ActionRight::SessionView, ActionRight::QuestionRespond]
                .into_iter()
                .collect()
        } else {
            [ActionRight::QuestionRespond].into_iter().collect()
        };
        let device = record_for(&grant);
        controller.devices().commit(&device).expect("paired");
        let recording = Arc::new(Recording::default());
        let connection = super::RemoteConnection::for_test_writing_to(
            &controller,
            device,
            Box::new(Arc::clone(&recording)),
        );
        let session_id = kr_protocol::ids::SessionId::new(kr_ipc::new_uuid());
        let asked = connection
            .ask(Some(session_id), Method::QuestionAnswer.entry(), false)
            .expect("the grant admits the answer");
        let resolved = kr_protocol::question::QuestionResolveResult::whole(answered_question(10));
        let frame = ControlFrame::Response(kr_protocol::envelope::Response {
            request_id: kr_protocol::ids::RequestId::new(1),
            outcome: kr_protocol::envelope::Outcome::Ok(
                kr_protocol::envelope::ParamsValue::from_typed(&resolved).expect("encodes"),
            ),
        });
        assert!(
            connection
                .write_answer(
                    connection.output(),
                    super::decision::Answered {
                        frame,
                        asked: Some(asked),
                    }
                )
                .await,
            "the connection stands"
        );
        let written = written_member(&recording, "question").expect("the member is there");
        assert_eq!(
            written == kr_cbor::CanonicalValue::Null,
            !may_view,
            "the question goes only to a device that may view the session"
        );
        let state = written_member(&recording, "state").expect("the state is there");
        assert_eq!(state, kr_cbor::CanonicalValue::text("answered"));
        drop(controller);
    }
}

/// KR-REQ-23.34: an `action.read` carries the result of the method the receipt names, and a
/// close's description in it goes only as far as the device's history reaches: a device with
/// `session.view` whose history begins after the session did reads the receipt of its close and
/// not the description in it, and one whose history reaches back to the session's start reads it
/// whole. The receipt itself is shown to both.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_action_read_of_a_close_carries_the_description_only_as_far_as_the_history_reaches() {
    for reach in [Reach::ViewAfterTheStart, Reach::ViewFromTheStart] {
        let temp = kr_ipc::testing::TempHost::create();
        let controller = super::super::tests::daemon(&temp).await;
        let (mut grant, _) = super::super::tests::granted(
            kr_protocol::grant::GrantExpiry::Never,
            controller.policy().authority_revision(),
        );
        reach.shape(&mut grant);
        let device = record_for(&grant);
        controller.devices().commit(&device).expect("paired");
        let recording = Arc::new(Recording::default());
        let connection = super::RemoteConnection::for_test_writing_to(
            &controller,
            device,
            Box::new(Arc::clone(&recording)),
        );
        let session_id = kr_protocol::ids::SessionId::new(kr_ipc::new_uuid());
        let asked = connection
            .ask(Some(session_id), Method::ActionRead.entry(), false)
            .expect("the grant admits the read");
        let accepted = acceptance(session_id);
        let read = kr_protocol::receipt::ActionReadResult {
            receipt: kr_protocol::receipt::Receipt {
                action_id: kr_protocol::ids::ActionId::new(kr_ipc::new_uuid()),
                actor_id: ActorId::new("device:phone").expect("a principal"),
                method: Method::SessionClose.into(),
                method_version: kr_protocol::method::MethodVersion::V1,
                revision: kr_protocol::scalars::U64::new(2),
                state: kr_protocol::receipt::ReceiptState::Applied,
                reason: Nullable::null(),
                payload_digest: kr_protocol::scalars::Digest256::from_bytes([0; 32]),
                accepted_deadline_ms: Nullable::null(),
                error: Nullable::null(),
                error_withheld: false,
                updated_at_ms: kr_protocol::scalars::TimestampMs::new(2),
            },
            result: Nullable::some(
                kr_protocol::envelope::ParamsValue::from_typed(&accepted).expect("encodes"),
            ),
        };
        let frame = ControlFrame::Response(kr_protocol::envelope::Response {
            request_id: kr_protocol::ids::RequestId::new(1),
            outcome: kr_protocol::envelope::Outcome::Ok(
                kr_protocol::envelope::ParamsValue::from_typed(&read).expect("encodes"),
            ),
        });
        assert!(
            connection
                .write_answer(
                    connection.output(),
                    super::decision::Answered {
                        frame,
                        asked: Some(asked.answering(Method::ActionRead)),
                    }
                )
                .await,
            "the connection stands"
        );
        let frames = recording.frames();
        let ControlFrame::Response(kr_protocol::envelope::Response {
            outcome: kr_protocol::envelope::Outcome::Ok(written),
            ..
        }) = &frames[0]
        else {
            panic!("not the read's answer: {:?}", frames[0]);
        };
        let written: kr_protocol::receipt::ActionReadResult =
            written.to_typed().expect("an action.read answer");
        assert_eq!(written.receipt, read.receipt, "the receipt goes whole");
        let result = written.result.as_ref().expect("the result is kept");
        assert_eq!(
            kr_worker::history_filter::retained::member(result, "session").is_some(),
            reach.shows_the_description(),
            "{reach:?}"
        );
        assert_eq!(
            kr_worker::history_filter::retained::member(result, "state"),
            Some(&kr_cbor::CanonicalValue::text("closing")),
            "the acceptance itself goes to both"
        );
        drop(controller);
    }
}

/// KR-REQ-23.34: a retained answer is written under present view authority over the session it
/// is about. A replacement lease that keeps `question.respond` and drops `session.view` while the
/// answer waits keeps it from being shown where it is written, and the device is told the
/// outcome of its action is unknown. The same lease lets a fresh answer go with the question left
/// out. The controls are a renewal that kept the right.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_retained_answer_written_under_a_replacement_lease_without_view_is_not_shown() {
    for (retained, renewed_in_time) in [(true, false), (true, true), (false, false)] {
        let temp = kr_ipc::testing::TempHost::create();
        let (continuous, wall, clocks) = super::super::tests::manual_clocks();
        let controller = super::super::tests::daemon_on(&temp, clocks).await;
        let now = wall.load(Ordering::SeqCst);
        let organisation = TestOrganisation::new(0x4a, now - 60 * 60 * 1000);
        let (grant, _) = super::super::tests::leased_member(&controller, &organisation, now);
        let mut grant = kr_protocol::grant::Grant {
            actions: [ActionRight::SessionView, ActionRight::QuestionRespond]
                .into_iter()
                .collect(),
            ..grant
        };
        grant.history.lower_bound_ms = Nullable::some(kr_protocol::scalars::TimestampMs::new(0));
        continuous.advance(Duration::from_secs(1));
        super::super::tests::renew_member(
            &controller,
            &organisation,
            &grant,
            now + 1_000,
            &[ActionRight::SessionView, ActionRight::QuestionRespond],
        )
        .expect("written down")
        .expect("the renewal installs");
        let recording = Arc::new(Recording::default());
        let connection = super::RemoteConnection::for_test_writing_to(
            &controller,
            record_for(&grant),
            Box::new(Arc::clone(&recording)),
        );
        let session_id = kr_protocol::ids::SessionId::new(kr_ipc::new_uuid());
        let asked = if retained {
            connection
                .may_read_receipts(
                    Some(session_id),
                    Method::QuestionAnswer,
                    &connection.pairing_acting(),
                    connection
                        .admitted_at()
                        .await
                        .expect("the connection is admitted"),
                )
                .expect("the lease answers for the read")
        } else {
            connection
                .ask(Some(session_id), Method::QuestionAnswer.entry(), false)
                .expect("the lease answers for the answer")
        };
        if renewed_in_time {
            continuous.advance(Duration::from_secs(60));
            super::super::tests::renew_member(
                &controller,
                &organisation,
                &grant,
                now + 61_000,
                &[ActionRight::SessionView, ActionRight::QuestionRespond],
            )
            .expect("written down")
            .expect("the renewal installs");
            continuous.advance(Duration::from_secs(14 * 60 + 30));
        } else {
            continuous.advance(Duration::from_secs(15 * 60 + 30));
            super::super::tests::renew_member(
                &controller,
                &organisation,
                &grant,
                now + 61_000,
                &[ActionRight::QuestionRespond],
            )
            .expect("written down")
            .expect("the replacement installs");
        }
        let resolved = kr_protocol::question::QuestionResolveResult::whole(answered_question(10));
        let frame = ControlFrame::Response(kr_protocol::envelope::Response {
            request_id: kr_protocol::ids::RequestId::new(1),
            outcome: kr_protocol::envelope::Outcome::Ok(
                kr_protocol::envelope::ParamsValue::from_typed(&resolved).expect("encodes"),
            ),
        });
        assert!(
            connection
                .write_answer(
                    connection.output(),
                    super::decision::Answered {
                        frame,
                        asked: Some(asked),
                    }
                )
                .await,
            "the connection stands"
        );
        let frames = recording.frames();
        assert_eq!(frames.len(), 1, "one answer: {frames:?}");
        let ControlFrame::Response(kr_protocol::envelope::Response { outcome, .. }) = &frames[0]
        else {
            panic!("not an answer: {:?}", frames[0]);
        };
        match (retained, renewed_in_time) {
            // A renewal that kept the right: shown whole.
            (true, true) => {
                let kr_protocol::envelope::Outcome::Ok(value) = outcome else {
                    panic!("a renewal lets the answer go: {outcome:?}");
                };
                let shown: kr_protocol::question::QuestionResolveResult =
                    value.to_typed().expect("a resolution result");
                assert!(shown.question().is_some());
            }
            // A replacement that dropped the view of the session: the retained answer is a read
            // of a receipt over the session, which the lease no longer admits. The answer is of an
            // action that was taken, so the device is told its outcome is unknown and not that it
            // was refused.
            (true, false) => {
                let kr_protocol::envelope::Outcome::Error(error) = outcome else {
                    panic!("the lease no longer admits the read: {outcome:?}");
                };
                assert_eq!(error.code, kr_protocol::error::ErrorCode::OutcomeUnknown);
                assert_eq!(error.message, super::outcome_not_shown().message);
            }
            // A fresh answer decided under `question.respond` alone still goes, and without the
            // question.
            (false, _) => {
                let kr_protocol::envelope::Outcome::Ok(value) = outcome else {
                    panic!("the fresh answer goes: {outcome:?}");
                };
                let shown: kr_protocol::question::QuestionResolveResult =
                    value.to_typed().expect("a resolution result");
                assert_eq!(shown.question(), None);
                assert_eq!(shown.state, kr_protocol::question::QuestionState::Answered);
            }
        }
        drop(controller);
    }
}

/// Waits until `output` has a write queued behind the one holding its turn, and fails the test when
/// it has not within [`WAIT_BOUND`].
async fn queued(output: &RemoteOutput, writes: usize) {
    tokio::time::timeout(WAIT_BOUND, async {
        while output.writes_queued() < writes {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{writes} writes did not queue for the turn within {WAIT_BOUND:?}"));
}

/// KR-REQ-09.12: a frame that waits for its turn is not sent once the registration behind it has
/// been withdrawn, whatever the connection's own latch had been told. The frame has passed every
/// check it makes before it waits; the turn is held, so no write is running and no poll of the
/// authority is, and the withdrawal removes the registration before the turn comes free. The
/// control: the same frame under a registration that stands is sent.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_frame_waiting_for_its_turn_is_not_sent_once_its_registration_is_withdrawn() {
    for withdrawn in [false, true] {
        let temp = kr_ipc::testing::TempHost::create();
        let controller = super::super::tests::daemon(&temp).await;
        let stream = HeldStream::new(false);
        stream.writer.add_permits(1);
        let output = Arc::new(output(&controller, &stream));

        let turn = output.hold_the_turn().await;
        let writing = tokio::spawn({
            let output = Arc::clone(&output);
            async move { output.write(&batch(), &[], None).await }
        });
        queued(&output, 1).await;
        if withdrawn {
            controller
                .revoke_authority()
                .await
                .expect("the revocation is raised");
        }
        drop(turn);

        let written = writing.await.expect("the write ends");
        if withdrawn {
            assert_eq!(
                written,
                Written::Withdrawn,
                "nothing goes after a withdrawal"
            );
            assert!(stream.reached().is_empty(), "not a byte of it went");
            assert!(stream.closed(), "and the connection is closed with it");
        } else {
            assert_eq!(
                written,
                Written::Sent,
                "under a registration that stands it goes"
            );
            assert_eq!(stream.reached(), vec![Reached::Whole]);
        }
    }
}

/// KR-REQ-09.12: a revocation of one device withdraws that device's registrations and leaves every
/// other connection's standing, so what a frame waiting for its turn is refused by is its own
/// connection's registration and nobody else's: the survivor's frame is sent.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_device_revocation_stops_its_own_frames_and_not_another_devices() {
    use crate::service::Reach;

    let temp = kr_ipc::testing::TempHost::create();
    let controller = super::super::tests::daemon(&temp).await;
    let revoked_device = DeviceId::new(kr_ipc::new_uuid());
    let kept_device = DeviceId::new(kr_ipc::new_uuid());
    let revoked_stream = HeldStream::new(false);
    let kept_stream = HeldStream::new(false);
    revoked_stream.writer.add_permits(1);
    kept_stream.writer.add_permits(1);
    let revoked = Arc::new(output_for(
        &controller,
        &revoked_stream,
        kr_transport::listener::device_principal(&revoked_device),
    ));
    let kept = Arc::new(output_for(
        &controller,
        &kept_stream,
        kr_transport::listener::device_principal(&kept_device),
    ));

    let revoked_turn = revoked.hold_the_turn().await;
    let kept_turn = kept.hold_the_turn().await;
    let revoked_write = tokio::spawn({
        let output = Arc::clone(&revoked);
        async move { output.write(&batch(), &[], None).await }
    });
    let kept_write = tokio::spawn({
        let output = Arc::clone(&kept);
        async move { output.write(&batch(), &[], None).await }
    });
    queued(&revoked, 1).await;
    queued(&kept, 1).await;

    let debt = controller
        .owe_debt("the revocation of a device", Reach::Device(revoked_device))
        .expect("the debt is written");
    let own = controller.publish_debts(&[(debt, Reach::Device(revoked_device))]);
    controller
        .barrier(own)
        .await
        .expect("the barrier is raised");
    drop(revoked_turn);
    drop(kept_turn);

    assert_eq!(
        revoked_write.await.expect("the write ends"),
        Written::Withdrawn
    );
    assert!(revoked_stream.reached().is_empty());
    assert_eq!(kept_write.await.expect("the write ends"), Written::Sent);
    assert_eq!(kept_stream.reached(), vec![Reached::Whole]);
}

/// A share of `session_id` issued to `device_id` for viewing, active, ending at `expiry`.
fn a_share_of(
    controller: &Controller,
    device_id: DeviceId,
    session_id: kr_protocol::ids::SessionId,
    expiry: kr_protocol::grant::GrantExpiry,
) -> kr_protocol::grant::Grant {
    a_share_requiring(controller, device_id, session_id, expiry, Nullable::null())
}

/// As [`a_share_of`], for a share that keeps `organisation`, the requirement of the grant it was
/// delegated from.
fn a_share_requiring(
    controller: &Controller,
    device_id: DeviceId,
    session_id: kr_protocol::ids::SessionId,
    expiry: kr_protocol::grant::GrantExpiry,
    organisation: Nullable<kr_protocol::grant::OrganisationRequirement>,
) -> kr_protocol::grant::Grant {
    let (mut grant, _) =
        super::super::tests::granted(expiry, controller.policy().authority_revision());
    grant.organisation = organisation;
    grant.issuer_device_id = controller.sharing().host_device_id();
    grant.recipient_device_id = device_id;
    grant.session_selector = kr_protocol::grant::SessionSelector::These {
        session_ids: [session_id].into_iter().collect(),
    };
    grant.actions = [ActionRight::SessionView].into_iter().collect();
    controller
        .sharing()
        .grants()
        .issue(
            &crate::grants::GrantRecord {
                grant: grant.clone(),
                session_id: Some(session_id),
                issued_at_ms: 1,
                activated_at_ms: Some(2),
                revoked_at_ms: None,
                revoked_by_parent: None,
            },
            || Ok(()),
        )
        .expect("the share is written");
    grant
}

/// KR-REQ-25.10: a response decided under a share is held to the share's end like any other bound
/// it was decided under. It was permitted, and then waited for the writer while the share ran
/// out: it is not written, the stream is whole, and the request is decided again. The control is
/// the same response with the share still in force, which goes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn kr_req_25_10_a_response_decided_under_a_share_is_not_written_once_the_share_ran_out() {
    for ran_out in [false, true] {
        let temp = kr_ipc::testing::TempHost::create();
        let (continuous, wall, clocks) = super::super::tests::manual_clocks();
        let controller = super::super::tests::daemon_on(&temp, clocks).await;
        let now = wall.load(Ordering::SeqCst);
        let (grant, _) = super::super::tests::granted(
            kr_protocol::grant::GrantExpiry::Never,
            controller.policy().authority_revision(),
        );
        let device = record_for(&grant);
        controller.devices().commit(&device).expect("paired");
        let session_id = kr_protocol::ids::SessionId::new(kr_ipc::new_uuid());
        let share = a_share_of(
            &controller,
            device.device_id,
            session_id,
            kr_protocol::grant::GrantExpiry::At {
                expires_at_ms: kr_protocol::scalars::TimestampMs::new(now + 60_000),
            },
        );
        let connection = super::RemoteConnection::for_test(&controller, device);
        let asked = connection
            .ask_naming(
                Some(session_id),
                Method::QuestionRead.entry(),
                false,
                Some(share.grant_id),
            )
            .expect("the share answers for the session");

        let stream = HeldStream::new(false);
        let output = output(&controller, &stream);
        let bounds = asked.decision.bounds();
        let frame = batch();
        let (written, ()) = tokio::join!(output.write(&frame, &bounds, None), async {
            stream.waited(1).await;
            if ran_out {
                wall.store(now + 120_000, Ordering::SeqCst);
                continuous.advance(Duration::from_secs(120));
            }
            stream.writer.add_permits(1);
        });
        if ran_out {
            assert_eq!(written, Written::Undecided);
            assert!(stream.reached().is_empty());
        } else {
            assert_eq!(written, Written::Sent);
            assert_eq!(stream.reached(), vec![Reached::Whole]);
        }
        drop(controller);
    }
}

/// KR-REQ-25.10: a device whose pairing grant is an organisation's is a member only while its lease
/// lasts, and a share does not outlive that. The lease that has lapsed refuses a request that names
/// the share, and a request decided before it lapsed carries the lease as one of its bounds, so a
/// response held at the writer is not written once the lease has ended. The control is the member
/// with the lease in force, whose request under the share goes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn kr_req_25_10_a_share_does_not_outlive_the_lease_of_the_pairing_grant() {
    for lapsed in [false, true] {
        let temp = kr_ipc::testing::TempHost::create();
        let (continuous, wall, clocks) = super::super::tests::manual_clocks();
        let controller = super::super::tests::daemon_on(&temp, clocks).await;
        let now = wall.load(Ordering::SeqCst);
        let organisation = TestOrganisation::new(0x48, now - 60 * 60 * 1000);
        let (grant, _) = super::super::tests::leased_member(&controller, &organisation, now);
        let device = record_for(&grant);
        controller.devices().commit(&device).expect("paired");
        let session_id = kr_protocol::ids::SessionId::new(kr_ipc::new_uuid());
        let share = a_share_of(
            &controller,
            device.device_id,
            session_id,
            kr_protocol::grant::GrantExpiry::Never,
        );
        let connection = super::RemoteConnection::for_test(&controller, device);
        let ask = || {
            connection.ask_naming(
                Some(session_id),
                Method::QuestionRead.entry(),
                false,
                Some(share.grant_id),
            )
        };
        let asked = ask().expect("the member's lease is in force");

        let stream = HeldStream::new(false);
        let output = output(&controller, &stream);
        let bounds = asked.decision.bounds();
        let frame = batch();
        let (written, ()) = tokio::join!(output.write(&frame, &bounds, None), async {
            stream.waited(1).await;
            if lapsed {
                continuous.advance(Duration::from_secs(15 * 60 + 30));
            }
            stream.writer.add_permits(1);
        });
        if lapsed {
            assert_eq!(
                written,
                Written::Undecided,
                "the lease ended under the response"
            );
            assert!(stream.reached().is_empty());
            let refused = ask().expect_err("a lapsed lease decides no request under the share");
            assert!(refused.message.contains("lease"), "{refused:?}");
        } else {
            assert_eq!(written, Written::Sent);
        }
        drop(controller);
    }
}

/// KR-REQ-25.10: the revocation of a share fences the connections that decided a request under it
/// and no others, whether or not they hold a link to the session's worker. A device holds a share
/// issued under a parent share; one of its connections has an answer decided under the child
/// waiting for its turn at the writer, another has one decided under the device's own pairing
/// grant, and the owner's connection has one too. The parent is revoked, and the child with it:
/// the answer decided under the child is not written, and the other two are.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn kr_req_25_10_a_shares_revocation_stops_the_answers_decided_under_it_alone() {
    use super::a_share_that_names_a_current_decision::{
        Holding, holding_grant, holds_question_reads, world,
    };

    let (world, _holding) = world(Holding::default(), holds_question_reads()).await;
    let controller = Arc::clone(&world.controller);
    let (mut pairing, _) = super::super::tests::granted(
        kr_protocol::grant::GrantExpiry::Never,
        controller.policy().authority_revision(),
    );
    pairing.session_selector = kr_protocol::grant::SessionSelector::None;
    let device = holding_grant(&controller, 41, pairing);
    let parent = a_share_of(
        &controller,
        device.device_id,
        world.session_id,
        kr_protocol::grant::GrantExpiry::Never,
    );
    let child = a_share_issued_under(
        &controller,
        device.device_id,
        world.session_id,
        parent.grant_id,
    );

    let decided_under_the_child = HeldStream::new(false);
    let under_the_child = super::RemoteConnection::for_test_writing_to(
        &controller,
        device.clone(),
        Box::new(Arc::clone(&decided_under_the_child)),
    );
    let asked = under_the_child
        .ask_naming(
            Some(world.session_id),
            Method::SessionRead.entry(),
            false,
            Some(child.grant_id),
        )
        .expect("the child share answers for the session");
    let decided_under_the_pairing_grant = HeldStream::new(false);
    let under_the_pairing_grant = super::RemoteConnection::for_test_writing_to(
        &controller,
        device,
        Box::new(Arc::clone(&decided_under_the_pairing_grant)),
    );
    let own = under_the_pairing_grant
        .ask(None, Method::SessionList.entry(), false)
        .expect("the pairing grant answers a listing");
    let owners_stream = HeldStream::new(false);
    let owners = Arc::new(output_for(
        &controller,
        &owners_stream,
        ActorId::new("local:the-owner").expect("a principal"),
    ));
    for stream in [
        &decided_under_the_child,
        &decided_under_the_pairing_grant,
        &owners_stream,
    ] {
        stream.writer.add_permits(1);
    }

    let child_turn = under_the_child.output().hold_the_turn().await;
    let pairing_turn = under_the_pairing_grant.output().hold_the_turn().await;
    let owners_turn = owners.hold_the_turn().await;
    let frame = batch();
    let child_bounds = asked.decision.bounds();
    let own_bounds = own.decision.bounds();
    let writing = tokio::join!(
        under_the_child.output().write(&frame, &child_bounds, None),
        under_the_pairing_grant
            .output()
            .write(&frame, &own_bounds, None),
        owners.write(&frame, &[], None),
        async {
            queued(under_the_child.output(), 1).await;
            queued(under_the_pairing_grant.output(), 1).await;
            queued(&owners, 1).await;
            controller
                .revoke_grant(parent.grant_id, crate::service::Audience::Host, None, None)
                .await
                .expect("the parent is revoked, and the child with it");
            drop((child_turn, pairing_turn, owners_turn));
        }
    );
    assert_eq!(
        (writing.0, writing.1, writing.2),
        (Written::Withdrawn, Written::Sent, Written::Sent)
    );
    assert!(decided_under_the_child.reached().is_empty());
    assert!(decided_under_the_child.closed());
    assert!(!decided_under_the_pairing_grant.closed() && !owners_stream.closed());
    world.serving.abort();
}

/// Whether the two checks every mutation asks again where it commits, the admission and the
/// registration, let the connection `connection_id` go on.
async fn commit_checks(controller: &Controller, connection_id: ConnectionId) -> [bool; 2] {
    let admission = crate::authority::AdmittedMutation {
        connection_id,
        admitted_revision: controller.policy().authority_revision(),
        deadline: controller.clock.now().checked_add(Duration::from_secs(60)),
    };
    let registry = controller.registry.lock().await;
    [
        controller.check_admission(&registry, &admission).is_ok(),
        controller.check_registration(&admission).is_ok(),
    ]
}

/// KR-REQ-24.15: the removal of this host from its feed reaches a share a connection has decided a
/// request under, as it reaches the grant the connection was admitted under. A share keeps the
/// organisation requirement of what it was delegated from, so it rests on the feed when the pairing
/// grant does not. A device paired under a personal grant holds two shares of a session, one that
/// requires an organisation and one that requires none, and decides a request under each on a
/// connection of its own. After the removal the connection that acted under the organisation's
/// share is refused where it commits and where its answer is written, and the other is not. The
/// control is the same two connections with the feed standing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_connection_that_decided_a_request_under_a_share_resting_on_the_feed_is_refused_after_the_removal()
 {
    for removed in [false, true] {
        let temp = kr_ipc::testing::TempHost::create();
        let controller = super::super::tests::daemon(&temp).await;
        let now = kr_ipc::now_ms().get();
        let organisation = TestOrganisation::new(0x4a, now - 60 * 60 * 1000);
        // The lease binds the device, whose pairing grant is a personal one.
        let (member, _) = super::super::tests::leased_member(&controller, &organisation, now);
        let (mut pairing, _) = super::super::tests::granted(
            kr_protocol::grant::GrantExpiry::Never,
            controller.policy().authority_revision(),
        );
        pairing.recipient_device_id = member.recipient_device_id;
        let device = record_for(&pairing);
        controller.devices().commit(&device).expect("paired");
        let session_id = kr_protocol::ids::SessionId::new(kr_ipc::new_uuid());
        let organisations = a_share_requiring(
            &controller,
            device.device_id,
            session_id,
            kr_protocol::grant::GrantExpiry::Never,
            member.organisation,
        );
        let personal = a_share_of(
            &controller,
            device.device_id,
            session_id,
            kr_protocol::grant::GrantExpiry::Never,
        );
        let acting_under = |share: &kr_protocol::grant::Grant| {
            let stream = HeldStream::new(false);
            stream.writer.add_permits(1);
            let connection = super::RemoteConnection::for_test_writing_to(
                &controller,
                device.clone(),
                Box::new(Arc::clone(&stream)),
            );
            let asked = connection
                .ask_naming(
                    Some(session_id),
                    Method::QuestionRead.entry(),
                    false,
                    Some(share.grant_id),
                )
                .expect("the share answers for the session");
            (connection, asked)
        };
        let (under_the_organisations, organisations_asked) = acting_under(&organisations);
        let (under_the_personal, personal_asked) = acting_under(&personal);
        for connection in [&under_the_organisations, &under_the_personal] {
            assert_eq!(
                commit_checks(&controller, connection.connection_id).await,
                [true, true],
                "the control: both connections go on before the removal"
            );
        }

        if removed {
            controller
                .authority_feed_removed("https://feed.example")
                .await
                .expect("the removal is written down");
        }
        let refused = [false, false];
        let goes_on = [true, true];
        assert_eq!(
            commit_checks(&controller, under_the_organisations.connection_id).await,
            if removed { refused } else { goes_on },
            "a share that rests on the feed is refused where it commits"
        );
        assert_eq!(
            commit_checks(&controller, under_the_personal.connection_id).await,
            goes_on,
            "a share that rests on nothing is left alone"
        );
        for (connection, asked, written_after_the_removal) in [
            (
                &under_the_organisations,
                &organisations_asked,
                if removed {
                    Written::Undecided
                } else {
                    Written::Sent
                },
            ),
            (&under_the_personal, &personal_asked, Written::Sent),
        ] {
            let written = connection
                .output()
                .write_held(
                    &batch(),
                    &asked.decision.bounds(),
                    None,
                    Answers::Read,
                    None,
                )
                .await;
            assert_eq!(written, written_after_the_removal);
        }
        drop(controller);
    }
}

/// KR-REQ-24.15: work that outlives its connection asks the removal of the feed of the standing it
/// took, and that standing holds the connection's pairing grant, which the connection table no
/// longer holds once the connection has ended. A device paired under a grant that requires an
/// organisation decides a request under a share that requires none; after the connection ends and
/// the feed removes the host, what the work took is refused, because the pairing grant rests on the
/// feed, although the share it was decided under does not. The control is the same work with the
/// feed standing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn work_taken_under_an_organisations_pairing_is_refused_after_the_removal_when_its_connection_has_ended()
 {
    for removed in [false, true] {
        let temp = kr_ipc::testing::TempHost::create();
        let controller = super::super::tests::daemon(&temp).await;
        let now = kr_ipc::now_ms().get();
        let organisation = TestOrganisation::new(0x4b, now - 60 * 60 * 1000);
        let (member, _) = super::super::tests::leased_member(&controller, &organisation, now);
        let (mut pairing, _) = super::super::tests::granted(
            kr_protocol::grant::GrantExpiry::Never,
            controller.policy().authority_revision(),
        );
        pairing.recipient_device_id = member.recipient_device_id;
        pairing.organisation = member.organisation;
        let device = record_for(&pairing);
        controller.devices().commit(&device).expect("paired");
        let session_id = kr_protocol::ids::SessionId::new(kr_ipc::new_uuid());
        let personal = a_share_of(
            &controller,
            device.device_id,
            session_id,
            kr_protocol::grant::GrantExpiry::Never,
        );
        let stream = HeldStream::new(false);
        stream.writer.add_permits(1);
        let connection = super::RemoteConnection::for_test_writing_to(
            &controller,
            device.clone(),
            Box::new(Arc::clone(&stream)),
        );
        let asked = connection
            .ask_naming(
                Some(session_id),
                Method::QuestionRead.entry(),
                false,
                Some(personal.grant_id),
            )
            .expect("the share answers for the session");
        // What a close or a forwarded mutation decided under that share takes when it starts.
        let standing = connection.feed_standing(&asked.acting.grant);
        // The connection ends, as the transport's loss of the control stream ends it.
        controller.deregister(connection.connection_id);

        if removed {
            controller
                .authority_feed_removed("https://feed.example")
                .await
                .expect("the removal is written down");
        }
        assert_eq!(
            controller.refuse_while_the_feed_refuses(&standing).is_err(),
            removed,
            "the pairing grant rests on the feed, so the work is refused after the removal, and \
             not before"
        );
        drop(controller);
    }
}

/// A share of `session_id` issued to `device_id`, active and without an end, as a delegation from
/// `parent_grant_id`.
fn a_share_issued_under(
    controller: &Controller,
    device_id: DeviceId,
    session_id: kr_protocol::ids::SessionId,
    parent_grant_id: kr_protocol::ids::GrantId,
) -> kr_protocol::grant::Grant {
    let (mut grant, _) = super::super::tests::granted(
        kr_protocol::grant::GrantExpiry::Never,
        controller.policy().authority_revision(),
    );
    grant.parent_grant_id = Nullable::some(parent_grant_id);
    grant.issuer_device_id = controller.sharing().host_device_id();
    grant.recipient_device_id = device_id;
    grant.session_selector = kr_protocol::grant::SessionSelector::These {
        session_ids: [session_id].into_iter().collect(),
    };
    grant.actions = [ActionRight::SessionView].into_iter().collect();
    controller
        .sharing()
        .grants()
        .issue(
            &crate::grants::GrantRecord {
                grant: grant.clone(),
                session_id: Some(session_id),
                issued_at_ms: 1,
                activated_at_ms: Some(2),
                revoked_at_ms: None,
                revoked_by_parent: None,
            },
            || Ok(()),
        )
        .expect("the share is written");
    grant
}

/// An answer that fitted the frame a device can receive, until what names this host was taken out
/// of it, is refused as too large and not written in a size the stream would end the connection
/// for, unless it answers an action or is kept from an earlier submission of one, which is told as
/// an outcome that is unknown; a notification in the same case is not written, and the connection
/// ends.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_answer_the_hosts_edits_make_too_large_for_the_device_is_not_written() {
    use kr_protocol::envelope::{Notification, Outcome, ParamsValue, Response};
    use kr_protocol::ids::{
        EventSequence, EventType, RequestId, SessionEpoch, SessionId, StreamId,
    };
    use kr_protocol::session::{
        ClosureReason, ClosureRecord, Durability, OwnershipCoverage, SurvivingResource,
    };

    #[derive(serde::Serialize)]
    struct Closures {
        closures: Vec<ClosureRecord>,
    }
    let size = |frame: &ControlFrame| {
        kr_cbor::encoded_len(&kr_cbor::to_canonical_value(frame).expect("a frame encodes"))
    };
    let closures: Vec<ClosureRecord> = (0..8)
        .map(|_| ClosureRecord {
            session_id: SessionId::new(kr_ipc::new_uuid()),
            session_epoch: SessionEpoch::V1,
            reason: ClosureReason::RootExit,
            root_exit_code: Nullable::null(),
            root_signal: Nullable::null(),
            terminated: Vec::new(),
            surviving: vec![SurvivingResource {
                kind: "unestablished".to_owned(),
                detail: "/sys/fs/cgroup is not the unified control group hierarchy".to_owned(),
            }],
            ownership_coverage: OwnershipCoverage::Incomplete,
            durability: Durability::Durable,
            closed_at_ms: kr_protocol::scalars::TimestampMs::new(1),
        })
        .collect();
    let answer = ControlFrame::Response(Response {
        request_id: RequestId::new(9),
        outcome: Outcome::Ok(
            ParamsValue::from_typed(&Closures {
                closures: closures.clone(),
            })
            .expect("encodes"),
        ),
    });
    let notice = ControlFrame::Notification(Notification {
        stream_id: StreamId::new("session").expect("a stream"),
        sequence: EventSequence::new(1),
        event_type: EventType::new(kr_protocol::session::SESSION_CLOSED_EVENT)
            .expect("an event type"),
        payload: ParamsValue::from_typed(&closures[0]).expect("encodes"),
    });
    let shown =
        |frame: &ControlFrame| super::super::device_errors::frame_for_a_device(frame).into_owned();
    let (answer_before, answer_after) = (size(&answer), size(&shown(&answer)));
    let (notice_before, notice_after) = (size(&notice), size(&shown(&notice)));
    assert!(answer_after > answer_before && notice_after > notice_before);

    let temp = kr_ipc::testing::TempHost::create();
    let controller = super::super::tests::daemon(&temp).await;

    // What a peer says it can receive is the whole frame, its length prefix included.
    let receiving = |payload: usize| kr_protocol::hello::ReceiveLimits {
        max_control_frame_len: kr_protocol::scalars::U64::new(
            (payload + kr_protocol::frame::FRAME_LENGTH_PREFIX_LEN) as u64,
        ),
        ..kr_protocol::hello::ReceiveLimits::default()
    };

    // The limit the original fits and the edited answer does not: the answer is refused.
    let stream = HeldStream::new(false);
    stream.writer.add_permits(2);
    let limited = output_receiving(&controller, &stream, &receiving(answer_before));
    assert!(limited.send(&answer).await, "the refusal is written");
    let ControlFrame::Response(Response {
        request_id,
        outcome: Outcome::Error(refused),
    }) = stream.frames().remove(0)
    else {
        panic!("the answer was written although it no longer fits");
    };
    assert_eq!(request_id, RequestId::new(9));
    assert_eq!(refused.code, kr_protocol::error::ErrorCode::InvalidArgument);
    // The answer to an action is the worker's to have carried out, so the same limit does not
    // tell the device that the action was refused. The control is the answer to a read, above.
    let stream = HeldStream::new(false);
    stream.writer.add_permits(2);
    let limited = output_receiving(&controller, &stream, &receiving(answer_before));
    assert_eq!(
        limited
            .write_held(&answer, &[], None, Answers::Action, None)
            .await,
        Written::Sent
    );
    let ControlFrame::Response(Response {
        outcome: Outcome::Error(unknown),
        ..
    }) = stream.frames().remove(0)
    else {
        panic!("the answer was written although it no longer fits");
    };
    assert_eq!(unknown.code, kr_protocol::error::ErrorCode::OutcomeUnknown);
    assert_eq!(unknown.message, super::outcome_not_shown().message);
    // So does an answer kept from an earlier submission of the action, whatever it was.
    let stream = HeldStream::new(false);
    stream.writer.add_permits(2);
    let limited = output_receiving(&controller, &stream, &receiving(answer_before));
    assert_eq!(
        limited
            .write_held(
                &answer,
                &[],
                None,
                a_kept_answer_never_asked(&controller),
                None
            )
            .await,
        Written::Sent
    );
    let ControlFrame::Response(Response {
        outcome: Outcome::Error(unknown),
        ..
    }) = stream.frames().remove(0)
    else {
        panic!("the kept answer was written although it no longer fits");
    };
    assert_eq!(unknown.code, kr_protocol::error::ErrorCode::OutcomeUnknown);
    assert_eq!(unknown.message, super::outcome_not_shown().message);
    // A result is unknown to the one and the other. What tells them apart is an answer that says
    // the action did not happen, which the edits make larger: it is refused as too large to an
    // action's device, and unknown when it was kept, so that a device that may not read it cannot
    // tell it from a result.
    let refused = ControlFrame::Response(Response {
        request_id: RequestId::new(9),
        outcome: Outcome::Error(kr_protocol::error::ProtocolError::new(
            kr_protocol::error::ErrorCode::DraftConflict,
            "/Users/ric/work",
        )),
    });
    let refused_before = size(&refused);
    assert!(size(&shown(&refused)) > refused_before);
    for (answers, code) in [
        (
            Answers::Action,
            kr_protocol::error::ErrorCode::InvalidArgument,
        ),
        (
            a_kept_answer_never_asked(&controller),
            kr_protocol::error::ErrorCode::OutcomeUnknown,
        ),
    ] {
        let stream = HeldStream::new(false);
        stream.writer.add_permits(2);
        let limited = output_receiving(&controller, &stream, &receiving(refused_before));
        assert_eq!(
            limited.write_held(&refused, &[], None, answers, None).await,
            Written::Sent
        );
        let ControlFrame::Response(Response {
            outcome: Outcome::Error(told),
            ..
        }) = stream.frames().remove(0)
        else {
            panic!("the refused answer was written although it no longer fits");
        };
        assert_eq!(told.code, code);
    }
    // A notification has no request to refuse, so the connection ends with nothing written.
    let limited = output_receiving(&controller, &stream, &receiving(notice_before));
    assert!(!limited.send(&notice).await);
    assert_eq!(stream.frames().len(), 1, "nothing of the notification went");

    // The limit the edited answer fits: it is written as edited.
    let stream = HeldStream::new(false);
    stream.writer.add_permits(1);
    let roomy = output_receiving(&controller, &stream, &receiving(answer_after));
    assert!(roomy.send(&answer).await);
    assert_eq!(stream.frames(), vec![shown(&answer)]);
    drop(controller);
}

/// A hook a test hangs on a stream: something that happens in the world as a write is tried.
struct Hook(Box<dyn Fn() + Send + Sync>);

impl std::fmt::Debug for Hook {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("a hook")
    }
}

/// A stream on which the decision a frame is written under is lost at each of its first `attempts`
/// tries, and comes back before the frame is decided again: before such a try the bound the frame
/// stands on passes (`lapse`), the boundary finds that and refuses the try, and a renewal is
/// published (`renew`) before the frame is decided again.
#[derive(Debug)]
struct Losing {
    recording: Arc<Recording>,
    tried: std::sync::atomic::AtomicUsize,
    attempts: usize,
    lapse: Hook,
    renew: Hook,
}

impl FrameSink for Arc<Losing> {
    fn send_while<'a>(
        &'a self,
        frame: &'a ControlFrame,
        admits: kr_transport::codec::Admission<'a>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = kr_transport::Result<bool>> + Send + 'a>>
    {
        Box::pin(async move {
            if self.tried.fetch_add(1, Ordering::SeqCst) < self.attempts {
                (self.lapse.0)();
                if !admits(&mut || {}) {
                    (self.renew.0)();
                    return Ok(false);
                }
            }
            Ok(admits(&mut || {
                self.recording
                    .0
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(frame.clone());
            }))
        })
    }

    fn close(&self) {}
}

/// An answer whose decision held every time it was asked, and was lost before each of the writes
/// the boundary makes (a lease that ran out and was renewed as the answer was about to go), is not
/// written. What the device is told follows what the answer leaves open: an answer to an action
/// that may have been carried out is told as an outcome that is unknown, and the word that asks it
/// to try again is for the answer to a read, which carries out nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_answer_whose_decision_is_lost_before_every_write_is_told_by_what_it_leaves_open() {
    use kr_protocol::envelope::{Outcome, ParamsValue, Response};
    use kr_protocol::error::ErrorCode;

    for (action, told) in [
        (true, ErrorCode::OutcomeUnknown),
        (false, ErrorCode::ResourceUnavailable),
    ] {
        let temp = kr_ipc::testing::TempHost::create();
        let (continuous, wall, clocks) = super::super::tests::manual_clocks();
        // The daemon's own first passes read both clocks and raise the host's floor to the moment
        // the continuous clock implies. They are over before the case moves that clock: a pass
        // that came after a lapse would put the floor past the renewed lease's end, and the lease
        // would be refused as ended.
        let controller = super::super::tests::daemon_on_clocks_to_move(&temp, clocks).await;
        let now = wall.load(Ordering::SeqCst);
        let (organisation, grant, _connection, _asked) = member(&controller, 0x47, now);
        let organisation = Arc::new(organisation);
        let renewals = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let recording = Arc::new(Recording::default());
        let stream = Arc::new(Losing {
            recording: Arc::clone(&recording),
            tried: std::sync::atomic::AtomicUsize::new(0),
            attempts: super::RELAY_DECISIONS,
            lapse: Hook(Box::new({
                let (controller, wall) = (Arc::clone(&controller), Arc::clone(&wall));
                move || {
                    // Past the end of the lease the frame was last decided under. Time passes on
                    // both clocks, and no reader of them sees one moved without the other.
                    controller
                        .lifetimes()
                        .clock_trust()
                        .while_no_reader_reads(|| {
                            continuous.advance(Duration::from_secs(15 * 60 + 30));
                            wall.fetch_add(15 * 60_000 + 30_000, Ordering::SeqCst);
                        });
                }
            })),
            renew: Hook(Box::new({
                let (controller, grant) = (Arc::clone(&controller), grant.clone());
                move || {
                    let renewed = renewals.fetch_add(1, Ordering::SeqCst) + 1;
                    super::super::tests::renew_member(
                        &controller,
                        &organisation,
                        &grant,
                        wall.load(Ordering::SeqCst) + renewed * 60_000,
                        &[ActionRight::SessionView],
                    )
                    .expect("the renewal is written down")
                    .expect("the renewal installs");
                }
            })),
        });
        let connection = super::RemoteConnection::for_test_writing_to(
            &controller,
            record_for(&grant),
            Box::new(Arc::clone(&stream)),
        );
        let asked = connection
            .ask(None, Method::SessionList.entry(), false)
            .expect("the lease answers for the member's grant");
        let asked = if action {
            asked.answering(Method::SessionRename)
        } else {
            asked
        };
        let answered = super::decision::Answered {
            frame: ControlFrame::Response(Response {
                request_id: kr_protocol::ids::RequestId::new(1),
                outcome: Outcome::Ok(ParamsValue::empty()),
            }),
            asked: Some(asked),
        };
        assert!(
            connection.write_answer(connection.output(), answered).await,
            "the connection stands"
        );
        assert_eq!(
            stream.tried.load(Ordering::SeqCst),
            super::RELAY_DECISIONS + 1,
            "every try of the answer was lost, and the refusal was then written"
        );
        let frames = recording.frames();
        let [
            ControlFrame::Response(Response {
                outcome: Outcome::Error(refusal),
                ..
            }),
        ] = frames.as_slice()
        else {
            panic!("the answer, or nothing but a refusal, was written: {frames:?}");
        };
        assert_eq!(refusal.code, told, "{refusal:?}");
        drop(controller);
    }
}

/// KR-REQ-09.09: the registration check of a network connection reads the fence this host owes
/// after the last lock that it takes. The authority feed's check takes the connection's shares
/// lock, and a fence published while it waits for that lock is read afterwards: the check refuses,
/// and the write or the reply it stands for does not land. The control: with no fence the check
/// passes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_registration_check_that_waits_for_the_shares_lock_meets_a_fence_owed_in_the_wait() {
    for owed in [false, true] {
        let temp = kr_ipc::testing::TempHost::create();
        let controller = super::super::tests::daemon(&temp).await;
        let (connection, _recording) =
            paired_connection(&controller, 71, &[ActionRight::SessionView]);
        let admission = crate::authority::AdmittedMutation {
            connection_id: connection.connection_id,
            admitted_revision: connection
                .admitted_at()
                .await
                .expect("the connection is admitted"),
            deadline: None,
        };
        let (arrived, go) = controller.pause_before_the_shares_lock();
        let checking = {
            let controller = Arc::clone(&controller);
            tokio::task::spawn_blocking(move || controller.check_registration(&admission))
        };
        // The check has read the fence once and is at the shares lock, where it waits.
        tokio::task::spawn_blocking(move || {
            arrived.recv_timeout(std::time::Duration::from_secs(30))
        })
        .await
        .expect("the wait ends")
        .expect("the check reaches the shares lock");
        controller.hold_fence(owed);
        go.send(()).expect("the check goes on");
        let checked = checking.await.expect("the check ends");
        controller.hold_fence(false);
        assert_eq!(
            checked.is_err(),
            owed,
            "a fence owed in the wait: {owed}: {checked:?}"
        );
    }
}

/// KR-REQ-09.09: the admission check a service asks inside its transaction reads the fence this
/// host owes after the last lock that it takes, as the registration check does. A fence published
/// while the authority feed's check waits for the connection's shares lock is read afterwards and
/// the check refuses. The control: with no fence the check passes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_admission_check_that_waits_for_the_shares_lock_meets_a_fence_owed_in_the_wait() {
    for owed in [false, true] {
        let temp = kr_ipc::testing::TempHost::create();
        let controller = super::super::tests::daemon(&temp).await;
        let (connection, _recording) =
            paired_connection(&controller, 72, &[ActionRight::SessionView]);
        let admission = crate::authority::AdmittedMutation {
            connection_id: connection.connection_id,
            admitted_revision: controller.policy().authority_revision(),
            deadline: controller.clock.now().checked_add(Duration::from_secs(60)),
        };
        let registry = controller.registry.lock().await;
        let (arrived, go) = controller.pause_before_the_shares_lock();
        let releasing = {
            let controller = Arc::clone(&controller);
            tokio::spawn(async move {
                // The check has read the fence once and is at the shares lock, where it waits.
                tokio::task::spawn_blocking(move || {
                    arrived.recv_timeout(std::time::Duration::from_secs(30))
                })
                .await
                .expect("the wait ends")
                .expect("the check reaches the shares lock");
                controller.hold_fence(owed);
                go.send(()).expect("the check goes on");
            })
        };
        let checked =
            tokio::task::block_in_place(|| controller.check_admission(&registry, &admission));
        releasing.await.expect("the release ends");
        controller.hold_fence(false);
        assert_eq!(
            checked.is_err(),
            owed,
            "a fence owed in the wait: {owed}: {checked:?}"
        );
    }
}

/// KR-REQ-09.09: the network writer reads the pairing grant's own expiry once more after the locks
/// that its bounds take, immediately before the bytes are handed to the transport. The wall clock
/// passes the expiry while the second reading of the bounds waits for the connection's shares
/// lock, after the writer's first reading of the expiry: the answer is not written, and the
/// connection ends. The control: with the clock before the expiry the answer is written.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_answer_whose_grant_expires_while_the_writer_waits_for_the_shares_lock_is_not_written() {
    for lapsed in [false, true] {
        let temp = kr_ipc::testing::TempHost::create();
        let (_continuous, wall, clocks) = super::super::tests::manual_clocks();
        let controller = super::super::tests::daemon_on(&temp, clocks).await;
        let expires_at_ms = wall.load(Ordering::SeqCst) + 10 * 60 * 1000;
        let recording = Arc::new(Recording::default());
        let connection = paired_connection_expiring(
            &controller,
            75,
            &[ActionRight::SessionView],
            kr_protocol::grant::GrantExpiry::At {
                expires_at_ms: kr_protocol::scalars::TimestampMs::new(expires_at_ms),
            },
            Box::new(Arc::clone(&recording)),
        );
        let answered = connection
            .answer_now(ControlFrame::Request(listing(1)))
            .await
            .expect("an answer");
        // The first reading of the bounds is the writer's decision before its attempt, and the
        // second is the attempt's own, after the attempt read the grant's expiry for the first time.
        let (arrived, go) = controller.pause_before_the_shares_lock();
        let writing = tokio::spawn(async move {
            let stood = connection.write_answer(connection.output(), answered).await;
            (stood, connection)
        });
        tokio::task::spawn_blocking(move || {
            arrived.recv_timeout(std::time::Duration::from_secs(30))
        })
        .await
        .expect("the wait ends")
        .expect("the writer's decision reaches the shares lock");
        let (arrived, go_again) = controller.pause_before_the_shares_lock();
        go.send(()).expect("the decision goes on");
        tokio::task::spawn_blocking(move || {
            arrived.recv_timeout(std::time::Duration::from_secs(30))
        })
        .await
        .expect("the wait ends")
        .expect("the attempt's bounds reach the shares lock");
        if lapsed {
            wall.store(expires_at_ms + 1_000, Ordering::SeqCst);
        }
        go_again.send(()).expect("the attempt goes on");
        let (stood, connection) = writing.await.expect("the write ends");
        let written = recording.frames();
        if lapsed {
            assert!(!stood, "the connection ends");
            assert!(
                written.is_empty(),
                "nothing was handed to the transport: {written:?}"
            );
        } else {
            assert!(stood, "the connection stands");
            assert!(
                matches!(
                    written.as_slice(),
                    [ControlFrame::Response(kr_protocol::envelope::Response {
                        outcome: kr_protocol::envelope::Outcome::Ok(_),
                        ..
                    })]
                ),
                "the answer was written: {written:?}"
            );
        }
        drop(connection);
        drop(controller);
    }
}

/// When another device's barrier moves the revision, against the two calls of `admits` that the
/// stream's sender makes before the first byte of a frame goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BarrierAt {
    /// Never: the control.
    Never,
    /// Before the sender's first, empty call of `admits`.
    BeforeTheFirstCall,
    /// After that call, while the peer has room for none of the rest of the frame.
    WhileThePeerHasNoRoom,
}

/// KR-REQ-09.12: the stream's sender calls `admits` twice for one frame: first with an empty
/// attempt, before anything is written, and again with the bytes. The first call that passes
/// counts as a byte that may have gone, so a refusal at the second call, which a revision that
/// another device's barrier moved gives a kept answer admitted under the old one, resets the
/// stream and closes the connection, where a refusal at the first call leaves the stream whole and
/// the answer is decided again. This pins what the writer does for both, and the control writes
/// the whole answer. The watch that polls while the write waits ends the write the same way when
/// its poll comes first, so the second row holds whichever of the two sees the barrier. The test
/// stream records a first part at the peer after the first call; the production sender writes
/// nothing in that call, so there the second call can refuse with no byte of the frame gone, and
/// the codec still resets the stream.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refusal_after_the_senders_first_empty_call_closes_the_connection() {
    use crate::service::Reach;

    for barrier_at in [
        BarrierAt::Never,
        BarrierAt::BeforeTheFirstCall,
        BarrierAt::WhileThePeerHasNoRoom,
    ] {
        let temp = kr_ipc::testing::TempHost::create();
        let controller = super::super::tests::daemon(&temp).await;
        let stream = HeldStream::new(true);
        let authority = authority_for(
            &controller,
            ActorId::new("device:test").expect("a principal"),
        );
        let footing = controller.footing_of_a_network_request(
            authority.connection_id,
            controller.policy().authority_revision(),
            &authority.latch,
        );
        let output = Arc::new(RemoteOutput::writing_to(
            Box::new(Arc::clone(&stream)),
            authority,
        ));
        let writing = tokio::spawn({
            let output = Arc::clone(&output);
            async move {
                output
                    .write_held(&batch(), &[], None, Answers::Kept(footing), None)
                    .await
            }
        });
        let barrier = || async {
            let other = DeviceId::new(kr_ipc::new_uuid());
            let debt = controller
                .owe_debt("the revocation of a device", Reach::Device(other))
                .expect("the debt is written");
            let own = controller.publish_debts(&[(debt, Reach::Device(other))]);
            controller
                .barrier(own)
                .await
                .expect("the barrier is raised");
        };
        // The writer has started to wait for the stream's writer.
        stream.waited(1).await;
        if barrier_at == BarrierAt::BeforeTheFirstCall {
            barrier().await;
        }
        stream.writer.add_permits(1);
        if barrier_at == BarrierAt::WhileThePeerHasNoRoom {
            // The first call passed and the peer took the first part: the second wait.
            stream.waited(1).await;
            assert_eq!(stream.reached(), vec![Reached::Part]);
            barrier().await;
        }
        if barrier_at != BarrierAt::BeforeTheFirstCall {
            stream
                .room
                .as_ref()
                .expect("the peer stops reading")
                .add_permits(1);
        }
        let written = writing.await.expect("the write ends");
        match barrier_at {
            BarrierAt::Never => {
                assert_eq!(written, Written::Sent, "the control");
                assert_eq!(stream.frames(), vec![batch()]);
                assert!(!stream.closed());
            }
            BarrierAt::BeforeTheFirstCall => {
                assert_eq!(written, Written::Undecided, "refused at the first call");
                assert!(stream.reached().is_empty());
                assert!(!stream.closed(), "the stream is whole");
            }
            BarrierAt::WhileThePeerHasNoRoom => {
                assert_eq!(
                    written,
                    Written::Withdrawn,
                    "refused at the second call, after the first counted as begun"
                );
                assert_eq!(stream.reached(), vec![Reached::Part]);
                assert!(
                    stream.frames().is_empty(),
                    "no frame reached the peer whole"
                );
                assert!(stream.closed(), "the connection is closed");
            }
        }
        drop(output);
        drop(controller);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_partial_session_list_stops_if_privacy_changes_before_the_next_write() {
    use crate::service::a_read_that_meets_a_worker_on_its_way_out::{Scripted, scripted};
    for change in [false, true] {
        let script = Scripted::new();
        script.show_application("sample-script.py");
        let world = scripted(&script).await;
        let stream = HeldStream::new(true);
        let connection = paired_connection_writing_to(
            &world.controller,
            88,
            &[ActionRight::SessionView],
            Box::new(Arc::clone(&stream)),
        );
        let answer = connection
            .answer_now(ControlFrame::Request(listing(1)))
            .await
            .expect("a list");
        stream.writer.add_permits(1);
        let (stood, ()) = tokio::time::timeout(WAIT_BOUND, async {
            tokio::join!(
                connection.write_answer(connection.output(), answer),
                async {
                    stream.waited(2).await;
                    assert_eq!(stream.reached(), [Reached::Part]);
                    assert!(
                        world
                            .controller
                            .privacy
                            .state()
                            .changeable_within(Duration::from_secs(1))
                    );
                    if change {
                        super::tests::privacy_mode_is_turned_on(&world.controller).await;
                    }
                    stream
                        .room
                        .as_ref()
                        .expect("a partial write")
                        .add_permits(1);
                }
            )
        })
        .await
        .expect("the writer stops or delivers the reply");
        assert!(stood != change, "the partial list outlived its generation");
        assert_eq!(stream.closed(), change);
        assert_eq!(stream.frames().len(), usize::from(!change));
        world.serving.abort();
    }
}
