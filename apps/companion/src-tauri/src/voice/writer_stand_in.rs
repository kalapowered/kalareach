//! A connection whose writer a case holds, cuts or leaves waiting, and the reach to a host made of
//! such connections.
//!
//! The connection follows what a network connection's control stream does when frames are written
//! to it. One frame is put on the stream at a time, and a frame waits for the writer until the one
//! before it is whole. A frame that is dropped while it is half written leaves the stream in the
//! middle of it and ends the connection, so that the peer reads a frame that never completes; the
//! stream then takes no frame at all. A bounded send looks at the time before it takes a frame, and
//! its time ending while the frame is written ends the send first.
//!
//! A case says what becomes of each frame it sends by the method's name: it goes whole and is
//! answered, it stops half written until the case lets it go or a time has passed, it is cut, it
//! goes whole and the connection ends before an answer, or it goes whole and nothing answers.
//!
//! The host answers a heartbeat with the news it holds. A case gives the host news, and a heartbeat
//! that acknowledges an item makes the host forget it, so an item that was not acknowledged comes
//! again in the answer to the next heartbeat.

use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use kr_client::pairing::paired::PairedHost;
use kr_client::transport::{ControlTransport, SendOutcome, TransportFuture};
use kr_client::{ClientError, Session};
use kr_crypto::keys::AuthorisationKeyPair;
use kr_protocol::envelope::{ControlFrame, MutationRequest, Outcome, ParamsValue, Response};
use kr_protocol::hello::{ActionWindow, ReceiveLimits};
use kr_protocol::ids::{
    ActionWindowId, BootEpoch, ConnectionId, DeviceId, DeviceKeyRevision, EnvironmentId, GrantId,
};
use kr_protocol::method::Method;
use kr_protocol::scalars::{CanonicalSet, DurationMs, Nullable, TimestampMs, U64, Uuid};
use kr_protocol::voice::{VoiceStopParams, VoiceStopResult};
use kr_protocol::voice_host::{
    VoiceControlAnswer, VoiceControlArm, VoiceControlParams, VoiceHostCallState, VoiceNews,
};
use tokio::sync::{Mutex as AsyncMutex, Notify, mpsc, watch};
use tokio::time::Instant;

use super::host::{CallHost, Choice, HostReach, Pairing, Reaching, reusable};
use crate::connection::Unopened;
use crate::error::{CommandError, Result};

/// What becomes of the next frame of a method that is put on the connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Fate {
    /// It goes whole, and the host answers it.
    Whole,
    /// Part of it goes and the writer stops there, until the case lets the parked frames go; then
    /// the frame completes and is answered. A frame whose send is dropped meanwhile is cut.
    Park,
    /// Part of it goes and the writer stops there for this long on the clock, counted from the
    /// moment the writer took the frame; then the frame completes and is answered, with nothing
    /// for the case to do. A frame whose send is dropped meanwhile is cut.
    ParkFor(Duration),
    /// Part of it goes, and the connection ends with it.
    Cut,
    /// It goes whole, and the connection ends before an answer.
    WholeThenEnd,
    /// It goes whole, and nothing answers it.
    WholeUnanswered,
}

/// How many frames of one method the connection was given.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Counts {
    /// Frames offered to the writer, one that still waits for it included.
    pub started: usize,
    /// Frames that went whole.
    pub whole: usize,
    /// Frames of which a part went, and the connection ended with it.
    pub cut: usize,
}

/// The stream's writer: whether it stands in the middle of a frame.
struct Wire {
    mid_frame: bool,
}

#[derive(Default)]
struct Book {
    script: BTreeMap<String, VecDeque<Fate>>,
    counts: BTreeMap<String, Counts>,
    /// The news the host holds, which a heartbeat that acknowledges an item makes it forget.
    news: Vec<VoiceNews>,
    /// What each heartbeat that was answered acknowledged, in the order the host read them.
    acknowledged: Vec<u64>,
    /// Where the clock stood when the writer took the last frame of a fate that waits for a time.
    parked_at: Option<Instant>,
}

/// A connection to a host whose writer the case governs.
#[derive(Debug)]
pub(super) struct WriterStandIn {
    id: ConnectionId,
    /// How many mutations the connection allows to be outstanding.
    places: U64,
    wire: AsyncMutex<Wire>,
    book: Mutex<Book>,
    replies: mpsc::UnboundedSender<ControlFrame>,
    received: AsyncMutex<mpsc::UnboundedReceiver<ControlFrame>>,
    ended: watch::Sender<bool>,
    released: watch::Sender<bool>,
    moved: Notify,
}

impl std::fmt::Debug for Wire {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Wire")
    }
}

impl std::fmt::Debug for Book {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Book")
    }
}

/// The method a frame asks, as its name.
fn method_of(frame: &ControlFrame) -> String {
    match frame {
        ControlFrame::Mutation(request) => request.method.as_str().to_owned(),
        ControlFrame::Request(request) => request.method.as_str().to_owned(),
        _ => String::new(),
    }
}

impl WriterStandIn {
    /// A session over a connection of its own, and the connection.
    pub(super) fn session(byte: u8) -> (Arc<Session>, Arc<Self>) {
        Self::session_with_places(
            byte,
            ReceiveLimits::default().max_outstanding_mutations.get(),
        )
    }

    /// As [`Self::session`], over a connection that allows `places` mutations to be outstanding.
    pub(super) fn session_with_places(byte: u8, places: u64) -> (Arc<Session>, Arc<Self>) {
        let (replies, received) = mpsc::unbounded_channel();
        let connection = Arc::new(Self {
            id: ConnectionId::new(Uuid::from_bytes([byte; 16])),
            places: U64::new(places),
            wire: AsyncMutex::new(Wire { mid_frame: false }),
            book: Mutex::new(Book::default()),
            replies,
            received: AsyncMutex::new(received),
            ended: watch::channel(false).0,
            released: watch::channel(false).0,
            moved: Notify::new(),
        });
        let session = Session::start(Arc::clone(&connection) as Arc<dyn ControlTransport>)
            .expect("a session starts over the connection");
        (Arc::new(session), connection)
    }

    /// Says what becomes of the next frames of `method`, one fate for each; a frame after the last
    /// goes whole.
    pub(super) fn script(&self, method: Method, fates: impl IntoIterator<Item = Fate>) {
        self.book
            .lock()
            .expect("the book")
            .script
            .entry(method.as_str().to_owned())
            .or_default()
            .extend(fates);
    }

    /// Lets the frames that stop half written go on to their end, and every one that stops after
    /// this.
    pub(super) fn release_parked(&self) {
        self.released.send_replace(true);
    }

    /// Gives the host news that it holds until a heartbeat acknowledges it.
    pub(super) fn host_holds(&self, news: impl IntoIterator<Item = VoiceNews>) {
        self.book.lock().expect("the book").news.extend(news);
    }

    /// What each heartbeat the host answered acknowledged, in the order the host read them.
    pub(super) fn acknowledged(&self) -> Vec<u64> {
        self.book.lock().expect("the book").acknowledged.clone()
    }

    /// Where the clock stood when the writer took the last frame that waits for a time
    /// ([`Fate::ParkFor`]).
    pub(super) fn parked_at(&self) -> Option<Instant> {
        self.book.lock().expect("the book").parked_at
    }

    /// What became of the frames of `method` so far.
    pub(super) fn counts(&self, method: Method) -> Counts {
        self.book
            .lock()
            .expect("the book")
            .counts
            .get(method.as_str())
            .copied()
            .unwrap_or_default()
    }

    /// Waits until `count` frames of `method` have been offered to the writer.
    pub(super) async fn until_started(&self, method: Method, count: usize) {
        loop {
            let moved = self.moved.notified();
            tokio::pin!(moved);
            moved.as_mut().enable();
            if self.counts(method).started >= count {
                return;
            }
            moved.await;
        }
    }

    fn count(&self, method: &str, change: impl FnOnce(&mut Counts)) {
        change(
            self.book
                .lock()
                .expect("the book")
                .counts
                .entry(method.to_owned())
                .or_default(),
        );
        self.moved.notify_waiters();
    }

    fn fate_of(&self, method: &str) -> Fate {
        self.book
            .lock()
            .expect("the book")
            .script
            .get_mut(method)
            .and_then(VecDeque::pop_front)
            .unwrap_or(Fate::Whole)
    }

    /// The news the host answers a heartbeat with. The heartbeat acknowledges the items it has read,
    /// and the host forgets those.
    fn news_for(&self, request: &MutationRequest) -> Vec<VoiceNews> {
        let mut book = self.book.lock().expect("the book");
        if let Ok(VoiceControlParams {
            arm: VoiceControlArm::Heartbeat { after_seq },
            ..
        }) = request.params.to_typed::<VoiceControlParams>()
        {
            book.acknowledged.push(after_seq.get());
            book.news.retain(|item| item.seq.get() > after_seq.get());
        }
        book.news.clone()
    }

    /// The host's answer to a frame that went whole, when the method is one it answers.
    fn answer_to(&self, frame: &ControlFrame) {
        let ControlFrame::Mutation(request) = frame else {
            return;
        };
        let answer = match request.method.as_str() {
            name if name == Method::VoiceStop.as_str() => {
                let Ok(params) = request.params.to_typed::<VoiceStopParams>() else {
                    return;
                };
                ParamsValue::from_typed(&VoiceStopResult {
                    voice_session_id: params.voice_session_id,
                    revoked_grant_id: GrantId::new(kr_ipc::new_uuid()),
                    revoked_at_ms: TimestampMs::new(1),
                    broker_notified: true,
                    sessions_left_running: CanonicalSet::new(),
                    barrier: Nullable::null(),
                })
            }
            name if name == Method::VoiceControl.as_str() => {
                ParamsValue::from_typed(&VoiceControlAnswer::Heartbeat {
                    state: VoiceHostCallState::Open,
                    remaining_seconds: 1_700,
                    news: self.news_for(request),
                    dropped: false,
                    provider_close: Nullable::null(),
                })
            }
            _ => return,
        };
        if let Ok(value) = answer {
            let _ = self.replies.send(ControlFrame::Response(Response {
                request_id: request.request_id,
                outcome: Outcome::Ok(value),
            }));
        }
    }

    /// Puts one frame on the stream under the writer's turn, as its fate says.
    async fn put(&self, writing: &mut Writing<'_>, frame: &ControlFrame) -> Written {
        match self.fate_of(&writing.method) {
            Fate::Whole => {
                self.went_whole(&writing.method);
                self.answer_to(frame);
                Written::Whole
            }
            Fate::Park => {
                writing.wire.mid_frame = true;
                let _ = self
                    .released
                    .subscribe()
                    .wait_for(|released| *released)
                    .await;
                writing.wire.mid_frame = false;
                self.went_whole(&writing.method);
                self.answer_to(frame);
                Written::Whole
            }
            Fate::ParkFor(wait) => {
                writing.wire.mid_frame = true;
                self.book.lock().expect("the book").parked_at = Some(Instant::now());
                tokio::time::sleep(wait).await;
                writing.wire.mid_frame = false;
                self.went_whole(&writing.method);
                self.answer_to(frame);
                Written::Whole
            }
            Fate::Cut => {
                writing.wire.mid_frame = true;
                writing.armed = false;
                self.count(&writing.method, |counts| counts.cut += 1);
                self.close();
                Written::Cut
            }
            Fate::WholeThenEnd => {
                self.went_whole(&writing.method);
                self.close();
                Written::Whole
            }
            Fate::WholeUnanswered => {
                self.went_whole(&writing.method);
                Written::Whole
            }
        }
    }

    fn went_whole(&self, method: &str) {
        self.count(method, |counts| counts.whole += 1);
    }
}

/// How a frame came out on the stream.
enum Written {
    Whole,
    Cut,
}

/// The stream's writer while one frame is put on it. A frame that stops in the middle when this is
/// dropped leaves the stream there and ends the connection.
struct Writing<'a> {
    connection: &'a WriterStandIn,
    wire: tokio::sync::MutexGuard<'a, Wire>,
    method: String,
    armed: bool,
}

impl<'a> Writing<'a> {
    fn of(
        connection: &'a WriterStandIn,
        wire: tokio::sync::MutexGuard<'a, Wire>,
        method: String,
    ) -> Self {
        Self {
            connection,
            wire,
            method,
            armed: true,
        }
    }

    /// Whether the stream takes no frame at all: it stands in the middle of a frame, or the
    /// connection ended.
    fn takes_nothing(&mut self) -> bool {
        let nothing = self.wire.mid_frame || !self.connection.can_send();
        if nothing {
            self.armed = false;
        }
        nothing
    }
}

impl Drop for Writing<'_> {
    fn drop(&mut self) {
        if self.armed && self.wire.mid_frame {
            self.connection
                .count(&self.method, |counts| counts.cut += 1);
            self.connection.close();
        }
    }
}

impl ControlTransport for WriterStandIn {
    fn host_states_placement_reading(&self) -> bool {
        false
    }

    fn connection_id(&self) -> ConnectionId {
        self.id
    }

    fn limits(&self) -> ReceiveLimits {
        ReceiveLimits {
            max_outstanding_mutations: self.places,
            ..ReceiveLimits::default()
        }
    }

    fn initial_action_window(&self) -> ActionWindow {
        ActionWindow {
            action_window_id: ActionWindowId::new("window-1").expect("a window"),
            connection_id: self.id,
            boot_epoch: BootEpoch::new(1),
            issued_at_ms: TimestampMs::new(1),
            valid_for_ms: DurationMs::new(60_000),
        }
    }

    fn ended_by_this_device(&self) -> Option<kr_client::transport::DeviceEnd> {
        None
    }

    /// Waits for the writer with no bound, and never looks at what a bounded send looks at: a
    /// writer in the middle of a frame or a connection that ended makes the write itself fail.
    fn send<'a>(&'a self, frame: &'a ControlFrame) -> TransportFuture<'a, ()> {
        Box::pin(async move {
            let method = method_of(frame);
            self.count(&method, |counts| counts.started += 1);
            let wire = self.wire.lock().await;
            let mut writing = Writing::of(self, wire, method);
            if writing.wire.mid_frame || self.is_closed() {
                writing.armed = false;
                return Err(ClientError::ConnectionEnded);
            }
            match self.put(&mut writing, frame).await {
                Written::Whole => Ok(()),
                Written::Cut => Err(ClientError::ConnectionEnded),
            }
        })
    }

    fn send_before<'a>(
        &'a self,
        frame: &'a ControlFrame,
        not_after: Instant,
        wanted: &'a (dyn Fn() -> bool + Send + Sync),
    ) -> TransportFuture<'a, SendOutcome> {
        Box::pin(async move {
            let method = method_of(frame);
            self.count(&method, |counts| counts.started += 1);
            let Ok(wire) = tokio::time::timeout_at(not_after, self.wire.lock()).await else {
                return Ok(SendOutcome::NoneWent);
            };
            let mut writing = Writing::of(self, wire, method);
            if writing.takes_nothing() || Instant::now() > not_after || !wanted() {
                return Ok(SendOutcome::NoneWent);
            }
            // The time is read before the frame at every wake, so a time that ends while the frame
            // is written ends the send, whatever the frame is doing.
            tokio::select! {
                biased;
                () = tokio::time::sleep_until(not_after) => {
                    if writing.wire.mid_frame {
                        Ok(SendOutcome::PartWent)
                    } else {
                        Ok(SendOutcome::NoneWent)
                    }
                }
                written = self.put(&mut writing, frame) => Ok(match written {
                    Written::Whole => SendOutcome::Whole,
                    Written::Cut => SendOutcome::PartWent,
                }),
            }
        })
    }

    fn claim_receiver(&self) -> kr_client::error::Result<()> {
        Ok(())
    }

    fn stream_opener(&self) -> Option<Arc<dyn kr_client::transport::StreamOpener>> {
        None
    }

    /// What was answered is read before the connection's end.
    fn recv(&self) -> TransportFuture<'_, Option<ControlFrame>> {
        Box::pin(async move {
            let mut received = self.received.lock().await;
            let mut ended = self.ended.subscribe();
            tokio::select! {
                biased;
                frame = received.recv() => Ok(frame),
                _ = ended.wait_for(|ended| *ended) => Ok(None),
            }
        })
    }

    fn revoke_streams(&self) {}

    fn close(&self) {
        self.ended.send_replace(true);
    }

    fn is_closed(&self) -> bool {
        *self.ended.borrow()
    }
}

/// Lets every task that can run do so, with the clock where it is.
pub(super) async fn let_the_tasks_run() {
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
}

/// Lets the tasks run, with the clock where it is, until `holds`; whether it did.
pub(super) async fn until_it_holds(holds: impl Fn() -> bool) -> bool {
    for _ in 0..50 {
        if holds() {
            return true;
        }
        tokio::task::yield_now().await;
    }
    holds()
}

/// Whether a connection's book of actions comes to hold `count` of them, after the tasks that
/// settle what a cut or a given-up write left have run.
pub(super) async fn the_book_holds(session: &Session, count: usize) -> bool {
    for _ in 0..50 {
        if session.submitted_actions().await.len() == count {
            return true;
        }
        tokio::task::yield_now().await;
    }
    false
}

/// Whether a connection's book of actions is empty, after the tasks that settle what a cut write
/// left have run.
pub(super) async fn the_book_is_empty(session: &Session) -> bool {
    the_book_holds(session, 0).await
}

/// The reach to a host that a case governs: the connection a call was started on, and the
/// connections that are opened for it after.
pub(super) struct ReachStandIn {
    host: CallHost,
    queue: Mutex<VecDeque<Arc<Session>>>,
    asked: AtomicUsize,
    opened: AtomicUsize,
}

impl ReachStandIn {
    /// A reach to the host `host`, which opens one of `queued` for each connection it is asked for
    /// when the one in use is no connection to hand back.
    pub(super) fn new(host: CallHost, queued: impl IntoIterator<Item = Arc<Session>>) -> Arc<Self> {
        Arc::new(Self {
            host,
            queue: Mutex::new(queued.into_iter().collect()),
            asked: AtomicUsize::new(0),
            opened: AtomicUsize::new(0),
        })
    }

    /// How many times a connection to the host was asked for.
    pub(super) fn asked(&self) -> usize {
        self.asked.load(Ordering::SeqCst)
    }

    /// How many connections were opened.
    pub(super) fn opened(&self) -> usize {
        self.opened.load(Ordering::SeqCst)
    }

    /// How many connections are still queued, which nothing has asked for.
    pub(super) fn left(&self) -> usize {
        self.queue.lock().expect("the queue").len()
    }
}

impl HostReach for ReachStandIn {
    fn in_use(&self) -> Result<CallHost> {
        Ok(self.host.clone())
    }

    fn session_to<'a>(
        &'a self,
        _host: &'a PairedHost,
        avoiding: Option<&'a Arc<Session>>,
    ) -> Reaching<'a, Arc<Session>> {
        Box::pin(async move {
            self.asked.fetch_add(1, Ordering::SeqCst);
            if reusable(&self.host.session, avoiding) {
                return Ok(Arc::clone(&self.host.session));
            }
            let next = self.queue.lock().expect("the queue").pop_front();
            match next {
                Some(session) => {
                    self.opened.fetch_add(1, Ordering::SeqCst);
                    Ok(session)
                }
                None => Err(Unopened::Unreached(CommandError::unavailable(
                    "the host could not be reached",
                ))),
            }
        })
    }

    fn pairing(&self, _host: &PairedHost) -> Pairing {
        Pairing::Held
    }

    fn another_host_in_use(&self, _host: &PairedHost) -> Choice {
        Choice::NotAnother
    }

    fn authorisation_key(&self) -> Result<AuthorisationKeyPair> {
        Err(CommandError::refused("this reach holds no key"))
    }
}

/// The host a call belongs to, as a reach hands it out, with `session` as the connection the call
/// was started on.
pub(super) fn call_host(session: Arc<Session>) -> CallHost {
    use kr_protocol::grant::{EnvironmentSelector, GrantExpiry, HistoryScope, SessionSelector};
    use kr_protocol::pairing::{NetworkConfig, ProposedGrant};

    let keys = kr_crypto::keys::DeviceKeys::generate()
        .expect("keys")
        .public_keys();
    CallHost {
        paired: PairedHost {
            host_device_id: DeviceId::new(kr_ipc::new_uuid()),
            host_key_revision: DeviceKeyRevision::new(1),
            host_endpoint_id: keys.transport,
            host_keys: keys,
            network_config: NetworkConfig::empty(),
            device_id: DeviceId::new(kr_ipc::new_uuid()),
            grant_id: GrantId::new(kr_ipc::new_uuid()),
            proposed_grant: ProposedGrant {
                parent_grant_id: Nullable::null(),
                environment_selector: EnvironmentSelector::Any,
                session_selector: SessionSelector::Any,
                actions: CanonicalSet::new(),
                history: HistoryScope {
                    lower_bound_ms: Nullable::null(),
                    include_live_screen: true,
                    named_questions: CanonicalSet::new(),
                    named_approvals: CanonicalSet::new(),
                },
                expiry: GrantExpiry::Never,
                organisation: Nullable::null(),
            },
            name: None,
            paired_at_ms: 0,
            device_key_revision: DeviceKeyRevision::new(1),
        },
        environment_id: EnvironmentId::new(Uuid::from_bytes([7; 16])),
        session,
    }
}
