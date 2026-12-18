//! The worker's private endpoint.
//!
//! Everything that reaches a session goes through here: the `kr` command line attaching directly,
//! and the control daemon proxying a paired device. Both are authenticated by the operating system
//! before a frame is read, and both have to prove what they claim to be:
//!
//! * A client challenges the worker. The worker signs the challenge with the per-session key it
//!   generated at startup, so a descriptor that points somewhere else cannot pass as this session.
//! * A controller answers the worker's challenge with a generation token. Accepting one fences the
//!   previous connection of that generation, so a controller that lost the singleton lock cannot
//!   keep acting through an old connection.
//!
//! # Mutations and the raw input stream
//!
//! A mutation arrives as a mutation envelope and receives a receipt: the intent is committed, the
//! dispatch marker is written before anything external happens, and the outcome is recorded.
//! `input.write` is not one of those. Section 9 makes raw input a separate ordered stream keyed by
//! connection, lease epoch and sequence, with no durable de-duplication and nothing replayed on
//! reconnection, so it arrives as an ordinary request and is ordered by its own sequence.

use std::sync::{Arc, Mutex};

use kr_ipc::endpoint::{Connection, Listener};
use kr_ipc::framed::{FrameReader, PeerState, split};
use kr_ipc::paths::Endpoint;
use kr_ipc::peer::PeerIdentity;
use kr_ipc::verify::{GenerationAcceptance, WorkerIdentity, check_generation_token};
use kr_protocol::actor::{ActorEnvelope, ActorIngress};
use kr_protocol::attachment::{
    AttachmentCapability, AttachmentConfigureParams, AttachmentViewportParams,
    AttachmentViewportResult, GeometryResult, SessionAttachParams, SessionDetachParams,
    TerminalGeometryTransferParams, TerminalResizeParams,
};
use kr_protocol::envelope::{
    ControlEvent, ControlFrame, MutationRequest, Outcome, ParamsValue, Request, Response,
};
use kr_protocol::error::{ErrorCode, ProtocolError};
use kr_protocol::frame::StreamKind;
use kr_protocol::hello::{ActionWindow, PROTOCOL_VERSION};
use kr_protocol::identity::BootIdentity;
use kr_protocol::ids::{
    ActorId, AttachmentId, BootEpoch, ConnectionId, ControllerGeneration, EnvironmentId, RequestId,
    SessionId, StreamId,
};
use kr_protocol::input::{
    InputAcquireParams, InputContent, InputInterruptParams, InputLeaseResult, InputReleaseParams,
    InputWriteParams, InputWriteResult, InterruptAction,
};
use kr_protocol::local::{
    ControllerConnectionRole, LocalClientKind, LocalHello, LocalHelloAck, LocalRole,
};
use kr_protocol::method::{Method, MethodVersion};
use kr_protocol::recovery::{
    AgentInstancesParams, AgentInstancesResult, EventsSnapshotParams, EventsSubscribeParams,
    EventsSubscribeResult, HistoryPageParams, OutputEvent,
};
use kr_protocol::scalars::{AuthorisationKey, CanonicalSet, Nonce256, Nullable, U64};
use kr_protocol::session::{
    ClosureReason, SessionCloseResult, SessionReadParams, SessionReadResult,
};
use kr_protocol::session_external::SessionExternalStartParams;
use kr_protocol::worker::GenerationChallenge;
use kr_protocol::worker_surface;
use kr_transport::clock::{ContinuousClock, ContinuousInstant, SystemContinuousClock};
use kr_transport::window::{AcceptedDeadline, ActionWindowIssuer, MAX_WINDOW_VALIDITY};

use crate::broker::MAX_SNAPSHOT_RESOURCES;
use crate::broker::encode::{EncodeRequest, Encoded};
use crate::broker::prepare::{Preparation, PreparationRequest};
use crate::error::{Result, WorkerError};
use crate::history_filter::retained::{Disclosure, Occasion};
use kr_protocol::projection::ProjectionEvent;

use crate::output::OutputDelivery;
use crate::runtime::SessionRuntime;
use crate::runtime::off_the_executor;
use crate::session::DETACH_HINT;
use crate::session::GrantedInput;
use crate::session::Session;
use crate::trace::Site;

mod boundary;
mod input_lane;
mod overtake;
mod paste;
mod standing;

use boundary::DispatchBoundary;
pub use boundary::DispatchGuard;
pub use paste::{PasteClaimed, PasteRequest, PasteWait, PendingPaste};
use standing::{Limited, Mode, ShownAtAdmission, Sweep};

/// How often the worker replaces a live connection's action window.
///
/// Half the window's validity, which is the schedule the transport uses: an attached terminal that
/// stays open for hours never has to ask for a window, and never holds one that expired while its
/// replacement was in flight. A connection that cannot first-admit a mutation keeps no such clock
/// (`ConnectionFacts::admits_mutations`).
pub const WINDOW_RENEWAL: std::time::Duration =
    std::time::Duration::from_millis(MAX_WINDOW_VALIDITY.as_millis() as u64 / 2);

/// How often a connection a process bridge made is sent a keepalive.
///
/// Section 23 puts the network's keepalive at ten seconds while the connection is active. A Unix
/// socket or a named pipe has no keepalive underneath it, and nothing that reads one directly
/// waits on silence: the operating system tells this worker when its peer has gone, and a client
/// of this host reads until it does. The exception is a bridge, whose invoker ends an attached
/// stream that has said nothing for longer than a few of these, so the connection a bridge's
/// helper makes is sent one on a clock. Every other connection is sent none on a clock: the
/// control daemon holds three to each session and a view can be attached for days, and a clock on
/// each would wake an idle host several times in ten seconds. When such a connection is idle, the
/// window renewal is the only clock the connection loop keeps, and the daemon's attention,
/// descriptions and checks connections, which admit no mutation, keep none.
pub const LOCAL_KEEPALIVE: std::time::Duration = std::time::Duration::from_secs(10);

/// How often the host looks at its own clocks while it is idle.
///
/// Nothing depends on the cadence being fast: every mutation looks at the clocks on its own way
/// through, so a discontinuity that matters to a caller is found by that caller rather than by
/// this. What this is for is the host with nobody asking it anything - a machine that slept for a
/// week, or one whose clock was corrected overnight - where retention and an unresolved clock
/// would otherwise wait for the next request.
pub const HOST_MAINTENANCE: std::time::Duration = std::time::Duration::from_secs(60);

/// How long the privacy call waits for a write of the session's output to its spool that is in
/// flight, before it answers that the history is not yet removed.
///
/// The wait stands on the authority connection's own task, before that connection's next frame,
/// and the write is one batch. A call that gives up here is asked again by the daemon, which
/// repeats its notice until an answer is complete.
const PRIVACY_WRITE_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

/// The shortest a host waits before it looks again at the host's output cap, when it found the host
/// over the cap and another host holding the lock on it. The wait is drawn between this and this
/// plus [`HOST_CAP_RETRY_SPREAD`], so that hosts waiting on the same lock do not look again
/// together.
const HOST_CAP_RETRY_FROM: std::time::Duration = std::time::Duration::from_secs(2);

/// How much longer than [`HOST_CAP_RETRY_FROM`] a host may wait before it looks again at the cap.
const HOST_CAP_RETRY_SPREAD: std::time::Duration = std::time::Duration::from_secs(3);

/// When a host that found the host over its output cap and did not get the lock on it looks again:
/// `delay` from `now`, unless its next pass on the beat comes first, and never when it was not
/// kept from the cap by the lock.
fn host_cap_retry_at(
    awaits_the_lock: bool,
    now: tokio::time::Instant,
    next_pass: tokio::time::Instant,
    delay: impl FnOnce() -> std::time::Duration,
) -> Option<tokio::time::Instant> {
    if !awaits_the_lock {
        return None;
    }
    let at = now + delay();
    (at < next_pass).then_some(at)
}

/// A wait of a few seconds, drawn at random, before a host looks again at the host's output cap.
fn host_cap_retry_delay() -> std::time::Duration {
    let draw = u32::from_le_bytes(
        kr_ipc::new_uuid().as_bytes()[..4]
            .try_into()
            .unwrap_or_default(),
    );
    let spread = u32::try_from(HOST_CAP_RETRY_SPREAD.as_millis()).unwrap_or(u32::MAX);
    HOST_CAP_RETRY_FROM + std::time::Duration::from_millis(u64::from(draw % spread.max(1)))
}

/// What one pass of the host's maintenance found.
struct MaintenancePass {
    /// Whether the session has closed.
    closed: bool,
    /// Whether the pass found the host over its output cap while another host held the lock on it.
    awaits_the_host_cap_lock: bool,
}

/// The event stream name output notifications carry.
pub const OUTPUT_STREAM: &str = "session.output";

/// What this worker says to a controller connection that no longer holds the authority of its role
/// because a connection the daemon opened after it holds it: one it replaced, and one whose
/// presentation came after a later connection's was accepted. The control daemon reads it from the
/// answer a new link gets to its presentation or to its first statement, and opens one more link
/// for the request it is serving. A daemon of a later build matches this text, and workers of
/// earlier builds send it, so it must not change.
pub const LATER_CONNECTION_HOLDS_AUTHORITY: &str =
    "a later controller connection holds this environment's authority";

/// How many connections one session serves at once.
///
/// Every attachment needs one, and a client that is between attachments needs one more, so the
/// bound is the attachment limit with room to reconnect rather than the attachment limit exactly.
pub const MAX_CONNECTIONS: usize = kr_protocol::limits::MAX_CONCURRENT_ATTACHMENTS * 2;

/// How long a request that finds the dispatch boundary held (a presentation, a mutation, a
/// prepared action's second pass) waits, with no release to wake it, before it asks whether its
/// peer has gone and tries again the first time. Each wait after it is twice the one before, up to
/// [`BOUNDARY_RETRY_CAP`].
const BOUNDARY_FIRST_RETRY: std::time::Duration = std::time::Duration::from_millis(5);

/// The longest such a request waits, with no release to wake it, between two tries for the
/// dispatch boundary.
///
/// It is the longest, after its peer has gone, that a request keeps its connection when the
/// boundary is held throughout, apart from the time the system takes to run its task.
const BOUNDARY_RETRY_CAP: std::time::Duration = std::time::Duration::from_millis(250);

/// How many roles a connection can declare, which is how many counts of presentations begun a
/// host keeps for its own tests.
#[cfg(feature = "testing")]
const PRESENTATION_ROLE_SLOTS: usize = 7;

/// Where the count of presentations begun on connections of `role` is kept. A new role has no
/// arm to fall into: this does not build until it has a slot.
#[cfg(feature = "testing")]
const fn presentation_role_slot(role: ControllerConnectionRole) -> usize {
    match role {
        ControllerConnectionRole::Authority => 0,
        ControllerConnectionRole::Proxy => 1,
        ControllerConnectionRole::Attention => 2,
        ControllerConnectionRole::Descriptions => 3,
        ControllerConnectionRole::Checks => 4,
        ControllerConnectionRole::ProxyInput => 5,
        ControllerConnectionRole::Offer => 6,
    }
}

/// The largest replay page one notification carries.
///
/// A control frame is bounded at 1 MiB including its metadata, so a replay page stays well inside
/// that rather than filling it exactly.
pub const MAX_REPLAY_PAGE_BYTES: u64 = 512 * 1024;

/// What the worker currently accepts as controller authority.
///
/// The generation and the connection that speaks for it are one value under one lock, so a token
/// can never install a generation without also installing the connection it arrived on. A request
/// from a controller connection that is not the bound one is refused, which is what makes fencing
/// something the dispatch path enforces rather than something the handshake merely records.
///
/// A daemon also opens a connection for each caller it is proxying, because the worker's
/// attachments, subscriptions and input lane all belong to the connection that created them, and a
/// device's own attachment cannot share a connection with the daemon's housekeeping. Those
/// connections declare themselves proxies before they present a token, so they never take the
/// authority binding and never fence the connection that holds it. A token for a *higher*
/// generation fences every one of them along with the authority itself.
#[derive(Clone, Debug)]
struct Authority {
    /// The highest generation this worker has accepted.
    accepted_generation: Option<ControllerGeneration>,
    /// The connection that presented it.
    bound_connection: Option<ConnectionId>,
    /// The proxy connections of that same generation.
    proxy_connections: std::collections::BTreeSet<ConnectionId>,
    /// The input lanes of that same generation. A lane has its own set, filled when it presents
    /// its token and emptied with the proxies by a replacement generation, so that fencing a
    /// generation fences every lane it opened.
    input_connections: std::collections::BTreeSet<ConnectionId>,
    /// The connection the control daemon reads this session's attention sources over.
    ///
    /// There is one: a newer one replaces it, and a replacement generation fences it with the
    /// rest.
    attention_connection: Option<ConnectionId>,
    /// The connection the control daemon reads this session's description facts over.
    ///
    /// There is one, bound as the attention connection is: a newer one replaces it, and a
    /// replacement generation fences it with the rest.
    descriptions_connection: Option<ConnectionId>,
    /// The connection the control daemon asks this worker to perform the disclosed desktop checks
    /// over.
    ///
    /// There is one, bound as the others are: a newer one replaces it, and a replacement
    /// generation fences it with the rest.
    checks_connection: Option<ConnectionId>,
    /// The connection the control daemon asks this worker about the files offered in its session
    /// over.
    ///
    /// There is one, bound as the others are: a newer one replaces it, and a replacement
    /// generation fences it with the rest.
    offer_connection: Option<ConnectionId>,
    /// The highest order of connection this worker has accepted for each role that one connection
    /// at a time speaks through, in the generation it accepts.
    ///
    /// A record stays when its connection ends: the authority of a role only moves forward, so a
    /// connection that said hello before one already accepted is refused whenever its presentation
    /// is decided, and an older connection that waited for the dispatch boundary cannot displace a
    /// newer one that did not.
    orders: AcceptedOrders,
    /// A revision this worker was told about while it was inside a dispatch transition.
    ///
    /// The announcement was refused, because a fence cannot interleave with a dispatch and waiting
    /// for the boundary would hold a connection the dispatch may need. What must not depend on the
    /// daemon announcing again is the *fence*, so the revision is recorded here and the host's own
    /// maintenance runs it, with the reach it was announced with.
    owed: Option<Owed>,
    /// The highest revision this worker has acknowledged to a controller generation, and the
    /// generation it acknowledged it to.
    ///
    /// It is the worker's side of the remote dispatch lease: renewal reaches a worker only after
    /// the worker has acknowledged the revision, and the acknowledgement belongs to the generation
    /// that was told. It only rises within a generation, as the issuer's does, because the daemon
    /// asks for the evidence of older revisions after the newest has been acknowledged and an
    /// answer about one of those says nothing about the newest. A higher generation replaces it
    /// with nothing: the replacement is acknowledged to when it announces.
    acknowledged: Option<(ControllerGeneration, kr_protocol::ids::AuthorityRevision)>,
}

/// The order of the newest connection accepted for each role that replaces its predecessor.
///
/// The order of a connection is the number this worker drew when it answered the connection's
/// hello. For links the daemon opens one after another it is the order of its opens; for links it
/// opens at the same time, the order in which this worker happened to answer the hellos decides.
/// The proxy roles have no record: their connections form a set, and none replaces another.
#[derive(Clone, Copy, Debug, Default)]
struct AcceptedOrders {
    authority: Option<u64>,
    attention: Option<u64>,
    descriptions: Option<u64>,
    checks: Option<u64>,
    offer: Option<u64>,
}

impl AcceptedOrders {
    /// The highest order accepted for `role`, where the role has a record and has accepted one.
    const fn highest(&self, role: ControllerConnectionRole) -> Option<u64> {
        match role {
            ControllerConnectionRole::Authority => self.authority,
            ControllerConnectionRole::Attention => self.attention,
            ControllerConnectionRole::Descriptions => self.descriptions,
            ControllerConnectionRole::Checks => self.checks,
            ControllerConnectionRole::Offer => self.offer,
            ControllerConnectionRole::Proxy | ControllerConnectionRole::ProxyInput => None,
        }
    }

    /// Records that a connection of `order` was accepted for `role`.
    const fn accept(&mut self, role: ControllerConnectionRole, order: u64) {
        match role {
            ControllerConnectionRole::Authority => self.authority = Some(order),
            ControllerConnectionRole::Attention => self.attention = Some(order),
            ControllerConnectionRole::Descriptions => self.descriptions = Some(order),
            ControllerConnectionRole::Checks => self.checks = Some(order),
            ControllerConnectionRole::Offer => self.offer = Some(order),
            ControllerConnectionRole::Proxy | ControllerConnectionRole::ProxyInput => {}
        }
    }
}

/// A revision this worker owes a fence for, and whose authority it withdrew.
#[derive(Clone, Debug)]
struct Owed {
    /// The highest revision the worker was refused.
    revision: kr_protocol::ids::AuthorityRevision,
    /// The reach of every revision refused since the last it fenced, or the whole host's when the
    /// refused announcements do not join up.
    reach: kr_protocol::worker::RevisionReach,
}

/// The reading connection the control daemon's attention link reads the session's journal through,
/// and the last page it read that may be answered again.
struct AttentionReader {
    journal: crate::journal::Journal,
    kept: Option<KeptPage>,
}

/// A page that carried no question, approval or host-event record, and what it was read under. A
/// receipt record holds no text, so a page that carries only receipt records is kept like an empty
/// one.
struct KeptPage {
    /// The journal file's data version when the page was read.
    version: i64,
    asked: AskedPage,
    page: kr_protocol::attention::AttentionSourcePage,
}

/// What a request for a page asks, other than which request it is: everything a kept page is made
/// from besides the journal. The key the request names for fingerprints is not among them: it
/// applies only to host-event records, and a page kept has none, so the reader keeps no copy of it.
#[derive(PartialEq, Eq)]
struct AskedPage {
    questions_after: u64,
    approvals_after: u64,
    host_events_after: u64,
    receipts_after: u64,
    max_records: u64,
    max_bytes: usize,
}

impl AskedPage {
    fn of(request: &kr_protocol::attention::AttentionSourcesRequest, max_bytes: usize) -> Self {
        Self {
            questions_after: request.questions_after.get(),
            approvals_after: request.approvals_after.get(),
            host_events_after: request.host_events_after.get(),
            receipts_after: request.receipts_after.get(),
            max_records: request.max_records.get(),
            max_bytes,
        }
    }
}

/// The task that follows what the session's application is doing, cancelled when its service is
/// dropped.
///
/// The task holds the session's runtime until the session closes, so a service that is dropped
/// with its session still running would otherwise leave the task, and with it the session's
/// journal, in place until the program's own runtime ends. Dropping this asks the task to stop at
/// its next wait and does nothing else: nothing is joined, locked or awaited.
struct EvidenceTask(Option<tokio::task::AbortHandle>);

impl Drop for EvidenceTask {
    fn drop(&mut self) {
        if let Some(task) = self.0.take() {
            task.abort();
        }
    }
}

/// The worker's endpoint server.
pub struct WorkerService {
    /// What the session's application is doing, followed for as long as this service lives.
    _evidence: EvidenceTask,
    runtime: Arc<SessionRuntime>,
    /// The session's marks and its beat, which this service's idle clocks fall on.
    activity: Arc<crate::lifecycle::Activity>,
    identity: Arc<WorkerIdentity>,
    endpoint: Endpoint,
    environment_id: EnvironmentId,
    boot_identity: BootIdentity,
    /// The compact form of the boot above, which is what an action window is bound to.
    boot_epoch: BootEpoch,
    /// The suspend-aware continuous clock every deadline this worker decides is measured on.
    clock: Arc<dyn ContinuousClock>,
    /// The machine's own continuous clock, which is the one a forwarded deadline arrives on.
    shared_clock: Arc<dyn kr_ipc::clock::SharedClock>,
    /// The host's order counter, which a record is stamped from before it is made.
    order_clock: crate::production::OrderClock,
    /// The session's time contract, which reads UTC through the host's clock floor.
    time: Arc<crate::action::time::TimeContract>,
    /// The action windows of every connection this worker serves.
    windows: ActionWindowIssuer,
    controller_public_key: AuthorisationKey,
    /// Which generation and which connections speak for this environment.
    ///
    /// This lock comes before the input domain wherever a path holds both: a path that holds this
    /// lock may wait for the domain, and a path that holds the domain never waits for this. After
    /// the domain come the connection registry and then one registration's list of attachments.
    /// The dispatch boundary, where a path holds it, is taken before this lock.
    authority: Mutex<Authority>,
    /// What this session's local owner may do, as the control daemon last told this worker.
    gate: Arc<crate::local_gate::LocalGate>,
    /// The workflow run this session was started for, when a workflow started it. A close under
    /// the workflow ingress is admitted for this run and no other.
    workflow_run: std::sync::OnceLock<kr_protocol::ids::WorkflowRunId>,
    /// The receipts' revisions that `action.read` has shown each actor since this worker started,
    /// which a later request that supersedes an uncertain outcome has to quote.
    shown_receipts: std::sync::Mutex<crate::action::dedup::ShownReceipts>,
    /// The serial boundary every mutation and every authority change passes through.
    ///
    /// Checking authority and then acting on it are two operations, and between them a replacement
    /// controller can install a newer generation. Holding this for the whole sequence — the
    /// authority check, the admission, the revalidation, the dispatch marker and the effect — is
    /// what makes the check mean something by the time the effect happens. Authority changes take
    /// it too, so one cannot slip between the two halves of the other.
    dispatch: DispatchBoundary,
    /// The number the next controller connection's hello is answered with.
    ///
    /// Only the order of two numbers is read, so it starts anywhere and is never reused. A
    /// connection that presents a generation is decided against the numbers of the connections
    /// accepted before it, so the order in which the worker answered their hellos decides which of
    /// them holds a role, and the order in which their presentations happen to reach the dispatch
    /// boundary does not.
    connection_order: std::sync::atomic::AtomicU64,
    /// The attachments whose caller's authority ran out on a keystroke. The lease of each is
    /// released by a task under the dispatch barrier, not by the keystroke.
    expired: tokio::sync::mpsc::UnboundedSender<(AttachmentId, u64)>,
    /// The receiving end of that, taken by the task that serves it when the service starts serving.
    expired_receiver: Mutex<Option<tokio::sync::mpsc::UnboundedReceiver<(AttachmentId, u64)>>>,
    /// How many connections this session is serving.
    connections: Arc<std::sync::atomic::AtomicUsize>,
    /// What the clean-ups of connections whose peers went owe to the session and to the authority
    /// record, which two tasks of [`Self::serve`] do.
    clean_up_owed: CleanUpOwed,
    /// Every connection this worker has admitted, and how to withdraw it.
    ///
    /// The transport's contract names this as the host's to keep: the final validation of the
    /// caller's record and the registration of the connection are one step, and the registration
    /// stays revocable for the life of the session. Section 9's dispatch barrier covers a
    /// mutation; it does not cover a read or a subscription already running on a connection that
    /// was authorised a moment before its authority was withdrawn. This is what covers those.
    admitted: Mutex<std::collections::BTreeMap<ConnectionId, Registration>>,
    /// The session's questions, and the sources bound to them.
    questions: Arc<crate::questions::Questions>,
    /// Prepared before launch. The attention link reads without the session lock.
    attention_reader: Mutex<Option<Box<AttentionReader>>>,
    /// Woken when the session's journal commits a host event, a privacy transition, or a
    /// transition of a pending approval the broker records.
    journal_changes: Option<Arc<tokio::sync::Notify>>,
    /// What this session's application is doing: the worker's own account of what holds the
    /// terminal and what its agents are waiting for.
    application: Arc<crate::application::Producer>,
    /// What the agents of this session have told it, through their hooks, that they are doing.
    agents: Arc<crate::signals::Agents>,
    /// The wall clock the application's approvals are measured against, which a test can move.
    #[cfg(feature = "testing")]
    deadline_clock: crate::application::DeadlineClock,
    /// How many times a request for the attention sources has found nothing to answer with and
    /// begun to wait. Compiled away in every shipped build.
    #[cfg(feature = "testing")]
    held_attention_requests: std::sync::atomic::AtomicU64,
    /// How many pages were read from the journal rather than answered from the last one nothing
    /// had changed since. Compiled away in every shipped build.
    #[cfg(feature = "testing")]
    attention_pages_read: std::sync::atomic::AtomicU64,
    /// The newest broker record the page read at the latest wait had, whether or not the page
    /// carried it. Compiled away in every shipped build.
    #[cfg(feature = "testing")]
    held_attention_approvals_head: std::sync::atomic::AtomicU64,
    /// The session's side of the privacy fence around its attention text: the transition in
    /// progress, the statements that tell the control daemon about it, and the leases of the text
    /// this worker has answered with.
    attention_fence: Arc<crate::attention_fence::AttentionFence>,
    /// What this session was doing, as the control daemon's descriptions read it over the
    /// descriptions connection. The session records into it; this serves it.
    description_facts: crate::description_facts::DescriptionFacts,
    /// Whether the disclosed desktop checks are being performed: one run at a time.
    checks_run: crate::desktop::checks::OneRun,
    /// The trusted broker: the agent processes, their gateway and the resources it arbitrates.
    broker: Arc<crate::broker::Broker>,
    /// The plugin admissions the control daemon handed this worker, as it read them.
    plugin_admissions: Arc<crate::broker::catalogue::Admissions>,
    /// The connectors those admissions carry, which the command backends resolve from.
    connector_sources: Arc<crate::broker::connectors::ConnectorSources>,
    /// How this worker reaches the plugin runtime for the bindings whose packages ship a
    /// component, where it was started by a control daemon that can start one.
    plugin_runtime: Option<crate::plugin_runtime::RuntimeRequest>,
    /// The frozen copies the connections of this worker are reading their recoveries out of.
    recoveries: crate::recovery::RecoveryCopies,
    build_id: kr_protocol::ids::BuildId,
    /// How often a connection a process bridge made is sent a keepalive.
    keepalive: std::time::Duration,
    /// How often a live connection that can admit a mutation is sent a replacement window.
    window_renewal: std::time::Duration,
    /// Capabilities this worker leaves out of its answer to the hello, as a worker of an earlier
    /// release does by serving nothing they name, which this host's own tests use. It is compiled
    /// away in every shipped build.
    #[cfg(feature = "testing")]
    withheld_capabilities: Mutex<Vec<&'static str>>,
    /// A pause between a durable receipt acceptance and the broker's admission of the same
    /// mutation, which this host's own tests arm to stand inside that interval. It is compiled
    /// away in every shipped build.
    #[cfg(feature = "testing")]
    admission_pause: Mutex<
        Option<(
            std::sync::mpsc::SyncSender<()>,
            std::sync::mpsc::Receiver<()>,
        )>,
    >,
    /// A pause before a connection replaces a delivery that is still running, which this host's
    /// own tests arm to make that replacement meet a frame part way to its peer. It is compiled
    /// away in every shipped build.
    #[cfg(feature = "testing")]
    replacement_pause: Mutex<Option<ArmedReplacement>>,
    /// A pause before the next controller presentation takes the dispatch boundary, which this
    /// host's own tests arm to hold one connection's presentation back while a later connection's
    /// is decided. It is compiled away in every shipped build.
    #[cfg(feature = "testing")]
    presentation_pause: Mutex<Option<ArmedPresentation>>,
    /// Whether the next delivery a connection starts is held back until a newer subscription
    /// replaces it, which this host's own tests arm to have a delivery that has written nothing
    /// replaced. It is compiled away in every shipped build.
    #[cfg(feature = "testing")]
    hold_next_delivery: std::sync::atomic::AtomicBool,
    /// Where this host's own tests stop an answer that carries a quiet item's address, after it is
    /// made and before it is sent. It is compiled away in every shipped build.
    #[cfg(feature = "testing")]
    item_reply_stall: crate::testing::Stall,
    /// The method and parameters of every request and mutation this service has been sent, in
    /// the order they arrived, which this host's own tests read to count what a client asked for.
    /// A helper renewing one long poll sends requests that nothing outside the worker sees. It is
    /// compiled away in every shipped build.
    #[cfg(feature = "testing")]
    received: Mutex<Vec<(kr_protocol::method::MethodName, ParamsValue)>>,
    /// The reason an output retention pass left output it was asked to remove, as last written to
    /// this worker's standard error, so that a reason that stands is said once and not on every
    /// pass.
    output_reasons: crate::diagnostics::OutputReasons,
    /// How many times a host that found the host over its output cap while another held the lock
    /// on it has looked at the cap again, for this host's own tests. It is compiled away in every
    /// shipped build.
    #[cfg(feature = "testing")]
    host_cap_looks: std::sync::atomic::AtomicU64,
    /// How long the privacy call waits for a write in flight, where a test sets it. It is
    /// compiled away in every shipped build.
    #[cfg(feature = "testing")]
    privacy_write_wait: Mutex<std::time::Duration>,
    /// Held by a test to keep every pass of maintenance out: each pass takes it at its start. It
    /// is compiled away in every shipped build.
    #[cfg(feature = "testing")]
    maintenance_gate: Mutex<()>,
    /// How many question subscriptions the long polls this service is serving hold at this moment,
    /// for this host's own tests. It is compiled away in every shipped build.
    #[cfg(feature = "testing")]
    subscriptions_held: std::sync::atomic::AtomicUsize,
    /// How many passes of the host's maintenance this service has begun, for this host's own tests.
    /// It is compiled away in every shipped build.
    #[cfg(feature = "testing")]
    maintenance_passes_begun: std::sync::atomic::AtomicUsize,
    /// How many threads of receipt reads this service has alive at this moment, for this host's
    /// own tests: a thread's own entry and exit move the count. It is compiled away in every
    /// shipped build.
    #[cfg(feature = "testing")]
    receipt_threads: Arc<std::sync::atomic::AtomicUsize>,
    /// The two places where a receipt read's thread stands when this host's own tests arm them:
    /// before it takes the session, and between its take and the send that tells its caller. It
    /// is compiled away in every shipped build.
    #[cfg(feature = "testing")]
    receipt_pauses: Arc<ReceiptPauses>,
    /// Where a `session.command.result` question stands when this host's own tests arm it: after
    /// it let go of the session and before it takes the fence's lease. It is compiled away in
    /// every shipped build.
    #[cfg(feature = "testing")]
    result_stall: crate::testing::Stall,
    /// How many description facts requests this service is holding at this moment, waiting for a
    /// fact to change, for this host's own tests. It is compiled away in every shipped build.
    #[cfg(feature = "testing")]
    facts_held: std::sync::atomic::AtomicUsize,
    /// How many times a description facts request has begun to be held, in all, for the same
    /// tests.
    #[cfg(feature = "testing")]
    facts_holds_begun: std::sync::atomic::AtomicUsize,
    /// A pause inside the dispatch boundary, taken by the next mutation as soon as it holds the
    /// boundary, which this host's own tests arm to have a mutation inside it while something else
    /// arrives. It is compiled away in every shipped build.
    #[cfg(feature = "testing")]
    boundary_pause: Mutex<
        Option<(
            std::sync::mpsc::SyncSender<()>,
            std::sync::mpsc::Receiver<()>,
        )>,
    >,
    /// A pause before the dispatch boundary is taken, at which the next mutation has passed the
    /// checks of its entry and waits to take the boundary, which this host's own tests arm to change
    /// the authority it was admitted under there. It is compiled away in every shipped build.
    #[cfg(feature = "testing")]
    before_the_boundary_pause: Mutex<
        Option<(
            std::sync::mpsc::SyncSender<()>,
            std::sync::mpsc::Receiver<()>,
        )>,
    >,
    /// Whether a connection's loop takes a finished preparation before it reads what its client
    /// has sent, which this host's own tests set to meet the order the loop is free to take at
    /// random. It is compiled away in every shipped build.
    #[cfg(feature = "testing")]
    prepared_first: std::sync::atomic::AtomicBool,
    /// A pause in a raw input write that has passed the local owner's lease check and has not yet
    /// taken the session, which this host's own tests arm to stand a batch there while the lease
    /// ends. It is compiled away in every shipped build.
    #[cfg(feature = "testing")]
    input_pause: Mutex<
        Option<(
            std::sync::mpsc::SyncSender<()>,
            std::sync::mpsc::Receiver<()>,
        )>,
    >,
    /// A stop inside the fence of an authority revision, after the journal has been passed and
    /// before the revision is installed, which this host's own tests arm to have a keystroke
    /// arrive while the session is held and the revision is not yet in force. It is compiled away
    /// in every shipped build.
    #[cfg(feature = "testing")]
    fence_stall: crate::testing::Stall,
    /// A stop in a first admission between the checks of its limits and the check of its window,
    /// which this host's own tests arm to settle a launch or move a clock where the first
    /// admission has read the journal and not yet taken the session. It is compiled away in every
    /// shipped build.
    #[cfg(feature = "testing")]
    after_limits_stall: crate::testing::Stall,
    /// A stop at the start of the next accepted action's preparation, before its bound begins and
    /// before its component is asked, which this host's own tests arm to hold an action in its
    /// preparation for as long as they need. It is compiled away in every shipped build.
    #[cfg(feature = "testing")]
    preparation_stall: crate::testing::Stall,
    /// A stop in the withdrawal of local connections, after it has seen one connection's attachment
    /// list empty and before it looks at that connection's delivery slot, which this host's own
    /// tests arm to have the connection attach and subscribe in between. It is compiled away in
    /// every shipped build.
    #[cfg(feature = "testing")]
    withdrawal_look_stall: crate::testing::Stall,
    /// A stop in the start of a delivery, once it has taken its connection's delivery slot and
    /// before it takes the connection registry, which this host's own tests arm to hold the two
    /// locks of a delivery's start apart. It is compiled away in every shipped build.
    #[cfg(feature = "testing")]
    delivery_slot_stall: crate::testing::Stall,
    /// A stop at the end of the start of a delivery, after it has let go of the slot and the
    /// registry, which this host's own tests arm to learn that the start has finished. It is
    /// compiled away in every shipped build.
    #[cfg(feature = "testing")]
    delivery_end_stall: crate::testing::Stall,
    /// A stop in a mutation inside the dispatch boundary, after the checks that decide whether the
    /// host's current statement of what its local owner may do, and the withdrawal of its
    /// connection, let it be dispatched and before it takes the session, which this host's own tests arm to have a statement arrive in between. It
    /// is compiled away in every shipped build.
    #[cfg(feature = "testing")]
    after_the_dispatch_check_stall: crate::testing::Stall,
    /// A stop in the answer to a statement of what the local owner may do, after the hold of the
    /// dispatch boundary it waited for has ended and before it runs the withdrawal it owes, which
    /// this host's own tests arm to have another statement arrive in between. It is compiled away in
    /// every shipped build.
    #[cfg(feature = "testing")]
    after_the_hold_stall: crate::testing::Stall,
    /// A stop in the end of a connection, before it takes the attachments it still owns, which
    /// this host's own tests arm to see what a withdrawal and an acknowledgement leave in the
    /// session while the end has not yet detached anything. It is compiled away in every shipped
    /// build.
    #[cfg(feature = "testing")]
    connection_end_stall: crate::testing::Stall,
    /// A stop in a withdrawal of one connection, right after its registration has left the
    /// registry, which this host's own tests arm to have a statement's answer meet it there. It is
    /// compiled away in every shipped build.
    #[cfg(feature = "testing")]
    withdrawal_gap_stall: crate::testing::Stall,
    /// A stop in the end of a connection, right after it has taken the attachments it still owns,
    /// which this host's own tests arm to have a statement's sweep meet a connection whose list is
    /// empty and whose detaches are not made yet. It is compiled away in every shipped build.
    #[cfg(feature = "testing")]
    attachments_taken_stall: crate::testing::Stall,
    /// A stop in a stream's delivery task, once it has a frame in hand and before it writes it,
    /// which this host's own tests arm to have the writer meet that frame later, under a statement
    /// or a lease that has ended since. It is compiled away in every shipped build.
    #[cfg(feature = "testing")]
    delivery_frame_stall: Arc<crate::testing::Stall>,
    #[cfg(feature = "testing")]
    read_reply_stall: crate::testing::Stall,
    #[cfg(feature = "testing")]
    read_stamp_stall: crate::testing::Stall,
    #[cfg(feature = "testing")]
    read_checks: std::sync::atomic::AtomicU64,
    /// A stop in a stream's delivery task, right after it has taken a change of the launch surface
    /// and before it reads the input domain, which this host's own tests arm to have further
    /// changes land in between. It is compiled away in every shipped build.
    #[cfg(feature = "testing")]
    delivery_view_stall: Arc<crate::testing::Stall>,
    /// A stop in the same task after it has read the input domain and before it asks the
    /// connection's attachment list, which this host's own tests arm to have an attachment leave
    /// that list in between. It is compiled away in every shipped build.
    #[cfg(feature = "testing")]
    delivery_owner_stall: Arc<crate::testing::Stall>,
    /// A stop in the same task once the event is built and before it is written, which this host's
    /// own tests arm to see what stays free while an event waits to be written. It is compiled
    /// away in every shipped build.
    #[cfg(feature = "testing")]
    delivery_event_stall: Arc<crate::testing::Stall>,
    /// How many times a stream's delivery task has built the launch surface, which this host's own
    /// tests read to tell a change that was built for from one that was not. It is compiled away in
    /// every shipped build.
    #[cfg(feature = "testing")]
    view_builds: Arc<std::sync::atomic::AtomicUsize>,
    /// A stop in the handler of a statement of what the local owner may do, right after the gate has
    /// changed and the authority lock is let go, which this host's own tests arm to have another
    /// statement arrive in between. It is compiled away in every shipped build.
    #[cfg(feature = "testing")]
    after_the_gate_change_stall: crate::testing::Stall,
    /// How many withdrawals are about to wait, or are waiting, for the attention fence's own lock,
    /// which this host's own tests read. It is compiled away in every shipped build.
    #[cfg(feature = "testing")]
    unbinds_waiting: std::sync::atomic::AtomicUsize,
    /// A stop in a mutation inside the dispatch boundary and the session, after the lease and the
    /// deadline were checked and before the marker is committed, which this host's own tests arm to
    /// have a lease end in between. It is compiled away in every shipped build.
    #[cfg(feature = "testing")]
    after_the_deadline_check_stall: crate::testing::Stall,
    /// How many times an answer to a statement of what the local owner may do has found a detach
    /// pending and waited for it, which this host's own tests read. It is compiled away in every
    /// shipped build.
    #[cfg(feature = "testing")]
    detach_waits: std::sync::atomic::AtomicUsize,
    /// The highest restriction count of the local gate whose withdrawal of local connections is
    /// owed.
    withdrawals_owed: std::sync::atomic::AtomicU64,
    /// The highest restriction count whose withdrawal has been run to its end by a statement's
    /// acknowledgement.
    withdrawals_done: std::sync::atomic::AtomicU64,
    /// The withdrawals that are detaching a connection's attachments now, and the detaches that the
    /// end of a connection still owes, each under a ticket, which a statement's acknowledgement
    /// waits for.
    detach_tickets: Arc<DetachTickets>,
    /// How many statements of what the local owner may do are waiting to be answered, which this
    /// host's own tests read. It is compiled away in every shipped build.
    #[cfg(feature = "testing")]
    statements_waiting: std::sync::atomic::AtomicUsize,
    /// A stop in a connection's withdrawal, after its latch is set and before its attachments are
    /// detached, which this host's own tests arm to read what the withdrawal's first step did. It
    /// is compiled away in every shipped build.
    #[cfg(feature = "testing")]
    withdrawal_stall: crate::testing::Stall,
    /// A stop in an input lane's bind, after the first of the two locks it takes and before the
    /// second, which this host's own tests arm. It is compiled away in every shipped build.
    #[cfg(feature = "testing")]
    bind_stall: crate::testing::Stall,
    /// A stop in an input lane's bind inside the hold of the input domain, at the head of the
    /// parent's ownership check, which this host's own tests arm. It is compiled away in every
    /// shipped build.
    #[cfg(feature = "testing")]
    bind_hold_stall: crate::testing::Stall,
    /// A stop in the record of a revision a held dispatch boundary refused, after the authority
    /// lock and before the input domain, which this host's own tests arm. It is compiled away in
    /// every shipped build.
    #[cfg(feature = "testing")]
    owe_fence_stall: crate::testing::Stall,
    /// A stop in an input lane's `input.write`, after the hold of the input domain that accepted
    /// the frame has ended, which this host's own tests arm. It is compiled away in every shipped
    /// build.
    #[cfg(feature = "testing")]
    acceptance_stall: crate::testing::Stall,
    /// A stop in an input lane's writer, before it takes the first frame of the lane's queue,
    /// which this host's own tests arm. It is compiled away in every shipped build.
    #[cfg(feature = "testing")]
    lane_writer_stall: crate::testing::Stall,
    /// How many times a thread has found the authority lock held by another and waited for it,
    /// for this host's own tests. It is compiled away in every shipped build.
    #[cfg(feature = "testing")]
    authority_waits: std::sync::atomic::AtomicUsize,
    /// How many tasks are writing an input lane's queue to its link, for this host's own tests.
    /// It is compiled away in every shipped build.
    #[cfg(feature = "testing")]
    lane_writers: std::sync::atomic::AtomicUsize,
    /// How long a closed lane queue has to be written out before its link is ended.
    lane_close_bound: std::time::Duration,
    /// How long, in milliseconds, an admitted operation has to reach its upstream, which this
    /// host's own tests shorten to reach the deadline without waiting out the shipped one. It is
    /// compiled away in every shipped build.
    #[cfg(feature = "testing")]
    upstream_deadline_ms: std::sync::atomic::AtomicU64,
    /// Ends a wait of an admitted operation for its upstream through the deadline's own path, at a
    /// moment that this host's own tests choose. It is compiled away in every shipped build.
    #[cfg(feature = "testing")]
    upstream_deadline_seam: Arc<DeadlineSeam>,
    /// A pause in the binding of a question's or an alert's source to the session, which this
    /// host's own tests arm to stand a caller there while a keystroke arrives. It is compiled
    /// away in every shipped build.
    #[cfg(feature = "testing")]
    binding_pause: Mutex<
        Option<(
            std::sync::mpsc::SyncSender<()>,
            std::sync::mpsc::Receiver<()>,
        )>,
    >,
    /// How many announcements of an authority revision have been refused because the dispatch
    /// boundary was held, for this host's own tests. It is compiled away in every shipped build.
    #[cfg(feature = "testing")]
    refused_for_the_boundary: tokio::sync::watch::Sender<usize>,
    /// Where the next authority revision announcement says it holds the dispatch boundary, which
    /// this host's own tests arm to know that an announcement has reached the handler. It is
    /// compiled away in every shipped build.
    #[cfg(feature = "testing")]
    announcement_watch: Mutex<Option<std::sync::mpsc::SyncSender<()>>>,
    /// How many authority revision announcements are let by before one finds the dispatch boundary
    /// held, which this host's own tests arm. It is compiled away in every shipped build.
    #[cfg(feature = "testing")]
    announcements_before_a_held_boundary: Mutex<Option<usize>>,
    /// How many presentations of a generation are waiting for the dispatch boundary now, for each
    /// role a connection declared (in the order of `presentation_role_slot`), which this host's own
    /// tests read. It is compiled away in every shipped build.
    #[cfg(feature = "testing")]
    presentations_waiting: [std::sync::atomic::AtomicUsize; PRESENTATION_ROLE_SLOTS],
    /// How many times a presentation has found the dispatch boundary held, which this host's own
    /// tests read. It is compiled away in every shipped build.
    #[cfg(feature = "testing")]
    presentation_tries: std::sync::atomic::AtomicU64,
    /// How many presentations of a generation have begun, whatever became of them, for each role a
    /// connection declared (in the order of `presentation_role_slot`), which this host's own
    /// tests read. A presentation whose peer goes leaves the count of those waiting and not this
    /// one. It is compiled away in every shipped build.
    #[cfg(feature = "testing")]
    presentations_begun: [std::sync::atomic::AtomicU64; PRESENTATION_ROLE_SLOTS],
    /// How many maintenance passes have finished, which this host's own tests read. It is compiled
    /// away in every shipped build.
    #[cfg(feature = "testing")]
    maintenance_passes: std::sync::atomic::AtomicU64,
    /// How many requests wait for the dispatch boundary now: mutations, then the second passes of
    /// prepared actions. It is compiled away in every shipped build.
    #[cfg(feature = "testing")]
    boundary_waiting: [std::sync::atomic::AtomicUsize; 2],
    /// The longest pause, in milliseconds, that any wait for the dispatch boundary asked its timer
    /// for. It is compiled away in every shipped build.
    #[cfg(feature = "testing")]
    largest_boundary_step_ms: std::sync::atomic::AtomicU64,
    /// The first pause, in milliseconds, of a wait for the dispatch boundary that is made from now
    /// on, which this host's own tests set. It is compiled away in every shipped build.
    #[cfg(feature = "testing")]
    first_boundary_pause_ms: std::sync::atomic::AtomicU64,
    /// A stop of presentations after a counted failed try, which this host's own tests arm. It is
    /// compiled away in every shipped build.
    #[cfg(feature = "testing")]
    try_gate: TryGate,
    /// How many waits for the dispatch boundary ended because the boundary was let go. It is
    /// compiled away in every shipped build.
    #[cfg(feature = "testing")]
    boundary_wakes: std::sync::atomic::AtomicU64,
    /// How many waits for the dispatch boundary ended because their pause ran out. It is compiled
    /// away in every shipped build.
    #[cfg(feature = "testing")]
    boundary_pauses_run_out: std::sync::atomic::AtomicU64,
    /// A pause inside the dispatch boundary before the look at the peer, for the next mutation or
    /// prepared action that takes it, which this host's own tests arm. It is compiled away in every
    /// shipped build.
    #[cfg(feature = "testing")]
    look_pause: Mutex<
        Option<(
            std::sync::mpsc::SyncSender<()>,
            std::sync::mpsc::Receiver<bool>,
        )>,
    >,
    /// What the owner of the clean-ups' work has done: rejections, detaches and unbinds, one count
    /// for each entry it took. It is compiled away in every shipped build.
    #[cfg(feature = "testing")]
    owed_done: [std::sync::atomic::AtomicU64; 3],
    /// A pause inside the dispatch boundary for the next presentation that takes it, which this
    /// host's own tests arm. It is compiled away in every shipped build.
    #[cfg(feature = "testing")]
    presentation_boundary_pause: Mutex<
        Option<(
            std::sync::mpsc::SyncSender<()>,
            std::sync::mpsc::Receiver<bool>,
        )>,
    >,
    /// Whether every announcement of an authority revision finds the dispatch boundary held, which
    /// this host's own tests arm. It is compiled away in every shipped build.
    #[cfg(feature = "testing")]
    refusing_announcements: std::sync::atomic::AtomicBool,
    /// How long a page of evidence after the first waits before it is answered, which this host's
    /// own tests arm. It is compiled away in every shipped build.
    #[cfg(feature = "testing")]
    evidence_continuation_delay: Mutex<Option<std::time::Duration>>,
    /// The revisions whose names this worker answers that it no longer holds, which this host's own
    /// tests arm. It is compiled away in every shipped build.
    #[cfg(feature = "testing")]
    evidence_forgotten: Mutex<std::collections::BTreeSet<u64>>,
}

#[cfg(feature = "testing")]
impl DispatchBoundary {
    /// Waits at the pause between the unlock and the wake, where one is armed. Compiled away in
    /// every shipped build.
    fn wait_after_the_unlock(&self) {
        let armed = {
            let mut slot = self
                .pause_after_unlock
                .lock()
                .expect("the pause is not poisoned");
            if slot
                .as_ref()
                .is_some_and(|(holder, _, _)| *holder == std::thread::current().id())
            {
                slot.take()
            } else {
                None
            }
        };
        if let Some((_, arrived, go)) = armed {
            let _ = arrived.send(());
            let _ = go.recv();
        }
    }
}

/// A pause between the unlock and the wake of a release, armed for the thread that makes it: the
/// thread, the end that says the release has reached the pause, and the end that lets it go on.
/// Compiled away in every shipped build.
#[cfg(feature = "testing")]
type ArmedPause = (
    std::thread::ThreadId,
    std::sync::mpsc::SyncSender<()>,
    std::sync::mpsc::Receiver<()>,
);

/// What clean-ups of connections whose peers have gone owe to the service.
///
/// A connection whose peer has gone does what it can at once and gives its place in the worker's
/// count back. What needs a lock is entered here, and the service's own tasks do it when the lock
/// comes free. A detach and an unbind are entered when the lock is held by somebody else; the
/// rejection of an accepted action is always entered, since the connection's path reads no journal
/// and commits nothing. The two kinds are kept apart by the lock each waits for, so that a long
/// hold of one never delays the other. Each kind is a set, so an entry owed twice is done once,
/// except a detach entry: it carries the ticket of its own detach, which is unique, so two detach
/// entries never merge, and each ends its ticket. Each kind has a wake that keeps its permit, so an
/// entry made while a pass runs is not left until some other entry is made. A pass is one thread of
/// the blocking pool, and the next pass begins when it ends: a kind waits with one thread at most,
/// whatever the number of entries. Entries are in this service's memory, so they end with it, and a
/// session that starts again has none: a restart rejects what it finds accepted by itself.
#[derive(Debug, Default)]
struct CleanUpOwed {
    /// What waits for the session.
    session: OwedSet<SessionWork>,
    /// What waits for the authority lock and then for the attention fence's own: the connections
    /// to remove from what the accepted generation speaks through.
    authority: OwedSet<ConnectionId>,
}

/// One kind of owed work, each entry once.
#[derive(Debug)]
struct OwedSet<K> {
    entries: Mutex<std::collections::BTreeSet<K>>,
    wake: tokio::sync::Notify,
}

impl<K> Default for OwedSet<K> {
    fn default() -> Self {
        Self {
            entries: Mutex::new(std::collections::BTreeSet::new()),
            wake: tokio::sync::Notify::new(),
        }
    }
}

impl<K: Ord> OwedSet<K> {
    /// Owes every entry of `keys` and wakes the task that does them. The wake keeps a permit, so a
    /// task that is between two passes finds it.
    fn owe_all(&self, keys: impl IntoIterator<Item = K>) {
        self.entries
            .lock()
            .expect("the owed work is not poisoned")
            .extend(keys);
        self.wake.notify_one();
    }

    /// Owes one entry.
    fn owe(&self, key: K) {
        self.owe_all(std::iter::once(key));
    }

    /// Takes everything that is owed, and leaves nothing behind.
    fn take(&self) -> Vec<K> {
        std::mem::take(&mut *self.entries.lock().expect("the owed work is not poisoned"))
            .into_iter()
            .collect()
    }

    /// Waits until something is owed, and takes all of it.
    async fn next(&self) -> Vec<K> {
        loop {
            let owed = self.take();
            if !owed.is_empty() {
                return owed;
            }
            self.wake.notified().await;
        }
    }
}

/// Work on the session that a clean-up owes.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
enum SessionWork {
    /// Rejects an accepted action whose connection ended before it was dispatched, when its receipt
    /// is still the one that the acceptance at journal sequence `accepted_at` made: a receipt that
    /// has moved since, or that a later request made new under the same identity after retention
    /// removed the first, is not this action's.
    Reject {
        actor_id: ActorId,
        action_id: kr_protocol::ids::ActionId,
        accepted_at: u64,
    },
    /// Detaches an attachment the connection kept. The entry carries the ticket of that detach, and
    /// the ticket ends when the entry is dropped, done or not, so that nothing waits for a detach
    /// that no entry is left to make.
    Detach(AttachmentId, DetachTicket),
}

/// What one try of a request that waits for the dispatch boundary came to.
enum Tried<T> {
    /// The boundary was free, and the request was dealt with under it.
    Done(T),
    /// The boundary is held and the peer is there: try again after a pause.
    Held,
    /// The peer has gone, and nothing was done for it.
    PeerGone,
}

/// A stop that a presentation makes after a try that found the dispatch boundary held and counted
/// it, until a test lets it go, so that a test decides what happens between a try and the wait
/// that follows it. Nothing stops while the gate is not armed. It is compiled away in every shipped
/// build.
#[cfg(feature = "testing")]
#[derive(Debug, Default)]
struct TryGate {
    state: Mutex<TryGateState>,
    changed: std::sync::Condvar,
}

#[cfg(feature = "testing")]
#[derive(Debug, Default)]
struct TryGateState {
    armed: bool,
    /// Which stop is current: a presentation stopped in an earlier one has been let go.
    generation: u64,
    /// How many presentations are stopped in the current one.
    parked: u64,
}

#[cfg(feature = "testing")]
impl TryGate {
    fn state(&self) -> std::sync::MutexGuard<'_, TryGateState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn is_armed(&self) -> bool {
        self.state().armed
    }

    /// Stops the calling thread until the current stop is ended or the gate is disarmed.
    fn park(&self) {
        let mut state = self.state();
        if !state.armed {
            return;
        }
        let mine = state.generation;
        state.parked += 1;
        while state.armed && state.generation == mine {
            state = self
                .changed
                .wait(state)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }

    /// Lets every presentation that is stopped go, and starts a new stop.
    fn let_go(&self, disarm: bool) {
        let mut state = self.state();
        state.armed = state.armed && !disarm;
        state.generation += 1;
        state.parked = 0;
        self.changed.notify_all();
    }
}

/// What a statement of what the local owner may do captured in the hold of the authority lock
/// that changed the gate.
#[derive(Clone, Copy)]
struct Captured {
    /// The releases of the dispatch boundary counted once the gate had changed: the hold that is
    /// in place then is the one the statement waits for.
    after: u64,
    /// The restriction count the change left: the highest withdrawal the statement may run and
    /// mark done.
    ceiling: u64,
}

/// The detaches of a connection's attachments that are owed or running now, each under a
/// [`DetachTicket`], which a statement of what the local owner may do looks at when its answer is due.
///
/// A statement reads [`Self::limit`] once, after the sweeps it owes, and waits until no ticket
/// below it is pending: the detaches that exist then, and not the ones that start later. The
/// numbers are taken and kept in one mutex, so a ticket that is registered before a limit is read
/// is pending when the limit is. The mutex takes nothing while it is held and is never held across
/// an await.
#[derive(Debug, Default)]
struct DetachTickets {
    state: Mutex<TicketState>,
}

#[derive(Debug, Default)]
struct TicketState {
    /// The number the next ticket gets.
    next: u64,
    /// The numbers of the tickets whose detach is not made yet.
    pending: std::collections::BTreeSet<u64>,
}

impl DetachTickets {
    /// Registers `count` tickets in one step, in the order of the numbers they get.
    fn begin(self: &Arc<Self>, count: usize) -> Vec<DetachTicket> {
        let mut state = self
            .state
            .lock()
            .expect("the detach tickets are not poisoned");
        (0..count)
            .map(|_| {
                let number = state.next;
                state.next += 1;
                state.pending.insert(number);
                DetachTicket {
                    tickets: Arc::clone(self),
                    number,
                }
            })
            .collect()
    }

    /// Registers one ticket.
    fn begin_one(self: &Arc<Self>) -> DetachTicket {
        let mut ticket = self.begin(1);
        ticket.pop().expect("one ticket was registered")
    }

    /// The number the next ticket gets: every ticket that exists now is below it.
    fn limit(&self) -> u64 {
        self.state
            .lock()
            .expect("the detach tickets are not poisoned")
            .next
    }

    /// Whether a ticket below `limit` is still pending.
    fn pending_below(&self, limit: u64) -> bool {
        self.state
            .lock()
            .expect("the detach tickets are not poisoned")
            .pending
            .first()
            .is_some_and(|first| *first < limit)
    }
}

/// One detach that is owed or running, from its registration until this value is dropped. It is
/// handed on by moving it, and it ends wherever it is dropped, an error return or an unwinding
/// included, so no path can leave a statement waiting for a detach that nothing will make.
#[derive(Debug)]
struct DetachTicket {
    tickets: Arc<DetachTickets>,
    number: u64,
}

impl Drop for DetachTicket {
    fn drop(&mut self) {
        // An unwinding may be what drops this, so a poisoned lock is not a reason to panic again.
        self.tickets
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .pending
            .remove(&self.number);
    }
}

impl PartialEq for DetachTicket {
    fn eq(&self, other: &Self) -> bool {
        self.number == other.number
    }
}

impl Eq for DetachTicket {}

impl PartialOrd for DetachTicket {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for DetachTicket {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.number.cmp(&other.number)
    }
}

/// A presentation that is waiting for the dispatch boundary, counted for as long as it waits. It is
/// compiled away in every shipped build.
#[cfg(feature = "testing")]
struct WaitingCount<'a>(&'a std::sync::atomic::AtomicUsize);

#[cfg(feature = "testing")]
impl<'a> WaitingCount<'a> {
    fn begin(count: &'a std::sync::atomic::AtomicUsize) -> Self {
        count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Self(count)
    }
}

#[cfg(feature = "testing")]
impl Drop for WaitingCount<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// Connections opened on the new journal before its shell can run.
pub(crate) struct PreparedService {
    broker: Arc<crate::broker::Broker>,
    questions: Arc<crate::questions::Questions>,
    attention_reader: Option<Box<AttentionReader>>,
}

impl PreparedService {
    pub(crate) fn open(session: &Session) -> Result<Self> {
        use crate::broker::ledger::Ledger;

        let journal = session
            .journal()
            .ok_or_else(|| WorkerError::JournalUnavailable {
                detail: "the worker has no session journal".to_owned(),
            })?;
        let health = session.health();
        let ledger = Ledger::on_connection(journal.service_connection()?, Arc::clone(health))?;
        let recorder = if journal.path().is_some() {
            Some(Ledger::on_connection(
                journal.service_connection()?,
                Arc::clone(health),
            )?)
        } else {
            None
        };
        let broker = Arc::new(crate::broker::Broker::from_ledgers(
            session.id(),
            Arc::clone(health),
            ledger,
            recorder,
        )?);
        let questions = Arc::new(
            crate::questions::Questions::on_connection(
                journal.service_connection()?,
                session.id(),
                session.epoch(),
            )?
            .with_agents(Arc::clone(&broker) as Arc<dyn crate::questions::AgentBindings>),
        );
        let attention_reader = journal.attention_reader(session.privacy())?.map(|journal| {
            Box::new(AttentionReader {
                journal,
                kept: None,
            })
        });
        journal.verify_launch_file()?;
        Ok(Self {
            broker,
            questions,
            attention_reader,
        })
    }
}

impl WorkerService {
    /// Returns the build this worker reports.
    #[must_use]
    pub const fn build_id(&self) -> &kr_protocol::ids::BuildId {
        &self.build_id
    }

    /// Returns the worker's private endpoint.
    #[must_use]
    pub const fn endpoint(&self) -> &Endpoint {
        &self.endpoint
    }

    /// Returns how many action windows this service currently holds.
    ///
    /// A connection's windows are retired when the connection ends, so this is what a reader has
    /// to watch to know that a window is gone rather than merely unused.
    #[must_use]
    pub fn outstanding_windows(&self) -> usize {
        self.windows.outstanding()
    }

    /// Returns the boot every action window this service issues is bound to.
    #[must_use]
    pub const fn boot_epoch(&self) -> BootEpoch {
        self.boot_epoch
    }

    /// Returns the session this service serves.
    #[must_use]
    pub fn runtime(&self) -> &Arc<SessionRuntime> {
        &self.runtime
    }

    /// Returns what this session was doing, as the description facts record it.
    #[must_use]
    pub const fn description_facts(&self) -> &crate::description_facts::DescriptionFacts {
        &self.description_facts
    }

    /// Returns this session's question ledger.
    #[must_use]
    pub fn questions(&self) -> &Arc<crate::questions::Questions> {
        &self.questions
    }

    /// Returns this session's trusted broker.
    #[must_use]
    pub fn broker(&self) -> &Arc<crate::broker::Broker> {
        &self.broker
    }

    /// Returns what this worker has counted of the host's own metrics: the terminal parse faults
    /// of its session and the failures of the adapters it brokers.
    ///
    /// The totals are cumulative for the life of this worker, so a second read of the same state
    /// gives the same report.
    #[must_use]
    pub fn metrics(&self) -> kr_protocol::metrics::MetricsReport {
        self.metrics_of(&self.runtime.session())
    }

    /// The same, read under a hold of the session the caller already has.
    fn metrics_of(&self, session: &Session) -> kr_protocol::metrics::MetricsReport {
        let faults = crate::metrics::parse_faults(
            &session.terminal_diagnostics(),
            kr_ipc::install::measured_environment(),
        );
        kr_protocol::metrics::MetricsReport::joined([faults, self.broker.metrics()])
    }

    /// Returns what this session's application is doing, as the worker publishes it.
    #[must_use]
    pub const fn application(&self) -> &Arc<crate::application::Producer> {
        &self.application
    }

    /// Moves the clock the application's approvals are measured against forward by `by`, for this
    /// host's own tests, and has the producer read again.
    #[cfg(feature = "testing")]
    pub fn move_application_clock(&self, by: std::time::Duration) {
        self.deadline_clock.move_forward(by);
        self.broker().application_changes().notify_waiters();
    }

    /// Whether the session still counts `attachment_id` among the attachments made under a grant,
    /// for the host crates' own tests: an entry holds no lease, so nothing else shows one that
    /// outlived its attachment.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn holds_granted_attachment(&self, attachment_id: AttachmentId) -> bool {
        self.runtime
            .session()
            .holds_granted_attachment(attachment_id)
    }

    /// Sets up the backends an integrated invocation is given before it runs, on this session's
    /// broker, and hands them to the session; on Unix it also starts the watch that adopts a
    /// program those backends did not launch.
    ///
    /// Returns them, so the installation's connectors can be handed over to their sources. It must
    /// be called from inside the runtime the backends serve their endpoints on.
    pub fn install_command_backends(
        &self,
        config: crate::broker::commands::CommandBackendsConfig,
    ) -> Arc<crate::broker::commands::CommandBackends> {
        // A program the integrated route did not launch is adopted from the same admissions, by
        // a watch of the terminal's foreground, and its adoption ends with the backends when the
        // session closes.
        #[cfg(unix)]
        let adoptions = Arc::new(
            crate::broker::adoption::Adoptions::new(
                Arc::clone(&self.broker),
                config.environment_id,
            )
            .with_views(Arc::downgrade(&self.runtime))
            .following(Arc::clone(&self.application), Arc::clone(&self.agents)),
        );
        let backends = crate::broker::commands::CommandBackends::new(
            Arc::clone(&self.broker),
            config,
            tokio::runtime::Handle::current(),
        )
        .with_views(Arc::downgrade(&self.runtime));
        #[cfg(unix)]
        let backends = backends.with_adoptions(Arc::clone(&adoptions));
        let backends = Arc::new(backends);
        self.runtime
            .session()
            .set_command_backends(Arc::clone(&backends));
        #[cfg(unix)]
        tokio::spawn(crate::broker::adoption::watch(
            adoptions,
            Arc::downgrade(&self.runtime),
        ));
        backends
    }
}

impl std::fmt::Debug for WorkerService {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("WorkerService")
            .field("endpoint", &self.endpoint)
            .finish_non_exhaustive()
    }
}

impl WorkerService {
    /// How many times a request for the attention sources has found nothing to answer with and
    /// begun to wait, for this host's own tests: one that waits for it to count a request has
    /// the request held before it commits what should wake it.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn held_attention_requests(&self) -> u64 {
        self.held_attention_requests
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// A weak identity for the reader. Tests can detect a reopen without retaining the connection.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn attention_reader_for_tests(&self) -> Option<std::sync::Weak<tokio::sync::Notify>> {
        self.attention_reader
            .lock()
            .expect("reader")
            .as_ref()
            .map(|reader| Arc::downgrade(&reader.journal.attention_changes()))
    }

    /// How many pages of attention sources were read from the journal, for this host's own tests;
    /// a page answered from the last one, because nothing was committed since, is not counted.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn attention_pages_read(&self) -> u64 {
        self.attention_pages_read
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// The newest broker record the page read at the latest wait had: a record that a request
    /// found, and did not answer for, is behind this number, so a test that waits for it to reach
    /// a record knows the worker has read that record and held the request on it.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn held_attention_approvals_head(&self) -> u64 {
        self.held_attention_approvals_head
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Builds a service for one session.
    ///
    /// # Errors
    ///
    /// Returns an error when the host's boot identity cannot be reduced to a boot epoch.
    pub fn new(
        runtime: Arc<SessionRuntime>,
        identity: Arc<WorkerIdentity>,
        endpoint: Endpoint,
        binding: ServiceBinding,
    ) -> Result<Self> {
        let boot_epoch = kr_ipc::identity::boot_epoch(&binding.boot_identity)?;
        let PreparedService {
            broker,
            questions,
            attention_reader,
        } = {
            let mut session = runtime.session();
            #[cfg(any(test, feature = "testing"))]
            if let Some(requested) = &binding.journal_path
                && session.config().journal_path.as_ref() != Some(requested)
            {
                return Err(WorkerError::InvalidArgument(
                    "the attention reader must use the session journal".to_owned(),
                ));
            }
            session.take_service()?
        };
        #[cfg(any(test, feature = "testing"))]
        let attention_reader = binding.journal_path.and(attention_reader);
        // What the broker decides about threads, events and prompts is recorded in the session's
        // description facts as well.
        let description_facts = runtime.session().description_facts();
        broker.set_description_facts(description_facts.clone());
        // An agent turn that ends is queued for the session's journal beside the commands that
        // fail, which the session itself queues.
        broker.set_session_notices(runtime.session().notices());
        // The session's terminal output is offered to the components that observe it through the
        // broker's lane, which costs the session one load per span while none does.
        runtime.session().observe_with(broker.observation());
        let clock: Arc<dyn ContinuousClock> = Arc::new(SystemContinuousClock::new());
        // The session's own, not a second one: the check this service makes before a batch is
        // accepted and the fence the writer applies before it is written have to be reading the
        // same clock for the second to be a continuation of the first.
        let shared_clock = runtime.shared_clock();
        let order_clock = crate::production::OrderClock::new(Arc::clone(&shared_clock), boot_epoch);
        // The broker and the session stamp what they decide from this one clock: a revocation and
        // its clearance, a turn that ends, and a command that fails.
        broker.set_order_clock(order_clock.clone());
        runtime.session().set_order_clock(order_clock.clone());
        let agents = Arc::new(crate::signals::Agents::new(
            runtime.session().notices(),
            Arc::clone(&shared_clock),
        ));
        runtime.session().set_agents(Arc::clone(&agents));
        let time = Arc::clone(runtime.session().time());
        let gate = Arc::new(crate::local_gate::LocalGate::open(
            Arc::clone(&shared_clock),
            Arc::clone(&time),
        ));
        let journal_changes = runtime
            .session()
            .journal()
            .map(crate::journal::Journal::attention_changes);
        // A transition the broker commits for a pending approval wakes a held request for the
        // session's attention sources as a host event does.
        if let Some(changes) = &journal_changes {
            broker.attach_attention_changes(Arc::clone(changes));
        }
        let attention_fence = Arc::new(crate::attention_fence::AttentionFence::new(Arc::clone(
            &shared_clock,
        )));
        let expired = tokio::sync::mpsc::unbounded_channel();
        // What the session's application is doing is read from the broker and the question ledger
        // when either changes, by a task that ends with the session or with this service,
        // whichever is first. A worker built outside a runtime, which nothing can wake, follows
        // nothing.
        let application = crate::application::Producer::new(Arc::downgrade(&runtime));
        let deadline_clock = crate::application::DeadlineClock::default();
        let mut evidence = EvidenceTask(None);
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let clock = Arc::clone(&shared_clock);
            let wall = deadline_clock.clone();
            let following = handle.spawn(crate::application::follow_evidence(
                Arc::clone(&application),
                Arc::clone(&runtime),
                Arc::clone(&broker),
                Arc::clone(&questions),
                journal_changes.clone(),
                clock,
                wall,
            ));
            evidence.0 = Some(following.abort_handle());
        }
        let activity = runtime.session().activity();
        Ok(Self {
            _evidence: evidence,
            activity,
            runtime,
            identity,
            endpoint,
            environment_id: binding.environment_id,
            boot_identity: binding.boot_identity,
            boot_epoch,
            windows: ActionWindowIssuer::with_default_validity(Arc::clone(&clock)),
            clock,
            shared_clock,
            order_clock,
            time,
            controller_public_key: binding.controller_public_key,
            gate,
            workflow_run: std::sync::OnceLock::new(),
            shown_receipts: std::sync::Mutex::default(),
            authority: Mutex::new(Authority {
                accepted_generation: Some(binding.controller_generation),
                bound_connection: None,
                proxy_connections: std::collections::BTreeSet::new(),
                input_connections: std::collections::BTreeSet::new(),
                attention_connection: None,
                descriptions_connection: None,
                checks_connection: None,
                offer_connection: None,
                orders: AcceptedOrders::default(),
                owed: None,
                acknowledged: None,
            }),
            connection_order: std::sync::atomic::AtomicU64::new(0),
            dispatch: DispatchBoundary::new(),
            expired: expired.0,
            expired_receiver: Mutex::new(Some(expired.1)),
            connections: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            clean_up_owed: CleanUpOwed::default(),
            admitted: Mutex::new(std::collections::BTreeMap::new()),
            questions,
            attention_reader: Mutex::new(attention_reader),
            journal_changes,
            application,
            agents,
            #[cfg(feature = "testing")]
            deadline_clock,
            #[cfg(feature = "testing")]
            held_attention_requests: std::sync::atomic::AtomicU64::new(0),
            #[cfg(feature = "testing")]
            attention_pages_read: std::sync::atomic::AtomicU64::new(0),
            #[cfg(feature = "testing")]
            held_attention_approvals_head: std::sync::atomic::AtomicU64::new(0),
            attention_fence,
            description_facts,
            checks_run: crate::desktop::checks::OneRun::default(),
            broker,
            plugin_admissions: Arc::new(crate::broker::catalogue::Admissions::new()),
            connector_sources: Arc::new(crate::broker::connectors::ConnectorSources::new()),
            plugin_runtime: None,
            recoveries: crate::recovery::RecoveryCopies::new(),
            build_id: binding.build_id,
            keepalive: LOCAL_KEEPALIVE,
            window_renewal: WINDOW_RENEWAL,
            #[cfg(feature = "testing")]
            withheld_capabilities: Mutex::new(Vec::new()),
            #[cfg(feature = "testing")]
            admission_pause: Mutex::new(None),
            #[cfg(feature = "testing")]
            replacement_pause: Mutex::new(None),
            #[cfg(feature = "testing")]
            presentation_pause: Mutex::new(None),
            #[cfg(feature = "testing")]
            hold_next_delivery: std::sync::atomic::AtomicBool::new(false),
            #[cfg(feature = "testing")]
            item_reply_stall: crate::testing::Stall::default(),
            #[cfg(feature = "testing")]
            received: Mutex::new(Vec::new()),
            output_reasons: crate::diagnostics::OutputReasons::default(),
            #[cfg(feature = "testing")]
            host_cap_looks: std::sync::atomic::AtomicU64::new(0),
            #[cfg(feature = "testing")]
            privacy_write_wait: Mutex::new(PRIVACY_WRITE_WAIT),
            #[cfg(feature = "testing")]
            maintenance_gate: Mutex::new(()),
            #[cfg(feature = "testing")]
            subscriptions_held: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(feature = "testing")]
            maintenance_passes_begun: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(feature = "testing")]
            receipt_threads: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            #[cfg(feature = "testing")]
            receipt_pauses: Arc::new(ReceiptPauses::default()),
            #[cfg(feature = "testing")]
            result_stall: crate::testing::Stall::default(),
            #[cfg(feature = "testing")]
            facts_held: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(feature = "testing")]
            facts_holds_begun: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(feature = "testing")]
            boundary_pause: Mutex::new(None),
            #[cfg(feature = "testing")]
            before_the_boundary_pause: Mutex::new(None),
            #[cfg(feature = "testing")]
            prepared_first: std::sync::atomic::AtomicBool::new(false),
            #[cfg(feature = "testing")]
            input_pause: Mutex::new(None),
            #[cfg(feature = "testing")]
            binding_pause: Mutex::new(None),
            #[cfg(feature = "testing")]
            fence_stall: crate::testing::Stall::default(),
            #[cfg(feature = "testing")]
            after_limits_stall: crate::testing::Stall::default(),
            #[cfg(feature = "testing")]
            preparation_stall: crate::testing::Stall::default(),
            #[cfg(feature = "testing")]
            withdrawal_look_stall: crate::testing::Stall::default(),
            #[cfg(feature = "testing")]
            delivery_slot_stall: crate::testing::Stall::default(),
            #[cfg(feature = "testing")]
            delivery_end_stall: crate::testing::Stall::default(),
            #[cfg(feature = "testing")]
            after_the_dispatch_check_stall: crate::testing::Stall::default(),
            #[cfg(feature = "testing")]
            after_the_hold_stall: crate::testing::Stall::default(),
            #[cfg(feature = "testing")]
            connection_end_stall: crate::testing::Stall::default(),
            #[cfg(feature = "testing")]
            withdrawal_gap_stall: crate::testing::Stall::default(),
            #[cfg(feature = "testing")]
            attachments_taken_stall: crate::testing::Stall::default(),
            #[cfg(feature = "testing")]
            delivery_frame_stall: Arc::new(crate::testing::Stall::default()),
            #[cfg(feature = "testing")]
            read_reply_stall: crate::testing::Stall::default(),
            #[cfg(feature = "testing")]
            read_stamp_stall: crate::testing::Stall::default(),
            #[cfg(feature = "testing")]
            read_checks: std::sync::atomic::AtomicU64::new(0),
            #[cfg(feature = "testing")]
            delivery_view_stall: Arc::new(crate::testing::Stall::default()),
            #[cfg(feature = "testing")]
            delivery_owner_stall: Arc::new(crate::testing::Stall::default()),
            #[cfg(feature = "testing")]
            delivery_event_stall: Arc::new(crate::testing::Stall::default()),
            #[cfg(feature = "testing")]
            view_builds: Arc::default(),
            #[cfg(feature = "testing")]
            after_the_gate_change_stall: crate::testing::Stall::default(),
            #[cfg(feature = "testing")]
            unbinds_waiting: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(feature = "testing")]
            after_the_deadline_check_stall: crate::testing::Stall::default(),
            #[cfg(feature = "testing")]
            detach_waits: std::sync::atomic::AtomicUsize::new(0),
            withdrawals_owed: std::sync::atomic::AtomicU64::new(0),
            withdrawals_done: std::sync::atomic::AtomicU64::new(0),
            detach_tickets: Arc::new(DetachTickets::default()),
            #[cfg(feature = "testing")]
            statements_waiting: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(feature = "testing")]
            withdrawal_stall: crate::testing::Stall::default(),
            #[cfg(feature = "testing")]
            bind_stall: crate::testing::Stall::default(),
            #[cfg(feature = "testing")]
            bind_hold_stall: crate::testing::Stall::default(),
            #[cfg(feature = "testing")]
            owe_fence_stall: crate::testing::Stall::default(),
            #[cfg(feature = "testing")]
            acceptance_stall: crate::testing::Stall::default(),
            #[cfg(feature = "testing")]
            lane_writer_stall: crate::testing::Stall::default(),
            #[cfg(feature = "testing")]
            authority_waits: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(feature = "testing")]
            lane_writers: std::sync::atomic::AtomicUsize::new(0),
            lane_close_bound: crate::runtime::ACCEPTANCE_WRITE_TIMEOUT,
            #[cfg(feature = "testing")]
            upstream_deadline_ms: std::sync::atomic::AtomicU64::new(
                u64::try_from(UPSTREAM_SUBMIT_DEADLINE.as_millis()).unwrap_or(u64::MAX),
            ),
            #[cfg(feature = "testing")]
            upstream_deadline_seam: Arc::default(),
            #[cfg(feature = "testing")]
            refused_for_the_boundary: tokio::sync::watch::Sender::new(0),
            #[cfg(feature = "testing")]
            announcement_watch: Mutex::new(None),
            #[cfg(feature = "testing")]
            announcements_before_a_held_boundary: Mutex::new(None),
            #[cfg(feature = "testing")]
            presentations_waiting: std::array::from_fn(|_| std::sync::atomic::AtomicUsize::new(0)),
            #[cfg(feature = "testing")]
            presentation_tries: std::sync::atomic::AtomicU64::new(0),
            #[cfg(feature = "testing")]
            presentations_begun: std::array::from_fn(|_| std::sync::atomic::AtomicU64::new(0)),
            #[cfg(feature = "testing")]
            presentation_boundary_pause: Mutex::new(None),
            #[cfg(feature = "testing")]
            boundary_waiting: [
                std::sync::atomic::AtomicUsize::new(0),
                std::sync::atomic::AtomicUsize::new(0),
            ],
            #[cfg(feature = "testing")]
            largest_boundary_step_ms: std::sync::atomic::AtomicU64::new(0),
            #[cfg(feature = "testing")]
            first_boundary_pause_ms: std::sync::atomic::AtomicU64::new(
                u64::try_from(BOUNDARY_FIRST_RETRY.as_millis()).unwrap_or(u64::MAX),
            ),
            #[cfg(feature = "testing")]
            try_gate: TryGate::default(),
            #[cfg(feature = "testing")]
            boundary_wakes: std::sync::atomic::AtomicU64::new(0),
            #[cfg(feature = "testing")]
            boundary_pauses_run_out: std::sync::atomic::AtomicU64::new(0),
            #[cfg(feature = "testing")]
            look_pause: Mutex::new(None),
            #[cfg(feature = "testing")]
            owed_done: [
                std::sync::atomic::AtomicU64::new(0),
                std::sync::atomic::AtomicU64::new(0),
                std::sync::atomic::AtomicU64::new(0),
            ],
            #[cfg(feature = "testing")]
            maintenance_passes: std::sync::atomic::AtomicU64::new(0),
            #[cfg(feature = "testing")]
            refusing_announcements: std::sync::atomic::AtomicBool::new(false),
            #[cfg(feature = "testing")]
            evidence_continuation_delay: Mutex::new(None),
            #[cfg(feature = "testing")]
            evidence_forgotten: Mutex::new(std::collections::BTreeSet::new()),
        })
    }

    /// Makes this worker refuse a local caller what the host holds to its owner's lease until the
    /// control daemon that launched it has said what the local owner may do.
    ///
    /// Called for a worker whose launch specification says its daemon tells workers. A worker no
    /// daemon tells (a test, a tool) serves its local caller as it always did.
    pub fn hold_local_access_until_told(&self) {
        self.gate.hold_until_told();
    }

    /// Sends a connection a process bridge made a keepalive every `period` rather than every
    /// [`LOCAL_KEEPALIVE`], so a test sees several of them without waiting for ten seconds each.
    #[cfg(feature = "testing")]
    #[must_use]
    pub const fn with_keepalive(mut self, period: std::time::Duration) -> Self {
        self.keepalive = period;
        self
    }

    /// Ends the link of an input lane whose queue has closed after `bound` rather than after
    /// [`crate::runtime::ACCEPTANCE_WRITE_TIMEOUT`], so a test with a host that does not read does
    /// not wait for five seconds.
    #[cfg(feature = "testing")]
    #[must_use]
    pub const fn with_lane_close_bound(mut self, bound: std::time::Duration) -> Self {
        self.lane_close_bound = bound;
        self
    }

    /// Replaces a connection's action window every `period` rather than every [`WINDOW_RENEWAL`],
    /// so a test sees several of them without waiting for two and a half minutes each.
    #[cfg(feature = "testing")]
    #[must_use]
    pub const fn with_window_renewal(mut self, period: std::time::Duration) -> Self {
        self.window_renewal = period;
        self
    }

    /// Records the workflow run this session was started for, from its launch specification.
    ///
    /// A forwarded `session.close` under the workflow ingress is admitted only for this run.
    /// Recorded once: a second call changes nothing.
    pub fn started_for_workflow(&self, run: kr_protocol::ids::WorkflowRunId) {
        let _ = self.workflow_run.set(run);
    }

    /// Holds the plugin admissions, and the connectors they carry, that this worker read before it
    /// started its shell, so every later snapshot applies to them.
    #[must_use]
    pub fn with_plugin_admissions(
        mut self,
        admissions: Arc<crate::broker::catalogue::Admissions>,
        sources: Arc<crate::broker::connectors::ConnectorSources>,
    ) -> Self {
        admissions.install_into(&self.broker, kr_ipc::now_ms());
        self.plugin_admissions = admissions;
        self.connector_sources = sources;
        self
    }

    /// Has this worker claim the saved conversations its instances own on the host, so that no
    /// other session of the user runs a second agent against one of them. Without it the worker
    /// knows only the instances of its own session.
    #[must_use]
    pub fn with_conversation_claims(self, claims: crate::broker::host_claims::HostClaims) -> Self {
        self.broker.set_host_claims(claims);
        self
    }

    /// Has this worker register the components of its bindings with the plugin runtime, asking the
    /// control daemon for it when a binding first wants one. Without this a binding's component
    /// is reported pending and nothing is asked for.
    #[must_use]
    pub fn with_plugin_runtime(mut self, request: crate::plugin_runtime::RuntimeRequest) -> Self {
        // The same daemon, on the same endpoint, is asked about the drafts an attachment is
        // offered from.
        self.broker
            .drafts()
            .connect(crate::daemon_link::DaemonLink::new(
                request.session_id,
                request.rendezvous.clone(),
            ));
        self.plugin_runtime = Some(request);
        self
    }

    /// Writes each adapter notice the broker queues and each agent turn that ended or command that
    /// failed to the session's journal, in the order it was queued, for as long as this service
    /// lives.
    ///
    /// Nothing queues a transition twice, so a notice the journal refuses is kept, with every
    /// notice queued after it, and written once the journal's own recovery has made it healthy
    /// again: a lost one would leave the attention item it raises, or the one it resolves, as it
    /// was. A session with no journal has nowhere to write them, and keeps none.
    async fn record_notices(
        service: std::sync::Weak<Self>,
        broker: Arc<crate::broker::Broker>,
        session_notices: Arc<crate::notices::SessionNotices>,
    ) {
        let mut unwritten = std::collections::VecDeque::new();
        let mut condition: Option<
            tokio::sync::watch::Receiver<crate::persistence::fault::JournalCondition>,
        > = None;
        loop {
            match condition.as_mut() {
                // What the journal refused waits for its recovery, not for another notice.
                Some(condition) if !unwritten.is_empty() || !session_notices.is_empty() => {
                    if condition
                        .wait_for(crate::persistence::fault::JournalCondition::is_healthy)
                        .await
                        .is_err()
                    {
                        return;
                    }
                }
                _ => {
                    tokio::select! {
                        () = broker.notices_waiting() => {}
                        () = session_notices.queued() => {}
                    }
                }
            }
            let Some(service) = service.upgrade() else {
                return;
            };
            unwritten.extend(broker.take_notices());
            if unwritten.is_empty() && session_notices.is_empty() {
                continue;
            }
            let mut session = service.runtime.session();
            let cursor = session.output_cursor();
            let now = kr_ipc::now_ms();
            let Some(journal) = session.journal_mut() else {
                unwritten.clear();
                session_notices.clear();
                continue;
            };
            if condition.is_none() {
                condition = Some(journal.health().watch());
            }
            while let Some(notice) = unwritten.front() {
                // A refusal has faulted the journal, which is what the wait above waits out.
                if journal
                    .record_adapter_event(
                        notice.plugin_id.as_str(),
                        notice.transition,
                        &notice.text,
                        cursor,
                        now,
                        notice.stamp,
                    )
                    .is_err()
                {
                    break;
                }
                unwritten.pop_front();
            }
            if unwritten.is_empty() {
                session.write_session_notices();
            }
        }
    }

    /// Returns the plugin admissions this worker holds.
    #[must_use]
    pub fn plugin_admissions(&self) -> &Arc<crate::broker::catalogue::Admissions> {
        &self.plugin_admissions
    }

    /// Returns the connectors the admissions carry.
    #[must_use]
    pub fn connector_sources(&self) -> &Arc<crate::broker::connectors::ConnectorSources> {
        &self.connector_sources
    }

    /// Takes one part of a snapshot of plugin admissions on the control daemon's authority
    /// connection, and applies the snapshot once every part has arrived: the answer is the
    /// report's first part, and the rest follow it on this connection.
    ///
    /// Only the authority connection of the generation this connection proved hands this worker
    /// admissions. A part out of order discards the snapshot it would belong to, and a snapshot
    /// whose connection ends part way is never applied.
    async fn plugin_admissions_part(
        &self,
        state: &mut ConnectionState,
        part: kr_protocol::admission::PluginAdmissions,
    ) -> Option<ControlFrame> {
        let refuse = |state: &mut ConnectionState, code: ErrorCode, message: &str| {
            state.admissions_parts.clear();
            Some(failure(
                RequestId::new(0),
                &ProtocolError::new(code, message),
            ))
        };
        if state.facts.client_kind != LocalClientKind::Controller
            || state.facts.controller_role != ControllerConnectionRole::Authority
        {
            return refuse(
                state,
                ErrorCode::PermissionDenied,
                "only the control daemon's authority connection hands this worker its plugin \
                 admissions",
            );
        }
        if let Err(error) = self.check_authority(&state.facts) {
            state.admissions_parts.clear();
            return Some(failure(RequestId::new(0), &error.to_protocol_error()));
        }
        if part.environment_id != self.environment_id
            || state.facts.generation != Some(part.frame.generation)
        {
            return refuse(
                state,
                ErrorCode::PermissionDenied,
                "these admissions name another environment, or another controller generation \
                 than this connection proved",
            );
        }
        let follows = match state.admissions_parts.last() {
            None => part.part == 1,
            Some(last) => {
                last.frame == part.frame
                    && last.policy == part.policy
                    && last.parts == part.parts
                    && part.part == last.part.saturating_add(1)
            }
        };
        if !follows
            || part.parts == 0
            || part.part > part.parts
            || part.parts > kr_protocol::limits::MAX_ADMISSION_PARTS
        {
            return refuse(
                state,
                ErrorCode::InvalidArgument,
                "the parts of a snapshot of plugin admissions arrived out of order",
            );
        }
        let complete = part.part == part.parts;
        state.admissions_parts.push(part);
        if !complete {
            return None;
        }
        let parts = std::mem::take(&mut state.admissions_parts);
        // Read and checked before anything a connection needs is taken, and on the blocking pool:
        // a package slow to read holds this snapshot alone, never a replacement of the authority
        // and never a thread the runtime serves the other connections, the listener and the timers
        // with.
        let admissions = Arc::clone(&self.plugin_admissions);
        let prepared = match tokio::task::spawn_blocking(move || admissions.prepare(&parts)).await {
            Ok(prepared) => prepared,
            // A read that panicked ends this connection, as it did on the connection's own task.
            Err(error) if error.is_panic() => std::panic::resume_unwind(error.into_panic()),
            // The runtime is shutting down, and this connection with it.
            Err(_) => return None,
        };
        {
            // Published inside the authority's own boundary, and checked again there: a
            // replacement that fences this connection takes the same lock, so it lands wholly
            // before this (which then publishes nothing) or wholly after.
            let authority = self
                .authority
                .lock()
                .expect("the authority lock is not poisoned");
            if let Err(error) = Self::check_bound(&state.facts, &authority) {
                return Some(failure(RequestId::new(0), &error.to_protocol_error()));
            }
            if let Some(prepared) = prepared {
                self.plugin_admissions.publish(
                    prepared,
                    &self.connector_sources,
                    &self.broker,
                    kr_ipc::now_ms(),
                );
            }
        }
        let session_id = self.runtime.session().id();
        let report = match self.plugin_admissions.report(
            session_id,
            self.broker.live_bindings(),
            &self.broker.action_refusals(),
        ) {
            Ok(report) => report,
            Err(why) => {
                return Some(failure(
                    RequestId::new(0),
                    &ProtocolError::new(ErrorCode::ResourceUnavailable, why),
                ));
            }
        };
        let mut report = report
            .into_iter()
            .map(|part| ControlFrame::PluginAdmissionsAck(Box::new(part)));
        let first = report.next();
        state.pending_report = report.collect();
        first
    }

    /// Puts the action windows and each action's deadline on `clock`, for this host's own tests: a
    /// test that moves a clock by hand moves this worker's with it. The clock a deadline crosses
    /// from the daemon on, and the session's time contract, keep their own sources.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn on_clock(mut self, clock: Arc<dyn ContinuousClock>) -> Self {
        self.windows = ActionWindowIssuer::with_default_validity(Arc::clone(&clock));
        self.clock = clock;
        self
    }

    /// Stops the next approval immediately before the broker admits it, for this host's own tests.
    ///
    /// The receipt has been accepted durably by then and the dispatch marker has not been written,
    /// which is the interval section 24 divides. Every other seam a test controls inside that
    /// interval runs under the broker's own lock, so a test that wanted to resolve the resource or
    /// replace its evidence from one would deadlock rather than race.
    ///
    /// Returns the end that says the service has arrived, and the end that lets it go. The pause
    /// fires once.
    #[cfg(feature = "testing")]
    pub fn pause_before_admission(
        &self,
    ) -> (
        std::sync::mpsc::Receiver<()>,
        std::sync::mpsc::SyncSender<()>,
    ) {
        let (arrived, watch) = std::sync::mpsc::sync_channel(1);
        let (release, go) = std::sync::mpsc::sync_channel(1);
        *self
            .admission_pause
            .lock()
            .expect("the pause is not poisoned") = Some((arrived, go));
        (watch, release)
    }

    /// Waits at the pause above, where one is armed. Compiled away in every shipped build.
    #[cfg(feature = "testing")]
    fn wait_before_admission(&self) {
        let armed = self
            .admission_pause
            .lock()
            .expect("the pause is not poisoned")
            .take();
        if let Some((arrived, go)) = armed {
            let _ = arrived.send(());
            let _ = go.recv();
        }
    }

    /// The same, without the feature: there is no pause.
    #[cfg(not(feature = "testing"))]
    #[expect(
        clippy::unused_self,
        reason = "it is the shipped form of a method that reads this service's own pause"
    )]
    const fn wait_before_admission(&self) {}

    /// Stops the next controller presentation before it takes the dispatch boundary, for this
    /// host's own tests.
    ///
    /// The presentation has answered its challenge and holds no lock, which is where one waits
    /// whose connection the daemon has since given up on: its frame is in the worker, and the
    /// connection's task reads nothing more until the frame is decided. The pause fires once, for
    /// the first presentation that reaches it.
    #[cfg(feature = "testing")]
    pub fn pause_before_presentation(&self) -> PresentationPause {
        let (arrived, arrival) = std::sync::mpsc::sync_channel(1);
        let (release, go) = std::sync::mpsc::sync_channel(1);
        let (decided, decision) = std::sync::mpsc::sync_channel(1);
        *self
            .presentation_pause
            .lock()
            .expect("the pause is not poisoned") = Some(ArmedPresentation {
            arrived,
            go,
            decided,
        });
        PresentationPause {
            arrived: arrival,
            release,
            decided: decision,
        }
    }

    /// Waits at the pause above, where one is armed, and returns what says the presentation has
    /// been decided once it is dropped. Compiled away in every shipped build.
    #[cfg(feature = "testing")]
    fn wait_before_presentation(&self) -> PresentationDecided {
        let armed = self
            .presentation_pause
            .lock()
            .expect("the pause is not poisoned")
            .take();
        PresentationDecided(armed.map(|armed| {
            let _ = armed.arrived.send(());
            let _ = armed.go.recv();
            armed.decided
        }))
    }

    /// Stops the next presentation inside the dispatch boundary, the moment it holds it and before
    /// it asks whether its peer has gone, for this host's own tests.
    ///
    /// Returns the end that says the presentation has arrived, and the end that lets it go. Letting
    /// it go with `true` says the test has ended the peer: the presentation then waits, to a bound,
    /// until the system reports the peer gone, which a runtime that releases a closed connection
    /// only when it next turns reports late. The pause fires once.
    #[cfg(feature = "testing")]
    pub fn pause_inside_presentation(
        &self,
    ) -> (
        std::sync::mpsc::Receiver<()>,
        std::sync::mpsc::SyncSender<bool>,
    ) {
        let (arrived, watch) = std::sync::mpsc::sync_channel(1);
        let (release, go) = std::sync::mpsc::sync_channel(1);
        *self
            .presentation_boundary_pause
            .lock()
            .expect("the pause is not poisoned") = Some((arrived, go));
        (watch, release)
    }

    /// Waits at the pause above, where one is armed. Compiled away in every shipped build.
    #[cfg(feature = "testing")]
    fn wait_inside_presentation(&self, state: &ConnectionState) {
        let armed = self
            .presentation_boundary_pause
            .lock()
            .expect("the pause is not poisoned")
            .take();
        if let Some((arrived, go)) = armed {
            let _ = arrived.send(());
            if go.recv().unwrap_or(false) {
                Self::until_the_peer_has_gone(state);
            }
        }
    }

    /// Whether the authority record has a connection bound as the controller's, for this host's own
    /// tests. It waits for the record, so it is not asked while a holder has it.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn controller_is_bound_for_tests(&self) -> bool {
        self.authority
            .lock()
            .expect("the authority lock is not poisoned")
            .bound_connection
            .is_some()
    }

    /// Takes the authority record and holds it until the returned guard is dropped, for this
    /// host's own tests: what a generation that is being decided holds while it reads the journal.
    ///
    /// The guard is taken on the calling thread and has to be dropped on it.
    #[cfg(feature = "testing")]
    pub fn hold_the_authority_for_tests(&self) -> AuthorityHeld<'_> {
        AuthorityHeld {
            _record: self
                .authority
                .lock()
                .expect("the authority lock is not poisoned"),
        }
    }

    /// Takes the dispatch boundary and holds it until the returned guard is dropped, for this
    /// host's own tests: what an announcement of an authority revision meets while a mutation, a
    /// generation another link presents or a maintenance pass is inside it.
    ///
    /// The guard is taken on the calling thread and has to be dropped on it.
    #[cfg(feature = "testing")]
    pub fn hold_the_dispatch_boundary(&self) -> DispatchGuard<'_> {
        self.take_boundary()
            .expect("the dispatch barrier is not poisoned")
    }

    /// Stops the next release of the dispatch boundary that `holder`, a thread of the case's own,
    /// makes, between its unlock and its wake of the requests that wait for it, for this host's own
    /// tests.
    ///
    /// Returns the end that says the release has reached the pause, with the boundary unlocked and
    /// nothing woken, and the end that lets it go on to the wake. The pause fires once, for the
    /// first release that `holder` makes, and holds that thread: a release by another thread, a
    /// presentation's own among them, passes it by, and the case does not wait for the holder on a
    /// thread of the runtime.
    #[cfg(feature = "testing")]
    pub fn pause_after_the_boundary_is_unlocked(
        &self,
        holder: std::thread::ThreadId,
    ) -> (
        std::sync::mpsc::Receiver<()>,
        std::sync::mpsc::SyncSender<()>,
    ) {
        let (arrived, watch) = std::sync::mpsc::sync_channel(1);
        let (release, go) = std::sync::mpsc::sync_channel(1);
        *self
            .dispatch
            .pause_after_unlock
            .lock()
            .expect("the pause is not poisoned") = Some((holder, arrived, go));
        (watch, release)
    }

    /// Runs the fence this worker owes for a revision whose announcement it refused, as its own
    /// maintenance does on its next tick, for this host's own tests.
    #[cfg(feature = "testing")]
    pub fn fence_what_is_owed_for_tests(&self) {
        let barrier = self
            .take_boundary()
            .expect("the dispatch barrier is not poisoned");
        self.fence_what_is_owed(&barrier);
    }

    /// How many controller connections this worker has answered the hello of so far, for this
    /// host's own tests: each is a link the daemon opened.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn controller_connections_for_tests(&self) -> u64 {
        self.connection_order
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// How many presentations of a generation are waiting for the dispatch boundary now, of every
    /// role, for this host's own tests: each is a link whose opener has not been answered. A case
    /// that has more than one role presenting at a worker reads the count of one role instead.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn presentations_waiting_for_tests(&self) -> usize {
        self.presentations_waiting
            .iter()
            .map(|count| count.load(std::sync::atomic::Ordering::SeqCst))
            .sum()
    }

    /// How many presentations of a generation are waiting for the dispatch boundary now on
    /// connections that declared `role`, for this host's own tests: a presentation of another role
    /// is not in it.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn presentations_waiting_for_role_for_tests(
        &self,
        role: ControllerConnectionRole,
    ) -> usize {
        self.presentations_waiting[presentation_role_slot(role)]
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// How many mutations wait for the dispatch boundary now, for this host's own tests: each is a
    /// request whose peer has not been answered and has not gone.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn mutations_waiting_for_tests(&self) -> usize {
        self.boundary_waiting[0].load(std::sync::atomic::Ordering::SeqCst)
    }

    /// How many prepared actions wait for the dispatch boundary now, for this host's own tests.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn prepared_waiting_for_tests(&self) -> usize {
        self.boundary_waiting[1].load(std::sync::atomic::Ordering::SeqCst)
    }

    /// The longest pause any wait for the dispatch boundary asked its timer for so far, for this
    /// host's own tests. It is what the wait requested and not how long anything took.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn largest_boundary_step_for_tests(&self) -> std::time::Duration {
        std::time::Duration::from_millis(
            self.largest_boundary_step_ms
                .load(std::sync::atomic::Ordering::SeqCst),
        )
    }

    /// Sets the first pause of every wait for the dispatch boundary that begins from now on, for
    /// this host's own tests. A wait that is woken by a release keeps it, so a long first pause
    /// leaves a wait with nothing but a release to end it.
    #[cfg(feature = "testing")]
    pub fn set_first_boundary_pause_for_tests(&self, pause: std::time::Duration) {
        self.first_boundary_pause_ms.store(
            u64::try_from(pause.as_millis()).unwrap_or(u64::MAX),
            std::sync::atomic::Ordering::SeqCst,
        );
    }

    /// Makes every presentation stop after a try that finds the dispatch boundary held and counts
    /// it, until [`Self::let_parked_presentations_go_for_tests`], for this host's own tests. The try
    /// is counted before the stop, and the stop comes before anything that the wait does next, so
    /// that a case decides what happens between a try and the wait that follows it. The stop holds a
    /// thread that the runtime does without.
    #[cfg(feature = "testing")]
    pub fn park_presentations_after_a_try_for_tests(&self) {
        self.try_gate.state().armed = true;
    }

    /// How many presentations are stopped after a counted try now, for this host's own tests.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn presentations_parked_for_tests(&self) -> u64 {
        self.try_gate.state().parked
    }

    /// Lets the presentations that are stopped after a counted try go on, for this host's own tests.
    /// The next try of each stops again.
    #[cfg(feature = "testing")]
    pub fn let_parked_presentations_go_for_tests(&self) {
        self.try_gate.let_go(false);
    }

    /// Lets the presentations that are stopped go on and stops no more, for this host's own tests.
    #[cfg(feature = "testing")]
    pub fn stop_parking_presentations_for_tests(&self) {
        self.try_gate.let_go(true);
    }

    /// How many waits for the dispatch boundary have ended because it was let go, for this host's
    /// own tests. It counts a wait that a release woke, and no wait that its pause ended.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn boundary_wakes_for_tests(&self) -> u64 {
        self.boundary_wakes
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// How many waits for the dispatch boundary have ended because their pause ran out, for this
    /// host's own tests.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn boundary_pauses_run_out_for_tests(&self) -> u64 {
        self.boundary_pauses_run_out
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Stops the next mutation or prepared action inside the dispatch boundary, the moment it
    /// holds it and before it asks whether its peer has gone, for this host's own tests.
    ///
    /// Returns the end that says the request has arrived, and the end that lets it go. Letting it
    /// go with `true` says the test has ended the peer: the request then waits, to a bound, until
    /// the system reports the peer gone, which a runtime that releases a closed connection only
    /// when it next turns reports late, and a Windows pipe stays open until then. The pause fires
    /// once.
    #[cfg(feature = "testing")]
    pub fn pause_before_the_look(
        &self,
    ) -> (
        std::sync::mpsc::Receiver<()>,
        std::sync::mpsc::SyncSender<bool>,
    ) {
        let (arrived, watch) = std::sync::mpsc::sync_channel(1);
        let (release, go) = std::sync::mpsc::sync_channel(1);
        *self.look_pause.lock().expect("the pause is not poisoned") = Some((arrived, go));
        (watch, release)
    }

    /// Waits at the pause above, where one is armed. Compiled away in every shipped build.
    #[cfg(feature = "testing")]
    fn wait_before_the_look(&self, state: &ConnectionState) {
        let armed = self
            .look_pause
            .lock()
            .expect("the pause is not poisoned")
            .take();
        if let Some((arrived, go)) = armed {
            let _ = arrived.send(());
            if go.recv().unwrap_or(false) {
                Self::until_the_peer_has_gone(state);
            }
        }
    }

    /// Waits, for 15 seconds at most, until the system reports the peer of `state` gone.
    #[cfg(feature = "testing")]
    fn until_the_peer_has_gone(state: &ConnectionState) {
        let end = std::time::Instant::now() + std::time::Duration::from_secs(15);
        while !state.peer_has_gone() && std::time::Instant::now() < end {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    /// Takes the attention fence's own lock and holds it until the guard is dropped, for this
    /// host's own tests: what a statement holds while it reads the journal.
    ///
    /// The guard is taken on the calling thread and has to be dropped on it.
    #[cfg(feature = "testing")]
    pub fn hold_the_attention_fence_for_tests(&self) -> crate::attention_fence::FenceHeld<'_> {
        self.attention_fence.hold_for_tests()
    }

    /// The attention connection the fence speaks through now, for this host's own tests.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn attention_connection_for_tests(&self) -> Option<ConnectionId> {
        self.attention_fence.current_connection()
    }

    /// How many rejections, detaches and unbinds the owner has done, for this host's own tests: one
    /// count for each entry it took, so an entry done twice shows as two.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn owed_done_for_tests(&self) -> (u64, u64, u64) {
        let count = |slot: usize| self.owed_done[slot].load(std::sync::atomic::Ordering::SeqCst);
        (count(0), count(1), count(2))
    }

    /// How many connections this worker is serving now, for this host's own tests.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn connections_held_for_tests(&self) -> usize {
        self.connections.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// The revision this worker acknowledged to a generation of the control daemon, and which
    /// generation, as the authority record holds it, for this host's own tests.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn acknowledgement_for_tests(
        &self,
    ) -> Option<(ControllerGeneration, kr_protocol::ids::AuthorityRevision)> {
        self.authority
            .lock()
            .expect("the authority lock is not poisoned")
            .acknowledged
    }

    /// How many maintenance passes have finished, for this host's own tests. The first runs when
    /// the host starts serving, and takes the dispatch boundary.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn maintenance_passes_for_tests(&self) -> u64 {
        self.maintenance_passes
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// How many presentations of a generation have begun on connections that declared `role`, for
    /// this host's own tests: a count that a presentation whose peer has gone does not lower, and
    /// that a presentation of another role does not raise. A connection that declared no role is
    /// counted for the authority.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn presentations_begun_for_tests(&self, role: ControllerConnectionRole) -> u64 {
        self.presentations_begun[presentation_role_slot(role)]
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// How many times a presentation has found the dispatch boundary held and tried again, for
    /// this host's own tests.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn presentation_tries_for_tests(&self) -> u64 {
        self.presentation_tries
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Makes every announcement of an authority revision find the dispatch boundary held, or stops
    /// doing so, for this host's own tests. Presentations of a generation are not held, so a link
    /// opens as usual.
    #[cfg(feature = "testing")]
    pub fn refuse_announcements_for_tests(&self, refusing: bool) {
        self.refusing_announcements
            .store(refusing, std::sync::atomic::Ordering::SeqCst);
    }

    /// Makes every page of evidence after the first wait `delay` before it is answered, for this
    /// host's own tests.
    #[cfg(feature = "testing")]
    pub fn delay_evidence_continuations_for_tests(&self, delay: std::time::Duration) {
        *self
            .evidence_continuation_delay
            .lock()
            .expect("the delay is not poisoned") = Some(delay);
    }

    /// Makes this worker answer, for `revision`, that it no longer holds the names of that
    /// revocation's fence, for this host's own tests.
    #[cfg(feature = "testing")]
    pub fn forget_evidence_for_tests(&self, revision: u64) {
        self.evidence_forgotten
            .lock()
            .expect("the set is not poisoned")
            .insert(revision);
    }

    /// Makes this worker answer for `revision` with the names of that revocation's fence again,
    /// after [`Self::forget_evidence_for_tests`], for this host's own tests.
    #[cfg(feature = "testing")]
    pub fn remember_evidence_for_tests(&self, revision: u64) {
        self.evidence_forgotten
            .lock()
            .expect("the set is not poisoned")
            .remove(&revision);
    }

    /// How many announcements of an authority revision have been refused so far because the
    /// dispatch boundary was held, for this host's own tests.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn refusals_for_the_boundary(&self) -> usize {
        *self.refused_for_the_boundary.borrow()
    }

    /// Waits until more than `seen` announcements of an authority revision have been refused
    /// because the dispatch boundary was held, for this host's own tests.
    #[cfg(feature = "testing")]
    pub async fn refused_for_the_boundary_beyond(&self, seen: usize) {
        let mut refusals = self.refused_for_the_boundary.subscribe();
        let _ = refusals.wait_for(|count| *count > seen).await;
    }

    /// Takes the turn to write on the current attention connection and holds it until the
    /// returned guard is dropped, for this host's own tests.
    ///
    /// Every frame the connection carries waits for its turn, so a statement then waits exactly as
    /// it waits behind a frame the daemon is not reading. A test cannot make that wait through the
    /// socket alone, because how much a socket takes before it refuses more differs between
    /// platforms. Nothing when there is no attention connection.
    #[cfg(feature = "testing")]
    pub async fn hold_attention_turn(&self) -> Option<tokio::sync::OwnedMutexGuard<()>> {
        let connection_id = self.attention_fence.current_connection()?;
        let turn = self
            .admitted
            .lock()
            .expect("the connection registry is not poisoned")
            .get(&connection_id)
            .map(|registration| Arc::clone(&registration.writable.turn))?;
        Some(turn.lock_owned().await)
    }

    /// Returns whether a privacy transition is raised, for this host's own tests.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn attention_transition_raised(&self) -> bool {
        self.attention_fence.is_raised()
    }

    /// Returns the method and parameters of every request and mutation this service has been
    /// sent, in the order it began on them, for this host's own tests.
    ///
    /// A keystroke served beside a request that waits is recorded when it is served, which can be
    /// before the request it follows has finished.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn received(&self) -> Vec<(kr_protocol::method::MethodName, ParamsValue)> {
        self.received
            .lock()
            .expect("the record is not poisoned")
            .clone()
    }

    /// Returns how many passes of the host's maintenance this service has begun, for this host's
    /// own tests. The passes are made by the task that [`Self::serve`] starts and by
    /// [`Self::maintain_now`], so a service that is not served and was never asked has begun none.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn maintenance_passes_begun(&self) -> usize {
        self.maintenance_passes_begun
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Returns how many question subscriptions long polls are holding at this moment, for this
    /// host's own tests.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn subscriptions_held(&self) -> usize {
        self.subscriptions_held
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Returns how many threads of receipt reads this service has alive at this moment, for this
    /// host's own tests. A thread is counted from the moment a read starts it until it returns,
    /// whatever it is waiting for.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn receipt_threads_alive(&self) -> usize {
        self.receipt_threads
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Stops the thread of the next receipt read before it takes the session, for this host's own
    /// tests. It makes the thread late for its caller's deadline by as long as the test likes.
    ///
    /// Returns the end that says the thread has arrived, and the end that lets it go. The stop
    /// fires once.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn pause_receipt_before_the_take(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        std::sync::mpsc::Sender<()>,
    ) {
        self.receipt_pauses.before_the_take.arm_blocking()
    }

    /// Stops the thread of the next receipt read after it has taken the session and before it
    /// tells its caller, for this host's own tests. The thread holds the session while it stands.
    ///
    /// Returns the end that says the thread has arrived, and the end that lets it go. The stop
    /// fires once.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn pause_receipt_before_the_send(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        std::sync::mpsc::Sender<()>,
    ) {
        self.receipt_pauses.before_the_send.arm_blocking()
    }

    /// Stops the next `session.command.result` question after it let go of the session and before
    /// it takes the fence's lease, for this host's own tests. The question's thread stands there,
    /// holding neither the session nor the fence.
    ///
    /// Returns the end that says the question has arrived, and the end that lets it go. The stop
    /// fires once.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn pause_a_command_result_before_its_lease(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        std::sync::mpsc::Sender<()>,
    ) {
        self.result_stall.arm_blocking()
    }

    /// How many description facts requests this service is holding at this moment, for the host
    /// crates' own tests: a test makes its change once the request it means to be held is.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn held_facts_requests(&self) -> usize {
        self.facts_held.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// How many times a description facts request has begun to be held, in all, for the host
    /// crates' own tests: a request that replaced another is one more.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn facts_holds_begun(&self) -> usize {
        self.facts_holds_begun
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Stops the next mutation inside the dispatch boundary, the moment it holds it, for this
    /// host's own tests.
    ///
    /// Nothing else is held while it waits, so what a test does meanwhile meets a worker whose
    /// boundary is taken and whose session is free, which is what a mutation leaves as it enters
    /// the boundary. Returns the end that says the mutation has arrived, and the end that lets it
    /// go. The pause fires once.
    #[cfg(feature = "testing")]
    pub fn pause_inside_boundary(
        &self,
    ) -> (
        std::sync::mpsc::Receiver<()>,
        std::sync::mpsc::SyncSender<()>,
    ) {
        let (arrived, watch) = std::sync::mpsc::sync_channel(1);
        let (release, go) = std::sync::mpsc::sync_channel(1);
        *self
            .boundary_pause
            .lock()
            .expect("the pause is not poisoned") = Some((arrived, go));
        (watch, release)
    }

    /// Waits at the pause above, where one is armed. Compiled away in every shipped build.
    #[cfg(feature = "testing")]
    fn wait_inside_boundary(&self) {
        let armed = self
            .boundary_pause
            .lock()
            .expect("the pause is not poisoned")
            .take();
        if let Some((arrived, go)) = armed {
            let _ = arrived.send(());
            // The wait holds a thread of the runtime this worker runs on. A task that thread has
            // just spawned waits in a slot only that thread runs from, so a wait that simply
            // blocked would leave that task, and whatever needs it, behind the release. The thread
            // hands what it holds to another before it blocks. A runtime that has one thread has
            // nothing to hand it to, and there the wait only blocks.
            let wait = move || {
                let _ = go.recv();
            };
            let several = tokio::runtime::Handle::try_current().is_ok_and(|runtime| {
                runtime.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread
            });
            if several {
                tokio::task::block_in_place(wait);
            } else {
                wait();
            }
        }
    }

    /// The same, without the feature: there is no pause.
    #[cfg(not(feature = "testing"))]
    #[expect(
        clippy::unused_self,
        reason = "it is the shipped form of a method that reads this service's own pause"
    )]
    const fn wait_inside_boundary(&self) {}

    /// Stops the next mutation after the checks of its entry and before it takes the dispatch
    /// boundary, for this host's own tests: what changes while it waits there is what the
    /// boundary's own checks meet.
    ///
    /// Returns the end that says the mutation has arrived, and the end that lets it go. The pause
    /// fires once.
    #[cfg(feature = "testing")]
    pub fn pause_before_the_boundary(
        &self,
    ) -> (
        std::sync::mpsc::Receiver<()>,
        std::sync::mpsc::SyncSender<()>,
    ) {
        let (arrived, watch) = std::sync::mpsc::sync_channel(1);
        let (release, go) = std::sync::mpsc::sync_channel(1);
        *self
            .before_the_boundary_pause
            .lock()
            .expect("the pause is not poisoned") = Some((arrived, go));
        (watch, release)
    }

    /// Waits at the pause above, where one is armed. Compiled away in every shipped build.
    #[cfg(feature = "testing")]
    fn wait_before_the_boundary(&self) {
        let armed = self
            .before_the_boundary_pause
            .lock()
            .expect("the pause is not poisoned")
            .take();
        if let Some((arrived, go)) = armed {
            let _ = arrived.send(());
            let wait = move || {
                let _ = go.recv();
            };
            let several = tokio::runtime::Handle::try_current().is_ok_and(|runtime| {
                runtime.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread
            });
            if several {
                tokio::task::block_in_place(wait);
            } else {
                wait();
            }
        }
    }

    /// The same, without the feature: there is no pause.
    #[cfg(not(feature = "testing"))]
    #[expect(
        clippy::unused_self,
        reason = "it is the shipped form of a method that reads this service's own pause"
    )]
    const fn wait_before_the_boundary(&self) {}

    /// Stops the next fence of an authority revision after its journal pass, with the session held
    /// and the revision not yet installed, for this host's own tests.
    ///
    /// Returns the end that says the fence has arrived, and the end that lets it go. The stop
    /// fires once.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn stall_next_fence(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        std::sync::mpsc::Sender<()>,
    ) {
        self.fence_stall.arm()
    }

    /// Stops the next withdrawal of local connections after it has seen a connection's attachment
    /// list empty and before it looks at that connection's delivery slot, for this host's own
    /// tests.
    ///
    /// Returns the end that says the withdrawal has arrived, and the end that lets it go. The stop
    /// fires once.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn stall_withdrawal_after_an_empty_look(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        std::sync::mpsc::Sender<()>,
    ) {
        self.withdrawal_look_stall.arm()
    }

    /// Stops the next start of a delivery once it has taken its connection's delivery slot and
    /// before it takes the connection registry, for this host's own tests.
    ///
    /// Returns the end that says the start has arrived, and the end that lets it go. The stop
    /// fires once.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn stall_delivery_after_its_slot(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        std::sync::mpsc::Sender<()>,
    ) {
        self.delivery_slot_stall.arm()
    }

    /// Stops the next start of a delivery at its end, after it has let go of the slot and the
    /// registry, for this host's own tests.
    ///
    /// Returns the end that says the start has finished, and the end that lets it go. The stop
    /// fires once.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn stall_delivery_at_the_end_of_its_start(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        std::sync::mpsc::Sender<()>,
    ) {
        self.delivery_end_stall.arm()
    }

    /// Stops the next first admission of a mutation after it has checked its limits and before it
    /// checks its window, for this host's own tests: the journal has been read for the uncertain
    /// outcome in the way, and the session is not yet held.
    ///
    /// Returns the end that says the admission has arrived, and the end that lets it go. The stop
    /// fires once.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn stall_next_admission_after_its_limits(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        std::sync::mpsc::Sender<()>,
    ) {
        self.after_limits_stall.arm()
    }

    /// How many answers to a statement of what the local owner may do, and how many withdrawals of
    /// a connection that its writer asked for, are waiting now, for this host's own tests: each
    /// waits for the hold in place, or for a withdrawal.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn statements_waiting_for_tests(&self) -> usize {
        self.statements_waiting
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Stops the next answer to a statement of what the local owner may do after its wait for the
    /// hold of the dispatch boundary and before it runs the withdrawal it owes, for this host's own
    /// tests.
    ///
    /// Returns the end that says the answer has arrived, and the end that lets it go. The stop
    /// fires once.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn stall_a_statement_after_its_hold(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        std::sync::mpsc::Sender<()>,
    ) {
        self.after_the_hold_stall.arm()
    }

    /// Stops the next mutation after its lease and its deadline were checked inside the session and
    /// before its marker is committed, for this host's own tests. The boundary and the session are
    /// held while it stands, as they are on the way to the marker.
    ///
    /// Returns the end that says the mutation has arrived, and the end that lets it go. The stop
    /// fires once.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn stall_a_mutation_after_its_deadline_check(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        std::sync::mpsc::Sender<()>,
    ) {
        self.after_the_deadline_check_stall.arm()
    }

    /// Stops the next withdrawal of one connection right after its registration has left the
    /// registry, for this host's own tests.
    ///
    /// Returns the end that says the withdrawal has arrived, and the end that lets it go. The stop
    /// fires once.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn stall_a_withdrawal_after_its_remove(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        std::sync::mpsc::Sender<()>,
    ) {
        self.withdrawal_gap_stall.arm()
    }

    /// Stops the next connection that ends, before it takes the attachments it still owns, for this
    /// host's own tests.
    ///
    /// Returns the end that says the connection has arrived, and the end that lets it go. The stop
    /// fires once.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn stall_a_connection_at_its_end(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        std::sync::mpsc::Sender<()>,
    ) {
        self.connection_end_stall.arm()
    }

    /// Stops the next statement of what the local owner may do right after the gate has changed
    /// and the authority lock is let go, for this host's own tests.
    ///
    /// Returns the end that says the statement has arrived, and the end that lets it go. The stop
    /// fires once.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn stall_a_statement_after_the_gate_changes(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        std::sync::mpsc::Sender<()>,
    ) {
        self.after_the_gate_change_stall.arm()
    }

    /// Stops the next connection that ends right after it has taken the attachments it still owns,
    /// for this host's own tests.
    ///
    /// Returns the end that says the connection has arrived, and the end that lets it go. The stop
    /// fires once.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn stall_a_connection_after_its_attachments_are_taken(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        std::sync::mpsc::Sender<()>,
    ) {
        self.attachments_taken_stall.arm()
    }

    /// Counts local read stamps and attempts to verify them at the writer.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn read_checks(&self) -> u64 {
        self.read_checks.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Stops a local read after the privacy stamp and before its handler starts.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn stall_stamped_read(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        std::sync::mpsc::Sender<()>,
    ) {
        self.read_stamp_stall.arm()
    }

    /// Stops a completed local read before its reply reaches the writer.
    #[cfg(feature = "testing")]
    pub fn stall_read_reply(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        std::sync::mpsc::Sender<()>,
    ) {
        self.read_reply_stall.arm()
    }

    /// Whether a local connection has sent part of a frame.
    #[cfg(all(unix, feature = "testing"))]
    #[must_use]
    pub fn partial_local_frame(&self) -> bool {
        self.admitted
            .lock()
            .expect("registry")
            .values()
            .any(|entry| {
                entry
                    .writable
                    .local
                    .as_ref()
                    .is_some_and(|gate| gate.is_local())
                    && entry
                        .writer
                        .try_lock()
                        .is_ok_and(|writer| writer.is_mid_frame() && writer.has_sent_any())
            })
    }

    /// Stops the next frame a stream's delivery task has in hand before it writes it, for this
    /// host's own tests.
    ///
    /// Returns the end that says the delivery has arrived, and the end that lets it go. The stop
    /// fires once.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn stall_a_delivery_before_its_next_frame(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        std::sync::mpsc::Sender<()>,
    ) {
        self.delivery_frame_stall.arm()
    }

    /// Returns how many times a stream's delivery task has built the launch surface, for this
    /// host's own tests.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn view_builds(&self) -> usize {
        self.view_builds.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Returns how many times a read of the launch view has found the input domain held and
    /// waited for it, for this host's own tests.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn view_domain_waits(&self) -> usize {
        self.runtime.input().view_waits()
    }

    /// Stops the next stream's delivery task right after it has taken a change of the launch
    /// surface and before it reads the input domain, for this host's own tests.
    ///
    /// Returns the end that says the task has arrived, and the end that lets it go. The stop
    /// fires once. Another stream's task can take it, so a test arms it with one stream open.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn stall_a_launch_view_before_its_build(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        std::sync::mpsc::Sender<()>,
    ) {
        self.delivery_view_stall.arm()
    }

    /// Stops the next stream's delivery task after it has read the input domain and before it asks
    /// its connection's attachment list, for this host's own tests.
    ///
    /// Returns the end that says the task has arrived, and the end that lets it go. The stop
    /// fires once. Another stream's task can take it, so a test arms it with one stream open.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn stall_a_launch_view_before_its_owner(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        std::sync::mpsc::Sender<()>,
    ) {
        self.delivery_owner_stall.arm()
    }

    /// Stops the next stream's delivery task once its launch event is built and before it writes
    /// the event, for this host's own tests.
    ///
    /// Returns the end that says the task has arrived, and the end that lets it go. The stop
    /// fires once. Another stream's task can take it, so a test arms it with one stream open.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn stall_a_launch_event_before_its_write(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        std::sync::mpsc::Sender<()>,
    ) {
        self.delivery_event_stall.arm()
    }

    /// How many withdrawals are about to wait, or are waiting, for the attention fence's own lock,
    /// for this host's own tests.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn unbinds_waiting_for_tests(&self) -> usize {
        self.unbinds_waiting
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// How many times an answer to a statement of what the local owner may do has found a detach
    /// pending and waited for it, for this host's own tests.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn detach_waits_for_tests(&self) -> usize {
        self.detach_waits.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// How many holds of the dispatch boundary have ended so far, for this host's own tests.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn releases_of_the_dispatch_boundary_for_tests(&self) -> u64 {
        self.dispatch.releases()
    }

    /// Stops the next mutation that passes the dispatch boundary's check of the local owner's
    /// access, before it takes the session, for this host's own tests.
    ///
    /// Returns the end that says the mutation has arrived, and the end that lets it go. The stop
    /// fires once.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn stall_a_mutation_after_its_dispatch_check(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        std::sync::mpsc::Sender<()>,
    ) {
        self.after_the_dispatch_check_stall.arm()
    }

    /// Stops the next input lane's bind between the two locks it takes, for this host's own
    /// tests.
    ///
    /// Returns the end that says the bind has arrived, and the end that lets it go. The stop fires
    /// once.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn stall_next_lane_bind(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        std::sync::mpsc::Sender<()>,
    ) {
        self.bind_stall.arm()
    }

    /// Stops the next input lane's bind inside its hold of the input domain, with the authority
    /// lock held, for this host's own tests.
    ///
    /// Returns the end that says the bind has arrived, and the end that lets it go. The stop fires
    /// once.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn stall_next_lane_bind_in_its_hold(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        std::sync::mpsc::Sender<()>,
    ) {
        self.bind_hold_stall.arm()
    }

    /// Stops the next record of a revision that a held dispatch boundary refused between the two
    /// locks it takes, for this host's own tests.
    ///
    /// Returns the end that says the record has arrived, and the end that lets it go. The stop
    /// fires once.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn stall_next_owed_fence(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        std::sync::mpsc::Sender<()>,
    ) {
        self.owe_fence_stall.arm()
    }

    /// Stops the next input lane `input.write` after the hold that accepted it has ended, for
    /// this host's own tests.
    ///
    /// Returns the end that says the frame has arrived, and the end that lets it go. The stop
    /// fires once.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn stall_next_lane_acceptance(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        std::sync::mpsc::Sender<()>,
    ) {
        self.acceptance_stall.arm()
    }

    /// Stops the next input lane's writer before it takes the first frame of the lane's queue,
    /// which is the ready frame, for this host's own tests.
    ///
    /// Returns the end that says the writer has arrived, and the end that lets it go. The stop
    /// fires once.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn stall_next_lane_writer(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        std::sync::mpsc::Sender<()>,
    ) {
        self.lane_writer_stall.arm()
    }

    /// Returns how many times a thread has found the authority lock held and waited for it, for
    /// this host's own tests.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn authority_waits(&self) -> usize {
        self.authority_waits
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Returns how many tasks are writing an input lane's queue to its link, for this host's own
    /// tests.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn lane_writers(&self) -> usize {
        self.lane_writers.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Returns how many connections this worker is serving: a connection's loop and its clean-up
    /// have not ended, for this host's own tests.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn served_connections(&self) -> usize {
        self.connections.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Returns how many connections this worker has admitted and not withdrawn, for this host's
    /// own tests.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn admitted_connections(&self) -> usize {
        self.admitted
            .lock()
            .expect("the connection registry is not poisoned")
            .len()
    }

    /// Takes the authority lock. Where this host's own tests are built in, it counts each time it
    /// found the lock held, which is how a test knows that a thread is about to wait for it.
    fn lock_authority(&self) -> std::sync::MutexGuard<'_, Authority> {
        #[cfg(feature = "testing")]
        if let Err(std::sync::TryLockError::WouldBlock) = self.authority.try_lock() {
            self.authority_waits
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        self.authority
            .lock()
            .expect("the authority lock is not poisoned")
    }

    /// Sets how long an admitted operation has to reach its upstream before the worker records an
    /// outcome nobody can establish.
    ///
    /// It exists so that this host's own tests can reach the deadline without waiting out the
    /// shipped one. It is compiled away in every shipped build.
    #[cfg(feature = "testing")]
    pub fn set_upstream_deadline_for_tests(&self, deadline: std::time::Duration) {
        self.upstream_deadline_ms.store(
            u64::try_from(deadline.as_millis()).unwrap_or(u64::MAX),
            std::sync::atomic::Ordering::Release,
        );
    }

    /// Ends the wait of the admitted operation for the transport's call that takes it, the way its
    /// deadline ends it: the wait is dropped, the call's thread goes on, and the caller is told
    /// what a deadline tells, or that nothing was sent where the channel's queue had not taken
    /// what the call carries.
    ///
    /// It exists so that this host's own tests can pass the deadline at a moment they choose, once
    /// a thread of the operation stands where they put it, with the deadline set so long that it
    /// cannot pass first. The end is kept for the next such wait if none is waiting. It is
    /// compiled away in every shipped build.
    #[cfg(feature = "testing")]
    pub fn pass_the_calls_deadline_for_tests(&self) {
        self.upstream_deadline_seam.call.notify_one();
    }

    /// Ends the wait of the admitted operation for what the transport reports once it took the
    /// operation, which for a request is the upstream's answer, the way its deadline ends it: the
    /// receipt says unknown, the reply that comes later is handed on to be watched for, and what a
    /// channel's queue took is a channel's end.
    ///
    /// It exists so that this host's own tests can pass the deadline at a moment they choose, once
    /// the call has returned and nothing has answered, with the deadline set so long that it
    /// cannot pass first. The end is kept for the next such wait if none is waiting. It is
    /// compiled away in every shipped build.
    #[cfg(feature = "testing")]
    pub fn pass_the_answers_deadline_for_tests(&self) {
        self.upstream_deadline_seam.answer.notify_one();
    }

    /// How long an admitted operation has to reach its upstream.
    fn upstream_deadline(&self) -> std::time::Duration {
        #[cfg(feature = "testing")]
        {
            std::time::Duration::from_millis(
                self.upstream_deadline_ms
                    .load(std::sync::atomic::Ordering::Acquire),
            )
        }
        #[cfg(not(feature = "testing"))]
        {
            UPSTREAM_SUBMIT_DEADLINE
        }
    }

    /// The deadline of an operation that is admitted now.
    fn upstream_deadline_from_now(&self) -> Deadline {
        Deadline {
            at: tokio::time::Instant::now() + self.upstream_deadline(),
            #[cfg(feature = "testing")]
            seam: Arc::clone(&self.upstream_deadline_seam),
        }
    }

    /// Stops the next accepted action's preparation before it begins, for this host's own tests.
    ///
    /// The action's receipt says `accepted` by then and its component has not been asked, so the
    /// preparation's own bound has not started to run: the action stays held in its preparation for
    /// as long as a test holds it, while the worker goes on answering the daemon over the
    /// connections the daemon holds. Returns the end that says the preparation has arrived, and
    /// the end that lets it go. The stop fires once, and holds a thread of the runtime the worker
    /// runs on, which hands what it holds to another before it waits: a runtime with one thread
    /// has nothing to hand it to, and a test that arms the stop there stops the worker with it.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn stall_next_preparation(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        std::sync::mpsc::Sender<()>,
    ) {
        self.preparation_stall.arm()
    }

    /// Stops the next withdrawal of a connection's registration right after the latch is set and
    /// before any of its attachments is detached, for this host's own tests.
    ///
    /// Returns the end that says the withdrawal has arrived and the end that lets it go. The stop
    /// fires once, and holds a thread of the runtime the worker runs on, which hands what it holds
    /// to another before it waits.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn stall_next_withdrawal_after_the_latch(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        std::sync::mpsc::Sender<()>,
    ) {
        self.withdrawal_stall.arm()
    }

    /// Makes every connection's loop take a finished preparation before it reads what its client
    /// has sent, for this host's own tests.
    ///
    /// The loop picks between the two at random when both are ready, and a test of what it does
    /// with a preparation while input is waiting needs the order in which the preparation comes
    /// first.
    #[cfg(feature = "testing")]
    pub fn take_preparations_before_reading(&self) {
        self.prepared_first
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// A finished preparation the loop takes before it reads, where its tests ask for that order.
    #[cfg(feature = "testing")]
    fn prepared_before_reading(
        &self,
        prepared: &mut tokio::sync::mpsc::UnboundedReceiver<ReadyPreparation>,
    ) -> Option<ReadyPreparation> {
        if self
            .prepared_first
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            prepared.try_recv().ok()
        } else {
            None
        }
    }

    /// The same, without the feature: the loop's order is its own.
    #[cfg(not(feature = "testing"))]
    #[expect(
        clippy::unused_self,
        reason = "it is the shipped form of a method that reads this service's own setting"
    )]
    const fn prepared_before_reading(
        &self,
        _prepared: &mut tokio::sync::mpsc::UnboundedReceiver<ReadyPreparation>,
    ) -> Option<ReadyPreparation> {
        None
    }

    /// Stops the next binding of a question's or an alert's source to the session while the
    /// kernel is being asked about the caller, for this host's own tests.
    ///
    /// Returns the end that says the binding has arrived, and the end that lets it go. The pause
    /// fires once.
    #[cfg(feature = "testing")]
    pub fn pause_in_binding(
        &self,
    ) -> (
        std::sync::mpsc::Receiver<()>,
        std::sync::mpsc::SyncSender<()>,
    ) {
        let (arrived, watch) = std::sync::mpsc::sync_channel(1);
        let (release, go) = std::sync::mpsc::sync_channel(1);
        *self
            .binding_pause
            .lock()
            .expect("the pause is not poisoned") = Some((arrived, go));
        (watch, release)
    }

    /// Waits at the pause above, where one is armed. Compiled away in every shipped build.
    #[cfg(feature = "testing")]
    fn wait_in_binding(&self) {
        let armed = self
            .binding_pause
            .lock()
            .expect("the pause is not poisoned")
            .take();
        if let Some((arrived, go)) = armed {
            let _ = arrived.send(());
            let _ = go.recv();
        }
    }

    /// The same, without the feature: there is no pause.
    #[cfg(not(feature = "testing"))]
    #[expect(
        clippy::unused_self,
        reason = "it is the shipped form of a method that reads this service's own pause"
    )]
    const fn wait_in_binding(&self) {}

    /// Stops the next raw input write after it has passed the check that holds a local owner to
    /// its lease and before it takes the session, for this host's own tests.
    ///
    /// Returns the end that says the write has arrived, and the end that lets it go. The pause
    /// fires once.
    #[cfg(feature = "testing")]
    pub fn pause_input_before_the_session(
        &self,
    ) -> (
        std::sync::mpsc::Receiver<()>,
        std::sync::mpsc::SyncSender<()>,
    ) {
        let (arrived, watch) = std::sync::mpsc::sync_channel(1);
        let (release, go) = std::sync::mpsc::sync_channel(1);
        *self.input_pause.lock().expect("the pause is not poisoned") = Some((arrived, go));
        (watch, release)
    }

    /// Waits at the pause above, where one is armed. Compiled away in every shipped build.
    #[cfg(feature = "testing")]
    fn wait_before_the_input_session(&self) {
        let armed = self
            .input_pause
            .lock()
            .expect("the pause is not poisoned")
            .take();
        if let Some((arrived, go)) = armed {
            let _ = arrived.send(());
            // The wait holds a thread of the runtime this worker runs on. A runtime whose other
            // threads are all parked leaves its driver unserved while that thread blocks, so the
            // sockets and timers of every connection, a statement that must arrive before this
            // wait is released among them, would wait behind it. The thread hands what it holds
            // to another before it blocks. A runtime that has one thread has nothing to hand it
            // to, and there the wait only blocks.
            let wait = move || {
                let _ = go.recv();
            };
            let several = tokio::runtime::Handle::try_current().is_ok_and(|runtime| {
                runtime.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread
            });
            if several {
                tokio::task::block_in_place(wait);
            } else {
                wait();
            }
        }
    }

    /// The same, without the feature: there is no pause.
    #[cfg(not(feature = "testing"))]
    #[expect(
        clippy::unused_self,
        reason = "it is the shipped form of a method that reads this service's own pause"
    )]
    const fn wait_before_the_input_session(&self) {}

    /// Says, once, when the next authority revision announcement holds the dispatch boundary, for
    /// this host's own tests.
    ///
    /// The announcement goes on from there, so a test that holds the session meets a handler that
    /// has taken the boundary and waits for the session: that is the moment a worker is isolated
    /// in the middle of an announcement, which a test cannot tell from the outside. Returns the
    /// end that receives the message.
    #[cfg(feature = "testing")]
    pub fn announcement_inside_boundary(&self) -> std::sync::mpsc::Receiver<()> {
        let (arrived, watch) = std::sync::mpsc::sync_channel(1);
        *self
            .announcement_watch
            .lock()
            .expect("the watch is not poisoned") = Some(arrived);
        watch
    }

    /// Says that an announcement holds the boundary, where one is watched. Compiled away in every
    /// shipped build.
    #[cfg(feature = "testing")]
    fn announced_inside_boundary(&self) {
        let watching = self
            .announcement_watch
            .lock()
            .expect("the watch is not poisoned")
            .take();
        if let Some(arrived) = watching {
            let _ = arrived.send(());
        }
    }

    /// The same, without the feature: nothing is watched.
    #[cfg(not(feature = "testing"))]
    #[expect(
        clippy::unused_self,
        reason = "it is the shipped form of a method that reads this service's own watch"
    )]
    const fn announced_inside_boundary(&self) {}

    /// Has the announcement of an authority revision that comes after `others` more find the
    /// dispatch boundary held, for this host's own tests, and no other: what an announcement meets
    /// while a mutation, a generation another link presents or a maintenance pass is inside it.
    ///
    /// The worker takes the boundary itself as that announcement arrives and keeps it until it has
    /// answered, so the announcement is refused as one is that meets a boundary someone else holds,
    /// and the next meets it free whenever the daemon makes it. Nothing waits on a thread of the
    /// test: which announcement is refused is decided by how many came before it. Another holder
    /// of the boundary at that moment makes the worker wait for it, which the product path never
    /// does, until that holder lets go.
    #[cfg(feature = "testing")]
    pub fn hold_the_boundary_for_one_announcement_after(&self, others: usize) {
        *self
            .announcements_before_a_held_boundary
            .lock()
            .expect("the count is not poisoned") = Some(others);
    }

    /// Takes the boundary for the announcement that is to find it held, where one is armed.
    /// Compiled away in every shipped build.
    #[cfg(feature = "testing")]
    fn hold_the_boundary_for_this_announcement(&self) -> Option<DispatchGuard<'_>> {
        if self
            .refusing_announcements
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            return Some(
                self.take_boundary()
                    .expect("the dispatch barrier is not poisoned"),
            );
        }
        let mut armed = self
            .announcements_before_a_held_boundary
            .lock()
            .expect("the count is not poisoned");
        match armed.as_mut() {
            Some(0) => {
                *armed = None;
                drop(armed);
                Some(
                    self.take_boundary()
                        .expect("the dispatch barrier is not poisoned"),
                )
            }
            Some(others) => {
                *others -= 1;
                None
            }
            None => None,
        }
    }

    /// Records one request or mutation as it arrives, for this host's own tests.
    #[cfg(feature = "testing")]
    fn record_received(&self, method: &kr_protocol::method::MethodName, params: &ParamsValue) {
        self.received
            .lock()
            .expect("the record is not poisoned")
            .push((method.clone(), params.clone()));
    }

    /// Stops the next connection that replaces a running delivery immediately before it does, for
    /// this host's own tests.
    ///
    /// The answer to the subscription that replaces it has been written by then, and the delivery
    /// being replaced goes on writing what it was sent before, so a test can let it begin a frame
    /// its peer does not take and replace it part way through that frame.
    ///
    /// The pause fires once.
    #[cfg(feature = "testing")]
    pub fn pause_before_replacing_delivery(&self) -> ReplacementPause {
        let (arrived, arrival) = tokio::sync::oneshot::channel();
        let (release, go) = tokio::sync::oneshot::channel();
        let (replaced, replacement) = tokio::sync::oneshot::channel();
        *self
            .replacement_pause
            .lock()
            .expect("the pause is not poisoned") = Some(ArmedReplacement {
            arrived,
            go,
            replaced,
        });
        ReplacementPause {
            arrived: arrival,
            release,
            replaced: replacement,
        }
    }

    /// Holds the next delivery a connection starts until a newer subscription replaces it, for this
    /// host's own tests.
    ///
    /// A delivery begins as soon as the one it replaced has stopped, and nothing orders that
    /// against the connection getting to the next request: a test cannot otherwise say that a
    /// subscription was replaced before it wrote anything. A delivery held here does not begin
    /// until the word that it was replaced has been given, so it finds that word and writes none of
    /// its stream, and whatever is owed to it is settled as it is for a delivery that never began.
    ///
    /// The hold applies to one delivery, the next one a connection starts.
    #[cfg(feature = "testing")]
    pub fn hold_next_delivery_until_replaced(&self) {
        self.hold_next_delivery
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// Stops the next answer that carries a quiet item's address after it is made and before the
    /// check that stands at its send, for this host's own tests.
    ///
    /// Returns the end that says the answer has arrived and the end that lets it go. The stop
    /// fires once.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn stall_the_next_item_reply(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        std::sync::mpsc::Sender<()>,
    ) {
        self.item_reply_stall.arm()
    }

    /// Waits at the pause above, where one is armed, and returns what says the replacement has
    /// happened. Compiled away in every shipped build.
    #[cfg(feature = "testing")]
    async fn wait_before_replacing_delivery(&self) -> Option<tokio::sync::oneshot::Sender<()>> {
        let armed = self
            .replacement_pause
            .lock()
            .expect("the pause is not poisoned")
            .take()?;
        let _ = armed.arrived.send(());
        let _ = armed.go.await;
        Some(armed.replaced)
    }

    /// Returns whether the connection that owns `attachment_id` has sent its peer part of a frame
    /// and not the rest, for this host's own tests.
    ///
    /// That is where a delivery waits when its peer has stopped reading part way through a frame,
    /// and it is the state a replacement must not cut: the frame is finished before anything else is
    /// written, or the connection ends.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn part_way_through_a_frame(&self, attachment_id: AttachmentId) -> bool {
        let writer = self
            .admitted
            .lock()
            .expect("the connection registry is not poisoned")
            .values()
            .find(|registration| {
                registration
                    .attachments
                    .lock()
                    .expect("the attachment list is not poisoned")
                    .contains(&attachment_id)
            })
            .map(|registration| Arc::clone(&registration.writer));
        writer.is_some_and(|writer| {
            let writer = writer
                .lock()
                .expect("the connection writer is not poisoned");
            writer.is_mid_frame() && writer.has_sent_any()
        })
    }

    /// Holds the attachment list of the connection that owns an attachment, until the returned
    /// value is dropped, for this host's own tests.
    ///
    /// Returns `None` when no admitted connection owns the attachment. The list is held when this
    /// returns, and `ListHold::waits` says how many checks of it have found it held since.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn hold_attachment_list(&self, attachment_id: AttachmentId) -> Option<ListHold> {
        let (list, waits) = self
            .admitted
            .lock()
            .expect("the connection registry is not poisoned")
            .values()
            .find(|registration| {
                registration
                    .attachments
                    .lock()
                    .expect("the attachment list is not poisoned")
                    .contains(&attachment_id)
            })
            .map(|registration| {
                (
                    Arc::clone(&registration.attachments),
                    Arc::clone(&registration.list_waits),
                )
            })?;
        let (held_tx, held_rx) = std::sync::mpsc::channel();
        let (release, released) = std::sync::mpsc::channel::<()>();
        let thread = std::thread::spawn(move || {
            let _held = list.lock().expect("the attachment list is not poisoned");
            let _ = held_tx.send(());
            let _ = released.recv();
        });
        held_rx.recv().expect("the thread took the attachment list");
        Some(ListHold {
            release: Some(release),
            thread: Some(thread),
            waits,
        })
    }

    /// Returns the generation this worker currently accepts.
    #[must_use]
    pub fn accepted_generation(&self) -> Option<ControllerGeneration> {
        self.authority
            .lock()
            .expect("the authority lock is not poisoned")
            .accepted_generation
    }

    /// Returns the authority revision this worker has acknowledged.
    ///
    /// Revocation is reported as pending for a worker until the revision it names has been
    /// acknowledged here or the worker is confirmed ended. The remote dispatch lease that consumes
    /// this arrives with the transport; this is the worker half of that interface.
    #[must_use]
    pub fn acknowledged_revision(&self) -> Option<kr_protocol::ids::AuthorityRevision> {
        self.runtime.input().lock().revision()
    }

    /// Serves the endpoint until the session has closed.
    ///
    /// # Errors
    ///
    /// Returns an error when accepting fails for a reason other than a peer going away.
    pub async fn serve(self: Arc<Self>, listener: Listener) -> Result<()> {
        // Everything this starts is kept in one set, which ends its tasks when this call is
        // dropped. Each of them holds a clone of the service, and a task that nothing ends would
        // keep the session and its files for as long as the program runs.
        let mut tasks = tokio::task::JoinSet::new();
        // The host's own cadence, started before the first connection is accepted. Retention and
        // the clocks are the host's business rather than a caller's, and a session that is never
        // asked anything still has records to collect and a clock that can move.
        let maintenance = Arc::clone(&self);
        tasks.spawn(async move { maintenance.maintain().await });
        // The copies a recovery is read out of have a deadline of their own, shorter than that
        // cadence, and a client that stops paging makes no call to notice it in. This waits for
        // the next one rather than looking on a cadence, so the memory goes back when the copy
        // ends and not at some later pass.
        let reclaiming = Arc::clone(&self);
        tasks.spawn(async move { reclaiming.reclaim_recoveries().await });
        // The transitions of a package's revocation state, the agent turns that ended and the
        // commands that failed go to the session's journal, which is where the attention source
        // reads them from.
        let session_notices = self.runtime.session().notices();
        tasks.spawn(Self::record_notices(
            Arc::downgrade(&self),
            Arc::clone(&self.broker),
            session_notices,
        ));
        // The leases of callers whose authority ran out while they typed are released from here,
        // under the dispatch barrier, and not by the keystroke that found the authority gone.
        if let Some(expired) = self
            .expired_receiver
            .lock()
            .expect("the expiry channel is not poisoned")
            .take()
        {
            tasks.spawn(Arc::clone(&self).release_expired_grants(expired));
        }
        // What the clean-ups of connections whose peers went owe, each kind by its own task, so a
        // hold of the session never delays an unbind and a hold of the authority lock never delays
        // a rejection. Both end with this call.
        tasks.spawn(Arc::clone(&self).settle_what_is_owed_to_the_session());
        tasks.spawn(Arc::clone(&self).settle_what_is_owed_to_the_authority());
        // The same for a lease whose batch the writer dropped at its authority's deadline.
        if let Some(dropped) = self.runtime.take_epoch_expiry() {
            tasks.spawn(Arc::clone(&self).end_leases_of_dropped_batches(dropped));
        }
        // The components of this session's bindings are registered with the plugin runtime from
        // here. Nothing is asked of anybody until a binding wants one.
        if let Some(request) = self.plugin_runtime.clone() {
            tasks.spawn(crate::plugin_runtime::link(
                request,
                Arc::downgrade(&self.broker),
            ));
        }
        loop {
            let (connection, peer) = match listener.accept().await {
                Ok(accepted) => accepted,
                Err(error) => {
                    // A listener that failed ends this call and not the host's own work, as it
                    // always has: the tasks go on, and only dropping this call ends them.
                    tasks.detach_all();
                    return Err(error.into());
                }
            };
            // The connections that have ended are let go of before another is counted.
            while tasks.try_join_next().is_some() {}
            // One session serves a bounded number of connections at once. Without a bound a caller
            // that opened connections and never spoke would take this worker's memory a frame
            // buffer at a time.
            let held = Arc::clone(&self.connections);
            if held.load(std::sync::atomic::Ordering::Acquire) >= MAX_CONNECTIONS {
                drop(connection);
                continue;
            }
            held.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
            let service = Arc::clone(&self);
            tasks.spawn(async move {
                let _ = service.run_connection(connection, peer).await;
                held.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
            });
        }
    }

    /// Does what clean-ups owe to the session, one pass after another.
    ///
    /// A pass takes everything that is owed and waits for the session on one thread of the blocking
    /// pool; what is owed meanwhile is the next pass's. A connection never waits for it.
    async fn settle_what_is_owed_to_the_session(self: Arc<Self>) {
        loop {
            let owed = self.clean_up_owed.session.next().await;
            let service = Arc::clone(&self);
            let _ = tokio::task::spawn_blocking(move || service.settle_session_work(owed)).await;
        }
    }

    /// Does what clean-ups owe to the authority record and the attention fence, one pass after
    /// another, on one thread of the blocking pool at a time.
    async fn settle_what_is_owed_to_the_authority(self: Arc<Self>) {
        loop {
            let owed = self.clean_up_owed.authority.next().await;
            let service = Arc::clone(&self);
            let _ = tokio::task::spawn_blocking(move || {
                for connection_id in owed {
                    service.unbind(connection_id);
                    #[cfg(feature = "testing")]
                    service.owed_done[2].fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                }
            })
            .await;
        }
    }

    /// Does the work on the session that clean-ups owed, waiting for the session for each entry.
    fn settle_session_work(&self, owed: Vec<SessionWork>) {
        for work in owed {
            let mut session = self.runtime.session();
            match work {
                SessionWork::Reject {
                    actor_id,
                    action_id,
                    accepted_at,
                } => {
                    Self::reject_abandoned(&mut session, actor_id, action_id, accepted_at);
                    #[cfg(feature = "testing")]
                    self.owed_done[0].fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                }
                SessionWork::Detach(attachment_id, ticket) => {
                    #[cfg(feature = "testing")]
                    self.owed_done[1].fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let _ = session.detach(attachment_id, None);
                    // The fence this detach moved, and any terminator it produced, reach the
                    // writer here.
                    self.runtime.flush_input();
                    // The session is let go before the detach's ticket ends, so that nothing is
                    // taken under the session for it.
                    drop(session);
                    drop(ticket);
                }
            }
        }
    }

    /// Releases the input lease of each attachment whose caller's authority ran out.
    ///
    /// A keystroke finds the authority gone and is refused at once; the release is left to this
    /// task, which takes the dispatch barrier first. A mutation that validated the lease before
    /// its marker therefore finishes under the lease it validated, and a keystroke never moves it.
    /// The wait for the barrier and the session is made on a thread for blocking work.
    async fn release_expired_grants(
        self: Arc<Self>,
        mut expired: tokio::sync::mpsc::UnboundedReceiver<(AttachmentId, u64)>,
    ) {
        while let Some(first) = expired.recv().await {
            // Every lease that ran out while this task was waiting is released in one pass, once
            // however many keystrokes found it gone.
            let mut ended = std::collections::BTreeSet::from([first]);
            while let Ok(more) = expired.try_recv() {
                ended.insert(more);
            }
            let service = Arc::clone(&self);
            let _ = tokio::task::spawn_blocking(move || {
                let _barrier = service
                    .take_boundary()
                    .expect("the dispatch barrier is not poisoned");
                for (attachment_id, epoch) in ended {
                    service.runtime.session().fence_granted_input(
                        GrantedInput::Lease {
                            attachment_id,
                            epoch,
                        },
                        None,
                    );
                }
                service.runtime.flush_input();
            })
            .await;
        }
    }

    /// Ends the lease of each epoch whose batch the terminal's writer dropped at its authority's
    /// deadline, under the dispatch barrier, on a thread for blocking work: the writer never
    /// waits for the session.
    async fn end_leases_of_dropped_batches(
        self: Arc<Self>,
        mut dropped: tokio::sync::mpsc::UnboundedReceiver<u64>,
    ) {
        while let Some(first) = dropped.recv().await {
            let mut epochs = std::collections::BTreeSet::from([first]);
            while let Ok(more) = dropped.try_recv() {
                epochs.insert(more);
            }
            let service = Arc::clone(&self);
            let _ = tokio::task::spawn_blocking(move || {
                let _barrier = service
                    .take_boundary()
                    .expect("the dispatch barrier is not poisoned");
                for epoch in epochs {
                    service
                        .runtime
                        .session()
                        .end_lease_whose_batch_expired(epoch);
                }
                service.runtime.flush_input();
            })
            .await;
        }
    }

    /// Gives back the memory of every recovery copy that has reached its deadline.
    ///
    /// It waits for the earliest deadline this host is holding, and for a copy being kept, so a
    /// copy taken a moment after this went to sleep is still reclaimed at its own deadline rather
    /// than at the next one after it.
    async fn reclaim_recoveries(self: Arc<Self>) {
        loop {
            self.recoveries.until_a_deadline(self.clock.now()).await;
            self.recoveries.expire(self.clock.now());
        }
    }

    /// Runs the host's own maintenance until the session closes.
    ///
    /// Two things happen on every tick, in this order. The clocks are looked at, because what they
    /// say decides the second thing: a wake, a reboot or a step of the wall clock revalidates the
    /// freshness resources this host issued, and a clock that cannot be proved stops collection
    /// outright. Then the records past the retention period are collected, on the schedule the
    /// journal itself keeps rather than on this one. A host that found the host over its output cap
    /// while another host held the lock on it looks at the cap again sooner than the next tick.
    async fn maintain(self: Arc<Self>) {
        // The first pass happens at once, so a host that has just come up collects, looks at its
        // clocks before it waits a minute to do either.
        loop {
            // The pass commits to the journal under the dispatch barrier and the session, on a
            // thread the executor can do without.
            let pass = self.maintain_pass();
            if pass.closed {
                break;
            }
            let next = self.on_the_beat(HOST_MAINTENANCE);
            if self
                .look_again_at_the_host_cap(pass.awaits_the_host_cap_lock, next)
                .await
            {
                break;
            }
            tokio::time::sleep_until(next).await;
        }
    }

    /// Looks again at the host's output cap, for a host that found the host over it while another
    /// held the lock on it and so gave up nothing for it. It looks after a few seconds, and again
    /// until it gets the lock or the cap is met, and no later than `next_pass`; it never waits for
    /// the lock, so the session's own work waits on no other host. A host that was not kept from
    /// the cap by the lock keeps to its beat. Returns whether the session has closed.
    async fn look_again_at_the_host_cap(
        &self,
        mut awaits_the_lock: bool,
        next_pass: tokio::time::Instant,
    ) -> bool {
        while let Some(retry) = host_cap_retry_at(
            awaits_the_lock,
            tokio::time::Instant::now(),
            next_pass,
            host_cap_retry_delay,
        ) {
            tokio::time::sleep_until(retry).await;
            let again = off_the_executor(|| self.retry_output_once());
            if again.closed {
                return true;
            }
            awaits_the_lock = again.awaits_the_host_cap_lock;
        }
        false
    }

    /// Returns when something that is due in `wait` from now is waited for: on the session's beat
    /// where it is a whole beat or more, so that the idle clocks of this host wake it together.
    fn on_the_beat(&self, wait: std::time::Duration) -> tokio::time::Instant {
        let now = tokio::time::Instant::now();
        tokio::time::Instant::from_std(
            self.activity
                .on_the_beat((now + wait).into_std(), now.into_std()),
        )
    }

    /// One pass of the host's maintenance, made on a thread the executor can do without.
    fn maintain_pass(&self) -> MaintenancePass {
        #[cfg(feature = "testing")]
        self.maintenance_passes_begun
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let pass = off_the_executor(|| self.maintain_once());
        #[cfg(feature = "testing")]
        self.maintenance_passes
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        pass
    }

    /// Applies the byte caps of output retention again, for a host that found the host over its
    /// output cap and did not get the lock on it. It takes the session's lock for the pass and
    /// waits for nothing else. It removes nothing by age: no look at the clocks comes before it,
    /// and the time service may have lost its qualification since the pass that did.
    fn retry_output_once(&self) -> MaintenancePass {
        #[cfg(feature = "testing")]
        self.host_cap_looks
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let (closed, awaits_the_host_cap_lock, times, output) = {
            let mut session = self.runtime.session();
            session.collect_output_for_the_caps();
            (
                session.state() == kr_protocol::session::SessionState::Closed,
                session.output_awaits_the_host_cap_lock(),
                session.output_time_index(),
                session.output_pass_report(),
            )
        };
        if let Some(times) = times {
            let _ = times.flush();
        }
        self.say_output_reason(&output);
        MaintenancePass {
            closed,
            awaits_the_host_cap_lock,
        }
    }

    /// One pass of the host's maintenance.
    fn maintain_once(&self) -> MaintenancePass {
        #[cfg(feature = "testing")]
        let _gate = self
            .maintenance_gate
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (closed, awaits_the_host_cap_lock, times, output) = {
            // Maintenance passes through the same serial boundary a mutation does. Section 9
            // puts the revalidation a discontinuity owes *before* the host serves a mutation,
            // and this barrier is what "before" means here: a mutation either sees the
            // revalidation completed or waits for it.
            let barrier = self
                .take_boundary()
                .expect("the dispatch barrier is not poisoned");
            self.revalidate_time(&barrier);
            // A revocation this worker was told about while it was dispatching something. The
            // announcement was refused rather than queued, and this is what makes the fence
            // happen anyway: the daemon's next announcement finds it done.
            self.fence_what_is_owed(&barrier);
            // A withdrawal that a restriction owes and whose statement's task was dropped with its
            // connection: the hold is the one a withdrawal may run in, as a presentation's is.
            let owed = self
                .withdrawals_owed
                .load(std::sync::atomic::Ordering::SeqCst);
            if self
                .withdrawals_done
                .load(std::sync::atomic::Ordering::SeqCst)
                < owed
            {
                self.withdraw_local_connections();
                self.withdrawals_done
                    .fetch_max(owed, std::sync::atomic::Ordering::SeqCst);
            }
            // One look at the session, and the lock released before anything else asks for
            // it. Collection records its own failure, so nothing here needs the lock a second
            // time to say that it failed.
            {
                let mut session = self.runtime.session();
                // A store that has started answering again is a store this host may call
                // durable, and the interval it could not is written down before it says so.
                // The broker's half follows, once this lock and the barrier are released.
                session.recover_journal();
                session.collect_expired();
                // Output retention is separate from receipt retention and runs on the same
                // tick: section 20 budgets the two stores apart, so history pressure never
                // reaches a dispatch barrier or a de-duplication record.
                session.collect_output();
                (
                    session.state() == kr_protocol::session::SessionState::Closed,
                    session.output_awaits_the_host_cap_lock(),
                    session.output_time_index(),
                    session.output_pass_report(),
                )
            }
        };
        // The times the output was produced at are written here, with neither the session's lock
        // nor the dispatch barrier held: the write is a call to the disk, and the read loop that
        // takes the output in waits for the lock. A write that fails is kept for the next pass.
        if let Some(times) = times {
            let _ = times.flush();
        }
        // The broker's half of the same recovery, off the session's lock and the dispatch
        // barrier. It writes its gap while native work goes on, and nothing that serves the
        // terminal or a mutation waits on that write.
        self.recover_broker();
        // Questions whose time ran out, whose source went or whose agent binding moved on end
        // here even when nobody is reading them, so the feed the daemon's attention store reads
        // and every client that follows it hear of it on this tick rather than at the next read.
        let _ = self.questions.sweep(self.question_clock());
        // A session that ended some other way than a close request, as its shell exiting does,
        // ends its quiet items too.
        if closed {
            let _ = self.questions.end_items(self.question_clock());
        }
        self.say_output_reason(&output);
        MaintenancePass {
            closed,
            awaits_the_host_cap_lock,
        }
    }

    /// Hands this worker's standard error the reason a pass of output retention left output it was
    /// asked to remove, once while the reason stands.
    ///
    /// This is called with neither the session's lock nor the dispatch barrier held, and it waits
    /// for nothing: the line is handed to the thread that writes this worker's diagnostics, so a
    /// standard error that has stopped draining holds that thread and no pass and no session call.
    /// The worker's program waits for that thread only for a short fixed time when it ends. The
    /// module `diagnostics` says where the reason is found, and what becomes of a write that
    /// fails.
    fn say_output_reason(&self, report: &crate::session::OutputPassReport) {
        self.output_reasons.say(
            report.reason.as_deref(),
            report.age_applied,
            crate::diagnostics::standard_error,
        );
    }

    /// Runs one pass of the host's maintenance now, for this host's own tests.
    ///
    /// Maintenance does this on its own cadence, once a minute. This runs the same pass through the
    /// same barrier, the same locks, the same order and the same hand-off from the executor, on
    /// the caller's task. It is compiled away in every shipped build.
    #[cfg(feature = "testing")]
    pub fn maintain_now(&self) {
        self.maintain_pass();
    }

    /// Keeps every pass of the host's maintenance out until the guard that this returns is
    /// dropped, for this host's own tests. A pass already under way ends first, so that no pass
    /// is inside the session or the barrier while the guard is held. It is compiled away in every
    /// shipped build.
    #[cfg(feature = "testing")]
    pub fn hold_maintenance(&self) -> std::sync::MutexGuard<'_, ()> {
        self.maintenance_gate
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Sets how long the privacy call waits for a write of the session's output that is in flight,
    /// for this host's own tests. It is compiled away in every shipped build.
    #[cfg(feature = "testing")]
    pub fn set_privacy_write_wait(&self, wait: std::time::Duration) {
        *self
            .privacy_write_wait
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = wait;
    }

    /// How long the privacy call waits for a write in flight.
    fn privacy_write_wait(&self) -> std::time::Duration {
        #[cfg(feature = "testing")]
        let wait = *self
            .privacy_write_wait
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        #[cfg(not(feature = "testing"))]
        let wait = PRIVACY_WRITE_WAIT;
        wait
    }

    /// How many times this host has looked again at the host's output cap, having found the host
    /// over it while another held the lock on it, for this host's own tests. It is compiled away in
    /// every shipped build.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn host_cap_looks(&self) -> u64 {
        self.host_cap_looks
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// The reason an output retention pass left output behind that this host last wrote to its
    /// standard error, for this host's own tests. It is compiled away in every shipped build.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn output_reason_said(&self) -> Option<String> {
        self.output_reasons.said()
    }

    /// Whether a reason an output retention pass left output behind waits for its write to this
    /// host's standard error or is being written, for this host's own tests. It is compiled away
    /// in every shipped build.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn output_reason_being_written(&self) -> bool {
        self.output_reasons.being_written()
    }

    /// Runs the storage half of one maintenance pass now: the journal first, then the broker.
    ///
    /// Maintenance does this on its own cadence, once a minute. This exists so that this host's
    /// own tests can reach the end of a storage fault without waiting for that pass, through the
    /// same barrier, the same locks and the same order. It is compiled away in every shipped
    /// build.
    #[cfg(feature = "testing")]
    pub fn recover_storage_now(&self) {
        {
            let _barrier = self
                .take_boundary()
                .expect("the dispatch barrier is not poisoned");
            self.runtime.session().recover_journal();
        }
        self.recover_broker();
    }

    /// Takes the broker through its half of a recovery the journal has finished.
    ///
    /// It commits the broker's gap and owes each connection with an unresolved resource a
    /// reconciliation, then reconciles every one: an open connection from the host's own record,
    /// and one that has closed as an upstream that holds nothing. A fault the journal
    /// recovered from before the broker decided anything is still the broker's to recover from:
    /// reading the mode applies it. A store that fails again has already raised the fence where it
    /// failed, and the next pass starts again.
    ///
    /// It runs after the journal has written its own gap, and it holds neither the session's lock
    /// nor the dispatch barrier, because the broker's gap is written while native work goes on.
    /// Nothing rich is decided in between on the strength of that: until this recovery and its
    /// reconciliations finish, the broker refuses rich work itself.
    fn recover_broker(&self) {
        let now = kr_ipc::now_ms();
        let mode = self.broker.mode();
        if mode == kr_protocol::gateway::GatewayMode::Normal {
            return;
        }
        if mode == kr_protocol::gateway::GatewayMode::NativeOnlyVolatile
            && self.broker.recover(now).is_err()
        {
            return;
        }
        // Whether this pass finished the recovery or left upstreams still owed, the next pass
        // looks again; there is nothing further to do with the answer here.
        let _finished = self.broker.reconcile_owed(now);
    }

    /// Looks at the host's clocks, and revalidates what a discontinuity invalidated.
    ///
    /// Section 9: a wake, a reboot or a discontinuity revalidates the leases before the host
    /// serves an expiry-dependent read or mutation. The freshness resources this host issues are
    /// the action windows, and revalidating one means establishing that it is still live on the
    /// suspend-aware continuous clock its deadline was set on. A window that is not is retired
    /// here, so the next request presenting it finds it gone rather than being decided against a
    /// clock that moved.
    fn revalidate_time(&self, _barrier: &DispatchGuard<'_>) {
        let found = self.runtime.session().observe_time();
        if !found.any() {
            return;
        }
        self.windows.revalidate();
        // Recorded only once the windows have actually been rechecked. The flag is what refuses an
        // expiry-dependent answer in the meantime, so setting it before the work would be a claim
        // rather than a record.
        self.runtime.session().note_leases_revalidated();
    }

    async fn run_connection(
        self: Arc<Self>,
        connection: Connection,
        peer: PeerIdentity,
    ) -> Result<()> {
        let connection_id = ConnectionId::new(kr_ipc::new_uuid());
        let (reader, writer) = split(connection, StreamKind::Control);
        // Out of this loop's hands for as long as a task serves keystrokes beside a request that waits.
        let mut reader = Some(reader);
        // The lock is an ordinary one, because nothing is ever awaited while it is held: what
        // happens inside it is the authority check, one attempt that refuses to wait, and the
        // accounting for what that attempt sent. Waiting for the peer happens outside it, on the
        // readiness handle beside it, which is what lets a withdrawal take the same lock and know
        // that no write can begin after it.
        let local_writes = {
            let service = Arc::downgrade(&self);
            let asked = std::sync::atomic::AtomicBool::new(false);
            crate::local_gate::LocalWrites::new(
                Arc::clone(&self.gate),
                Arc::new(move || {
                    // Once for each connection: every frame the writer then refuses asks again.
                    if asked.swap(true, std::sync::atomic::Ordering::SeqCst) {
                        return;
                    }
                    if let Some(service) = service.upgrade() {
                        tokio::spawn(async move {
                            service.withdraw_after_the_hold(connection_id).await;
                        });
                    }
                }),
            )
        };
        let writable = Writing {
            turn: Arc::new(tokio::sync::Mutex::new(())),
            readiness: writer.writable(),
            local: Some(Arc::clone(&local_writes)),
        };
        let writer = Arc::new(Mutex::new(writer));
        let mut state =
            ConnectionState::new(connection_id, &peer, Arc::new(Mutex::new(Vec::new())));
        state.facts.local = Some(local_writes);
        state.peer_watch = Some(Arc::clone(&writer));
        // The caller's record is validated and the connection registered in one step. The
        // listener checked the peer when it accepted the connection; this is the final check, and
        // it happens where the registration is written, so nothing can be admitted in between.
        if peer.authorise(kr_ipc::paths::current_uid()).is_err() {
            return Ok(());
        }
        let registration = self.admit(connection_id, &writer, &writable);
        let withdrawn = Arc::clone(&registration.withdrawn);
        state.facts.attachments = Arc::clone(&registration.attachments);
        #[cfg(feature = "testing")]
        {
            state.facts.list_waits = Arc::clone(&registration.list_waits);
        }
        state.withdrawn = Arc::clone(&registration.withdrawn);
        // The first replacement is due a period from now, so a connection is not handed a window
        // before it has read the one in its acknowledgement. The clock is let go of when the
        // connection turns out to be one that admits no mutation, so that such a connection keeps
        // none at all.
        let mut renewal = Some(self.on_the_beat(self.window_renewal));
        // When the next keepalive is due, on a connection a process bridge made, and never on any
        // other: nothing else reads this stream for silence, so another connection keeps no
        // keepalive clock and its host is not woken for it. The hello is what says which it is,
        // so the first is set once the loop has served it.
        let mut keepalive_due: Option<tokio::time::Instant> = None;
        // The withdrawal is a latch rather than a single permit, so this loop acts on it once and
        // then stops watching it: the connection stays open to refuse the next request.
        let mut fenced = false;
        // Where the actions this connection has accepted come back from being prepared. A task
        // sends the result and the loop finishes the action, because finishing it is the part that
        // needs this connection's state; the channel has no bound of its own because what feeds it
        // is bounded by the outstanding actions the journal allows an actor.
        let (prepared_tx, mut prepared_rx) =
            tokio::sync::mpsc::unbounded_channel::<ReadyPreparation>();
        // What the client had already sent when a finished preparation was about to be dispatched,
        // read ahead of that action and acted on first, with the action held until it has been: a
        // `None` stands for a frame that could not be read, which ends the connection as it does
        // from the reader.
        let mut backlog: std::collections::VecDeque<Option<ControlFrame>> =
            std::collections::VecDeque::new();
        let mut held: Option<Box<ReadyPreparation>> = None;
        loop {
            if keepalive_due.is_none() && state.owes_keepalive() {
                keepalive_due = Some(tokio::time::Instant::now() + self.keepalive);
            }
            if renewal.is_some() && !state.facts.admits_mutations() {
                renewal = None;
            }
            let next: Next = if let Some(queued) = backlog.pop_front() {
                match queued {
                    Some(message) => Next::Frame(message),
                    None => break,
                }
            } else if let Some(ready) = held.take() {
                Next::Held(ready)
            } else if let Some(ready) = self.prepared_before_reading(&mut prepared_rx) {
                Next::Prepared(Box::new(ready))
            } else {
                tokio::select! {
                    message = reader
                        .as_mut()
                        .expect("the connection's reader is in the loop's hands")
                        .read_message::<ControlFrame>() => match message {
                        Ok(message) => Next::Frame(message),
                        Err(_) => break,
                    },
                    // An accepted action whose effect is prepared. It is finished here, with this
                    // connection's state, on the same path every other reply takes.
                    Some(ready) = prepared_rx.recv() => Next::Prepared(Box::new(ready)),
                    // The authority this connection was admitted under has been withdrawn. Whatever
                    // it had already subscribed to stops here: refusing its *next* request would
                    // leave a delivery task streaming this session's output down a connection that
                    // no longer holds authority. The connection itself stays open, so the caller is
                    // told why its next request is refused rather than finding a socket that
                    // closed.
                    () = withdrawn.wait(), if !fenced => {
                        fenced = true;
                        // The delivery task and the attachments went with the withdrawal itself.
                        // What is left is this connection's own handle on the task it started.
                        state.delivery = None;
                        // The daemon's attention link has no caller to tell why. A withdrawn one is
                        // closed instead, so the daemon opens the next at once rather than waiting
                        // out a request this connection will never answer.
                        if state.facts.controller
                            && matches!(
                                state.facts.controller_role,
                                ControllerConnectionRole::Attention
                                    | ControllerConnectionRole::ProxyInput
                            )
                        {
                            break;
                        }
                        continue;
                    }
                    // The window is replaced on the live authorised connection, at half its
                    // validity, so an attachment that stays open for hours never has to renew
                    // before a mutation. A connection whose registration has been withdrawn is no
                    // longer that: a replacement window for it would be a freshness resource issued
                    // to authority that has gone, so the renewal stops with the registration.
                    () = async {
                        match renewal {
                            Some(due) => tokio::time::sleep_until(due).await,
                            None => std::future::pending().await,
                        }
                    }, if state.facts.negotiated => {
                        renewal = Some(self.on_the_beat(self.window_renewal));
                        if self.check_authority(&state.facts).is_err() {
                            continue;
                        }
                        let Ok(window) = self.issue_window(connection_id) else {
                            break;
                        };
                        let renewed = ControlFrame::Event(ControlEvent::ActionWindowRenewed(window));
                        // A window is this host's own offer and carries nothing of the session, so
                        // it is written or it is not; what it must not do is wait for a peer that
                        // has stopped reading while this connection still holds anything.
                        if !write_frame(&writable, &writer, &renewed, &withdrawn, !fenced).await {
                            break;
                        }
                        continue;
                    }
                    () = async {
                        match keepalive_due {
                            Some(due) => tokio::time::sleep_until(due).await,
                            None => std::future::pending().await,
                        }
                    } => {
                        // The next pass of the loop sets the next one.
                        keepalive_due = None;
                        let beat = ControlFrame::Event(ControlEvent::Keepalive);
                        if !write_frame(&writable, &writer, &beat, &withdrawn, !fenced).await {
                            break;
                        }
                        continue;
                    }
                }
            };
            // Whether this connection still held its registration when the answer was *produced*
            // is what decides how the answer may be written. One produced while it held it carries
            // what that authority gave it, and a withdrawal that lands before it reaches the peer
            // must stop it. One produced afterwards is a refusal, and the caller is owed that
            // refusal rather than a socket that closed.
            let protected = !withdrawn.is_set();
            // Mark before dispatch. The handler can wait for the session or
            // the broker, and a second task can hold the writer afterwards.
            let mut privacy = match &next {
                Next::Frame(ControlFrame::Request(request)) if !state.facts.controller => {
                    ReadPrivacy::for_method(&self, request.method.method())
                }
                _ => None,
            };
            // The request this iteration answers, when it is one that was recorded as waiting
            // (a request or a mutation, and a prepared action's second pass). Only the end of
            // such a request counts it off; a response to a frame that carries no recorded
            // request, a refusal of a frame only the daemon sends, takes nothing off any.
            let recorded = match &next {
                Next::Frame(ControlFrame::Request(request)) => Some(request.request_id),
                Next::Frame(ControlFrame::Mutation(mutation)) => Some(mutation.request_id),
                Next::Prepared(ready) | Next::Held(ready) => {
                    Some(ready.pending.mutation.request_id)
                }
                Next::Frame(_) => None,
            };
            state.answering_held = false;
            // Set when a task that served keystrokes beside this request could not write an answer
            // whole, after which nothing more can be written to the peer.
            let mut stream_broken = false;
            let reply = match next {
                Next::Frame(message) => {
                    // A request that waits, and that no key has to wait behind, is run with a task
                    // reading the connection ahead for keys. Frames it is handed are the ones this
                    // loop had read already; the reader is only its own to give when no
                    // preparation is waiting for those.
                    let overtaking = (overtake::kind_of(&message)
                        == kr_protocol::ordering::Kind::Independent
                        && overtake::takes_keys_beside_a_request(&state.facts)
                        && (held.is_none() || !backlog.is_empty()))
                    .then(|| {
                        overtake::Overtaking::open(
                            Arc::clone(&self),
                            state.facts.clone(),
                            overtake::Link {
                                writable: writable.clone(),
                                writer: Arc::clone(&writer),
                                withdrawn: Arc::clone(&withdrawn),
                            },
                            overtake::Reading {
                                reader: reader
                                    .take()
                                    .expect("the connection's reader is in the loop's hands"),
                                pending: std::mem::take(&mut backlog),
                                socket: held.is_none(),
                            },
                        )
                    });
                    let reply = self.handle(&mut state, &peer, message).await;
                    if let Some(overtaking) = overtaking {
                        // A task that panicked took the reader with it, and the connection ends
                        // through the clean-up below.
                        let Ok(closed) = overtaking.close().await else {
                            break;
                        };
                        reader = Some(closed.reader);
                        backlog = closed.deferred;
                        stream_broken = closed.broken;
                    }
                    reply
                }
                Next::Prepared(ready) => {
                    // Asked of the operating system and not of the runtime, which learns that a
                    // peer closed only when it next turns its reactor, and whichever of the
                    // reader and the finished preparation the loop picks: an action whose client
                    // has gone is rejected, as one whose connection ended while it was prepared
                    // is, and is not dispatched to an effect nobody is waiting for. The reader,
                    // not this, ends the connection: it finds the end of the stream, and acts on
                    // whatever the runtime still holds of what the client sent, first.
                    //
                    // The system reports the end only behind the bytes the client sent before it,
                    // so a client that sent a frame and then went is not gone until that frame has
                    // been read. Whatever is waiting is read first, and acted on. On Unix, a
                    // cancellation the client sent before it went decides the action, and so does
                    // its end. On Windows, the bytes the runtime already holds are not counted but
                    // are read first, so the action can be decided before a frame the client sent
                    // is read: see `PeerState`. Only what had been sent when the system was asked
                    // is read, so a client that goes on sending cannot keep the action from being
                    // decided.
                    let found = writer
                        .lock()
                        .expect("the connection writer is not poisoned")
                        .peer_state();
                    match found {
                        PeerState::Gone => {
                            self.abandon_prepared(*ready);
                            continue;
                        }
                        PeerState::Unread(queued) => {
                            read_ahead(
                                reader
                                    .as_mut()
                                    .expect("the connection's reader is in the loop's hands"),
                                queued,
                                &mut backlog,
                            )
                            .await;
                            held = Some(ready);
                            continue;
                        }
                        PeerState::Quiet => {
                            state.answering_held = ready.pending.caller.gate_restrictions.is_some();
                            self.dispatch_prepared(&mut state, *ready).await
                        }
                    }
                }
                // The action held for what its client had sent, which has been acted on. The
                // client may have gone since, and then the action is not dispatched; anything it
                // has sent since is after this choice, as it would be for an action dispatched at
                // once.
                Next::Held(ready) => {
                    let gone = writer
                        .lock()
                        .expect("the connection writer is not poisoned")
                        .peer_state()
                        == PeerState::Gone;
                    if gone {
                        self.abandon_prepared(*ready);
                        continue;
                    }
                    state.answering_held = ready.pending.caller.gate_restrictions.is_some();
                    self.dispatch_prepared(&mut state, *ready).await
                }
            };
            // A request that waited for the boundary found its peer gone. Nothing was done for it,
            // and nothing behind it is served: not a frame already read ahead of it, nor one an
            // overtaking reader held back. A key the peer sent behind a dropped mutation never
            // reaches the input domain. The clean-up below ends what the connection holds.
            if state.ended {
                break;
            }
            let answered_held = state.answering_held;
            // An accepted action to be prepared is prepared on a task of its own, for the reason a
            // launch and an upstream operation are answered on one: this socket carries the same
            // client's next keystroke, its interrupt and its keepalive, and none of them waits
            // behind a call to another process.
            if let Some(pending) = state.pending_preparation.take() {
                let service = Arc::clone(&self);
                let ready = prepared_tx.clone();
                tokio::spawn(async move {
                    let preparation = service.prepare(&pending).await;
                    let ready_preparation = ReadyPreparation {
                        pending,
                        preparation,
                    };
                    // The loop is gone when the send fails, and nothing will finish the action.
                    if let Err(unsent) = ready.send(ready_preparation) {
                        service.abandon_prepared(unsent.0);
                    }
                });
            }
            // A page the control daemon asked for is read, and held while there is nothing to
            // answer with, on its own task too: the same connection carries the text requests the
            // daemon serves its readers from meanwhile. A newer request replaces a held one: the
            // one it replaces stops waiting and writes nothing, and one already writing its page
            // finishes it, because a frame cut part way would end the connection. The daemon tells
            // the two answers apart by their request identifiers.
            if let Some(pending) = state.pending_page.take() {
                {
                    // The replacement is signalled under the writer, where the answer it replaces
                    // decides whether to write its first byte: so that answer either sees the
                    // replacement and writes nothing, or has already begun and finishes.
                    let _boundary = writer
                        .lock()
                        .expect("the connection writer is not poisoned");
                    drop(state.page_cancel.take());
                }
                let (cancel, mut cancelled) = tokio::sync::oneshot::channel();
                let service = Arc::clone(&self);
                let sender = Arc::clone(&writer);
                let answering_writable = writable.clone();
                let answering_withdrawn = Arc::clone(&withdrawn);
                state.page_cancel = Some(cancel);
                state.page_task = Some(tokio::spawn(async move {
                    if let Some(answer) = service.finish_page(pending, &mut cancelled).await {
                        write_frame_unless(
                            &answering_writable,
                            &sender,
                            &answer,
                            &answering_withdrawn,
                            true,
                            Some(&mut cancelled),
                        )
                        .await;
                    }
                }));
            }
            // The same for the facts the control daemon asked for on its descriptions connection:
            // read and held on a task of its own, and a newer request replaces a held one.
            if let Some(pending) = state.pending_facts.take() {
                {
                    let _boundary = writer
                        .lock()
                        .expect("the connection writer is not poisoned");
                    drop(state.page_cancel.take());
                }
                let (cancel, mut cancelled) = tokio::sync::oneshot::channel();
                let service = Arc::clone(&self);
                let sender = Arc::clone(&writer);
                let answering_writable = writable.clone();
                let answering_withdrawn = Arc::clone(&withdrawn);
                state.page_cancel = Some(cancel);
                state.page_task = Some(tokio::spawn(async move {
                    if let Some(answer) = service.finish_facts(pending, &mut cancelled).await {
                        write_frame_unless(
                            &answering_writable,
                            &sender,
                            &answer,
                            &answering_withdrawn,
                            true,
                            Some(&mut cancelled),
                        )
                        .await;
                    }
                }));
            }
            // A launch the reader is still deciding is answered on its own task, so this loop goes
            // on serving the same client: its next keystroke, its interrupt and its detach do not
            // wait behind a transaction the reader has not finished.
            if let Some(pending) = state.pending_launch.take() {
                let service = Arc::clone(&self);
                let sender = Arc::clone(&writer);
                let answering_writable = writable.clone();
                let answering_withdrawn = Arc::clone(&withdrawn);
                tokio::spawn(async move {
                    let (request_id, held) = (pending.request_id, pending.held);
                    let answer = service.finish_launch(pending).await;
                    let sent = write_frame(
                        &answering_writable,
                        &sender,
                        &answer,
                        &answering_withdrawn,
                        true,
                    )
                    .await;
                    if let Some(local) = answering_writable.local.as_ref() {
                        local.answered(request_id, held);
                    }
                    sent
                });
            }
            // A lane that has just been bound is written by a task of its own, which drains the
            // lane's ordered queue: nothing else writes a frame on a lane. A lane owes no
            // keepalive, because a controller's hello cannot carry the origin that makes a
            // connection owe one.
            if let Some(queue) = state.pending_lane.take() {
                tokio::spawn(Arc::clone(&self).write_lane(
                    queue,
                    writable.clone(),
                    Arc::clone(&writer),
                    Arc::clone(&withdrawn),
                    connection_id,
                ));
            }
            // An admitted operation the upstream has not answered is answered on its own task for
            // the same reason: the transport work is the upstream's, and this loop owes the same
            // client its input, its interrupt and its keepalive while that work is happening.
            if let Some(pending) = state.pending_upstream.take() {
                let service = Arc::clone(&self);
                let sender = Arc::clone(&writer);
                let answering_writable = writable.clone();
                let answering_withdrawn = Arc::clone(&withdrawn);
                tokio::spawn(async move {
                    let (request_id, held) = (pending.request_id, pending.held);
                    let answer = service.finish_upstream(pending).await;
                    let sent = write_frame(
                        &answering_writable,
                        &sender,
                        &answer,
                        &answering_withdrawn,
                        true,
                    )
                    .await;
                    if let Some(local) = answering_writable.local.as_ref() {
                        local.answered(request_id, held);
                    }
                    sent
                });
            }
            // A paste the terminal's writer has not answered is answered on its own task, for the
            // same reason: the keystrokes of the same client travel on this socket.
            if let Some(pending) = state.pending_paste.take() {
                let service = Arc::clone(&self);
                let sender = Arc::clone(&writer);
                let answering_writable = writable.clone();
                let answering_withdrawn = Arc::clone(&withdrawn);
                tokio::spawn(async move {
                    let (request_id, held) = (pending.request_id, pending.held);
                    let answer = service.finish_paste(pending).await;
                    let sent = write_frame(
                        &answering_writable,
                        &sender,
                        &answer,
                        &answering_withdrawn,
                        true,
                    )
                    .await;
                    if let Some(local) = answering_writable.local.as_ref() {
                        local.answered(request_id, held);
                    }
                    sent
                });
            }
            let reply = reply.map(|reply| self.without_an_address_under_privacy(&state, reply));
            if let Some(reply) = reply {
                // A close that was admitted happens, whether or not its acceptance can be written.
                // What the two bounds here separate is the write and the delivery: the write gets
                // its own bound, because a peer that has stopped reading must not hold a session
                // closing for as long as it stays away; the wait for a *proxy* to pass the
                // acceptance on starts after the write succeeded, so it cannot run out while the
                // acceptance is still on its way.
                #[cfg(feature = "testing")]
                if !state.facts.controller && matches!(reply, ControlFrame::Response(_)) {
                    self.read_reply_stall.stand();
                }
                let closing = state.close_gate.take();
                // A write this bound abandons part way through leaves the connection carrying
                // nothing more, which `false` is read as below. The close still happens: it was
                // admitted.
                let written = !stream_broken
                    && tokio::time::timeout(
                        crate::runtime::ACCEPTANCE_WRITE_TIMEOUT,
                        write_frame_held(
                            &writable,
                            &writer,
                            &reply,
                            &withdrawn,
                            protected,
                            None,
                            privacy.as_mut(),
                        ),
                    )
                    .await
                    .unwrap_or_default();
                if state.semantic_snapshots.pending.is_some() {
                    let delivered = written
                        && !privacy.is_some_and(|read| read.withheld)
                        && matches!(
                            &reply,
                            ControlFrame::Response(Response {
                                outcome: Outcome::Ok(_),
                                ..
                            })
                        );
                    state.semantic_snapshots.finish_part(delivered);
                }
                // Whatever came of it, a final answer to a recorded request has been dealt with:
                // written, replaced by its refusal, or dropped with the connection. An interim
                // keepalive is not an answer.
                if let (Some(request_id), Some(local)) = (recorded, writable.local.as_ref())
                    && !matches!(reply, ControlFrame::Event(_))
                {
                    local.answered(request_id, answered_held);
                }
                if let Some((action_id, gate)) = closing {
                    if written && state.facts.client_kind == LocalClientKind::Controller {
                        // The requester is not the peer that was just written to: the daemon still
                        // has to pass the acceptance on. Termination waits for it to say so, or for
                        // the bound this owner holds from here.
                        state.pending_delivery = Some((
                            action_id,
                            gate.release_on_delivery(crate::runtime::ACCEPTANCE_DELIVERY_TIMEOUT),
                        ));
                    } else {
                        // Either the acceptance reached its own requester, or it reached nobody and
                        // never will. Both release the gate now.
                        gate.release();
                    }
                }
                if !written {
                    break;
                }
                // A controller announces itself in its hello; the worker answers with a challenge
                // it will only accept once.
                if let Some(challenge) = state.pending_challenge.take()
                    && !write_frame(&writable, &writer, &challenge, &withdrawn, protected).await
                {
                    break;
                }
                // A report on plugin admissions longer than one frame follows its first part.
                let mut report_written = true;
                for part in std::mem::take(&mut state.pending_report) {
                    if !write_frame(&writable, &writer, &part, &withdrawn, protected).await {
                        report_written = false;
                        break;
                    }
                }
                if !report_written {
                    break;
                }
                // A newly accepted attention connection states the privacy fence before anything
                // else it carries. One whose statement cannot be written whole, or cannot name the
                // journal's generation, is ended, and the next connection states the fence instead.
                if let Some(statement) = state.pending_statement.take() {
                    let deadline = tokio::time::Instant::now()
                        + crate::attention_fence::ATTENTION_BARRIER_WAIT;
                    let stated = match self.state_fence(connection_id, statement, deadline) {
                        Some(stating) => stating.await.unwrap_or(false),
                        None => false,
                    };
                    if !stated {
                        break;
                    }
                }
            }
            if stream_broken {
                break;
            }
            if state.subscribed.is_none() {
                continue;
            }
            if let Some(Subscribed {
                attachment_id,
                mut stream,
                shown,
                facts: launch,
            }) = state.subscribed.take()
            {
                // A connection has one delivery writing at a time. The one this subscription
                // replaces stops between two frames: a frame it has begun is finished, because one
                // cut part way would end the connection, and it begins no other, except the
                // keepalive that completes a closure notice it has already written and the side
                // effects still queued on its stream, which a screen drawn afresh does not carry:
                // each is written whole, or recorded as a host event when the client was never
                // sent the beginning of its stream (see `settle_effects`). The new one begins its
                // first frame only once the old one has stopped, so the peer is sent the old
                // stream's last frame whole and then the new stream.
                #[cfg(feature = "testing")]
                let watched = if state.delivery.is_some() {
                    self.wait_before_replacing_delivery().await
                } else {
                    None
                };
                let previous = state
                    .delivery
                    .take()
                    .map(|previous| previous.replace(&writer));
                #[cfg(feature = "testing")]
                if let Some(replaced) = watched {
                    let _ = replaced.send(());
                }
                let (replacement, replaced) = tokio::sync::oneshot::channel::<()>();
                // And a withdrawn connection starts none at all. The task is created holding a
                // permit it has to be given before it does anything, and the permit is only sent
                // once its abort handle is installed in a registration that still stands. The two
                // are therefore one step: nothing can start delivering between the check and the
                // moment a withdrawal could stop it.
                let (start, started) = tokio::sync::oneshot::channel::<()>();
                // The latch the connection's own writes watch. This task watches it too, because
                // aborting the task only takes effect where it yields, and a task with every chunk
                // ready to go does not yield between them.
                let mut outlet = Outlet {
                    writable: registration.writable.clone(),
                    writer: Arc::clone(&writer),
                    withdrawn: Arc::clone(&registration.withdrawn),
                    replaced,
                };
                let stream_id = state.stream_id.clone();
                let restoration = state.restoration.take();
                let runtime = Arc::clone(&self.runtime);
                #[cfg(feature = "testing")]
                let frame_stall = Arc::clone(&self.delivery_frame_stall);
                #[cfg(feature = "testing")]
                let view_builds = Arc::clone(&self.view_builds);
                #[cfg(feature = "testing")]
                let view_stall = Arc::clone(&self.delivery_view_stall);
                #[cfg(feature = "testing")]
                let owner_stall = Arc::clone(&self.delivery_owner_stall);
                #[cfg(feature = "testing")]
                let event_stall = Arc::clone(&self.delivery_event_stall);
                // The task reads the launch surface from the input domain, which it holds by this
                // `Arc` for as long as it runs, and asks this connection's own list of attachments
                // who the holder is. The path of an event never takes the session; the end of the
                // task does, to settle the connection's effects.
                let input = Arc::clone(self.runtime.input());
                let mut views = input.views();
                let connection = state.facts.clone();
                let task = tokio::spawn(async move {
                    // Nothing before this line touches the connection. A permit that never arrives
                    // means the registration was withdrawn while this task was being created.
                    if started.await.is_err() {
                        return;
                    }
                    // The delivery this one replaced finishes the frame it had begun first.
                    if let Some(previous) = previous {
                        previous.stopped().await;
                    }
                    let mut sequence = 0_u64;
                    // The screen this attachment joins on is the canonical screen as it is now,
                    // drawn from the terminal engine's own state. It is not the raw history.
                    // Replaying that would replay whatever it contained — a clipboard write, a
                    // bell, a query whose answer would arrive at the wrong moment — into a terminal
                    // that was not there when any of it happened.
                    let live_from = restoration.as_ref().map_or(0, |joined| joined.cursor);
                    // Whether the client has been sent the beginning of its stream: the restoration's
                    // bytes written whole or, for a projected join that has none, the first frame
                    // the loop below wrote. While this is false every effect owed is recorded rather
                    // than written, because an effect is never the first frame of a stream and must
                    // not follow part of a restoration's bytes. The gap notice does not count, and a
                    // restoration that stopped part way leaves this false.
                    let mut opened = false;
                    // What the stream last told of the launch surface, the number of changes of it
                    // that the last build saw, and whether a change is waiting to be built. A
                    // stream is told once at the start, so the first build is due.
                    let mut last: Option<crate::launch_surface::LaunchView> = None;
                    let mut built_epoch = 0_u64;
                    let mut view_due = true;
                    // Whether the stream is inside a screen it is installing: after the reset
                    // that begins it and before the row page that ends it. No launch event is
                    // written there, so a client reads the reset, the snapshot and the pages as
                    // one screen.
                    let mut installing = false;
                    // The effect being written when a write failed, which is owed like the rest.
                    let mut failed: Option<Arc<kr_term::sideeffect::SideEffect>> = None;
                    // Every way out of this block but the stream's own end (a detachment or the
                    // closure, which are the last things it carries) is followed by what is still
                    // owed to the terminal from the stream: see `settle_effects`.
                    'delivery: {
                        if let Some(joined) = restoration {
                            match open_delivery(&mut outlet, &stream_id, &mut sequence, joined)
                                .await
                            {
                                Some(sent) => opened = sent,
                                None => break 'delivery,
                            }
                        }
                        loop {
                            // A stream that is shown the live screen is told what the launch
                            // surface says once it has begun, and again each time that changes. It
                            // is never told before its first frame that is not a gap, nor inside a
                            // screen it is installing. A change that lands during the build moves the
                            // watch's version, so `changed()` completes again and the task builds
                            // again, whether the wake is cleared before the build or after it.
                            if shown && view_due && opened && !installing {
                                view_due = false;
                                #[cfg(feature = "testing")]
                                view_stall.stand();
                                let (seen, epoch) =
                                    crate::launch_surface::take_seen(&input, &launch, shown);
                                #[cfg(feature = "testing")]
                                owner_stall.stand();
                                let view = seen.with_owner(|id| connection.holds_attachment(id));
                                #[cfg(feature = "testing")]
                                view_builds.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                                // A build that follows exactly one change and says what was last
                                // said has nothing new. After two or more changes, a state in
                                // between may have been read but never sent as an event, so such
                                // a build sends.
                                let news = last.as_ref() != Some(&view)
                                    || epoch.saturating_sub(built_epoch) > 1;
                                if news
                                    && let Some(frame) = notification(
                                        &stream_id,
                                        sequence,
                                        &worker_surface::SESSION_LAUNCH_SURFACE,
                                        &launch.surface_changed(view.clone()),
                                    )
                                {
                                    sequence += 1;
                                    #[cfg(feature = "testing")]
                                    event_stall.stand();
                                    if !outlet.write(&frame).await {
                                        break;
                                    }
                                }
                                // `notification` returns nothing only when the name or the payload
                                // cannot be encoded. The name is a constant of the protocol and the
                                // payload is an identifier and two plain enums, so that cannot happen
                                // here, and moving these two on is the same as having sent the event.
                                last = Some(view);
                                built_epoch = epoch;
                            }
                            // Waiting for the next delivery is between two frames too, and a replaced
                            // delivery stops there rather than keeping its successor waiting.
                            let delivery = tokio::select! {
                                biased;
                                _ = &mut outlet.replaced => break,
                                // A watch that has closed is not a change, and it cannot close
                                // while this task holds `input`.
                                Ok(()) = views.changed() => {
                                    view_due = true;
                                    continue;
                                }
                                delivery = stream.recv() => match delivery {
                                    Some(delivery) => delivery,
                                    None => break,
                                },
                            };
                            let delivered = delivery.len();
                            #[cfg(feature = "testing")]
                            frame_stall.stand();
                            let written = match delivery {
                                OutputDelivery::Bytes { cursor, bytes } => {
                                    // Anything the screen already covered is dropped here rather than
                                    // sent again; a batch that straddles the boundary is trimmed to
                                    // the part that follows it.
                                    let end = cursor + bytes.len() as u64;
                                    if end <= live_from {
                                        stream.written(delivered);
                                        continue;
                                    }
                                    let skip = usize::try_from(live_from.saturating_sub(cursor))
                                        .unwrap_or(0)
                                        .min(bytes.len());
                                    send_stream(
                                        &mut outlet,
                                        &stream_id,
                                        &mut sequence,
                                        cursor + skip as u64,
                                        &bytes[skip..],
                                    )
                                    .await
                                }
                                // A side effect is not a span of the stream, so the cut above is not
                                // for it: whatever the screen this attachment joined on covers, an
                                // effect the application caused after the attachment arrived is owed
                                // to it whole.
                                OutputDelivery::Effect(owed) => {
                                    deliver_effect(
                                        &mut outlet,
                                        &stream_id,
                                        &mut sequence,
                                        owed,
                                        &mut failed,
                                    )
                                    .await
                                }
                                // A rendering is one screen at one cursor, however many frames it
                                // takes: its cursor is the state it describes rather than an offset,
                                // so the parts do not carry advancing cursors of their own.
                                OutputDelivery::Screen { cursor, bytes } => {
                                    send_screen(
                                        &mut outlet,
                                        &stream_id,
                                        &mut sequence,
                                        cursor,
                                        &bytes,
                                    )
                                    .await
                                }
                                // A projection event is state, not a span of the stream: its cursor
                                // says which screen it describes and the client applies it to the one
                                // it holds. The event names the type it is published under, so there
                                // is one place that decides that rather than one per variant.
                                OutputDelivery::Projection { event, .. } => {
                                    // A screen is installed from its reset to the row page that
                                    // says no more follow, which is decided here, before the frame
                                    // is encoded, so that a frame that is skipped cannot leave the
                                    // stream inside a screen.
                                    match event.as_ref() {
                                        ProjectionEvent::Reset(_) => installing = true,
                                        ProjectionEvent::Rows(page) if !page.more => {
                                            installing = false;
                                        }
                                        _ => {}
                                    }
                                    let frame = match event.as_ref() {
                                        ProjectionEvent::Reset(reset) => notification(
                                            &stream_id,
                                            sequence,
                                            &worker_surface::PROJECTION_RESET,
                                            reset,
                                        ),
                                        ProjectionEvent::Snapshot(header) => notification(
                                            &stream_id,
                                            sequence,
                                            &worker_surface::PROJECTION_SNAPSHOT,
                                            header,
                                        ),
                                        ProjectionEvent::Rows(page) => notification(
                                            &stream_id,
                                            sequence,
                                            &worker_surface::PROJECTION_ROWS,
                                            page,
                                        ),
                                        ProjectionEvent::Delta(delta) => notification(
                                            &stream_id,
                                            sequence,
                                            &worker_surface::PROJECTION_DELTA,
                                            delta,
                                        ),
                                    };
                                    let Some(frame) = frame else {
                                        continue;
                                    };
                                    sequence += 1;
                                    outlet.write(&frame).await
                                }
                                // An attachment event about this attachment's own input. It carries
                                // no output, so it neither advances the output stream nor waits behind
                                // one: the fence the client's keystrokes waited for is not a question
                                // about the screen.
                                // A resolution of this session's agent.
                                OutputDelivery::AgentResource { event, .. } => {
                                    let Some(notification) = notification(
                                        &stream_id,
                                        sequence,
                                        &worker_surface::SESSION_AGENT_RESOURCE,
                                        &*event,
                                    ) else {
                                        continue;
                                    };
                                    sequence += 1;
                                    outlet.write(&notification).await
                                }
                                // An announcement about one of this session's agent instances.
                                OutputDelivery::AgentInstance { event, .. } => {
                                    let Some(notification) = notification(
                                        &stream_id,
                                        sequence,
                                        &worker_surface::SESSION_AGENT_INSTANCE,
                                        &*event,
                                    ) else {
                                        continue;
                                    };
                                    sequence += 1;
                                    outlet.write(&notification).await
                                }
                                OutputDelivery::EditorBusy(event) => {
                                    let Some(notification) = notification(
                                        &stream_id,
                                        sequence,
                                        &worker_surface::EDITOR_BUSY,
                                        &*event,
                                    ) else {
                                        continue;
                                    };
                                    sequence += 1;
                                    outlet.write(&notification).await
                                }
                                OutputDelivery::Resync(marker) => {
                                    let Some(notification) = notification(
                                        &stream_id,
                                        sequence,
                                        &worker_surface::SESSION_RESYNC,
                                        &marker,
                                    ) else {
                                        continue;
                                    };
                                    sequence += 1;
                                    outlet.write(&notification).await
                                }
                                OutputDelivery::Detached => {
                                    // The attachment has ended. The client is told so it can put its
                                    // terminal back, rather than waiting for output that is not coming.
                                    if let Some(notification) = notification(
                                        &stream_id,
                                        sequence,
                                        &worker_surface::SESSION_DETACHED,
                                        &kr_protocol::attachment::SessionDetachParams {
                                            attachment_id: Nullable::some(attachment_id),
                                            line_token: Nullable::null(),
                                            after_input: None,
                                            fenced_report: false,
                                        },
                                    ) {
                                        let _ = outlet.write(&notification).await;
                                    }
                                    return;
                                }
                                OutputDelivery::Closed(notice) => {
                                    // The session has closed. How it ended is the last thing its
                                    // attachment is sent, after every byte it was owed, so the client
                                    // ends knowing why rather than finding a connection that stopped.
                                    // The notice is released once the connection has it or never
                                    // will, and that is what the worker waits for before it exits.
                                    if let Some(notification) = notification(
                                        &stream_id,
                                        sequence,
                                        &worker_surface::SESSION_CLOSED,
                                        notice.record(),
                                    ) && outlet.write(&notification).await
                                    {
                                        // A frame written is not always a frame the connection has
                                        // taken. A pipe finishes a write in the background, a process
                                        // that exits first loses it, and the pipe takes no further
                                        // frame until it has finished. So a keepalive, which every
                                        // client already ignores, follows the notice, and its being
                                        // taken is what shows the notice was. A socket takes a write
                                        // when it is made, and there this costs one small frame. It is
                                        // part of delivering the notice, so a replacement that arrives
                                        // in between does not stop it.
                                        let _ = outlet
                                            .write_even_if_replaced(&ControlFrame::Event(
                                                ControlEvent::Keepalive,
                                            ))
                                            .await;
                                    }
                                    drop(notice);
                                    return;
                                }
                            };
                            if !written {
                                break;
                            }
                            opened = true;
                            // Released only now. Until the bytes have reached the peer they are still
                            // queued for it, which is what the bound is about.
                            stream.written(delivered);
                        }
                    }
                    settle_effects(
                        &mut outlet,
                        &stream_id,
                        &mut sequence,
                        &mut stream,
                        &runtime,
                        opened,
                        failed.take(),
                    )
                    .await;
                    let _ = attachment_id;
                });
                // The registry holds the handle too, so a withdrawal can stop the delivery without
                // waiting for this loop to come back round. Installing the handle and deciding
                // whether the task may start happen under the registration's own lock, so a
                // withdrawal either finds the handle and aborts the task, or arrives first and the
                // permit is never sent. The slot is held while the registry is taken, so nothing
                // may hold the registry while it waits for a slot: the withdrawal of local
                // connections copies what it needs and lets the registry go first.
                let still_admitted = {
                    let mut held = registration
                        .delivery
                        .lock()
                        .expect("the delivery slot is not poisoned");
                    #[cfg(feature = "testing")]
                    self.delivery_slot_stall.stand();
                    let admitted = self
                        .admitted
                        .lock()
                        .expect("the connection registry is not poisoned")
                        .contains_key(&connection_id);
                    if admitted {
                        *held = Some(task.abort_handle());
                    }
                    admitted
                };
                #[cfg(feature = "testing")]
                self.delivery_end_stall.stand();
                // The permit is sent now, or, where a test holds this delivery back, kept until the
                // delivery is replaced.
                #[cfg(feature = "testing")]
                let (start, held_start) = if self
                    .hold_next_delivery
                    .swap(false, std::sync::atomic::Ordering::SeqCst)
                {
                    (None, Some(start))
                } else {
                    (Some(start), None)
                };
                #[cfg(not(feature = "testing"))]
                let start = Some(start);
                if still_admitted && start.is_none_or(|start| start.send(()).is_ok()) {
                    state.delivery = Some(Delivery {
                        task,
                        replacement,
                        #[cfg(feature = "testing")]
                        held_start,
                    });
                } else {
                    task.abort();
                }
            }
        }
        // An action that was accepted on this connection and is not finished with it: one that was
        // being prepared, and one prepared after the loop's last look. Each is rejected, because
        // nothing is left to dispatch it, and a task that finishes later finds the channel closed
        // and does the same itself.
        if let Some(pending) = state.pending_preparation.take() {
            self.abandon_pending(&pending);
        }
        if let Some(ready) = held.take() {
            self.abandon_prepared(*ready);
        }
        prepared_rx.close();
        while let Some(ready) = prepared_rx.recv().await {
            self.abandon_prepared(ready);
        }
        // A close whose acceptance was never confirmed delivered still happens. The connection is
        // gone, so nothing is going to confirm it.
        if let Some((_, gate)) = state.close_gate.take() {
            gate.release();
        }
        if let Some((_, delivery)) = state.pending_delivery.take() {
            delivery.confirm();
        }
        // A connection that goes away takes its delivery task and its attachments with it.
        // Undelivered input from them is discarded rather than replayed.
        if let Some(delivery) = state.delivery.take() {
            delivery.abort();
        }
        // And a page it was holding, which nobody is left to read.
        drop(state.page_cancel.take());
        if let Some(task) = state.page_task.take() {
            task.abort();
        }
        // The first step, before the attachment list is taken: the lanes this connection is the
        // parent of stop accepting, under the input domain's lock. The mark is removed after the
        // latch below is set.
        self.runtime.input().lock().close_parent(connection_id);
        // A lane ends with its link and detaches nothing: its own list is empty.
        if let Some(lane) = state.facts.lane.take() {
            self.runtime.input().lock().end_lane(lane);
        }
        #[cfg(feature = "testing")]
        self.connection_end_stall.stand();
        // Each attachment gets a ticket in the hold of the list that gives it up, and the ticket
        // ends when it is detached, here or by the service's own pass, so that a statement's
        // acknowledgement does not go out while a detach under the earlier statement is owed: a
        // sweep that reads the list sees the attachment, or reads the tickets after it and sees the
        // ticket.
        let attachments = state.facts.take_attachments(&self.detach_tickets);
        #[cfg(feature = "testing")]
        self.attachments_taken_stall.stand();
        self.detach_or_owe(attachments);
        // A window that outlived its connection could first-admit a request through a connection
        // that no longer exists, so the connection's windows go when it does, and so does its
        // registration.
        self.windows.retire_connection(connection_id);
        self.deregister(connection_id, state.facts.controller);
        // The last step of this path, after the latch: the mark of the parent's withdrawal is gone.
        self.runtime.input().lock().parent_withdrawn(connection_id);
        Ok(())
    }

    /// Returns the refusal a session owes while its managed integration has never qualified.
    ///
    /// A session with no managed editor is never unqualified: it claims none of this contract, and
    /// whether it started is its own launch's answer.
    fn unqualified(&self) -> Option<kr_protocol::error::ProtocolError> {
        let session = self.runtime.session();
        let driver = session.fence()?;
        if driver.phase().ever_qualified() {
            return None;
        }
        Some(kr_protocol::error::ProtocolError::new(
            kr_protocol::error::ErrorCode::ResourceUnavailable,
            "this session's root integration has not qualified yet, so this worker proves nothing \
             for it",
        ))
    }

    async fn handle(
        self: &Arc<Self>,
        state: &mut ConnectionState,
        peer: &PeerIdentity,
        message: ControlFrame,
    ) -> Option<ControlFrame> {
        // An input lane carries its bind and the forwarded `input.write` of its attachment and
        // nothing else once it speaks for a generation.
        if state.facts.controller_role == ControllerConnectionRole::ProxyInput
            && state.facts.controller
            && !matches!(&message, ControlFrame::InputLane(_))
            && !matches!(
                &message,
                ControlFrame::ForwardedRead(forwarded)
                    if forwarded.request.method.method() == Some(Method::InputWrite)
            )
        {
            return self.on_the_lane(
                state,
                failure(
                    request_id_of(&message),
                    &ProtocolError::new(
                        ErrorCode::PermissionDenied,
                        "an input lane carries the forwarded input.write of its attachment and \
                         nothing else",
                    ),
                ),
            );
        }
        // The attention connection carries the attention requests and nothing else once it speaks
        // for a generation. It holds no authority to act and forwards no caller, so anything else
        // on it is refused rather than served.
        if state.facts.controller_role == ControllerConnectionRole::Attention
            && state.facts.controller
            && !matches!(
                message,
                ControlFrame::AttentionSources(_)
                    | ControlFrame::AttentionText(_)
                    | ControlFrame::AttentionBarrierAcknowledged(_)
            )
        {
            return Some(failure(
                request_id_of(&message),
                &ProtocolError::new(
                    ErrorCode::PermissionDenied,
                    "the attention connection carries attention requests and nothing else",
                ),
            ));
        }
        // The descriptions connection carries the facts request and nothing else, for the same
        // reason: it holds no authority to act and forwards no caller.
        if state.facts.controller_role == ControllerConnectionRole::Descriptions
            && state.facts.controller
            && !matches!(message, ControlFrame::DescriptionFacts(_))
        {
            return Some(failure(
                request_id_of(&message),
                &ProtocolError::new(
                    ErrorCode::PermissionDenied,
                    "the descriptions connection carries description facts requests and nothing \
                     else",
                ),
            ));
        }
        // The checks connection carries the checks request and nothing else, for the same reason.
        if state.facts.controller_role == ControllerConnectionRole::Checks
            && state.facts.controller
            && !matches!(message, ControlFrame::DesktopChecks(_))
        {
            return Some(failure(
                request_id_of(&message),
                &ProtocolError::new(
                    ErrorCode::PermissionDenied,
                    "the checks connection carries the request to perform the disclosed checks \
                     and nothing else",
                ),
            ));
        }
        // The offer connection carries the three offer calls and nothing else, for the same reason.
        if state.facts.controller_role == ControllerConnectionRole::Offer
            && state.facts.controller
            && !matches!(
                message,
                ControlFrame::OfferSource(_)
                    | ControlFrame::OfferConfirm(_)
                    | ControlFrame::OfferClose(_)
            )
        {
            return Some(failure(
                request_id_of(&message),
                &ProtocolError::new(
                    ErrorCode::PermissionDenied,
                    "the offer connection carries the offer calls and nothing else",
                ),
            ));
        }
        match message {
            ControlFrame::Hello(hello) => Some(self.hello(state, peer, &hello)),
            ControlFrame::VerifyChallenge(challenge) => {
                // A managed session that has never qualified proves nothing. The endpoint is open
                // before the integration is live so that a session still being created is
                // reachable, and a daemon that restarted in that moment would otherwise take this
                // proof, publish the worker and answer the create as a live session before the
                // reader's hooks ever came up. A session that qualified and then degraded still
                // proves itself: it is a session somebody is using.
                if let Some(error) = self.unqualified() {
                    return Some(failure(state.next_request_id(), &error));
                }
                match self.identity.answer(&challenge, &self.endpoint.as_text()) {
                    Ok(proof) => Some(ControlFrame::VerifyProof(proof)),
                    Err(error) => Some(failure(
                        state.next_request_id(),
                        &WorkerError::from(error).to_protocol_error(),
                    )),
                }
            }
            ControlFrame::ControllerRole(role) => Some(Self::declare_role(state, role)),
            ControlFrame::GenerationToken(token) => self.present_generation(state, &token).await,
            ControlFrame::AcceptanceDelivered(action_id) => {
                // The proxy has passed the acceptance on. Whatever it names, only the close this
                // connection is holding can be released by it.
                if let Some((held, delivery)) = state.pending_delivery.take() {
                    if held == action_id {
                        delivery.confirm();
                    } else {
                        state.pending_delivery = Some((held, delivery));
                    }
                }
                None
            }
            ControlFrame::AuthorityRevision(notice) => Some(off_the_executor(|| {
                self.acknowledge_revision(state, &notice)
            })),
            ControlFrame::LocalAccess(access) => {
                let (answer, captured) = self.accept_local_access(state, access);
                Some(match captured {
                    Some(captured) => self.after_a_statement(captured, answer).await,
                    None => answer,
                })
            }
            ControlFrame::PrivacyGeneration(notice) => {
                Some(self.take_privacy(state, &notice).await)
            }
            ControlFrame::PluginAdmissions(part) => self.plugin_admissions_part(state, *part).await,
            ControlFrame::Request(request) => {
                #[cfg(feature = "testing")]
                self.record_received(&request.method, &request.params);
                if request.method.method() == Some(Method::InputWrite) {
                    let served = self.keystroke_of_a_request(&state.facts, &request);
                    state.answering_held = served.held;
                    return Some(served.reply);
                }
                // A source that asked to wait waits here: outside the session lock, outside the
                // dispatch barrier and outside any transaction. Section 11 makes a long poll an
                // asynchronous subscription, renewed in bounded steps, that returns the same
                // durable question when it times out and notifies nobody a second time.
                self.wait_for_answer(state, &request).await;
                let caller = Caller::local(state.facts.actor_id.clone());
                Some(self.request(state, &request, &caller))
            }
            ControlFrame::Mutation(mutation) => {
                #[cfg(feature = "testing")]
                self.record_received(&mutation.method, &mutation.params);
                let caller = Caller::local(state.facts.actor_id.clone());
                // No reply when the peer has gone while the request waited for the boundary.
                let reply = self
                    .mutation(
                        state,
                        &mutation,
                        &caller,
                        Freshness::Window(self.clock.now()),
                        false,
                    )
                    .await?;
                // A launch the reader is deciding and an operation the upstream has not answered
                // both have no answer yet, and this request is written when one of them does.
                (state.pending_launch.is_none()
                    && state.pending_upstream.is_none()
                    && state.pending_paste.is_none())
                .then_some(reply)
            }
            ControlFrame::Forwarded(forwarded) => {
                let reply = self.forwarded(state, &forwarded).await?;
                (state.pending_launch.is_none()
                    && state.pending_upstream.is_none()
                    && state.pending_paste.is_none())
                .then_some(reply)
            }
            ControlFrame::InputLane(lane)
                if state.facts.controller_role == ControllerConnectionRole::ProxyInput =>
            {
                // Nothing is written here: the answer is the first frame in the lane's queue.
                self.bind_input_lane(state, &lane);
                None
            }
            ControlFrame::ForwardedRead(forwarded) => self.forwarded_read(state, &forwarded),
            ControlFrame::AttentionSources(request) => self.attention_sources(state, request),
            ControlFrame::DescriptionFacts(request) => {
                self.description_facts_request(state, request)
            }
            ControlFrame::DesktopChecks(request) => Some(self.desktop_checks(state, request).await),
            ControlFrame::OfferSource(request) => {
                Some(self.offer_call(state, request.request_id, "offer.source"))
            }
            ControlFrame::OfferConfirm(request) => {
                Some(self.offer_call(state, request.request_id, "offer.confirm"))
            }
            ControlFrame::OfferClose(request) => {
                Some(self.offer_call(state, request.request_id, "offer.close"))
            }
            ControlFrame::AttentionText(request) => Some(self.attention_text(state, &request)),
            ControlFrame::AttentionBarrierAcknowledged(acknowledgement) => {
                // Only the daemon's current attention connection speaks for the daemon this worker
                // answers to now; an acknowledgement anywhere else is answered with nothing.
                if self.check_attention_link(state).is_ok() {
                    self.attention_fence
                        .acknowledged(state.facts.connection_id, acknowledgement.sequence.get());
                }
                None
            }
            _ => Some(failure(
                RequestId::new(0),
                &ProtocolError::new(
                    ErrorCode::InvalidArgument,
                    "a worker endpoint does not accept this message",
                ),
            )),
        }
    }

    /// Waits for a source's own question to move, when the request asked to wait.
    ///
    /// The caller's binding and its token are checked first, so a wait tells an unauthorised
    /// caller nothing about somebody else's question; anything that fails here simply does not
    /// wait, and the read that follows returns the failure. The wait is renewed in bounded steps
    /// rather than held as one long sleep, so an expiry that falls due while nobody is asking is
    /// still noticed, and the read that follows is the ordinary one.
    async fn wait_for_answer(&self, state: &ConnectionState, request: &Request) {
        if request.method.method() != Some(Method::QuestionReadOwn) {
            return;
        }
        let Ok(params) = request
            .params
            .to_typed::<kr_protocol::question::QuestionReadOwnParams>()
        else {
            return;
        };
        let Some(wait) = params.wait_ms.as_ref().copied() else {
            return;
        };
        let Ok(source) = self.bind_source(state) else {
            return;
        };
        // The token is checked before anything waits. A caller that cannot read this question
        // cannot learn when it was answered by timing a wait either.
        if self
            .questions
            .read_own(
                &source,
                &kr_protocol::question::QuestionReadOwnParams {
                    wait_ms: kr_protocol::scalars::Nullable::null(),
                    ..params.clone()
                },
                self.question_clock(),
            )
            .is_err()
        {
            return;
        }
        let bounded =
            kr_protocol::question::bounded_wait(Some(wait), kr_protocol::question::MAX_WAIT);
        let deadline =
            tokio::time::Instant::now() + std::time::Duration::from_millis(bounded.get());
        let step = std::time::Duration::from_millis(kr_protocol::question::WAIT_RENEWAL.get());
        while tokio::time::Instant::now() < deadline {
            // The subscription is taken before the state is read. Registering afterwards would
            // leave a window in which an answer arrives between the read and the wait, and the
            // caller would sleep through its own answer until the next renewal.
            let waiting = self.questions.subscribe();
            #[cfg(feature = "testing")]
            let _held = SubscriptionHeld::count(&self.subscriptions_held);
            let _ = self.questions.sweep(self.question_clock());
            match self.questions.question(params.question_id) {
                Ok(question) if question.state.is_resolved() => return,
                Err(_) => return,
                Ok(_) => {}
            }
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            let _ = tokio::time::timeout(remaining.min(step), waiting).await;
        }
    }

    fn hello(
        &self,
        state: &mut ConnectionState,
        peer: &PeerIdentity,
        hello: &LocalHello,
    ) -> ControlFrame {
        if state.facts.negotiated {
            // One connection, one identity. Sending a second hello would otherwise let a fenced
            // controller reintroduce itself as a local caller and skip the authority check.
            return failure(
                RequestId::new(0),
                &ProtocolError::new(
                    ErrorCode::UnsupportedSchema,
                    "this connection has already negotiated; open another one to change client",
                ),
            );
        }
        if !hello
            .offered_versions
            .iter()
            .any(|offered| offered.major == PROTOCOL_VERSION.major)
        {
            return failure(
                RequestId::new(0),
                &ProtocolError::new(
                    ErrorCode::UnsupportedSchema,
                    format!(
                        "this host speaks protocol {PROTOCOL_VERSION}; the client offered none of it"
                    ),
                ),
            );
        }
        // A peer that says it can hold no outstanding mutation at all is refused rather than
        // quietly read as one. Section 23's negotiated floor is the smallest connection this host
        // serves, and a connection that admits nothing is not a connection: reading nought as one
        // would let a client negotiate a limit this host then ignores.
        if hello.max_receive.max_outstanding_mutations.get() == 0 {
            return failure(
                RequestId::new(0),
                &ProtocolError::new(
                    ErrorCode::InvalidArgument,
                    "a connection holds at least one outstanding mutation; offering none is not a \
                     limit this host serves",
                ),
            );
        }
        // An origin is something only a bridge's helper has, and only for an invocation that was
        // locally authenticated where it began. This worker refuses any other, whatever the helper
        // checked before it connected.
        if let Some(declared) = hello.origin.as_ref()
            && (hello.client != LocalClientKind::Cli || !declared.is_admissible())
        {
            return failure(
                RequestId::new(0),
                &ProtocolError::new(
                    ErrorCode::PermissionDenied,
                    "a process bridge carries locally authenticated invocations only, and only a \
                     command-line client may declare where one began",
                ),
            );
        }
        state.facts.negotiated = true;
        state.facts.client_kind = hello.client;
        if let Some(local) = state.facts.local.as_ref() {
            local.set_local(hello.client != LocalClientKind::Controller);
        }
        state.origin = hello.origin;
        // The peer's offered limits bound what this worker sends it, and never raise this host's
        // own: a client that offers more than this host will accept does not get more.
        state.peer_limits = kr_protocol::hello::ReceiveLimits {
            max_control_frame_len: kr_protocol::scalars::U64::new(
                hello
                    .max_receive
                    .max_control_frame_len
                    .get()
                    .min(kr_protocol::limits::MAX_CONTROL_FRAME_LEN as u64),
            ),
            max_input_frame_len: kr_protocol::scalars::U64::new(
                hello
                    .max_receive
                    .max_input_frame_len
                    .get()
                    .min(kr_protocol::limits::MAX_INPUT_FRAME_LEN as u64),
            ),
            max_attachment_frame_len: hello.max_receive.max_attachment_frame_len,
            max_outstanding_mutations: hello.max_receive.max_outstanding_mutations,
            max_send_queue_bytes: kr_protocol::scalars::U64::new(
                hello
                    .max_receive
                    .max_send_queue_bytes
                    .get()
                    .min(kr_protocol::limits::MAX_SEND_QUEUE_BYTES as u64),
            ),
        };
        if hello.client == LocalClientKind::Controller {
            // A controller has to prove which generation it speaks for before it acts. The
            // challenge is issued here, bound to this connection, and consumed exactly once.
            state.pending_challenge = Self::generation_challenge(state);
            state.generation_order = self
                .connection_order
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        // The window is issued when the connection is authenticated, not when it was accepted, so
        // its deadline starts from the handshake the client will quote it against.
        let Ok(action_window) = self.issue_window(state.facts.connection_id) else {
            return failure(
                RequestId::new(0),
                &ProtocolError::new(
                    ErrorCode::ResourceUnavailable,
                    "this host could not issue an action window for the connection",
                ),
            );
        };
        let capabilities = self.stated_capabilities(hello);
        state.facts.paste_settlement = kr_protocol::paste::supports_paste_settlement(&capabilities);
        ControlFrame::HelloAck(Box::new(LocalHelloAck {
            selected_version: PROTOCOL_VERSION,
            role: LocalRole::Worker,
            connection_id: state.facts.connection_id,
            environment_id: self.environment_id,
            boot_identity: self.boot_identity.clone(),
            peer: peer.to_wire(),
            action_window,
            capabilities,
            max_receive: kr_protocol::hello::ReceiveLimits::default(),
            // The build this worker is, so that a client of another build refuses it at once
            // rather than meeting a frame it cannot read.
            build: Some(kr_protocol::local::LocalBuild::this(crate::build_id())),
        }))
    }

    /// Leaves `capability` out of what this worker states in its answer to a hello from now on.
    #[cfg(feature = "testing")]
    pub fn withhold_capability(&self, capability: &'static str) {
        self.withheld_capabilities
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(capability);
    }

    /// What this worker states about itself in its answer to a hello.
    ///
    /// The clock floor it maps, by the floor's identity, so a control daemon can tell whether this
    /// worker decides UTC deadlines from the same floor as it does; a worker that maps none states
    /// none. And what it does with the frames a control daemon sends it: it reads the history
    /// scope of a forwarded read, holds a question read and what it retains to that scope, reads
    /// which grant a `session.attach` was decided under, reads which grants and devices an
    /// authority revision withdrew, holds a local caller to the local owner's statement and serves
    /// `agent.instances` and `shell.launch.surface`. A control daemon of level 0.74 or earlier
    /// read these before it sent the frames, and the daemon of the release before this one reads
    /// the last, so a worker states them all. It states more that only this release reads before
    /// it sends what a worker of an earlier release refuses: whether a forwarded frame says that
    /// its caller may be shown a link item, `session.command.result`, the input lane, and, for a
    /// client that asks for it, the paste of a path.
    fn stated_capabilities(
        &self,
        hello: &LocalHello,
    ) -> CanonicalSet<kr_protocol::ids::CapabilityId> {
        let stated: CanonicalSet<kr_protocol::ids::CapabilityId> = self
            .time
            .floor_identity()
            .map(|identity| kr_protocol::local::utc_floor_capability(identity.as_bytes()))
            .into_iter()
            .chain(
                [
                    kr_protocol::local::FORWARDED_HISTORY_SCOPE,
                    kr_protocol::local::FORWARDED_QUESTION_SCOPE,
                    kr_protocol::local::FORWARDED_RESULT_SCOPE,
                    kr_protocol::local::FORWARDED_SCREEN_BASIS,
                    kr_protocol::local::FORWARDED_ITEM_REACH,
                    kr_protocol::local::AUTHORITY_REVISION_REACH,
                    kr_protocol::local::LOCAL_ACCESS,
                    kr_protocol::local::AGENT_INSTANCES_READ,
                    kr_protocol::local::SHELL_LAUNCH_SURFACE_READ,
                    kr_protocol::local::SESSION_COMMAND_RESULT_READ,
                    kr_protocol::local::INPUT_LANE,
                    kr_protocol::local::UNKNOWN_REVOCATION,
                    kr_protocol::action::DRAFT_REVISION_CAPABILITY,
                ]
                .into_iter()
                .filter_map(|capability| kr_protocol::ids::CapabilityId::new(capability).ok()),
            )
            .chain(paste::selected_capability(
                hello.client,
                &hello.capabilities,
            ))
            .collect();
        self.without_the_withheld(stated)
    }

    /// Takes the capabilities this host's tests withheld out of what the worker states.
    #[cfg(feature = "testing")]
    fn without_the_withheld(
        &self,
        stated: CanonicalSet<kr_protocol::ids::CapabilityId>,
    ) -> CanonicalSet<kr_protocol::ids::CapabilityId> {
        let withheld = self
            .withheld_capabilities
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        stated
            .iter()
            .filter(|capability| !withheld.iter().any(|name| capability.as_str() == *name))
            .cloned()
            .collect()
    }

    /// Every capability is stated: nothing is withheld in a shipped build.
    #[cfg(not(feature = "testing"))]
    #[allow(clippy::unused_self)]
    const fn without_the_withheld(
        &self,
        stated: CanonicalSet<kr_protocol::ids::CapabilityId>,
    ) -> CanonicalSet<kr_protocol::ids::CapabilityId> {
        stated
    }

    /// Issues an action window for one authenticated connection.
    fn issue_window(&self, connection_id: ConnectionId) -> Result<ActionWindow> {
        self.windows
            .issue(connection_id, self.boot_epoch)
            .map_err(|error| WorkerError::ResourceUnavailable {
                detail: error.to_string(),
            })
    }

    /// Issues a challenge a controller must answer before it speaks for a generation.
    #[must_use]
    pub fn generation_challenge(state: &mut ConnectionState) -> Option<ControlFrame> {
        let nonce = kr_ipc::verify::fresh_challenge().ok()?.nonce;
        state.generation_nonce = Some(nonce);
        Some(ControlFrame::GenerationChallenge(GenerationChallenge {
            nonce,
        }))
    }

    /// Takes the control daemon's request for this session's description facts.
    ///
    /// Only on the daemon's descriptions connection, bound to the generation this worker accepts.
    /// The answer is read and, when nothing newer has happened, held on a task of its own.
    fn description_facts_request(
        &self,
        state: &mut ConnectionState,
        request: kr_protocol::describe::DescriptionFactsRequest,
    ) -> Option<ControlFrame> {
        if let Err(error) = self.check_descriptions_link(state) {
            return Some(failure(request.request_id, &error.to_protocol_error()));
        }
        state.pending_facts = Some(PendingFacts { request });
        None
    }

    /// Refuses a description facts request anywhere but on the daemon's current descriptions
    /// connection.
    fn check_descriptions_link(&self, state: &ConnectionState) -> Result<()> {
        if state.facts.client_kind != LocalClientKind::Controller
            || state.facts.controller_role != ControllerConnectionRole::Descriptions
        {
            return Err(WorkerError::PermissionDenied {
                detail: "description facts are read only over the control daemon's descriptions \
                         connection"
                    .to_owned(),
            });
        }
        self.check_authority(&state.facts)
    }

    /// Performs the disclosed desktop checks the control daemon asked for.
    ///
    /// Only on the daemon's current checks connection, bound to the generation this worker
    /// accepts, and one run at a time. The run takes a screen image and starts an application, so
    /// it is made on a thread of its own with no lock of the session held, and the connection it
    /// arrived on is the only thing that waits for it.
    async fn desktop_checks(
        &self,
        state: &ConnectionState,
        request: kr_protocol::desktop::DesktopChecksRequest,
    ) -> ControlFrame {
        if let Err(error) = self.check_checks_link(state) {
            return failure(request.request_id, &error.to_protocol_error());
        }
        let Some(run) = self.checks_run.begin() else {
            return failure(
                request.request_id,
                &ProtocolError::new(
                    ErrorCode::ResourceUnavailable,
                    "the disclosed checks are already being performed",
                ),
            );
        };
        let (session_id, profile) = {
            let session = self.runtime.session();
            (session.id(), session.config().worker_profile)
        };
        let boot = self.boot_identity.clone();
        let request_id = request.request_id;
        let performed = tokio::task::spawn_blocking(move || {
            // The run ends when the thread does, whether or not the connection that asked is
            // still there to be answered, so a second request is never started beside it.
            let _run = run;
            // Read on this thread, each time it is asked for: asking the platform for the login
            // session can wait on it, and an operation reads it again before it starts and after
            // it ends.
            let surroundings = move |deadline: &crate::desktop::probe::Deadline| {
                crate::desktop::routes::Surroundings {
                    desktop: crate::desktop::platform::within(deadline.left(), || {
                        crate::desktop::context(profile, boot.clone())
                    }),
                    variables: crate::desktop::routes::Variables::of_this_process(),
                }
            };
            crate::desktop::checks::perform(
                &request,
                session_id,
                &surroundings,
                &std::env::temp_dir(),
                &crate::desktop::probe::Platform,
            )
        })
        .await;
        match performed {
            Ok(Ok(answer)) => ControlFrame::DesktopChecksAnswer(Box::new(answer)),
            Ok(Err(refusal)) => failure(
                request_id,
                &ProtocolError::new(ErrorCode::InvalidArgument, refusal.sentence()),
            ),
            Err(_) => failure(
                request_id,
                &ProtocolError::new(
                    ErrorCode::ResourceUnavailable,
                    "the disclosed checks did not finish",
                ),
            ),
        }
    }

    /// Refuses a checks request anywhere but on the daemon's current checks connection.
    fn check_checks_link(&self, state: &ConnectionState) -> Result<()> {
        if state.facts.client_kind != LocalClientKind::Controller
            || state.facts.controller_role != ControllerConnectionRole::Checks
        {
            return Err(WorkerError::PermissionDenied {
                detail: "the disclosed checks are performed only at the request of the control \
                         daemon's checks connection"
                    .to_owned(),
            });
        }
        self.check_authority(&state.facts)
    }

    /// Reads the facts a request asked for, holding it while there is nothing newer.
    ///
    /// The request is answered at once when the facts have moved past what it has read or when
    /// the daemon's recorded privacy generation is not the session's, and otherwise when its wait
    /// ends. A newer request on the connection replaces this one, which then writes nothing.
    async fn finish_facts(
        &self,
        pending: PendingFacts,
        cancelled: &mut tokio::sync::oneshot::Receiver<()>,
    ) -> Option<ControlFrame> {
        let request = pending.request;
        let bound = request
            .wait_ms
            .get()
            .min(kr_protocol::describe::MAX_DESCRIPTION_FACTS_WAIT_MS);
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(bound);
        let named = request.generation.0.map(U64::get);
        loop {
            if replaced(cancelled) {
                return None;
            }
            // Taken before the reading, so a change between the two is not missed.
            let changed = self.description_facts.changed();
            tokio::pin!(changed);
            changed.as_mut().enable();
            let reading = self.description_facts.read(request.after.get(), named);
            if reading.answerable || tokio::time::Instant::now() >= deadline {
                if replaced(cancelled) {
                    return None;
                }
                return Some(ControlFrame::DescriptionFactsPage(Box::new(
                    kr_protocol::describe::DescriptionFactsPage {
                        request_id: request.request_id,
                        session_id: self.runtime.session().id(),
                        privacy_generation: Nullable::some(U64::new(reading.privacy_generation)),
                        private: reading.private,
                        facts: Nullable(reading.facts),
                    },
                )));
            }
            #[cfg(feature = "testing")]
            let _held = {
                self.facts_holds_begun
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                SubscriptionHeld::count(&self.facts_held)
            };
            tokio::select! {
                biased;
                _ = &mut *cancelled => return None,
                () = &mut changed => {}
                () = tokio::time::sleep_until(deadline) => {}
            }
        }
    }

    /// Takes the control daemon's request for this session's attention source records.
    ///
    /// Only on the daemon's attention connection, bound to the generation this worker accepts.
    /// The page is read and, when there is nothing to answer with yet, held on a task of its own,
    /// so the connection goes on serving text requests while it waits.
    fn attention_sources(
        &self,
        state: &mut ConnectionState,
        request: kr_protocol::attention::AttentionSourcesRequest,
    ) -> Option<ControlFrame> {
        if let Err(error) = self.check_attention_link(state) {
            return Some(failure(request.request_id, &error.to_protocol_error()));
        }
        self.attention_fence.named(
            state.facts.connection_id,
            request.recorded_generation.0.map(U64::get),
        );
        state.pending_page = Some(PendingPage {
            request,
            max_bytes: Self::frame_bytes(state),
        });
        None
    }

    /// Answers the control daemon's request for the text of records its attention store names.
    ///
    /// The answer is decided under the privacy fence ([`crate::attention_fence`]). Where the
    /// transitions stand is noted before the records are read, and the answer keeps its text only
    /// when no transition is raised and none was raised or settled meanwhile, and the daemon's
    /// recorded generation is not behind the one the answer was decided under. Its lease is then
    /// registered, under the daemon generation of this connection, before it leaves.
    fn attention_text(
        &self,
        state: &ConnectionState,
        request: &kr_protocol::attention::AttentionTextRequest,
    ) -> ControlFrame {
        if let Err(error) = self.check_attention_link(state) {
            return failure(request.request_id, &error.to_protocol_error());
        }
        let recorded = request.recorded_generation.0.map(U64::get);
        self.attention_fence
            .named(state.facts.connection_id, recorded);
        let noted = self.attention_fence.note();
        let mut answer =
            match self.read_attention(|journal| crate::attention_source::texts(journal, request)) {
                Ok(answer) => answer,
                Err(error) => return failure(request.request_id, &error.to_protocol_error()),
            };
        if answer.texts.iter().any(|text| text.text.0.is_some()) {
            // The journal can still read as off while the session disputes a later release.
            // The lane follows the session's fence without taking the session lock here.
            let leased = if self.broker.observation().is_private() {
                None
            } else {
                self.attention_fence.lease(
                    noted,
                    state.facts.generation.map_or(0, ControllerGeneration::get),
                    answer.privacy_generation.0.map(U64::get),
                    recorded,
                )
            };
            match leased {
                Some(until) => answer.release_until_boot_ms = U64::new(until),
                None => {
                    for text in &mut answer.texts {
                        text.text = Nullable::null();
                    }
                    answer.release_until_boot_ms = U64::ZERO;
                }
            }
        }
        let answer = ControlFrame::AttentionTextAnswer(Box::new(answer));
        let measured = crate::attention_source::measure(&answer);
        let frame = Self::frame_bytes(state);
        if measured > frame {
            return failure(
                request.request_id,
                &WorkerError::InvalidArgument(format!(
                    "the text of these records is {measured} bytes and this connection said it \
                     can receive {frame}: ask for fewer records"
                ))
                .to_protocol_error(),
            );
        }
        answer
    }

    /// Refuses an attention request anywhere but on the daemon's current attention connection.
    fn check_attention_link(&self, state: &ConnectionState) -> Result<()> {
        if state.facts.client_kind != LocalClientKind::Controller
            || state.facts.controller_role != ControllerConnectionRole::Attention
        {
            return Err(WorkerError::PermissionDenied {
                detail: "attention records are read only over the control daemon's attention \
                         connection"
                    .to_owned(),
            });
        }
        self.check_authority(&state.facts)
    }

    /// Reads the session's journal through the attention link's own reading connection.
    fn read_attention<T>(
        &self,
        read: impl FnOnce(&crate::journal::Journal) -> Result<T>,
    ) -> Result<T> {
        self.with_attention_reader(|reader| read(&reader.journal))
    }

    /// Never reopen by name. A failure invalidates the page, even on a cache hit.
    fn with_attention_reader<T>(
        &self,
        read: impl FnOnce(&mut AttentionReader) -> Result<T>,
    ) -> Result<T> {
        let mut reader =
            self.attention_reader
                .lock()
                .map_err(|_| WorkerError::JournalUnavailable {
                    detail: "the attention reader's lock is poisoned".to_owned(),
                })?;
        let reader = reader
            .as_deref_mut()
            .ok_or_else(|| WorkerError::JournalUnavailable {
                detail: "this session has no attention reader".to_owned(),
            })?;
        let answer = (|| {
            reader.journal.verify_attention_file()?;
            let value = read(reader)?;
            reader.journal.verify_attention_file()?;
            Ok(value)
        })();
        if answer.is_err() {
            reader.kept = None;
        }
        answer
    }

    /// Reads one page of the attention sources past the cursors `request` names.
    ///
    /// A page that carries no question, approval or host-event record is a statement about the
    /// journal as it stood, so while no other connection has committed to the file since, the same
    /// request is answered with it again and the journal is not read. A receipt record holds no
    /// text, so a page that carries only receipt records is kept like an empty page. An idle
    /// session's journal is not written, and the daemon's request for it is the same each time:
    /// reading it again is a dozen statements for the answer it gave a moment ago. A page that
    /// carries a question, approval or host-event record is never kept: a question and a host event
    /// hold text that privacy mode may take away, and the next read of the journal is the one that
    /// knows; an approval ends the wait of a held request, and its page is read each time.
    fn read_attention_page(
        &self,
        request: &kr_protocol::attention::AttentionSourcesRequest,
        built_at_boot_ms: u64,
        max_bytes: usize,
        acknowledged: bool,
    ) -> Result<kr_protocol::attention::AttentionSourcePage> {
        self.with_attention_reader(|reader| {
            let asked = AskedPage::of(request, max_bytes);
            // Taken before the journal is read, so a commit that lands while it is being read
            // leaves a version that no later look matches. A page kept was read after a recorded
            // acknowledgement, so a request whose acknowledgement failed never takes it and never
            // leaves one: its page has no receipts slice, and the next request tries again.
            let version = reader.journal.data_version()?;
            if acknowledged
                && let Some(kept) = &reader.kept
                && kept.version == version
                && kept.asked == asked
            {
                let mut page = kept.page.clone();
                page.request_id = request.request_id;
                page.built_at_boot_ms = kr_protocol::scalars::U64::new(built_at_boot_ms);
                return Ok(page);
            }
            #[cfg(feature = "testing")]
            self.attention_pages_read
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let page = crate::attention_source::page(
                &reader.journal,
                request,
                built_at_boot_ms,
                max_bytes,
                acknowledged,
            )?;
            reader.kept = (acknowledged
                && page.questions.records.is_empty()
                && page.approvals.records.is_empty()
                && page.host_events.records.is_empty())
            .then(|| KeptPage {
                version,
                asked,
                page: page.clone(),
            });
            Ok(page)
        })
    }

    /// Returns the privacy generation the session's journal holds, read through the attention
    /// link's own reading connection: none when it holds no privacy record, and unreadable when the
    /// journal cannot be read.
    fn journal_generation(&self) -> crate::attention_fence::JournalGeneration {
        match self.read_attention(crate::journal::Journal::read_privacy) {
            Ok(record) => crate::attention_fence::JournalGeneration::Read(
                record.map(|privacy| privacy.generation),
            ),
            Err(_) => crate::attention_fence::JournalGeneration::Unreadable,
        }
    }

    /// Returns this session's attention subsystem for privacy mode, over the worker's fence.
    ///
    /// It is one of the subsystems the caller that enables privacy mode drives, and it reports the
    /// control daemon's record of the new generation as outstanding until the daemon names it.
    #[must_use]
    pub fn attention_privacy(&self) -> crate::attention_fence::AttentionPrivacy {
        crate::attention_fence::AttentionPrivacy::new(Arc::clone(&self.attention_fence))
    }

    /// Raises a privacy transition before a generation that enables privacy mode is committed, and
    /// returns once the commit may proceed.
    ///
    /// The transition is raised in the worker's fence first, so from then on no text answer
    /// carries text, and a statement saying so goes to the control daemon on the current attention
    /// connection. Within [`crate::attention_fence::ATTENTION_BARRIER_WAIT`], for the write and the
    /// answer together, the daemon acknowledging that statement or a later one on the connection
    /// current then means it has stopped releasing this session's text; the commit then waits only
    /// for leases issued under other daemon generations. Without that acknowledgement it waits for
    /// every lease this worker has issued, so no text decided before the commit can be released
    /// after it, whatever any daemon holds. Either way it never waits on the daemon for longer
    /// than one lease after the raise.
    ///
    /// One transition is raised at a time; a second raise waits until the first is settled. The
    /// caller settles the one returned once it has tried to commit, whether the commit succeeded
    /// or failed, and a transition dropped without that, the future of this call included, is
    /// settled then.
    pub async fn raise_privacy_transition(self: &Arc<Self>) -> PrivacyTransition {
        let turn = self.attention_fence.turn().await;
        let deadline = tokio::time::Instant::now() + crate::attention_fence::ATTENTION_BARRIER_WAIT;
        let raised = self.attention_fence.raise(|| self.journal_generation());
        let transition = PrivacyTransition {
            service: Arc::clone(self),
            turn: Some(turn),
        };
        let sequence = raised.frame.sequence.get();
        if let Some(connection_id) = raised.connection_id
            && let Some(stating) = self.state_fence(connection_id, raised, deadline)
        {
            let _ = stating.await;
        }
        let acknowledged = self
            .attention_fence
            .until_acknowledged(sequence, deadline)
            .await;
        self.attention_fence.until_leases_end(acknowledged).await;
        transition
    }

    /// Sends a statement of the privacy fence on an attention connection before `deadline`, on a
    /// task of its own, and returns that task; nothing when there is no runtime to run it on, and
    /// the connection is ended then instead.
    ///
    /// The task is the statement's owner, so a caller that stops waiting for it does not stop it.
    /// A statement that cannot be written whole ends the connection, a frame none of which went
    /// being taken back first, and so does one made without being able to read the journal: the
    /// daemon then opens the next connection, and the first frame on it states the fence as it is
    /// by then. The task answers whether the statement was written whole and the journal read.
    fn state_fence(
        self: &Arc<Self>,
        connection_id: ConnectionId,
        statement: crate::attention_fence::Statement,
        deadline: tokio::time::Instant,
    ) -> Option<tokio::task::JoinHandle<bool>> {
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            self.withdraw(connection_id);
            return None;
        };
        let service = Arc::clone(self);
        let crate::attention_fence::Statement {
            frame, unreadable, ..
        } = statement;
        Some(runtime.spawn(async move {
            let named = !unreadable;
            let registration = service
                .admitted
                .lock()
                .expect("the connection registry is not poisoned")
                .get(&connection_id)
                .cloned();
            let Some(registration) = registration else {
                return false;
            };
            let written = write_within(
                &registration.writable,
                &registration.writer,
                &ControlFrame::AttentionBarrier(frame),
                &registration.withdrawn,
                deadline,
            )
            .await;
            if !written || !named {
                service.withdraw(connection_id);
            }
            written && named
        }))
    }

    /// Reads one page, holding the request while there is nothing to answer with.
    ///
    /// It answers at once when a question or a host event is past its cursor, when an approval's
    /// transition is, when the session's privacy generation has moved since the request arrived or
    /// is past the generation the request says the daemon has recorded, and when the request's
    /// bound runs out. A broker transition of any other request waits to go with the next page,
    /// unless the page ends before the broker's newest record: then the transition of an approval
    /// may be behind it, and the page is answered so that the daemon reads on at once. Every
    /// subscription is taken before each read, so a commit between the read and the wait wakes the
    /// wait rather than falling between them. A request a newer one replaced
    /// answers nothing: the replacement is checked before every read and before the answer is
    /// handed over, and it wins a wait that something else ends at the same moment.
    async fn finish_page(
        &self,
        pending: PendingPage,
        cancelled: &mut tokio::sync::oneshot::Receiver<()>,
    ) -> Option<ControlFrame> {
        let request = pending.request;
        let bound = request
            .wait_ms
            .get()
            .min(kr_protocol::attention::MAX_ATTENTION_SOURCE_WAIT_MS);
        let deadline = self.on_the_beat(std::time::Duration::from_millis(bound));
        let recorded = request.recorded_generation.0.map(U64::get);
        let mut generation: Option<Option<U64>> = None;
        // The cursor the request names for the receipts is recorded once, here and not in
        // `attention_sources`: that handler runs on the connection's dispatch path, and a wait
        // for the session's lock there would stop the text requests that continue beside this
        // task. The write goes off the executor, since maintenance holds that lock while it
        // collects. A failed write does not fail the request: the page answers with no receipts
        // slice, and the next request tries the write again.
        let acknowledged = off_the_executor(|| {
            self.runtime
                .session()
                .acknowledge_receipts(request.receipts_after.get())
        })
        .is_ok();
        loop {
            if replaced(cancelled) {
                return None;
            }
            let questions_moved = self.questions.subscribe();
            let journal_moved = self
                .journal_changes
                .as_ref()
                .map(|changes| changes.notified());
            let built_at = self.shared_clock.boot_elapsed_ms();
            let lane = self.broker.observation();
            let mark = lane.privacy_mark();
            let mut page =
                match self.read_attention_page(&request, built_at, pending.max_bytes, acknowledged)
                {
                    Ok(page) => page,
                    Err(error) => {
                        return Some(failure(request.request_id, &error.to_protocol_error()));
                    }
                };
            page.output_floor =
                Nullable::some(U64::new(self.runtime.session().oldest_retained_cursor()));
            let started = *generation.get_or_insert(page.privacy_generation.0);
            // A broker transition that is no approval's waits for the next page rather than costing
            // the daemon a commit of its own: it is read with the approval that follows it, or
            // when the request's bound runs out. A page that stops short of the broker's newest
            // record cannot say whether an approval's transition is behind it, so it is answered,
            // and the daemon reads the rest at once.
            let approvals_continue = page
                .approvals
                .records
                .last()
                .is_some_and(|last| last.sequence.get() < page.approvals.head.get());
            let answer = !page.questions.records.is_empty()
                || page.approvals.records.iter().any(|record| record.approval)
                || approvals_continue
                || !page.host_events.records.is_empty()
                || page.privacy_generation.0 != started
                || crate::attention_fence::behind(
                    recorded,
                    page.privacy_generation.0.map(U64::get),
                )
                || tokio::time::Instant::now() >= deadline;
            if answer {
                if replaced(cancelled) {
                    return None;
                }
                if !lane.unchanged_since(mark) {
                    for record in &mut page.questions.records {
                        record.text = Nullable::null();
                    }
                    for record in &mut page.host_events.records {
                        record.text = Nullable::null();
                    }
                }
                // What does not fit the frame is left for the next page; only a page that cannot
                // carry even one record is refused.
                if !crate::attention_source::fit(
                    &mut page,
                    pending.max_bytes,
                    request.receipts_after.get(),
                ) {
                    return Some(failure(
                        request.request_id,
                        &WorkerError::InvalidArgument(format!(
                            "one attention record makes a page larger than the {} bytes this \
                             connection said it can receive",
                            pending.max_bytes
                        ))
                        .to_protocol_error(),
                    ));
                }
                return Some(ControlFrame::AttentionSourcePage(Box::new(page)));
            }
            #[cfg(feature = "testing")]
            {
                self.held_attention_approvals_head.store(
                    page.approvals.head.get(),
                    std::sync::atomic::Ordering::SeqCst,
                );
                self.held_attention_requests
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
            tokio::select! {
                biased;
                _ = &mut *cancelled => return None,
                () = questions_moved => {}
                () = async {
                    match journal_moved {
                        Some(moved) => moved.await,
                        None => std::future::pending().await,
                    }
                } => {}
                () = tokio::time::sleep_until(deadline) => {}
            }
        }
    }

    /// Refuses one of the control daemon's three offer calls by name.
    ///
    /// A call is served only on the offer connection, which the daemon declares only to a worker
    /// that states the offer capability, and only while that connection is the current one of the
    /// accepted generation. This worker does not state the capability, so a call that passes both
    /// is refused as one this worker does not serve, and no other connection reaches further than
    /// the refusal of its role. A worker that serves offers replaces the last refusal.
    fn offer_call(
        &self,
        state: &ConnectionState,
        request_id: RequestId,
        call: &str,
    ) -> ControlFrame {
        if state.facts.controller_role != ControllerConnectionRole::Offer {
            return failure(
                request_id,
                &ProtocolError::new(
                    ErrorCode::PermissionDenied,
                    format!("{call} is served only on the offer connection of the control daemon"),
                ),
            );
        }
        let bound = Self::check_bound(&state.facts, &self.lock_authority());
        if let Err(error) = bound {
            return failure(request_id, &error.to_protocol_error());
        }
        failure(
            request_id,
            &ProtocolError::new(
                ErrorCode::UnsupportedCapability,
                format!("{call} is not served: this worker does not offer files"),
            ),
        )
    }

    /// Records what a controller connection is for, before it presents a token.
    ///
    /// It is declared once and only before the token: a connection that could relabel itself
    /// afterwards could take the authority binding away from the connection that holds it, or give
    /// its own proxy the authority to announce a revocation.
    fn declare_role(state: &mut ConnectionState, role: ControllerConnectionRole) -> ControlFrame {
        if state.facts.client_kind != LocalClientKind::Controller {
            return failure(
                RequestId::new(0),
                &ProtocolError::new(
                    ErrorCode::PermissionDenied,
                    "only a control-daemon connection has a role to declare",
                ),
            );
        }
        if state.facts.controller {
            return failure(
                RequestId::new(0),
                &ProtocolError::new(
                    ErrorCode::PermissionDenied,
                    "this connection has already presented a generation; open another one to \
                     change what it is for",
                ),
            );
        }
        state.facts.controller_role = role;
        ControlFrame::ControllerRole(role)
    }

    /// Decides a controller's generation token, waiting for the dispatch boundary for as long as
    /// the peer is there to be answered.
    ///
    /// A generation that arrives while a mutation is between its authority check and its effect
    /// waits for the boundary, so no request is ever fenced half way through. The wait is made of
    /// tries and not of a lock that blocks: a presentation that finds the boundary held asks the
    /// operating system whether its peer has gone, and tries again after a pause that starts at
    /// five milliseconds and doubles to a quarter of a second, and that each release of the
    /// boundary cuts short. A release wakes every presentation that waits, which then tries as soon
    /// as the scheduler runs its task. That makes a presentation eligible at each release and
    /// promises it nothing: another holder can win every race for the boundary, and there is no
    /// bound on how many releases a stream of mutations can win. The pause is the interval at which
    /// a presentation asks its peer when nothing wakes it, and no deadline for a release. A release
    /// makes the waiting presentation eligible and wakes it, and promises it no time while a
    /// mutation always waits. The case
    /// `a_living_presentation_is_decided_in_a_gap_shorter_than_its_pause` shows the wake, and the
    /// case `a_living_presentation_keeps_trying_through_mutations_and_is_decided_when_they_stop`
    /// shows that the presentation keeps trying through a stream and is decided once it stops. A
    /// peer that has gone ends the presentation there. No acceptance runs for it, and its
    /// connection is read to its end at once and its place in the worker's count of connections is
    /// given back, where a blocking wait would keep both, and a thread, until the hold ended. A
    /// peer that is there waits for the whole hold, however long, and is woken when the holder lets
    /// go. The try, the question to the system and the acceptance are one step that returns no
    /// guard, so nothing is held across a pause. Once the boundary is taken, the question is asked
    /// once more before anything is changed.
    ///
    /// What this leaves open, as limits to know:
    ///
    /// - A peer can go at any time after the last question, the one asked under the boundary, and
    ///   the acceptance then runs for a peer that has just gone. No design closes that window. Such
    ///   a presentation cannot collect: its answer fails to write and its connection ends.
    /// - A peer that sent bytes behind its token and stays open is there. One that sent bytes and
    ///   then closed is gone on Unix, where the system reports the hang-up beside the bytes. On
    ///   Windows it is taken as there for as long as the pipe counts those bytes as waiting, which
    ///   is what the runtime's own read of the pipe did not take. On Linux a peer that only ended
    ///   what it sends is there until its bytes have been read. A client sends nothing behind its
    ///   token until the worker has answered.
    /// - A peer that stops using a link without closing it is there, as far as the system can say.
    /// - On Windows a client that dropped its link is reported gone once its own runtime has
    ///   released the handle, which happens when that runtime next turns. A client whose runtime
    ///   does not turn is taken as there.
    /// - There is no bound of time or of count beside the question: a peer that stays and never
    ///   answers keeps its connection for as long as the hold lasts.
    /// - A stop of the worker still waits for a hold. Every holder of the boundary runs on a thread
    ///   of the runtime's own, and the runtime ends only when those threads do. Only presentations
    ///   leave that wait: each is a task that the runtime drops at once, and holds no thread while
    ///   it waits.
    async fn present_generation(
        &self,
        state: &mut ConnectionState,
        token: &kr_protocol::worker::ControllerGenerationToken,
    ) -> Option<ControlFrame> {
        let Some(nonce) = state.generation_nonce.take() else {
            return Some(failure(
                RequestId::new(0),
                &ProtocolError::new(
                    ErrorCode::PermissionDenied,
                    "a generation token answers a challenge this worker issued",
                ),
            ));
        };
        #[cfg(feature = "testing")]
        self.presentations_begun[presentation_role_slot(state.facts.controller_role)]
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        #[cfg(feature = "testing")]
        let _decided = off_the_executor(|| self.wait_before_presentation());
        #[cfg(feature = "testing")]
        let waiting = WaitingCount::begin(
            &self.presentations_waiting[presentation_role_slot(state.facts.controller_role)],
        );
        let decided = self
            .wait_for_the_boundary(|| self.present_once(state, &nonce, token))
            .await;
        #[cfg(feature = "testing")]
        drop(waiting);
        decided
    }

    /// Waits for the dispatch boundary by trying for it, for as long as the peer is there to be
    /// answered, and returns what `once` made of the try that took it, or nothing when the peer
    /// has gone.
    ///
    /// Each failed try asks the system whether the peer has gone, in `once`, and the wait that
    /// follows is cut short by the boundary's release. It holds no thread and no lock: a task that
    /// waits is a timer on the connection's own task. The `Notified` is created before each try, so
    /// a release between the try and the wait is not missed.
    async fn wait_for_the_boundary<T>(&self, mut once: impl FnMut() -> Tried<T>) -> Option<T> {
        #[cfg(not(feature = "testing"))]
        let mut pause = BOUNDARY_FIRST_RETRY;
        #[cfg(feature = "testing")]
        let mut pause = std::time::Duration::from_millis(
            self.first_boundary_pause_ms
                .load(std::sync::atomic::Ordering::SeqCst),
        );
        loop {
            let released = self.dispatch.released();
            tokio::pin!(released);
            match once() {
                Tried::Done(done) => return Some(done),
                Tried::PeerGone => return None,
                Tried::Held => {}
            }
            #[cfg(feature = "testing")]
            self.largest_boundary_step_ms.fetch_max(
                u64::try_from(pause.as_millis()).unwrap_or(u64::MAX),
                std::sync::atomic::Ordering::SeqCst,
            );
            tokio::select! {
                () = &mut released => {
                    #[cfg(feature = "testing")]
                    self.boundary_wakes
                        .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                }
                () = tokio::time::sleep(pause) => {
                    #[cfg(feature = "testing")]
                    self.boundary_pauses_run_out
                        .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    pause = (pause * 2).min(BOUNDARY_RETRY_CAP);
                }
            }
        }
    }

    /// Takes the dispatch boundary when nobody holds it, and never waits.
    fn try_boundary(&self) -> Option<DispatchGuard<'_>> {
        match self.try_take_boundary() {
            Ok(barrier) => Some(barrier),
            Err(std::sync::TryLockError::WouldBlock) => None,
            Err(std::sync::TryLockError::Poisoned(_)) => {
                panic!("the dispatch barrier is not poisoned")
            }
        }
    }

    /// Whether a request only ends an action, so that its peer's end does not take it back.
    ///
    /// A cancellation of an action takes nothing on and starts nothing: it ends an action, as a
    /// rule the one its client offered. The client wrote it before it went, and the end behind it
    /// is read after it, so the cancellation decides the action; dropping it would leave the action
    /// to be rejected as one whose admission failed. The kind cannot tell the client's own offer
    /// from an action of another actor, which the caller's authority may also cancel, so that
    /// cancellation is carried out too. Every other request starts or changes work, or ends
    /// something that its connection did not offer, and is dropped when its peer cannot take the
    /// answer.
    fn only_ends_work(method: Method) -> bool {
        method == Method::ActionCancel
    }

    /// What a try that found the boundary held comes to: the peer has gone, or it is there and the
    /// request waits.
    fn after_a_failed_try<T>(state: &ConnectionState) -> Tried<T> {
        if state.peer_has_gone() {
            Tried::PeerGone
        } else {
            Tried::Held
        }
    }

    /// One try of a presentation: takes the dispatch boundary when it is free and decides the
    /// token under it, and otherwise asks whether the peer has gone. It holds nothing when it
    /// returns.
    fn present_once(
        &self,
        state: &mut ConnectionState,
        nonce: &Nonce256,
        token: &kr_protocol::worker::ControllerGenerationToken,
    ) -> Tried<ControlFrame> {
        let Some(barrier) = self.try_boundary() else {
            #[cfg(feature = "testing")]
            {
                self.presentation_tries
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                if self.try_gate.is_armed() {
                    off_the_executor(|| self.try_gate.park());
                }
            }
            return Self::after_a_failed_try(state);
        };
        // Only the decision can wait, for the authority record and for the journal, so only it
        // leaves the executor: a try that finds the boundary held asks the system and returns.
        off_the_executor(|| {
            #[cfg(feature = "testing")]
            self.wait_inside_presentation(state);
            // Asked again now that the boundary is held, before anything is taken, replaced or
            // fenced for this presentation: a peer that went since the last try is not answered.
            // This narrows the window and cannot close it, since a peer can go at any time after
            // the question.
            if state.peer_has_gone() {
                return Tried::PeerGone;
            }
            Tried::Done(self.accept_generation(state, nonce, token, &barrier))
        })
    }

    /// One try of a mutation: takes the dispatch boundary when it is free and deals with the
    /// request under it, and otherwise asks whether the peer has gone. It holds nothing when it
    /// returns. A request that only ends work asks nothing of the peer.
    fn receipt_once(
        &self,
        state: &mut ConnectionState,
        mutation: &MutationRequest,
        method: Method,
        entry: &'static kr_protocol::authority::MethodEntry,
        caller: &Caller,
        freshness: Freshness,
    ) -> Tried<Result<Answered>> {
        // A request that only ends work is not dropped for its peer's end: it waits for the
        // boundary for as long as that takes, and is carried out.
        let ends_work = Self::only_ends_work(method);
        let Some(barrier) = self.try_boundary() else {
            return if ends_work {
                Tried::Held
            } else {
                Self::after_a_failed_try(state)
            };
        };
        // The wait for the session and the commits are the body's, so only the body leaves the
        // executor.
        off_the_executor(|| {
            #[cfg(feature = "testing")]
            self.wait_before_the_look(state);
            // Asked again now that the boundary is held, before anything is read or written for
            // this request: a peer that went since the last try is not answered, and no receipt,
            // effect or answer is made for it. This narrows the window and cannot close it, since
            // a peer can go at any time after the question.
            if !ends_work && state.peer_has_gone() {
                return Tried::PeerGone;
            }
            Tried::Done(self.receipted(state, mutation, method, entry, caller, freshness, &barrier))
        })
    }

    /// One try of a prepared action's second pass: takes the dispatch boundary when it is free and
    /// finishes the action under it, and otherwise asks whether the peer has gone. It holds nothing
    /// when it returns, and takes the action out of `ready` only when it finishes it.
    fn prepared_once(
        &self,
        state: &mut ConnectionState,
        ready: &mut Option<ReadyPreparation>,
    ) -> Tried<(PendingPreparation, Result<Answered>)> {
        let Some(barrier) = self.try_boundary() else {
            return Self::after_a_failed_try(state);
        };
        off_the_executor(|| {
            #[cfg(feature = "testing")]
            self.wait_before_the_look(state);
            // Asked again now that the boundary is held, before the action's receipt is read or
            // changed: a peer that went since the last try is not answered, and the action is
            // rejected by the caller of this try, not dispatched.
            if state.peer_has_gone() {
                return Tried::PeerGone;
            }
            let ReadyPreparation {
                pending,
                preparation,
            } = ready
                .take()
                .expect("an action is held until it is finished");
            let finished = self.continue_prepared(state, &pending, preparation, &barrier);
            Tried::Done((pending, finished))
        })
    }

    fn accept_generation(
        &self,
        state: &mut ConnectionState,
        nonce: &Nonce256,
        token: &kr_protocol::worker::ControllerGenerationToken,
        _barrier: &DispatchGuard<'_>,
    ) -> ControlFrame {
        // One lock for the whole decision. Reading the accepted generation, checking the token
        // against it and installing the new generation with the connection that presented it
        // happen without a window in between, so two tokens cannot interleave and leave the
        // generation behind the connection that is bound to it.
        let mut authority = self
            .authority
            .lock()
            .expect("the authority lock is not poisoned");
        let acceptance = GenerationAcceptance {
            controller_public_key: self.controller_public_key,
            environment_id: self.environment_id,
            boot_identity: self.boot_identity.clone(),
            accepted_generation: authority.accepted_generation,
        };
        match check_generation_token(&acceptance, nonce, token) {
            Ok(()) => {
                // A token for a higher generation replaces the authority, so the connection that
                // held it and every proxy of it are fenced together. Anything a previous generation
                // opened stops being served, whatever it was for.
                let superseded = authority
                    .accepted_generation
                    .is_none_or(|accepted| token.generation.get() > accepted.get());
                // Inside one generation a role goes to the connection whose hello this worker
                // answered last, and not to the one whose presentation was decided last: a
                // connection the daemon gave up on can still be waiting for the boundary when a
                // newer one has been accepted. A higher generation
                // is not ordered by this: it takes every role at once, and the records begin again
                // with it. Nothing is changed before this is decided, and the token has been
                // authenticated by now, so a connection that proved nothing moves no record.
                if !superseded
                    && authority
                        .orders
                        .highest(state.facts.controller_role)
                        .is_some_and(|accepted| state.generation_order < accepted)
                {
                    drop(authority);
                    return failure(
                        RequestId::new(0),
                        &WorkerError::GenerationFenced {
                            detail: LATER_CONNECTION_HOLDS_AUTHORITY.to_owned(),
                        }
                        .to_protocol_error(),
                    );
                }
                let mut fenced = Vec::new();
                if superseded {
                    authority.orders = AcceptedOrders::default();
                    // What was acknowledged to the generation that is replaced is no
                    // acknowledgement to the one that replaces it.
                    authority.acknowledged = None;
                    fenced.extend(authority.bound_connection.take());
                    fenced.extend(std::mem::take(&mut authority.proxy_connections));
                    fenced.extend(std::mem::take(&mut authority.input_connections));
                    fenced.extend(authority.attention_connection.take());
                    fenced.extend(authority.descriptions_connection.take());
                    fenced.extend(authority.checks_connection.take());
                    fenced.extend(authority.offer_connection.take());
                }
                authority.accepted_generation = Some(token.generation);
                authority
                    .orders
                    .accept(state.facts.controller_role, state.generation_order);
                // A bound that carries a lease does not outlive the daemon that held the lease.
                let lease_taken = self.gate.generation_accepted(token.generation);
                match state.facts.controller_role {
                    // Installing this connection fences whatever held the authority before it,
                    // including an earlier connection of the same generation.
                    ControllerConnectionRole::Authority => {
                        if let Some(previous) = authority
                            .bound_connection
                            .replace(state.facts.connection_id)
                            && previous != state.facts.connection_id
                            && !fenced.contains(&previous)
                        {
                            fenced.push(previous);
                        }
                    }
                    // A proxy takes no authority binding, so it displaces nothing: it serves one
                    // caller the daemon authenticated, and the daemon's own connection goes on
                    // holding the authority.
                    ControllerConnectionRole::Proxy => {
                        authority
                            .proxy_connections
                            .insert(state.facts.connection_id);
                    }
                    // The daemon reads this session's attention sources over one connection, so
                    // a newer one replaces the one before it, whose held request goes with it.
                    // It becomes the privacy fence's current connection in the same step, and
                    // the statement of the fence it carries first goes out after the acceptance.
                    ControllerConnectionRole::Attention => {
                        if let Some(previous) = authority
                            .attention_connection
                            .replace(state.facts.connection_id)
                            && previous != state.facts.connection_id
                            && !fenced.contains(&previous)
                        {
                            fenced.push(previous);
                        }
                        state.pending_statement = Some(self.attention_fence.began(
                            state.facts.connection_id,
                            token.generation.get(),
                            || self.journal_generation(),
                        ));
                    }
                    // The daemon reads this session's description facts over one connection, so
                    // a newer one replaces the one before it, whose held request goes with it.
                    ControllerConnectionRole::Descriptions => {
                        if let Some(previous) = authority
                            .descriptions_connection
                            .replace(state.facts.connection_id)
                            && previous != state.facts.connection_id
                            && !fenced.contains(&previous)
                        {
                            fenced.push(previous);
                        }
                    }
                    // The daemon asks for the disclosed checks over one connection, so a newer one
                    // replaces the one before it.
                    ControllerConnectionRole::Checks => {
                        if let Some(previous) = authority
                            .checks_connection
                            .replace(state.facts.connection_id)
                            && previous != state.facts.connection_id
                            && !fenced.contains(&previous)
                        {
                            fenced.push(previous);
                        }
                    }
                    // The daemon asks about the files offered in this session over one connection
                    // of its own, so a newer one replaces the one before it. It takes no
                    // authority binding: a time-out on it closes this link and no other.
                    ControllerConnectionRole::Offer => {
                        if let Some(previous) = authority
                            .offer_connection
                            .replace(state.facts.connection_id)
                            && previous != state.facts.connection_id
                            && !fenced.contains(&previous)
                        {
                            fenced.push(previous);
                        }
                    }
                    // A lane takes no authority binding either. It is bound to an attachment by
                    // its first frame, and its frames are fenced by the lease, not by this set
                    // alone.
                    ControllerConnectionRole::ProxyInput => {
                        authority
                            .input_connections
                            .insert(state.facts.connection_id);
                    }
                }
                drop(authority);
                // Refusing a fenced connection's next request is not enough on its own: a
                // subscription it already started would keep delivering this session's output down
                // a connection whose authority has been withdrawn. Withdrawing the registration
                // ends that connection, which takes its delivery task and its attachments with it.
                for previous in &fenced {
                    self.withdraw(*previous);
                }
                if lease_taken {
                    self.withdraw_local_connections();
                }
                state.facts.controller = true;
                state.facts.generation = Some(token.generation);
                ControlFrame::GenerationAccepted(kr_protocol::worker::GenerationAccepted {
                    generation: token.generation,
                    fenced_previous: !fenced.is_empty(),
                })
            }
            Err(error) => {
                drop(authority);
                failure(
                    RequestId::new(0),
                    &ProtocolError::new(ErrorCode::PermissionDenied, error.to_string()),
                )
            }
        }
    }

    /// Takes the control daemon's statement of what this session's local owner may do.
    ///
    /// Only the daemon's authority connection speaks for it, as only it announces an authority
    /// revision, and the generation proof comes first. A statement that takes access away, a move
    /// to `Closed` or to an earlier end, withdraws the local connections that hold something, so
    /// a held input lease is released and input already queued is discarded.
    ///
    /// What the statement completes is what it captures here, in the one hold of the authority
    /// lock that changes the gate: the restriction count it is of, and the withdrawal that count
    /// owes. A later statement captures its own, in its own hold of the lock, and no statement
    /// completes more than it captured.
    fn accept_local_access(
        &self,
        state: &ConnectionState,
        access: kr_protocol::worker::LocalAccess,
    ) -> (ControlFrame, Option<Captured>) {
        if state.facts.client_kind != LocalClientKind::Controller
            || state.facts.controller_role != ControllerConnectionRole::Authority
        {
            return (
                failure(
                    RequestId::new(0),
                    &ProtocolError::new(
                        ErrorCode::PermissionDenied,
                        "only the control daemon's authority connection says what the local \
                         owner may do",
                    ),
                ),
                None,
            );
        }
        // Held across the check and the application, and across nothing else: the generation the
        // statement is of is the one the connection proved, a newer one is installed under this
        // same lock, and so a statement of a superseded daemon that passed the check cannot be
        // applied after the newer daemon's. The withdrawal itself takes each connection's writer,
        // so it runs after the lock is let go; that it is owed is recorded before.
        let (applied, ceiling) = {
            let authority = self
                .authority
                .lock()
                .expect("the authority lock is not poisoned");
            if let Err(error) = Self::check_bound(&state.facts, &authority) {
                return (failure(RequestId::new(0), &error.to_protocol_error()), None);
            }
            let Some(generation) = state.facts.generation else {
                return (
                    failure(
                        RequestId::new(0),
                        &ProtocolError::new(
                            ErrorCode::PermissionDenied,
                            "this connection has not proved a controller generation",
                        ),
                    ),
                    None,
                );
            };
            let applied = self.gate.apply(generation, access);
            // Every change of the gate is made under this lock, so the count read here is the one
            // this statement's change left: the restrictions it is of, and no later one.
            let ceiling = self.gate.restrictions();
            if matches!(
                applied,
                crate::local_gate::Applied::Accepted { tightened: true }
            ) {
                // Owed before the lock goes, so that no statement that comes after this change,
                // a repeat on a replacement connection or a newer daemon's first, can read the
                // gate without reading the withdrawal it owes.
                self.withdrawals_owed
                    .fetch_max(ceiling, std::sync::atomic::Ordering::SeqCst);
            }
            (applied, ceiling)
        };
        #[cfg(feature = "testing")]
        self.after_the_gate_change_stall.stand();
        // Counted once the gate has changed, before anything waits: the hold of the dispatch
        // boundary that is in place now is the last one that can have checked a local request
        // under the earlier statement, so it is the one the acknowledgement waits for. A holder
        // that takes the boundary between the change and this count checks under the new
        // statement and is waited for too, which is one hold more and never a later one again.
        let after = self.dispatch.releases();
        let captured = Captured { after, ceiling };
        match applied {
            crate::local_gate::Applied::Accepted { .. } => (
                ControlFrame::LocalAccessAck(kr_protocol::worker::LocalAccessAck {
                    sequence: access.sequence,
                }),
                Some(captured),
            ),
            crate::local_gate::Applied::Stale { held } => (
                ControlFrame::LocalAccessAck(kr_protocol::worker::LocalAccessAck {
                    sequence: U64::new(held),
                }),
                Some(captured),
            ),
            crate::local_gate::Applied::Conflict => (
                failure(
                    RequestId::new(0),
                    &ProtocolError::new(
                        ErrorCode::InvalidArgument,
                        "a statement of what the local owner may do repeats a sequence with \
                         another content",
                    ),
                ),
                None,
            ),
        }
    }

    /// Waits for the hold of the dispatch boundary that was in place when `after` releases had
    /// been counted, and for no more than the one that follows it: a holder that took the
    /// boundary between the change and the count can be the one waited for.
    ///
    /// A mutation checks the local owner's access inside the boundary and applies its effect inside
    /// the same hold, so once the hold that can have checked under the earlier statement has
    /// ended, every effect of such a check is in the session. The wait is made of tries and holds
    /// nothing: it ends when the count has moved past `after`, which the guard of the hold raises
    /// before it lets go, or when a try finds the boundary free. A holder that takes the boundary
    /// later checks under the new statement; waiting for it is safe, and is never more than one
    /// hold.
    async fn wait_for_the_hold(&self, after: u64) {
        let mut pause = BOUNDARY_FIRST_RETRY;
        loop {
            let released = self.dispatch.released();
            tokio::pin!(released);
            if self.dispatch.releases() > after || self.try_boundary().is_some() {
                return;
            }
            tokio::select! {
                () = &mut released => {}
                () = tokio::time::sleep(pause) => {
                    pause = (pause * 2).min(BOUNDARY_RETRY_CAP);
                }
            }
        }
    }

    /// The restriction count, at most `ceiling`, whose withdrawal is owed and not yet done, or
    /// nothing when every withdrawal that `ceiling` covers is done. Reads two counters and holds
    /// no lock.
    fn withdrawal_owed_up_to(&self, ceiling: u64) -> Option<u64> {
        let owed = self
            .withdrawals_owed
            .load(std::sync::atomic::Ordering::SeqCst)
            .min(ceiling);
        (self
            .withdrawals_done
            .load(std::sync::atomic::Ordering::SeqCst)
            < owed)
            .then_some(owed)
    }

    /// Answers a statement of what the local owner may do only when no withdrawal it owes, or an
    /// earlier statement owes, is pending: where one is owed it waits for the hold in place when
    /// the gate changed, runs the withdrawal that is owed itself, and waits for the detaches that
    /// exist once that withdrawal is run. Nothing rests on the task of the statement that owed it.
    ///
    /// A statement that owes nothing does not wait for the hold: a repeat of the statement the
    /// worker holds, a first statement and a statement that gives access have no withdrawal for a
    /// hold to end. The daemon sends a statement ahead of each announcement of a revision, and an
    /// announcement that meets a held boundary is refused so that the daemon asks again over the
    /// same link; a statement that waited would keep that link until the daemon's bound ran out,
    /// and the announcement would not be made.
    ///
    /// Whether a withdrawal is owed is read from two counters that no lock guards: once before the
    /// wait, to tell whether to wait, and again at each pass of the loop that runs the withdrawal.
    /// The count owed is raised only inside the hold of the authority lock that changes the gate,
    /// to the count that hold captured, so the first reading, made after this statement's own hold
    /// of that lock, sees what every earlier tightening statement owed. The reading is capped at
    /// this statement's `ceiling`, so a restriction that a later statement made is never read as
    /// this one's.
    ///
    /// The capped reading can rise while the statement runs. A presentation that takes the lease
    /// raises the restriction count and not the count owed, since it withdraws inside its own
    /// hold, so a statement made after it has a `ceiling` above what is owed; when a later
    /// tightening statement raises the count owed, this reading rises to the `ceiling`. The cost is
    /// one wait for a hold, by a statement that owes nothing, and one sweep that the presentation's
    /// hold already made; that sweep can set the latch under an attach in flight that checked under
    /// this statement, and that attach then ends unknown rather than applied. No withdrawal that
    /// the `ceiling` covers is missed: an earlier statement records what it owes before this
    /// statement's hold, and a presentation withdraws inside its own.
    ///
    /// The statement completes what it captured and no more: the withdrawal it runs, and the mark
    /// that says it is done, stop at the restriction count it was made under. A restriction a later
    /// statement made is that statement's to complete, after the hold that statement waits for;
    /// marking it done here would let it be answered with no sweep after a checked attach has
    /// landed.
    ///
    /// The detaches it waits for are fixed too: the tickets that exist when its sweeps have ended.
    /// A connection that ends after that takes a ticket the statement does not wait for, since what
    /// that connection attached it attached under the statement that is in force.
    async fn after_a_statement(&self, captured: Captured, answer: ControlFrame) -> ControlFrame {
        #[cfg(feature = "testing")]
        let _waiting = WaitingCount::begin(&self.statements_waiting);
        if self.withdrawal_owed_up_to(captured.ceiling).is_some() {
            self.wait_for_the_hold(captured.after).await;
        }
        #[cfg(feature = "testing")]
        self.after_the_hold_stall.stand();
        while let Some(owed) = self.withdrawal_owed_up_to(captured.ceiling) {
            off_the_executor(|| self.withdraw_local_connections());
            self.withdrawals_done
                .fetch_max(owed, std::sync::atomic::Ordering::SeqCst);
        }
        let limit = self.detach_tickets.limit();
        while self.detach_tickets.pending_below(limit) {
            #[cfg(feature = "testing")]
            self.detach_waits
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            tokio::time::sleep(BOUNDARY_FIRST_RETRY).await;
        }
        answer
    }

    /// Withdraws one local connection that its own writer found restricted, after the hold of the
    /// dispatch boundary that was in place when the writer asked.
    ///
    /// The writer asks from a frame it is not allowed to write, which is after the gate changed,
    /// and a mutation that checked before the change may still be applying its attach: the
    /// withdrawal waits for that hold, so the attach ends as applied and the withdrawal then takes
    /// its attachment back. A withdrawal that ran now would set the latch under the attach, which
    /// the push would refuse after its marker, with an `Unknown` receipt. It holds no lock while
    /// it waits.
    async fn withdraw_after_the_hold(&self, connection_id: ConnectionId) {
        let after = self.dispatch.releases();
        #[cfg(feature = "testing")]
        let _waiting = WaitingCount::begin(&self.statements_waiting);
        self.wait_for_the_hold(after).await;
        off_the_executor(|| self.withdraw(connection_id));
    }

    /// Withdraws every local connection that holds an attachment or a subscription.
    ///
    /// The authority lock is not held: a withdrawal takes each connection's writer. The connection
    /// registry is let go before any connection's lists or delivery slot are looked at, because a
    /// delivery's start takes a slot and then the registry, the other way round.
    fn withdraw_local_connections(&self) {
        let connections: Vec<(ConnectionId, Registration)> = self
            .admitted
            .lock()
            .expect("the connection registry is not poisoned")
            .iter()
            .map(|(connection_id, registration)| (*connection_id, registration.clone()))
            .collect();
        let holding: Vec<ConnectionId> = connections
            .into_iter()
            .filter(|(_, registration)| {
                registration.local_and_holding(|| {
                    #[cfg(feature = "testing")]
                    self.withdrawal_look_stall.stand();
                })
            })
            .map(|(connection_id, _)| connection_id)
            .collect();
        for connection_id in holding {
            self.withdraw(connection_id);
        }
    }

    /// Installs the authority revision the controller now holds, and fences what it removes.
    ///
    /// A revision is not a number to store. Section 9 makes a revocation complete only once every
    /// worker that could still act under the removed authority has stopped being able to, so
    /// installing one rejects every intent this worker has admitted and not yet dispatched. An
    /// intent past its dispatch marker cannot be taken back from here, and is not claimed to be.
    ///
    /// The whole sequence runs inside the dispatch barrier, so a mutation cannot be admitted under
    /// the old revision after this has begun and before it finishes. That is also what makes the
    /// fence's two answers two answers: it reads an action either before its dispatch marker, and
    /// rejects it, or after, and names it, never between the acceptance and the marker.
    ///
    /// The boundary is taken without waiting. A fence that queued for it would hold this
    /// connection, and on a host with few threads it would hold one the dispatch it is waiting for
    /// may need. Section 9 says what to do instead: a revocation a worker has not acknowledged is
    /// `pending`, and the daemon announces again. So a dispatch in flight is answered with a
    /// refusal that says to come back, which is exactly what `pending` means.
    fn acknowledge_revision(
        &self,
        state: &ConnectionState,
        notice: &kr_protocol::worker::AuthorityRevisionNotice,
    ) -> ControlFrame {
        // Who is asking, before anything at all is recorded or read. A revocation is what this
        // answers, so a caller the revocation might be *about* must not be able to satisfy it, and
        // must not be able to leave this worker holding a revision to fence on its own either. A
        // proxy connection is not that caller: it carries a device's requests and holds none of
        // this environment's authority.
        if state.facts.client_kind != LocalClientKind::Controller
            || state.facts.controller_role != ControllerConnectionRole::Authority
        {
            return failure(
                RequestId::new(0),
                &ProtocolError::new(
                    ErrorCode::PermissionDenied,
                    "only the control daemon's authority connection announces an authority \
                     revision",
                ),
            );
        }
        if let Err(error) = self.check_authority(&state.facts) {
            return failure(RequestId::new(0), &error.to_protocol_error());
        }
        if notice.environment_id != self.environment_id {
            return failure(
                RequestId::new(0),
                &ProtocolError::new(
                    ErrorCode::PermissionDenied,
                    "this worker belongs to another environment",
                ),
            );
        }
        #[cfg(feature = "testing")]
        let _held_by_a_test = self.hold_the_boundary_for_this_announcement();
        let Ok(barrier) = self.try_take_boundary() else {
            #[cfg(feature = "testing")]
            self.refused_for_the_boundary
                .send_modify(|refusals| *refusals += 1);
            // Recorded so the fence happens whether or not the daemon ever announces again: the
            // host's own maintenance runs it inside the same boundary, and the next announcement
            // then finds it done. A refusal that left nothing behind would make progress depend on
            // a caller.
            //
            // The binding is checked again as part of recording it, under one lock. This is the
            // path where a replacement can overtake the caller: it is here because the dispatch
            // boundary is *not* held, and installing a generation takes that boundary before it
            // changes the binding. So the check above can have been true and stopped being true,
            // and work recorded after that would be work left behind by a connection this worker
            // has stopped answering to.
            if let Err(error) = self.owe_fence(state, notice) {
                return failure(RequestId::new(0), &error.to_protocol_error());
            }
            return failure(
                RequestId::new(0),
                &ProtocolError::new(
                    ErrorCode::ResourceUnavailable,
                    "this worker is inside a dispatch transition, so the revocation is pending \
                     for it until the announcement is made again",
                ),
            );
        };
        self.announced_inside_boundary();
        // The boundary is held now, and a replacement cannot arrive while it is: installing a
        // generation takes this same boundary before it changes the binding. The binding is looked
        // at again anyway, so that what follows depends on a check made here rather than on that
        // ordering holding somewhere else.
        if let Err(error) = self.check_authority(&state.facts) {
            return failure(RequestId::new(0), &error.to_protocol_error());
        }
        // How many names of this revision's evidence the daemon already has. A first announcement
        // asks for the first page; a later one asks for what the previous answer said remained.
        let page_from = usize::try_from(notice.evidence_from).unwrap_or(usize::MAX);
        let held = self.runtime.input().lock().revision();
        // Revisions are ordered and only the host issues them, so an older one never replaces a
        // newer one that has already been acknowledged.
        if held.is_some_and(|held| held.get() >= notice.revision.get()) {
            // The fence for this revision has already run, and its names are in the journal. This
            // answer is a page of them: an acknowledgement lost on the way back is the ordinary
            // case, section 9 requires the actions the fence could not take back to be named in
            // the *result*, and a page that carried nothing would lose them for good.
            // The revision the *request* names, not whatever this worker has installed since: a
            // continuation offset belongs to the list it was issued against, and applying it to a
            // newer revision's list would skip that list's beginning.
            let reply = self.evidence_reply(state, notice.revision, page_from);
            return self.acknowledged(state, notice.revision, reply);
        }
        // A named reach describes the revisions after its `since`, so it is trusted only when this
        // worker has fenced every revision up to that one. Otherwise a revision it missed, or one
        // it was refused for its boundary, withdrew authority this notice says nothing about.
        // What it was refused for its boundary it holds the reach of, and joins to this notice's,
        // so a notice that begins after those revisions still describes all of them. That includes
        // a notice that repeats the newest revision it was refused: the daemon keeps the reaches of
        // fewer revisions than a worker can have been refused, and the worker keeps them all.
        let joined = {
            let authority = self
                .authority
                .lock()
                .expect("the authority lock is not poisoned");
            match &authority.owed {
                Some(owed) if owed.revision.get() <= notice.revision.get() => {
                    owed.reach.then(owed.revision, &notice.reach)
                }
                _ => notice.reach.clone(),
            }
        };
        let reach = joined.applied_by_a_worker_at(held, notice.revision);
        if let Err(error) = self.fence(notice.revision, reach, &barrier) {
            // The acknowledgement is what the daemon waits on before it calls a revocation
            // complete. Reporting success while the fence did not finish would answer it wrongly;
            // what the pass did name is in the journal under this revision, so the next
            // announcement names it as well as whatever the next pass reaches.
            return failure(RequestId::new(0), &error.to_protocol_error());
        }
        let reply = self.evidence_reply(state, notice.revision, page_from);
        self.acknowledged(state, notice.revision, reply)
    }

    /// Records that this worker has acknowledged `revision` to the generation this connection
    /// proved, when `reply` is the acknowledgement, and returns `reply`.
    ///
    /// Only an acknowledgement counts: a reply that is a failure told the daemon nothing it can
    /// renew a lease on. The value only rises within a generation.
    fn acknowledged(
        &self,
        state: &ConnectionState,
        revision: kr_protocol::ids::AuthorityRevision,
        reply: ControlFrame,
    ) -> ControlFrame {
        if matches!(reply, ControlFrame::AuthorityRevisionAck(_))
            && let Some(generation) = state.facts.generation
        {
            let mut authority = self
                .authority
                .lock()
                .expect("the authority lock is not poisoned");
            authority.acknowledged = Some(match authority.acknowledged {
                Some((held_for, held)) if held_for == generation => {
                    (generation, held.max(revision))
                }
                _ => (generation, revision),
            });
        }
        reply
    }

    /// Fences this session for one revision, and records that it ran.
    ///
    /// The caller holds the dispatch boundary. Both callers do: the announcement, which answers
    /// with a page of what this produced, and the host's own maintenance, which runs a fence the
    /// announcement could not. `reach` says whose input the pass takes: the callers a revision
    /// named, or every caller under a grant.
    ///
    /// The session is held from the pass until the revision is installed, because the two fences
    /// and the installation are one step: input that got past the fence and into the queue while
    /// the revision was going in would otherwise still be written to the application after the
    /// revocation had been called complete.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::JournalUnavailable`] when the pass could not finish. What it did
    /// name is in the journal, and the boundary it started from is not moved, so the next pass
    /// looks at everything this one was looking at.
    fn fence(
        &self,
        revision: kr_protocol::ids::AuthorityRevision,
        reach: &kr_protocol::worker::RevisionReach,
        _barrier: &DispatchGuard<'_>,
    ) -> Result<()> {
        let ran_at = kr_ipc::now_ms();
        // Which controller this host answers to, because what a *previous* one collected is not
        // something the current one holds: a revocation's names are finished with when the daemon
        // that has to name them has taken them.
        let generation = {
            let authority = self
                .authority
                .lock()
                .expect("the authority lock is not poisoned");
            authority
                .accepted_generation
                .map_or(0, kr_protocol::ids::ControllerGeneration::get)
        };
        let mut session = self.runtime.session();
        let outcome = match session.journal_mut() {
            // Where the previous fence got to is the journal's own record rather than this
            // process's memory: a restarted worker that started from nothing would name the
            // session's whole history.
            Some(journal) => {
                let since = journal.fence_boundary()?;
                journal
                    .fence_for_revocation(
                        revision.get(),
                        Some(ProtocolError::new(
                            ErrorCode::PermissionDenied,
                            format!(
                                "the authority this action was admitted under was revoked at \
                                 revision {revision}"
                            ),
                        )),
                        ran_at,
                        since,
                        generation,
                    )
                    .1
            }
            // Without a journal there is no admitted intent to fence, because no ordinary
            // mutation is admitted at all, and no event order to have a position in.
            None => Ok(0),
        };
        outcome?;
        #[cfg(feature = "testing")]
        self.fence_stall.stand();
        // The lease of every caller the revision reaches, and the revision itself, in one hold of
        // the input domain: no keystroke is accepted between the lease going and the revision that
        // took it, and none validated under an earlier revision is accepted after.
        session.fence_granted_input(GrantedInput::Within(reach), Some(revision));
        // What the release queued for the terminal's writer, the notice that closes a paste the
        // lease left open and the replies its end lets out, goes now and not with whatever writes
        // next.
        self.runtime.flush_input();
        drop(session);
        let mut authority = self
            .authority
            .lock()
            .expect("the authority lock is not poisoned");
        // Only work this fence covered. A newer announcement can have arrived while this pass ran,
        // and clearing that would leave the maintenance with nothing to do and the newer
        // revocation waiting on a caller.
        if authority
            .owed
            .as_ref()
            .is_some_and(|owed| owed.revision.get() <= revision.get())
        {
            authority.owed = None;
        }
        Ok(())
    }

    /// Runs a fence this worker was told about while it was dispatching something.
    ///
    /// The caller holds the dispatch boundary. A failure is left recorded rather than reported: the
    /// revision stays owed, and the next tick tries again.
    fn fence_what_is_owed(&self, barrier: &DispatchGuard<'_>) {
        let owed = {
            let held = self.runtime.input().lock().revision();
            let authority = self
                .authority
                .lock()
                .expect("the authority lock is not poisoned");
            authority
                .owed
                .clone()
                .filter(|owed| held.is_none_or(|held| held.get() < owed.revision.get()))
                .map(|owed| (owed, held))
        };
        if let Some((owed, held)) = owed {
            // The reach it was refused with is applied as an announcement's is, to the revisions
            // this worker has not fenced: one that does not join up with what it has fenced is
            // the whole host's.
            let reach = owed.reach.applied_by_a_worker_at(held, owed.revision);
            let _ = self.fence(owed.revision, reach, barrier);
        }
    }

    /// Answers an announcement with one page of a revocation's fence evidence.
    ///
    /// A journal this host cannot read has no evidence to page through, and says so by carrying
    /// none: absent evidence is not empty evidence, and the daemon reads the difference.
    ///
    /// Where the announcement asks from is also what it says it already holds, and that is written
    /// down before the page is read, against the generation that said it: a revocation's names are
    /// kept until the daemon has taken them, and this is the only thing that tells this worker it
    /// has. A replacement controller holds none of what its predecessor took, and the record says
    /// so, because it belongs to a generation rather than to the environment.
    fn evidence_reply(
        &self,
        state: &ConnectionState,
        revision: kr_protocol::ids::AuthorityRevision,
        from: usize,
    ) -> ControlFrame {
        let session_id = self.runtime.session().id();
        let generation = state
            .facts
            .generation
            .map_or(0, kr_protocol::ids::ControllerGeneration::get);
        #[cfg(feature = "testing")]
        {
            if from > 0
                && let Some(delay) = *self
                    .evidence_continuation_delay
                    .lock()
                    .expect("the delay is not poisoned")
            {
                std::thread::sleep(delay);
            }
            if self
                .evidence_forgotten
                .lock()
                .expect("the set is not poisoned")
                .contains(&revision.get())
            {
                return ControlFrame::AuthorityRevisionAck(
                    kr_protocol::worker::AuthorityRevisionAck {
                        session_id,
                        revision,
                        fence: None,
                    },
                );
            }
        }
        let page = {
            let session = self.runtime.session();
            session.journal().map(|journal| {
                // Whether this journal can answer for the revocation at all, before anything
                // about this announcement is written down: recording what the daemon holds would
                // create the very record whose absence is the answer. Absent evidence and empty
                // evidence are different statements, and only the second may read as a fence that
                // named nothing.
                if !journal.evidence_answerable(revision.get())? {
                    return Ok(None);
                }
                journal.note_evidence_delivered(revision.get(), from as u64, generation)?;
                journal.evidence_page(revision.get(), from as u64).map(Some)
            })
        };
        let fence = match page {
            Some(Ok(page)) => page.map(|page| page.evidence()),
            Some(Err(error)) => {
                return failure(RequestId::new(0), &error.to_protocol_error());
            }
            None => None,
        };
        ControlFrame::AuthorityRevisionAck(kr_protocol::worker::AuthorityRevisionAck {
            session_id,
            revision,
            fence,
        })
    }

    /// Takes the environment's privacy generation into this session and answers where its cleanup
    /// stands.
    ///
    /// Only the control daemon's authority connection speaks for the environment's privacy record,
    /// as only it announces an authority revision. A generation that turns privacy mode on raises
    /// the attention transition first and settles it once the commit has been tried, whatever came
    /// of it, so no session text answered before the commit leaves the daemon after it. The
    /// generation the session already holds, in the state it holds it, is not committed again: its
    /// cleanup is taken again and the answer says where it stands, which is how the daemon asks
    /// again. An older generation is refused, and so is one this session cannot record.
    async fn take_privacy(
        self: &Arc<Self>,
        state: &ConnectionState,
        notice: &kr_protocol::privacy::PrivacyGenerationNotice,
    ) -> ControlFrame {
        if state.facts.client_kind != LocalClientKind::Controller
            || state.facts.controller_role != ControllerConnectionRole::Authority
        {
            return failure(
                RequestId::new(0),
                &ProtocolError::new(
                    ErrorCode::PermissionDenied,
                    "only the control daemon's authority connection tells a session its privacy \
                     generation",
                ),
            );
        }
        if let Err(error) = self.check_authority(&state.facts) {
            return failure(RequestId::new(0), &error.to_protocol_error());
        }
        if notice.environment_id != self.environment_id {
            return failure(
                RequestId::new(0),
                &ProtocolError::new(
                    ErrorCode::PermissionDenied,
                    "this worker belongs to another environment",
                ),
            );
        }
        let generation = crate::privacy::PrivacyGeneration::new(notice.generation.get());
        let held = self.runtime.session().privacy();
        let mut attention = self.attention_privacy();
        let mut semantic =
            crate::broker::semantic::SemanticPrivacy::over(Arc::clone(self.broker()));
        let mut item_addresses = crate::privacy::subsystems::ItemAddresses::over(
            Arc::clone(&self.questions),
            self.question_clock(),
        );
        let applied = if !notice.enabled {
            // A contradictory release fences reads too. Drain leases issued on the old record.
            let transition = if !held.is_enabled() && generation > held.generation() {
                Some(self.raise_privacy_transition().await)
            } else {
                None
            };
            let result = off_the_executor(|| {
                self.runtime
                    .session()
                    .disable_privacy(generation)
                    .map(|_| None)
            });
            if let Some(transition) = transition {
                transition.settle().await;
            }
            result
        } else if held.generation() == generation && held.is_enabled() {
            // Committed already, so there is no transition to raise: the cleanup is taken again.
            off_the_executor(|| {
                let mut session = self.runtime.session();
                let enabled = session.enable_privacy(
                    generation,
                    &mut [
                        &mut attention as &mut dyn crate::privacy::PrivacySubsystem,
                        &mut semantic,
                        &mut item_addresses,
                    ],
                );
                enabled.map(|_| session.deferred_discard_watch())
            })
        } else {
            let transition = self.raise_privacy_transition().await;
            // The transition can wait, and an item raised while it did is ended at the instant its
            // steps run, which no earlier reading is.
            item_addresses = crate::privacy::subsystems::ItemAddresses::over(
                Arc::clone(&self.questions),
                self.question_clock(),
            );
            let enabled = off_the_executor(|| {
                let mut session = self.runtime.session();
                let enabled = session.enable_privacy(
                    generation,
                    &mut [
                        &mut attention as &mut dyn crate::privacy::PrivacySubsystem,
                        &mut semantic,
                        &mut item_addresses,
                    ],
                );
                enabled.map(|_| session.deferred_discard_watch())
            });
            transition.settle().await;
            enabled
        };
        let watch = match applied {
            Ok(watch) => watch,
            Err(error) => return failure(RequestId::new(0), &error.to_protocol_error()),
        };
        // A discard that met a write in flight is owed. The wait is for that one write, after the
        // transition has settled and with no lock held, and for at most the bound; the second hold
        // asks only that the discard is still owed, and makes it. At the bound the write is still
        // in flight, the discard defers again, and the answer lists the history as unavailable.
        if let Some(watch) = watch {
            let bound = self.privacy_write_wait();
            let _ = off_the_executor(|| watch.wait_idle_for(bound));
            off_the_executor(|| self.runtime.session().discard_history_if_owed());
        }
        let session = self.runtime.session();
        let completion = session.reconcile_privacy(&[
            &attention as &dyn crate::privacy::PrivacySubsystem,
            &semantic,
            &item_addresses,
        ]);
        let privacy = session.privacy();
        let session_id = session.id();
        drop(session);
        ControlFrame::PrivacyGenerationAck(Box::new(kr_protocol::privacy::PrivacyGenerationAck {
            session_id,
            generation: U64::new(privacy.generation().get()),
            enabled: privacy.is_enabled(),
            completion: (&completion).into(),
        }))
    }

    /// Registers one admitted connection, and returns how it learns that it has been withdrawn.
    ///
    /// The registration is written under the authority lock, in the same critical section as the
    /// check that admitted the connection, so nothing can be admitted against authority that has
    /// already been replaced.
    fn admit(
        &self,
        connection_id: ConnectionId,
        writer: &Arc<Mutex<kr_ipc::framed::FrameWriter>>,
        writable: &Writing,
    ) -> Registration {
        let registration = Registration {
            withdrawn: Arc::new(Withdrawal::default()),
            delivery: Arc::new(Mutex::new(None)),
            attachments: Arc::new(Mutex::new(Vec::new())),
            #[cfg(feature = "testing")]
            list_waits: Arc::default(),
            writer: Arc::clone(writer),
            writable: writable.clone(),
        };
        let _authority = self
            .authority
            .lock()
            .expect("the authority lock is not poisoned");
        self.admitted
            .lock()
            .expect("the connection registry is not poisoned")
            .insert(connection_id, registration.clone());
        registration
    }

    /// Withdraws one connection's registration.
    ///
    /// Everything the withdrawal has to end is ended **here**, not left for the connection's own
    /// loop to notice. That loop may be blocked writing to a socket nobody is reading, and waiting
    /// for it would leave this session's authority in the hands of a peer that has stopped
    /// listening, for as long as it cares to:
    ///
    /// * the delivery task is aborted, so no more of this session's output is written;
    /// * the latch is set, so a write already waiting for the peer abandons what it was writing;
    /// * the attachments are detached, so the connection owns nothing of the session;
    /// * the frozen copy of any recovery it was reading is ended, so its memory goes back.
    fn withdraw(&self, connection_id: ConnectionId) {
        // The first step: every lane this connection is the parent of stops accepting, in the
        // input domain, before anything else of the withdrawal. A frame that passed an earlier
        // check and waited for the domain finds its lane cleared, so it is refused and never
        // accepted after the withdrawal began. The mark stays until the last step, so a lane that
        // binds in between starts refused as well.
        self.runtime.input().lock().close_parent(connection_id);
        self.withdraw_registration(connection_id);
        self.runtime.input().lock().parent_withdrawn(connection_id);
    }

    fn withdraw_registration(&self, connection_id: ConnectionId) {
        // The authority binding goes with the registration. A connection whose registration has
        // been withdrawn must not still be one a generation speaks through.
        self.unbind(connection_id);
        // Ticketed from before the registration leaves the registry until the last attachment is
        // detached, so that a statement's acknowledgement does not go out while this withdrawal is
        // still detaching what a restriction asked it to take back: a sweep that runs after the
        // remove finds no registration and sees only this ticket. It ends when the function does,
        // by the return below where the remove finds nothing too.
        let _ticket = self.detach_tickets.begin_one();
        let held = self
            .admitted
            .lock()
            .expect("the connection registry is not poisoned")
            .remove(&connection_id);
        let Some(registration) = held else {
            return;
        };
        #[cfg(feature = "testing")]
        self.withdrawal_gap_stall.stand();
        if let Some(task) = registration
            .delivery
            .lock()
            .expect("the delivery slot is not poisoned")
            .take()
        {
            task.abort();
        }
        {
            // The latch goes out with the writer held, which is what makes this and a write one
            // order rather than two races: a write either finished before this line or finds the
            // latch set when it takes the lock. Nothing waits for the peer while that lock is
            // held, so a peer that has stopped reading cannot hold a withdrawal up.
            let _sender = registration
                .writer
                .lock()
                .expect("the connection writer is not poisoned");
            registration.withdrawn.set();
        }
        #[cfg(feature = "testing")]
        self.withdrawal_stall.stand();
        let held = std::mem::take(
            &mut *registration
                .attachments
                .lock()
                .expect("the attachment list is not poisoned"),
        );
        for attachment_id in held {
            let mut session = self.runtime.session();
            let _ = session.detach(attachment_id, None);
            // The fence this detach moved, and any terminator it produced, reach the writer here.
            self.runtime.flush_input();
        }
        // Last, and never before the latch above. Nobody is left to read the recovery this
        // connection was paging, and a first page still being cut for it finds the latch set and
        // keeps nothing, so this cannot run before the copy it is meant to end exists.
        self.recoveries.forget(connection_id);
    }

    /// Removes one connection from whatever the accepted generation speaks through, waiting for
    /// the authority lock and for the privacy fence's own.
    fn unbind(&self, connection_id: ConnectionId) {
        {
            let mut authority = self
                .authority
                .lock()
                .expect("the authority lock is not poisoned");
            Self::unbind_entries(&mut authority, connection_id);
        }
        // And from the privacy fence, when it was the connection the fence speaks through: an
        // acknowledgement or a named generation from it no longer counts.
        #[cfg(feature = "testing")]
        let _waiting = WaitingCount::begin(&self.unbinds_waiting);
        self.attention_fence.ended(connection_id);
    }

    /// Removes one connection from the authority record and from the privacy fence when neither
    /// lock is held, and says whether all of it was done. It never waits.
    ///
    /// A false answer may follow a removal from the authority record that was made: the fence's
    /// own lock was held then. What is owed afterwards is all of [`Self::unbind`], which finds
    /// nothing to remove in what was done and does the rest.
    fn try_unbind(&self, connection_id: ConnectionId) -> bool {
        {
            let mut authority = match self.authority.try_lock() {
                Ok(authority) => authority,
                Err(std::sync::TryLockError::WouldBlock) => return false,
                Err(std::sync::TryLockError::Poisoned(_)) => {
                    panic!("the authority lock is not poisoned")
                }
            };
            Self::unbind_entries(&mut authority, connection_id);
        }
        self.attention_fence.try_ended(connection_id)
    }

    /// Takes the connection out of every place the authority record names it.
    fn unbind_entries(authority: &mut Authority, connection_id: ConnectionId) {
        if authority.bound_connection == Some(connection_id) {
            authority.bound_connection = None;
        }
        authority.proxy_connections.remove(&connection_id);
        authority.input_connections.remove(&connection_id);
        if authority.attention_connection == Some(connection_id) {
            authority.attention_connection = None;
        }
        if authority.descriptions_connection == Some(connection_id) {
            authority.descriptions_connection = None;
        }
        if authority.checks_connection == Some(connection_id) {
            authority.checks_connection = None;
        }
        if authority.offer_connection == Some(connection_id) {
            authority.offer_connection = None;
        }
    }

    /// Detaches the attachments a connection kept, each when the session is free, and owes the
    /// rest to the service at the first that finds it held. An identifier that another connection
    /// has detached already is detached again to no effect, and is owed like the others, since
    /// finding that out needs the session too.
    ///
    /// Each attachment comes with the ticket of its detach. The ticket ends when the detach is
    /// made, with the session let go first, and goes with the attachment into the entry that owes
    /// it: a ticket moves, and ends wherever it is dropped.
    fn detach_or_owe(&self, attachments: Vec<(AttachmentId, DetachTicket)>) {
        let mut rest = attachments.into_iter();
        while let Some((attachment_id, ticket)) = rest.next() {
            let Some(mut session) = self.runtime.try_session() else {
                self.clean_up_owed.session.owe_all(
                    std::iter::once((attachment_id, ticket))
                        .chain(rest)
                        .map(|(attachment_id, ticket)| SessionWork::Detach(attachment_id, ticket)),
                );
                return;
            };
            let _ = session.detach(attachment_id, None);
            // The fence this detach moved, and any terminator it produced, reach the writer here.
            self.runtime.flush_input();
            drop(session);
            drop(ticket);
        }
    }

    /// Removes a connection that has ended of its own accord.
    ///
    /// A connection whose presentation was never accepted took no place in the authority record or
    /// in the privacy fence, so it leaves nothing there and does not wait for the lock on them: a
    /// presentation that is deciding holds both while it reads the journal, and a connection that
    /// ended because its peer went would otherwise keep its place in the count of connections
    /// until that read was done.
    fn deregister(&self, connection_id: ConnectionId, presented: bool) {
        // Never waited for: a holder of the authority lock or of the fence's own keeps this
        // connection's place in the count while it works, and what is owed is done by the service
        // when the lock comes free.
        if presented && !self.try_unbind(connection_id) {
            self.clean_up_owed.authority.owe(connection_id);
        }
        let held = self
            .admitted
            .lock()
            .expect("the connection registry is not poisoned")
            .remove(&connection_id);
        if let Some(registration) = held {
            // The same order a withdrawal uses: the latch first, so a first page still being cut
            // for this connection keeps nothing, and the sweep after it.
            registration.withdrawn.set();
        }
        self.recoveries.forget(connection_id);
    }

    /// Refuses a request from a controller connection that does not hold current authority.
    ///
    /// A worker serves two kinds of caller. A local caller is authenticated by peer credentials and
    /// acts under the worker's own authority over its session. A controller acts for a generation,
    /// and a generation that has been superseded is exactly what fencing is for: the request is
    /// refused here, on the dispatch path, before anything reads its parameters.
    fn check_authority(&self, facts: &ConnectionFacts) -> Result<()> {
        if facts.client_kind != LocalClientKind::Controller {
            return Ok(());
        }
        let authority = self.lock_authority();
        Self::check_bound(facts, &authority)
    }

    /// Records the fence a refused announcement leaves behind, for a caller checked with it.
    ///
    /// The check and the record are one operation under one lock, which is what binds the deferred
    /// work to the authority that was validated. A caller that checked first and recorded
    /// afterwards could be replaced in between, and would leave this worker holding a revision to
    /// fence on behalf of a connection it no longer answers to.
    ///
    /// The highest revision wins, because an older announcement arriving late is not news, and the
    /// reaches of the revisions refused join up into one. The record carries no generation of its
    /// own: a revision is the host's own, the fence it asks for is this host's own work, and a
    /// replacement controller inherits it rather than starting again.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::GenerationFenced`] when this connection no longer holds authority,
    /// in which case nothing is recorded.
    fn owe_fence(
        &self,
        state: &ConnectionState,
        notice: &kr_protocol::worker::AuthorityRevisionNotice,
    ) -> Result<()> {
        // The authority lock is taken first and the input domain second, as at every other place
        // that holds both: this path waits for the domain while it holds the authority lock, so
        // nothing that holds the domain may wait for the authority lock.
        let mut authority = self.lock_authority();
        Self::check_bound(&state.facts, &authority)?;
        #[cfg(feature = "testing")]
        self.owe_fence_stall.stand();
        // An announcement of a revision this worker has already fenced owes nothing, and recording
        // it would join its reach, which is the whole host's for a repeat or a continuation page,
        // with the reach of the next revision it is refused for.
        if self
            .runtime
            .input()
            .lock()
            .revision()
            .is_some_and(|held| held.get() >= notice.revision.get())
        {
            return Ok(());
        }
        authority.owed = match authority.owed.take() {
            None => Some(Owed {
                revision: notice.revision,
                reach: notice.reach.clone(),
            }),
            // An older announcement arriving late is not news.
            Some(owed) if owed.revision.get() >= notice.revision.get() => Some(owed),
            Some(owed) => Some(Owed {
                revision: notice.revision,
                reach: owed.reach.then(owed.revision, &notice.reach),
            }),
        };
        Ok(())
    }

    /// The same refusal, against an authority the caller already holds the lock on.
    ///
    /// Reading the binding and acting on it under one lock is what closes the window between them.
    fn check_bound(facts: &ConnectionFacts, authority: &Authority) -> Result<()> {
        if !facts.controller {
            return Err(WorkerError::GenerationFenced {
                detail: "this connection has not proved which controller generation it speaks for"
                    .to_owned(),
            });
        }
        let bound = match facts.controller_role {
            ControllerConnectionRole::Authority => {
                authority.bound_connection == Some(facts.connection_id)
            }
            ControllerConnectionRole::Proxy => {
                authority.proxy_connections.contains(&facts.connection_id)
            }
            ControllerConnectionRole::Attention => {
                authority.attention_connection == Some(facts.connection_id)
            }
            ControllerConnectionRole::Descriptions => {
                authority.descriptions_connection == Some(facts.connection_id)
            }
            ControllerConnectionRole::Checks => {
                authority.checks_connection == Some(facts.connection_id)
            }
            ControllerConnectionRole::Offer => {
                authority.offer_connection == Some(facts.connection_id)
            }
            ControllerConnectionRole::ProxyInput => {
                authority.input_connections.contains(&facts.connection_id)
            }
        };
        if !bound {
            return Err(WorkerError::GenerationFenced {
                detail: LATER_CONNECTION_HOLDS_AUTHORITY.to_owned(),
            });
        }
        if authority.accepted_generation != facts.generation {
            return Err(WorkerError::GenerationFenced {
                detail: format!(
                    "this worker accepts generation {}",
                    authority
                        .accepted_generation
                        .map_or_else(|| "none".to_owned(), |generation| generation.to_string())
                ),
            });
        }
        Ok(())
    }

    /// Whether a local caller may use `method` now, on a host that holds its local owner to a
    /// membership lease, and until when.
    ///
    /// A connection the control daemon opened is the daemon's own and is never held here: it is
    /// decided at the daemon's door. A method the host does not hold to the lease is served
    /// whatever the lease says. Otherwise the gate decides, from the state the daemon last told.
    ///
    /// # Errors
    ///
    /// Returns the refusal of a held method.
    fn check_local_hold(
        &self,
        facts: &ConnectionFacts,
        method: Method,
    ) -> std::result::Result<Option<crate::local_gate::Allowed>, WorkerError> {
        if !Self::holds_local(facts, method) {
            return Ok(None);
        }
        // The gate's lock and, for an owner whose membership is bound, the time contract's lock
        // and the host's floor, which is read from the disk. A wait for any of those is made on a
        // thread the executor can do without, so it takes nothing from the recogniser's timer.
        off_the_executor(|| self.gate.check())
            .map(Some)
            .map_err(|refused| WorkerError::PermissionDenied {
                detail: refused.detail().to_owned(),
            })
    }

    /// Whether a method of this connection is held to the local owner's lease: a connection the
    /// control daemon opened is never held, and a method the host does not hold is served whatever
    /// the lease says.
    fn holds_local(facts: &ConnectionFacts, method: Method) -> bool {
        facts.client_kind != LocalClientKind::Controller
            && kr_protocol::method::local_hold(method) != kr_protocol::method::LocalHold::Free
    }

    /// The caller of a held method, bounded by the lease it answers to, and the gate's
    /// restriction count at this moment, which the dispatch boundary asks again.
    fn bound_by_lease(
        caller: &Caller,
        allowed: Option<crate::local_gate::Allowed>,
        restrictions: u64,
    ) -> Option<Caller> {
        let allowed = allowed?;
        let mut bounded = caller.clone();
        bounded.gate_restrictions = Some(restrictions);
        if let Some(end) = allowed.end_boot_ms {
            bounded.authority_deadline_boot_ms = Some(
                bounded
                    .authority_deadline_boot_ms
                    .map_or(end, |existing| existing.min(end)),
            );
        }
        bounded.authority_utc_deadline_ms = allowed.end_utc_ms;
        Some(bounded)
    }

    /// Asks again, inside the dispatch boundary, whether a local caller's held method may be
    /// dispatched: the gate must allow it now, and must not have been restricted since the request
    /// was admitted. A notice to `Closed` that arrived while the request waited for the boundary
    /// cannot be overtaken by it.
    ///
    /// This is the full check: it raises the host's clock floor and owes its record, and it
    /// returns what the gate allows, for the caller whose end is to be laid again from it.
    fn check_local_dispatch(
        &self,
        facts: &ConnectionFacts,
        method: Method,
        caller: &Caller,
    ) -> Result<Option<crate::local_gate::Allowed>> {
        // It takes the local gate's lock and may read the host's floor from the disk.
        crate::input_domain::assert_not_held("a check of the local owner's access");
        let allowed = self.check_local_hold(facts, method)?;
        self.check_restrictions(caller)?;
        Ok(allowed)
    }

    /// The same question as [`Self::check_local_dispatch`], asked by a pass that asks again: the
    /// gate's bound and its time ends are compared with the clocks and the floor as they stand,
    /// and nothing is raised or owed; the wall reading is noted, as every wall reading is.
    fn check_local_standing(
        &self,
        facts: &ConnectionFacts,
        method: Method,
        caller: &Caller,
    ) -> Result<()> {
        // It takes the local gate's lock and may read the host's floor from the disk.
        crate::input_domain::assert_not_held("a check of the local owner's access");
        if Self::holds_local(facts, method) {
            off_the_executor(|| self.gate.check_bound()).map_err(|refused| {
                WorkerError::PermissionDenied {
                    detail: refused.detail().to_owned(),
                }
            })?;
        }
        self.check_restrictions(caller)
    }

    /// Refuses a caller admitted under a lease that the host has restricted since.
    fn check_restrictions(&self, caller: &Caller) -> Result<()> {
        if let Some(admitted) = caller.gate_restrictions
            && self.gate.restrictions() != admitted
        {
            return Err(WorkerError::PermissionDenied {
                detail: "the host restricted what its local owner may do while this request \
                         waited, so it was not dispatched"
                    .to_owned(),
            });
        }
        Ok(())
    }

    /// The checks every request passes before its method runs, whatever the method.
    ///
    /// Returns whether the local owner's lease held the request, which the accounting for its
    /// answer needs on every way out after the lease was consulted, and either what the request
    /// goes on with or the answer that refuses it.
    fn precheck(
        &self,
        facts: &ConnectionFacts,
        request: &Request,
        caller: &Caller,
    ) -> (bool, std::result::Result<Prechecked, ControlFrame>) {
        // Every request of a local connection is recorded as waiting for its answer, before
        // anything can answer it: the writer tells a held request's answer from the answer of
        // another request of the same identifier by what was recorded here.
        if let Some(local) = facts.local.as_ref() {
            local.free_request(request.request_id);
        }
        if !facts.negotiated {
            return (false, Err(failure(request.request_id, &not_negotiated())));
        }
        if let Err(error) = self.check_authority(facts) {
            return (
                false,
                Err(failure(request.request_id, &error.to_protocol_error())),
            );
        }
        let restrictions = self.gate.restrictions();
        let allowed = match request.method.method() {
            Some(method) => match self.check_local_hold(facts, method) {
                Ok(allowed) => allowed,
                Err(error) => {
                    return (
                        false,
                        Err(failure(request.request_id, &error.to_protocol_error())),
                    );
                }
            },
            None => None,
        };
        let held = allowed.is_some();
        let bounded = Self::bound_by_lease(caller, allowed, restrictions);
        let caller = bounded.as_ref().unwrap_or(caller);
        if held && let Some(local) = facts.local.as_ref() {
            local.hold_request(request.request_id);
        }
        // A read the daemon admitted under an authority revision this worker has installed past is
        // a read whose authority has been withdrawn. It matters most for raw input, which is a
        // write that travels as a request: bytes forwarded under the old revision can still be on
        // the socket when the new one is acknowledged.
        //
        // The frames of an input lane are the one exception. A lane's `input.write` is fenced by
        // the lease epoch it names: every revocation that uses a revision names the holder and ends
        // its lease in the hold of the input domain that installs the revision, so a frame of a
        // holder that a revision reached finds its lease gone and is refused for that. The check
        // stays on every other path, `input.write` on a proxy link and every mutation among them.
        if !Self::is_input_lane_write(facts, request)
            && let Err(error) = self.check_validated_revision(caller)
        {
            return (
                held,
                Err(failure(request.request_id, &error.to_protocol_error())),
            );
        }
        let Some(method) = request.method.method() else {
            return (held, Err(failure(request.request_id, &unlisted())));
        };
        if Self::entry(method, request.method_version, caller.ingress).is_none() {
            return (held, Err(failure(request.request_id, &unlisted())));
        }
        (held, Ok(Prechecked { method, bounded }))
    }

    /// Whether a request is the `input.write` of a bound input lane.
    fn is_input_lane_write(facts: &ConnectionFacts, request: &Request) -> bool {
        facts.controller_role == ControllerConnectionRole::ProxyInput
            && request.method.method() == Some(Method::InputWrite)
    }

    fn request(
        &self,
        state: &mut ConnectionState,
        request: &Request,
        caller: &Caller,
    ) -> ControlFrame {
        let (held, prechecked) = self.precheck(&state.facts, request, caller);
        state.answering_held = held;
        let prechecked = match prechecked {
            Ok(prechecked) => prechecked,
            Err(refusal) => return refusal,
        };
        let method = prechecked.method;
        let caller = prechecked.caller(caller);
        // A read can wait for the session or for the disk behind it, and that wait is made on a
        // thread the executor can do without.
        let outcome = off_the_executor(|| match method {
            Method::SessionRead => self.session_read(&request.params, caller),
            Method::SessionCommandResult => self.session_command_result(&request.params, caller),
            Method::SessionScreenPreview => self.session_screen_preview(&request.params, caller),
            Method::EventsSnapshot => self.events_snapshot(state, &request.params, caller),
            Method::AgentInstances => self.agent_instances(state, &request.params, caller),
            Method::AgentConversation => self.agent_conversation(&request.params, caller),
            Method::ShellLaunchSurface => self.shell_launch_surface(state, &request.params, caller),
            Method::HistoryPage => self.history_page(state, &request.params, caller),
            Method::EventsSubscribe => self.events_subscribe(state, &request.params, caller),
            Method::ActionRead => self.action_read(state, caller, &request.params),
            Method::QuestionReadOwn => self.question_read_own(state, &request.params),
            Method::QuestionRead => self.question_read(state, &request.params, caller),
            Method::AgentCapabilities => self.agent_capabilities(state, &request.params),
            Method::AgentSnapshot => self.agent_snapshot(state, &request.params, caller),
            Method::AgentCommands => self.agent_commands(state, &request.params),
            Method::AgentTerminalCommands => self.agent_terminal_commands(state, &request.params),
            Method::AgentApprovalInspect => {
                self.agent_approval_inspect(state, &request.params, caller)
            }
            _ => Err(WorkerError::InvalidArgument(format!(
                "{} is not a read this worker serves",
                method.as_str()
            ))),
        });
        // Checked again, now that the read has finished. A read that passed its check and then
        // waited for the session lock can complete after the authority behind it was withdrawn,
        // and what the contract forbids is *serving* that state rather than reading it. A
        // subscription this read started is ended with the connection it belongs to.
        if let Err(error) = self.check_authority(&state.facts) {
            state.subscribed = None;
            state.restoration = None;
            // So is a semantic snapshot it continued: the part is not served, and nothing this
            // connection reads can be continued under an authority it no longer holds.
            state.semantic_snapshots = SemanticSnapshots::default();
            return failure(request.request_id, &error.to_protocol_error());
        }
        respond(request.request_id, outcome)
    }

    /// Serves one keystroke batch: an `input.write` that arrived as a request.
    ///
    /// A keystroke takes the input domain and the connection's facts and nothing else, on whatever
    /// thread it arrived on, so it is served the same way by the connection's own loop and by the
    /// task that serves keystrokes while that loop is busy with a request that waits.
    ///
    /// A read whose authority check fails after it ran also ends the subscription and the snapshot
    /// reading it started, and a keystroke cannot reach those. That is safe because the check can
    /// fail only on a controller connection, a proxy link among them, which is withdrawn when it
    /// does and never passes the check again, and because the loop takes a subscription in the pass
    /// that sets it, and a read served beside the keystroke clears its own when its check fails. A
    /// change that lets the check fail and pass again has to give a keystroke the same clearing.
    fn keystroke(&self, facts: &ConnectionFacts, request: &Request, caller: &Caller) -> Served {
        let served = self.keystroke_served(facts, request, caller);
        // Every answer on a lane goes through the lane's ordered queue. A success was queued in
        // the hold of the input domain that accepted the frame, which is what keeps the notice of
        // an ended epoch behind the answers of that epoch; a refusal is queued here.
        if let Some(lane) = facts.lane
            && !matches!(
                &served.reply,
                ControlFrame::Response(Response {
                    outcome: Outcome::Ok(_),
                    ..
                })
            )
        {
            self.runtime
                .input()
                .lock()
                .lane_answer(lane, served.reply.clone());
        }
        served
    }

    fn keystroke_served(
        &self,
        facts: &ConnectionFacts,
        request: &Request,
        caller: &Caller,
    ) -> Served {
        // When the request reached this handler. A held prefix's deadline runs from here, so
        // nothing a request waits for on its way to the input domain, the checks of a local owner's
        // access among them, is outside the deadline.
        let arrived = std::time::Instant::now();
        debug_assert_eq!(request.method.method(), Some(Method::InputWrite));
        let (held, prechecked) = self.precheck(facts, request, caller);
        let prechecked = match prechecked {
            Ok(prechecked) => prechecked,
            Err(refusal) => {
                return Served {
                    reply: refusal,
                    held,
                };
            }
        };
        let outcome = self.input_write(
            facts,
            request.request_id,
            &request.params,
            prechecked.caller(caller),
            arrived,
        );
        // Checked again, as a read's is: a keystroke that passed its check and then waited can
        // finish after the authority behind it was withdrawn. On a lane an acceptance is never
        // turned into a refusal: the answer stays `Accepted`, because the frame is in the queue
        // and its guard is held, and the next frame's check ends the lane.
        if facts.lane.is_none()
            && let Err(error) = self.check_authority(facts)
        {
            return Served {
                reply: failure(request.request_id, &error.to_protocol_error()),
                held,
            };
        }
        Served {
            reply: respond(request.request_id, outcome),
            held,
        }
    }

    /// Serves the keystroke batch a local client sent as a request.
    fn keystroke_of_a_request(&self, facts: &ConnectionFacts, request: &Request) -> Served {
        let caller = Caller::local(facts.actor_id.clone());
        self.keystroke(facts, request, &caller)
    }

    /// Runs one mutation through the receipt contract.
    ///
    /// The order is the one section 9 fixes, and every step of it matters:
    ///
    /// 1. The intent is committed before the caller is told it was accepted, so a crash does not
    ///    lose an action the caller believes the host has.
    /// 2. An exact duplicate returns the retained receipt and the retained *result*. A retried
    ///    `session.attach` therefore returns the attachment the first request allocated rather than
    ///    allocating a second one, and an identifier reused with a different payload is
    ///    `ID_CONFLICT`.
    /// 3. Authority and preconditions are revalidated inside the serial path, immediately before
    ///    the dispatch marker. Durable acceptance does not preserve authority that has since gone.
    /// 4. The dispatch marker is committed **before** the effect. A failure after it is `unknown`,
    ///    never `rejected`: nothing here can prove the effect did not happen.
    ///
    /// `forwarded` says whether the answer goes to a proxy rather than to the actor whose action
    /// it is. A proxy is told when the answer came from a retained action instead of from this
    /// worker performing one, because passing a retained result on is a read of a receipt and the
    /// daemon has an authority check to make before it does that.
    async fn mutation(
        &self,
        state: &mut ConnectionState,
        mutation: &MutationRequest,
        caller: &Caller,
        freshness: Freshness,
        forwarded: bool,
    ) -> Option<ControlFrame> {
        if let Some(local) = state.facts.local.as_ref() {
            local.free_request(mutation.request_id);
        }
        if !state.facts.negotiated {
            return Some(failure(mutation.request_id, &not_negotiated()));
        }
        if let Err(error) = self.check_authority(&state.facts) {
            return Some(failure(mutation.request_id, &error.to_protocol_error()));
        }
        let Some(method) = mutation.method.method() else {
            return Some(failure(mutation.request_id, &unlisted()));
        };
        let Some(entry) = Self::entry(method, mutation.method_version, caller.ingress) else {
            return Some(failure(mutation.request_id, &unlisted()));
        };
        let restrictions = self.gate.restrictions();
        let allowed = match self.check_local_hold(&state.facts, method) {
            Ok(allowed) => allowed,
            Err(error) => {
                return Some(failure(mutation.request_id, &error.to_protocol_error()));
            }
        };
        let bounded = Self::bound_by_lease(caller, allowed, restrictions);
        let caller = bounded.as_ref().unwrap_or(caller);
        state.answering_held = allowed.is_some();
        if allowed.is_some()
            && let Some(local) = state.facts.local.as_ref()
        {
            local.hold_request(mutation.request_id);
        }
        // The wait for the dispatch boundary is made of tries, so a request whose peer has gone
        // leaves it at once, unless it only ends work (see `only_ends_work`). The marker, the
        // effect and the outcome are commits, and the wait for the session is for whatever else
        // holds it: a thread that is in it is not one the recogniser's timer, or any other task,
        // can be run on.
        self.wait_before_the_boundary();
        #[cfg(feature = "testing")]
        let waiting = WaitingCount::begin(&self.boundary_waiting[0]);
        let waited = self
            .wait_for_the_boundary(|| {
                self.receipt_once(state, mutation, method, entry, caller, freshness)
            })
            .await;
        #[cfg(feature = "testing")]
        drop(waiting);
        let Some(dispatched) = waited else {
            // No receipt, no effect and no answer: the connection ends.
            state.ended = true;
            return None;
        };
        Some(self.answered(state, mutation, caller, forwarded, dispatched))
    }

    /// Turns what a mutation came to into the frame that answers its request.
    ///
    /// A launch, an upstream operation and an action to be prepared are not finished when the
    /// boundary ends. Each leaves what the connection's loop needs to finish it on a task of its
    /// own, and answers the request with a keepalive until then.
    fn answered(
        &self,
        state: &mut ConnectionState,
        mutation: &MutationRequest,
        caller: &Caller,
        forwarded: bool,
        dispatched: Result<Answered>,
    ) -> ControlFrame {
        let answered = match dispatched {
            Ok(Answered::Launch {
                transaction,
                receiver,
            }) => {
                // The answer is the reader's, and it arrives later. Waiting for it on this task
                // would stop the connection reading anything else: the same client's next
                // keystroke, its interrupt, its detach and its keepalive all travel on this socket.
                // So the wait, the receipt and the response leave the read loop and happen on their
                // own task, and this request is answered when the reader answers it.
                state.pending_launch = Some(PendingLaunch {
                    request_id: mutation.request_id,
                    action_id: mutation.action_id,
                    actor_id: caller.actor_id.clone(),
                    held: caller.gate_restrictions.is_some(),
                    transaction,
                    receiver,
                });
                // Nothing is written now. The connection's loop finds the pending launch, hands it
                // to a task of its own and writes nothing for this request until the reader speaks.
                return ControlFrame::Event(ControlEvent::Keepalive);
            }
            // The admission is committed and the boundary is over. The transport work is the
            // upstream's, and waiting for it on this task would stop the connection reading
            // anything else: the same client's next keystroke, its interrupt, its detach and its
            // keepalive all travel on this socket. So the wait, the receipt and the response leave
            // the read loop, exactly as a launch's do.
            Ok(Answered::Upstream {
                handoff,
                action_id,
                actor_id,
            }) => {
                state.pending_upstream = Some(PendingUpstream {
                    request_id: mutation.request_id,
                    action_id,
                    actor_id,
                    held: caller.gate_restrictions.is_some(),
                    handoff,
                });
                // Nothing is written now. The connection's loop finds the pending operation, hands
                // it to a task of its own and writes nothing for this request until the transport
                // has said what the upstream did.
                return ControlFrame::Event(ControlEvent::Keepalive);
            }
            // The one write is made and the boundary is over. What became of it is the writer's
            // word, and waiting for it on this task would stop the connection reading the same
            // client's next keystroke, its interrupt and its keepalive. So the wait, the report to
            // the daemon, the receipt and the response leave the read loop, as an upstream's do.
            Ok(Answered::Paste {
                wait,
                action_id,
                actor_id,
            }) => {
                state.pending_paste = Some(PendingPaste::new(
                    mutation.request_id,
                    action_id,
                    actor_id,
                    caller.gate_restrictions.is_some(),
                    wait,
                ));
                return ControlFrame::Event(ControlEvent::Keepalive);
            }
            // The receipt is `accepted` and the effect is yet to be prepared. The loop prepares it
            // and the action comes back through `dispatch_prepared`; nothing is written now.
            Ok(Answered::Prepare(pending)) => {
                state.pending_preparation = Some(PendingPreparation {
                    forwarded,
                    ..*pending
                });
                return ControlFrame::Event(ControlEvent::Keepalive);
            }
            other => other,
        };
        match answered {
            Ok(Answered::Performed(value)) => ControlFrame::Response(Response {
                request_id: mutation.request_id,
                outcome: Outcome::Ok(value),
            }),
            Ok(Answered::Retained(value)) => {
                let response = Response {
                    request_id: mutation.request_id,
                    outcome: Outcome::Ok(value),
                };
                if forwarded {
                    ControlFrame::RetainedResponse(Box::new(response))
                } else {
                    ControlFrame::Response(response)
                }
            }
            // An upstream operation, a launch and an action to be prepared are all answered above.
            Ok(
                Answered::Upstream { .. }
                | Answered::Launch { .. }
                | Answered::Paste { .. }
                | Answered::Prepare(_),
            ) => failure(
                mutation.request_id,
                &ProtocolError::new(
                    ErrorCode::ResourceUnavailable,
                    "the launch transaction was not resolved",
                ),
            ),
            Err(error) => failure(mutation.request_id, &error.to_protocol_error()),
        }
    }

    /// Prepares one accepted action's effect, holding nothing of this worker.
    ///
    /// The preparation is bounded by what is left of the action's accepted deadline.
    async fn prepare(&self, pending: &PendingPreparation) -> Made {
        #[cfg(feature = "testing")]
        self.preparation_stall.stand();
        let within = pending.deadline.saturating_duration_since(self.clock.now());
        // The receipt is read once more immediately before an attachment is claimed: an action
        // that was cancelled or fenced while its plan was prepared claims nothing.
        let accepted = || {
            let mut session = self.runtime.session();
            session
                .journal_mut()
                .and_then(|journal| {
                    journal
                        .read(pending.caller.actor_id.clone(), pending.mutation.action_id)
                        .ok()
                        .flatten()
                })
                .is_some_and(|receipt| {
                    receipt.state == kr_protocol::receipt::ReceiptState::Accepted
                })
        };
        match &pending.request {
            Asked::Prepare(request) => Made::Prepared(Box::new(
                self.broker.prepare(request, within, &accepted).await,
            )),
            Asked::Encode(request) => Made::Encoded(self.broker.encode(request, within).await),
            Asked::Paste(request) => {
                Made::Pasted(Box::new(self.prepare_paste(pending, request).await))
            }
        }
    }

    /// Finishes an accepted action whose effect has been prepared: the revalidation inside the
    /// boundary, the dispatch marker and the effect, as for any action, and then the answer.
    ///
    /// The wait for the boundary is made of tries, and a peer that has gone ends it: the action is
    /// rejected and not dispatched, the connection ends, and there is no answer. The result is
    /// then `None`.
    async fn dispatch_prepared(
        &self,
        state: &mut ConnectionState,
        ready: ReadyPreparation,
    ) -> Option<ControlFrame> {
        let mut held = Some(ready);
        #[cfg(feature = "testing")]
        let waiting = WaitingCount::begin(&self.boundary_waiting[1]);
        let finished = self
            .wait_for_the_boundary(|| self.prepared_once(state, &mut held))
            .await;
        #[cfg(feature = "testing")]
        drop(waiting);
        let Some((pending, dispatched)) = finished else {
            if let Some(ready) = held.take() {
                self.abandon_prepared(ready);
            }
            state.ended = true;
            return None;
        };
        Some(self.answered(
            state,
            &pending.mutation,
            &pending.caller,
            pending.forwarded,
            dispatched,
        ))
    }

    /// The second pass of an action that was accepted and prepared, inside the dispatch boundary,
    /// which the caller holds: `barrier` is the caller's guard, borrowed so that this cannot be
    /// called without a boundary, and checked first to be the guard of this service's own.
    ///
    /// Everything the first pass checked is checked again, now, inside the boundary. First what
    /// the connection holds: the authority it was admitted under. Then the action's own receipt,
    /// because an action that was cancelled or fenced while it was prepared no longer has an
    /// `accepted` one and is answered with the receipt it has. Then the revision the daemon
    /// validated the action under, and whatever any mutation is revalidated against before its
    /// marker.
    ///
    /// The receipt of a fenced action is read before the validated revision, where the first pass
    /// checks the revision first, because the answer for a forwarded caller is a retained one: the
    /// daemon holds a retained answer back from a device whose authority has moved, so the check
    /// the first pass makes here is made on the daemon's side of the link, and an action that was
    /// fenced answers with the receipt that says so.
    fn continue_prepared(
        &self,
        state: &mut ConnectionState,
        pending: &PendingPreparation,
        preparation: Made,
        barrier: &DispatchGuard<'_>,
    ) -> Result<Answered> {
        assert!(
            barrier.is_of(&self.dispatch),
            "the dispatch barrier is the one of this service"
        );
        let mutation = &pending.mutation;
        let caller = &pending.caller;
        let method = mutation.method.method().ok_or_else(|| {
            WorkerError::InvalidArgument(
                "this action's method is not one this worker serves".to_owned(),
            )
        })?;
        self.wait_inside_boundary();
        self.revalidate_time(barrier);
        if let Err(error) = self.check_authority(&state.facts) {
            return Err(self.reject_accepted(
                caller,
                mutation,
                kr_protocol::receipt::RejectionReason::Revoked,
                error,
            ));
        }
        if let Err(error) = self.check_local_dispatch(&state.facts, method, caller) {
            return Err(self.reject_accepted(
                caller,
                mutation,
                kr_protocol::receipt::RejectionReason::Revoked,
                error,
            ));
        }
        let held = {
            let mut session = self.runtime.session();
            match session.journal_mut() {
                Some(journal) => journal
                    .read(caller.actor_id.clone(), mutation.action_id)
                    .map(|receipt| receipt.map(|receipt| receipt.state)),
                None => Err(WorkerError::JournalUnavailable {
                    detail: "this session retains no receipts".to_owned(),
                }),
            }
        };
        match held {
            Ok(Some(kr_protocol::receipt::ReceiptState::Accepted)) => {}
            Ok(_) => {
                let digested = Self::as_digested(mutation, method)?;
                let digest = kr_protocol::digest::mutation_digest(&digested, &caller.actor_id)
                    .map_err(|error| WorkerError::InvalidArgument(error.to_string()))?;
                return self
                    .retained(caller, mutation, method, digest)?
                    .map(Answered::Retained)
                    .ok_or_else(|| WorkerError::PreconditionFailed {
                        detail: "the action's receipt is no longer held".to_owned(),
                    });
            }
            // A receipt that cannot be read is not one that is not `accepted`: answering with
            // what the retained record says could hand the caller an `accepted` receipt for an
            // action nothing will ever dispatch.
            Err(error) => {
                return Err(self.reject_accepted(
                    caller,
                    mutation,
                    kr_protocol::receipt::RejectionReason::AdmissionFailed,
                    error,
                ));
            }
        }
        if let Err(error) = self.check_validated_revision(caller) {
            return Err(self.reject_accepted(
                caller,
                mutation,
                kr_protocol::receipt::RejectionReason::Revoked,
                error,
            ));
        }
        let mut holding = self.runtime.trace().acquisition(Site::Mutation);
        let session = self.runtime.session();
        holding.held();
        self.dispatch_accepted(
            holding,
            session,
            state,
            mutation,
            method,
            caller,
            pending.deadline,
            true,
            None,
            false,
            Some(preparation),
            barrier,
        )
    }

    /// Gives up an accepted action whose connection ended before it could be dispatched.
    fn abandon_prepared(&self, ready: ReadyPreparation) {
        self.abandon_pending(&ready.pending);
    }

    /// Rejects an accepted action nothing is left to dispatch, and waits for nothing.
    ///
    /// Every end of a connection that held an accepted action comes here: the loop's look at a
    /// peer that has gone, a preparation whose connection ended, and the clean-up. The rejection is
    /// owed to the service, whose owner makes it when the session is free, reads the receipt and
    /// commits the change: the connection's path takes no lock and touches no storage. The receipt
    /// stays `accepted` until then, and counts as outstanding for its actor. A client that stays is
    /// answered with its rejection by [`Self::reject_accepted`], which waits.
    fn abandon_pending(&self, pending: &PendingPreparation) {
        self.clean_up_owed.session.owe(SessionWork::Reject {
            actor_id: pending.caller.actor_id.clone(),
            action_id: pending.mutation.action_id,
            accepted_at: pending.accepted_at,
        });
    }

    /// Rejects an action whose connection ended before it was dispatched, under the session the
    /// caller holds. A receipt that is no longer `accepted` is left as it is, and so is one that is
    /// not the receipt the acceptance at `accepted_at` made, which is the receipt of another action
    /// that took the identity.
    fn reject_abandoned(
        session: &mut Session,
        actor_id: ActorId,
        action_id: kr_protocol::ids::ActionId,
        accepted_at: u64,
    ) {
        let Some(journal) = session.journal_mut() else {
            return;
        };
        let _ = journal.reject_if_accepted_at(
            actor_id,
            action_id,
            accepted_at,
            kr_protocol::receipt::RejectionReason::AdmissionFailed,
            Some(
                WorkerError::PreconditionFailed {
                    detail: "the connection this action was accepted on ended before it was \
                             dispatched"
                        .to_owned(),
                }
                .to_protocol_error(),
            ),
            kr_ipc::now_ms(),
        );
    }

    /// Rejects an action whose intent is committed and which will not be dispatched, and returns
    /// the error for the caller to report.
    ///
    /// A receipt that is no longer `accepted` is left as it is.
    fn reject_accepted(
        &self,
        caller: &Caller,
        mutation: &MutationRequest,
        reason: kr_protocol::receipt::RejectionReason,
        error: WorkerError,
    ) -> WorkerError {
        let mut session = self.runtime.session();
        if let Some(journal) = session.journal_mut() {
            let _ = journal.reject(
                caller.actor_id.clone(),
                mutation.action_id,
                reason,
                Some(error.to_protocol_error()),
                kr_ipc::now_ms(),
            );
        }
        error
    }

    /// Waits for a launch the reader is deciding, records its outcome and answers the caller.
    ///
    /// It runs on its own task. The dispatch marker was committed before the request reached the
    /// reader, so a crash in between leaves the receipt `unknown`, which is exactly what a command
    /// that may be in the editor is. A receiver that ends without an answer means the session went,
    /// and the caller is owed the outcome nothing can establish rather than a claim that nothing
    /// happened.
    async fn finish_launch(&self, pending: PendingLaunch) -> ControlFrame {
        let answer = pending
            .receiver
            .await
            .unwrap_or(crate::fence::driver::LaunchAnswer::Refused {
            reason:
                kr_shell_integration::contract::requests::LaunchRejectionReason::ConfirmationLost,
            code: ErrorCode::OutcomeUnknown,
        });
        self.runtime.forget_launch(pending.transaction);
        let outcome = match answer {
            crate::fence::driver::LaunchAnswer::Installed(result) => encode(&result),
            crate::fence::driver::LaunchAnswer::Refused { reason, code } => {
                Err(WorkerError::LaunchRefused {
                    reason: reason.as_str(),
                    code,
                })
            }
        };
        off_the_executor(|| self.settle(&pending.actor_id, pending.action_id, outcome.as_ref()));
        respond(pending.request_id, outcome)
    }

    /// Waits for one admitted operation's upstream, records its receipt and answers the caller.
    ///
    /// It runs on its own task. The dispatch marker was committed before this was handed over, so
    /// a crash in between leaves the receipt `unknown`, which is exactly what an operation that
    /// may have reached the upstream is. The bound is this worker's own: an upstream that has not
    /// answered by then leaves an outcome nobody can establish, which section 9 records as unknown
    /// rather than as a refusal the caller would read as "nothing happened".
    async fn finish_upstream(self: &Arc<Self>, pending: PendingUpstream) -> ControlFrame {
        // Everything the broker settles happens on this task, and the resource an answer resolves
        // is settled before the receipt is recorded and before the caller hears: at the deadline,
        // what `carry` was waiting for is dropped here, and an answer's claim goes with it.
        let deadline = self.upstream_deadline_from_now();
        let mut handoff = pending.handoff;
        let claim = handoff.claim.take();
        let (revision, operation, action, turn_id, provenance) = (
            handoff.admitted.binding_revision(),
            handoff.admitted.operation(),
            handoff.admitted.action().cloned(),
            handoff.admitted.turn_id().cloned(),
            handoff.admitted.provenance(),
        );
        let (outcome, late) = handoff.carry(deadline).await;
        let settled = off_the_executor(|| {
            self.settle_upstream(
                &pending.actor_id,
                pending.action_id,
                provenance,
                outcome.as_ref(),
            )
        });
        // An outcome nobody could establish is settled by the upstream's answer if one comes
        // later, matched to the operation by the identifier it was sent under. The claim is made
        // after the receipt says unknown, so the answer is read against that state whenever it
        // came.
        if settled == Some(kr_protocol::receipt::ReceiptState::Unknown)
            && let Some(late) = late
        {
            let operation = LateOperation {
                actor_id: pending.actor_id.clone(),
                action_id: pending.action_id,
                name: operation.as_str().to_owned(),
                action,
                revision,
                turn_id,
                request: late.upstream_request_id().clone(),
            };
            self.watch_late(operation, &late);
        }
        // The offer is reported from what the receipt now says: applied is accepted, a refusal the
        // upstream proved is a failure, and anything else is unknown.
        if let Some(claim) = claim {
            claim.report(reported_outcome(outcome.as_ref()));
        }
        match outcome {
            Ok(value) => ControlFrame::Response(Response {
                request_id: pending.request_id,
                outcome: Outcome::Ok(value),
            }),
            Err(error) => failure(pending.request_id, &Self::upstream_answer(&error)),
        }
    }

    /// What a caller is told of an admitted operation that failed after its dispatch marker.
    ///
    /// The receipt says what the worker could establish ([`Self::settle_upstream`]), and the
    /// caller is told the same: a refusal the upstream proved is that refusal, and every other end
    /// is an outcome nobody can establish. The caller must not be given a transient code for the
    /// second, because a transient code invites the retry that makes an agent do the work twice.
    fn upstream_answer(error: &WorkerError) -> ProtocolError {
        let answered = error.to_protocol_error();
        if matches!(error, WorkerError::Broker(refusal) if refusal.proven_unsent()) {
            return answered;
        }
        ProtocolError::new(ErrorCode::OutcomeUnknown, answered.message)
    }

    /// Records the outcome of an admitted operation that was transmitted outside the boundary.
    ///
    /// The admission is committed before the bytes go, so a failure after it is an outcome nobody
    /// can establish rather than a refusal: the frame may have reached the upstream and the answer
    /// may have been lost. Section 9 records exactly that.
    fn settle_upstream(
        &self,
        actor_id: &ActorId,
        action_id: kr_protocol::ids::ActionId,
        provenance: kr_protocol::broker::ActionProvenance,
        outcome: std::result::Result<&ParamsValue, &WorkerError>,
    ) -> Option<kr_protocol::receipt::ReceiptState> {
        let now = kr_ipc::now_ms();
        let mut session = self.runtime.session();
        let journal = session.journal_mut()?;
        let settled = match outcome {
            // The upstream answered and this is what it said. Nothing earlier than its own
            // acknowledgement reaches here: a queue that took the bytes and a socket that wrote
            // them are two facts about this host, and neither of them is the upstream acting: a
            // channel's completed write comes here as a channel end and not as this.
            Ok(value) => {
                let bytes = kr_cbor::encode(value.as_value());
                journal.settle(
                    actor_id.clone(),
                    action_id,
                    kr_protocol::receipt::ReceiptState::Applied,
                    Some(&bytes),
                    None,
                    now,
                )
            }
            // A channel took the operation and confirms nothing: the receipt is unknown for good,
            // and says so, so that the next request for its subject is not held back by it. The
            // provenance the answer went by is stored with it, in the same transaction.
            Err(error @ WorkerError::Broker(crate::broker::BrokerError::ChannelEnd { .. })) => {
                journal.settle_channel_end(
                    actor_id.clone(),
                    action_id,
                    error.to_protocol_error(),
                    provenance,
                    now,
                )
            }
            // An upstream that answered and refused has *proved* the refusal, and section 9 keeps
            // that apart from an outcome nobody can establish. Everything else past the admission
            // is unknown: a frame that went in part, a reply that never came, a connection that
            // ended. The caller reads the two differently, so they are recorded differently.
            Err(error) => journal.settle(
                actor_id.clone(),
                action_id,
                if matches!(error, WorkerError::Broker(refusal) if refusal.proven_unsent()) {
                    kr_protocol::receipt::ReceiptState::Refused
                } else {
                    kr_protocol::receipt::ReceiptState::Unknown
                },
                None,
                Some(error.to_protocol_error()),
                now,
            ),
        };
        match &settled {
            Ok(receipt) => Some(receipt.state),
            Err(failure) => {
                session.note_journal_failure(failure);
                None
            }
        }
    }

    /// Waits for the upstream's answer to an operation whose receipt says unknown, and records it
    /// as the evidence it is.
    ///
    /// The answer is matched to the operation by the identifier this host sent it under, which is
    /// correlation evidence the receipt contract lets settle an unknown outcome. A connection that
    /// ends first ends the wait, and nothing is recorded. The task holds the service weakly, so a
    /// session that has gone is not kept alive by an answer that never comes.
    fn watch_late(self: &Arc<Self>, operation: LateOperation, late: &crate::broker::LateHandle) {
        use crate::broker::LateClaim;

        match late.claim() {
            LateClaim::Ready(verdict) => {
                off_the_executor(|| self.record_late(&operation, &verdict));
            }
            LateClaim::Refused => {}
            LateClaim::Waiting(answer) => {
                let service = Arc::downgrade(self);
                tokio::spawn(async move {
                    let Ok(verdict) = answer.await else {
                        return;
                    };
                    if let Some(service) = service.upgrade() {
                        off_the_executor(|| service.record_late(&operation, &verdict));
                    }
                });
            }
        }
    }

    /// Records what the upstream's late answer to an operation said, beside the operation's
    /// receipt, which the evidence settles when the contract lets it.
    fn record_late(&self, operation: &LateOperation, verdict: &crate::broker::LateVerdict) {
        use crate::broker::LateVerdict;
        use kr_protocol::action::{ActionObservation, ObservationProvenance, ObservedResult};

        let observation = ActionObservation {
            action_id: operation.action_id,
            provenance: ObservationProvenance::UpstreamCorrelation,
            subject: format!("{}:{}", operation.name, operation.request),
            subject_revision: Nullable::some(U64::new(operation.revision.get())),
            source_cursor: Nullable::null(),
            claimed_result: match verdict {
                LateVerdict::Applied => ObservedResult::Applied,
                LateVerdict::Refused(_) => ObservedResult::Refused,
                LateVerdict::Failed => ObservedResult::Indeterminate,
            },
            observed_at_ms: kr_ipc::now_ms(),
        };
        // What an applied receipt keeps is what the on-time path keeps for the operation: the
        // identifier it was sent under, the provenance and the turn it was admitted against. A
        // late answer is not read for a turn, so a prompt, which learns its turn from its answer,
        // keeps none.
        let result = matches!(verdict, LateVerdict::Applied)
            .then(|| {
                let mutation = kr_protocol::agent::AgentMutationResult {
                    binding_revision: operation.revision,
                    provenance: kr_protocol::broker::ActionProvenance::UpstreamTypedRpc,
                    upstream_request_id: Nullable::some(operation.request.clone()),
                    turn_id: Nullable::from(operation.turn_id.clone()),
                };
                match operation.action.clone() {
                    Some(action) => encode(&kr_protocol::agent::PluginActionInvokeResult {
                        mutation: Nullable::some(mutation),
                        action,
                    }),
                    None => encode(&mutation),
                }
                .ok()
                .map(|value| kr_cbor::encode(value.as_value()))
            })
            .flatten();
        let refusal = match verdict {
            LateVerdict::Refused(detail) => Some(
                WorkerError::Broker(crate::broker::BrokerError::UpstreamRefused {
                    detail: detail.clone(),
                })
                .to_protocol_error(),
            ),
            _ => None,
        };
        let mut session = self.runtime.session();
        let Some(journal) = session.journal_mut() else {
            return;
        };
        match journal.record_observation_settling(
            &operation.actor_id,
            &observation,
            result.as_deref(),
            refusal,
        ) {
            Ok(_) => {}
            Err(failure) => session.note_journal_failure(&failure),
        }
    }

    /// Records the outcome of a mutation that was settled outside the session boundary.
    fn settle(
        &self,
        actor_id: &ActorId,
        action_id: kr_protocol::ids::ActionId,
        outcome: std::result::Result<&ParamsValue, &WorkerError>,
    ) {
        let now = kr_ipc::now_ms();
        let mut session = self.runtime.session();
        let Some(journal) = session.journal_mut() else {
            return;
        };
        let settled = match outcome {
            Ok(value) => {
                let bytes = kr_cbor::encode(value.as_value());
                journal.settle(
                    actor_id.clone(),
                    action_id,
                    kr_protocol::receipt::ReceiptState::Applied,
                    Some(&bytes),
                    None,
                    now,
                )
            }
            // The reader is the authoritative interface for a launch. When it says the buffer had
            // moved or the transaction was revoked before it installed anything, it has *proved*
            // the refusal, which is `refused` rather than `unknown`. Only an answer nothing can
            // give any more leaves the outcome unknown.
            Err(error) => journal.settle(
                actor_id.clone(),
                action_id,
                if error.code() == ErrorCode::OutcomeUnknown {
                    kr_protocol::receipt::ReceiptState::Unknown
                } else {
                    kr_protocol::receipt::ReceiptState::Refused
                },
                None,
                Some(error.to_protocol_error()),
                now,
            ),
        };
        if let Err(failure) = settled {
            session.note_journal_failure(&failure);
        }
    }

    /// Refuses a prompt that names a draft unless the control daemon sent it.
    ///
    /// A draft is the transfer service's, which the daemon hosts, and a prompt that names one sends
    /// the draft's attachments to this session: the daemon records that before it forwards the
    /// prompt, so that what was submitted follows the session's retention. A prompt that reached
    /// this worker's own socket instead would be taken with no such record. A prompt that carries
    /// its text inline names no draft and is served on either route.
    fn check_draft_route(
        state: &ConnectionState,
        mutation: &MutationRequest,
        method: Method,
        freshness: Freshness,
    ) -> Result<()> {
        let named = if matches!(method, Method::AgentPromptSubmit | Method::AgentPromptQueue) {
            // A zero-lifetime forward only asks for the result of an earlier attempt.
            // Older receipts can predate the revision key.
            if matches!(freshness, Freshness::Vouched(None)) {
                return Err(WorkerError::WindowExpired {
                    detail: "the worker has no receipt for this prompt and no time to admit it"
                        .to_owned(),
                });
            }
            let params: kr_protocol::agent::AgentPromptParams = parse(&mutation.params)?;
            params.draft_id.is_present()
        } else {
            false
        };
        if named
            && (state.facts.client_kind != LocalClientKind::Controller
                || !matches!(freshness, Freshness::Vouched(Some(_))))
        {
            return Err(WorkerError::PermissionDenied {
                detail: "a prompt that names a draft is sent through the control daemon, which \
                         records where the draft's attachments go before the prompt reaches this \
                         session"
                    .to_owned(),
            });
        }
        // The controller checks the revision in the transaction that records the draft.
        // The worker keeps that revision with the request and cannot read the draft here.
        if named
            != mutation
                .expected
                .as_value()
                .as_map()
                .is_some_and(|map| map.get(kr_protocol::action::DRAFT_REVISION_KEY).is_some())
        {
            return Err(WorkerError::InvalidArgument(
                "a draft revision is required exactly when a prompt names a draft".to_owned(),
            ));
        }
        Ok(())
    }

    /// Why a forwarded mutation's ingress is not one this endpoint serves, when it is not.
    ///
    /// The local and paired-device ingresses are served. The workflow ingress is served for one
    /// method, `session.close`, and only for a session a workflow started: the frame names the run
    /// it closes for, the run has to be the one in the session's launch provenance, the daemon's
    /// authenticated controller connection (not a proxy) has to carry it, and it carries no grant,
    /// because the daemon decided the grant before it forwarded and this worker holds none. The
    /// workflow is not the local owner and not remote: it is a third kind of caller, and it is
    /// given nothing beyond closing the session it was started for. The run is a field of no other
    /// ingress.
    fn workflow_ingress_refusal(
        &self,
        state: &ConnectionState,
        forwarded: &kr_protocol::local::ForwardedMutation,
    ) -> Option<ProtocolError> {
        let refuse = |message: &str| Some(ProtocolError::new(ErrorCode::PermissionDenied, message));
        match forwarded.actor.ingress {
            ActorIngress::LocalIpc | ActorIngress::PairedDevice => {
                if forwarded.workflow_run_id.is_some() {
                    return refuse("a workflow run is named only by a workflow's own close");
                }
                None
            }
            ActorIngress::Workflow => {
                if forwarded.mutation.method != Method::SessionClose.into() {
                    return refuse(
                        "a workflow closes the session it started and does nothing else here",
                    );
                }
                if forwarded.actor.grant_id.is_present() || forwarded.mutation.grant_id.is_present()
                {
                    return refuse("a workflow's close names no grant: the daemon decided it");
                }
                if state.facts.controller_role == ControllerConnectionRole::Proxy {
                    return refuse("a workflow's close does not travel over a proxy link");
                }
                match (forwarded.workflow_run_id, self.workflow_run.get()) {
                    (Some(named), Some(started_for)) if named == *started_for => None,
                    _ => refuse("this session was not started for the run that asks to close it"),
                }
            }
            _ => refuse("this endpoint serves the local, paired-device and workflow ingresses"),
        }
    }

    /// Performs a mutation the control daemon admitted for somebody else.
    ///
    /// The mutation arrives unchanged, so its digest is the caller's, and it is recorded under the
    /// caller's own principal rather than the daemon's: a retry that reaches this worker by either
    /// route finds the same action. What the daemon vouches for is the part the worker cannot
    /// check — who the caller was, and the deadline the daemon accepted.
    async fn forwarded(
        &self,
        state: &mut ConnectionState,
        forwarded: &kr_protocol::local::ForwardedMutation,
    ) -> Option<ControlFrame> {
        // The daemon's deadline is on the machine's own continuous clock, which this worker reads
        // too, so what is left of it is a subtraction rather than a guess: the journey cost
        // whatever it cost, and the deadline does not restart on arrival. It is anchored first, before
        // anything this worker checks or waits for.
        //
        // A deadline that has already passed is carried through as absent rather than refused
        // here. Section 9 keeps an existing receipt readable after its freshness is gone, and a
        // retry is how a caller whose answer never arrived finds out what its action did; only a
        // *first* admission needs the deadline, and `receipted` is where that distinction lives.
        let deadline = vouched_deadline(
            &*self.clock,
            &*self.shared_clock,
            forwarded.accepted_deadline_boot_ms.get(),
        );
        // The lease the daemon took for this dispatch is anchored the same way, at the moment
        // the frame arrives and before anything is waited for, and is held to five seconds from
        // now whatever it names. A lease that has already ended is one that ends now.
        let remote_lease = forwarded
            .lease
            .map(|lease| self.anchored_dispatch_lease(&lease));
        // A test that moves a clock reads the record this makes, so it is made once the deadline is
        // anchored: a frame it can count is a frame whose lifetime no later movement can lengthen.
        #[cfg(feature = "testing")]
        self.record_received(&forwarded.mutation.method, &forwarded.mutation.params);
        if state.facts.client_kind != LocalClientKind::Controller {
            return Some(failure(
                forwarded.mutation.request_id,
                &ProtocolError::new(
                    ErrorCode::PermissionDenied,
                    "only the control daemon forwards an admitted mutation",
                ),
            ));
        }
        // The daemon vouches for where the caller entered the host, and the registry decides which
        // ingress may reach which method. A paired device is the one remote ingress a worker
        // serves, because the daemon is the only thing that can authenticate one: an unpaired peer
        // reaches the pairing surface and nothing else, and a plugin or a service credential is
        // not something this endpoint admits at all. A workflow is admitted for one method, the
        // close of the session its run started, and for nothing else.
        if let Some(refusal) = self.workflow_ingress_refusal(state, forwarded) {
            return Some(failure(forwarded.mutation.request_id, &refusal));
        }
        // A device envelope names the device, which is what makes the receipt attributable. One
        // that does not is malformed rather than merely unusual.
        if forwarded.actor.ingress == ActorIngress::PairedDevice
            && !forwarded.actor.device_id.is_present()
        {
            return Some(failure(
                forwarded.mutation.request_id,
                &ProtocolError::new(
                    ErrorCode::PermissionDenied,
                    "a paired-device envelope names the device it acts for",
                ),
            ));
        }
        // The marker travels to a proxy and nowhere else. A proxy forwards for somebody whose
        // receipts are not its own, which is what makes passing a retained result on a read. The
        // daemon's authority connection carries a local caller's own action, and that caller is
        // answered the way it always was.
        let proxied = state.facts.controller_role == ControllerConnectionRole::Proxy;
        self.mutation(
            state,
            &forwarded.mutation,
            // The scope the daemon decided this mutation under travels with it: what this worker
            // shows of the answer, now and when the action is read again, is held to it.
            &Caller::forwarded(&forwarded.actor, &forwarded.grant_rights)
                .within(forwarded.history.clone())
                .with_screen_basis(forwarded.screen_basis)
                .reading_items(kr_protocol::question::ItemReach {
                    link: forwarded.items_readable,
                    file: forwarded.file_items_readable,
                })
                .holding_a_dispatch_lease(remote_lease),
            Freshness::Vouched(deadline),
            proxied,
        )
        .await
    }

    /// Serves a read the control daemon admitted for somebody else.
    ///
    /// A read has no deadline to honour and no receipt to write, so what forwarding adds is the
    /// attribution: the request is served as the caller rather than as the daemon, and the method
    /// is checked against the ingress the daemon vouched for. Without that, a read that asks about
    /// an action would ask about the daemon's own actions, and a method the registry keeps to
    /// private IPC would be reachable from the network through the proxy.
    ///
    /// The answer of a lane connection is not returned: it is queued on the lane, or the link is
    /// closed when there is no lane yet, and nothing is written on its own.
    fn forwarded_read(
        &self,
        state: &mut ConnectionState,
        forwarded: &kr_protocol::local::ForwardedRequest,
    ) -> Option<ControlFrame> {
        let caller = match Self::forwarded_caller(&state.facts, forwarded) {
            Ok(caller) => caller,
            Err(refusal) => {
                return self.on_the_lane(state, failure(forwarded.request.request_id, &refusal));
            }
        };
        if forwarded.request.method.method() == Some(Method::InputWrite) {
            let served = self.keystroke(&state.facts, &forwarded.request, &caller);
            state.answering_held = served.held;
            // The answer of a bound lane's frame was queued by the keystroke.
            return if state.facts.lane.is_some() {
                None
            } else {
                self.on_the_lane(state, served.reply)
            };
        }
        let reply = self.request(state, &forwarded.request, &caller);
        self.on_the_lane(state, reply)
    }

    /// The caller a read the control daemon admitted is served as, or why it is refused: it does
    /// not come from the daemon, or does not name who it is for.
    ///
    /// It reads the connection's facts and the frame and nothing else, so a keystroke that arrives
    /// this way can be served beside a request that waits, as one that arrives as a request is.
    fn forwarded_caller(
        facts: &ConnectionFacts,
        forwarded: &kr_protocol::local::ForwardedRequest,
    ) -> std::result::Result<Caller, ProtocolError> {
        if facts.client_kind != LocalClientKind::Controller {
            return Err(ProtocolError::new(
                ErrorCode::PermissionDenied,
                "only the control daemon forwards an admitted read",
            ));
        }
        if !matches!(
            forwarded.actor.ingress,
            ActorIngress::LocalIpc | ActorIngress::PairedDevice
        ) {
            return Err(ProtocolError::new(
                ErrorCode::PermissionDenied,
                "this endpoint serves the local and paired-device ingresses",
            ));
        }
        if forwarded.actor.ingress == ActorIngress::PairedDevice
            && !forwarded.actor.device_id.is_present()
        {
            return Err(ProtocolError::new(
                ErrorCode::PermissionDenied,
                "a paired-device envelope names the device it acts for",
            ));
        }
        // A forwarded read carries no rights, because nothing a read decides is decided from
        // them: an attachment's capabilities are fixed where the attachment is admitted, which
        // is a mutation, and every later operation is checked against what that admission
        // granted rather than against the grant again.
        Ok(Caller::forwarded(&forwarded.actor, &CanonicalSet::new())
            .until(forwarded.authority_deadline_boot_ms.0.map(U64::get))
            .within(forwarded.history.clone())
            .reading_items(kr_protocol::question::ItemReach {
                link: forwarded.items_readable,
                file: forwarded.file_items_readable,
            }))
    }

    /// Serves the keystroke batch the control daemon forwarded for a paired device.
    fn keystroke_of_a_forwarded_read(
        &self,
        facts: &ConnectionFacts,
        forwarded: &kr_protocol::local::ForwardedRequest,
    ) -> Served {
        match Self::forwarded_caller(facts, forwarded) {
            Ok(caller) => self.keystroke(facts, &forwarded.request, &caller),
            Err(refusal) => Served {
                reply: failure(forwarded.request.request_id, &refusal),
                held: false,
            },
        }
    }

    /// Admits a mutation and carries it out, inside the dispatch boundary, which the caller holds:
    /// `barrier` is the caller's guard, borrowed so that this cannot be called without a boundary,
    /// and checked first to be the guard of this service's own.
    ///
    /// Everything from here to the recorded outcome happens inside the barrier. The authority this
    /// request was admitted under cannot change underneath it, and two mutations cannot interleave
    /// their checks with each other's effects.
    #[allow(clippy::too_many_arguments)]
    fn receipted(
        &self,
        state: &mut ConnectionState,
        mutation: &MutationRequest,
        method: Method,
        entry: &'static kr_protocol::authority::MethodEntry,
        caller: &Caller,
        freshness: Freshness,
        barrier: &DispatchGuard<'_>,
    ) -> Result<Answered> {
        assert!(
            barrier.is_of(&self.dispatch),
            "the dispatch barrier is the one of this service"
        );
        let actor_id = caller.actor_id.clone();
        self.wait_inside_boundary();
        // Section 9's time contract, before anything whose answer depends on an expiry. A wake, a
        // reboot or a step of the wall clock is revalidated here, on this mutation's own way
        // through, rather than left for a maintenance tick that may be a minute away.
        self.revalidate_time(barrier);
        // Inside the barrier, and before anything durable: an action the daemon validated under an
        // authority revision this worker has since installed past is an action whose authority has
        // been withdrawn. The daemon takes its lease before it forwards, but a request can arrive
        // after the revision it was validated under was replaced, and the barrier is where that has
        // to be caught: a revocation is complete for a worker when the worker has stopped being
        // able to act under what it removed.
        let first = self.standing_pass(Mode::First, barrier);
        first.authority(&state.facts, caller, method)?;
        // The local owner's full check is the first admission's own work: it raises the host's
        // clock floor and owes its record. It stands at the place of the comparison that a pass
        // that asks again makes, and what it allows lays the caller's continuous end again, so that
        // the window check below and everything after it reads the end as it stands now. The count
        // it is compared with is the one the request was admitted at, read before the check.
        let allowed = self.check_local_dispatch(&state.facts, method, caller)?;
        let relaid = caller
            .gate_restrictions
            .and_then(|admitted| Self::bound_by_lease(caller, allowed, admitted));
        let caller = relaid.as_ref().unwrap_or(caller);
        // A connection that a restriction withdrew stays open, but it holds no place in the
        // registry any more: it attaches on a new connection. It is refused here, before the
        // journal accepts the action, so that a refused attach makes no marker, no resize of the
        // session and no receipt. The push of an attachment would refuse it too, but only after
        // all three.
        if method == Method::SessionAttach && state.withdrawn.is_set() {
            return Err(withdrawn_connection_refusal());
        }
        #[cfg(feature = "testing")]
        self.after_the_dispatch_check_stall.stand();
        // Both digests of the receipt cover the call as `as_digested` gives it, so that the key of
        // a signal's wait is in neither.
        let digested = Self::as_digested(mutation, method)?;
        let digest = kr_protocol::digest::mutation_digest(&digested, &actor_id)
            .map_err(|error| WorkerError::InvalidArgument(error.to_string()))?;

        // A retained action is answered before anything about a first admission is considered.
        // Current authority decides whether the caller may see it, which is checked above; the
        // freshness window and the subject preconditions decide whether a *new* action is
        // admitted, and applying them here would refuse a caller its own completed result because
        // its own effect moved the subject on.
        let work = work_class(method);
        let volatile_permitted = work.survives_a_journal_fault();
        match self.retained(caller, mutation, method, digest) {
            Ok(Some(retained)) => return Ok(Answered::Retained(retained)),
            Ok(None) => {}
            // A journal this host cannot read has no retained action to give back. For an ordinary
            // mutation that is a storage failure and the request stops here; for an authorised stop
            // it is the same condition section 7 names, so the close proceeds and says volatile.
            //
            // A conflict is not that condition. The journal answered, and what it said is that this
            // identifier already belongs to a different payload: section 9 makes that `ID_CONFLICT`
            // for every method, and there is no stop to admit because the action the caller named
            // is not this one. Reading it as a storage failure would also mark durability lost over
            // a journal that is working perfectly.
            Err(error) if volatile_permitted && is_storage_failure(&error) => {
                self.runtime
                    .session()
                    .note_journal_failure(error.to_string());
            }
            Err(error) => return Err(error),
        }

        // The envelope is checked before anything durable happens: the target this worker will
        // act on, the grant the caller claims, the preconditions the subject must still satisfy
        // and the freshness window that admits a first request.
        {
            let session = self.runtime.session();
            first.envelope(&session, mutation, entry, caller)?;
        }
        // The original receipt above is authoritative even after a reconnect.
        if method == Method::InputPastePath && !state.facts.paste_settlement {
            return Err(WorkerError::Paste(
                kr_protocol::paste::PasteReason::NewSessionNeeded,
            ));
        }
        Self::check_draft_route(state, mutation, method, freshness)?;
        // What this mutation asks for, as distinct from the identifier it asks under. It is what
        // decides whether a fresh identifier would be taking an uncertain outcome's place.
        let subject = kr_protocol::action::subject_digest(&digested)
            .map_err(|error| WorkerError::InvalidArgument(error.to_string()))?;
        let limited = first.limits(None, caller, state, mutation, method, subject, None)?;
        // The first admission's own work: a journal that could not answer the reads above, for a
        // method that goes on without it, is noted once for the session, which then reports
        // volatile durability.
        if let Some(detail) = limited.unreadable {
            self.runtime.session().note_journal_failure(detail);
        }
        let shown = limited.shown;
        #[cfg(feature = "testing")]
        self.after_limits_stall.stand();
        // The deadline lives on the continuous clock. That is what admission, revalidation and
        // expiry all read, so a wall clock that moves cannot lengthen or shorten an action's life.
        let now = self.clock.now();
        let deadline = match freshness {
            Freshness::Window(received_at) => {
                self.check_window(state, mutation, received_at, caller)?
                    .deadline
            }
            // The daemon derived this deadline at first admission and the worker anchored what was
            // left of it on its own clock the moment the frame arrived, before it waited for
            // anything. Anchoring it here instead would hand back every millisecond the dispatch
            // barrier had already spent.
            Freshness::Vouched(Some(deadline)) => deadline,
            // A retained action was answered above. A first admission with no lifetime left is
            // refused here, after the de-duplication lookup rather than before it.
            Freshness::Vouched(None) => {
                return Err(WorkerError::WindowExpired {
                    detail: "the accepted deadline for this action had passed before it reached \
                             this worker, so it cannot be admitted for the first time"
                        .to_owned(),
                });
            }
        };
        // The receipt carries a wall-clock deadline, because that is what a person and a wire
        // format read. Nothing expires against it.
        let accepted_deadline =
            crate::action::window::receipt_stamp(now, deadline, kr_ipc::now_ms());
        let intent = Self::intent_of(mutation, method)?;
        let submission = crate::journal::Submission {
            actor_id: actor_id.clone(),
            action_id: mutation.action_id,
            method: mutation.method.clone(),
            method_version: mutation.method_version,
            payload_digest: digest,
            subject_digest: subject,
            intent,
            accepted_deadline_ms: Some(accepted_deadline),
            now_ms: kr_ipc::now_ms(),
        };

        // A caller that is bound to the session is bound before the session is taken. Who it is
        // and whether it is inside is the kernel's answer, and the checks below read that answer
        // while the session is held; the walk that finds it is not a thing to hold the session for.
        state.binding = Self::binds_its_caller(method).then(|| self.bind_caller(state));
        let answered = self.admit_and_dispatch(
            state,
            mutation,
            method,
            caller,
            deadline,
            work,
            volatile_permitted,
            &submission,
            shown,
            barrier,
        );
        state.binding = None;
        answered
    }

    /// Takes the session, admits the intent to the journal and dispatches the mutation, with the
    /// session held from the first to the last, under the dispatch boundary that `barrier` holds.
    #[allow(clippy::too_many_arguments)]
    fn admit_and_dispatch(
        &self,
        state: &mut ConnectionState,
        mutation: &MutationRequest,
        method: Method,
        caller: &Caller,
        deadline: ContinuousInstant,
        work: crate::persistence::fault::WorkClass,
        volatile_permitted: bool,
        submission: &crate::journal::Submission,
        shown: ShownAtAdmission,
        barrier: &DispatchGuard<'_>,
    ) -> Result<Answered> {
        // From here the session is locked and stays locked. Admission, the final revalidation, the
        // dispatch marker, the effect and the recorded outcome are one serial boundary: nothing
        // the mutation was validated against — the geometry, the lease, the output cursor, the
        // lifecycle state — can move between the check and the effect.
        let mut holding = self.runtime.trace().acquisition(Site::Mutation);
        let mut session = self.runtime.session();
        holding.held();

        // The condition the journal publishes, asked inside the boundary and before anything is
        // admitted. A write that fails is refused where it fails, which is what the arms below
        // do; this is the other half, and section 24 needs both. A store that has already told
        // this host it cannot be trusted — a value nothing can decode, a device with no space —
        // does not have to refuse the *next* write for the work that write is part of to be work
        // this host must not start. So a fault fences rich work whether or not the journal
        // happens to answer the next statement.
        //
        // The two named exceptions pass: section 7's authorised stop and section 11's raw
        // terminal input, which does not travel this path at all.
        let posture = session.durability_posture();
        if !posture.admits(work) {
            let kind = posture
                .fault()
                .map_or(crate::persistence::fault::FaultKind::WriteFailed, |fault| {
                    fault.kind
                });
            let refusal = crate::persistence::capacity::StoreCapacity::refusal(kind);
            return Err(WorkerError::JournalUnavailable {
                detail: refusal.message,
            });
        }

        // The uncertain outcome in the way is asked again under the hold that reaches the accept:
        // an earlier launch can settle as unknown while this request waited for the session. A
        // refusal here has written no receipt, as at the first admission.
        self.standing_pass(Mode::Again, barrier).limits(
            Some(&mut *session),
            caller,
            state,
            mutation,
            method,
            submission.subject_digest,
            Some(shown),
        )?;

        // Storage failure stops an ordinary typed mutation before dispatch. An authorised stop is
        // the named exception: section 7 requires `session.close` to proceed on the worker's
        // current in-memory authority and report `durability=volatile`. A journal that is *open
        // and failing* is the same condition as one that is absent — a full disk refusing a write
        // is exactly when a person most needs to be able to stop a session — so the exception
        // covers the write failing as well as the journal being missing.
        let (admitted, accepted_at) = match session.journal_mut() {
            Some(journal) => match journal.accept(submission) {
                Ok(admission) => (true, Some(admission.sequence)),
                Err(error) if volatile_permitted && is_storage_failure(&error) => {
                    session.note_journal_failure(error.to_string());
                    (false, None)
                }
                Err(error) => return Err(error),
            },
            None if volatile_permitted => (false, None),
            None => {
                return Err(WorkerError::JournalUnavailable {
                    detail:
                        "the session journal is unavailable, so no durable mutation is accepted"
                            .to_owned(),
                });
            }
        };

        self.dispatch_accepted(
            holding,
            session,
            state,
            mutation,
            method,
            caller,
            deadline,
            admitted,
            accepted_at,
            volatile_permitted,
            None,
            barrier,
        )
    }

    /// Everything a mutation does once its intent is committed: the revalidation inside the
    /// boundary, the dispatch marker, the effect and the recorded outcome.
    ///
    /// A mutation whose effect needs something prepared outside the boundary comes here twice. The
    /// first time it has no preparation, finds it needs one and returns [`Answered::Prepare`] with
    /// its receipt still `accepted`; the second time, called with the preparation, it is
    /// revalidated against the present, as any accepted intent is before its marker. It runs under
    /// the dispatch boundary that `barrier` holds.
    #[allow(clippy::too_many_arguments)]
    fn dispatch_accepted(
        &self,
        holding: crate::trace::Acquisition<'_>,
        mut session: std::sync::MutexGuard<'_, Session>,
        state: &mut ConnectionState,
        mutation: &MutationRequest,
        method: Method,
        caller: &Caller,
        deadline: ContinuousInstant,
        admitted: bool,
        accepted_at: Option<u64>,
        volatile_permitted: bool,
        preparation: Option<Made>,
        barrier: &DispatchGuard<'_>,
    ) -> Result<Answered> {
        let actor_id = caller.actor_id.clone();
        let second_pass = preparation.is_some();
        // Revalidate inside the boundary. Anything that was true at acceptance may not be now, and
        // this is the last moment at which checking it still means something. Both calls ask in the
        // first mode: a refusal here is the admission's own, and the receipt's reason is chosen
        // from the error below, whichever call it was.
        let pass = self.standing_pass(Mode::First, barrier);
        let revalidated = pass
            .subject(&session, state, mutation, method, caller)
            // The deadline the host derived is the deadline it keeps, measured on the continuous
            // clock so a wall clock that moves cannot extend it. This is also what makes a zero
            // requested lifetime mean what it says. It is asked, with the remote dispatch lease
            // that comes before it, last among the checks of the request, because that is where
            // the effect asked it: moving a refusal before the marker must not move it in front of
            // a precondition the caller stated or a deadline this host accepted. For a mutation
            // the broker owns, what comes back is the admission itself.
            .and_then(|()| {
                pass.dispatch(&session, mutation, method, caller, deadline, preparation)
            });
        #[cfg(feature = "testing")]
        self.after_the_deadline_check_stall.stand();
        let mut prepared = match revalidated {
            Ok(prepared) => prepared,
            Err(error) => {
                if let Some(journal) = session.journal_mut() {
                    let reason = if matches!(error, WorkerError::WindowExpired { .. }) {
                        kr_protocol::receipt::RejectionReason::Expired
                    } else if matches!(error, WorkerError::DispatchLeaseRefused { .. }) {
                        // The authority this dispatch was admitted under is not the one the
                        // worker holds: a revocation's kind of rejection.
                        kr_protocol::receipt::RejectionReason::Revoked
                    } else if second_pass {
                        // A fact the action stood on moved while it was prepared (the binding's
                        // revision, a declaration, the precondition the caller stated) is a stale
                        // precondition; a plan or an authority that did not hold is a failed
                        // admission.
                        if matches!(
                            error.code(),
                            ErrorCode::StaleSession | ErrorCode::DraftConflict
                        ) {
                            kr_protocol::receipt::RejectionReason::StalePreconditions
                        } else {
                            kr_protocol::receipt::RejectionReason::AdmissionFailed
                        }
                    } else {
                        kr_protocol::receipt::RejectionReason::StalePreconditions
                    };
                    let _ = journal.reject(
                        actor_id,
                        mutation.action_id,
                        reason,
                        Some(error.to_protocol_error()),
                        kr_ipc::now_ms(),
                    );
                }
                return Err(error);
            }
        };
        // The broker asks the deadline again where the operation's effect lands, so the admission
        // carries it, and the clock it is measured on, from here.
        if let Some(Prepared::Upstream(handoff)) = prepared.as_mut() {
            handoff
                .admitted
                .hold_to_accepted_deadline(Arc::clone(&self.clock), deadline);
        }
        // A paste's batch is held to the same deadline: the writer drops it once it has passed,
        // and the wait for the writer's word ends there.
        if let Some(Prepared::Paste(claimed)) = prepared.as_mut() {
            claimed.hold_to_accepted_deadline(deadline);
        }
        // An action whose effect is prepared outside the boundary stops here, with its receipt
        // still `accepted` and no marker written. It comes back through `dispatch_prepared`.
        if let Some(Prepared::NeedsPreparation(asked)) = prepared {
            return if admitted {
                Ok(Answered::Prepare(Box::new(PendingPreparation {
                    request: *asked,
                    mutation: mutation.clone(),
                    caller: caller.clone(),
                    deadline,
                    forwarded: false,
                    accepted_at: accepted_at
                        .expect("a first pass keeps the sequence of the acceptance it made"),
                })))
            } else {
                // The receipt is where a prepared action is remembered, and this session keeps
                // none. Rich work is fenced then as well, so this is a refusal the host can make.
                Err(WorkerError::JournalUnavailable {
                    detail: "this session retains no receipts, so an action cannot wait to be \
                             prepared"
                        .to_owned(),
                })
            };
        }
        if admitted && let Some(journal) = session.journal_mut() {
            // The dispatch marker is committed before the effect. A stop whose marker cannot be
            // written proceeds on the worker's current authority and reports volatile durability,
            // for the same reason its acceptance did; anything else is refused before it happens.
            //
            // The accepted deadline is asked again inside the marker's own step, after the
            // receipt is read and before the first write: the checks above wait for locks, and
            // the read is storage.
            //
            // A message carried on a channel is marked as a channel's in that same step, so that
            // a restart before its end settles it as a channel end and not as an unknown that
            // holds the actor's later messages for good, and a message whose window ended before
            // the step is refused with neither the marker nor the mark written.
            let channel_mark = match &prepared {
                Some(Prepared::Upstream(handoff)) => handoff.channel_mark(),
                _ => None,
            };
            if let Err(error) = journal.mark_dispatching_while(
                actor_id.clone(),
                mutation.action_id,
                channel_mark,
                kr_ipc::now_ms(),
                || self.check_accepted_deadline(deadline),
            ) {
                if matches!(error, WorkerError::WindowExpired { .. }) {
                    // The deadline ended before the marker was written, so nothing was. The stop's
                    // permission to go on without a marker covers a marker that could not be
                    // written, and this one was refused: it is the revalidation's own refusal,
                    // recorded as that records it.
                    let _ = journal.reject(
                        actor_id,
                        mutation.action_id,
                        kr_protocol::receipt::RejectionReason::Expired,
                        Some(error.to_protocol_error()),
                        kr_ipc::now_ms(),
                    );
                    if let Some(prepared) = prepared {
                        prepared.abandon();
                    }
                    return Err(error);
                }
                if !volatile_permitted {
                    // A marker that was not written leaves nothing executable behind it. The
                    // admission is abandoned here, so the operation it authorised cannot be
                    // transmitted by anything that still holds a reference to it.
                    if let Some(prepared) = prepared {
                        prepared.abandon();
                    }
                    return Err(error);
                }
                session.note_journal_failure(error.to_string());
            }
        }

        // From here the agent may be sent what was prepared: an offer the control daemon claimed is
        // reported as unknown, not as failed, if nothing says what became of it.
        if let Some(Prepared::Upstream(handoff)) = prepared.as_mut()
            && let Some(claim) = handoff.claim.as_mut()
        {
            claim.dispatched();
        }
        // The same for a paste: from here the terminal may be sent the path, and a hold that ends
        // before the writer's word reports the paste as unknown and not as restored.
        if let Some(Prepared::Paste(claimed)) = prepared.as_mut() {
            claimed.hold.dispatched();
        }
        let outcome = self.apply(&mut session, state, mutation, method, caller, prepared);
        // A launch that reached the reader has no outcome yet, so none is recorded: it is settled
        // when the reader answers, outside this boundary. An admitted upstream operation is the
        // same shape for the same reason: its effect is the admission, and its outcome is what the
        // upstream says once this boundary has ended and the transport work has happened.
        let pending = matches!(
            outcome,
            Ok((
                _,
                AfterEffect::Launch { .. } | AfterEffect::Upstream(_) | AfterEffect::Paste(_)
            ))
        );
        let settling = actor_id.clone();
        let now = kr_ipc::now_ms();
        match (&outcome, session.journal_mut()) {
            _ if pending => {}
            (Ok((value, _)), Some(journal)) => {
                // The result, the receipt revision and the event record are one commit. A crash
                // between them would leave a receipt that claims an outcome beside a result no
                // reader can retrieve.
                //
                // A created question is the exception, and it is deliberate. Its result carries
                // the caller token, and section 11 keeps that token out of every durable record
                // except the ledger's own sealed copy — a retained result is a durable record, and
                // one a backup would carry. So the receipt is written without it. Nothing is lost:
                // a question is de-duplicated by its source and its own request identifier, which
                // returns the same question and the same token, and a repeated action identifier
                // gets the receipt as it stands, which is what section 9 gives an action with no
                // retained result.
                let bytes = kr_cbor::encode(value.as_value());
                let retainable = method != Method::QuestionCreate;
                // A failure here cannot unwind the effect, which has already happened. It is
                // recorded against the session rather than turned into a refusal the caller would
                // read as "nothing happened".
                let settled = journal.settle(
                    actor_id,
                    mutation.action_id,
                    kr_protocol::receipt::ReceiptState::Applied,
                    retainable.then_some(bytes.as_slice()),
                    None,
                    now,
                );
                if let Err(error) = settled {
                    session.note_journal_failure(&error);
                }
            }
            (Err(error), Some(journal)) => {
                // Past the marker there is no rejection. Whether the effect happened cannot be
                // established from here, so the outcome is recorded as unknown — except where the
                // failure itself proves the effect did not happen, which a launch the machine
                // refused before it reached the reader does.
                // A paste that was refused inside the boundary is the other: every refusal there
                // is made before a byte reaches the terminal, so "paste again" is true.
                let state = if matches!(error, WorkerError::LaunchRefused { code, .. }
                    if *code != ErrorCode::OutcomeUnknown)
                    || paste::refused_before_delivery(method, error)
                {
                    kr_protocol::receipt::ReceiptState::Refused
                } else {
                    kr_protocol::receipt::ReceiptState::Unknown
                };
                let settled = journal.settle(
                    actor_id,
                    mutation.action_id,
                    state,
                    None,
                    Some(error.to_protocol_error()),
                    now,
                );
                if let Err(failure) = settled {
                    session.note_journal_failure(&failure);
                }
            }
            (_, None) => {}
        }
        drop(session);
        // The record of the hold ends where the hold does, and not with the result's processing.
        holding.end();

        // The boundary is over. What the mutation left behind happens now: input reaches the
        // terminal, and a close that was admitted waits for its acceptance to be written before
        // anything is signalled.
        let (value, after) = outcome?;
        match after {
            AfterEffect::None => {}
            AfterEffect::Close(gate) => state.close_gate = Some((mutation.action_id, gate)),
            AfterEffect::Launch {
                transaction,
                receiver,
            } => {
                return Ok(Answered::Launch {
                    transaction,
                    receiver,
                });
            }
            // The session mutex and the dispatch barrier are both released by now, which is the
            // point: terminal ingestion needs the first and every other mutation needs the second,
            // and neither waits for an upstream.
            AfterEffect::Upstream(handoff) => {
                return Ok(Answered::Upstream {
                    handoff,
                    action_id: mutation.action_id,
                    actor_id: settling,
                });
            }
            // Likewise the writer's word on a paste: the session mutex and the barrier are free
            // while it is awaited.
            AfterEffect::Paste(wait) => {
                return Ok(Answered::Paste {
                    wait,
                    action_id: mutation.action_id,
                    actor_id: settling,
                });
            }
        }
        // What the journal kept is what the effect produced. What this caller is shown of it is
        // decided now, for this caller, and the kept bytes are not touched.
        Ok(Answered::Performed(self.shown(
            caller,
            method,
            value,
            Occasion::First,
        )?))
    }

    /// Returns the answer to a mutation as the caller it is for is shown it.
    ///
    /// The caller's view comes from the rights the daemon decided the mutation under: content is
    /// shown only to a caller that holds `session.view` over the session, however far its history
    /// reaches. The local owner holds no grant and is shown everything.
    fn shown(
        &self,
        caller: &Caller,
        method: Method,
        result: ParamsValue,
        occasion: Occasion,
    ) -> Result<ParamsValue> {
        let disclosure = caller.disclosure(
            caller
                .grant_rights
                .contains(&kr_protocol::rights::ActionRight::SessionView),
        );
        crate::history_filter::retained::shown_result(&disclosure, method, result, occasion)
    }

    /// Returns the bytes the journal keeps as this mutation's intent.
    ///
    /// Ordinarily that is the mutation exactly as it arrived, because the intent is what a
    /// recovering worker reads to know what the action was going to do. The two exceptions carry
    /// something a caller presents to prove it may ask, rather than a fact about the action, and
    /// section 11 keeps such a secret out of every durable record but the ledger's own sealed
    /// copy. The journal is such a record, and so is its write-ahead log.
    ///
    /// A cancellation from a question's source carries the caller token, and a detach carries the
    /// capability its line was given. Both are emptied before the intent is encoded. What remains
    /// says which question was to be cancelled and under whose authority, and which attachment a
    /// detach named, which is the whole of what it was going to do wherever it named one. A detach
    /// that named nothing keeps a null there: its subject is resolved from the capability when it
    /// runs, and the capability is exactly what this record must not hold. That costs a recovery
    /// nothing, because an intent that was never dispatched is not resumed.
    ///
    /// An agent's signal keeps the digest of its conversation, its state and its agent's kind. It
    /// is read, and refused when it is malformed, before the intent is encoded, so a malformed call
    /// leaves nothing of its text. The key of a wait is emptied: the worker holds it in memory
    /// only, and the intent that is recovered is not the wait.
    fn intent_of(mutation: &MutationRequest, method: Method) -> Result<Vec<u8>> {
        let redacted;
        let recorded = match method {
            Method::QuestionCancelOwn => {
                let params: kr_protocol::question::QuestionCancelOwnParams =
                    parse(&mutation.params)?;
                let params = kr_protocol::question::QuestionCancelOwnParams {
                    caller_token: kr_protocol::question::CallerToken::new(Vec::new()),
                    ..params
                };
                redacted = MutationRequest {
                    params: ParamsValue::from_typed(&params)
                        .map_err(|error| WorkerError::InvalidArgument(error.to_string()))?,
                    ..mutation.clone()
                };
                &redacted
            }
            Method::SessionDetach => {
                let params: SessionDetachParams = parse(&mutation.params)?;
                let params = SessionDetachParams {
                    line_token: Nullable::null(),
                    ..params
                };
                redacted = MutationRequest {
                    params: ParamsValue::from_typed(&params)
                        .map_err(|error| WorkerError::InvalidArgument(error.to_string()))?,
                    ..mutation.clone()
                };
                &redacted
            }
            // A signal's call is read, and refused when it is malformed, before anything of it is
            // kept. What is kept is its conversation digest, its state and its agent's kind; the
            // wait's key stays in the worker's memory, so it is emptied here.
            Method::AgentSignalSet => {
                let params: kr_protocol::signal::AgentSignalSetParams = parse(&mutation.params)?;
                Self::check_signal_shape(&params)?;
                redacted = Self::without_the_signals_key(mutation, params)?;
                &redacted
            }
            // The intent keeps the request identifier and empties the link address or file path.
            Method::ItemCreate => {
                redacted = Self::without_the_address(mutation)?;
                &redacted
            }
            _ => mutation,
        };
        kr_cbor::to_canonical_vec(recorded)
            .map_err(|error| WorkerError::InvalidArgument(error.to_string()))
    }

    /// The signal's call with its wait's key emptied, which is the form of it that anything
    /// durable may cover: the key's digest is a hint of the vendor's tool and input, and a digest
    /// of the call that held it would let whoever reads the database test a guess at it.
    fn without_the_signals_key(
        mutation: &MutationRequest,
        params: kr_protocol::signal::AgentSignalSetParams,
    ) -> Result<MutationRequest> {
        let params = kr_protocol::signal::AgentSignalSetParams {
            key: Nullable::null(),
            ..params
        };
        Ok(MutationRequest {
            params: ParamsValue::from_typed(&params)
                .map_err(|error| WorkerError::InvalidArgument(error.to_string()))?,
            ..mutation.clone()
        })
    }

    /// Redact the address or path before storage and hashing. A digest of the original
    /// request would let a reader of the journal test guesses against it.
    fn without_the_address(mutation: &MutationRequest) -> Result<MutationRequest> {
        let params: kr_protocol::question::ItemCreateParams = parse(&mutation.params)?;
        Ok(MutationRequest {
            params: ParamsValue::from_typed(&params.redacted())
                .map_err(|error| WorkerError::InvalidArgument(error.to_string()))?,
            ..mutation.clone()
        })
    }

    /// The mutation as the digests of its receipt cover it: as it arrived, except for a signal,
    /// whose wait's key is emptied first ([`Self::without_the_signals_key`]), and an item,
    /// whose address or path is emptied ([`Self::without_the_address`]).
    fn as_digested(
        mutation: &MutationRequest,
        method: Method,
    ) -> Result<std::borrow::Cow<'_, MutationRequest>> {
        match method {
            Method::AgentSignalSet => {
                let params = parse(&mutation.params)?;
                Self::without_the_signals_key(mutation, params).map(std::borrow::Cow::Owned)
            }
            Method::ItemCreate => Self::without_the_address(mutation).map(std::borrow::Cow::Owned),
            _ => Ok(std::borrow::Cow::Borrowed(mutation)),
        }
    }

    /// Returns the answer a retained action is owed, when this caller has one.
    ///
    /// The de-duplication key is the actor and the action together, so this can only ever find the
    /// calling actor's own action. An identifier reused with a different payload is a conflict, not
    /// a second action.
    ///
    /// What the caller is shown of it is decided now, for the caller as it is now: the stored
    /// result and the receipt are not changed ([`Self::shown`]).
    fn retained(
        &self,
        caller: &Caller,
        mutation: &MutationRequest,
        method: Method,
        digest: kr_protocol::scalars::Digest256,
    ) -> Result<Option<ParamsValue>> {
        let actor_id = &caller.actor_id;
        let (receipt, result) = {
            let mut session = self.runtime.session();
            let Some(journal) = session.journal_mut() else {
                return Ok(None);
            };
            let Some(receipt) = journal.read(actor_id.clone(), mutation.action_id)? else {
                return Ok(None);
            };
            let result = journal.read_result(actor_id, mutation.action_id)?;
            (receipt, result)
        };
        if receipt.payload_digest != digest {
            return Err(WorkerError::IdConflict {
                action: mutation.action_id.to_string(),
            });
        }
        if let Some(bytes) = result {
            let value = kr_cbor::decode(&bytes, &kr_cbor::Limits::DEFAULT)
                .map_err(|error| WorkerError::InvalidArgument(error.to_string()))?;
            return self
                .shown(caller, method, ParamsValue::new(value), Occasion::Replay)
                .map(Some);
        }
        // The action is known and it has no result to return. Section 9 answers that with the
        // receipt as it stands rather than performing the effect a second time or refusing as
        // though the request were malformed: the caller learns the action's real state and can
        // read it again when it settles. Its error, if it has one, is shown as it is to the owner
        // and replaced by a sentence the host composed for anybody else.
        let disclosure = caller.disclosure(
            caller
                .grant_rights
                .contains(&kr_protocol::rights::ActionRight::SessionView),
        );
        encode(&kr_protocol::receipt::ReceiptResponse {
            request_id: mutation.request_id,
            receipt: crate::history_filter::retained::shown_receipt(&disclosure, receipt),
        })
        .map(Some)
    }

    /// Checks the mutation envelope before anything durable happens.
    ///
    /// The envelope is not decoration. Its target names what the effect is for, its grant names
    /// the authority it is claimed under, and its preconditions name what the subject must still
    /// be. A host that parses only the parameters is acting on a request it has not read.
    fn check_envelope(
        &self,
        session: &Session,
        mutation: &MutationRequest,
        entry: &'static kr_protocol::authority::MethodEntry,
        caller: &Caller,
    ) -> Result<()> {
        use kr_protocol::authority::ResourceSelectorKind;

        mutation
            .target
            .validate()
            .map_err(|error| WorkerError::InvalidArgument(error.to_string()))?;
        if mutation.target.environment_id != self.environment_id {
            return Err(WorkerError::StaleTarget {
                detail: format!("this worker belongs to environment {}", self.environment_id),
            });
        }
        let owned = session.id();
        let epoch = session.epoch();
        // The registry says which resources a method names. A method whose selectors include a
        // session must name one; a method that acts on a receipt need not.
        let names_session = entry
            .resource_selectors
            .contains(&ResourceSelectorKind::Session);
        match mutation.target.session_id.as_ref() {
            Some(named) if *named != owned => {
                return Err(WorkerError::StaleTarget {
                    detail: format!("this endpoint serves session {owned}, not {named}"),
                });
            }
            Some(_) => {}
            None if names_session => {
                return Err(WorkerError::InvalidArgument(format!(
                    "{} names the session it acts on",
                    entry.name
                )));
            }
            None => {}
        }
        if let Some(named) = mutation.target.session_epoch.as_ref()
            && *named != epoch
        {
            return Err(WorkerError::StaleTarget {
                detail: format!("session {owned} is at epoch {epoch}"),
            });
        }
        // Most methods act on the session itself, and naming an application instance in the
        // envelope is a request this endpoint cannot serve rather than a field to ignore. The
        // agent and plugin methods do act on one, and for those the envelope must name the same
        // instance at the same binding revision as the parameters: an envelope and a body that
        // disagree are two requests, and so is an envelope that names less than the body does.
        // What the envelope names is part of the subject an uncertain outcome holds back, so a
        // retry that named another revision or none would otherwise be a different subject from
        // the one it repeats.
        let selects_an_instance = entry
            .resource_selectors
            .contains(&ResourceSelectorKind::ApplicationInstance);
        match mutation.target.application_instance_id.as_ref() {
            None if selects_an_instance && Self::params_name_an_instance(entry.method) => {
                return Err(WorkerError::InvalidArgument(format!(
                    "{} names the application instance it acts on",
                    entry.name
                )));
            }
            None => {}
            Some(named) if selects_an_instance => {
                let (acted_on, acted_at) =
                    Self::params_application_target(entry.method, &mutation.params)?;
                if acted_on != *named {
                    return Err(WorkerError::InvalidArgument(
                        "this request names one application instance in its envelope and another \
                         in its parameters"
                            .to_owned(),
                    ));
                }
                if mutation.target.agent_binding_revision.as_ref() != Some(&acted_at) {
                    return Err(WorkerError::InvalidArgument(
                        "this request names one binding revision in its envelope and another in \
                         its parameters"
                            .to_owned(),
                    ));
                }
            }
            Some(_) => {
                return Err(WorkerError::InvalidArgument(
                    "this endpoint serves the session itself, not an application instance"
                        .to_owned(),
                ));
            }
        }
        // What a caller may say about its grant depends on how it reached the host. A local
        // caller's authority is the operating-system caller the listener authenticated, so section
        // 23 leaves its grant null and an identifier presented here would be a claim the worker
        // cannot check. A forwarded caller does act under a grant, and the daemon has already
        // checked which: the request may name it, and it may name no other.
        match mutation.grant_id.as_ref() {
            None => {}
            Some(_) if !caller.is_remote() => {
                return Err(WorkerError::InvalidArgument(
                    "a local caller acts under its authenticated operating-system identity, not a \
                     grant"
                        .to_owned(),
                ));
            }
            Some(named) if caller.grant_id.as_ref() != Some(named) => {
                return Err(WorkerError::InvalidArgument(
                    "this request names a grant the host did not check it against".to_owned(),
                ));
            }
            Some(_) => {}
        }
        Ok(())
    }

    /// The lease a forwarded frame carries, on this worker's own clock.
    ///
    /// What is left of the lease on the machine's clock is anchored on this worker's clock when
    /// the frame arrives, as the accepted deadline is, and is held to the longest a lease can last.
    /// A lease that has already ended is anchored at the moment it arrived, which `permits` reads
    /// as ended.
    fn anchored_dispatch_lease(
        &self,
        lease: &kr_protocol::local::ForwardedLease,
    ) -> kr_transport::lease::DispatchLease {
        let now = self.clock.now();
        let deadline = kr_ipc::clock::remaining_of(
            self.shared_clock.boot_elapsed_ms(),
            lease.deadline_boot_ms.get(),
        )
        .map(|remaining| remaining.min(kr_transport::lease::MAX_LEASE))
        .and_then(|remaining| now.checked_add(remaining))
        .unwrap_or(now);
        kr_transport::lease::DispatchLease {
            lease_id: lease.lease_id,
            generation: lease.controller_generation,
            authority_revision: lease.authority_revision,
            deadline,
        }
    }

    /// Refuses an action whose accepted deadline has passed.
    ///
    /// The deadline is the one the host derived at admission, read on the continuous clock this
    /// worker decides every deadline on.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::WindowExpired`] once the clock has reached the deadline.
    fn check_accepted_deadline(&self, deadline: ContinuousInstant) -> Result<()> {
        if self.clock.now() >= deadline {
            Err(WorkerError::WindowExpired {
                detail: crate::action::window::ACCEPTED_DEADLINE_PASSED.to_owned(),
            })
        } else {
            Ok(())
        }
    }

    /// Refuses a paired device's dispatch that does not hold a live lease from the generation this
    /// worker accepts, for the revision it has acknowledged to that generation and installed.
    ///
    /// Section 9: remote dispatch additionally requires a live worker-held authority lease from the
    /// current controller generation and revision, valid for five seconds at most, checked in the
    /// serial path on the continuous clock. Renewal can occur only after the worker has
    /// acknowledged the revision, and a replacement controller cannot adopt what its predecessor
    /// queued: the envelope and the lease it presents both name a generation, and neither is
    /// taken for another's. A local caller and a stop of what is owned
    /// ([`kr_protocol::local::needs_a_dispatch_lease`]) do not depend on it.
    ///
    /// The authority state and the installed revision are read one after the other and never
    /// nested.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::WindowExpired`] for a lease that has ended, and
    /// [`WorkerError::DispatchLeaseRefused`] for any other lease the worker cannot match.
    fn check_dispatch_lease(&self, caller: &Caller, method: Method) -> Result<()> {
        if caller.ingress != ActorIngress::PairedDevice
            || !kr_protocol::local::needs_a_dispatch_lease(method)
        {
            return Ok(());
        }
        let refused = |detail: &str| {
            Err(WorkerError::DispatchLeaseRefused {
                detail: detail.to_owned(),
            })
        };
        let Some(lease) = caller.dispatch_lease else {
            return refused(
                "a remote dispatch needs a lease from the current controller generation",
            );
        };
        let (accepted, acknowledged) = {
            let authority = self
                .authority
                .lock()
                .expect("the authority lock is not poisoned");
            (authority.accepted_generation, authority.acknowledged)
        };
        if accepted != Some(lease.generation)
            || caller.controller_generation != Some(lease.generation)
        {
            return refused(
                "this dispatch is not under the controller generation this worker accepts",
            );
        }
        if acknowledged != Some((lease.generation, lease.authority_revision)) {
            return refused(
                "this worker has not acknowledged the revision this lease was renewed for",
            );
        }
        let installed = self.runtime.input().lock().revision();
        if installed != Some(lease.authority_revision) {
            return refused("this lease is for a revision this worker does not hold");
        }
        if !lease.permits(self.clock.now(), lease.generation, lease.authority_revision) {
            return Err(WorkerError::WindowExpired {
                detail: "the lease this dispatch was renewed under has ended".to_owned(),
            });
        }
        Ok(())
    }

    /// Refuses an action validated under an authority revision this worker has installed past.
    ///
    /// A local caller has no revision to compare: its authority is the operating-system identity
    /// the socket authenticated, and nothing about an authority revision withdraws that. A
    /// forwarded caller's authority is a grant the daemon checked at a revision, and this worker
    /// installing a later one is exactly the event that withdraws it.
    fn check_validated_revision(&self, caller: &Caller) -> Result<()> {
        self.runtime
            .input()
            .lock()
            .check_validated_revision(caller.validated_revision)
    }

    /// Refuses a request whose authority has run out, and asks for the fence of what it was allowed
    /// to do.
    ///
    /// Read on the machine's own continuous clock, which is the clock the daemon expressed the
    /// deadline on. Called inside the input domain, where the lease is decided, because that is the
    /// only place the answer cannot go stale: a batch that passed the daemon's check can wait here
    /// while the grant behind it ends.
    ///
    /// The refusal alone is not the fence. Input this caller has already handed over and the
    /// terminal has not taken is held to the same deadline by the writer, which checks it before
    /// every piece it offers the terminal, and the lease goes with the release that is asked for
    /// here.
    fn check_authority_deadline(
        &self,
        caller: &Caller,
        attachment_id: AttachmentId,
        epoch: u64,
    ) -> Result<()> {
        let Some(deadline) = caller.authority_deadline_boot_ms else {
            return Ok(());
        };
        if self.shared_clock.boot_elapsed_ms() < deadline {
            return Ok(());
        }
        // Refused at once, which is all a keystroke does about it. Its lease is released by a task
        // that takes the dispatch barrier, so a keystroke never moves a lease that a mutation
        // validated before its marker. Only the lease this request named is released: the
        // attachment may hold a newer one by the time the task runs, and another caller may hold
        // the lease by then, and neither has anything to do with this authority's having ended.
        let _ = self.expired.send((attachment_id, epoch));
        Err(WorkerError::PermissionDenied {
            detail: "the authority this request was admitted under has run out".to_owned(),
        })
    }

    /// Checks the subject preconditions the mutation requires.
    ///
    /// `expected` is a closed map of the subject facts the caller believes. Anything it names that
    /// is no longer true refuses the mutation before it is admitted, so a client acting on a stale
    /// screen cannot resize, take input or close on facts that have moved.
    fn check_preconditions(session: &Session, mutation: &MutationRequest) -> Result<()> {
        let expected = MutationPreconditions::parse(&mutation.expected)?;
        if let Some(state) = expected.session_state
            && state != session.state()
        {
            return Err(WorkerError::PreconditionFailed {
                detail: format!("the session is {}", session.state().as_str()),
            });
        }
        if let Some(epoch) = expected.geometry_epoch
            && epoch.get() != session.geometry().epoch.get()
        {
            return Err(WorkerError::PreconditionFailed {
                detail: format!("the geometry epoch is {}", session.geometry().epoch),
            });
        }
        if let Some(epoch) = expected.input_lease_epoch
            && epoch.get() != session.lease().epoch.get()
        {
            return Err(WorkerError::PreconditionFailed {
                detail: format!("the input lease is at epoch {}", session.lease().epoch),
            });
        }
        if let Some(cursor) = expected.output_cursor
            && cursor != session.output_cursor()
        {
            return Err(WorkerError::PreconditionFailed {
                detail: format!("the output cursor is {}", session.output_cursor()),
            });
        }
        Ok(())
    }

    /// Checks the action window a first admission is bound to and derives its deadline.
    ///
    /// The accepted deadline is the earliest of the window's expiry, receipt time plus the
    /// requested lifetime, and any applicable authority deadline, on the host's suspend-aware
    /// continuous clock. An expired or unknown window admits nothing: section 9 makes replacing a
    /// window a different request, never an automatic retry of this one.
    ///
    /// The third bound is `None` for a local caller, and that is a statement rather than an
    /// omission. A caller on this endpoint acts under the authenticated operating-system identity,
    /// whose authority over its own session does not expire; a caller acting under a grant reaches
    /// this worker through the control daemon, which applies that grant's deadline at first
    /// admission and forwards what is left of the result. The one local caller whose authority
    /// does end is the owner of a host that is exclusively organisation-managed, for a method the
    /// host holds to its membership lease: its third bound is that lease's end.
    fn check_window(
        &self,
        state: &ConnectionState,
        mutation: &MutationRequest,
        received_at: ContinuousInstant,
        caller: &Caller,
    ) -> Result<AcceptedDeadline> {
        // A local caller of a held method on a host that holds its owner to a membership lease
        // has that lease's end as the third bound; any other local caller has none.
        let authority = match caller.authority_deadline_boot_ms {
            None => None,
            Some(end) => Some(
                vouched_deadline(&*self.clock, &*self.shared_clock, end).ok_or_else(|| {
                    WorkerError::WindowExpired {
                        detail: "the membership lease this request answers to has ended".to_owned(),
                    }
                })?,
            ),
        };
        crate::action::window::first_admission(
            &self.windows,
            &mutation.action_window_id,
            state.facts.connection_id,
            self.boot_epoch,
            received_at,
            mutation.requested_ttl_ms,
            authority,
        )
    }

    /// Refuses a first admission that section 9's de-duplication contract does not permit.
    ///
    /// Both checks are about admitting a *new* action, so a retained one has already been answered
    /// above and neither applies to it.
    ///
    /// * A subject that already carries an uncertain outcome admits a new identifier only when the
    ///   request names that outcome and the revision it was read at. That is what stops a service
    ///   from choosing a fresh identifier to evade de-duplication. An answer to a question is
    ///   held back by an uncertain answer to that question alone, not by one to another question
    ///   of the session, and a cancellation, a question and an alert likewise by an uncertain
    ///   request of the same method with the same identity, except that an uncertain request whose
    ///   identity cannot be read holds back every request of its method
    ///   ([`Self::uncertain_outcome_in_the_way`]).
    /// * An actor holds at most eight admitted, unsettled mutations at once, lowered by whatever
    ///   the connection negotiated.
    ///
    /// The first admission reads what the person was shown and publishes a journal that fails; a
    /// pass that asks again, which holds the session itself, is given the value that the first
    /// admission read and leaves the note of a failed journal to it.
    #[allow(clippy::too_many_arguments)]
    fn check_admission_limits(
        &self,
        held: Option<&mut Session>,
        caller: &Caller,
        state: &ConnectionState,
        mutation: &MutationRequest,
        method: Method,
        subject: kr_protocol::scalars::Digest256,
        shown: Option<ShownAtAdmission>,
    ) -> Result<Limited> {
        let actor_id = &caller.actor_id;
        let declared = MutationPreconditions::parse(&mutation.expected)?.supersedes;
        // A person is shown a result through the local owner's commands or a paired device. The
        // workflow ingress serves one close of the session a run started and shows nobody
        // anything, so a quote made through it has been shown to no one.
        let shown = shown.unwrap_or_else(|| {
            ShownAtAdmission(
                declared
                    .filter(|_| {
                        matches!(
                            caller.ingress,
                            ActorIngress::LocalIpc | ActorIngress::PairedDevice
                        )
                    })
                    .and_then(|declared| {
                        self.shown_receipts
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .revision(actor_id, declared.action_id)
                    }),
            )
        });
        let mut taken: Option<std::sync::MutexGuard<'_, Session>> = None;
        let session: &mut Session = match held {
            Some(session) => session,
            None => taken.insert(self.runtime.session()),
        };
        let Some(journal) = session.journal_mut() else {
            return Ok(Limited {
                shown,
                unreadable: None,
            });
        };
        // These two reads are what stops a *new* rich action being admitted twice or past its
        // limit. An authorised stop and a native interrupt are neither, and a store that cannot
        // answer them is not a reason to take away the one way a person has of stopping a running
        // command. The failure is published as the fault it is (by the journal's own read), and
        // the checks it feeds are skipped rather than guessed at; the first admission notes it
        // for the session, from what comes back.
        let volatile_permitted = work_class(method).survives_a_journal_fault();
        let read = Self::uncertain_outcome_in_the_way(journal, actor_id, subject, mutation, method)
            .and_then(|uncertain| journal.outstanding(actor_id).map(|held| (uncertain, held)));
        let (uncertain, outstanding) = match read {
            Ok(pair) => pair,
            Err(error) if volatile_permitted && is_storage_failure(&error) => {
                return Ok(Limited {
                    shown,
                    unreadable: Some(error.to_string()),
                });
            }
            Err(error) => return Err(error),
        };
        let uncertain = uncertain.map(|(action_id, revision)| crate::action::dedup::Uncertain {
            action_id,
            revision,
        });
        drop(taken);
        crate::action::dedup::check_supersession(uncertain, declared, shown.0)?;
        if !crate::action::dedup::bounded_by_outstanding(method) {
            return Ok(Limited {
                shown,
                unreadable: None,
            });
        }
        crate::action::dedup::check_outstanding(
            outstanding,
            crate::action::dedup::outstanding_limit(
                state.peer_limits.max_outstanding_mutations.get(),
            ),
        )?;
        Ok(Limited {
            shown,
            unreadable: None,
        })
    }

    /// Returns the actor's uncertain outcome that a fresh `mutation` for `subject` has to show, if
    /// there is one.
    ///
    /// The newest uncertain outcome for the subject normally blocks the request.
    /// Answers and cancellations identify a question. Questions and items use their request
    /// identifiers, and alerts use their deduplication identifiers. For these methods, an
    /// uncertain receipt blocks a matching identity or any request if its identity is unreadable.
    fn uncertain_outcome_in_the_way(
        journal: &crate::journal::Journal,
        actor_id: &ActorId,
        subject: kr_protocol::scalars::Digest256,
        mutation: &MutationRequest,
        method: Method,
    ) -> Result<Option<(kr_protocol::ids::ActionId, u64)>> {
        use kr_protocol::question::{
            AlertCreateParams, ItemCreateParams, QuestionAnswerParams, QuestionCancelOwnParams,
            QuestionCancelParams, QuestionCreateParams,
        };
        match method {
            Method::QuestionAnswer => Self::uncertain_with_identity(
                journal,
                actor_id,
                subject,
                method,
                mutation,
                |params: &QuestionAnswerParams| params.question_id,
            ),
            Method::QuestionCancel => Self::uncertain_with_identity(
                journal,
                actor_id,
                subject,
                method,
                mutation,
                |params: &QuestionCancelParams| params.question_id,
            ),
            Method::QuestionCancelOwn => Self::uncertain_with_identity(
                journal,
                actor_id,
                subject,
                method,
                mutation,
                |params: &QuestionCancelOwnParams| params.question_id,
            ),
            Method::QuestionCreate => Self::uncertain_with_identity(
                journal,
                actor_id,
                subject,
                method,
                mutation,
                |params: &QuestionCreateParams| params.request_id.clone(),
            ),
            Method::AlertCreate => Self::uncertain_with_identity(
                journal,
                actor_id,
                subject,
                method,
                mutation,
                |params: &AlertCreateParams| params.dedup_id.clone(),
            ),
            // Every local caller is one actor, so without an identity of its own one uncertain
            // item would hold back every later item of the session.
            Method::ItemCreate => {
                let Ok(params) = parse::<ItemCreateParams>(&mutation.params) else {
                    return journal.uncertain_for_subject(actor_id, method, subject);
                };
                journal.uncertain_for_subject_matching(actor_id, method, subject, |intent| {
                    crate::action::dedup::item_holds_back(intent, &params.request_id)
                })
            }
            _ => journal.uncertain_for_subject(actor_id, method, subject),
        }
    }

    /// Returns the actor's newest uncertain outcome of `subject` whose request has the identity
    /// `identity_of` reads from the parameters of `mutation`, or whose identity cannot be read.
    ///
    /// A request whose parameters do not parse is held back by the newest uncertain outcome of its
    /// subject, as it always was, and where nothing holds it back validation refuses it and leaves
    /// its receipt.
    fn uncertain_with_identity<P: kr_protocol::wire::WireMessage, I: PartialEq>(
        journal: &crate::journal::Journal,
        actor_id: &ActorId,
        subject: kr_protocol::scalars::Digest256,
        method: Method,
        mutation: &MutationRequest,
        identity_of: impl Fn(&P) -> I,
    ) -> Result<Option<(kr_protocol::ids::ActionId, u64)>> {
        let Ok(params) = parse::<P>(&mutation.params) else {
            return journal.uncertain_for_subject(actor_id, method, subject);
        };
        let identity = identity_of(&params);
        journal.uncertain_for_subject_matching(actor_id, method, subject, |intent| {
            crate::action::dedup::holds_back(method, intent, &identity, &identity_of)
        })
    }

    /// Refuses an attach by a caller whose grant does not reach the live screen.
    ///
    /// An attachment is drawn the visible screen, which section 10 reaches only for a grant whose
    /// history scope includes it, so the scope the daemon sent with the attach decides, and a
    /// caller that arrives with none has nothing to be drawn it by. Only the local owner needs no
    /// grant. Checked before the attachment is made and before the dispatch marker, so a refusal
    /// leaves nothing behind.
    fn check_screen_reach(caller: &Caller) -> Result<()> {
        if caller.is_local_owner() {
            return Ok(());
        }
        match &caller.history {
            Some(history) if history.include_live_screen => Ok(()),
            Some(_) => Err(WorkerError::PermissionDenied {
                detail: "this grant's history does not include the live screen, so it cannot \
                         attach to the session"
                    .to_owned(),
            }),
            None => Err(WorkerError::PermissionDenied {
                detail: "this attach carries no history scope for the grant it was decided under, \
                         so what it may be drawn is not known"
                    .to_owned(),
            }),
        }
    }

    /// Refuses an answer to a pending request that this caller's history does not reach.
    ///
    /// Only the local owner reaches everything. A caller acting under a grant reaches what the
    /// history scope that came with its frame reaches, and a caller that arrives with none reaches
    /// nothing. The refusal is the text of a request this host does not hold. Checked before the
    /// dispatch marker, so a refusal is recorded as a rejection and nothing is claimed or carried.
    fn check_decision_reached(
        &self,
        caller: &Caller,
        resource_id: kr_protocol::ids::PendingResourceId,
    ) -> Result<()> {
        let reach = caller.disclosure(true);
        Ok(self
            .broker
            .check_reached(resource_id, |resource| reach.reaches_resource(resource))?)
    }

    /// Checks a mutation's target, authority and preconditions without acting on it.
    fn validate(
        &self,
        session: &Session,
        state: &ConnectionState,
        mutation: &MutationRequest,
        method: Method,
        caller: &Caller,
        sweep: Sweep,
    ) -> Result<()> {
        match method {
            Method::SessionAttach => {
                let params: SessionAttachParams = parse(&mutation.params)?;
                Self::check_session(session, params.session_id)?;
                Self::check_screen_reach(caller)
            }
            // An attachment of this session, not only one this connection made. The local owner is
            // the operating-system user the listener has already authenticated, and `kr detach`
            // from another of its windows is the ordinary way to end an attachment whose own
            // terminal has gone. Every other caller acts under a grant, whichever socket it came in
            // on, and an attachment identifier is not permission: it detaches what its own
            // connection created and nothing else. That is decided here, before the dispatch
            // marker, on the attachment the request resolves to, so naming nothing is not a way
            // around it and a refusal is a rejection rather than an outcome nobody can establish.
            // An identifier that names no attachment of this session is still refused.
            Method::SessionDetach => {
                let params: SessionDetachParams = parse(&mutation.params)?;
                let attachment_id = Self::detach_subject(session, &params)?;
                if !caller.is_local_owner() {
                    Self::check_attachment(&state.facts, attachment_id)?;
                }
                if session.attachment_capabilities(attachment_id).is_some() {
                    Ok(())
                } else {
                    Err(WorkerError::UnknownAttachment {
                        attachment: attachment_id.to_string(),
                    })
                }
            }
            Method::SessionClose => {
                let params: kr_protocol::session::SessionCloseParams = parse(&mutation.params)?;
                Self::check_session(session, params.session_id)
            }
            // A program that outlives the session is the person's to ask for at this machine. The
            // kernel's reading of who is calling was taken before the dispatch, and a caller inside
            // the session, or one the kernel would not place, is refused here, before anything is
            // written.
            Method::SessionExternalStart => {
                let params: SessionExternalStartParams = parse(&mutation.params)?;
                Self::check_session(session, params.session_id)?;
                crate::external::admit_caller(state.binding.as_ref())
            }
            Method::AttachmentConfigure => {
                let params: AttachmentConfigureParams = parse(&mutation.params)?;
                Self::check_attachment(&state.facts, params.attachment_id)?;
                if params.claim_geometry {
                    Self::check_capability(
                        session,
                        params.attachment_id,
                        AttachmentCapability::Geometry,
                    )?;
                }
                Ok(())
            }
            Method::TerminalResize => {
                let params: TerminalResizeParams = parse(&mutation.params)?;
                Self::check_attachment(&state.facts, params.attachment_id)?;
                Self::check_capability(
                    session,
                    params.attachment_id,
                    AttachmentCapability::Geometry,
                )
            }
            Method::TerminalGeometryTransfer => {
                // The target is not checked against this connection, and that is the point of the
                // method. Section 8's phone-first, desk-later flow is one device selecting
                // another's terminal, so an actor with the transfer right names any eligible
                // attachment of this session. What it still cannot do is give the size to an
                // attachment the host never granted the geometry right.
                Self::check_capability(
                    session,
                    Self::params_attachment(&mutation.params)?,
                    AttachmentCapability::Geometry,
                )
            }
            Method::InputAcquire => {
                let params: InputAcquireParams = parse(&mutation.params)?;
                Self::check_session(session, params.session_id)?;
                Self::check_attachment(&state.facts, params.attachment_id)?;
                Self::check_capability(session, params.attachment_id, AttachmentCapability::Input)
            }
            Method::InputRelease => {
                let params: InputReleaseParams = parse(&mutation.params)?;
                Self::check_session(session, params.session_id)?;
                Self::check_attachment(&state.facts, params.attachment_id)
            }
            // The connection's ownership of the attachment is checked here, before the claim, and
            // again inside the boundary: the capability, the holder and the epoch do not show it.
            Method::InputPastePath => {
                let params: kr_protocol::paste::InputPastePathParams = parse(&mutation.params)?;
                Self::check_session(session, params.session_id)?;
                Self::check_attachment(&state.facts, params.attachment_id)?;
                Self::check_capability(session, params.attachment_id, AttachmentCapability::Input)?;
                // A share's device is drawn the previewed screen, by the scope the attach
                // recorded, and a share's grant is no one's file to paste: whatever else its
                // attachment holds, the host pastes nothing for it.
                if session.is_drawn_the_previewed_screen(params.attachment_id) {
                    return Err(WorkerError::Paste(
                        kr_protocol::paste::PasteReason::NotAvailable,
                    ));
                }
                Ok(())
            }
            Method::InputInterrupt => {
                let params: InputInterruptParams = parse(&mutation.params)?;
                Self::check_session(session, params.session_id)?;
                Self::check_attachment(&state.facts, params.attachment_id)?;
                Self::check_capability(session, params.attachment_id, AttachmentCapability::Input)
            }
            Method::ShellLaunch => {
                let params: kr_protocol::root::ShellLaunchParams = parse(&mutation.params)?;
                Self::check_session(session, params.session_id)?;
                // Every shell and every exec reads a NUL as the end of a string, so a command that
                // holds one would install and run as something shorter than the caller named.
                let holds_nul = match &params.command {
                    kr_protocol::root::LaunchCommand::Arguments(arguments) => {
                        arguments.iter().any(|argument| argument.contains('\0'))
                    }
                    kr_protocol::root::LaunchCommand::QuotedCommand(command) => {
                        command.contains('\0')
                    }
                };
                if holds_nul {
                    return Err(WorkerError::InvalidArgument(
                        "a launch's command holds a NUL character, which a shell reads as the end \
                         of the command"
                            .to_owned(),
                    ));
                }
                // Section 23's row for this method: the terminal-input right, the *current* input
                // lease, a qualified root editor, an empty prompt behind a fence, the recorded
                // working-directory revision and the session's launch profile. The first three are
                // here; the rest are the machine's, because they are facts about the reader.
                let attachment_id = Self::launching_attachment(session, state)?;
                Self::check_capability(session, attachment_id, AttachmentCapability::Input)?;
                if !session.config().shell_mode.claims_managed_editor() {
                    return Err(WorkerError::ShellIntegrationUnsupported {
                        detail:
                            "this session runs a stock shell, so a launch installs no command in \
                             its editor"
                                .to_owned(),
                    });
                }
                if !session.config().launch_profile.fenced_launch {
                    return Err(WorkerError::ShellIntegrationUnsupported {
                        detail: "this session's launch profile does not admit a fenced launch, so \
                                 no command is installed in its editor"
                            .to_owned(),
                    });
                }
                Ok(())
            }
            Method::AttachmentViewport => {
                let params: AttachmentViewportParams = parse(&mutation.params)?;
                Self::check_attachment(&state.facts, params.attachment_id)
            }
            // Every question method names the session it acts in, and this endpoint serves one
            // session. Everything else a question can be refused for is checked here too, because
            // this runs *before* the dispatch marker: an unbound caller, a malformed form, a
            // reused request identifier and a question somebody else already answered are all
            // refusals, and a refusal recorded after the marker would say the effect might have
            // happened when nothing did.
            Method::QuestionCreate => {
                let params: kr_protocol::question::QuestionCreateParams = parse(&mutation.params)?;
                Self::check_session(session, params.session_id)?;
                let source = Self::bound_source(state)?;
                Ok(self.questions.check_create(&source, &params)?)
            }
            Method::QuestionCancelOwn => {
                let params: kr_protocol::question::QuestionCancelOwnParams =
                    parse(&mutation.params)?;
                Self::check_session(session, params.session_id)?;
                let source = Self::bound_source(state)?;
                self.questions
                    .check_own(&source, params.question_id, &params.caller_token)?;
                let revision = self.questions.question(params.question_id)?.revision;
                self.sweep_questions(sweep)?;
                Ok(self
                    .questions
                    .check_resolvable(params.question_id, revision, None)?)
            }
            Method::AlertCreate => {
                let params: kr_protocol::question::AlertCreateParams = parse(&mutation.params)?;
                Self::check_session(session, params.session_id)?;
                Self::bound_source(state)?;
                Ok(())
            }
            // A link item is refused here, before the marker, for everything a refusal can rest
            // on: the session, the binding, the program that carries it, privacy mode, the form of
            // the address, a changed address under a used request identifier and the session's
            // limits. Every sentence is fixed and none repeats the address.
            Method::ItemCreate => {
                let params: kr_protocol::question::ItemCreateParams = parse(&mutation.params)?;
                Self::check_session(session, params.session_id)?;
                let source = Self::bound_source(state)?;
                self.questions.check_item_program(&source)?;
                if session.privacy().is_enabled() {
                    return Err(WorkerError::PermissionDenied {
                        detail: "privacy mode is on for this session, so it offers no link to a \
                                 phone"
                            .to_owned(),
                    });
                }
                self.sweep_questions(sweep)?;
                Ok(self
                    .questions
                    .check_item_create(&source, &params, self.question_clock())?)
            }
            // A caller found outside the session, or whose place cannot be read, is refused here,
            // before anything is recorded. Whether the caller is near enough to the foreground
            // program to change a record is decided when the signal is applied, and a caller that
            // is not changes nothing and raises nothing.
            Method::AgentSignalSet => {
                let params: kr_protocol::signal::AgentSignalSetParams = parse(&mutation.params)?;
                Self::check_session(session, params.session_id)?;
                Self::check_signal_shape(&params)?;
                Self::bound_source(state)?;
                Ok(())
            }
            // The answering surface needs `question.respond` and nothing else, so what is decided
            // here is reach, never view: a question this caller's history does not reach, and
            // that its grant does not name while it is open, is refused as one the session does
            // not hold, before anything about it is said.
            Method::QuestionAnswer => {
                let params: kr_protocol::question::QuestionAnswerParams = parse(&mutation.params)?;
                Self::check_session(session, params.session_id)?;
                let reach = caller.disclosure(true);
                self.sweep_questions(sweep)?;
                Ok(self.questions.check_resolvable_reaching(
                    params.question_id,
                    params.expected_revision,
                    Some(&params.answer),
                    |question| reach.reaches_question(question),
                )?)
            }
            Method::QuestionCancel => {
                let params: kr_protocol::question::QuestionCancelParams = parse(&mutation.params)?;
                Self::check_session(session, params.session_id)?;
                let reach = caller.disclosure(true);
                self.sweep_questions(sweep)?;
                Ok(self.questions.check_resolvable_reaching(
                    params.question_id,
                    params.expected_revision,
                    None,
                    |question| reach.reaches_question(question),
                )?)
            }
            // Every agent mutation names one subject, and the subject names this session. What
            // the broker checks is everything about the instance and the binding; this is the
            // envelope check the other methods make here, and nothing more.
            Method::AgentPromptSubmit | Method::AgentPromptQueue => {
                let params: kr_protocol::agent::AgentPromptParams = parse(&mutation.params)?;
                Self::check_session(session, params.target.subject.session_id)
            }
            Method::AgentTurnSteer => {
                let params: kr_protocol::agent::AgentSteerParams = parse(&mutation.params)?;
                Self::check_session(session, params.target.subject.session_id)
            }
            Method::AgentTurnCancel => {
                let params: kr_protocol::agent::AgentCancelParams = parse(&mutation.params)?;
                Self::check_session(session, params.target.subject.session_id)
            }
            // An answer decides something the answerer has to be able to read, so what is decided
            // here is reach, as it is for a question: an approval this caller's history does not
            // reach, and that its grant does not name while it can still be decided, is refused as
            // one this host does not hold, before anything is claimed.
            Method::AgentApprovalRespond => {
                let params: kr_protocol::agent::AgentApprovalRespondParams =
                    parse(&mutation.params)?;
                Self::check_session(session, params.target.subject.session_id)?;
                self.check_decision_reached(caller, params.resource_id)
            }
            Method::PluginActionInvoke => {
                let params: kr_protocol::agent::PluginActionInvokeParams = parse(&mutation.params)?;
                Self::check_session(session, params.target.subject.session_id)?;
                // A call that names a pending request is held to that request's reach, whatever
                // the action is; that the action answers one is checked on its route.
                match params.resource_id.as_ref() {
                    Some(resource_id) => self.check_decision_reached(caller, *resource_id),
                    None => Ok(()),
                }
            }
            // An action belongs to the actor that submitted it, or to the host owner over anybody
            // else's, and the receipt itself is the subject: nothing else about the request decides
            // whether it may be cancelled. Whose it is, and whether there is one at all, are what
            // the cancellation itself answers.
            Method::ActionCancel => {
                let _: kr_protocol::receipt::ActionCancelParams = parse(&mutation.params)?;
                Ok(())
            }
            _ => Err(WorkerError::InvalidArgument(format!(
                "{} is not a mutation this worker serves",
                method.as_str()
            ))),
        }
    }

    /// Expires the questions that are due, when the pass is the first admission's, so that the
    /// check of a question that follows reads it as it stands: the question methods' checks read
    /// and change nothing.
    fn sweep_questions(&self, sweep: Sweep) -> Result<()> {
        if sweep == Sweep::Run {
            self.questions.sweep(self.question_clock())?;
        }
        Ok(())
    }

    /// Wraps one broker admission as the work that happens once the session boundary ends.
    fn handoff(&self, admitted: crate::broker::MutationAdmission, kind: UpstreamKind) -> Prepared {
        self.handoff_claiming(admitted, kind, None)
    }

    /// The same, for an operation that carries an offer the control daemon claimed: the hold goes
    /// with it, and what the operation comes to is what the offer is reported as.
    fn handoff_claiming(
        &self,
        admitted: crate::broker::MutationAdmission,
        kind: UpstreamKind,
        claim: Option<crate::daemon_link::ClaimHold>,
    ) -> Prepared {
        Prepared::Upstream(Box::new(UpstreamHandoff {
            broker: Arc::clone(&self.broker),
            admitted,
            kind,
            claim,
        }))
    }

    /// Takes the bytes a component wrote as the answer to an approval, or says why there are none.
    ///
    /// A component that could not write them has not answered the request, and the table does not
    /// stand in for it. If the request was resolved while the component worked, the caller is told
    /// that instead: a native answer that came first has won, and nothing is lost by the component's
    /// failure.
    fn encoded_bytes(
        &self,
        encoded: Encoded,
        expected: Option<kr_protocol::ids::BrokerBindingId>,
        target: &kr_protocol::agent::AgentMutationTarget,
        resource_id: kr_protocol::ids::PendingResourceId,
        now: kr_protocol::scalars::TimestampMs,
    ) -> Result<Vec<u8>> {
        if expected.is_some_and(|binding_id| binding_id != encoded.binding_id) {
            return Err(crate::broker::BrokerError::PreconditionFailed {
                detail: "the answer was written by another binding than the one this call names"
                    .to_owned(),
            }
            .into());
        }
        match encoded.bytes {
            Ok(bytes) => Ok(bytes),
            Err(why) => {
                self.broker
                    .check_resource_answerable(target, resource_id, now)?;
                Err(crate::broker::BrokerError::ResourceUnavailable {
                    detail: format!(
                        "the component that read this request could not write its answer: {}",
                        why.words()
                    ),
                }
                .into())
            }
        }
    }

    /// Refuses, before the dispatch marker, everything the effect itself would refuse.
    ///
    /// Section 9 makes a refusal this host can decide a rejection rather than an outcome nobody
    /// can establish, so these are asked here rather than inside the effect. Two rules keep that
    /// from changing what a caller is told. They run *after* the envelope, the ownership and the
    /// generic preconditions, which is where they ran when the effect made them; and inside each
    /// method they are asked in the order the effect asks them.
    fn decidable(
        &self,
        session: &Session,
        mutation: &MutationRequest,
        method: Method,
        caller: &Caller,
        preparation: Option<Made>,
    ) -> Result<Option<Prepared>> {
        // Whether this session is still running, for the methods that need it to be. Each of those
        // effects asks this first, so this does too.
        if matches!(
            method,
            Method::SessionAttach
                | Method::TerminalResize
                | Method::TerminalGeometryTransfer
                | Method::InputAcquire
        ) {
            session.require_live()?;
        }
        match method {
            Method::SessionAttach => {
                let params: SessionAttachParams = parse(&mutation.params)?;
                // Everything the attachment table would refuse: the session's attachment limit, a
                // semantic attachment claiming geometry, a terminal attachment with no dimensions,
                // and dimensions this host does not serve.
                session.attachable(&params).map(|()| None)
            }
            // Whether this worker can hold a program outside the session's job where it runs, and
            // whether what was asked is within the bounds.
            Method::SessionExternalStart => {
                let params: SessionExternalStartParams = parse(&mutation.params)?;
                session.require_live()?;
                crate::external::admit_request(&params, session.worker_profile())?;
                Ok(None)
            }
            Method::AttachmentConfigure => {
                let params: AttachmentConfigureParams = parse(&mutation.params)?;
                // Whether this attachment can hold a claim at all, which a semantic one cannot.
                session
                    .configurable(params.attachment_id, params.claim_geometry)
                    .map(|()| None)
            }
            Method::TerminalResize => {
                let params: TerminalResizeParams = parse(&mutation.params)?;
                // The size, the ownership and the epoch, in the order the resize asks them: an
                // impossible size is an impossible size before it is anybody's to set.
                session
                    .resizable(
                        params.attachment_id,
                        params.dimensions,
                        params.expected_geometry_epoch.get(),
                    )
                    .map(|()| None)
            }
            Method::TerminalGeometryTransfer => {
                let params: kr_protocol::attachment::TerminalGeometryTransferParams =
                    parse(&mutation.params)?;
                // The epoch and then the claim, which is the order the transfer asks them.
                Self::check_geometry_epoch(session, params.expected_geometry_epoch)?;
                session.transferable(params.attachment_id).map(|()| None)
            }
            Method::InputAcquire => {
                let params: InputAcquireParams = parse(&mutation.params)?;
                // A takeover of a lease that has already moved is refused as a lost lease whatever
                // else is wrong with it, because that is what the lease itself answers first.
                if let Some(epoch) = params.expected_epoch.as_ref() {
                    Self::check_lease_epoch(session, *epoch)?;
                }
                session
                    .input_compatible(params.attachment_id)
                    .map(|()| None)
            }
            Method::InputRelease => {
                let params: InputReleaseParams = parse(&mutation.params)?;
                // Whether this attachment holds the lease at the epoch it names, which is what the
                // release itself answers, and then whether the typing the request counts has all
                // arrived. A position that has not been reached is a refusal with no effect, so it
                // is decided here and not after the marker, where it would stand as an outcome
                // nobody can establish and hold back the release that is sent again without it.
                Self::check_lease_holder(session, params.attachment_id, params.epoch)?;
                if let Some(barrier) = params.after_input.as_ref() {
                    session.check_position(params.attachment_id, barrier)?;
                }
                Ok(None)
            }
            Method::SessionDetach => {
                let params: SessionDetachParams = parse(&mutation.params)?;
                // The position of a detach is decided here for the same reason. A detach does not
                // depend on the lease, so an epoch that has ended is no refusal.
                if let Some(barrier) = params.after_input.as_ref() {
                    let attachment_id = Self::detach_subject(session, &params)?;
                    session.check_position(attachment_id, barrier)?;
                }
                Ok(None)
            }
            Method::ShellLaunch => {
                let params: kr_protocol::root::ShellLaunchParams = parse(&mutation.params)?;
                // A launch that carries a position names the holder and the epoch it marked, and
                // a launch of another holder or epoch, or of a position the typing has not reached,
                // is refused with nothing reserved and nothing written on the lane.
                if let Some(barrier) = params.after_input.as_ref() {
                    session.check_launch_barrier(barrier)?;
                }
                Ok(None)
            }
            Method::InputInterrupt => {
                let params: InputInterruptParams = parse(&mutation.params)?;
                Self::check_lease_holder(session, params.attachment_id, params.epoch).map(|()| None)
            }
            // A paste: the first pass finds it fit to be prepared, and the second is given the
            // claim that was made. The claim is a call to the control daemon, so it is made
            // outside the boundary, with the receipt still `accepted`.
            Method::InputPastePath => {
                let params: kr_protocol::paste::InputPastePathParams = parse(&mutation.params)?;
                match preparation {
                    None => {
                        // The lease is the caller's before anything is read or claimed: a stale
                        // lease or holder is the caller's to hear first.
                        Self::check_lease_holder(session, params.attachment_id, params.epoch)
                            .map_err(|_| {
                                WorkerError::Paste(
                                    kr_protocol::paste::PasteReason::TerminalControlChanged,
                                )
                            })?;
                        Ok(Some(Prepared::NeedsPreparation(Box::new(Asked::Paste(
                            Box::new(PasteRequest { params }),
                        )))))
                    }
                    Some(Made::Pasted(claimed)) => {
                        (*claimed).map(|claimed| Some(Prepared::Paste(Box::new(claimed))))
                    }
                    Some(Made::Prepared(_) | Made::Encoded(_)) => {
                        Err(WorkerError::InvalidArgument(
                            "a paste's claim is not another action's prepared effect".to_owned(),
                        ))
                    }
                }
            }
            Method::AttachmentViewport => {
                let params: AttachmentViewportParams = parse(&mutation.params)?;
                // The size this window reports, whether this attachment is shown a terminal at
                // all, and whether it may put its window where the report asks. A semantic
                // attachment has no viewport to report.
                session
                    .viewportable(params.attachment_id, params.dimensions, params.position.0)
                    .map(|()| None)
            }
            // The agent mutations and the plugin action. The broker admits each one here,
            // before the dispatch marker: section 9 makes a refusal this host can decide a
            // rejection rather than an outcome nobody can establish, and everything the broker
            // decides is decidable without touching the upstream. What comes back is the
            // admission itself, and it crosses the marker with the mutation. What that buys is
            // not that nothing can change afterwards — the marker and the bytes still follow —
            // but that everything this host could refuse has been refused on *this* side of the
            // marker, and that an answer's one transmission is reserved from here, so a change
            // that lands later cannot turn into a second answer.
            Method::AgentPromptSubmit | Method::AgentPromptQueue => {
                let params: kr_protocol::agent::AgentPromptParams = parse(&mutation.params)?;
                let admitted = self.broker.admit_prompt(
                    &Self::broker_caller(caller),
                    &params,
                    MutationPreconditions::parse(&mutation.expected)?.draft_revision,
                    method == Method::AgentPromptQueue,
                    kr_ipc::now_ms(),
                )?;
                Ok(Some(self.handoff(admitted, UpstreamKind::Mutation)))
            }
            Method::AgentTurnSteer => {
                let params: kr_protocol::agent::AgentSteerParams = parse(&mutation.params)?;
                let admitted = self.broker.admit_steer(
                    &Self::broker_caller(caller),
                    &params,
                    kr_ipc::now_ms(),
                )?;
                Ok(Some(self.handoff(admitted, UpstreamKind::Mutation)))
            }
            Method::AgentTurnCancel => {
                let params: kr_protocol::agent::AgentCancelParams = parse(&mutation.params)?;
                let admitted = self.broker.admit_cancel(
                    &Self::broker_caller(caller),
                    &params,
                    kr_ipc::now_ms(),
                )?;
                Ok(Some(self.handoff(admitted, UpstreamKind::Mutation)))
            }
            Method::AgentApprovalRespond => {
                let params: kr_protocol::agent::AgentApprovalRespondParams =
                    parse(&mutation.params)?;
                self.wait_before_admission();
                let now = kr_ipc::now_ms();
                let caller = Self::broker_caller(caller);
                let admitted = match preparation {
                    // The component that read the request has written its answer: the broker
                    // checks all of it again, and adopts the bytes only if they answer the request.
                    Some(Made::Encoded(encoded)) => {
                        let bytes = self.encoded_bytes(
                            encoded,
                            None,
                            &params.target,
                            params.resource_id,
                            now,
                        )?;
                        self.broker
                            .admit_encoded_approval(&caller, &params, &bytes, now)?
                    }
                    Some(Made::Prepared(_) | Made::Pasted(_)) => {
                        return Err(WorkerError::InvalidArgument(
                            "an approval's answer is not an action's prepared effect".to_owned(),
                        ));
                    }
                    None => {
                        // A request a component read is answered by that component, which is asked
                        // outside the boundary; the receipt stays `accepted` while it is.
                        if let Some(request) = self.broker.answer_encoding(
                            &params.target,
                            params.resource_id,
                            &params.option_id,
                            now,
                        )? {
                            return Ok(Some(Prepared::NeedsPreparation(Box::new(Asked::Encode(
                                Box::new(request),
                            )))));
                        }
                        self.broker.admit_approval(&caller, &params, now)?
                    }
                };
                Ok(Some(self.handoff(admitted, UpstreamKind::Approval)))
            }
            Method::PluginActionInvoke => {
                let params: kr_protocol::agent::PluginActionInvokeParams = parse(&mutation.params)?;
                let binding_id = self.broker.binding_for(
                    &params.plugin_id,
                    params.target.subject.application_instance_id,
                )?;
                let registered = self.broker.registered_action(binding_id, &params.action)?;
                let (preparation, encoded) = match preparation {
                    Some(Made::Prepared(prepared)) => (Some(*prepared), None),
                    Some(Made::Encoded(encoded)) => (None, Some(encoded)),
                    Some(Made::Pasted(_)) => {
                        return Err(WorkerError::InvalidArgument(
                            "a paste's claim is not an action's prepared effect".to_owned(),
                        ));
                    }
                    None => (None, None),
                };
                // What was prepared is what the first pass checked: the same binding, under the
                // same declaration, whichever route the declaration names now. A package replaced
                // while its action was prepared is a different action, and the plan prepared for
                // the first is carried by no route of the second.
                if let Some(prepared) = preparation.as_ref()
                    && (prepared.binding_id != binding_id
                        || registered.as_ref() != Some(&prepared.declared))
                {
                    return Err(crate::broker::BrokerError::PreconditionFailed {
                        detail: format!(
                            "{} was prepared under one declaration and another is registered now",
                            params.action
                        ),
                    }
                    .into());
                }
                // The rights this call intersects are the action's own: the ones its declared
                // class needs. A caller acting under a grant holds them, or the call is refused
                // here, before the marker. An action nobody registered is refused below for that.
                if let Some(registered) = registered.as_ref() {
                    Self::check_action_rights(caller, &params.action, &registered.rights)?;
                    // A call names a pending request only when its action answers one. The rule
                    // stands here, before a route is chosen, so that every route refuses it the
                    // same way and none reads the resource first. The presentation and host
                    // cancellation routes each refused a resource in their own words, and the
                    // component route had no such rule. One call here covers the presentation,
                    // answer, host cancellation and component routes, on both passes of a
                    // component action.
                    crate::broker::Broker::check_resource_named(registered, &params)?;
                }
                // An action that answers a pending request through the connector table's decision
                // destination is admitted as that answer: the transaction an approval answer
                // makes, with the action's own checks inside it, and no component involved.
                // An action the host carries out itself, by redrawing the package's own document, is
                // admitted on the right its class needs, checked above, and on what the broker
                // holds now; it is answered with its receipt, and nothing leaves the host.
                if let Some(registered) = registered.as_ref()
                    && registered.presentation
                {
                    self.broker.admit_presentation(binding_id, &params)?;
                    return Ok(Some(Prepared::Presentation(params.action)));
                }
                // The arguments are the declared ones, on each route an action is carried by. A
                // presentation action reads none, and is checked by no one.
                if let Some(registered) = registered.as_ref() {
                    crate::broker::Broker::check_declared_arguments(registered, &params)?;
                }
                let answers = registered
                    .as_ref()
                    .is_some_and(|registered| registered.decision.is_some());
                if answers {
                    self.wait_before_admission();
                    let now = kr_ipc::now_ms();
                    let broker_caller = Self::broker_caller(caller);
                    let admitted = match encoded {
                        // The binding's component has written the answer to the request it read:
                        // the broker checks everything again, and adopts the bytes only if they
                        // answer the request.
                        Some(encoded) => {
                            let resource_id =
                                params.resource_id.as_ref().copied().ok_or_else(|| {
                                    crate::broker::BrokerError::invalid(format!(
                                        "{} answers a pending request, and this call names none",
                                        params.action
                                    ))
                                })?;
                            let bytes = self.encoded_bytes(
                                encoded,
                                Some(binding_id),
                                &params.target,
                                resource_id,
                                now,
                            )?;
                            self.broker.admit_encoded_plugin_answer(
                                &broker_caller,
                                binding_id,
                                &params,
                                &bytes,
                                now,
                            )?
                        }
                        None => {
                            // A request the binding's component read is answered by that
                            // component, which is asked outside the boundary.
                            if let Some(request) = self
                                .broker
                                .plugin_answer_encoding(binding_id, &params, now)?
                            {
                                return Ok(Some(Prepared::NeedsPreparation(Box::new(
                                    Asked::Encode(Box::new(request)),
                                ))));
                            }
                            self.broker.admit_plugin_answer(
                                &broker_caller,
                                binding_id,
                                &params,
                                now,
                            )?
                        }
                    };
                    return Ok(Some(self.handoff(
                        admitted,
                        UpstreamKind::PluginAnswer {
                            action: params.action,
                        },
                    )));
                }
                // An action the host carries out itself as a cancellation of the running turn is
                // admitted with the declaration as its plan: the same token, issued and spent, and
                // the same checks a component's plan passes, with nothing asked of a component.
                if registered
                    .as_ref()
                    .is_some_and(|registered| registered.host_cancel)
                {
                    let admitted = self.broker.admit_host_cancel(
                        &Self::broker_caller(caller),
                        binding_id,
                        &params,
                        kr_ipc::now_ms(),
                    )?;
                    return Ok(Some(self.handoff(admitted, UpstreamKind::PluginAction)));
                }
                self.broker.check_invocable(
                    &Self::broker_caller(caller),
                    binding_id,
                    &params,
                    kr_ipc::now_ms(),
                )?;
                // An action the package's component prepares. Preparing it is a call to another
                // process, so it is not made here, inside the boundary: this pass finds the action
                // fit to be prepared and hands it back with the receipt still `accepted`, and the
                // second pass is given what was prepared. It admits the invocation, which issues
                // and spends the token, and validates the prepared effect against it in one step.
                if registered
                    .as_ref()
                    .is_some_and(|registered| registered.component)
                {
                    let broker_caller = Self::broker_caller(caller);
                    let Some(prepared) = preparation else {
                        let request = self.broker.prepare_request(
                            &broker_caller,
                            mutation.action_id,
                            binding_id,
                            &params,
                        )?;
                        return Ok(Some(Prepared::NeedsPreparation(Box::new(Asked::Prepare(
                            Box::new(request),
                        )))));
                    };
                    let effect = prepared.effect?;
                    // Held through the admission and the validation: whatever refuses the action
                    // from here on, dropping the claim reports the offer as one that was never made.
                    let claim = prepared.claim;
                    let admitted = self.broker.admit_plugin_action(
                        &broker_caller,
                        binding_id,
                        &params,
                        prepared.draft,
                        kr_ipc::now_ms(),
                    )?;
                    if let Err(error) = self.broker.validate_effect(&admitted, &effect) {
                        // The admission spent a token and holds a permit; a refused plan leaves
                        // neither behind.
                        self.broker.abandon(&admitted);
                        return Err(error.into());
                    }
                    return Ok(Some(self.handoff_claiming(
                        admitted,
                        UpstreamKind::PluginAction,
                        claim,
                    )));
                }
                // The refusal this host makes for the rest, whatever the caller does. It is
                // decided here, before the marker, so it is a rejection rather than an outcome
                // nobody can establish: such an action needs an upstream method this host does
                // not send for a plugin, and the broker transmits nothing it has not validated
                // against the invocation it was prepared under.
                Err(crate::broker::BrokerError::UnsupportedCapability {
                    detail: format!(
                        "{} is admitted, and this host does not send the upstream method it \
                         declares yet, so nothing is transmitted for it",
                        params.action
                    ),
                }
                .into())
            }
            Method::ActionCancel => {
                let params: kr_protocol::receipt::ActionCancelParams = parse(&mutation.params)?;
                let Some(journal) = session.journal() else {
                    return Err(WorkerError::JournalUnavailable {
                        detail: "this session retains no receipts, so none can be cancelled"
                            .to_owned(),
                    });
                };
                let target = Self::cancellation_target(journal, caller, params.action_id)?;
                let receipt = journal.read(target, params.action_id)?.ok_or_else(|| {
                    WorkerError::InvalidArgument(format!(
                        "no receipt for action {}",
                        params.action_id
                    ))
                })?;
                // An intent this host has already settled is not a pending action. A receipt past
                // its dispatch marker cannot be taken back, and one already rejected or cancelled
                // has nothing left to cancel: both are refusals this host can decide, and deciding
                // the second inside the effect would turn a repeated cancellation into an
                // uncertain outcome rather than the plain refusal it is.
                if receipt.state != kr_protocol::receipt::ReceiptState::Accepted {
                    return Err(WorkerError::InvalidArgument(format!(
                        "action {} is already {} and cannot be cancelled here",
                        params.action_id, receipt.state
                    )));
                }
                Ok(None)
            }
            _ => Ok(None),
        }
    }

    /// Returns the registry entry that governs a request from this ingress.
    ///
    /// Anything unlisted, unreachable from this ingress or at an unsupported version has no entry,
    /// and the request is refused before a parameter is parsed. The ingress is the one the daemon
    /// vouched for rather than the socket this frame arrived on, so a method the registry keeps to
    /// private IPC is refused for a paired device even though the frame came over a Unix socket.
    fn entry(
        method: Method,
        version: MethodVersion,
        ingress: ActorIngress,
    ) -> Option<&'static kr_protocol::authority::MethodEntry> {
        // A method the registry lists and this worker has no row for is not one it serves: the
        // table is what a level of the protocol fixes of a worker, and a method outside it is
        // refused as unlisted, before anything is parsed or journalled.
        if !kr_protocol::worker_surface::serves(method) {
            return None;
        }
        match kr_protocol::method::decide(method.as_str(), version, ingress) {
            kr_protocol::authority::AuthorityDecision::Listed(entry) => Some(entry),
            kr_protocol::authority::AuthorityDecision::Denied(_) => None,
        }
    }

    /// Refuses a geometry change that quotes an epoch the session has moved past.
    ///
    /// The refusal is the one the session itself makes: a caller working from a view of the size
    /// that has already changed is not the owner of the size it is describing. Deciding it here
    /// rather than inside the effect is what makes it a rejection rather than an uncertain
    /// outcome, and moving the decision must not change what the caller is told.
    fn check_geometry_epoch(
        session: &Session,
        expected: kr_protocol::ids::GeometryEpoch,
    ) -> Result<()> {
        if expected == session.geometry().epoch {
            Ok(())
        } else {
            Err(WorkerError::NotGeometryOwner)
        }
    }

    /// Refuses an input mutation that quotes an epoch the lease has moved past.
    fn check_lease_epoch(
        session: &Session,
        expected: kr_protocol::ids::InputLeaseEpoch,
    ) -> Result<()> {
        if expected.get() == session.lease().epoch.get() {
            Ok(())
        } else {
            Err(WorkerError::LeaseLost)
        }
    }

    /// Refuses an input mutation from an attachment that does not hold the lease it quotes.
    fn check_lease_holder(
        session: &Session,
        attachment_id: AttachmentId,
        epoch: kr_protocol::ids::InputLeaseEpoch,
    ) -> Result<()> {
        let lease = session.lease();
        if lease.holder.as_ref() == Some(&attachment_id) && lease.epoch.get() == epoch.get() {
            Ok(())
        } else {
            Err(WorkerError::LeaseLost)
        }
    }

    /// Returns the actor whose action a cancellation may reach.
    ///
    /// The caller's own first: the de-duplication key is the actor and the action together, so
    /// that lookup can only ever find the caller's own action. Anything else is another actor's,
    /// which section 23's row permits only under host-owner authority, and at a worker that is the
    /// local owner's alone.
    fn cancellation_target(
        journal: &crate::journal::Journal,
        caller: &Caller,
        action_id: kr_protocol::ids::ActionId,
    ) -> Result<ActorId> {
        if journal.read(caller.actor_id.clone(), action_id)?.is_some() {
            return Ok(caller.actor_id.clone());
        }
        let Some((actor_id, _)) = journal.find_any(action_id)? else {
            return Err(WorkerError::InvalidArgument(format!(
                "no receipt for action {action_id}"
            )));
        };
        crate::action::cancel::check(
            crate::action::cancel::Subject::OtherActor,
            caller.is_local_owner(),
            &caller.actor_id,
            action_id,
        )?;
        Ok(actor_id)
    }

    /// Refuses a request that names a session this worker does not own.
    ///
    /// A worker owns exactly one session. A request that arrives on this endpoint naming another
    /// session is not a request for this session with a typo in it; acting on it would let a
    /// caller close one session by addressing another.
    fn check_session(session: &Session, named: SessionId) -> Result<()> {
        Self::check_owned_session(session.id(), named)
    }

    /// The same, against the identity of the session the input domain belongs to.
    fn check_owned_session(owned: SessionId, named: SessionId) -> Result<()> {
        if named == owned {
            Ok(())
        } else {
            Err(WorkerError::InvalidArgument(format!(
                "this endpoint serves session {owned}, not {named}"
            )))
        }
    }

    /// Refuses an operation on an attachment this connection does not own.
    ///
    /// An attachment identifier is not permission. A connection acts on the attachments it
    /// created, and nothing else.
    /// Returns the attachment a launch is attributed to.
    ///
    /// The current lease holder, and it has to be one of this connection's own. A line the reader
    /// accepts because of this launch belongs to the client that asked for it, so a caller that
    /// does not hold the keys cannot put one there under somebody else's name.
    fn launching_attachment(session: &Session, state: &ConnectionState) -> Result<AttachmentId> {
        let holder = session.lease().holder.0.ok_or(WorkerError::LeaseLost)?;
        if !state.facts.holds_attachment(holder) {
            return Err(WorkerError::LeaseLost);
        }
        Ok(holder)
    }

    fn check_attachment(facts: &ConnectionFacts, attachment_id: AttachmentId) -> Result<()> {
        if facts.holds_attachment(attachment_id) {
            Ok(())
        } else {
            Err(WorkerError::UnknownAttachment {
                attachment: attachment_id.to_string(),
            })
        }
    }

    /// Returns the attachment a transfer names, whether or not this connection created it.
    fn params_attachment(params: &ParamsValue) -> Result<AttachmentId> {
        let params: TerminalGeometryTransferParams = parse(params)?;
        Ok(params.attachment_id)
    }

    /// Refuses an operation the attachment was not granted.
    fn check_capability(
        session: &Session,
        attachment_id: AttachmentId,
        capability: AttachmentCapability,
    ) -> Result<()> {
        Self::check_granted(
            session.attachment_capabilities(attachment_id).as_ref(),
            attachment_id,
            capability,
        )
    }

    /// The same, against what the input domain recorded the attachment was granted.
    fn check_granted(
        granted: Option<&CanonicalSet<AttachmentCapability>>,
        attachment_id: AttachmentId,
        capability: AttachmentCapability,
    ) -> Result<()> {
        let granted = granted.ok_or_else(|| WorkerError::UnknownAttachment {
            attachment: attachment_id.to_string(),
        })?;
        if granted.contains(&capability) {
            Ok(())
        } else {
            Err(WorkerError::InvalidArgument(format!(
                "this attachment does not hold {}",
                capability.as_str()
            )))
        }
    }

    /// Serves `session.read`: the session's metadata and current state, and its last command to a
    /// caller whose history reaches it.
    ///
    /// The command block is a command line and the directory it ran in, which is what a person
    /// typed and where: retained history, which the shared filter decides by the moment the command
    /// started. The local owner reads it; any other caller reads it only when a history scope came
    /// with the read and reaches back that far, and otherwise the rest of the read, which is
    /// metadata, is served without it. The daemon narrows a paired device's own read by the same
    /// rule.
    ///
    /// The session is taken for no longer than [`crate::published::TAKE_BOUND`]. A session that is
    /// held longer, by a call that waits for a disk, is answered by
    /// [`Self::session_read_while_held`].
    fn session_read(&self, params: &ParamsValue, caller: &Caller) -> Result<ParamsValue> {
        let params: SessionReadParams = parse(params)?;
        let Some(session) = self.runtime.session_within(crate::published::TAKE_BOUND) else {
            return self.session_read_while_held(&params);
        };
        Self::check_session(&session, params.session_id)?;
        let running = session.state().is_running();
        let filter = caller.history_filter(Method::SessionRead.entry());
        let last_command_block = session.last_command_block().filter(|block| {
            filter.as_ref().is_some_and(|filter| {
                filter
                    .admit_at(
                        crate::history_filter::Surface::EventPage,
                        block.started_at_ms.get(),
                    )
                    .is_ok()
            })
        });
        encode(&SessionReadResult {
            session: session.summary(),
            endpoint: Nullable(running.then(|| self.endpoint.as_text())),
            launch_profile: Nullable(running.then(|| session.config().launch_profile.clone())),
            last_command_block: Nullable(last_command_block),
            outstanding_launches: Nullable(
                running
                    .then(|| session.outstanding_launches())
                    .flatten()
                    .map(U64::new),
            ),
            metrics: Some(kr_protocol::metrics::WorkerMetrics::of(
                &self.metrics_of(&session),
            ))
            .filter(|counted| !counted.is_empty()),
            held: false,
        })
    }

    /// Serves `session.command.result`: where one command of the session stands, to a program at
    /// this machine that waits for its end.
    ///
    /// The caller's right comes first, before the session is taken and before any state or count of
    /// commands is read: the right to view the session and a history that reaches back to the
    /// session's start, which the owner has and a viewer has only when its grant gives history from
    /// the start. A caller without it is answered `gone`, with no serial and no other member. The
    /// question is decided again at every poll, and a right withdrawn between two polls is refused
    /// by the authority check that follows every read.
    ///
    /// A question that binds a wait is refused while this worker serves more than half of the
    /// connections it admits (`MAX_CONNECTIONS / 2`, the asking connection among them): waits keep
    /// a connection for as long as they run, and the same listener serves the attachments and the
    /// control daemon's link. It is a count at the moment of the question and keeps no place: later
    /// connections can still fill the listener, and a refused client need not go away. A question
    /// that names a serial, a wait that is bound already, is answered at any count. The refusal
    /// comes after the right is decided, so a caller without the right is told nothing of the load.
    ///
    /// One deadline, [`crate::published::TAKE_BOUND`] from the moment the question passed those
    /// checks, covers every wait that follows: the fence's note, the session's take and the fence's
    /// lease. Whichever runs out is answered `busy`, which a waiter takes as 'ask again'; a timeout
    /// is never read as an unchanged fence. The method runs inside [`off_the_executor`], so the
    /// waits block no task of the executor.
    ///
    /// An answer decided before privacy mode turned on is not decided again after it: the fence's
    /// transitions are noted before the session is taken, and the answer is made under the fence's
    /// lease, as the text of records is. An answer that a transition overtook is `gone`; a
    /// transition raised after the lease was taken waits for the lease to end before it commits.
    /// The lease covers the making of the answer and not the writing of its bytes, which has a
    /// bound of its own, five seconds from the start of the write: a reader that does not read can
    /// get the bytes after the commit. The reader is a process of the same account on the same
    /// computer, so the answer does not leave the computer.
    fn session_command_result(&self, params: &ParamsValue, caller: &Caller) -> Result<ParamsValue> {
        use crate::attention_fence::Leased;
        use kr_protocol::session_command_result::{
            CommandResultState, SessionCommandResultParams, SessionCommandResultResult,
        };
        let params: SessionCommandResultParams = parse(params)?;
        let admitted = caller
            .history_filter(Method::SessionCommandResult.entry())
            .is_some_and(|filter| {
                filter
                    .admit_at(crate::history_filter::Surface::EventPage, 0)
                    .is_ok()
            });
        if !admitted {
            return encode(&SessionCommandResultResult::only(CommandResultState::Gone));
        }
        if params.serial.0.is_none()
            && self.connections.load(std::sync::atomic::Ordering::Acquire) > MAX_CONNECTIONS / 2
        {
            return Err(WorkerError::ResourceUnavailable {
                detail: "this worker serves too many connections to begin another wait".to_owned(),
            });
        }
        let until = std::time::Instant::now() + crate::published::TAKE_BOUND;
        let busy = || encode(&SessionCommandResultResult::only(CommandResultState::Busy));
        let Ok(noted) = self.attention_fence.note_until(until) else {
            return busy();
        };
        let Some(mut session) = self.runtime.session_until(until) else {
            return busy();
        };
        Self::check_session(&session, params.session_id)?;
        let mut answer = session.command_result(params.wait_id, params.serial.0.map(U64::get));
        drop(session);
        #[cfg(feature = "testing")]
        self.result_stall.stand();
        // The key is one that no daemon's generation can be, so a daemon's acknowledgement of the
        // fence never covers this lease. An answer that says `gone` carries nothing to hold back.
        if answer.state != CommandResultState::Gone {
            match self.attention_fence.lease_until(noted, u64::MAX, until) {
                Leased::Held(_) => {}
                Leased::Refused => {
                    answer = SessionCommandResultResult::only(CommandResultState::Gone);
                }
                Leased::Busy => return busy(),
            }
        }
        encode(&answer)
    }

    /// Answers `session.read` for a session that something else holds.
    ///
    /// The answer is the summary the session published, with the lifecycle state and the count of
    /// launches that wait for the reader read from the input domain and not from the summary: the
    /// summary is set a moment after a close is admitted, and a read that copied its state could
    /// say that a session is live while it is closing. The count is what the host's sleep demand
    /// reads, so a held session still shows its demand. The answer carries no session content, so a
    /// caller gets no more than the read that takes the session would give it.
    ///
    /// The answer follows the domain and the copy, and so says `Live` of a session whose root has
    /// exited while a storage call holds the session: only the supervision sees the exit, and it
    /// waits for the session. It can say `Closed` with no closure record in the moment between the
    /// domain's change and the copy's publication. See [`crate::published`] for both, and for the
    /// older copy of a stage that a reader's record of what it heard can take.
    ///
    /// The answer says `held`, and nothing else sets that member: the daemon's sleep scan reads it
    /// to keep what it had counted for the session, because the counts in this answer are what the
    /// worker last recorded and not what the session holds.
    fn session_read_while_held(&self, params: &SessionReadParams) -> Result<ParamsValue> {
        let held = self.runtime.published().answer(self.runtime.input());
        Self::check_owned_session(held.summary.session_id, params.session_id)?;
        let running = held.summary.state.is_running();
        encode(&SessionReadResult {
            session: held.summary,
            endpoint: Nullable(running.then(|| self.endpoint.as_text())),
            launch_profile: Nullable::null(),
            last_command_block: Nullable::null(),
            outstanding_launches: Nullable(held.outstanding_launches.map(U64::new)),
            metrics: None,
            held: true,
        })
    }

    /// Serves `session.screen.preview`: the visible lines a viewer holding a history scope would
    /// first see, which an issuer is shown before a share that includes them exists.
    ///
    /// Only the local owner reads it: the owner is the issuer of every share, and a caller acting
    /// under a grant has no business with a screen it is not itself given. The lines come from the
    /// buffer that is showing and nothing else, and they pass through the same filter every other
    /// surface does, built from the scope the caller names: a scope that does not include the live
    /// screen is given none. The cut is the preview's own, and a row the grid had to cut counts as
    /// one; the caller that must show the whole screen refuses a cut one.
    fn session_screen_preview(&self, params: &ParamsValue, caller: &Caller) -> Result<ParamsValue> {
        if !caller.is_local_owner() {
            return Err(WorkerError::PermissionDenied {
                detail: "only this host's owner previews a session's screen".to_owned(),
            });
        }
        let params: kr_protocol::sharing::SessionScreenPreviewParams = parse(params)?;
        let session = self.runtime.session();
        Self::check_session(&session, params.session_id)?;
        let filter = crate::history_filter::HistoryFilter::new(
            crate::history_filter::ViewerScope::from_history(&params.history, true),
        );
        let visible = session.engine().visible_text();
        let screen = filter
            .preview_live_screen(visible.lines.iter().map(String::as_str))
            .map(|mut preview| {
                preview.truncated |= visible.cut;
                preview
            });
        encode(&kr_protocol::sharing::SessionScreenPreviewResult {
            screen: Nullable(screen),
        })
    }

    /// Serves `events.snapshot`: present state, and one page of the resources that go with it.
    ///
    /// The resources are paged because a host's arbitration is as large as its upstreams made it,
    /// and this is also where a paged recovery is continued. A first page copies the state and
    /// cuts the pages from that copy, so what the host does next cannot make two pages into two
    /// different states. A continuation names the copy it belongs to, and a copy that has ended -
    /// read to its end, outlived its deadline, or given up so another connection could recover -
    /// is refused, because the client can always start a new one.
    ///
    /// A read that came with a history scope is given only the resources that scope reaches, as
    /// [`Self::resource_filter`] says. A fresh snapshot on a connection whose subscription is held
    /// to a scope keeps that subscription's live moment, and what it carries replaces what the
    /// subscription's later transitions are decided by; one on a connection delivering no such
    /// subscription reaches from now, and keeps nothing.
    fn events_snapshot(
        &self,
        state: &ConnectionState,
        params: &ParamsValue,
        caller: &Caller,
    ) -> Result<ParamsValue> {
        let params: EventsSnapshotParams = parse(params)?;
        let mut session = self.runtime.session();
        Self::check_session(&session, params.session_id)?;
        // What the answer costs before a single resource is in it, which is what the page has to
        // fit beside. The session and its attachments decide that, so it is measured and not
        // assumed, and a frame that cannot hold it and one resource is refused before this host
        // freezes anything for this connection.
        let bounds = Self::recovery_bounds(
            state,
            Self::answer_bytes(&session.snapshot(Self::no_resources())),
        )?;
        // What a fresh snapshot replaces for the subscription this connection is delivering, if it
        // is held to a scope. It is replaced once the answer is one this connection is sent, still
        // under this lock: a refused snapshot leaves the subscription's transitions decided by
        // the snapshot its client holds.
        let mut replacing = None;
        let page = match params.agent_resources_from.as_ref() {
            None => {
                let subscribed = session.scoped_subscription(state.facts.connection_id);
                let filter = Self::resource_filter(caller, Method::EventsSnapshot, || {
                    subscribed.map_or_else(|| kr_ipc::now_ms().get(), |(_, began)| began)
                });
                let recovered = self.begin_recovery(state, bounds, filter.as_ref());
                if let (Some(filter), Some((attachment_id, _))) = (filter, subscribed) {
                    replacing = Some((
                        attachment_id,
                        filter,
                        recovered.page.cursor,
                        recovered.shown,
                    ));
                }
                recovered.page
            }
            Some(from) => self
                .recoveries
                .resume(
                    state.facts.connection_id,
                    from.snapshot_id.get(),
                    from.after_resource_id,
                    self.clock.now(),
                    bounds,
                )
                .ok_or_else(|| WorkerError::ResyncRequired {
                    detail: "the snapshot this continues has ended, so the rest of it is no \
                             longer readable: take a fresh snapshot from its first page"
                        .to_owned(),
                })?,
        };
        let answer = session.snapshot(Self::agent_resource_snapshot(page));
        Self::within_the_frame(state, &answer)?;
        let encoded = encode(&answer)?;
        if let Some((attachment_id, filter, cursor, shown)) = replacing {
            session.hold_resources(
                attachment_id,
                state.facts.connection_id,
                filter,
                cursor,
                shown,
            );
        }
        Ok(encoded)
    }

    /// Serves `shell.launch.surface`: whether a launch could be made at the root editor now, who
    /// holds the session's input, the shell's name and the agents the host has a package for.
    ///
    /// The editor and the input lease are what the live screen shows, so a caller whose grant does
    /// not reach it is told neither. The read touches no disk and starts no process.
    fn shell_launch_surface(
        &self,
        state: &ConnectionState,
        params: &ParamsValue,
        caller: &Caller,
    ) -> Result<ParamsValue> {
        let params: kr_protocol::root::ShellLaunchSurfaceParams = parse(params)?;
        let session = self.runtime.session();
        Self::check_session(&session, params.session_id)?;
        let answer = crate::launch_surface::answer(
            &session,
            Self::reaches_the_live_screen(caller),
            self.connector_sources.launch_offers(),
            |attachment_id| state.facts.holds_attachment(attachment_id),
        );
        Self::within_the_frame(state, &answer)?;
        encode(&answer)
    }

    /// Returns whether the caller's grant reaches the live screen.
    ///
    /// The editor and the input lease are what the live screen shows. The control daemon refuses
    /// every read of that screen to a grant whose scope leaves it out, whatever history the grant
    /// reaches, and the launch surface keeps the same rule.
    fn reaches_the_live_screen(caller: &Caller) -> bool {
        caller
            .history_filter(Method::ShellLaunchSurface.entry())
            .is_some_and(|filter| {
                filter.scope().sees_the_session() && filter.scope().includes_the_live_screen()
            })
    }

    /// Serves `agent.instances`: the session's live agent instances and one page of the agent
    /// resources that wait on a person, and nothing of the screen.
    ///
    /// The instances and the resources are the two parts of [`Self::events_snapshot`] a view of an
    /// agent's conversation needs. They are paged and filtered exactly as that read pages and
    /// filters them, so a continuation names the copy a first page was cut from. A first page
    /// replaces the connection's one copy, as a first page of `events.snapshot` does. The read
    /// changes nothing a subscription holds or is shown: it is a read of present state and takes
    /// no part in the subscription's moment.
    ///
    /// A caller that is not the local owner and arrives with no history scope is refused, as every
    /// read narrowed to a grant's scope is, because an unfiltered resource page would show it
    /// everything the session holds.
    fn agent_instances(
        &self,
        state: &ConnectionState,
        params: &ParamsValue,
        caller: &Caller,
    ) -> Result<ParamsValue> {
        let params: AgentInstancesParams = parse(params)?;
        let session = self.runtime.session();
        Self::check_session(&session, params.session_id)?;
        Self::history_of(caller, Method::AgentInstances, "the agent instances")?;
        let instances = session.agent_instances();
        let bounds = Self::recovery_bounds(
            state,
            Self::answer_bytes(&AgentInstancesResult {
                agent_resources: Self::no_resources(),
                agent_instances: instances.clone(),
            }),
        )?;
        let page = match params.agent_resources_from.as_ref() {
            None => {
                let filter = Self::resource_filter(caller, Method::AgentInstances, || {
                    kr_ipc::now_ms().get()
                });
                self.begin_recovery(state, bounds, filter.as_ref()).page
            }
            Some(from) => self
                .recoveries
                .resume(
                    state.facts.connection_id,
                    from.snapshot_id.get(),
                    from.after_resource_id,
                    self.clock.now(),
                    bounds,
                )
                .ok_or_else(|| WorkerError::ResyncRequired {
                    detail: "the page this continues has ended, so the rest of it is no longer \
                             readable: read again from the first page"
                        .to_owned(),
                })?,
        };
        let answer = AgentInstancesResult {
            agent_resources: Self::agent_resource_snapshot(page),
            agent_instances: instances,
        };
        Self::within_the_frame(state, &answer)?;
        encode(&answer)
    }

    /// Answers `agent.conversation`: whether this session has a conversation that its host serves.
    ///
    /// It is asked under the rights and the history bound of `agent.instances`, in the same order:
    /// the session is checked first, then the caller's history scope, so a caller that may not
    /// read the agents is told what a caller of a session that does not exist is told, and the
    /// answer holds a state and no text.
    ///
    /// The state comes from the broker's mark of service: `served` where a qualified connector's
    /// table routes an agent's own words for an instance of the session now, or did at a moment the
    /// caller's history reaches; `absent` for a shell, an agent that runs in a terminal alone, a
    /// package that routes no words and the time before an agent's first instance. The answer is
    /// the read's own state, never the reader's guess: a reader that cannot ask, or is refused,
    /// has no answer at all.
    fn agent_conversation(&self, params: &ParamsValue, caller: &Caller) -> Result<ParamsValue> {
        let params: kr_protocol::agent::AgentConversationParams = parse(params)?;
        let session = self.runtime.session();
        Self::check_session(&session, params.session_id)?;
        let filter = Self::history_of(
            caller,
            Method::AgentConversation,
            "the conversation service",
        )?;
        encode(&kr_protocol::agent::AgentConversationResult {
            state: self.broker.conversation_service(&filter),
        })
    }

    /// Returns how much of a recovery one page may carry, or refuses the peer outright.
    ///
    /// A page is cut to what is left of the frame once the rest of the answer is in it, so what a
    /// recovery needs is the answer's own size plus room for one resource. A resource is bounded
    /// ([`crate::recovery::MAX_RECOVERY_RESOURCE_BYTES`]), so a peer that cannot be served is
    /// known from its declared frame alone, before this host changes anything for it, and the same
    /// decision holds for every later call on that connection however large the state becomes.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::InvalidArgument`] when the frame cannot carry the answer and one
    /// resource.
    fn recovery_bounds(
        state: &ConnectionState,
        empty: usize,
    ) -> Result<crate::recovery::PageBounds> {
        let frame = Self::frame_bytes(state);
        if frame < empty.saturating_add(crate::recovery::MAX_RECOVERY_RESOURCE_BYTES) {
            return Err(WorkerError::InvalidArgument(format!(
                "this connection said it can receive {frame} bytes in a control frame, and this \
                 answer needs {empty} of them before one resource of this session's state, which \
                 takes up to {} more",
                crate::recovery::MAX_RECOVERY_RESOURCE_BYTES
            )));
        }
        Ok(crate::recovery::PageBounds {
            resources: MAX_SNAPSHOT_RESOURCES,
            bytes: frame.saturating_sub(empty),
        })
    }

    /// What a subscription answer costs before a single resource is in it.
    ///
    /// The session's agent instances are measured as they are, read under the lock that starts
    /// the subscription's queue. Every other part that varies is measured at its widest - the
    /// cursors, the gap this subscription may have to report, and the recovery's own counters and
    /// continuation - because none of them is known until the session has been read further, and
    /// a page cut against a narrower measurement would be cut too generously.
    fn subscription_answer_bytes(
        state: &ConnectionState,
        agent_instances: &kr_protocol::projection::AgentInstanceList,
    ) -> usize {
        Self::answer_bytes(&EventsSubscribeResult {
            stream_id: state.stream_id.clone(),
            from_cursor: U64::new(u64::MAX),
            oldest_retained_cursor: U64::new(u64::MAX),
            gap: Nullable::some(Self::widest_gap()),
            agent_resources: Self::no_resources(),
            agent_instances: agent_instances.clone(),
        })
    }

    /// Returns what one control frame may carry to this peer, beside its stream header.
    fn frame_bytes(state: &ConnectionState) -> usize {
        usize::try_from(state.peer_limits.max_control_frame_len.get())
            .unwrap_or(usize::MAX)
            .saturating_sub(kr_protocol::limits::MAX_STREAM_HEADER_LEN)
    }

    /// Refuses an answer the peer said it cannot receive.
    ///
    /// A page is cut to what is left of the frame once the rest of the answer is in it, and the
    /// first resource of a page is carried whatever it measures, because a page that refused it
    /// would never advance. Those two together leave one case: a peer whose frame cannot hold the
    /// answer and one resource. Sending it would be sending a frame that peer must discard, so it
    /// is refused here, and the refusal says what the frame would have to be.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::InvalidArgument`] when the answer exceeds what the peer declared.
    fn within_the_frame<T: serde::Serialize>(state: &ConnectionState, answer: &T) -> Result<()> {
        let measured = Self::answer_bytes(answer);
        let frame = Self::frame_bytes(state);
        if measured > frame {
            return Err(WorkerError::InvalidArgument(format!(
                "this answer is {measured} bytes and this connection said it can receive {frame}: \
                 one resource of this session's state does not fit a frame that size"
            )));
        }
        Ok(())
    }

    /// Copies what the broker holds for this connection and returns the first page of it.
    ///
    /// The copy and the cursor are taken in the same call, under the broker's own lock, which is
    /// what makes the pages that follow one state taken at one position. A copy for a read held to
    /// a filter is filtered before it is kept and paged, so every page of it, the ones read later
    /// included, carries only what that filter admits, and the pages stay as full as the frame
    /// allows. What comes back beside the page is every resource the whole copy carries that has
    /// not ended, which is what the view was shown.
    fn begin_recovery(
        &self,
        state: &ConnectionState,
        bounds: crate::recovery::PageBounds,
        filter: Option<&crate::history_filter::HistoryFilter>,
    ) -> Recovered {
        let mut snapshot = self.broker.resource_snapshot();
        let mut shown = std::collections::BTreeSet::new();
        if let Some(filter) = filter {
            snapshot.resources.retain(|resource| {
                filter
                    .admit_resource(
                        resource.kind,
                        resource.resource_id,
                        resource.recorded_at.get(),
                        resource.state,
                    )
                    .is_ok()
            });
            shown.extend(
                snapshot
                    .resources
                    .iter()
                    .filter(|resource| !resource.state.is_terminal())
                    .map(|resource| resource.resource_id),
            );
        }
        let page = self.recoveries.begin(
            state.facts.connection_id,
            snapshot.cursor,
            snapshot.resources,
            self.clock.now(),
            bounds,
            &|| !state.withdrawn.is_set(),
        );
        Recovered { page, shown }
    }

    /// The filter a read of the broker's pending resources is held to, or `None` for a read that
    /// is shown them all.
    ///
    /// Section 10: without a named scope, a pending-resource snapshot cannot bypass the history
    /// filter. A read that came with a history scope, a paired device's through the daemon, is
    /// held to that scope by [`crate::history_filter::HistoryFilter::admit_resource`], as a live
    /// view that began at the moment `live_from_ms` gives: see
    /// [`crate::history_filter::ViewerScope::live_from`]. The local owner, and a read that came
    /// with no scope, are shown every resource and every transition, as they always were. That is
    /// these two reads' own rule and not [`Self::history_of`]'s, which refuses a caller under a
    /// grant whose scope did not come with its read.
    fn resource_filter(
        caller: &Caller,
        method: Method,
        live_from_ms: impl FnOnce() -> u64,
    ) -> Option<crate::history_filter::HistoryFilter> {
        caller.history.as_ref()?;
        let scoped = caller.history_filter(method.entry())?;
        Some(crate::history_filter::HistoryFilter::new(
            scoped.scope().clone().live_from(live_from_ms()),
        ))
    }

    /// Measures an answer that carries no resource, which is what a page has to fit beside.
    fn answer_bytes<T: serde::Serialize>(answer: &T) -> usize {
        crate::snapshot::wire::measure(answer).map_or(usize::MAX, |cost| cost.bytes)
    }

    /// The page an answer is measured with: no resource in it, and every other field at its widest.
    ///
    /// What the counters and the continuation will be is not known when the room for a page is
    /// worked out, and a measurement taken with them at their narrowest would leave a page cut too
    /// generously: a snapshot that continues, or a run and a position with large numbers in them,
    /// would then push the answer past the frame after the page had been cut for it.
    fn no_resources() -> kr_protocol::projection::AgentResourceSnapshot {
        kr_protocol::projection::AgentResourceSnapshot {
            snapshot_id: U64::new(u64::MAX),
            stream_generation: U64::new(u64::MAX),
            cursor: U64::new(u64::MAX),
            resources: Vec::new(),
            continue_after: Nullable::some(kr_protocol::ids::PendingResourceId::new(
                kr_protocol::scalars::Uuid::from_bytes([0xff; 16]),
            )),
        }
    }

    /// The widest gap a subscription answer can carry, for the same reason.
    fn widest_gap() -> kr_protocol::recovery::HistoryGap {
        kr_protocol::recovery::HistoryGap {
            cause: Some(kr_protocol::recovery::HistoryGapCause::ArchiveIncomplete),
            from_cursor: U64::new(u64::MAX),
            to_cursor: U64::new(u64::MAX),
        }
    }

    /// Puts one page of a recovery on the wire.
    fn agent_resource_snapshot(
        page: crate::recovery::RecoveryPage,
    ) -> kr_protocol::projection::AgentResourceSnapshot {
        kr_protocol::projection::AgentResourceSnapshot {
            snapshot_id: U64::new(page.snapshot),
            stream_generation: U64::new(page.cursor.generation),
            cursor: U64::new(page.cursor.sequence),
            resources: page.resources,
            continue_after: Nullable(page.continue_after),
        }
    }

    /// Serves `history.page`: the session's retained output, to the caller's history.
    ///
    /// The local owner reads all of it. A caller whose read came with the history scope of the grant
    /// the daemon decided it under reads what that scope reaches, and a page is a byte range while a
    /// scope is a moment in time, so the range is narrowed through the record of when the output was
    /// produced ([`crate::output_times`]): a scope that begins at a moment is served from the start
    /// of the first interval the record proves was written at or after it, and nothing before that.
    /// Output the record does not time after that point is served, since cursors only grow; output
    /// before it is never claimed, timed or not. A caller with no scope that is not the owner is
    /// refused, whichever socket it came in on, and so is any caller but the owner once the
    /// session is closed.
    fn history_page(
        &self,
        state: &ConnectionState,
        params: &ParamsValue,
        caller: &Caller,
    ) -> Result<ParamsValue> {
        let Some(filter) = caller.history_filter(Method::HistoryPage.entry()) else {
            let refused = if caller.ingress == ActorIngress::PairedDevice {
                "a paired device"
            } else {
                "a caller acting under a grant"
            };
            return Err(WorkerError::PermissionDenied {
                detail: format!(
                    "this host does not serve retained history to {refused} whose read came with no \
                     history scope"
                ),
            });
        };
        let Some(bound) = filter.first_moment(crate::history_filter::Surface::EventPage) else {
            return Err(WorkerError::PermissionDenied {
                detail: "this grant's history does not reach the session's retained output"
                    .to_owned(),
            });
        };
        let params: HistoryPageParams = parse(params)?;
        // A page that filled the control frame exactly would not fit once its own metadata was
        // encoded around it, so the request is clamped to what the frame can actually carry, and
        // to what the peer said it can receive.
        let limit = state
            .peer_limits
            .max_control_frame_len
            .get()
            .saturating_sub(kr_protocol::limits::MAX_STREAM_HEADER_LEN as u64)
            .min(MAX_REPLAY_PAGE_BYTES)
            .min(params.max_bytes.get());
        let reach = if bound == 0 {
            crate::history::Reach::Whole
        } else {
            // The record is read with the session let go: the read loop that takes the output in
            // waits for that lock, and the record is a file. The end of the output is taken first,
            // so that output written while the record is read is still ahead of the reader.
            let (end, times) = {
                let session = self.runtime.session();
                Self::check_page_session(&session, params.session_id, caller)?;
                (session.output_cursor(), session.output_time_index())
            };
            match times.and_then(|times| times.first_cursor_from(bound)) {
                Some(first) => crate::history::Reach::From(first),
                None => crate::history::Reach::Nothing { end },
            }
        };
        // What a terminal takes for a file or a picture is a file's bytes, and needs a file grant
        // of its own that the scope a read carries never states, so only a reader that holds one
        // by being the local owner is given it: no attachment is, of the live stream. The text of
        // a clipboard write or a notification goes, of the live stream, to the attachment that
        // holds the input lease alone, so the same reader is not paged it either.
        let files = if filter.scope().reads_files() {
            crate::history::Files::Served
        } else {
            crate::history::Files::Withheld
        };
        let session = self.runtime.session();
        Self::check_page_session(&session, params.session_id, caller)?;
        let page = session.history_page_within(params.from_cursor.get(), limit, reach, files)?;
        encode(&page)
    }

    /// Checks that a page of retained output is asked of the session this endpoint serves, and, for
    /// a caller that is not the local owner, that the session is not closed.
    ///
    /// A worker goes on answering while the closure it recorded is delivered, and the daemon
    /// serves a device nothing of a closed session, so a read forwarded in that interval is
    /// refused here as it would be there. It is decided under the session's lock, so a page is
    /// read from a session that is not closed or not at all.
    fn check_page_session(session: &Session, named: SessionId, caller: &Caller) -> Result<()> {
        Self::check_session(session, named)?;
        if caller.is_local_owner() {
            return Ok(());
        }
        session.require_live()
    }

    /// Serves `events.subscribe`: the screen, the resources the broker arbitrates, and everything
    /// that follows them.
    ///
    /// A read that came with a history scope is held to it, as [`Self::resource_filter`] says: its
    /// first page and every later page carry only what the scope reaches, and every transition
    /// after the snapshot is decided the same way before it is queued for this view. A live view's
    /// moment is the one the attachment's first such subscription began at, kept for the
    /// attachment. A subscription with no scope is told everything, as before, whatever an earlier
    /// subscription of the attachment was held to.
    fn events_subscribe(
        &self,
        state: &mut ConnectionState,
        params: &ParamsValue,
        caller: &Caller,
    ) -> Result<ParamsValue> {
        let params: EventsSubscribeParams = parse(params)?;
        Self::check_attachment(&state.facts, params.attachment_id)?;
        let mut session = self.runtime.session();
        Self::check_session(&session, params.session_id)?;
        // The session's agent instances, read under the lock that starts the queue below. The
        // session announces under this lock too, so an announcement is either in this list or
        // among the events that follow it, and the list's sequence says which.
        let agent_instances = session.agent_instances();
        // Before anything of this connection changes. A subscription replaces the stream the
        // attachment was being served through, and a refusal after that would leave a client with
        // neither the stream it had nor the one it asked for. What decides the refusal is this
        // peer's own frame against the answer's fixed parts, this session's instances and the room
        // one resource needs.
        let bounds = Self::recovery_bounds(
            state,
            Self::subscription_answer_bytes(state, &agent_instances),
        )?;
        let from = params
            .from_cursor
            .as_ref()
            .map_or_else(|| session.output_cursor(), |cursor| cursor.get());
        // The screen comes first, under the same lock that starts the live queue. The restoration
        // ends at the cursor it names and the live queue begins there, so the two meet exactly and
        // nothing arrives twice or goes missing at the handover. Its order matters for one more
        // reason: what that screen could not carry decides how this attachment is served, so the
        // queue is started in the presentation the screen it was actually given supports.
        let joined = session.join(params.attachment_id)?;
        let stream = session.subscribe(params.attachment_id)?;
        // A projected attachment's screen is queued now, through the subscription that has just
        // been created, so it is charged to that subscriber's own bound. It is the first thing in
        // the queue and therefore still the first thing the client receives.
        session.install_projection(params.attachment_id)?;
        // The broker's own state, taken while this session's lock is still held. Delivery to views
        // runs under that lock, so no transition can be published between the queue starting above
        // and this snapshot: a resolution is in the state described here or in the events that
        // follow it, and the cursor says which.
        // The page is cut to what is left of the frame once the rest of this answer is in it. The
        // screen this subscription is drawn is not in the same frame; the cursors and the stream
        // identifier are.
        let filter = Self::resource_filter(caller, Method::EventsSubscribe, || {
            session.live_view_began(params.attachment_id, kr_ipc::now_ms().get())
        });
        let recovered = self.begin_recovery(state, bounds, filter.as_ref());
        // What this view is shown after the snapshot is decided against the snapshot, and it is
        // installed under the same lock, so no transition falls between the two.
        match filter {
            Some(filter) => session.hold_resources(
                params.attachment_id,
                state.facts.connection_id,
                filter,
                recovered.page.cursor,
                recovered.shown,
            ),
            None => session.release_resources(params.attachment_id, state.facts.connection_id),
        }
        let agent_resources = recovered.page;
        let oldest = session.oldest_retained_cursor();
        // A client whose position has fallen out of the retained window is told so. The screen it
        // is about to be drawn is current either way; the gap says that what happened in between is
        // no longer readable through `history.page`.
        let gap = (from < oldest).then_some(kr_protocol::recovery::HistoryGap {
            cause: session.history_gap_cause(from),
            from_cursor: U64::new(from),
            to_cursor: U64::new(oldest),
        });
        // What a launch surface event needs of the session is read here, with the session still
        // held and the request's grant at hand: the delivery that starts from this subscription has
        // neither.
        let facts = crate::launch_surface::LaunchFacts::of(&session);
        let shown = Self::reaches_the_live_screen(caller);
        drop(session);
        let cursor = joined.cursor;
        let answer = EventsSubscribeResult {
            stream_id: state.stream_id.clone(),
            from_cursor: U64::new(cursor),
            oldest_retained_cursor: U64::new(oldest),
            gap: Nullable(gap),
            agent_resources: Self::agent_resource_snapshot(agent_resources),
            agent_instances,
        };
        // Before the subscription is this connection's. A refused answer must leave the client
        // reading what it was reading before it asked: a stream started for an answer that was
        // never sent would deliver events to a view that has no snapshot and no cursor for them.
        Self::within_the_frame(state, &answer)?;
        state.subscribed = Some(Subscribed {
            attachment_id: params.attachment_id,
            stream,
            shown,
            facts,
        });
        state.restoration = Some(JoinedScreen {
            cursor,
            bytes: joined.bytes,
            gap,
        });
        encode(&answer)
    }

    /// Returns a retained receipt and its result to the actor that owns it, as that actor is shown
    /// them now.
    ///
    /// The de-duplication key is the actor and the action together, so a lookup here can only ever
    /// find this caller's own action. An identifier belonging to somebody else simply is not
    /// present, which is what keeps an action identifier from being a way to read another actor's
    /// result.
    ///
    /// Owning an action identifies its receipt; it does not keep access to what the receipt holds.
    /// The control daemon checks the caller's present view authority over the session before it
    /// forwards the read, so this caller holds `session.view` ([`Caller::disclosure`]), and what is
    /// left is the caller's history: the receipt's error text is shown to the owner alone, and the
    /// result is built for the caller as [`crate::history_filter::retained::shown_result`] decides.
    /// What is kept is not changed.
    fn action_read(
        &self,
        state: &ConnectionState,
        caller: &Caller,
        params: &ParamsValue,
    ) -> Result<ParamsValue> {
        let actor_id = &caller.actor_id;
        let params: kr_protocol::receipt::ActionReadParams = parse(params)?;
        let (receipt, retained) = self.receipt_within_its_bound(actor_id, &params)?;
        let revision = receipt.revision.get();
        // The daemon decided this read under `session.view` over the routed session.
        let disclosure = caller.disclosure(true);
        let result = retained
            .map(|bytes| {
                let value = kr_cbor::decode(&bytes, &kr_cbor::Limits::DEFAULT)
                    .map(ParamsValue::new)
                    .map_err(|error| WorkerError::InvalidArgument(error.to_string()))?;
                // A result is shown by the method that kept it, which the receipt names. A method
                // this build does not know is shown to the owner as it is and to nobody else.
                match receipt.method.method() {
                    Some(method) => crate::history_filter::retained::shown_result(
                        &disclosure,
                        method,
                        value,
                        Occasion::Replay,
                    ),
                    None if matches!(
                        disclosure,
                        Disclosure::Whole | Disclosure::WholeWithItems(_)
                    ) =>
                    {
                        Ok(value)
                    }
                    None => Err(crate::history_filter::retained::withheld_entirely()),
                }
            })
            .transpose()?;
        let answer = kr_protocol::receipt::ActionReadResult {
            receipt: crate::history_filter::retained::shown_receipt(&disclosure, receipt),
            result: Nullable(result),
        };
        // The result travels whole with the receipt, so the answer is held to what this connection
        // said it can receive, and a reader with a smaller frame is refused with both sizes rather
        // than sent a frame it would have to discard.
        let measured = Self::answer_bytes(&answer);
        if measured > Self::frame_bytes(state) {
            return Err(WorkerError::InvalidArgument(format!(
                "this receipt and the result it keeps are {measured} bytes, and this connection \
                 said it receives control frames of at most {} bytes",
                state.peer_limits.max_control_frame_len.get()
            )));
        }
        let encoded = encode(&answer)?;
        // Shown only now that the answer is built for this caller and fits its frame: a read that
        // was refused, or that could not be encoded, showed the caller nothing.
        self.shown_receipts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .show(actor_id, params.action_id, revision);
        Ok(encoded)
    }

    /// Reads a receipt and the result it kept from the journal, waiting for the session no longer
    /// than [`crate::published::TAKE_BOUND`] and for the store no longer than
    /// [`crate::published::STORE_BOUND`].
    ///
    /// A receipt is read from the journal under the session. The read is made by a thread of its
    /// own, which takes the session and asks the store, so that the caller can stop waiting for a
    /// store that does not answer. That thread keeps the session, and stands in the store's call,
    /// for as long as the store takes to answer, which is what the caller itself did before it
    /// had a bound. Once the caller is refused, a read of the session answers from the published
    /// summary and a second receipt read is refused at its take, so no second thread stands in the
    /// store. The refusal says which wait ran out.
    fn receipt_within_its_bound(
        &self,
        actor_id: &ActorId,
        params: &kr_protocol::receipt::ActionReadParams,
    ) -> Result<(kr_protocol::receipt::Receipt, Option<Vec<u8>>)> {
        // One deadline for the take, for the caller's wait and for the thread's own, so the
        // thread's tries end where the caller's wait ends. A thread that takes the session after
        // its caller was refused lets it go before it makes a call to the store.
        let take_until = std::time::Instant::now() + crate::published::TAKE_BOUND;
        let (took_sender, took) = std::sync::mpsc::channel::<bool>();
        let (read_sender, read) = std::sync::mpsc::channel();
        let runtime = Arc::clone(&self.runtime);
        let (actor_id, action_id, named) = (actor_id.clone(), params.action_id, params.session_id);
        #[cfg(feature = "testing")]
        let counted = ReceiptThread::count(&self.receipt_threads);
        #[cfg(feature = "testing")]
        let pauses = Arc::clone(&self.receipt_pauses);
        std::thread::spawn(move || {
            #[cfg(feature = "testing")]
            let _counted = counted;
            #[cfg(feature = "testing")]
            pauses.before_the_take.stand();
            let left = take_until.saturating_duration_since(std::time::Instant::now());
            let Some(mut session) = runtime.session_within(left) else {
                let _ = took_sender.send(false);
                return;
            };
            #[cfg(feature = "testing")]
            pauses.before_the_send.stand();
            // A caller that has gone has no use for the receipt: the thread lets the session go
            // and makes no call to the store.
            if took_sender.send(true).is_err() {
                return;
            }
            let outcome = (|| -> Result<(kr_protocol::receipt::Receipt, Option<Vec<u8>>)> {
                // A worker serves the receipts of the one session it owns. A read that names a
                // session names this one, as every other state recovery read does.
                if let Some(named) = named {
                    Self::check_session(&session, named)?;
                }
                let journal =
                    session
                        .journal_mut()
                        .ok_or_else(|| WorkerError::JournalUnavailable {
                            detail: "this session retains no receipts, so none can be read"
                                .to_owned(),
                        })?;
                let receipt = journal.read(actor_id.clone(), action_id)?.ok_or_else(|| {
                    WorkerError::InvalidArgument(format!("no receipt for action {action_id}"))
                })?;
                let retained = journal.read_result(&actor_id, action_id)?;
                Ok((receipt, retained))
            })();
            drop(session);
            let _ = read_sender.send(outcome);
        });
        match took.recv_timeout(take_until.saturating_duration_since(std::time::Instant::now())) {
            Ok(true) => {}
            Ok(false) | Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                return Err(WorkerError::JournalUnavailable {
                    detail: "The session did not answer in time, so the receipt was not read."
                        .to_owned(),
                });
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                panic!("the receipt read ended before it took the session")
            }
        }
        match read.recv_timeout(crate::published::STORE_BOUND) {
            Ok(outcome) => outcome,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                Err(WorkerError::JournalUnavailable {
                    detail:
                        "The session's store did not answer in time, so the receipt was not read."
                            .to_owned(),
                })
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                panic!("the receipt read ended before it answered")
            }
        }
    }

    /// Returns `reply` as it is sent: an answer that carries the address of a quiet item is
    /// replaced by a refusal when privacy mode is on at the moment it is sent.
    ///
    /// A read that filled an address in marks its connection, and the mark is taken here, where
    /// the answer is written, so an answer that was made before privacy mode turned on does not
    /// leave with an address after it. A mark that meets another kind of frame stays for its own.
    fn without_an_address_under_privacy(
        &self,
        state: &ConnectionState,
        reply: ControlFrame,
    ) -> ControlFrame {
        let ControlFrame::Response(response) = &reply else {
            return reply;
        };
        if !state
            .item_in_reply
            .swap(false, std::sync::atomic::Ordering::AcqRel)
        {
            return reply;
        }
        #[cfg(feature = "testing")]
        self.item_reply_stall.stand();
        if !self.runtime.session().privacy().is_enabled() {
            return reply;
        }
        failure(
            response.request_id,
            &ProtocolError::new(
                ErrorCode::PermissionDenied,
                "privacy mode is on for this session, so it offers no link to a phone",
            ),
        )
    }

    /// Reads one question back to the source that created it.
    ///
    /// The source is bound again on every call, from what the kernel says about this connection.
    /// A token alone reaches nothing: it has to be presented by the application the question was
    /// created from.
    fn question_read_own(
        &self,
        state: &ConnectionState,
        params: &ParamsValue,
    ) -> Result<ParamsValue> {
        let params: kr_protocol::question::QuestionReadOwnParams = parse(params)?;
        {
            let session = self.runtime.session();
            Self::check_session(&session, params.session_id)?;
        }
        let source = self.bind_source(state)?;
        let (result, _) = self
            .questions
            .read_own(&source, &params, self.question_clock())?;
        encode(&result)
    }

    /// Reads the questions an answering actor may see, through the caller's own history filter.
    ///
    /// A question is session content: what an application asked, the context it gave and, once
    /// there is one, the answer. Section 10's shared filter decides each by its caller's scope
    /// ([`crate::history_filter::HistoryFilter::admit_question`]): one asked at or after the moment
    /// the grant reaches back to is read in any state, and one the grant names however early it
    /// was asked, while it is open. The local owner reads every question, and a caller acting
    /// under a grant whose scope did not come with the read is refused with the reason
    /// ([`Self::history_of`]). A read naming one question the scope does not reach is refused
    /// rather than answered as if the question did not exist.
    fn question_read(
        &self,
        state: &ConnectionState,
        params: &ParamsValue,
        caller: &Caller,
    ) -> Result<ParamsValue> {
        let params: kr_protocol::question::QuestionReadParams = parse(params)?;
        let filter = Self::history_of(caller, Method::QuestionRead, "a question")?;
        let privacy_on = {
            let session = self.runtime.session();
            Self::check_session(&session, params.session_id)?;
            session.privacy().is_enabled()
        };
        // An item is read by a caller whose frame said it may, and never while privacy mode is on:
        // the guard that keeps an address out of a reply stands here, apart from the feed's own
        // text filter.
        let items = if privacy_on {
            kr_protocol::question::ItemReach::NONE
        } else {
            caller.item_reach
        };
        let (result, _) = self.questions.read(&params, self.question_clock(), items)?;
        let admitted = |question: &kr_protocol::question::Question| {
            filter
                .admit_question(
                    question.question_id,
                    question.created_at_ms.get(),
                    question.state,
                )
                .is_ok()
        };
        if params.question_id.is_present() && !result.questions.iter().all(admitted) {
            return Err(WorkerError::PermissionDenied {
                detail: "this question was asked before the moment the grant this read is made \
                         under reaches back to, and the grant does not name it while it is open"
                    .to_owned(),
            });
        }
        let answer = kr_protocol::question::QuestionReadResult {
            questions: result.questions.into_iter().filter(admitted).collect(),
        };
        // The answer is checked again where it is sent, if it carries an address: privacy mode may
        // turn on between this read and that send.
        if answer
            .questions
            .iter()
            .any(|question| match question.item.0.as_ref() {
                Some(kr_protocol::question::QuietItem::Link { address }) => address.0.is_some(),
                Some(kr_protocol::question::QuietItem::File { name, .. }) => name.0.is_some(),
                None => false,
            })
        {
            state
                .item_in_reply
                .store(true, std::sync::atomic::Ordering::Release);
        }
        Self::within_the_frame(state, &answer)?;
        encode(&answer)
    }

    /// Answers `agent.capabilities`: what this installation can do, with its evidence.
    fn agent_capabilities(
        &self,
        state: &ConnectionState,
        params: &ParamsValue,
    ) -> Result<ParamsValue> {
        let params: kr_protocol::agent::AgentCapabilitiesParams = parse(params)?;
        let answer = self.broker.agent_capabilities(&params)?;
        Self::within_the_frame(state, &answer)?;
        encode(&answer)
    }

    /// Answers `agent.snapshot`, through the caller's own history filter.
    ///
    /// Section 10's shared host-side filter decides each entry by the moment it was observed. The
    /// answer counts only what it withheld inside the history the caller reaches, never what lies
    /// before its bound, as that number would say how much history there is. The local owner reads
    /// the whole retained history, as a local attachment is drawn the whole screen.
    ///
    /// One part travels in one control frame, so a part is cut to what this connection said it
    /// can receive once the rest of the answer is in it, and a continuation says where the next
    /// part starts. An entry larger than that on its own is carried with its text cut.
    ///
    /// Section 8's 16 MiB bounds one snapshot across its parts, so a part that continues a
    /// snapshot this connection is reading for this caller is paid for out of what the snapshot's
    /// earlier parts left ([`SemanticSnapshots`]).
    fn agent_snapshot(
        &self,
        state: &mut ConnectionState,
        params: &ParamsValue,
        caller: &Caller,
    ) -> Result<ParamsValue> {
        let params: kr_protocol::agent::AgentSnapshotParams = parse(params)?;
        let filter = Self::history_of(caller, Method::AgentSnapshot, "an agent snapshot")?;
        let lane = self.broker.observation();
        let mark = lane.privacy_mark();
        state.semantic_snapshots.at_mark(mark);
        let reading = SnapshotReading {
            reader: SnapshotReader::of(caller),
            application_instance_id: params.subject.application_instance_id,
        };
        let carried = state
            .semantic_snapshots
            .carried_before(&reading, params.from_node.as_ref().map(|node| node.get()));
        let part =
            self.broker
                .agent_snapshot_part(&params, &filter, Self::frame_bytes(state), carried)?;
        // A suspended log also withholds its entries from the broker.
        // Its empty answer must not look like a complete snapshot.
        if lane.retention_suspended()
            || (!part.result.entries.is_empty() && !lane.unchanged_since(mark))
        {
            return Err(WorkerError::JournalUnavailable {
                detail: "privacy changed or remains unresolved. Retry the agent snapshot after reconciliation"
                    .to_owned(),
            });
        }
        let answer = encode(&part.result)?;
        state.semantic_snapshots.prepare_part(reading, &part);
        Ok(answer)
    }

    /// Returns the history filter a caller reads `method` through, or the refusal it gets instead.
    ///
    /// Section 10 narrows the history of the grant a caller acts under in one place, the shared
    /// host-side filter, and [`Caller::history_filter`] is where a caller becomes one. A caller
    /// with no filter acts under a grant whose scope did not come with the read, whichever socket
    /// the daemon heard it on, and it is refused with the reason rather than answered with more
    /// than its grant may cover.
    fn history_of(
        caller: &Caller,
        method: Method,
        what: &str,
    ) -> Result<crate::history_filter::HistoryFilter> {
        caller.history_filter(method.entry()).ok_or_else(|| {
            WorkerError::Broker(crate::broker::BrokerError::UnsupportedCapability {
                detail: format!(
                    "{what} is narrowed to the history scope of the grant a caller acts under, \
                     and that scope did not come with this read; the local owner reads it"
                ),
            })
        })
    }

    /// Answers `agent.commands`: what the bound agent advertises.
    fn agent_commands(&self, state: &ConnectionState, params: &ParamsValue) -> Result<ParamsValue> {
        let params: kr_protocol::agent::AgentCommandsParams = parse(params)?;
        let answer = self.broker.agent_commands(&params)?;
        Self::within_the_frame(state, &answer)?;
        encode(&answer)
    }

    /// Answers `agent.terminal_commands`: what the bound agent's package declares for its terminal,
    /// where the agent's installed build is one the package is qualified for.
    ///
    /// The right and the door are the standing read's, and the list is derived at the read from
    /// the instance's current binding.
    fn agent_terminal_commands(
        &self,
        state: &ConnectionState,
        params: &ParamsValue,
    ) -> Result<ParamsValue> {
        let params: kr_protocol::agent::AgentTerminalCommandsParams = parse(params)?;
        let answer = self.broker.agent_terminal_commands(&params)?;
        Self::terminal_commands_response(state, &answer)
    }

    fn terminal_commands_response(
        state: &ConnectionState,
        answer: &kr_protocol::agent::AgentTerminalCommandsResult,
    ) -> Result<ParamsValue> {
        let measured = Self::answer_bytes(answer);
        let frame = Self::frame_bytes(state);
        if measured > frame {
            return Err(WorkerError::InvalidArgument(format!(
                "the terminal commands need {measured} bytes but this frame holds {frame}"
            )));
        }
        encode(answer)
    }

    /// Answers `agent.approval.inspect`: what an approval's decoder read and what it offered.
    ///
    /// The record is held to the caller's history filter ([`Caller::history_filter`]): the local
    /// owner reads the whole record, as it reads the whole retained agent history, and a paired
    /// device reads it within the history scope of its grant, which the daemon sends with the
    /// read. A record outside that scope is answered as unknown. A caller acting under a grant
    /// whose scope did not come with the read is refused with the reason, whichever socket the
    /// daemon heard it on.
    ///
    /// The original source travels whole with the answer, so the answer is held to what this
    /// connection said it can receive: a peer that declared a smaller control frame is refused
    /// with both sizes rather than sent a frame it would have to discard.
    fn agent_approval_inspect(
        &self,
        state: &ConnectionState,
        params: &ParamsValue,
        caller: &Caller,
    ) -> Result<ParamsValue> {
        let params: kr_protocol::agent::AgentApprovalInspectParams = parse(params)?;
        let filter =
            Self::history_of(caller, Method::AgentApprovalInspect, "an approval's record")?;
        // The scope is decided before the size, so a record outside it is refused as unknown
        // however large it is, and its size says nothing about whether it exists.
        let record = self.broker.inspect_approval(&params, &filter)?;
        let measured = Self::answer_bytes(&record);
        if measured > Self::frame_bytes(state) {
            return Err(WorkerError::InvalidArgument(format!(
                "this approval's record is {measured} bytes with its original source, and this \
                 connection said it receives control frames of at most {} bytes",
                state.peer_limits.max_control_frame_len.get()
            )));
        }
        encode(&record)
    }

    /// Whether a method's parameters name the application instance it acts on.
    ///
    /// These are the agent mutations and the plugin action call. A method that merely lists an
    /// instance among its selectors, such as the daemon's attachment binding, names none here.
    const fn params_name_an_instance(method: Method) -> bool {
        matches!(
            method,
            Method::AgentPromptSubmit
                | Method::AgentPromptQueue
                | Method::AgentTurnSteer
                | Method::AgentTurnCancel
                | Method::AgentApprovalRespond
                | Method::PluginActionInvoke
        )
    }

    /// Returns the application instance one of the agent or plugin methods acts on, with the
    /// binding revision its caller read.
    ///
    /// They are read from the parameters, so the envelope's own selector can be compared with what
    /// the request actually does rather than trusted beside it.
    fn params_application_target(
        method: Method,
        params: &ParamsValue,
    ) -> Result<(
        kr_protocol::ids::ApplicationInstanceId,
        kr_protocol::ids::AgentBindingRevision,
    )> {
        let target = match method {
            Method::AgentPromptSubmit | Method::AgentPromptQueue => {
                parse::<kr_protocol::agent::AgentPromptParams>(params)?.target
            }
            Method::AgentTurnSteer => parse::<kr_protocol::agent::AgentSteerParams>(params)?.target,
            Method::AgentTurnCancel => {
                parse::<kr_protocol::agent::AgentCancelParams>(params)?.target
            }
            Method::AgentApprovalRespond => {
                parse::<kr_protocol::agent::AgentApprovalRespondParams>(params)?.target
            }
            Method::PluginActionInvoke => {
                parse::<kr_protocol::agent::PluginActionInvokeParams>(params)?.target
            }
            other => {
                return Err(WorkerError::InvalidArgument(format!(
                    "{} names no application instance in its parameters",
                    other.as_str()
                )));
            }
        };
        Ok((
            target.subject.application_instance_id,
            target.binding_revision,
        ))
    }

    /// Refuses a plugin action whose declared class needs a right the caller's grant does not
    /// carry.
    ///
    /// The one caller not held to a grant is the local owner, the operating-system user a local
    /// listener authenticated, naming no grant: its peer credentials proved it is this user, as
    /// they do for an attachment's capabilities. Every other caller holds exactly the rights its
    /// grant was checked against, whichever socket it came in on, a caller that reached the host
    /// some other way and named no grant included, which then holds none.
    fn check_action_rights(
        caller: &Caller,
        action: &kr_protocol::broker::ActionName,
        rights: &CanonicalSet<kr_protocol::rights::ActionRight>,
    ) -> Result<()> {
        if caller.is_local_owner() {
            return Ok(());
        }
        let missing: Vec<&str> = rights
            .iter()
            .filter(|right| !caller.grant_rights.contains(right))
            .map(|right| right.as_str())
            .collect();
        if missing.is_empty() {
            Ok(())
        } else {
            Err(WorkerError::PermissionDenied {
                detail: format!(
                    "{action} needs {}, which the grant this call was admitted under does not \
                     carry",
                    missing.join(" and ")
                ),
            })
        }
    }

    /// Returns the broker caller for one verified actor.
    fn broker_caller(caller: &Caller) -> crate::broker::Caller {
        crate::broker::Caller {
            actor_id: caller.actor_id.clone(),
            // A local caller has none, and it stays none: its authority is the operating-system
            // identity the listener authenticated, and naming a grant nothing issued would be a
            // fact this host cannot check written into a token.
            grant_id: caller.grant_id.as_ref().copied(),
            ingress: caller.ingress,
            device_id: caller.device_id.as_ref().copied(),
        }
    }

    /// Returns the two clocks a question's deadlines are measured on.
    fn question_clock(&self) -> crate::questions::Now {
        crate::questions::Now {
            utc_ms: kr_ipc::now_ms(),
            boot_ms: self.shared_clock.boot_elapsed_ms(),
        }
    }

    /// Returns where in the order of this boot a new question is made, and the clocks its deadlines
    /// are measured on.
    ///
    /// The order counter is read first, so that the reading cannot fall after a point the
    /// question's record preceded. The two clocks follow in the order `question_clock` reads them.
    fn question_reading(&self) -> (crate::questions::Now, crate::production::OrderStamp) {
        let stamp = self.order_clock.stamp();
        (self.question_clock(), stamp)
    }

    /// Returns the attachment a `session.detach` is about.
    ///
    /// A request that names nothing presents the capability the line it runs from was given. That
    /// capability is the whole answer: one line, one token, minted where the acceptance was
    /// recorded and exported by the integration for that command alone. Nothing about the caller's
    /// own process is read, because nothing about a process says which line it belongs to: it can
    /// be started by an earlier line, resumed from the background, or left over from one that has
    /// finished.
    ///
    /// The precondition and the effect resolve through this one function, on the same held
    /// session, so the attachment the check admitted is the attachment that goes.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::AmbiguousDetach`] when nothing is named and no capability of a live
    /// line is presented.
    fn detach_subject(session: &Session, params: &SessionDetachParams) -> Result<AttachmentId> {
        match params.attachment_id.0 {
            Some(named) => Ok(named),
            None => match params.line_token.0.as_deref() {
                Some(presented) => session.detach_for_token(presented),
                None => Err(WorkerError::AmbiguousDetach {
                    detail: format!(
                        "this caller presented no capability for a line this session accepted, so \
                         the attachment it would detach is not established; {DETACH_HINT}"
                    ),
                }),
            },
        }
    }

    /// Applies one agent signal from a caller the worker found inside this session, and journals
    /// what changed.
    ///
    /// The signal counts only when the process that started the hook, through at most one shell,
    /// is the session's foreground program or a direct child of it. Any other signal changes no
    /// record and raises nothing, and the answer says only that it was ignored, never why. Records
    /// whose program no longer holds the foreground end first.
    #[cfg(unix)]
    fn apply_signal(
        &self,
        session: &mut Session,
        caller: &kr_protocol::identity::ProcessStartIdentity,
        params: &kr_protocol::signal::AgentSignalSetParams,
    ) -> kr_protocol::signal::AgentSignalOutcome {
        use kr_protocol::signal::AgentSignalOutcome;
        // What the foreground is now: no program, a program whose identity is read, or a program
        // whose identity cannot be read, which ends no record (only its own lifetime does).
        let program = session.foreground().as_ref().map(|foreground| {
            crate::application::leader_of(foreground)
                .and_then(|leader| kr_ipc::identity::process_start_identity(leader).ok())
        });
        let look = match program.as_ref() {
            None => crate::signals::Look::Empty,
            Some(Some(program)) => crate::signals::Look::Program(program),
            Some(None) => crate::signals::Look::Unreadable,
        };
        let product = self
            .application
            .application()
            .name
            .as_deref()
            .and_then(crate::signals::product_of);
        // What the worker reads of its own session: a terminal that can give input is open.
        let terminal = session.attachments().iter().any(|attachment| {
            attachment.mode == kr_protocol::attachment::AttachMode::Terminal
                && attachment.granted.contains(&AttachmentCapability::Input)
        });
        let counted = self.agents.signal(
            &crate::signals::Kernel,
            crate::signals::Arrival {
                caller,
                look,
                product,
                terminal,
            },
            params,
        );
        self.application.observe_signals(self.agents.reading());
        if counted {
            AgentSignalOutcome::Applied
        } else {
            AgentSignalOutcome::Ignored
        }
    }

    /// A platform that reads no foreground program counts no signal.
    #[cfg(not(unix))]
    fn apply_signal(
        &self,
        _session: &mut Session,
        _caller: &kr_protocol::identity::ProcessStartIdentity,
        _params: &kr_protocol::signal::AgentSignalSetParams,
    ) -> kr_protocol::signal::AgentSignalOutcome {
        kr_protocol::signal::AgentSignalOutcome::Ignored
    }

    /// Refuses a signal whose key is not where its state needs it: a signal carries a key when it
    /// blocks or clears a wait, and never otherwise.
    fn check_signal_shape(params: &kr_protocol::signal::AgentSignalSetParams) -> Result<()> {
        if params.is_well_formed() {
            Ok(())
        } else {
            Err(WorkerError::PreconditionFailed {
                detail: "a signal carries a key when it blocks or clears a wait, and never \
                         otherwise"
                    .to_owned(),
            })
        }
    }

    /// Binds the caller on this connection to this session, for a source-side question method.
    fn bind_source(&self, state: &ConnectionState) -> Result<crate::questions::VerifiedSource> {
        Ok(self.bind_caller(state).source()?)
    }

    /// Asks the kernel who the caller on this connection is, and whether it is inside this session.
    ///
    /// The session is taken for the copy of its boundary and let go before the kernel is asked: the
    /// answer is a walk up the caller's parents, and everything that needs the session, a
    /// keystroke's write and the recogniser's timer among it, would wait for the walk.
    fn bind_caller(&self, state: &ConnectionState) -> crate::questions::binding::Binding {
        let boundary = Self::session_boundary(&self.runtime.session());
        self.wait_in_binding();
        crate::questions::binding::Binding::of(crate::questions::binding::verify(
            state.peer_pid,
            state.peer_process.as_ref(),
            state.facts.connection_id,
            boundary.as_ref(),
            Some(self.broker.as_ref()),
        ))
    }

    /// Whether a mutation binds its caller to the session before it is dispatched.
    const fn binds_its_caller(method: Method) -> bool {
        matches!(
            method,
            Method::QuestionCreate
                | Method::QuestionCancelOwn
                | Method::AlertCreate
                | Method::ItemCreate
                | Method::AgentSignalSet
                | Method::SessionExternalStart
        )
    }

    /// Returns what binding the caller of the mutation being dispatched came to.
    fn bound_source(state: &ConnectionState) -> Result<crate::questions::VerifiedSource> {
        state
            .binding
            .as_ref()
            .ok_or_else(|| WorkerError::PreconditionFailed {
                detail: "this caller was not bound to the session before the mutation was \
                         dispatched"
                    .to_owned(),
            })?
            .source()
            .map_err(WorkerError::from)
    }

    /// Returns the process boundary this session owns, when its root shell is running.
    fn session_boundary(session: &Session) -> Option<crate::questions::SessionBoundary> {
        Some(crate::questions::SessionBoundary {
            boundary: session.owned()?.boundary().clone(),
            root: session.root_identity()?,
        })
    }

    fn input_write(
        &self,
        facts: &ConnectionFacts,
        request_id: RequestId,
        params: &ParamsValue,
        caller: &Caller,
        arrived: std::time::Instant,
    ) -> Result<ParamsValue> {
        // `arrived` is when the request reached the handler. A held prefix's deadline runs from
        // there and not from the moment the input domain comes free for it: something may hold it
        // for a moment when a lone Escape arrives, and the application's wait for it, which
        // section 27 puts at no more than the recogniser's deadline, began with the write.
        let params: InputWriteParams = parse(params)?;
        // A lane's binding is borrowed from its parent: its own list holds nothing, and the lane
        // registry, read in the hold below, says which attachment it carries.
        if facts.lane.is_none() {
            Self::check_attachment(facts, params.attachment_id)?;
        }
        // Raw input is its own stream with its own bound. Travelling inside a control frame does
        // not give a keystroke batch the control frame's allowance. Key records are held to the
        // same bound on the bytes they spell, which is checked as they are spelled, under the
        // lock that accepts them.
        let records: Vec<kr_term::win32::KeyRecord>;
        let entering = match &params.input {
            InputContent::Bytes { bytes } => {
                if bytes.len() > kr_protocol::limits::MAX_INPUT_FRAME_LEN {
                    return Err(WorkerError::InvalidArgument(format!(
                        "an input batch is at most {} bytes",
                        kr_protocol::limits::MAX_INPUT_FRAME_LEN
                    )));
                }
                crate::input_domain::Entering::Bytes(bytes.as_slice())
            }
            InputContent::ConsoleKeys { .. } if facts.lane.is_some() => {
                return Err(WorkerError::InvalidArgument(
                    "an input lane carries bytes, not console key records".to_owned(),
                ));
            }
            InputContent::ConsoleKeys { keys } => {
                records = keys.iter().copied().map(Into::into).collect();
                crate::input_domain::Entering::Keys(&records)
            }
        };
        self.wait_before_the_input_session();
        // Before the input domain is taken, and the last thing before it: the check reads the
        // local gate and, for an owner whose membership is bound, the clock and the host's floor,
        // none of which a lock that holds up a keystroke may wait for. Nothing the domain protects
        // depends on its order, and a restriction made since the request was admitted still
        // refuses the batch.
        self.check_local_dispatch(facts, Method::InputWrite, caller)?;
        let (result, pump) = {
            // The input domain and nothing else: whatever the session is busy with, this write
            // does not wait for it. The guard owns the span of the hold and ends it where the
            // lock is let go.
            let mut input = self
                .runtime
                .input()
                .lock_traced(self.runtime.trace().acquisition(Site::InputAcceptance));
            // Inside the domain, where the lease, the fence and the validated revision are: a
            // forwarded batch can wait here while the controller installs a newer authority
            // revision or the grant behind it runs out, and what the domain decides is what
            // actually reaches the application.
            //
            // A lane's frame is not checked against the revision: the lease epoch is its fence,
            // and every revocation that uses a revision ends the lease of the holder it names in
            // the same hold that installs the revision.
            if let Some(lane) = facts.lane {
                if input.lane_attachment(lane) != Some(params.attachment_id) {
                    return Err(WorkerError::UnknownAttachment {
                        attachment: params.attachment_id.to_string(),
                    });
                }
            } else {
                input.check_validated_revision(caller.validated_revision)?;
            }
            self.check_authority_deadline(caller, params.attachment_id, params.epoch.get())?;
            Self::check_owned_session(input.session_id(), params.session_id)?;
            Self::check_granted(
                input.capabilities(params.attachment_id),
                params.attachment_id,
                AttachmentCapability::Input,
            )?;
            let crate::input_domain::Accepted {
                accepted,
                owed,
                opened_the_gate,
            } = input.accept_entering(
                params.attachment_id,
                params.epoch.get(),
                crate::input_domain::Sequence::Take(params.sequence.get()),
                entering,
                // The deadline travels with the bytes, on both clocks it is decided on. This check
                // is the host's, taken now; the writer's is its own, taken when the terminal
                // actually takes them.
                crate::session::InputAuthority {
                    boot_ms: caller.authority_deadline_boot_ms,
                    utc_ms: caller.authority_utc_deadline_ms,
                },
                arrived,
                facts
                    .lane
                    .map(|lane| crate::input_lane::LaneFrame { lane, request_id }),
                None,
            )?;
            let deadline = input.paste_deadline();
            input.note_deadline(deadline);
            // Handed to the writer while the domain is still held, so two writers cannot
            // interleave their batches after releasing the lock.
            let owes = !owed.is_empty();
            input.owe(owed);
            self.runtime.flush_locked(&mut input);
            // A paste that has just closed, or a frame that has just completed, opens the gate the
            // response lane was waiting on, and an application that asked a question during one of
            // those would otherwise wait for its answer until the next byte of output. So would
            // the replies one drain of the lane did not take. Letting them out needs the session,
            // which the pump takes.
            let result = encode(&InputWriteResult {
                sequence: params.sequence,
                forwarded_bytes: U64::new(accepted.forwarded_bytes),
                held_prefix_bytes: U64::new(accepted.held_prefix_bytes),
                // Bytes written into the terminal: convenience, never a typed answer.
                provenance: Some(kr_protocol::broker::ActionProvenance::TerminalInput),
            });
            // The answer to a lane's frame is queued in this hold, in the order the ledger changed,
            // so that the notice that an epoch ended, which a later hold queues, comes after it.
            if let (Some(lane), Ok(value)) = (facts.lane, result.as_ref()) {
                input.lane_answer(lane, respond(request_id, Ok(value.clone())));
            }
            (result, opened_the_gate || owes || input.replies_waiting())
        };
        // A person's own input, from the local owner: it is read after the input domain is let go,
        // so a keystroke never waits for the record's lock while it holds the domain.
        if result.is_ok() && caller.is_local_owner() {
            self.agents.local_input();
        }
        #[cfg(feature = "testing")]
        self.acceptance_stall.stand();
        if pump {
            self.runtime.input().wake_pump();
        }
        result
    }

    /// Performs one mutation on the session boundary the caller is already holding.
    ///
    /// Everything that happens here happens between the dispatch marker and the recorded outcome,
    /// with the session locked throughout, so nothing the mutation was validated against can move
    /// underneath it. What cannot be done under the lock — writing input to the terminal, starting
    /// a termination sequence — is handed back to the caller as an after-effect.
    fn apply(
        &self,
        session: &mut Session,
        state: &mut ConnectionState,
        mutation: &MutationRequest,
        method: Method,
        caller: &Caller,
        prepared: Option<Prepared>,
    ) -> Result<(ParamsValue, AfterEffect)> {
        let params = &mutation.params;
        match method {
            Method::SessionAttach => {
                let params: SessionAttachParams = parse(params)?;
                let attachment_id = AttachmentId::new(kr_ipc::new_uuid());
                // Section 8: what an attachment is granted is what it asked for intersected with
                // the actor's rights. A caller acting under a grant is narrowed to the rights the
                // host checked its request against, capability by capability, so an attachment
                // never records authority its grant never carried and the summary it is given says
                // what it actually holds.
                //
                // Exactly one caller is not narrowed: the local owner, the operating-system user a
                // local listener authenticated, holding no grant. Its peer credentials already
                // proved it is this user and the worker's own authority covers its session.
                // Everything else is narrowed, whichever socket it came in on, including a caller
                // that reached the host some other way and named no grant, which under this rule
                // receives nothing rather than everything.
                let owner = caller.is_local_owner();
                let granted = if owner {
                    params.requested.clone()
                } else {
                    kr_protocol::rights::permitted_attachment_capabilities(
                        &params.requested,
                        &caller.grant_rights,
                    )
                };
                // And the owner is drawn the whole screen, because it holds no grant to be
                // narrowed by. Every other caller is narrowed below, and none is drawn the buffer
                // that is not showing.
                //
                // The scope is chosen before the attachment is made, so that no order of failures
                // can leave an attachment without one, which reads as the whole screen.
                let scope = if owner {
                    None
                } else {
                    // The one filter decides how much of the screen and of the history a grant's
                    // caller is drawn: asking the filter rather than naming the scope here keeps
                    // that decision in one place. Which grant the attach was decided under is the
                    // daemon's to say, below.
                    let filter = caller.history_filter_for_the_screen().ok_or_else(|| {
                        WorkerError::PermissionDenied {
                            detail: "this attach carries no history scope".to_owned(),
                        }
                    })?;
                    // A share's issuer was shown the screen as text, so an attachment decided under
                    // one is drawn that and no title and no link target behind it. Only a daemon
                    // that says the attach was decided under a pairing grant gets the live screen:
                    // an attach that says nothing is drawn as a share's is.
                    Some(match caller.screen_basis {
                        Some(kr_protocol::local::ScreenBasis::Pairing) => filter.screen_scope(),
                        Some(kr_protocol::local::ScreenBasis::Share) | None => {
                            crate::render::Scope::PreviewedScreen
                        }
                    })
                };
                let mut result = session.attach(&params, granted, attachment_id)?;
                if let Some(scope) = scope {
                    session.narrow_content(attachment_id, scope);
                    // The attach answered before the scope was applied, and the scope decides how
                    // the attachment is served, so what the answer says about that is read again.
                    if let Some(narrowed) = session
                        .attachments()
                        .into_iter()
                        .find(|summary| summary.attachment_id == attachment_id)
                    {
                        result.attachment = narrowed;
                    }
                    // And what the attachment was admitted to do ends with the authority behind
                    // it: a revision or the grant's own expiry takes its input lease away.
                    session.note_granted_attachment(
                        attachment_id,
                        crate::session::GrantedBy {
                            grant_id: caller.grant_id.0,
                            device_id: caller.device_id.0,
                        },
                    );
                }
                // An invoker that attached through a process bridge says whether the terminal it
                // attaches from takes the clipboard writes this session asks for. One that says it
                // does not is sent none: its owner named no clipboard destination for this
                // environment, so no write leaves it. A connection that declared no origin is a
                // local client, whose terminal is the destination.
                if state.origin.is_some_and(|origin| !origin.clipboard_writes) {
                    session.decline_clipboard_writes(attachment_id);
                }
                // The attachment goes into the connection's list only if the connection is not
                // withdrawn, read under the list's own lock: a withdrawal sets the latch before it
                // takes the list, so this push goes into the list the withdrawal takes, or finds
                // the latch. Where it finds it, the attachment is detached in this same hold of the
                // session, and the connection gets the refusal a withdrawn connection gets.
                if !state
                    .facts
                    .add_attachment_unless_withdrawn(&state.withdrawn, attachment_id)
                {
                    let _ = session.detach(attachment_id, None);
                    self.runtime.flush_input();
                    return Err(withdrawn_connection_refusal());
                }
                Ok((encode(&result)?, AfterEffect::None))
            }
            Method::SessionDetach => {
                let params: SessionDetachParams = parse(params)?;
                // The same resolution the validation made, through the same function and on the
                // same held session: a request that named nothing is about the attachment its
                // line's own capability names, never about whatever the session has most recently
                // recorded.
                // Whose attachment this caller may detach was decided by the validation, on this
                // same held session, before the dispatch marker.
                let attachment_id = Self::detach_subject(session, &params)?;
                let outcome = session.detach(attachment_id, params.after_input.as_ref());
                // A position that was not reached refuses the detach before anything was
                // removed, and the attachment is still the session's, so the connection keeps
                // naming it. A refusal here comes after the dispatch marker, so it is recorded as
                // an outcome that nobody can establish, which holds a resend back: the position
                // check before the marker is what makes a refusal definite. That check has passed
                // in this same hold of the session, so the product does not reach this branch.
                let outcome = match outcome {
                    Err(refused) if session.attachment_capabilities(attachment_id).is_some() => {
                        return Err(refused);
                    }
                    other => other,
                };
                // Detaching releases the lease, which moves the input fence, and can produce the
                // terminator of a paste the attachment had open. Both are published here, *before*
                // the result is looked at: the lease has already moved whether or not the geometry
                // succession that follows it succeeded, and a fence that stayed in the session
                // would let bytes already handed to the writer reach the application after the
                // attachment that sent them had gone.
                self.runtime.flush_input();
                // Whatever the result, the attachment is no longer the session's: the session either
                // never had it or removed it before the geometry succession that can fail, and
                // nothing puts a removed attachment back. So this connection stops holding it
                // before the result is looked at, or a failed succession would leave it naming an
                // attachment the session no longer has. The session let go of it as one made under
                // a grant when it removed it.
                state.facts.remove_attachment(attachment_id);
                let mut result = outcome?;
                if !params.fenced_report {
                    result.fenced_bytes = None;
                }
                Ok((encode(&result)?, AfterEffect::None))
            }
            Method::SessionClose => {
                let params: kr_protocol::session::SessionCloseParams = parse(params)?;
                let (acceptance, gate) = self
                    .runtime
                    .close_locked(session, ClosureReason::CloseRequested);
                // A quiet item ends with its session: no item stays pending for a closed one, and
                // none keeps an address. A ledger that cannot be written has let the addresses go
                // all the same, and its items end at the next sweep.
                let _ = self.questions.end_items(self.question_clock());
                // The record travels once: when the answer carries it, the summary leaves its own
                // copy out, because a record sent twice can be too large for the frame it is
                // answered in.
                let mut summary = session.summary_without_application();
                if acceptance.closure.is_some() {
                    summary.closure = Nullable::null();
                }
                let reply = encode(&SessionCloseResult {
                    session_id: params.session_id,
                    state: acceptance.state,
                    durability: acceptance.durability,
                    closure: Nullable(acceptance.closure),
                    // The session as this worker describes it now the close is admitted, which is
                    // what the daemon answers a read with once this worker has stopped answering.
                    session: Some(summary),
                })?;
                // The gate is held until the acceptance has been written. The requester is often a
                // command running inside the process group this closure is about to stop.
                Ok((reply, AfterEffect::Close(gate)))
            }
            Method::SessionExternalStart => {
                let params: SessionExternalStartParams = parse(params)?;
                let started = crate::external::start(session, &params)?;
                Ok((encode(&started)?, AfterEffect::None))
            }
            Method::AttachmentConfigure => {
                let params: AttachmentConfigureParams = parse(params)?;
                let geometry = session.configure(params.attachment_id, params.claim_geometry)?;
                Ok((encode(&GeometryResult { geometry })?, AfterEffect::None))
            }
            Method::TerminalResize => {
                let params: TerminalResizeParams = parse(params)?;
                let geometry = session.resize(
                    params.attachment_id,
                    params.dimensions,
                    params.expected_geometry_epoch.get(),
                )?;
                Ok((encode(&GeometryResult { geometry })?, AfterEffect::None))
            }
            Method::TerminalGeometryTransfer => {
                let params: TerminalGeometryTransferParams = parse(params)?;
                let geometry = session.transfer_geometry(
                    params.attachment_id,
                    params.expected_geometry_epoch.get(),
                )?;
                Ok((encode(&GeometryResult { geometry })?, AfterEffect::None))
            }
            Method::InputAcquire => {
                let params: InputAcquireParams = parse(params)?;
                let result = session.acquire_input(
                    params.attachment_id,
                    state.facts.connection_id,
                    params.expected_epoch.as_ref().map(|epoch| epoch.get()),
                )?;
                self.runtime.flush_input();
                Ok((encode(&result)?, AfterEffect::None))
            }
            Method::InputRelease => {
                let params: InputReleaseParams = parse(params)?;
                let (lease, fenced) = session.release_input(
                    params.attachment_id,
                    params.epoch.get(),
                    params.after_input.as_ref(),
                )?;
                self.runtime.flush_input();
                Ok((
                    encode(&InputLeaseResult {
                        lease,
                        fenced_bytes: params.fenced_report.then(|| U64::new(fenced)),
                        provenance: None,
                    })?,
                    AfterEffect::None,
                ))
            }
            Method::InputInterrupt => {
                let params: InputInterruptParams = parse(params)?;
                if params.action != InterruptAction::NativeInterrupt {
                    return Err(WorkerError::InvalidArgument(
                        "the interrupt method accepts only the configured native interrupt"
                            .to_owned(),
                    ));
                }
                // Every stimulus can sweep the machine's own deadlines, so a request from a client
                // can be what releases a hold that had already expired. The batches it released go
                // out on this boundary, whether or not the machine admitted the interrupt itself:
                // nothing else is due to run, and bytes the machine has let go of are the
                // application's.
                let interrupted = session.interrupt(params.attachment_id, params.epoch.get());
                self.runtime.flush_input();
                interrupted?;
                Ok((
                    encode(&InputLeaseResult {
                        lease: session.lease(),
                        fenced_bytes: None,
                        provenance: Some(kr_protocol::broker::ActionProvenance::TerminalInput),
                    })?,
                    AfterEffect::None,
                ))
            }
            Method::ShellLaunch => {
                let params: kr_protocol::root::ShellLaunchParams = parse(params)?;
                let attachment_id = Self::launching_attachment(session, state)?;
                let transaction =
                    kr_shell_integration::contract::requests::LaunchTransactionId::new(
                        kr_ipc::new_uuid(),
                    );
                // Registered before the machine is asked, so an answer that arrives from the
                // bridge's own task the instant the reservation is sent has somewhere to go. It
                // goes on the session this call already holds: reaching for the lock again here
                // would be this thread waiting for itself.
                let receiver = session.register_launch(transaction);
                let barrier = params.after_input.clone();
                let stimulus = |driver: &mut crate::fence::FenceDriver| {
                    driver.launch_requested(params, attachment_id, transaction)
                };
                // A launch that carries a position is checked against the holder, the epoch and
                // the position in the hold that starts it; one that carries none keeps the check
                // of the holder alone.
                let started = match &barrier {
                    Some(barrier) => session.stimulate_fence_after(barrier, stimulus),
                    None => Ok(session.stimulate_fence(stimulus)),
                };
                let outcome = match started {
                    Ok(Some(outcome)) => outcome,
                    Ok(None) => {
                        session.forget_launch(transaction);
                        return Err(WorkerError::ShellIntegrationUnsupported {
                            detail: "this session has no managed root editor to install into"
                                .to_owned(),
                        });
                    }
                    Err(refused) => {
                        session.forget_launch(transaction);
                        return Err(refused);
                    }
                };
                // The same sweep, and the same reason: a launch request can expire a hold that
                // arrived before it, and what the machine released belongs to the application now.
                self.runtime.flush_input();
                // A refusal the machine could take on its own arrives here: nothing was sent to the
                // reader, so there is nothing to wait for.
                if let Some((_, answer)) = outcome.launch_answers.into_iter().next() {
                    session.forget_launch(transaction);
                    return match answer {
                        crate::fence::driver::LaunchAnswer::Installed(result) => {
                            Ok((encode(&result)?, AfterEffect::None))
                        }
                        crate::fence::driver::LaunchAnswer::Refused { reason, code } => {
                            Err(WorkerError::LaunchRefused {
                                reason: reason.as_str(),
                                code,
                            })
                        }
                    };
                }
                // The request is with the reader. The caller's answer is the reader's word, and it
                // is written when it arrives; this placeholder never reaches anybody.
                Ok((
                    ParamsValue::empty(),
                    AfterEffect::Launch {
                        transaction,
                        receiver,
                    },
                ))
            }
            Method::AttachmentViewport => {
                let params: AttachmentViewportParams = parse(params)?;
                let landed = session.viewport(
                    params.attachment_id,
                    params.dimensions,
                    params.position.0,
                    params.column.get(),
                )?;
                Ok((
                    encode(&AttachmentViewportResult {
                        geometry: session.geometry(),
                        presentation: landed.presentation,
                        presentation_reason: Nullable(landed.presentation_reason),
                        // Where the window actually landed, which is not always where it was
                        // asked to go: a row the session has given up becomes the oldest one it
                        // still holds, and a row inside the live page becomes the live page.
                        position: Nullable(landed.position),
                        column: U64::new(landed.column),
                        window_revision: U64::new(landed.window_revision),
                    })?,
                    AfterEffect::None,
                ))
            }
            Method::QuestionCreate => {
                let params: kr_protocol::question::QuestionCreateParams = parse(params)?;
                let source = Self::bound_source(state)?;
                let (now, stamp) = self.question_reading();
                let (result, _) = self.questions.create(&source, &params, now, stamp)?;
                Ok((encode(&result)?, AfterEffect::None))
            }
            Method::QuestionCancelOwn => {
                let params: kr_protocol::question::QuestionCancelOwnParams = parse(params)?;
                let source = Self::bound_source(state)?;
                let (result, _) =
                    self.questions
                        .cancel_own(&source, &params, self.question_clock())?;
                Ok((encode(&result)?, AfterEffect::None))
            }
            Method::AlertCreate => {
                let params: kr_protocol::question::AlertCreateParams = parse(params)?;
                let source = Self::bound_source(state)?;
                let result = self
                    .questions
                    .alert(&source, &params, self.question_clock())?;
                Ok((encode(&result)?, AfterEffect::None))
            }
            Method::ItemCreate => {
                let params: kr_protocol::question::ItemCreateParams = parse(params)?;
                let source = Self::bound_source(state)?;
                // Privacy mode turns on under the session's lock, which this holds: a request that
                // was checked before the change and dispatched after it is refused here, so no
                // item is raised once privacy mode is on.
                if session.privacy().is_enabled() {
                    return Err(WorkerError::PermissionDenied {
                        detail: "privacy mode is on for this session, so it offers no link to a \
                                 phone"
                            .to_owned(),
                    });
                }
                let (now, stamp) = self.question_reading();
                let (result, _) = self.questions.create_item(&source, &params, now, stamp)?;
                Ok((encode(&result)?, AfterEffect::None))
            }
            Method::AgentSignalSet => {
                let params: kr_protocol::signal::AgentSignalSetParams = parse(params)?;
                let source = Self::bound_source(state)?;
                let outcome = self.apply_signal(session, &source.process, &params);
                Ok((
                    encode(&kr_protocol::signal::AgentSignalSetResult { outcome })?,
                    AfterEffect::None,
                ))
            }
            // The answering surface. It needs no caller token: what admits it is the actor the
            // host verified and the rights that actor holds for this session, which is exactly why
            // a source cannot reach it and answer its own question.
            Method::QuestionAnswer => {
                let params: kr_protocol::question::QuestionAnswerParams = parse(params)?;
                let (resolution, _) = self.questions.answer(
                    &caller.actor_id,
                    caller.device(),
                    &params,
                    self.question_clock(),
                )?;
                // What is kept is the question as it stood, and each reader is shown an answer
                // built from it ([`Self::shown`]).
                Ok((encode(&resolution)?, AfterEffect::None))
            }
            Method::QuestionCancel => {
                let params: kr_protocol::question::QuestionCancelParams = parse(params)?;
                let (resolution, _) = self.questions.cancel(&params, self.question_clock())?;
                Ok((encode(&resolution)?, AfterEffect::None))
            }
            Method::ActionCancel => {
                let params: kr_protocol::receipt::ActionCancelParams = parse(params)?;
                let journal =
                    session
                        .journal_mut()
                        .ok_or_else(|| WorkerError::JournalUnavailable {
                            detail: "this session retains no receipts, so none can be cancelled"
                                .to_owned(),
                        })?;
                // Who the cancellation may reach was decided before the dispatch marker; this
                // resolves the same target again under the session lock, because the receipt it
                // acts on is what may have moved in between. A caller acting under a grant reaches
                // its own action and no other, whichever socket it came in on: the journal is
                // keyed by the verified actor and the action together, and host-owner authority
                // over somebody else's intent is the local owner's alone.
                let target = Self::cancellation_target(journal, caller, params.action_id)?;
                let receipt = journal.cancel(target, params.action_id, kr_ipc::now_ms())?;
                Ok((
                    encode(&kr_protocol::receipt::ActionCancelResult { receipt })?,
                    AfterEffect::None,
                ))
            }
            // The five agent mutations and the plugin action call. The broker admitted each one
            // before the dispatch marker, and the admission it made is what arrives here: the
            // same permit crossed the marker, so nothing it was checked against could move in
            // between. What leaves this boundary is that permit, because the transport work
            // happens after the session mutex is released — terminal ingestion needs that mutex,
            // and an upstream that is slow to answer must not stop a person typing.
            Method::AgentPromptSubmit
            | Method::AgentPromptQueue
            | Method::AgentTurnSteer
            | Method::AgentTurnCancel
            | Method::AgentApprovalRespond => {
                let Some(Prepared::Upstream(handoff)) = prepared else {
                    return Err(WorkerError::InvalidArgument(format!(
                        "{} reached its effect without the admission that authorises it",
                        method.as_str()
                    )));
                };
                Ok((ParamsValue::empty(), AfterEffect::Upstream(handoff)))
            }
            Method::PluginActionInvoke => {
                // An answer through the connector table's decision destination was admitted
                // before the marker, and its admission leaves this boundary as an approval
                // answer's does, and so does an action whose component's prepared effect the
                // broker validated. An action the host carries out itself was admitted on its
                // class's right, and its receipt is all it is answered with. Every other action
                // was refused before the marker.
                match prepared {
                    Some(Prepared::Upstream(handoff)) => {
                        return Ok((ParamsValue::empty(), AfterEffect::Upstream(handoff)));
                    }
                    Some(Prepared::Presentation(action)) => {
                        return Ok((
                            encode(&kr_protocol::agent::PluginActionInvokeResult {
                                mutation: Nullable::null(),
                                action,
                            })?,
                            AfterEffect::None,
                        ));
                    }
                    // Stopped before the marker and never applied.
                    Some(Prepared::NeedsPreparation(_) | Prepared::Paste(_)) | None => {}
                }
                let params: kr_protocol::agent::PluginActionInvokeParams = parse(params)?;
                Err(crate::broker::BrokerError::UnsupportedCapability {
                    detail: format!(
                        "{} has no prepared effect this broker validated",
                        params.action
                    ),
                }
                .into())
            }
            Method::InputPastePath => {
                // The claim was made outside the boundary and is revalidated inside it. A paste
                // that reaches its effect without one was stopped before the marker.
                let Some(Prepared::Paste(claimed)) = prepared else {
                    return Err(WorkerError::InvalidArgument(format!(
                        "{} reached its effect without the claim that authorises it",
                        method.as_str()
                    )));
                };
                self.paste_at_the_boundary(session, state, mutation, caller, *claimed)
            }
            _ => Err(WorkerError::InvalidArgument(format!(
                "{} is not a mutation this worker serves",
                method.as_str()
            ))),
        }
    }
}

/// The screen one subscription is drawn before its live output begins.
///
/// It is the canonical screen as the terminal engine holds it, rendered side-effect free, not the
/// bytes that produced it. A terminal that joins mid-session therefore sees what is on the screen
/// without anything that was an event when it happened happening again.
#[derive(Clone, Debug)]
pub struct JoinedScreen {
    /// The cursor the screen was taken at. Live output continues from here.
    pub cursor: u64,
    /// The bytes that draw it, for an attachment whose destination is a terminal of this size.
    ///
    /// Empty for a projected attachment: it holds the canonical grid as state and draws it itself,
    /// and its screen is queued through its own subscription so that it is charged to that
    /// subscriber's bound rather than written around it.
    pub bytes: Vec<u8>,
    /// The part of the stream that is no longer readable, when the client had fallen behind it.
    pub gap: Option<kr_protocol::recovery::HistoryGap>,
}

/// The first page of a recovery, and what the view that asked for it was shown.
struct Recovered {
    /// The page.
    page: crate::recovery::RecoveryPage,
    /// Every resource of the whole copy that has not ended, when the copy was held to a filter.
    shown: std::collections::BTreeSet<kr_protocol::ids::PendingResourceId>,
}

/// Where a mutation's answer came from.
///
/// The value is the same either way. What differs is what producing it means: performing the
/// action, or handing back what an earlier submission of the same action produced. A proxy is told
/// which, because passing a retained result on is a read of somebody's receipt.
enum Answered {
    /// This worker performed the action now.
    Performed(ParamsValue),
    /// The journal already held this action's result.
    Retained(ParamsValue),
    /// An admitted upstream operation whose transport work has not happened yet.
    ///
    /// The admission is committed and the boundary is over. What is left is bytes reaching the
    /// upstream and the outcome being recorded, and neither of those holds anything this worker
    /// needs for something else.
    Upstream {
        /// The admitted operation and what recording it means.
        handoff: Box<UpstreamHandoff>,
        /// The action the outcome is recorded against.
        action_id: kr_protocol::ids::ActionId,
        /// The principal whose action it is.
        actor_id: ActorId,
    },
    /// A paste that has been handed to the terminal's writer, whose word has not come yet.
    Paste {
        /// The paste and what recording it means.
        wait: Box<PasteWait>,
        /// The action the outcome is recorded against.
        action_id: kr_protocol::ids::ActionId,
        /// The principal whose action it is.
        actor_id: ActorId,
    },
    /// An accepted action whose effect is being prepared outside the boundary.
    ///
    /// Nothing durable beyond its accepted receipt has happened. The connection's loop prepares it
    /// on a task of its own and the action comes back for its revalidation and its marker.
    Prepare(Box<PendingPreparation>),
    /// A launch the reader is deciding.
    ///
    /// Every method but this one is finished when the boundary ends. A launch's effect is the
    /// reservation and the request in the reader's mailbox; its outcome is what the reader did,
    /// and only the reader knows that.
    Launch {
        /// The transaction.
        transaction: kr_shell_integration::contract::requests::LaunchTransactionId,
        /// Where the reader's word arrives.
        receiver: tokio::sync::oneshot::Receiver<crate::fence::driver::LaunchAnswer>,
    },
}

/// Who one request is served as.
///
/// A local caller is the operating-system identity the socket authenticated. A forwarded caller is
/// whoever the control daemon authenticated somewhere else, and the daemon vouches for four things
/// this worker cannot establish for itself: the principal, the ingress the request entered the host
/// by, the grant it was checked against and the authority revision it was checked at.
#[derive(Clone, Debug)]
pub struct Caller {
    /// The principal the request is attributed to.
    pub actor_id: ActorId,
    /// Where the request entered the host.
    pub ingress: ActorIngress,
    /// The grant the daemon checked it against, when one applies.
    pub grant_id: Nullable<kr_protocol::ids::GrantId>,
    /// The paired device the request came from, when it came from one.
    ///
    /// An answer records it beside the principal, because section 25 returns the answering device
    /// as well as the actor to the agent that asked.
    pub device_id: Nullable<kr_protocol::ids::DeviceId>,
    /// The authority revision the daemon validated that grant at.
    ///
    /// A forwarded request carries one; a local caller does not, because its authority is the
    /// operating-system identity the socket authenticated rather than a grant.
    pub validated_revision: Option<kr_protocol::ids::AuthorityRevision>,
    /// When the authority behind the request runs out, on the machine's own continuous clock.
    ///
    /// A mutation carries its accepted deadline, but a read carries none of its own and raw input
    /// is a read. Without this, input admitted a moment before a grant expired could still be
    /// written to the application afterwards, because the queue it waits in is not the check that
    /// admitted it. Absent for a caller whose authority does not expire.
    pub authority_deadline_boot_ms: Option<u64>,
    /// When the membership lease a local caller of a held method answers to runs out in UTC, kept
    /// beside its continuous end so that input waiting for the terminal is checked against it
    /// again when it is about to be written. Absent for every other caller.
    pub authority_utc_deadline_ms: Option<u64>,
    /// How many times the host had restricted what its local owner may do when this caller's held
    /// request was admitted, so that the dispatch boundary can refuse one that waited across a
    /// restriction. Absent for every other caller.
    pub gate_restrictions: Option<u64>,
    /// The rights the grant this caller's *mutation* was checked against carries.
    ///
    /// Section 8's intersection of requested attachment capabilities with the actor's rights is
    /// made from this, because the worker holds no grants of its own and an attachment is admitted
    /// here. Empty for a caller whose authority is not a grant, and empty on a read: an
    /// attachment's capabilities are fixed where it is admitted, and every later operation is
    /// checked against what that admission granted rather than against the grant a second time.
    pub grant_rights: CanonicalSet<kr_protocol::rights::ActionRight>,
    /// The history scope of the grant the daemon decided this caller's read under, when one came
    /// with it.
    ///
    /// Only a forwarded read carries one ([`Self::within`]); [`Self::history_filter`] is where it
    /// is used.
    pub history: Option<kr_protocol::grant::HistoryScope>,
    /// The kind of grant the daemon decided this caller's attach under, when it said.
    ///
    /// An attachment decided under a share is drawn the screen the share's issuer was shown, and
    /// one a daemon did not say was decided under a pairing grant is drawn as a share's is: this
    /// worker holds no grants, and the narrower screen discloses nothing the other does not.
    pub screen_basis: Option<kr_protocol::local::ScreenBasis>,
    /// The controller generation the daemon's envelope speaks for, for a forwarded request.
    ///
    /// A dispatch under the remote lease is held to the generation the worker accepts, so an
    /// envelope a replaced generation built is not taken for a replacement's.
    pub controller_generation: Option<ControllerGeneration>,
    /// The remote dispatch lease the daemon took for this mutation, anchored on this worker's
    /// clock when its frame arrived.
    ///
    /// Only a paired device's mutation carries one, and the service holds the dispatch to it in its
    /// serial path, immediately before the dispatch marker.
    pub dispatch_lease: Option<kr_transport::lease::DispatchLease>,
    /// Which forms of quiet item this caller may be shown, and may dismiss.
    ///
    /// A form is named only where the daemon said so on the frame, for a paired device: an owner
    /// device whose hello offered the capability of that form. A local caller names none, and a
    /// frame that says nothing names none.
    pub item_reach: kr_protocol::question::ItemReach,
}

impl Caller {
    /// Returns the caller of a request that arrived on this connection's own socket.
    #[must_use]
    pub fn local(actor_id: ActorId) -> Self {
        Self {
            actor_id,
            ingress: ActorIngress::LocalIpc,
            grant_id: Nullable::null(),
            device_id: Nullable::null(),
            validated_revision: None,
            authority_deadline_boot_ms: None,
            authority_utc_deadline_ms: None,
            gate_restrictions: None,
            grant_rights: CanonicalSet::new(),
            history: None,
            screen_basis: None,
            controller_generation: None,
            dispatch_lease: None,
            item_reach: kr_protocol::question::ItemReach::NONE,
        }
    }

    /// Returns the caller the control daemon vouched for, under the rights it checked.
    #[must_use]
    pub fn forwarded(
        actor: &ActorEnvelope,
        grant_rights: &CanonicalSet<kr_protocol::rights::ActionRight>,
    ) -> Self {
        Self {
            actor_id: actor.actor_id.clone(),
            ingress: actor.ingress,
            grant_id: actor.grant_id,
            device_id: actor.device_id,
            validated_revision: actor.grant_revision.as_ref().copied(),
            authority_deadline_boot_ms: None,
            authority_utc_deadline_ms: None,
            gate_restrictions: None,
            grant_rights: grant_rights.clone(),
            history: None,
            screen_basis: None,
            controller_generation: Some(actor.controller_generation),
            dispatch_lease: None,
            item_reach: kr_protocol::question::ItemReach::NONE,
        }
    }

    /// Returns the same caller, shown quiet items of the forms its frame said it may be.
    ///
    /// The daemon says it only for an owner device, and this holds the caller to that: nothing but
    /// a paired device that names itself reads an item, whatever a frame says. A frame that says
    /// the link form alone never reaches a file item, and one that says the file form alone never
    /// reaches a link.
    #[must_use]
    pub const fn reading_items(mut self, said: kr_protocol::question::ItemReach) -> Self {
        let named =
            matches!(self.ingress, ActorIngress::PairedDevice) && self.device_id.is_present();
        self.item_reach = kr_protocol::question::ItemReach {
            link: said.link && named,
            file: said.file && named,
        };
        self
    }

    /// Returns the same caller, holding the remote dispatch lease its frame carried.
    #[must_use]
    pub const fn holding_a_dispatch_lease(
        mut self,
        lease: Option<kr_transport::lease::DispatchLease>,
    ) -> Self {
        self.dispatch_lease = lease;
        self
    }

    /// Returns the same caller, with when the authority behind its request runs out.
    #[must_use]
    pub const fn until(mut self, authority_deadline_boot_ms: Option<u64>) -> Self {
        self.authority_deadline_boot_ms = authority_deadline_boot_ms;
        self
    }

    /// Returns the same caller, with the kind of grant the daemon decided its attach under.
    #[must_use]
    pub const fn with_screen_basis(
        mut self,
        basis: Option<kr_protocol::local::ScreenBasis>,
    ) -> Self {
        self.screen_basis = basis;
        self
    }

    /// Returns the same caller, reading within the history scope the daemon sent with its read.
    #[must_use]
    pub fn within(mut self, history: Option<kr_protocol::grant::HistoryScope>) -> Self {
        self.history = history;
        self
    }

    /// Returns the shared history filter this caller reads `entry`'s method through, or `None`
    /// when nothing here can hold its answer to the grant it acts under.
    ///
    /// The one place a caller becomes a history filter. A scope that came with the read decides,
    /// whoever carries it: it is the grant's, and a scope never widens what a caller reads. It sees
    /// the session when the method's entry always requires `session.view`, because the daemon
    /// checked every right the entry names before it forwarded the read. Without a scope, only the
    /// local owner reads, and it reads everything: its authority is the operating-system identity
    /// the listener authenticated, and there is no grant to narrow. Anybody else acts under a grant
    /// whose scope did not come with the read.
    #[must_use]
    pub fn history_filter(
        &self,
        entry: &kr_protocol::authority::MethodEntry,
    ) -> Option<crate::history_filter::HistoryFilter> {
        let session_view = entry.required_rights.iter().any(|required| {
            required.when == kr_protocol::authority::RightCondition::Always
                && required.authority
                    == kr_protocol::authority::RequiredAuthority::Right {
                        right: kr_protocol::rights::ActionRight::SessionView,
                    }
        });
        self.viewer_scope(session_view)
            .map(crate::history_filter::HistoryFilter::new)
    }

    /// Returns the filter that decides how much of the screen this caller is drawn: the one its
    /// grant's history scope gives, or none for a caller that carries no scope.
    #[must_use]
    fn history_filter_for_the_screen(&self) -> Option<crate::history_filter::HistoryFilter> {
        self.viewer_scope(true)
            .map(crate::history_filter::HistoryFilter::new)
    }

    /// Returns what this caller is shown of a retained result: everything, what its history scope
    /// reaches, or the state of its action alone.
    ///
    /// `view` says whether the caller holds `session.view` over the session, which is not what
    /// [`Self::history_filter`] reads from a method's entry: a retained result is read under the
    /// present view authority the control daemon decided the request with, which is an
    /// intersection, not a right the entry names. For a mutation it is the rights the grant
    /// carried, and for a forwarded `action.read` it is always true, because the daemon forwards
    /// that read only after it has decided `session.view` over the routed session. The scope's
    /// reach is built as though the caller held the right, so that whether it may *answer* a
    /// question is decided by its history and its names alone.
    ///
    /// It is built from the same scope as [`Self::history_filter`], so a caller's history
    /// becomes a viewer's scope in one place.
    #[must_use]
    pub fn disclosure(&self, view: bool) -> Disclosure {
        use crate::history_filter::HistoryFilter;
        match self.viewer_scope(true) {
            Some(scope) if scope.is_unrestricted() && self.item_reach.any() => {
                Disclosure::WholeWithItems(self.item_reach)
            }
            Some(scope) if scope.is_unrestricted() => Disclosure::Whole,
            Some(scope) => Disclosure::Scoped {
                reach: HistoryFilter::new(scope),
                view,
                items: self.item_reach,
            },
            None => Disclosure::StateOnly,
        }
    }

    /// Returns the viewer scope this caller reads under: the scope that came with its frame,
    /// whoever carries it, else the owner's when this is the local owner, else none.
    ///
    /// The one place a caller becomes a viewer's scope. A scope that came with the frame is the
    /// grant's, and a scope never widens what a caller reads; without one only the local owner
    /// reads, and it reads everything, because there is no grant to narrow it.
    fn viewer_scope(&self, session_view: bool) -> Option<crate::history_filter::ViewerScope> {
        use crate::history_filter::ViewerScope;

        if let Some(history) = &self.history {
            return Some(ViewerScope::from_history(history, session_view));
        }
        self.is_local_owner().then(ViewerScope::owner)
    }

    /// Returns true when this caller reached the host over a network transport.
    #[must_use]
    pub const fn is_remote(&self) -> bool {
        self.ingress.is_remote()
    }

    /// Returns true when this caller is the local owner: the operating-system user the listener
    /// authenticated, acting under no grant.
    ///
    /// A grant is what section 10's history rule and an attachment's rights narrow, and the owner
    /// is the one caller that holds none. The rule is stated as what the owner is rather than as
    /// what a grant holder is not, so every caller outside it is narrowed: one that named a grant
    /// is held to it whichever socket the daemon heard it on, and one that reached the host any
    /// other way is held to a grant even when it names none, which then carries nothing.
    #[must_use]
    pub const fn is_local_owner(&self) -> bool {
        matches!(self.ingress, ActorIngress::LocalIpc) && !self.grant_id.is_present()
    }

    /// Returns the paired device this caller is, when it is one.
    #[must_use]
    pub const fn device(&self) -> Option<kr_protocol::ids::DeviceId> {
        match self.device_id.as_ref() {
            Some(device_id) => Some(*device_id),
            None => None,
        }
    }
}

/// What decides whether a mutation may be admitted for the first time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Freshness {
    /// The action window this connection holds, and the instant the host read the request.
    ///
    /// Section 9 measures a requested lifetime from receipt time, and admission runs inside a
    /// serial boundary a request may have queued for, so the instant travels with the question
    /// rather than being sampled when the answer is worked out.
    Window(ContinuousInstant),
    /// The deadline the control daemon derived, anchored on this worker's clock as the frame
    /// arrived.
    ///
    /// The wire carries it as a reading of the machine's own boot clock, which both processes read
    /// the same, rather than as either process's continuous instant, which means nothing to the
    /// other. What this holds is what was left of it, anchored the moment the frame is read and
    /// before this worker waits for anything, so nothing the worker then waits for gives the
    /// action its time back.
    ///
    /// `None` is a deadline that had already passed when the frame arrived. A retained action is
    /// still answered under it, because a receipt outlives its freshness; a first admission is
    /// not, because there is no lifetime left to admit one under.
    Vouched(Option<ContinuousInstant>),
}

/// The subject facts a mutation requires to still be true.
///
/// A precondition map is not a closed object with nullable fields: a caller states what it depends
/// on, and states nothing about the rest. Absence therefore means "no precondition". An explicit
/// null is neither: it names a fact and then declines to say what it should be, so it is refused
/// rather than read as absence. The map itself is closed, so a precondition this host does not
/// implement is a refusal, not a field that quietly has no effect.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MutationPreconditions {
    /// The content revision the controller checked for a prompt that names a draft.
    pub draft_revision: Option<kr_protocol::ids::DraftRevision>,
    /// The lifecycle state the session must be in.
    pub session_state: Option<kr_protocol::session::SessionState>,
    /// The geometry epoch the session must be at.
    pub geometry_epoch: Option<kr_protocol::ids::GeometryEpoch>,
    /// The input lease epoch the session must be at.
    pub input_lease_epoch: Option<kr_protocol::ids::InputLeaseEpoch>,
    /// The output cursor the session must be at.
    pub output_cursor: Option<u64>,
    /// The uncertain outcome this request supersedes, and the revision it was read at.
    ///
    /// Section 23 requires an explicit later request to *show* the earlier unknown result. The two
    /// keys are one precondition, because either alone proves nothing: an identifier without a
    /// revision does not say the result was read, and a revision without an identifier does not
    /// say which result.
    pub supersedes: Option<crate::action::dedup::Supersession>,
}

impl MutationPreconditions {
    /// The keys a precondition map may carry.
    pub const KEYS: [&'static str; 7] = [
        kr_protocol::action::DRAFT_REVISION_KEY,
        "geometry_epoch",
        "input_lease_epoch",
        "output_cursor",
        "session_state",
        kr_protocol::action::SUPERSEDES_ACTION_KEY,
        kr_protocol::action::SUPERSEDES_REVISION_KEY,
    ];

    /// Reads a precondition map out of a mutation's `expected` field.
    ///
    /// # Errors
    ///
    /// Returns an invalid-argument failure when the value is not a map, names a precondition this
    /// host does not implement, or carries an explicit null.
    pub fn parse(expected: &ParamsValue) -> Result<Self> {
        let kr_cbor::CanonicalValue::Map(map) = expected.as_value() else {
            return Err(WorkerError::InvalidArgument(
                "the subject preconditions are a map of the facts the caller depends on".to_owned(),
            ));
        };
        let mut preconditions = Self::default();
        let mut supersedes_action = None;
        let mut supersedes_revision = None;
        for (key, value) in map.entries() {
            if matches!(value, kr_cbor::CanonicalValue::Null) {
                return Err(WorkerError::InvalidArgument(format!(
                    "the precondition {key} names a fact and then says nothing about it"
                )));
            }
            match key.as_str() {
                kr_protocol::action::DRAFT_REVISION_KEY => {
                    preconditions.draft_revision =
                        kr_protocol::action::expected_draft_revision(expected)
                            .map_err(|error| WorkerError::InvalidArgument(error.to_string()))?;
                }
                "session_state" => {
                    preconditions.session_state = Some(decode_precondition(key, value)?);
                }
                "geometry_epoch" => {
                    preconditions.geometry_epoch = Some(decode_precondition(key, value)?);
                }
                "input_lease_epoch" => {
                    preconditions.input_lease_epoch = Some(decode_precondition(key, value)?);
                }
                "output_cursor" => {
                    preconditions.output_cursor = Some(decode_precondition(key, value)?);
                }
                kr_protocol::action::SUPERSEDES_ACTION_KEY => {
                    supersedes_action = Some(decode_precondition(key, value)?);
                }
                kr_protocol::action::SUPERSEDES_REVISION_KEY => {
                    supersedes_revision = Some(decode_precondition::<U64>(key, value)?.get());
                }
                other => {
                    return Err(WorkerError::InvalidArgument(format!(
                        "{other} is not a precondition this host evaluates"
                    )));
                }
            }
        }
        preconditions.supersedes = match (supersedes_action, supersedes_revision) {
            (None, None) => None,
            (Some(action_id), Some(revision)) => Some(crate::action::dedup::Supersession {
                action_id,
                revision,
            }),
            _ => {
                return Err(WorkerError::InvalidArgument(format!(
                    "{} and {} are one precondition and are given together",
                    kr_protocol::action::SUPERSEDES_ACTION_KEY,
                    kr_protocol::action::SUPERSEDES_REVISION_KEY
                )));
            }
        };
        Ok(preconditions)
    }
}

fn decode_precondition<T: kr_protocol::wire::WireMessage>(
    key: &str,
    value: &kr_cbor::CanonicalValue,
) -> Result<T> {
    kr_protocol::wire::from_value(value)
        .map_err(|error| WorkerError::InvalidArgument(format!("the precondition {key}: {error}")))
}

/// What a worker was told about the host it belongs to.
#[derive(Clone, Debug)]
pub struct ServiceBinding {
    /// The environment the session belongs to.
    pub environment_id: EnvironmentId,
    /// The boot the worker is running in.
    pub boot_identity: BootIdentity,
    /// The controller key recorded at spawn, which every generation token is checked against.
    pub controller_public_key: AuthorisationKey,
    /// The generation that spawned this worker.
    pub controller_generation: ControllerGeneration,
    /// The worker build.
    pub build_id: kr_protocol::ids::BuildId,
    /// Tests can omit the attention reader. A requested path must be the session's own.
    #[cfg(any(test, feature = "testing"))]
    pub journal_path: Option<std::path::PathBuf>,
}

/// A privacy transition this worker has raised, which its caller settles once it has tried to
/// commit the new generation.
///
/// Settling it tells the control daemon the transition has ended, with the generation the journal
/// holds then, whether the commit succeeded or failed; the daemon releases none of the session's
/// text until it has. One that is dropped without being settled is settled then, by a statement
/// sent from a task of its own.
#[must_use = "a raised transition holds back the session's attention text until it is settled"]
pub struct PrivacyTransition {
    service: Arc<WorkerService>,
    /// The turn that keeps a second transition from being raised meanwhile.
    turn: Option<tokio::sync::OwnedMutexGuard<()>>,
}

impl std::fmt::Debug for PrivacyTransition {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PrivacyTransition")
            .field("settled", &self.turn.is_none())
            .finish_non_exhaustive()
    }
}

impl PrivacyTransition {
    /// Settles the transition after the commit attempt, succeeded or failed.
    ///
    /// The statement is sent on a task of its own, so a caller that stops waiting for this does
    /// not stop the statement.
    pub async fn settle(mut self) {
        if let Some(stating) = self.settle_now() {
            let _ = stating.await;
        }
    }

    /// Settles the transition in the fence and starts the statement that says so.
    fn settle_now(&mut self) -> Option<tokio::task::JoinHandle<bool>> {
        let turn = self.turn.take()?;
        let settled = self
            .service
            .attention_fence
            .settle(|| self.service.journal_generation());
        drop(turn);
        let deadline = tokio::time::Instant::now() + crate::attention_fence::ATTENTION_BARRIER_WAIT;
        self.service
            .state_fence(settled.connection_id?, settled, deadline)
    }
}

impl Drop for PrivacyTransition {
    fn drop(&mut self) {
        // The statement's task outlives this; with no runtime to run it on, the connection is
        // ended instead, and the next one states the settled fence first.
        let _ = self.settle_now();
    }
}

/// What a request has passed before its method runs, and what it goes on with.
struct Prechecked {
    method: Method,
    /// The caller bounded by the local owner's lease, when the lease bounds it.
    bounded: Option<Caller>,
}

impl Prechecked {
    /// The caller the method runs as.
    fn caller<'a>(&'a self, caller: &'a Caller) -> &'a Caller {
        self.bounded.as_ref().unwrap_or(caller)
    }
}

/// The answer to a keystroke batch, and whether the local owner's lease held it.
struct Served {
    reply: ControlFrame,
    held: bool,
}

/// A connection's attachment list, held by a thread of a test until this is dropped.
#[cfg(feature = "testing")]
#[derive(Debug)]
pub struct ListHold {
    release: Option<std::sync::mpsc::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
    waits: Arc<std::sync::atomic::AtomicUsize>,
}

#[cfg(feature = "testing")]
impl ListHold {
    /// Returns how many checks of the list have found it held and waited for it.
    #[must_use]
    pub fn waits(&self) -> usize {
        self.waits.load(std::sync::atomic::Ordering::SeqCst)
    }
}

#[cfg(feature = "testing")]
impl Drop for ListHold {
    fn drop(&mut self) {
        drop(self.release.take());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// What a request reads of the connection it arrived on.
///
/// A keystroke is served from these and the input domain and from nothing else of the connection,
/// so it can be served while the connection's own loop is busy with a request that waits. They are
/// set in the frames the loop handles itself (the opening exchange, a role, a generation) and the
/// handles in them are shared, so a copy taken while the loop is busy stays true for as long as it
/// is busy.
#[derive(Clone, Debug)]
pub struct ConnectionFacts {
    /// The connection identity the host assigned.
    pub connection_id: ConnectionId,
    /// True once version negotiation has succeeded.
    pub negotiated: bool,
    /// Selected on this controller connection, after any withheld capabilities.
    paste_settlement: bool,
    /// True once a controller generation has been accepted on this connection.
    pub controller: bool,
    /// Which kind of client opened this connection, as it declared in its hello.
    pub client_kind: LocalClientKind,
    /// What holds this connection's frames to the local owner's lease, once it has declared itself
    /// a local client. Absent for a connection built without a service (a test).
    pub(crate) local: Option<Arc<crate::local_gate::LocalWrites>>,
    /// The generation this connection proved, when it is a controller.
    pub generation: Option<ControllerGeneration>,
    /// What a controller connection is for, as it declared before presenting a token.
    pub controller_role: ControllerConnectionRole,
    /// The attachments this connection owns.
    ///
    /// Shared with the connection's registration, so a withdrawal can take them back without
    /// waiting for this connection's own loop to come back round. An input lane's list stays
    /// empty: its binding is borrowed from its parent, so its clean-up detaches nothing.
    pub attachments: Arc<Mutex<Vec<AttachmentId>>>,
    /// How many times a check of the list found it held and waited for it, for this host's own
    /// tests. Shared with the connection's registration, as the list is.
    #[cfg(feature = "testing")]
    pub(crate) list_waits: Arc<std::sync::atomic::AtomicUsize>,
    /// The input lane this connection carries, once its first frame has bound it.
    pub(crate) lane: Option<crate::input_lane::LaneId>,
    /// The host-issued principal this connection acts under.
    ///
    /// It is built from the authenticated operating-system caller. A local caller never asserts
    /// its own provenance and never borrows a device identity.
    pub actor_id: ActorId,
}

/// The refusal a connection that a restriction withdrew gets when it asks to attach.
fn withdrawn_connection_refusal() -> WorkerError {
    WorkerError::PermissionDenied {
        detail: "this connection was withdrawn when the host restricted what its local owner may \
                 do; open a new one to attach"
            .to_owned(),
    }
}

impl ConnectionFacts {
    /// Whether this connection can first-admit a mutation under an action window of its own.
    ///
    /// The control daemon's attention, descriptions and checks connections carry one kind of
    /// request each and are refused anything else, so a window renewed on one is never presented.
    fn admits_mutations(&self) -> bool {
        !(self.controller
            && matches!(
                self.controller_role,
                ControllerConnectionRole::Attention
                    | ControllerConnectionRole::Descriptions
                    | ControllerConnectionRole::Checks
                    | ControllerConnectionRole::Offer
                    | ControllerConnectionRole::ProxyInput
            ))
    }

    /// Records an attachment this connection now owns, unless `latch` says the connection has been
    /// withdrawn. The latch is read with the list's lock held, so the record and the check are one
    /// step against a withdrawal, which sets the latch and only then takes the list. Returns
    /// whether the attachment was recorded.
    fn add_attachment_unless_withdrawn(
        &self,
        latch: &Withdrawal,
        attachment_id: AttachmentId,
    ) -> bool {
        let mut held = self
            .attachments
            .lock()
            .expect("the attachment list is not poisoned");
        if latch.is_set() {
            return false;
        }
        held.push(attachment_id);
        true
    }

    /// Forgets an attachment this connection has given up.
    fn remove_attachment(&self, attachment_id: AttachmentId) {
        self.attachments
            .lock()
            .expect("the attachment list is not poisoned")
            .retain(|held| *held != attachment_id);
    }

    /// Returns whether this connection owns the attachment.
    ///
    /// The launch view asks this after it has read the input domain and let it go, and the answer
    /// is one to build on because of three facts. An attach takes no lease. A lease is taken only
    /// for an attachment in this list. A detach releases the lease before it removes the
    /// attachment from the list. A change that breaks one of them breaks that answer.
    ///
    /// The input domain is never held when this is called: in a build that checks, a call with it
    /// held is a panic that names the mistake. When another thread holds the list, the wait is made
    /// off the executor.
    fn holds_attachment(&self, attachment_id: AttachmentId) -> bool {
        #[cfg(debug_assertions)]
        crate::input_domain::assert_not_held("a wait for an attachment list");
        let held = match self.attachments.try_lock() {
            Ok(held) => held,
            Err(std::sync::TryLockError::Poisoned(_)) => {
                panic!("the attachment list is not poisoned")
            }
            Err(std::sync::TryLockError::WouldBlock) => {
                #[cfg(feature = "testing")]
                self.list_waits
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                off_the_executor(|| {
                    self.attachments
                        .lock()
                        .expect("the attachment list is not poisoned")
                })
            }
        };
        held.contains(&attachment_id)
    }

    /// Takes every attachment this connection still owns, each with a ticket that `tickets`
    /// registers in the same hold of the list, so that no reader of the list sees it empty while
    /// the detaches have no ticket.
    fn take_attachments(&self, tickets: &Arc<DetachTickets>) -> Vec<(AttachmentId, DetachTicket)> {
        let mut held = self
            .attachments
            .lock()
            .expect("the attachment list is not poisoned");
        let taken = std::mem::take(&mut *held);
        let given = tickets.begin(taken.len());
        taken.into_iter().zip(given).collect()
    }
}

/// A subscription the connection has made and its delivery has not yet started.
///
/// `shown` and `facts` are read where the subscription is made, which is where the grant of the
/// request is at hand. The delivery that starts from this has no request of its own, so it carries
/// them for the launch surface events it sends.
#[derive(Debug)]
pub(crate) struct Subscribed {
    /// The attachment whose output the stream carries.
    pub(crate) attachment_id: AttachmentId,
    /// The attachment's output, from the cursor the subscription began at.
    pub(crate) stream: crate::output::OutputStream,
    /// Whether the grant of the subscribing request reaches the live screen.
    pub(crate) shown: bool,
    /// What the session fixes for a launch surface.
    pub(crate) facts: crate::launch_surface::LaunchFacts,
}

/// What one connection knows about itself.
#[derive(Debug)]
pub struct ConnectionState {
    /// What a request reads of this connection.
    pub facts: ConnectionFacts,
    /// Where this connection's requests originally entered, when it is a process bridge's helper
    /// and said so in its hello. Kept for the life of the connection: a connection says hello once.
    ///
    /// It is a record of how the connection arrived and never authority. What a request may do is
    /// decided by the operating-system identity of the peer and the actor envelope built from it,
    /// and no decision about authority reads this, so a later reader must not take it for
    /// something checked. Two things read it. An attachment made on a connection whose origin says
    /// its terminal takes no clipboard writes is sent none, which only narrows what the attachment
    /// is sent. And a connection that has one is sent a keepalive on a clock, because a bridge's
    /// invoker waits on silence; that gives the connection nothing.
    pub origin: Option<kr_protocol::local::BridgeOrigin>,
    /// What the peer said it can receive. Nothing this worker sends exceeds it.
    pub peer_limits: kr_protocol::hello::ReceiveLimits,
    /// The event stream identifier notifications carry.
    pub stream_id: StreamId,
    /// The challenge this connection issued to a controller, consumed once.
    pub generation_nonce: Option<Nonce256>,
    /// The number this worker drew for this connection when it answered the hello.
    pub generation_order: u64,
    /// The latch this connection's registration is withdrawn by.
    ///
    /// Read where a recovery copy is installed, so a first page that was admitted before the
    /// withdrawal and finished after it keeps nothing: the latch is set before the copies are
    /// swept, and the sweep waits for the lock the installation holds, so an installation either
    /// sees the latch or is undone by the sweep.
    pub(crate) withdrawn: Arc<Withdrawal>,
    /// The output subscription waiting to be started.
    pub(crate) subscribed: Option<Subscribed>,
    /// A close that has been admitted and whose acceptance has not yet been written.
    pub close_gate: Option<(kr_protocol::ids::ActionId, crate::runtime::CloseGate)>,
    /// Whether the request this connection is answering now is one the local owner's lease
    /// admitted as a held method. Set by the request that was handled, read once its answer has
    /// been dealt with.
    answering_held: bool,
    /// A launch this connection asked for, whose answer the reader has not given yet.
    ///
    /// The connection's own loop takes it and hands it to a task of its own, so the read loop goes
    /// on serving this client while its launch is with the reader.
    pub pending_launch: Option<PendingLaunch>,
    /// A page the control daemon asked for, to be read and answered on its own task.
    pub pending_page: Option<PendingPage>,
    /// A request for description facts the control daemon made, to be answered on its own task,
    /// which is held in the same place as a page.
    pub pending_facts: Option<PendingFacts>,
    /// The task reading or holding that page, while it is.
    pub page_task: Option<tokio::task::JoinHandle<()>>,
    /// What tells that task a newer request has replaced it.
    pub page_cancel: Option<tokio::sync::oneshot::Sender<()>>,
    /// An admitted upstream operation whose transport work has not happened yet.
    ///
    /// The connection's own loop takes it and hands it to a task of its own. Section 12 has this
    /// socket carry the same client's next keystroke, its interrupt, its detach and its keepalive,
    /// and none of those waits behind an upstream that is slow to answer.
    pub pending_upstream: Option<PendingUpstream>,
    /// A paste handed to the terminal's writer, whose word has not come yet.
    ///
    /// The connection's own loop takes it and hands it to a task of its own, for the same reason.
    pub pending_paste: Option<PendingPaste>,
    /// An accepted action whose effect is to be prepared outside the boundary.
    ///
    /// The connection's own loop takes it and hands it to a task of its own, for the same reason.
    pending_preparation: Option<PendingPreparation>,
    /// A close whose acceptance was written and whose delivery a proxy has not yet confirmed.
    pub pending_delivery: Option<(kr_protocol::ids::ActionId, crate::runtime::PendingDelivery)>,
    /// A generation challenge waiting to be sent after the current reply.
    pub pending_challenge: Option<ControlFrame>,
    /// The queue of a lane this connection has just bound, for the task that writes it.
    pub(crate) pending_lane: Option<Arc<crate::input_lane::LaneQueue>>,
    /// The parts of a snapshot of plugin admissions received so far, applied once all have come.
    pub admissions_parts: Vec<kr_protocol::admission::PluginAdmissions>,
    /// The parts of a report on plugin admissions still to be sent after the current reply.
    pub pending_report: Vec<ControlFrame>,
    /// The first statement of a newly accepted attention connection, sent after the acceptance.
    pub pending_statement: Option<crate::attention_fence::Statement>,
    /// The screen a new subscription is drawn before live output resumes.
    pub restoration: Option<JoinedScreen>,
    /// The semantic snapshots this connection is part-way through reading.
    semantic_snapshots: SemanticSnapshots,
    /// The delivery task this connection owns, cancelled when the connection goes.
    delivery: Option<Delivery>,
    /// The calling process the kernel named, where the platform reports one.
    ///
    /// It is what a question's source binding is established from, and it comes from the socket
    /// rather than from anything the caller sent.
    pub peer_pid: Option<u32>,
    /// That process's start identity, read when the connection was accepted.
    ///
    /// Pinning it here is what stops a process identifier the kernel recycles while this
    /// connection is open from being answered as though it were the caller that opened it.
    pub peer_process: Option<kr_protocol::identity::ProcessStartIdentity>,
    /// This connection's own writer, which the wait for the dispatch boundary asks whether the
    /// peer has gone: the operating system answers through it, and nothing is read.
    pub(crate) peer_watch: Option<Arc<Mutex<kr_ipc::framed::FrameWriter>>>,
    /// Set when a request that waited for the dispatch boundary found its peer gone and was dropped:
    /// the connection's loop ends at once, before it serves anything behind that request.
    pub(crate) ended: bool,
    /// What binding the caller to this session came to, for the mutation being dispatched now.
    ///
    /// Asking the kernel who the caller is takes as long as the kernel takes, so it is done before
    /// the mutation takes the session, and the checks that run while the session is held read the
    /// answer from here. Set for each mutation, and read only by the ones that bind their caller.
    pub(crate) binding: Option<crate::questions::binding::Binding>,
    /// Set by a read that filled the address of a quiet item into its answer, and taken where the
    /// answer is sent: an answer that carries an address is replaced by a refusal if privacy mode
    /// turned on between the read and the send.
    pub(crate) item_in_reply: std::sync::atomic::AtomicBool,
    next_request: u64,
}

impl ConnectionState {
    /// Builds the state for a fresh connection.
    ///
    /// `attachments` is the registration's own list, so what this connection takes and what a
    /// withdrawal gives back are one list rather than two that can disagree.
    #[must_use]
    pub fn new(
        connection_id: ConnectionId,
        peer: &PeerIdentity,
        attachments: Arc<Mutex<Vec<AttachmentId>>>,
    ) -> Self {
        Self {
            facts: ConnectionFacts {
                connection_id,
                negotiated: false,
                paste_settlement: false,
                controller: false,
                client_kind: LocalClientKind::Cli,
                local: None,
                generation: None,
                controller_role: ControllerConnectionRole::Authority,
                attachments,
                #[cfg(feature = "testing")]
                list_waits: Arc::default(),
                lane: None,
                actor_id: ActorId::new(format!("local:{}", peer.uid))
                    .unwrap_or_else(|_| ActorId::new("local").expect("a valid principal")),
            },
            origin: None,
            peer_limits: kr_protocol::hello::ReceiveLimits::default(),
            stream_id: StreamId::new(OUTPUT_STREAM).expect("a valid stream name"),
            generation_nonce: None,
            generation_order: 0,
            withdrawn: Arc::new(Withdrawal::default()),
            subscribed: None,
            close_gate: None,
            answering_held: false,
            pending_launch: None,
            pending_page: None,
            pending_facts: None,
            page_task: None,
            page_cancel: None,
            pending_upstream: None,
            pending_paste: None,
            pending_preparation: None,
            pending_delivery: None,
            pending_challenge: None,
            pending_lane: None,
            admissions_parts: Vec::new(),
            pending_report: Vec::new(),
            pending_statement: None,
            restoration: None,
            semantic_snapshots: SemanticSnapshots::default(),
            delivery: None,
            peer_pid: peer.pid,
            peer_process: peer
                .pid
                .and_then(|pid| kr_ipc::identity::process_start_identity(pid).ok()),
            peer_watch: None,
            ended: false,
            binding: None,
            item_in_reply: std::sync::atomic::AtomicBool::new(false),
            next_request: 0,
        }
    }

    /// Whether the operating system says the peer of this connection has gone: it has closed, or
    /// ended what it sends and left nothing unread, or on Unix has hung up beside bytes it left.
    ///
    /// Nothing is read and nothing waits. A connection with no watch has no peer to ask, and its
    /// peer is taken as there.
    fn peer_has_gone(&self) -> bool {
        self.peer_watch.as_ref().is_some_and(|writer| {
            writer
                .lock()
                .expect("the connection writer is not poisoned")
                .has_gone()
        })
    }

    /// Returns whether this connection is owed a keepalive: it has negotiated and a process
    /// bridge's helper made it, and the bridge's invoker is the one reader of such a stream that
    /// waits on silence.
    fn owes_keepalive(&self) -> bool {
        self.facts.negotiated && self.origin.is_some()
    }

    fn next_request_id(&mut self) -> RequestId {
        self.next_request += 1;
        RequestId::new(self.next_request)
    }
}

/// How many semantic snapshots one connection reads at once.
///
/// A reader follows its continuations one after another, so it holds one reading for each
/// instance it reads, and the control daemon's connection carries every paired device's reads.
/// Past this many a connection is holding snapshots nobody came back for.
const MAX_SNAPSHOTS_READ: usize = 32;

/// The semantic snapshots one connection is part-way through reading.
///
/// Section 8 bounds a semantic snapshot at 16 MiB across its parts, and a reader asks for each
/// part with no more than the node it starts at, so what the earlier parts carried is kept here
/// until the snapshot ends. A request that asks from exactly where this connection's last part for
/// that reader and instance ended continues that snapshot and is paid for out of what it has left;
/// any other request begins a snapshot. The control daemon's connection carries many readers'
/// reads, so each reader is kept apart.
///
/// What this holds is bounded: one reading for each reader and instance, let go when its
/// snapshot ends, when the connection goes or loses its authority, and, past
/// [`MAX_SNAPSHOTS_READ`], the reading continued longest ago, whose next request then begins a
/// snapshot of its own.
#[derive(Debug, Default)]
struct SemanticSnapshots {
    privacy: Option<crate::broker::observation::PrivacyMark>,
    reading: std::collections::BTreeMap<SnapshotReading, Reading>,
    // One connection prepares one reply at a time. Keep only the proposed
    // cursor and totals until the transport accepts the complete frame.
    pending: Option<SnapshotAdvance>,
    /// The order readings were last continued in.
    continued: u64,
}

#[derive(Debug)]
struct SnapshotAdvance {
    reading: SnapshotReading,
    next: Option<(u64, crate::broker::SnapshotCarried)>,
}

impl SemanticSnapshots {
    // A node from a previous privacy epoch cannot continue a new snapshot.
    fn at_mark(&mut self, mark: crate::broker::observation::PrivacyMark) {
        if self.privacy != Some(mark) {
            self.reading.clear();
            self.pending = None;
            self.privacy = Some(mark);
        }
    }

    /// Returns what the snapshot a request from `from_node` continues has carried, or nothing
    /// when the request begins a snapshot.
    fn carried_before(
        &self,
        reading: &SnapshotReading,
        from_node: Option<u64>,
    ) -> crate::broker::SnapshotCarried {
        match (from_node, self.reading.get(reading)) {
            (Some(node), Some(held)) if node == held.next_node => held.carried,
            _ => crate::broker::SnapshotCarried::NOTHING,
        }
    }

    fn prepare_part(&mut self, reading: SnapshotReading, part: &crate::broker::SnapshotPart) {
        let next = part
            .result
            .continuation
            .as_ref()
            .map(|cursor| cursor.from_node.get())
            .zip(part.carried);
        self.pending = Some(SnapshotAdvance { reading, next });
    }

    // A refusal delivers no entries. The same node still continues the
    // previous part, and no other reader should lose its place.
    fn finish_part(&mut self, delivered: bool) {
        let Some(SnapshotAdvance { reading, next }) = self.pending.take() else {
            return;
        };
        if !delivered {
            return;
        }
        match next {
            Some((next_node, carried)) => {
                if !self.reading.contains_key(&reading)
                    && self.reading.len() >= MAX_SNAPSHOTS_READ
                    && let Some(longest_ago) = self
                        .reading
                        .iter()
                        .min_by_key(|(_, held)| held.continued)
                        .map(|(held, _)| held.clone())
                {
                    self.reading.remove(&longest_ago);
                }
                self.continued = self.continued.saturating_add(1);
                self.reading.insert(
                    reading,
                    Reading {
                        next_node,
                        carried,
                        continued: self.continued,
                    },
                );
            }
            None => {
                self.reading.remove(&reading);
            }
        }
    }
}

/// Whose snapshot of which instance one read belongs to.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct SnapshotReading {
    reader: SnapshotReader,
    application_instance_id: kr_protocol::ids::ApplicationInstanceId,
}

/// Who reads a snapshot: the principal, and the grant and device it reads under.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct SnapshotReader {
    actor_id: ActorId,
    grant_id: Option<kr_protocol::ids::GrantId>,
    device_id: Option<kr_protocol::ids::DeviceId>,
}

impl SnapshotReader {
    fn of(caller: &Caller) -> Self {
        Self {
            actor_id: caller.actor_id.clone(),
            grant_id: caller.grant_id.as_ref().copied(),
            device_id: caller.device(),
        }
    }
}

/// Where a snapshot's next part starts, what its parts have carried, and when it was last
/// continued.
#[derive(Clone, Copy, Debug)]
struct Reading {
    next_node: u64,
    carried: crate::broker::SnapshotCarried,
    continued: u64,
}

/// The task delivering a connection's subscription, and how it is told a newer one replaced it.
#[derive(Debug)]
struct Delivery {
    task: tokio::task::JoinHandle<()>,
    /// Dropped when a newer subscription replaces this one.
    replacement: tokio::sync::oneshot::Sender<()>,
    /// The permit a test held back from the task, sent once the task has been told it was
    /// replaced. Compiled away in every shipped build.
    #[cfg(feature = "testing")]
    held_start: Option<tokio::sync::oneshot::Sender<()>>,
}

impl Delivery {
    /// Tells the task that a newer subscription has replaced it, and hands it over to be waited
    /// for.
    ///
    /// The word goes out under the connection's writer, which is where the task decides whether to
    /// begin its next frame: it either sees the replacement and begins nothing more, or had already
    /// begun and finishes that frame. A closure notice it has written is still followed by the
    /// keepalive that completes it, and the side effects still queued on its stream follow it, each
    /// written whole or recorded as a host event when the client was never sent the beginning of its
    /// stream (see `settle_effects`).
    fn replace(self, writer: &Mutex<kr_ipc::framed::FrameWriter>) -> Predecessor {
        {
            let _boundary = writer
                .lock()
                .expect("the connection writer is not poisoned");
            drop(self.replacement);
        }
        #[cfg(feature = "testing")]
        if let Some(start) = self.held_start {
            let _ = start.send(());
        }
        Predecessor(self.task)
    }

    /// Stops the task where it stands, and the delivery it replaced if that one is still going.
    fn abort(&self) {
        self.task.abort();
    }
}

/// A delivery that a newer subscription replaced, finishing the frame it had begun.
///
/// The delivery that replaced it waits for it before writing anything, and owns it while it waits:
/// stopping the waiter stops this one too, so a connection that ends, or whose authority is
/// withdrawn, leaves no task behind that is still writing to it.
#[derive(Debug)]
struct Predecessor(tokio::task::JoinHandle<()>);

impl Predecessor {
    /// Waits until the replaced delivery has stopped.
    async fn stopped(mut self) {
        let _ = (&mut self.0).await;
    }
}

impl Drop for Predecessor {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// A test's hold on the next connection that replaces a running delivery.
///
/// Returned by [`WorkerService::pause_before_replacing_delivery`], for this host's own tests.
#[cfg(feature = "testing")]
#[derive(Debug)]
pub struct ReplacementPause {
    /// Says the connection has answered the replacing request and stands before the replacement.
    pub arrived: tokio::sync::oneshot::Receiver<()>,
    /// Lets the connection go on; dropping it does too.
    pub release: tokio::sync::oneshot::Sender<()>,
    /// Says the connection has told the running delivery that it was replaced.
    pub replaced: tokio::sync::oneshot::Receiver<()>,
}

/// The connection's ends of a [`ReplacementPause`].
#[cfg(feature = "testing")]
#[derive(Debug)]
struct ArmedReplacement {
    arrived: tokio::sync::oneshot::Sender<()>,
    go: tokio::sync::oneshot::Receiver<()>,
    replaced: tokio::sync::oneshot::Sender<()>,
}

/// The authority record, held for a test until it is dropped.
///
/// Returned by [`WorkerService::hold_the_authority_for_tests`], for this host's own tests.
#[cfg(feature = "testing")]
pub struct AuthorityHeld<'a> {
    _record: std::sync::MutexGuard<'a, Authority>,
}

/// A test's hold on the next controller presentation.
///
/// Returned by [`WorkerService::pause_before_presentation`], for this host's own tests.
#[cfg(feature = "testing")]
#[derive(Debug)]
pub struct PresentationPause {
    /// Says a presentation has answered its challenge and stands before the dispatch boundary.
    pub arrived: std::sync::mpsc::Receiver<()>,
    /// Lets the presentation go on; dropping it does too.
    pub release: std::sync::mpsc::SyncSender<()>,
    /// Says the presentation has been decided: accepted, and whatever it fenced withdrawn, or
    /// refused.
    pub decided: std::sync::mpsc::Receiver<()>,
}

/// The presentation's ends of a [`PresentationPause`].
#[cfg(feature = "testing")]
#[derive(Debug)]
struct ArmedPresentation {
    arrived: std::sync::mpsc::SyncSender<()>,
    go: std::sync::mpsc::Receiver<()>,
    decided: std::sync::mpsc::SyncSender<()>,
}

/// Says a paused presentation was decided, when dropped.
#[cfg(feature = "testing")]
struct PresentationDecided(Option<std::sync::mpsc::SyncSender<()>>);

#[cfg(feature = "testing")]
impl Drop for PresentationDecided {
    fn drop(&mut self) {
        if let Some(decided) = self.0.take() {
            let _ = decided.send(());
        }
    }
}

/// One question subscription a long poll holds, counted in [`WorkerService::subscriptions_held`]
/// for as long as it lasts, for this host's own tests.
#[cfg(feature = "testing")]
struct SubscriptionHeld<'a>(&'a std::sync::atomic::AtomicUsize);

#[cfg(feature = "testing")]
impl<'a> SubscriptionHeld<'a> {
    fn count(held: &'a std::sync::atomic::AtomicUsize) -> Self {
        held.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Self(held)
    }
}

#[cfg(feature = "testing")]
impl Drop for SubscriptionHeld<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// One thread of a receipt read, counted in [`WorkerService::receipt_threads_alive`] for as long as
/// it stands, for this host's own tests.
#[cfg(feature = "testing")]
struct ReceiptThread(Arc<std::sync::atomic::AtomicUsize>);

#[cfg(feature = "testing")]
impl ReceiptThread {
    fn count(alive: &Arc<std::sync::atomic::AtomicUsize>) -> Self {
        alive.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Self(Arc::clone(alive))
    }
}

#[cfg(feature = "testing")]
impl Drop for ReceiptThread {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// The places where a receipt read's thread can be made to stand, for this host's own tests.
#[cfg(feature = "testing")]
#[derive(Debug, Default)]
struct ReceiptPauses {
    before_the_take: crate::testing::Stall,
    before_the_send: crate::testing::Stall,
}

/// One connection's registration in the worker's authority store.
///
/// It is what a withdrawal acts on, and it holds everything a withdrawal has to end without asking
/// the connection's own loop to do it: the latch that loop and its writes watch, the delivery task
/// it started, and the attachments it owns.
#[derive(Clone, Debug)]
struct Registration {
    withdrawn: Arc<Withdrawal>,
    delivery: Arc<Mutex<Option<tokio::task::AbortHandle>>>,
    /// The attachments this connection owns, shared so a withdrawal can take them back itself.
    attachments: Arc<Mutex<Vec<AttachmentId>>>,
    /// How many times a check of the list found it held, shared with the connection's facts.
    #[cfg(feature = "testing")]
    list_waits: Arc<std::sync::atomic::AtomicUsize>,
    /// The connection's writer, so a withdrawal is decided on the same lock the writes are.
    writer: Arc<Mutex<kr_ipc::framed::FrameWriter>>,
    /// Whose turn it is to write, and where a write waits when the peer has stopped reading.
    writable: Writing,
}

impl Registration {
    /// Whether this is a local connection that holds something a restriction of the local owner's
    /// access has to take back: an attachment, or a delivery.
    ///
    /// The lists and the slot are shared with the connection's own, so this reads what the
    /// connection holds now. `after_an_empty_list` runs between the look at the attachments, which
    /// holds nothing when it runs, and the look at the delivery slot.
    fn local_and_holding(&self, after_an_empty_list: impl FnOnce()) -> bool {
        if !self
            .writable
            .local
            .as_ref()
            .is_some_and(|local| local.is_local())
        {
            return false;
        }
        let attached = !self
            .attachments
            .lock()
            .expect("the attachment list is not poisoned")
            .is_empty();
        if attached {
            return true;
        }
        after_an_empty_list();
        self.delivery
            .lock()
            .expect("the delivery slot is not poisoned")
            .is_some()
    }
}

/// A registration's withdrawal, as something every part of a connection can watch at once.
///
/// A stored notification permit is answered by exactly one waiter, and a connection has more than
/// one place that has to react: the loop waiting for the next frame, and a write that is waiting
/// for a peer which has stopped reading. This is a latch instead. It is set once, it is never
/// cleared, and every waiter, present and future, observes it.
#[derive(Debug, Default)]
pub(crate) struct Withdrawal {
    withdrawn: std::sync::atomic::AtomicBool,
    notify: tokio::sync::Notify,
}

impl Withdrawal {
    /// Sets the latch and wakes everything waiting on it.
    fn set(&self) {
        self.withdrawn
            .store(true, std::sync::atomic::Ordering::Release);
        self.notify.notify_waiters();
    }

    /// Returns whether the registration has been withdrawn.
    fn is_set(&self) -> bool {
        self.withdrawn.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Waits until the registration is withdrawn, returning at once if it already has been.
    async fn wait(&self) {
        if self.is_set() {
            return;
        }
        let notified = self.notify.notified();
        tokio::pin!(notified);
        // Registered before the second look, so a withdrawal between the two is not missed.
        notified.as_mut().enable();
        if self.is_set() {
            return;
        }
        notified.await;
    }
}

/// The largest payload one output notification carries.
///
/// A control frame is bounded at 1 MiB including its metadata, so a payload stays well inside that
/// rather than filling it exactly. A rendering of a large screen is bigger than one frame, and a
/// restoration that was written as one frame would simply fail to be written at all.
pub const MAX_OUTPUT_EVENT_BYTES: usize = 256 * 1024;

/// Writes one frame, and stops a protected one from reaching a withdrawn connection.
///
/// Returns whether the frame reached the peer. `protected` says whether this frame was produced
/// while the connection still held its registration. Such a frame carries what that authority gave
/// it, so the withdrawal wins every race against it: a peer that has stopped reading would
/// otherwise hold it, and with it everything the connection still owns, for as long as it stayed
/// away, and a peer that starts reading again would be handed something the host no longer stands
/// behind.
///
/// An unprotected frame is one this host produced *after* the withdrawal: the refusal a fenced
/// caller is owed, or a keepalive. It is written ordinarily, so a fenced connection learns why its
/// next request failed rather than finding a socket that closed.
///
/// The authority and the writing are one step. The lock is taken, the latch is looked at, one
/// attempt is made that refuses to wait, and the lock is released; the waiting for a peer that has
/// no room happens outside it, against the latch. A withdrawal takes that same lock to set the
/// latch, so after it returns no frame of that connection's can begin, and one that had begun is
/// left half written and ends the connection rather than being finished later.
async fn write_frame(
    writable: &Writing,
    writer: &Arc<Mutex<kr_ipc::framed::FrameWriter>>,
    frame: &ControlFrame,
    withdrawn: &Withdrawal,
    protected: bool,
) -> bool {
    write_frame_unless(writable, writer, frame, withdrawn, protected, None).await
}

/// Writes one frame, as [`write_frame`], unless `abandoned` says so before its first byte is
/// written.
///
/// An answer a newer request has replaced is not written, however long it waited for its turn, and
/// nor is the next frame of a delivery a newer subscription has replaced. Once its first byte has
/// gone, it is finished rather than cut: a frame cut part way would end the connection.
async fn write_frame_unless(
    writable: &Writing,
    writer: &Arc<Mutex<kr_ipc::framed::FrameWriter>>,
    frame: &ControlFrame,
    withdrawn: &Withdrawal,
    protected: bool,
    abandoned: Option<&mut tokio::sync::oneshot::Receiver<()>>,
) -> bool {
    write_frame_held(
        writable, writer, frame, withdrawn, protected, abandoned, None,
    )
    .await
}

enum ReadGuard<'a> {
    Session(std::sync::MutexGuard<'a, Session>),
    Summary(std::sync::RwLockReadGuard<'a, Option<crate::privacy::PrivacyGeneration>>),
}

struct ReadPrivacy<'a> {
    service: &'a WorkerService,
    method: Method,
    generation: Option<crate::privacy::PrivacyGeneration>,
    observation: crate::broker::observation::PrivacyMark,
    summary: bool,
    withheld: bool,
}

impl<'a> ReadPrivacy<'a> {
    fn for_method(service: &'a WorkerService, method: Option<Method>) -> Option<Self> {
        let method = method?;
        if !matches!(
            method,
            Method::SessionRead | Method::AgentSnapshot | Method::HistoryPage | Method::ActionRead
        ) {
            return None;
        }
        let stamp = Self {
            service,
            method,
            generation: service
                .runtime
                .published()
                .privacy()
                .and_then(|generation| *generation),
            summary: false,
            observation: service.broker.observation().privacy_mark(),
            withheld: false,
        };
        #[cfg(feature = "testing")]
        service
            .read_checks
            .fetch_add(1, std::sync::atomic::Ordering::Release);
        #[cfg(feature = "testing")]
        service.read_stamp_stall.stand();
        Some(stamp)
    }

    // A held session.read contains only the published summary. Its own guard
    // excludes privacy changes without waiting for the storage call.
    fn try_guard(&self) -> Option<ReadGuard<'a>> {
        let runtime = self.service.runtime();
        let guard = if self.summary {
            runtime.published().privacy().map(ReadGuard::Summary)
        } else {
            runtime.try_session().map(ReadGuard::Session)
        };
        #[cfg(feature = "testing")]
        self.service
            .read_checks
            .fetch_add(1, std::sync::atomic::Ordering::Release);
        guard
    }

    fn current(&self, guard: &ReadGuard<'_>) -> bool {
        let generation = match guard {
            ReadGuard::Session(session) => Some(session.privacy().generation()),
            ReadGuard::Summary(generation) => **generation,
        };
        self.generation.is_some()
            && self.generation == generation
            && self.service.broker.observation().privacy_mark() == self.observation
    }

    // A privacy transition still permits lifecycle and endpoint status.
    // Plain contention must not silently strip a prepared name or command.
    fn uncertain(
        &self,
        frame: &ControlFrame,
        replacement: &mut Option<Vec<u8>>,
    ) -> Option<Vec<u8>> {
        let redacted = replacement.take()?;
        if self.method == Method::SessionRead
            && self
                .service
                .runtime
                .published()
                .privacy()
                .is_none_or(|generation| !self.current(&ReadGuard::Summary(generation)))
        {
            return Some(redacted);
        }
        let ControlFrame::Response(response) = frame else {
            return None;
        };
        let refusal = failure(
            response.request_id,
            &ProtocolError::new(
                ErrorCode::ResourceUnavailable,
                "The session is busy. Retry the read.",
            ),
        );
        kr_ipc::framed::FrameWriter::encode(StreamKind::Control, &refusal).ok()
    }

    // Prepare the replacement outside both locks. Preserve refusals and
    // session metadata. No part of an old snapshot can be continued.
    fn replacement(&mut self, frame: &ControlFrame) -> kr_ipc::Result<Option<Vec<u8>>> {
        let ControlFrame::Response(Response {
            request_id,
            outcome: Outcome::Ok(value),
        }) = frame
        else {
            return Ok(None);
        };
        let replacement = match self.method {
            Method::SessionRead => {
                let mut read: SessionReadResult =
                    value.to_typed().map_err(kr_protocol::frame::FrameError::Cbor)?;
                self.summary = read.held;
                if read.session.application.take().is_none()
                    && !read.last_command_block.is_present()
                {
                    return Ok(None);
                }
                read.last_command_block = Nullable::null();
                respond(*request_id, encode(&read))
            }
            Method::AgentSnapshot => respond(
                *request_id,
                Err(WorkerError::JournalUnavailable {
                    detail: "The worker could not verify privacy for this snapshot. Request a new snapshot."
                        .to_owned(),
                }),
            ),
            Method::HistoryPage => {
                // Extend an existing gap from its original cursor and keep its cause.
                let mut page: kr_protocol::recovery::HistoryPageResult =
                    kr_cbor::from_canonical_value(value.as_value())
                        .map_err(kr_protocol::frame::FrameError::Cbor)?;
                if page.bytes.is_empty() {
                    return Ok(None);
                }
                page.bytes = kr_protocol::scalars::Bytes::new(Vec::new());
                page.oldest_retained_cursor = page.next_cursor;
                page.gap = Nullable::some(kr_protocol::recovery::HistoryGap {
                    from_cursor: page.gap.0.map_or(page.from_cursor, |gap| gap.from_cursor),
                    to_cursor: page.next_cursor,
                    cause: page.gap.0.and_then(|gap| gap.cause),
                });
                page.from_cursor = page.next_cursor;
                respond(*request_id, encode(&page))
            }
            Method::ActionRead => {
                use crate::history_filter::retained::{member, with_member_nulled};
                if matches!(member(value, "result"), Some(kr_cbor::CanonicalValue::Null)) {
                    return Ok(None);
                }
                respond(*request_id, Ok(with_member_nulled(value, "result")))
            }
            _ => unreachable!("only local reads of retained content have a privacy mark"),
        };
        kr_ipc::framed::FrameWriter::encode(StreamKind::Control, &replacement).map(Some)
    }
}

/// [`write_frame_unless`], holding a local connection's frames to the local owner's lease.
///
/// The lease is asked under the writer at every attempt to write, a resumed one after the peer
/// had no room included, so a frame that waited for room is not written under a lease that ended
/// meanwhile. A response to a held request that has not begun is replaced by its refusal; a frame
/// of a stream is not written, and the connection is withdrawn; a frame already partly written
/// cannot be replaced, so the connection ends with it.
async fn write_frame_held(
    writable: &Writing,
    writer: &Arc<Mutex<kr_ipc::framed::FrameWriter>>,
    frame: &ControlFrame,
    withdrawn: &Withdrawal,
    protected: bool,
    mut abandoned: Option<&mut tokio::sync::oneshot::Receiver<()>>,
    mut privacy: Option<&mut ReadPrivacy<'_>>,
) -> bool {
    let started = std::time::Instant::now();
    let mut withheld = match privacy
        .as_mut()
        .map(|read| read.replacement(frame))
        .transpose()
    {
        Ok(replacement) => replacement.flatten(),
        Err(_) => return false,
    };
    let Ok(mut bytes) = kr_ipc::framed::FrameWriter::encode(StreamKind::Control, frame) else {
        return false;
    };
    // An in-progress privacy commit can still fail. Without an initial
    // generation we cannot distinguish that case from a real change.
    if withheld.is_some()
        && let Some(read) = privacy.as_mut()
        && read.generation.is_none()
    {
        let Some(safe) = read.uncertain(frame, &mut withheld) else {
            return false;
        };
        bytes = safe;
        read.withheld = true;
    }
    // Cleared when the frame has been replaced by a refusal, which is then written whatever the
    // lease says by then.
    let mut hold = writable.local.as_ref().filter(|local| local.is_local());
    // One frame at a time on this connection. A frame the peer had no room for is retained by the
    // writer until it is finished, so a second writer starting one in between would interleave two
    // frames on a stream that carries them whole. This is where a writer waits for its turn, and a
    // withdrawal ends that wait rather than joining it, as does abandoning the frame.
    let abandon = async {
        match abandoned.as_deref_mut() {
            Some(abandoned) => {
                let _ = abandoned.await;
            }
            None => std::future::pending::<()>().await,
        }
    };
    let _turn = if protected {
        tokio::select! {
            biased;
            () = withdrawn.wait() => return false,
            () = abandon => return false,
            turn = writable.turn.lock() => turn,
        }
    } else {
        tokio::select! {
            biased;
            () = abandon => return false,
            turn = writable.turn.lock() => turn,
        }
    };
    // Whether the frame is in the writer's hands, and whether any of it has reached the peer. The
    // two differ when the socket took none of it: such a frame is still this writer's to take
    // back, and a frame that has been abandoned is taken back then rather than sent later.
    let mut offered = false;
    let mut begun = false;
    let mut busy_since = None;
    loop {
        let attempt = 'attempt: {
            let mut sender = writer
                .lock()
                .expect("the connection writer is not poisoned");
            if protected && withdrawn.is_set() {
                // A frame that was offered and has not begun is taken back, so the connection is
                // not left part way through a frame for the refusal its caller is owed.
                if offered && !begun {
                    sender.withdraw_unstarted();
                }
                return false;
            }
            // Asked under the writer, which is also where a replacement is signalled, so the
            // answer holds until the attempt below has written or not.
            if !begun && abandoned.as_deref_mut().is_some_and(replaced) {
                if offered {
                    sender.withdraw_unstarted();
                }
                return false;
            }
            if let Some(local) = hold {
                match local.verdict(frame) {
                    crate::local_gate::Verdict::Write => {}
                    crate::local_gate::Verdict::Replace(refusal) if !begun => {
                        if offered {
                            sender.withdraw_unstarted();
                            offered = false;
                        }
                        let Ok(replacement) = kr_ipc::framed::FrameWriter::encode(
                            StreamKind::Control,
                            refusal.as_ref(),
                        ) else {
                            return false;
                        };
                        bytes = replacement;
                        withheld = None;
                        if let Some(read) = privacy.as_mut() {
                            read.withheld = true;
                        }
                        hold = None;
                    }
                    crate::local_gate::Verdict::Replace(_) | crate::local_gate::Verdict::Stop => {
                        if offered && !begun {
                            sender.withdraw_unstarted();
                        }
                        local.withdraw_soon();
                        return false;
                    }
                }
            }
            // The first lease lookup may have exhausted the budget, including
            // when it replaced this read with a refusal and cleared the hold.
            if privacy.is_some() && started.elapsed() >= crate::runtime::ACCEPTANCE_WRITE_TIMEOUT {
                if offered && !begun {
                    sender.withdraw_unstarted();
                }
                return false;
            }
            // A frame an earlier writer offered and none of whose bytes went (its write was given
            // up while it waited for room) is nobody's to finish: this writer holds the turn, so it
            // takes the frame back and goes on.
            if !offered && sender.is_mid_frame() && !sender.has_sent_any() {
                sender.withdraw_unstarted();
            }
            // A frame that was cut in half left its beginning with the peer. Writing anything else
            // now would push the rest of it out first, so this connection is finished instead:
            // what the host stopped sending stays stopped.
            if !offered && sender.is_mid_frame() {
                return false;
            }
            let mut guard = if let Some(read) = privacy.as_mut()
                && withheld.is_some()
            {
                match read.try_guard() {
                    Some(guard) if read.current(&guard) => Some(guard),
                    guard => {
                        if guard.is_none()
                            && (begun
                                || busy_since
                                    .get_or_insert_with(std::time::Instant::now)
                                    .elapsed()
                                    < crate::published::TAKE_BOUND)
                        {
                            break 'attempt None;
                        }
                        if begun {
                            return false;
                        }
                        if offered {
                            sender.withdraw_unstarted();
                            offered = false;
                        }
                        if guard.is_none() {
                            let Some(safe) = read.uncertain(frame, &mut withheld) else {
                                return false;
                            };
                            bytes = safe;
                        } else {
                            bytes = withheld.take().expect("prepared replacement");
                        }
                        read.withheld = true;
                        None
                    }
                }
            } else {
                None
            };
            // A local connection's frame is offered a piece at a time, and the lease is asked
            // again before each transport write: one attempt can take several, and the lease can
            // end between them. The refusal that stops an attempt is acted on at the top of the
            // loop, where the frame is replaced, taken back, or ends the connection.
            let attempt = match hold {
                Some(local) => {
                    // The clock floor lookup can wait on storage. Release the
                    // previous piece's guard first, then verify privacy again
                    // and hold the guard through the actual transport write.
                    let permitted = || {
                        drop(guard.take());
                        if !matches!(local.verdict(frame), crate::local_gate::Verdict::Write) {
                            return false;
                        }
                        let Some(read) = privacy.as_deref() else {
                            return true;
                        };
                        if started.elapsed() >= crate::runtime::ACCEPTANCE_WRITE_TIMEOUT {
                            return false;
                        }
                        if withheld.is_none() {
                            return true;
                        }
                        guard = read.try_guard();
                        guard.as_ref().is_some_and(|held| read.current(held))
                    };
                    if offered {
                        sender.resume_frame_checked(permitted)
                    } else {
                        sender.begin_frame_checked(&bytes, permitted)
                    }
                }
                None => if offered {
                    sender.resume_frame()
                } else {
                    sender.begin_frame(&bytes)
                }
                .map(|wrote| match wrote {
                    kr_ipc::framed::Wrote::Complete => kr_ipc::framed::CheckedWrite::Complete,
                    kr_ipc::framed::Wrote::Blocked => kr_ipc::framed::CheckedWrite::Blocked,
                }),
            };
            offered = true;
            begun = sender.has_sent_any();
            Some(attempt)
        };
        // Retain the frame turn, but neither lock, while the session is busy.
        // A partial frame still has the original outer write deadline.
        let Some(attempt) = attempt else {
            tokio::time::sleep(crate::published::TAKE_STEP).await;
            continue;
        };
        match attempt {
            Ok(kr_ipc::framed::CheckedWrite::Complete) => return true,
            Ok(kr_ipc::framed::CheckedWrite::Blocked) => busy_since = None,
            // Reconsider the lease and privacy at the top. A synchronous
            // floor lookup can outlast the outer timer without yielding.
            Ok(kr_ipc::framed::CheckedWrite::Refused) => {
                if privacy.is_some()
                    && started.elapsed() >= crate::runtime::ACCEPTANCE_WRITE_TIMEOUT
                {
                    return false;
                }
                continue;
            }
            Err(_) => return false,
        }
        // The peer has no room. Waiting for it happens here, where the boundary is not held and a
        // withdrawal can both take that boundary and end this wait. While none of the frame has
        // gone, abandoning it ends the wait too, and the next look under the writer takes it back:
        // a frame that is not going to be sent does not hold the connection's turn until the peer
        // reads again.
        let abandon = async {
            match abandoned.as_deref_mut() {
                Some(abandoned) if !begun => {
                    let _ = abandoned.await;
                }
                _ => std::future::pending::<()>().await,
            }
        };
        if protected {
            tokio::select! {
                biased;
                // The next look under the writer decides: it takes back a frame none of which
                // went, so the refusal the fenced caller is owed can be written, and ends the
                // connection over a frame the peer has part of.
                () = withdrawn.wait() => {}
                () = abandon => {}
                ready = writable.readiness.ready() => {
                    if ready.is_err() {
                        return false;
                    }
                }
            }
        } else {
            tokio::select! {
                biased;
                () = abandon => {}
                ready = writable.readiness.ready() => {
                    if ready.is_err() {
                        return false;
                    }
                }
            }
        }
    }
}

/// Writes one frame before `deadline`, as [`write_frame`] writes a protected one.
///
/// Returns whether the whole frame reached the peer in time. A frame none of whose bytes went is
/// taken back when the deadline passes, so the stream stays clean for the next frame; one the peer
/// has part of is left as it is, and the caller ends the connection.
async fn write_within(
    writable: &Writing,
    writer: &Arc<Mutex<kr_ipc::framed::FrameWriter>>,
    frame: &ControlFrame,
    withdrawn: &Withdrawal,
    deadline: tokio::time::Instant,
) -> bool {
    let Ok(bytes) = kr_ipc::framed::FrameWriter::encode(StreamKind::Control, frame) else {
        return false;
    };
    let _turn = tokio::select! {
        biased;
        () = withdrawn.wait() => return false,
        () = tokio::time::sleep_until(deadline) => return false,
        turn = writable.turn.lock() => turn,
    };
    let mut offered = false;
    loop {
        let attempt = {
            let mut sender = writer
                .lock()
                .expect("the connection writer is not poisoned");
            if withdrawn.is_set() || tokio::time::Instant::now() >= deadline {
                if offered {
                    sender.withdraw_unstarted();
                }
                return false;
            }
            if !offered && sender.is_mid_frame() {
                return false;
            }
            let attempt = if offered {
                sender.resume_frame()
            } else {
                sender.begin_frame(&bytes)
            };
            offered = true;
            attempt
        };
        match attempt {
            Ok(kr_ipc::framed::Wrote::Complete) => return true,
            Ok(kr_ipc::framed::Wrote::Blocked) => {}
            Err(_) => return false,
        }
        // Whichever ends the wait, the next look above decides: the deadline and the withdrawal
        // both stop the frame there, taking it back when none of it went.
        tokio::select! {
            biased;
            () = withdrawn.wait() => {}
            () = tokio::time::sleep_until(deadline) => {}
            ready = writable.readiness.ready() => {
                if ready.is_err() {
                    return false;
                }
            }
        }
    }
}

/// Reads the frames a client had already sent, and no more, into `backlog`.
///
/// `queued` is how many bytes were waiting when the operating system was asked, so this never
/// waits for the client to send anything: a frame those bytes only begin is left for the reader to
/// finish. A frame that cannot be read, and the end of the stream, are put in the backlog as a
/// `None`, which ends the connection once the frames before it have been acted on.
async fn read_ahead(
    reader: &mut FrameReader,
    mut queued: usize,
    backlog: &mut std::collections::VecDeque<Option<ControlFrame>>,
) {
    loop {
        match reader
            .read_message_within::<ControlFrame>(&mut queued)
            .await
        {
            Ok(Some(message)) => backlog.push_back(Some(message)),
            Ok(None) => return,
            Err(_) => {
                backlog.push_back(None);
                return;
            }
        }
    }
}

/// Whether a newer request or subscription has replaced the one this belongs to.
///
/// The replacement sends, or drops the sender; either one is a replacement.
fn replaced(cancelled: &mut tokio::sync::oneshot::Receiver<()>) -> bool {
    !matches!(
        cancelled.try_recv(),
        Err(tokio::sync::oneshot::error::TryRecvError::Empty)
    )
}

/// Returns the request identifier a frame carries, or nought for a frame that carries none.
fn request_id_of(frame: &ControlFrame) -> RequestId {
    match frame {
        ControlFrame::Request(request) => request.request_id,
        ControlFrame::Mutation(mutation) => mutation.request_id,
        ControlFrame::Forwarded(forwarded) => forwarded.mutation.request_id,
        ControlFrame::ForwardedRead(forwarded) => forwarded.request.request_id,
        ControlFrame::AttentionSources(request) => request.request_id,
        ControlFrame::AttentionText(request) => request.request_id,
        ControlFrame::DescriptionFacts(request) => request.request_id,
        ControlFrame::DesktopChecks(request) => request.request_id,
        ControlFrame::OfferSource(request) => request.request_id,
        ControlFrame::OfferConfirm(request) => request.request_id,
        ControlFrame::OfferClose(request) => request.request_id,
        _ => RequestId::new(0),
    }
}

/// What a connection needs to write a frame without holding the boundary while it waits.
///
/// Two things, and they are different: whose turn it is to put a frame on this stream, and whether
/// the peer has room for more of it. The turn is held for a whole frame, because a stream carries
/// frames whole; the readiness is waited on inside that turn, and neither is the boundary that
/// decides whether the frame may be sent at all.
#[derive(Clone, Debug)]
struct Writing {
    turn: Arc<tokio::sync::Mutex<()>>,
    readiness: kr_ipc::framed::Writable,
    /// What holds this connection's frames to the local owner's lease, when it is a local
    /// connection. Read under the writer at every attempt to write.
    local: Option<Arc<crate::local_gate::LocalWrites>>,
}

/// Where one delivery writes its frames, and what stops it.
///
/// Every frame of a delivery goes through here. [`Outlet::write`] passes both checks: the
/// withdrawal, which stops a delivery wherever it stands, and the replacement, which stops it
/// between two frames. [`Outlet::write_even_if_replaced`] passes the withdrawal only, and carries
/// the keepalive that completes a closure notice and every frame of a side effect, which a
/// replacement must not cut.
#[derive(Debug)]
struct Outlet {
    writable: Writing,
    writer: Arc<Mutex<kr_ipc::framed::FrameWriter>>,
    withdrawn: Arc<Withdrawal>,
    /// Closed when a newer subscription replaces this delivery.
    replaced: tokio::sync::oneshot::Receiver<()>,
}

impl Outlet {
    /// Writes one frame of this delivery, unless the delivery has been withdrawn, or has been
    /// replaced before the frame began.
    async fn write(&mut self, frame: &ControlFrame) -> bool {
        write_frame_unless(
            &self.writable,
            &self.writer,
            frame,
            &self.withdrawn,
            true,
            Some(&mut self.replaced),
        )
        .await
    }

    /// Writes one frame that belongs with the frame this delivery wrote last, whether or not the
    /// delivery has been replaced since: the keepalive that completes a closure notice, and every
    /// frame of a side effect. A withdrawal still stops it.
    async fn write_even_if_replaced(&self, frame: &ControlFrame) -> bool {
        write_frame(&self.writable, &self.writer, frame, &self.withdrawn, true).await
    }
}

/// Writes a span of the output stream, in frames the control stream can carry.
///
/// Each frame carries the cursor its own bytes start at, because they are consecutive positions in
/// one stream. A span that a newer subscription replaces part way finishes the frame it has begun
/// and stops before the next; a withdrawal can stop the frame it has begun as well.
async fn send_stream(
    outlet: &mut Outlet,
    stream_id: &StreamId,
    sequence: &mut u64,
    cursor: u64,
    bytes: &[u8],
) -> bool {
    let mut at = cursor;
    for chunk in bytes.chunks(MAX_OUTPUT_EVENT_BYTES) {
        let event = OutputEvent {
            cursor: U64::new(at),
            bytes: kr_protocol::scalars::Bytes::new(chunk.to_vec()),
        };
        let Some(notification) = notification(
            stream_id,
            *sequence,
            &worker_surface::SESSION_OUTPUT,
            &event,
        ) else {
            return false;
        };
        *sequence += 1;
        // Every frame goes through the same boundary, so a span that takes several of them stops
        // at the first one after the withdrawal rather than finishing the span it had begun.
        // Stopping the task is not enough on its own: a task whose chunks are all ready writes
        // them without ever yielding to the abort.
        if !outlet.write(&notification).await {
            return false;
        }
        at += chunk.len() as u64;
    }
    true
}

/// Writes one side effect, in frames the control stream can carry.
///
/// An effect is one operating-system command or one bell, and a terminal that is sent part of a
/// command is left inside it: the next thing it is sent is read as the rest of the string. So every
/// frame of an effect is written even when a newer subscription has replaced this delivery since
/// the effect began, and only a withdrawal stops it. Every frame carries the cursor the sequence
/// that caused the effect began at, because the frames are parts of one effect and not consecutive
/// positions in a stream.
async fn send_effect(
    outlet: &mut Outlet,
    stream_id: &StreamId,
    sequence: &mut u64,
    cursor: u64,
    bytes: &[u8],
) -> bool {
    for chunk in bytes.chunks(MAX_OUTPUT_EVENT_BYTES) {
        let event = OutputEvent {
            cursor: U64::new(cursor),
            bytes: kr_protocol::scalars::Bytes::new(chunk.to_vec()),
        };
        let Some(notification) = notification(
            stream_id,
            *sequence,
            &worker_surface::SESSION_OUTPUT,
            &event,
        ) else {
            return false;
        };
        *sequence += 1;
        if !outlet.write_even_if_replaced(&notification).await {
            return false;
        }
    }
    true
}

/// Writes what a subscription opens with: the gap notice, when it has one, and then the screen it
/// joins on.
///
/// Returns whether the client has now been sent the beginning of its stream, or `None` when a
/// write stopped. Only the screen is that beginning: the gap notice is not, and a projected join,
/// whose screen is the events that follow it, has been sent none of it yet.
async fn open_delivery(
    outlet: &mut Outlet,
    stream_id: &StreamId,
    sequence: &mut u64,
    joined: JoinedScreen,
) -> Option<bool> {
    if let Some(gap) = joined.gap.as_ref()
        && let Some(notification) =
            notification(stream_id, *sequence, &worker_surface::SESSION_GAP, gap)
    {
        *sequence += 1;
        if !outlet.write(&notification).await {
            return None;
        }
    }
    if !send_screen(outlet, stream_id, sequence, joined.cursor, &joined.bytes).await {
        return None;
    }
    Some(!joined.bytes.is_empty())
}

/// Writes one side effect the stream owed, and keeps it in `failed` when its write stopped.
///
/// The effect whose write stopped is owed like the ones queued behind it: whether a frame of it
/// reached the peer or not, it is never written again, so [`settle_effects`] records it first.
async fn deliver_effect(
    outlet: &mut Outlet,
    stream_id: &StreamId,
    sequence: &mut u64,
    owed: crate::output::OwedEffect,
    failed: &mut Option<Arc<kr_term::sideeffect::SideEffect>>,
) -> bool {
    let sent = send_effect(outlet, stream_id, sequence, owed.effect.at, &owed.bytes).await;
    if !sent {
        *failed = Some(owed.effect);
    }
    sent
}

/// Settles every side effect a stream still owes when its delivery is ending.
///
/// A delivery ends because its stream's producer has gone, because a write to its connection failed
/// or its authority was withdrawn, or because a newer subscription replaced it. What is still on the
/// stream was owed to the terminal when it was queued, and the replacement that ends the delivery
/// draws the screen again but cannot give an effect back: a bell is on no screen. So the stream is
/// closed, which refuses anything published to it from here, and read until it is empty, which
/// includes a send that was under way when it closed. Each effect is written in the order it was
/// queued, whole, until one cannot be written; that one and everything after it are recorded as host
/// events. `failed` is the effect whose write failed in the delivery loop, and it comes first.
///
/// Nothing is written when `opened` is false, that is when the client has not been sent the
/// beginning of its stream, whether because only the gap notice reached it or because its
/// restoration stopped part way: an effect is never the first frame of a stream and must not follow
/// part of a restoration's bytes, so every effect is recorded instead. A projected join counts as
/// begun after the first frame that follows any gap notice. A delivery that is aborted where it
/// stands, because its connection has ended or its registration was withdrawn, does not run this.
async fn settle_effects(
    outlet: &mut Outlet,
    stream_id: &StreamId,
    sequence: &mut u64,
    stream: &mut crate::output::OutputStream,
    runtime: &crate::runtime::SessionRuntime,
    opened: bool,
    failed: Option<Arc<kr_term::sideeffect::SideEffect>>,
) {
    let mut abandoned = settle(outlet, stream_id, sequence, stream, opened, failed).await;
    if !abandoned.is_empty() {
        runtime.session().record_abandoned_effects(&mut abandoned);
    }
}

/// Closes a stream and writes what it owes, and returns the effects it could not write, in order.
async fn settle(
    outlet: &mut Outlet,
    stream_id: &StreamId,
    sequence: &mut u64,
    stream: &mut crate::output::OutputStream,
    opened: bool,
    failed: Option<Arc<kr_term::sideeffect::SideEffect>>,
) -> Vec<Arc<kr_term::sideeffect::SideEffect>> {
    stream.close();
    let mut writing = opened;
    let mut abandoned: Vec<Arc<kr_term::sideeffect::SideEffect>> = Vec::new();
    if let Some(failed) = failed {
        writing = false;
        abandoned.push(failed);
    }
    while let Some(delivery) = stream.recv().await {
        let OutputDelivery::Effect(owed) = delivery else {
            continue;
        };
        if writing && send_effect(outlet, stream_id, sequence, owed.effect.at, &owed.bytes).await {
            continue;
        }
        writing = false;
        abandoned.push(owed.effect);
    }
    abandoned
}

/// Writes a rendering of the canonical screen, in frames the control stream can carry.
///
/// Every frame carries the same cursor: they are parts of one screen at one moment, not
/// consecutive positions in a stream, and a client draws them in the order they arrive. A screen
/// that a newer subscription replaces part way finishes the frame it has begun and stops before the
/// next: the new subscription is drawn a screen of its own.
async fn send_screen(
    outlet: &mut Outlet,
    stream_id: &StreamId,
    sequence: &mut u64,
    cursor: u64,
    bytes: &[u8],
) -> bool {
    if bytes.is_empty() {
        return true;
    }
    for chunk in bytes.chunks(MAX_OUTPUT_EVENT_BYTES) {
        let event = OutputEvent {
            cursor: U64::new(cursor),
            bytes: kr_protocol::scalars::Bytes::new(chunk.to_vec()),
        };
        let Some(notification) = notification(
            stream_id,
            *sequence,
            &worker_surface::SESSION_OUTPUT,
            &event,
        ) else {
            return false;
        };
        *sequence += 1;
        if !outlet.write(&notification).await {
            return false;
        }
    }
    true
}

/// Returns whether a failure is the journal being unable to do its job.
///
/// Section 7's exception for an authorised stop is about storage: a full disk, a read-only tree, a
/// database that will not open. It is not about anything the journal *decided*, and a reused action
/// identifier is a decision.
/// Anchors a deadline the control daemon accepted on this worker's own clock.
///
/// The daemon measured it on the machine's own continuous clock, which this worker reads too. This
/// worker's own clock is read **first** and the machine's clock second, so a pause between the two
/// readings shortens the answer rather than lengthening it. The result is bounded by the protocol
/// maximum, so a daemon cannot hand a worker a longer life than the protocol allows, and `None`
/// Returns what a method is, for the purposes of a store that has failed.
///
/// What section 7 and section 11 keep available when the store has failed, and what they do not.
/// `session.close` is the authorised stop; `input.interrupt` is the interruption the live input
/// lease keeps, which is the one way a person has of stopping a running command on a host whose
/// journal has stopped answering. Everything else is rich work and is refused before dispatch.
/// Neither exception authorises a hidden rich retry: what they lose is the receipt, which is what
/// `durability=volatile` says for the close.
///
/// One answer serves every gate on the way in, so a method the posture admits is not then refused
/// by a read the same broken store could not answer.
const fn work_class(method: Method) -> crate::persistence::fault::WorkClass {
    match method {
        Method::SessionClose => crate::persistence::fault::WorkClass::AuthorisedStop,
        Method::InputInterrupt => crate::persistence::fault::WorkClass::NativeTerminal,
        _ => crate::persistence::fault::WorkClass::RichMutation,
    }
}

/// means the deadline has already passed.
fn vouched_deadline(
    clock: &dyn ContinuousClock,
    shared: &dyn kr_ipc::clock::SharedClock,
    accepted_deadline_boot_ms: u64,
) -> Option<ContinuousInstant> {
    let now = clock.now();
    let remaining =
        kr_ipc::clock::remaining_of(shared.boot_elapsed_ms(), accepted_deadline_boot_ms)?.min(
            std::time::Duration::from_millis(kr_protocol::limits::MAX_MUTATION_TTL.get()),
        );
    now.checked_add(remaining)
}

const fn is_storage_failure(error: &WorkerError) -> bool {
    matches!(
        error,
        WorkerError::Storage { .. } | WorkerError::JournalUnavailable { .. }
    )
}

fn parse<T: kr_protocol::wire::WireMessage>(params: &ParamsValue) -> Result<T> {
    params
        .to_typed()
        .map_err(|error| WorkerError::InvalidArgument(error.to_string()))
}

fn encode<T: serde::Serialize>(value: &T) -> Result<ParamsValue> {
    ParamsValue::from_typed(value).map_err(|error| WorkerError::InvalidArgument(error.to_string()))
}

fn respond(request_id: RequestId, outcome: Result<ParamsValue>) -> ControlFrame {
    match outcome {
        Ok(value) => ControlFrame::Response(Response {
            request_id,
            outcome: Outcome::Ok(value),
        }),
        Err(error) => failure(request_id, &error.to_protocol_error()),
    }
}

fn failure(request_id: RequestId, error: &ProtocolError) -> ControlFrame {
    ControlFrame::Response(Response {
        request_id,
        outcome: Outcome::Error(error.clone()),
    })
}

/// A page of attention source records the control daemon asked for, read and answered off the
/// connection's read loop so that holding it holds nothing up.
#[derive(Debug)]
pub struct PendingPage {
    /// The request.
    pub request: kr_protocol::attention::AttentionSourcesRequest,
    /// What the page may carry, its text included, to fit one frame to the daemon.
    pub max_bytes: usize,
}

/// A request for one session's description facts, to be answered or held on a task of its own.
#[derive(Debug)]
pub struct PendingFacts {
    /// The request.
    pub request: kr_protocol::describe::DescriptionFactsRequest,
}

/// One launch whose answer the reader has not given yet.
///
/// Everything the answer needs, carried off the connection's read loop so the wait holds nothing up.
#[derive(Debug)]
pub struct PendingLaunch {
    /// The request the answer belongs to.
    request_id: RequestId,
    /// The action its receipt belongs to.
    action_id: kr_protocol::ids::ActionId,
    /// The principal that asked.
    actor_id: ActorId,
    /// Whether the local owner's lease admitted it as a held method.
    held: bool,
    /// The transaction.
    transaction: kr_shell_integration::contract::requests::LaunchTransactionId,
    /// Where the reader's word arrives.
    receiver: tokio::sync::oneshot::Receiver<crate::fence::driver::LaunchAnswer>,
}

/// One admitted operation the upstream has not answered yet.
///
/// Everything the answer needs, carried off the connection's read loop so the wait holds nothing
/// up.
#[derive(Debug)]
pub struct PendingUpstream {
    /// The request the answer belongs to.
    request_id: RequestId,
    /// The action its receipt belongs to.
    action_id: kr_protocol::ids::ActionId,
    /// The principal that asked.
    actor_id: ActorId,
    /// Whether the local owner's lease admitted it as a held method.
    held: bool,
    /// The admitted operation and what recording it means.
    handoff: Box<UpstreamHandoff>,
}

/// An operation whose receipt says unknown and whose upstream answer may still come.
#[derive(Debug)]
struct LateOperation {
    actor_id: ActorId,
    action_id: kr_protocol::ids::ActionId,
    /// The operation's name, which the observation's subject begins with.
    name: String,
    /// The action of a package the operation carried out, where it carried one: its result names
    /// the action, as the result of an action that was answered on time does.
    action: Option<kr_protocol::broker::ActionName>,
    /// The binding revision the operation was admitted at.
    revision: kr_protocol::ids::AgentBindingRevision,
    /// The turn the operation was admitted against, which a steer or a cancellation names. The
    /// result of an operation answered on time keeps it, and so does the result of one answered
    /// late.
    turn_id: Option<kr_protocol::ids::AgentTurnId>,
    /// The identifier the operation was sent to the upstream under.
    request: kr_protocol::ids::UpstreamRequestId,
}

/// What a connection's loop waits for next.
enum Next {
    /// A frame the peer sent.
    Frame(ControlFrame),
    /// An accepted action whose effect has been prepared.
    Prepared(Box<ReadyPreparation>),
    /// A prepared action that waited while the frames its client had already sent were acted on.
    Held(Box<ReadyPreparation>),
}

/// What the first pass of an accepted action asks of a component, outside the boundary.
#[derive(Debug)]
pub enum Asked {
    /// The package's component prepares the effect of an action.
    Prepare(Box<PreparationRequest>),
    /// The component that read an approval writes the answer to it.
    Encode(Box<EncodeRequest>),
    /// The host claims the one binding of a paste of a file's path, and reads what the claim
    /// stands on.
    Paste(Box<PasteRequest>),
}

/// What asking a component came to.
#[derive(Debug)]
pub enum Made {
    /// An action's prepared effect, or why there is none.
    Prepared(Box<Preparation>),
    /// An approval's answer, or why there is none.
    Encoded(Encoded),
    /// The claim a paste is carried out under, or why there is none.
    Pasted(Box<Result<PasteClaimed>>),
}

/// An accepted action and what asking a component for it came to.
#[derive(Debug)]
pub struct ReadyPreparation {
    pending: PendingPreparation,
    preparation: Made,
}

/// One accepted action whose effect is being prepared outside the boundary.
///
/// Everything the second pass needs, carried off the connection's read loop so the preparation
/// holds nothing up.
#[derive(Debug)]
pub struct PendingPreparation {
    /// What the component is asked.
    request: Asked,
    /// The request as it arrived, for the request identifier and the action.
    mutation: MutationRequest,
    /// Who asked, with the rights the control daemon decided the request under.
    caller: Caller,
    /// The deadline the first pass accepted, which the second pass keeps.
    deadline: ContinuousInstant,
    /// Whether the answer goes to a proxy rather than to the actor whose action it is.
    forwarded: bool,
    /// The journal's sequence of the acceptance that this action was admitted under. A rejection
    /// owed for the action names it, so that it can only reject the receipt that acceptance made.
    accepted_at: u64,
}

/// What an attachment's offer came to, from what its action came to.
///
/// An action the upstream answered is an offer the agent's side acknowledged, with the request the
/// answer names as the evidence. An action the upstream proved it refused is an offer that failed.
/// Every other end, a frame that went in part, a reply that never came, a connection that ended, is
/// an offer whose outcome nobody can establish.
fn reported_outcome(
    outcome: std::result::Result<&ParamsValue, &WorkerError>,
) -> kr_protocol::insertion::ReportedOutcome {
    use kr_protocol::insertion::ReportedOutcome;
    match outcome {
        Ok(value) => {
            let settled = value
                .to_typed::<kr_protocol::agent::PluginActionInvokeResult>()
                .ok()
                .and_then(|result| result.mutation.0);
            match settled {
                Some(mutation) => ReportedOutcome::AcceptedByAgent {
                    provenance: mutation.provenance,
                    // What the upstream named in its answer, and no more than it named.
                    evidence: match (
                        mutation.upstream_request_id.as_ref(),
                        mutation.turn_id.as_ref(),
                    ) {
                        (Some(request), Some(turn)) => {
                            format!("upstream request {request}, turn {turn}")
                        }
                        (Some(request), None) => format!("upstream request {request}"),
                        (None, Some(turn)) => format!("upstream turn {turn}"),
                        (None, None) => "the upstream acknowledged the request".to_owned(),
                    },
                },
                None => ReportedOutcome::Unknown {
                    detail: "the upstream's answer could not be read".to_owned(),
                },
            }
        }
        Err(error @ WorkerError::Broker(refusal)) if refusal.proven_unsent() => {
            ReportedOutcome::Failed {
                detail: error.to_string(),
            }
        }
        Err(error) => ReportedOutcome::Unknown {
            detail: error.to_string(),
        },
    }
}

/// How long an admitted operation has to reach its upstream.
///
/// Section 11 makes a framing connection that cannot safely continue `UPSTREAM_UNAVAILABLE` rather
/// than a wait without an end. This is what turns "cannot continue" into a fact rather than a
/// hope: an upstream that has not answered by now leaves the outcome unknown, which is what it is.
pub const UPSTREAM_SUBMIT_DEADLINE: std::time::Duration = std::time::Duration::from_secs(10);

/// Which of the broker's recordings one admitted operation ends in.
#[derive(Clone, Debug, PartialEq, Eq)]
enum UpstreamKind {
    /// A prompt, a steer or a cancellation.
    Mutation,
    /// An approval answer, which also resolves its pending resource.
    Approval,
    /// A package's action that answers a pending request through the connector table's decision
    /// destination: carried as an approval answer, and reported as the action that ran.
    PluginAnswer {
        /// The action.
        action: kr_protocol::broker::ActionName,
    },
    /// A package's action whose effect its component prepared and the broker validated: carried
    /// as the plan it was validated as.
    PluginAction,
}

/// What an admission before the dispatch marker hands the effect after it.
#[derive(Debug)]
pub enum Prepared {
    /// An admitted operation whose transport work happens once the session boundary ends.
    Upstream(Box<UpstreamHandoff>),
    /// An action whose effect the package's component prepares, or an approval whose answer the
    /// component that read it writes, which has passed every check that can be made before the
    /// component is asked.
    ///
    /// Asking it is a call to another process, so it happens outside the boundary, with the
    /// receipt still `accepted`; the action comes back with what the component made attached.
    NeedsPreparation(Box<Asked>),
    /// An action the host carries out itself by redrawing the package's own document, admitted on
    /// its class's right: its receipt is all it is answered with, and nothing leaves the host.
    Presentation(kr_protocol::broker::ActionName),
    /// A paste of a file's path whose binding the daemon has claimed: the write happens inside
    /// the boundary, and what became of it after.
    Paste(Box<PasteClaimed>),
}

impl Prepared {
    /// Gives the admission up without carrying it out.
    ///
    /// A paste's claim is dropped, which reports that nothing was dispatched.
    fn abandon(self) {
        match self {
            Self::Upstream(handoff) => handoff.abandon(),
            Self::Presentation(_) | Self::NeedsPreparation(_) | Self::Paste(_) => {}
        }
    }
}

/// One admitted operation, waiting for the session boundary to end before it is transmitted.
#[derive(Debug)]
pub struct UpstreamHandoff {
    broker: Arc<crate::broker::Broker>,
    admitted: crate::broker::MutationAdmission,
    kind: UpstreamKind,
    /// The offer an attachment action claimed, reported when the operation has an outcome.
    claim: Option<crate::daemon_link::ClaimHold>,
}

impl UpstreamHandoff {
    /// The provenance to mark the receipt of a message with when its dispatch marker is
    /// committed, when the transport it was admitted for is a channel's.
    ///
    /// A channel's operation ends as a channel end whenever it ends unknown, so a receipt that a
    /// restart settles between the marker and the end is one too.
    fn channel_mark(&self) -> Option<kr_protocol::broker::ActionProvenance> {
        (matches!(self.kind, UpstreamKind::Mutation)
            && self.admitted.provenance()
                == kr_protocol::broker::ActionProvenance::AuthenticatedHookResponse)
            .then_some(kr_protocol::broker::ActionProvenance::AuthenticatedHookResponse)
    }

    /// Gives the admission up without transmitting.
    ///
    /// A dispatch marker this host could not write leaves no executable permit behind it: what
    /// the admission authorised is retired here rather than left for something else to send.
    fn abandon(self) {
        self.broker.abandon(&self.admitted);
    }

    /// The broker's checks, to be asked on the thread that makes the transport's call, immediately
    /// before it.
    fn rechecked_before_submit(
        &self,
    ) -> impl FnOnce(
        &crate::broker::UpstreamRequest,
    ) -> std::result::Result<(), crate::broker::BrokerError>
    + Send
    + 'static {
        let broker = Arc::clone(&self.broker);
        let against = self.admitted.admitted_against();
        move |request| broker.recheck_before_submit(&against, request)
    }

    /// Carries the admitted operation to its upstream and encodes what the upstream did, or stops
    /// waiting at `deadline`.
    ///
    /// Nothing of this worker's is held while this runs. The admission already carries everything
    /// the broker checked and the transport it checked against, so the transmission needs no lock
    /// of its own. What is awaited is the transport's own account of the operation: the bytes
    /// reaching the socket, and then, for a request, the upstream's own answer. A receipt says
    /// `applied` for this and for nothing earlier.
    ///
    /// The broker's own steps (the permit, the marker and an answer's settlement) happen on this
    /// task. Only the transport's call that takes the operation runs on a thread of its own, since
    /// a transport can block there and on this task the deadline could never fire. At the
    /// deadline this stops waiting for that call or for the upstream, and an answer's claim, which
    /// never left this task, leaves its resource uncertain before this returns; whatever the
    /// transport does afterwards settles nothing.
    async fn carry(
        self,
        deadline: Deadline,
    ) -> (Result<ParamsValue>, Option<crate::broker::LateHandle>) {
        let mut late = None;
        let outcome = self.carry_with(deadline, &mut late).await;
        (outcome, late)
    }

    /// Does what [`Self::carry`] does, and leaves in `late` what claims the upstream's answer to
    /// the operation if it comes after this has stopped waiting for it.
    async fn carry_with(
        self,
        deadline: Deadline,
        late: &mut Option<crate::broker::LateHandle>,
    ) -> Result<ParamsValue> {
        let now = kr_ipc::now_ms();
        match self.kind {
            UpstreamKind::Mutation => {
                let taken = self.broker.take_mutation(&self.admitted)?;
                // The gate is kept: a channel's message that its queue took is a channel's end at
                // whatever point the wait ends, which the receipt records as one, and not an
                // upstream that never answered.
                let gate = self.broker.submit_gate();
                let pending = submit_within(
                    taken.transmission(),
                    Arc::clone(&gate),
                    &deadline,
                    self.rechecked_before_submit(),
                    None,
                )
                .await?;
                *late = pending.late_handle();
                let flight = taken.submitted(pending);
                match within(&deadline, flight.settled()).await {
                    Ok(settled) => encode(&settled?),
                    Err(unanswered) => Err(gate.give_up().map_or(unanswered, WorkerError::Broker)),
                }
            }
            UpstreamKind::Approval => {
                let answered = answer_within(&self.broker, &self.admitted, now, &deadline).await?;
                encode(&answered)
            }
            UpstreamKind::PluginAction => {
                let mut taken = self.broker.take_plugin_action(&self.admitted)?;
                // The count of the action as open work goes with the thread that can still ask
                // the repeat or make the call, not with this future, which the deadline drops.
                let open = taken.open_work();
                let pending = submit_within(
                    taken.transmission(),
                    self.broker.submit_gate(),
                    &deadline,
                    self.rechecked_before_submit(),
                    open,
                )
                .await?;
                *late = pending.late_handle();
                let flight = taken.submitted(pending);
                encode(&within(&deadline, flight.settled()).await??)
            }
            UpstreamKind::PluginAnswer { action } => {
                let answered = answer_within(&self.broker, &self.admitted, now, &deadline).await?;
                encode(&kr_protocol::agent::PluginActionInvokeResult {
                    mutation: Nullable::some(answered.mutation),
                    action,
                })
            }
        }
    }
}

/// Carries one admitted answer to its upstream, settling its resource with what the transport
/// says, or as uncertain when `deadline` passes first.
async fn answer_within(
    broker: &Arc<crate::broker::Broker>,
    admitted: &crate::broker::MutationAdmission,
    now: kr_protocol::scalars::TimestampMs,
    deadline: &Deadline,
) -> Result<kr_protocol::agent::AgentApprovalRespondResult> {
    broker.at_marker_pause().await;
    let marked = broker.mark_approval(admitted, now)?;
    // On a refusal or at the deadline `marked` is dropped here, which leaves the resource
    // uncertain before the caller is told anything, unless the refusal proves that nothing was
    // queued and the store records the give-back: then the claim is given back.
    let against = admitted.admitted_against();
    let rechecked = {
        let broker = Arc::clone(broker);
        move |request: &crate::broker::UpstreamRequest| {
            broker.recheck_before_submit(&against, request)
        }
    };
    // The gate is kept: a channel's answer that its queue took is a channel's end at whatever
    // point the wait ends, which the receipt records as one, and not an upstream that never
    // answered.
    let gate = broker.submit_gate();
    let pending = match submit_within(
        marked.transmission(),
        Arc::clone(&gate),
        deadline,
        rechecked,
        None,
    )
    .await
    {
        Ok(pending) => pending,
        Err(WorkerError::Broker(refusal)) => return Err(marked.refused(refusal).into()),
        Err(error) => {
            drop(marked);
            return Err(error);
        }
    };
    let flight = marked.submitted(pending);
    // At the deadline the answer in flight is dropped with the timeout, which settles it the
    // same way.
    match within(deadline, flight.settled(now)).await {
        Ok(settled) => Ok(settled?),
        Err(unanswered) => Err(gate.give_up().map_or(unanswered, WorkerError::Broker)),
    }
}

/// Makes the transport's own call that takes an operation on a thread of its own, and waits for
/// it until `deadline`.
///
/// A transport that blocks there holds that thread and nothing else. What it returns after the
/// deadline is dropped: the call's outcome is no longer anybody's to report. What a channel's
/// queue took is not the call's outcome, and `gate` keeps it: the decision to stop waiting is
/// made against the gate, so an answer or a message the queue took is reported as the channel's,
/// and one it has not taken is never taken afterwards, which the caller is told: nothing was sent.
/// A transport that queues nothing through the gate can say no more than that the upstream did not
/// answer.
///
/// `open` is the count of an action as open work of its binding. The thread holds it until its
/// work has ended: the repeat refused the action, the call returned, or the thread never started.
/// The deadline stops this wait and not the thread, so what the thread can still do (ask the
/// repeat, which reads the binding, and make the call) is what keeps a binding that is due to end.
async fn submit_within(
    (dispatch, request): (
        Arc<dyn crate::broker::UpstreamDispatch>,
        crate::broker::UpstreamRequest,
    ),
    gate: Arc<crate::broker::SubmitGate>,
    deadline: &Deadline,
    recheck: impl FnOnce(
        &crate::broker::UpstreamRequest,
    ) -> std::result::Result<(), crate::broker::BrokerError>
    + Send
    + 'static,
    open: Option<crate::broker::methods::OpenAction>,
) -> Result<crate::broker::PendingTransmission> {
    // The broker's checks are asked once more on the thread that makes the call, with nothing but
    // the call after them: the hop to this thread waits for the blocking pool.
    let queueing = Arc::clone(&gate);
    let through_gate = dispatch.queues_through_gate(&request);
    let taking = request.taking();
    let submitting = tokio::task::spawn_blocking(move || {
        let _open = open;
        recheck(&request)?;
        dispatch.submit_gated(&request, &queueing)
    });
    match deadline.call(submitting).await {
        Ok(Ok(submitted)) => Ok(submitted?),
        Ok(Err(_)) => Err(WorkerError::Broker(
            gate.give_up()
                .unwrap_or(crate::broker::BrokerError::UpstreamUnavailable {
                    detail:
                        "the transport's call ended without saying whether it took the operation"
                            .to_owned(),
                }),
        )),
        Err(_) => Err(gate.give_up().map_or_else(
            || {
                if through_gate {
                    WorkerError::Broker(crate::broker::SubmitGate::stopped_waiting(taking))
                } else {
                    unanswered()
                }
            },
            WorkerError::Broker,
        )),
    }
}

/// Waits for `waited` until `deadline`, and says the upstream did not answer when it passes.
async fn within<T>(
    deadline: &Deadline,
    waited: impl core::future::Future<Output = T>,
) -> Result<T> {
    deadline.answer(waited).await.map_err(|Passed| unanswered())
}

/// The moment an admitted operation's waits for its upstream end, and, in a build that carries
/// this host's own test seams, what ends them before it.
///
/// The two waits are the one for the transport's call that takes the operation and the one for
/// what the transport reports once it took it. Each is ended by the deadline's passing, and a
/// test's seam ends it as the deadline's passing does, so what follows is the code the deadline
/// runs and not a copy of it.
#[derive(Debug)]
struct Deadline {
    at: tokio::time::Instant,
    #[cfg(feature = "testing")]
    seam: Arc<DeadlineSeam>,
}

/// What a wait bounded by a [`Deadline`] ends as when the deadline passes.
struct Passed;

/// What this host's own tests use to pass an operation's deadline at a moment they choose, one
/// for each of its two waits. Compiled away in every shipped build.
#[cfg(feature = "testing")]
#[derive(Debug, Default)]
struct DeadlineSeam {
    call: tokio::sync::Notify,
    answer: tokio::sync::Notify,
}

impl Deadline {
    /// Waits for the transport's call that takes the operation until the deadline passes.
    async fn call<T>(
        &self,
        waited: impl core::future::Future<Output = T>,
    ) -> core::result::Result<T, Passed> {
        #[cfg(feature = "testing")]
        {
            tokio::select! {
                done = self.until_it_passes(waited) => done,
                () = self.seam.call.notified() => Err(Passed),
            }
        }
        #[cfg(not(feature = "testing"))]
        {
            self.until_it_passes(waited).await
        }
    }

    /// Waits for what the transport reports of the operation until the deadline passes.
    async fn answer<T>(
        &self,
        waited: impl core::future::Future<Output = T>,
    ) -> core::result::Result<T, Passed> {
        #[cfg(feature = "testing")]
        {
            tokio::select! {
                done = self.until_it_passes(waited) => done,
                () = self.seam.answer.notified() => Err(Passed),
            }
        }
        #[cfg(not(feature = "testing"))]
        {
            self.until_it_passes(waited).await
        }
    }

    async fn until_it_passes<T>(
        &self,
        waited: impl core::future::Future<Output = T>,
    ) -> core::result::Result<T, Passed> {
        tokio::time::timeout_at(self.at, waited)
            .await
            .map_err(|_| Passed)
    }
}

/// The failure an operation meets when its upstream does not answer within this worker's bound.
fn unanswered() -> WorkerError {
    WorkerError::Broker(crate::broker::BrokerError::UpstreamUnavailable {
        detail: format!(
            "the upstream did not answer within {} seconds, so whether the operation reached it \
             cannot be established",
            UPSTREAM_SUBMIT_DEADLINE.as_secs()
        ),
    })
}

/// What a mutation left for the caller to do once the session boundary is over.
#[derive(Debug)]
pub enum AfterEffect {
    /// Nothing.
    None,
    /// An admitted operation whose transport work happens outside the session boundary.
    ///
    /// Section 12 has terminal ingestion take the session mutex too, so an upstream that is slow
    /// to answer would stop a person typing if the transmission happened inside it. The admission
    /// is committed first, the mutex is released, the transport work happens, and the outcome is
    /// recorded afterwards.
    Upstream(Box<UpstreamHandoff>),
    /// A paste that has been handed to the terminal's writer, whose word the caller is owed.
    ///
    /// The one write is made inside the boundary. What became of it is the writer's to say, and the
    /// answer is awaited outside the boundary, so that no other mutation waits behind it.
    Paste(Box<PasteWait>),
    /// A termination sequence to start once the acceptance has reached the requester.
    Close(crate::runtime::CloseGate),
    /// A launch the reader is deciding, whose answer the caller is owed.
    ///
    /// The mutation's effect is the reservation and the request in the reader's mailbox; its
    /// *outcome* is what the reader did, and only the reader knows that. So the boundary ends here
    /// and the answer is awaited outside it, which is also what keeps a 250 ms transaction from
    /// holding every other mutation on this worker behind it.
    Launch {
        /// The transaction.
        transaction: kr_shell_integration::contract::requests::LaunchTransactionId,
        /// Where the reader's word arrives.
        receiver: tokio::sync::oneshot::Receiver<crate::fence::driver::LaunchAnswer>,
    },
}
fn not_negotiated() -> ProtocolError {
    ProtocolError::new(
        ErrorCode::UnsupportedSchema,
        "a local connection negotiates its version before anything else",
    )
}

fn unlisted() -> ProtocolError {
    ProtocolError::new(
        ErrorCode::PermissionDenied,
        kr_protocol::local::METHOD_NOT_REACHABLE,
    )
}

/// Builds the notification a worker sends for one row of its table of events: the row says the
/// name and the type of the payload, so no notification is written that the table does not have.
fn notification<T: serde::Serialize>(
    stream_id: &StreamId,
    sequence: u64,
    event: &kr_protocol::worker_surface::WorkerEvent<T>,
    payload: &T,
) -> Option<ControlFrame> {
    Some(ControlFrame::Notification(
        kr_protocol::envelope::Notification {
            stream_id: stream_id.clone(),
            sequence: kr_protocol::ids::EventSequence::new(sequence),
            event_type: kr_protocol::ids::EventType::new(event.name()).ok()?,
            payload: ParamsValue::from_typed(payload).ok()?,
        },
    ))
}

/// Builds the actor envelope a local caller acts under.
///
/// Ingress is recorded as the local operating-system path, never as a paired device. A local
/// caller cannot relabel itself, because the host constructs this rather than accepting it.
#[must_use]
pub fn local_actor(
    actor_id: kr_protocol::ids::ActorId,
    connection_id: ConnectionId,
    generation: ControllerGeneration,
) -> ActorEnvelope {
    ActorEnvelope {
        actor_id,
        ingress: ActorIngress::LocalIpc,
        device_id: Nullable::null(),
        grant_id: Nullable::null(),
        grant_revision: Nullable::null(),
        controller_generation: generation,
        connection_id,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use kr_transport::clock::ManualClock;

    use super::{
        ContinuousClock, ContinuousInstant, MAX_OUTPUT_EVENT_BYTES, MAX_SNAPSHOTS_READ, Outlet,
        SemanticSnapshots, SnapshotReader, SnapshotReading, StreamId, Withdrawal, Writing,
        notification, send_stream, vouched_deadline, write_frame, write_frame_unless, write_within,
    };
    use crate::output::OutputDelivery;

    #[test]
    fn terminal_commands_fit_the_controller_floor_and_refuse_a_short_frame() {
        use super::{ConnectionId, ConnectionState, PeerIdentity, WorkerService};
        use kr_protocol::agent::{
            AgentTerminalCommand, AgentTerminalCommandsResult, AgentTerminalCommandsState,
        };
        use kr_protocol::scalars::{U64, Uuid};
        let mut state = ConnectionState::new(
            ConnectionId::new(Uuid::NIL),
            &PeerIdentity {
                uid: 1,
                gid: 1,
                pid: None,
            },
            Arc::default(),
        );
        let broker = crate::broker::Broker::open(
            None,
            kr_protocol::ids::SessionId::new(Uuid::NIL),
            crate::persistence::JournalHealth::shared(),
        )
        .expect("broker");
        let instance = kr_protocol::ids::ApplicationInstanceId::new(Uuid::NIL);
        broker
            .register_instance(
                instance,
                kr_protocol::broker::IntegrationMode::NativeBridge,
                None,
                None,
            )
            .expect("instance");
        let mut commands: Vec<_> = (0..64)
            .map(|n| AgentTerminalCommand {
                name: format!("cmd{n}"),
                summary: "s".repeat(990),
            })
            .collect();
        let size = serde_json::to_vec(&commands).expect("array").len();
        assert!(size < 65536);
        for item in commands.iter_mut().take((65536 - size).div_ceil(10)) {
            item.summary.push_str("0123456789");
        }
        let excess = serde_json::to_vec(&commands).expect("array").len() - 65536;
        commands[0].summary.truncate(1000 - excess);
        assert_eq!(serde_json::to_vec(&commands).expect("array").len(), 65536);
        let answer = AgentTerminalCommandsResult {
            binding: broker.binding_state(instance).expect("binding"),
            state: AgentTerminalCommandsState::Listed,
            commands,
        };
        state.peer_limits.max_control_frame_len = U64::new(262144);
        let wire = WorkerService::terminal_commands_response(&state, &answer).expect("wire");
        assert_eq!(
            super::parse::<AgentTerminalCommandsResult>(&wire).expect("read"),
            answer
        );
        state.peer_limits.max_control_frame_len = U64::new(1024);
        assert!(matches!(
            WorkerService::terminal_commands_response(&state, &answer),
            Err(crate::WorkerError::InvalidArgument(_))
        ));
    }

    /// A host that found the host over its output cap while another held the lock on it looks again
    /// after a few seconds, and no later than its next pass on the beat; a host that was not kept
    /// from the cap by the lock keeps to the beat and draws no delay.
    #[test]
    fn a_host_kept_from_the_cap_by_the_lock_looks_again_before_its_next_pass() {
        use super::{
            HOST_CAP_RETRY_FROM, HOST_CAP_RETRY_SPREAD, host_cap_retry_at, host_cap_retry_delay,
        };

        let now = tokio::time::Instant::now();
        let beat = now + Duration::from_secs(60);
        let delay = || Duration::from_secs(3);
        assert_eq!(
            host_cap_retry_at(true, now, beat, delay),
            Some(now + Duration::from_secs(3)),
            "a host kept from the cap looks again after the delay, before the beat"
        );
        assert_eq!(
            host_cap_retry_at(true, now, now + Duration::from_secs(2), delay),
            None,
            "unless the beat comes first"
        );
        assert_eq!(
            host_cap_retry_at(false, now, beat, || panic!("no delay is drawn")),
            None,
            "a host that was not kept from the cap keeps to the beat"
        );
        let drawn: Vec<Duration> = (0..64).map(|_| host_cap_retry_delay()).collect();
        assert!(
            drawn.iter().all(|delay| *delay >= HOST_CAP_RETRY_FROM
                && *delay < HOST_CAP_RETRY_FROM + HOST_CAP_RETRY_SPREAD),
            "the delay is a few seconds: {drawn:?}"
        );
        assert!(
            drawn.iter().any(|delay| *delay != drawn[0]),
            "and is drawn at random, so that hosts waiting on one lock do not look together"
        );
    }

    /// A transport whose call is held until the test lets it go, and which does or does not queue
    /// through the gate it is handed.
    #[derive(Debug)]
    struct HeldCall {
        through_gate: bool,
        release: Mutex<std::sync::mpsc::Receiver<()>>,
    }

    impl crate::broker::UpstreamDispatch for HeldCall {
        fn admit(&self, _request: &crate::broker::UpstreamRequest) -> crate::broker::Result<()> {
            Ok(())
        }

        fn submit(
            &self,
            _request: &crate::broker::UpstreamRequest,
        ) -> crate::broker::Result<crate::broker::PendingTransmission> {
            let _ = self
                .release
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .recv_timeout(Duration::from_secs(30));
            Err(crate::broker::BrokerError::UpstreamUnavailable {
                detail: "the held call was let go".to_owned(),
            })
        }

        fn queues_through_gate(&self, _request: &crate::broker::UpstreamRequest) -> bool {
            self.through_gate
        }
    }

    /// One queued message on the instance numbered 2, from the host's own account.
    fn message_request() -> crate::broker::UpstreamRequest {
        crate::broker::UpstreamRequest {
            admitted: crate::broker::methods::Admitted::new(),
            application_instance_id: kr_protocol::ids::ApplicationInstanceId::new(
                kr_protocol::scalars::Uuid::from_bytes([2; 16]),
            ),
            binding_revision: kr_protocol::ids::AgentBindingRevision::new(1),
            operation: kr_protocol::gateway::RichOperation::PromptQueue,
            thread_id: None,
            turn_id: None,
            body: crate::broker::UpstreamBody::Prompt {
                draft: None,
                text: Some("hello".to_owned()),
                sender: crate::broker::channel_prompt::PromptSender {
                    actor_id: kr_protocol::ids::ActorId::new("local:501").expect("an actor"),
                    ingress: kr_protocol::actor::ActorIngress::LocalIpc,
                    device_id: None,
                    grant_id: None,
                },
                attachments: Vec::new(),
            },
        }
    }

    /// What the worker's wait for a transport's call says when the call is still running at the
    /// deadline: a transport that queues through its gate and whose queue has not taken the message
    /// is told it was not sent, and one that queues nothing through the gate is told only that the
    /// upstream did not answer.
    #[tokio::test]
    async fn a_wait_that_ends_before_a_channels_queue_took_the_message_says_nothing_was_sent() {
        for (through_gate, proven_unsent) in [(true, true), (false, false)] {
            let (release, held) = std::sync::mpsc::channel();
            let dispatch: Arc<dyn crate::broker::UpstreamDispatch> = Arc::new(HeldCall {
                through_gate,
                release: Mutex::new(held),
            });
            let outcome = super::submit_within(
                (dispatch, message_request()),
                Arc::new(crate::broker::SubmitGate::default()),
                &super::Deadline {
                    at: tokio::time::Instant::now() + Duration::from_millis(100),
                    #[cfg(feature = "testing")]
                    seam: Arc::default(),
                },
                |_| Ok(()),
                None,
            )
            .await;
            let Err(super::WorkerError::Broker(refusal)) = outcome else {
                panic!("a call still running at the deadline is not an outcome");
            };
            assert_eq!(
                refusal.proven_unsent(),
                proven_unsent,
                "queues through its gate: {through_gate}: {refusal}"
            );
            if proven_unsent {
                assert!(
                    refusal.to_string().contains(
                        "The worker stopped waiting before the channel's queue took the message. \
                         Nothing was sent."
                    ),
                    "{refusal}"
                );
            }
            let _ = release.send(());
        }
    }

    /// A queue that comes after the worker gave up refuses what it would have taken, in the words
    /// for an answer or for a message.
    #[test]
    fn a_queue_that_comes_after_the_worker_gave_up_says_nothing_was_sent() {
        for taking in ["answer", "message"] {
            let gate = crate::broker::SubmitGate::default();
            assert!(gate.give_up().is_none(), "nothing had queued");
            let refusal = gate
                .queue("detail", taking, || Ok(()))
                .expect_err("the queue is refused");
            assert!(refusal.proven_unsent(), "{refusal}");
            assert!(
                refusal.to_string().contains(&format!(
                    "The worker stopped waiting before the channel's queue took the {taking}. \
                     Nothing was sent."
                )),
                "{refusal}"
            );
        }
    }

    /// One reader's snapshot of the instance numbered `number`.
    fn reading(reader: &str, number: u8) -> SnapshotReading {
        SnapshotReading {
            reader: SnapshotReader {
                actor_id: kr_protocol::ids::ActorId::new(reader).expect("an actor"),
                grant_id: None,
                device_id: None,
            },
            application_instance_id: kr_protocol::ids::ApplicationInstanceId::new(
                kr_protocol::scalars::Uuid::from_bytes([number; 16]),
            ),
        }
    }

    /// A part that stopped at `from_node` with its snapshot still going, having carried `bytes`
    /// with it; or, with no carried count, a part that ended its snapshot there.
    fn part(from_node: u64, carried: Option<u64>) -> crate::broker::SnapshotPart {
        let continuation = kr_protocol::semantic::SemanticContinuation {
            limit: kr_protocol::semantic::SemanticLimit::Bytes,
            limit_value: kr_protocol::scalars::U64::new(1_000),
            from_node: kr_protocol::scalars::U64::new(from_node),
            nodes: kr_protocol::scalars::U64::new(1),
            bytes: kr_protocol::scalars::U64::new(900),
        };
        crate::broker::SnapshotPart {
            result: kr_protocol::agent::AgentSnapshotResult {
                binding: kr_protocol::agent::AgentBindingState {
                    binding_revision: kr_protocol::ids::AgentBindingRevision::new(1),
                    thread_id: kr_protocol::scalars::Nullable::null(),
                    turn_id: kr_protocol::scalars::Nullable::null(),
                    profile_id: kr_protocol::scalars::Nullable::null(),
                    mode: kr_protocol::broker::IntegrationMode::Gateway,
                    rich_mutations_suspended: false,
                    suspension_reason: kr_protocol::scalars::Nullable::null(),
                },
                entries: Vec::new(),
                continuation: kr_protocol::scalars::Nullable::some(continuation),
                history_gap: false,
                withheld_entries: kr_protocol::scalars::U64::new(0),
            },
            carried: carried.map(|bytes| crate::broker::SnapshotCarried { nodes: 1, bytes }),
        }
    }

    /// A request from exactly where a reader's last part ended continues its snapshot, and any
    /// other request begins one: another node, another reader and another instance each carry
    /// nothing, and a part that ends its snapshot lets it go.
    #[test]
    fn only_the_node_a_reader_was_given_continues_its_snapshot() {
        let mut snapshots = SemanticSnapshots::default();
        snapshots.prepare_part(reading("device:a", 1), &part(5, Some(900)));
        snapshots.finish_part(true);
        let carried = |snapshots: &SemanticSnapshots, reader: &str, number: u8, from: u64| {
            snapshots
                .carried_before(&reading(reader, number), Some(from))
                .bytes
        };
        assert_eq!(carried(&snapshots, "device:a", 1, 5), 900);
        assert_eq!(carried(&snapshots, "device:a", 1, 4), 0, "another node");
        assert_eq!(carried(&snapshots, "device:b", 1, 5), 0, "another reader");
        assert_eq!(carried(&snapshots, "device:a", 2, 5), 0, "another instance");
        assert_eq!(
            snapshots
                .carried_before(&reading("device:a", 1), None)
                .bytes,
            0,
            "a request from the start"
        );
        snapshots.prepare_part(reading("device:a", 1), &part(9, None));
        snapshots.finish_part(true);
        assert_eq!(
            carried(&snapshots, "device:a", 1, 9),
            0,
            "an ended snapshot"
        );
        assert!(snapshots.reading.is_empty());
    }

    #[test]
    fn an_old_continuation_cannot_charge_a_new_snapshot() {
        let lane = crate::broker::observation::ObservationLane::new();
        let mut snapshots = SemanticSnapshots::default();
        snapshots.at_mark(lane.privacy_mark());
        snapshots.prepare_part(reading("device:a", 1), &part(5, Some(900)));
        snapshots.finish_part(true);
        let continuation = |snapshots: &SemanticSnapshots| {
            snapshots
                .carried_before(&reading("device:a", 1), Some(5))
                .bytes
        };
        snapshots.at_mark(lane.privacy_mark());
        assert_eq!(continuation(&snapshots), 900);
        snapshots.prepare_part(reading("device:a", 1), &part(5, Some(1_800)));
        lane.set_private(true);
        lane.set_private(false);
        snapshots.at_mark(lane.privacy_mark());
        snapshots.finish_part(true);
        assert_eq!(continuation(&snapshots), 0, "stale continuation");
    }

    #[test]
    fn a_refused_part_neither_advances_nor_evicts_a_reader() {
        let mut snapshots = SemanticSnapshots::default();
        for index in 0..MAX_SNAPSHOTS_READ {
            snapshots.prepare_part(reading(&format!("device:{index}"), 1), &part(5, Some(900)));
            snapshots.finish_part(true);
        }
        let previous = snapshots.continued;
        for (reader, part) in [
            ("device:0", part(6, Some(1_800))),
            ("device:1", part(7, None)),
            ("device:new", part(8, Some(400))),
        ] {
            snapshots.prepare_part(reading(reader, 1), &part);
            snapshots.finish_part(false);
            assert!(snapshots.pending.is_none());
            assert_eq!(snapshots.continued, previous);
            assert_eq!(snapshots.reading.len(), MAX_SNAPSHOTS_READ);
            for index in 0..MAX_SNAPSHOTS_READ {
                let key = reading(&format!("device:{index}"), 1);
                assert_eq!(snapshots.carried_before(&key, Some(5)).bytes, 900);
            }
        }
    }

    /// Past its ceiling a connection lets go of the reading continued longest ago, and keeps the
    /// ones its readers came back for.
    #[test]
    fn the_reading_continued_longest_ago_is_let_go_past_the_ceiling() {
        let mut snapshots = SemanticSnapshots::default();
        let readers: Vec<String> = (0..=MAX_SNAPSHOTS_READ)
            .map(|index| format!("device:{index}"))
            .collect();
        for reader in &readers[..MAX_SNAPSHOTS_READ] {
            snapshots.prepare_part(reading(reader, 1), &part(5, Some(900)));
            snapshots.finish_part(true);
        }
        // The first reader comes back, so the second is the one nobody came back for.
        snapshots.prepare_part(reading(&readers[0], 1), &part(6, Some(1_800)));
        snapshots.finish_part(true);
        snapshots.prepare_part(
            reading(&readers[MAX_SNAPSHOTS_READ], 1),
            &part(5, Some(900)),
        );
        snapshots.finish_part(true);
        assert_eq!(snapshots.reading.len(), MAX_SNAPSHOTS_READ);
        assert_eq!(
            snapshots
                .carried_before(&reading(&readers[0], 1), Some(6))
                .bytes,
            1_800
        );
        assert_eq!(
            snapshots
                .carried_before(&reading(&readers[1], 1), Some(5))
                .bytes,
            0,
            "let go"
        );
        assert_eq!(
            snapshots
                .carried_before(&reading(&readers[MAX_SNAPSHOTS_READ], 1), Some(5))
                .bytes,
            900
        );
    }

    /// Two clocks with one pause between the first reading and the second.
    ///
    /// Anchoring a forwarded deadline is two readings and a subtraction, and what decides whether
    /// the conversion can add time is which reading comes first. A pause between them is not
    /// something a test can arrange with the real clocks, so this arranges it: whichever side is
    /// read first, both clocks move on by `pause` before the other side is read.
    #[derive(Debug)]
    struct PausedPair {
        shared: kr_ipc::clock::ManualSharedClock,
        process: ManualClock,
        paused: AtomicBool,
        pause: Duration,
    }

    impl PausedPair {
        fn new(pause: Duration) -> Arc<Self> {
            Arc::new(Self {
                shared: kr_ipc::clock::ManualSharedClock::new(),
                process: ManualClock::new(),
                paused: AtomicBool::new(false),
                pause,
            })
        }

        fn pause_once(&self) {
            if !self.paused.swap(true, Ordering::AcqRel) {
                self.shared.advance(self.pause);
                self.process.advance(self.pause);
            }
        }
    }

    #[derive(Debug)]
    struct SharedSide(Arc<PausedPair>);

    impl kr_ipc::clock::SharedClock for SharedSide {
        fn boot_elapsed_ms(&self) -> u64 {
            let reading = kr_ipc::clock::SharedClock::boot_elapsed_ms(&self.0.shared);
            self.0.pause_once();
            reading
        }

        fn order_elapsed_ms(&self) -> u64 {
            self.boot_elapsed_ms()
        }
    }

    #[derive(Debug)]
    struct ProcessSide(Arc<PausedPair>);

    impl ContinuousClock for ProcessSide {
        fn now(&self) -> ContinuousInstant {
            let reading = self.0.process.now();
            self.0.pause_once();
            reading
        }
    }

    #[test]
    fn a_pause_between_the_two_readings_never_lengthens_an_arriving_deadline() {
        // The daemon's deadline is a hundred milliseconds away on the machine's own clock, and a
        // second passes between this worker's two clock readings. Nothing is left to admit.
        let pair = PausedPair::new(Duration::from_secs(1));
        let accepted = kr_ipc::clock::SharedClock::boot_elapsed_ms(&pair.shared) + 100;
        assert_eq!(
            vouched_deadline(
                &ProcessSide(Arc::clone(&pair)),
                &SharedSide(Arc::clone(&pair)),
                accepted,
            ),
            None,
            "a deadline whose remaining time was spent between the readings admits nothing"
        );
    }

    #[test]
    fn an_arriving_deadline_loses_the_pause_rather_than_gaining_it() {
        let pair = PausedPair::new(Duration::from_millis(10));
        let start = pair.process.now();
        let accepted = kr_ipc::clock::SharedClock::boot_elapsed_ms(&pair.shared) + 100;
        let anchored = vouched_deadline(
            &ProcessSide(Arc::clone(&pair)),
            &SharedSide(Arc::clone(&pair)),
            accepted,
        )
        .expect("some of the deadline is left");
        // This worker's clock read zero, and the deadline was a hundred milliseconds away. What is
        // anchored is ninety: the ten milliseconds spent between the readings are gone.
        assert_eq!(
            anchored.saturating_duration_since(start),
            Duration::from_millis(90)
        );
    }

    #[test]
    fn an_arriving_deadline_is_bounded_by_the_protocol_maximum() {
        let pair = PausedPair::new(Duration::ZERO);
        let start = pair.process.now();
        let accepted = kr_ipc::clock::SharedClock::boot_elapsed_ms(&pair.shared)
            + kr_protocol::limits::MAX_MUTATION_TTL.get()
            + 60_000;
        let anchored = vouched_deadline(
            &ProcessSide(Arc::clone(&pair)),
            &SharedSide(Arc::clone(&pair)),
            accepted,
        )
        .expect("some of the deadline is left");
        assert_eq!(
            anchored.saturating_duration_since(start),
            Duration::from_millis(kr_protocol::limits::MAX_MUTATION_TTL.get()),
            "a daemon cannot hand a worker a longer life than the protocol allows"
        );
    }

    /// A connected pair of frame halves, on an endpoint of this test's own.
    async fn connected() -> (
        kr_ipc::testing::TempHost,
        Writing,
        Arc<Mutex<kr_ipc::framed::FrameWriter>>,
        kr_ipc::framed::FrameReader,
    ) {
        connected_with(None).await
    }

    /// A connection whose writing side asks for a send buffer of `send_buffer` bytes, where the
    /// platform lets a test ask (a Unix socket; the system may round the size up, and Linux doubles
    /// it): the default is the host's own, which a test cannot rely on.
    async fn connected_with(
        send_buffer: Option<usize>,
    ) -> (
        kr_ipc::testing::TempHost,
        Writing,
        Arc<Mutex<kr_ipc::framed::FrameWriter>>,
        kr_ipc::framed::FrameReader,
    ) {
        let temp = kr_ipc::testing::TempHost::create();
        let endpoint = temp
            .environment()
            .worker_endpoint(kr_protocol::session::DisplayNumber::new(9))
            .expect("an endpoint");
        let listener = match send_buffer {
            #[cfg(unix)]
            Some(bytes) => kr_ipc::endpoint::Listener::bind_with_send_buffer(&endpoint, bytes),
            _ => kr_ipc::endpoint::Listener::bind(&endpoint),
        }
        .expect("binds");
        let accepting = tokio::spawn(async move { listener.accept().await });
        let client = kr_ipc::endpoint::Connection::connect(&endpoint)
            .await
            .expect("connects");
        let (server, _) = accepting
            .await
            .expect("the accept finishes")
            .expect("accepts");
        let (_, writer) = kr_ipc::framed::split(server, kr_protocol::frame::StreamKind::Control);
        let (reader, _) = kr_ipc::framed::split(client, kr_protocol::frame::StreamKind::Control);
        let writable = Writing {
            turn: Arc::new(tokio::sync::Mutex::new(())),
            readiness: writer.writable(),
            local: None,
        };
        (temp, writable, Arc::new(Mutex::new(writer)), reader)
    }

    /// One output notification of `bytes` bytes, which is what a delivery actually writes.
    fn output_frame(bytes: usize) -> kr_protocol::envelope::ControlFrame {
        let stream = StreamId::new("test".to_owned()).expect("a stream identifier");
        let event = kr_protocol::recovery::OutputEvent {
            cursor: kr_protocol::scalars::U64::new(0),
            bytes: kr_protocol::scalars::Bytes::new(vec![b'a'; bytes]),
        };
        notification(
            &stream,
            0,
            &kr_protocol::worker_surface::SESSION_OUTPUT,
            &event,
        )
        .expect("a notification")
    }

    /// The schedule a withdrawal has to win, and how it is arranged.
    ///
    /// This fills a peer's socket to put a writer mid-frame, which is a property of the socket
    /// rather than of the code under test. A Windows named pipe does not fill the way a Unix
    /// domain socket does - the same frame goes straight into it - so the arrangement never
    /// happens there and the test fails at its own setup rather than at what it is for. Whether
    /// what it checks holds on Windows is **not** established by skipping it; establishing that
    /// needs an arrangement this test does not have, and nobody has written one.
    #[cfg_attr(
        windows,
        ignore = "a Windows named pipe does not fill the way this test's own setup needs"
    )]
    #[tokio::test(flavor = "multi_thread")]
    async fn a_protected_write_waiting_for_a_peer_ends_at_the_withdrawal() {
        let (_temp, writable, writer, _reader) = connected().await;
        let withdrawn = Arc::new(Withdrawal::default());
        let frame = output_frame(MAX_OUTPUT_EVENT_BYTES);
        let waiting = tokio::spawn({
            let writable = writable.clone();
            let writer = Arc::clone(&writer);
            let withdrawn = Arc::clone(&withdrawn);
            async move { write_frame(&writable, &writer, &frame, &withdrawn, true).await }
        });

        // The socket fills, and what could not go stays with the writer.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            if writer
                .lock()
                .expect("the connection writer is not poisoned")
                .is_mid_frame()
            {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "the peer's socket filled and the write is waiting for room"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        // The withdrawal, exactly as the service performs it: the latch set with the writer held.
        let withdrawal = tokio::time::timeout(Duration::from_secs(5), async {
            let _sender = writer
                .lock()
                .expect("the connection writer is not poisoned");
            withdrawn.set();
        })
        .await;
        assert!(
            withdrawal.is_ok(),
            "a peer that has stopped reading does not hold a withdrawal up"
        );
        assert!(
            !tokio::time::timeout(Duration::from_secs(5), waiting)
                .await
                .expect("the write answers the withdrawal")
                .expect("the write task"),
            "and the frame it was waiting to finish is not delivered"
        );
    }

    /// A frame none of whose bytes went is taken back as soon as it is abandoned, rather than
    /// holding the connection's turn until the peer reads again.
    ///
    /// On Linux and macOS a small frame goes to a local socket whole or not at all, so the socket
    /// fills at a frame boundary and the frame that finds it full has none of its bytes with the
    /// peer; the test watches for that state before relying on it. A Windows named pipe does not
    /// fill that way, so the arrangement does not arise there.
    #[cfg_attr(
        windows,
        ignore = "a Windows named pipe does not fill the way this test's own setup needs"
    )]
    #[tokio::test(flavor = "multi_thread")]
    async fn an_abandoned_frame_none_of_which_went_gives_the_turn_back_at_once() {
        let (_temp, writable, writer, _reader) = connected().await;
        let withdrawn = Arc::new(Withdrawal::default());
        let (replacement, mut replaced) = tokio::sync::oneshot::channel::<()>();
        let filling = tokio::spawn({
            let writable = writable.clone();
            let writer = Arc::clone(&writer);
            async move {
                let frame = output_frame(16);
                while write_frame_unless(
                    &writable,
                    &writer,
                    &frame,
                    &withdrawn,
                    true,
                    Some(&mut replaced),
                )
                .await
                {}
            }
        });

        // The socket fills, and the frame that found it full waits whole for the peer.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            {
                let sender = writer
                    .lock()
                    .expect("the connection writer is not poisoned");
                if sender.is_mid_frame() && !sender.has_sent_any() {
                    break;
                }
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "the peer's socket filled and a frame is waiting for room with none of it sent"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        // The replacement, exactly as a connection signals it: with the writer held.
        {
            let _boundary = writer
                .lock()
                .expect("the connection writer is not poisoned");
            drop(replacement);
        }
        tokio::time::timeout(Duration::from_secs(5), filling)
            .await
            .expect("the abandoned frame stops waiting for a peer that is not reading")
            .expect("the writing task");
        assert!(
            !writer
                .lock()
                .expect("the connection writer is not poisoned")
                .is_mid_frame(),
            "and it was taken back, so the stream is clean for the next frame"
        );
        assert!(
            writable.turn.try_lock().is_ok(),
            "and the connection's turn is free for whoever writes next"
        );
    }

    /// Waits until the peer's socket is full and a frame waits whole for room: offered to the
    /// writer, with none of it sent.
    async fn until_a_frame_waits_whole(writer: &Arc<Mutex<kr_ipc::framed::FrameWriter>>) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            {
                let sender = writer
                    .lock()
                    .expect("the connection writer is not poisoned");
                if sender.is_mid_frame() && !sender.has_sent_any() {
                    return;
                }
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "the peer's socket filled and a frame is waiting for room with none of it sent"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// Writes the refusal a caller is owed on a connection whose peer has not been reading, then
    /// reads until it arrives: the read is what gives the refusal the room it waits for. Returns
    /// whether the write reported success, once the refusal has arrived whole.
    async fn the_refusal_arrives(
        writable: &Writing,
        writer: &Arc<Mutex<kr_ipc::framed::FrameWriter>>,
        withdrawn: &Arc<Withdrawal>,
        reader: &mut kr_ipc::framed::FrameReader,
    ) -> bool {
        use kr_protocol::envelope::ControlFrame;

        let owed = super::failure(
            super::RequestId::new(7),
            &crate::error::WorkerError::PermissionDenied {
                detail: "this connection's authority was withdrawn".to_owned(),
            }
            .to_protocol_error(),
        );
        let writing = tokio::spawn({
            let writable = writable.clone();
            let writer = Arc::clone(writer);
            let withdrawn = Arc::clone(withdrawn);
            async move { write_frame(&writable, &writer, &owed, &withdrawn, false).await }
        });
        let arrived = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let ControlFrame::Response(response) = reader
                    .read_message::<ControlFrame>()
                    .await
                    .expect("what the host sends arrives whole")
                {
                    return response.request_id;
                }
            }
        })
        .await
        .expect("the refusal reaches a peer that reads");
        assert_eq!(arrived, super::RequestId::new(7));
        writing.await.expect("the writing task")
    }

    /// A fenced caller is told why its next request failed, and not left with a socket that
    /// closed: the withdrawal takes back a frame that was waiting for room with none of it sent, so
    /// the refusal that follows is written.
    #[cfg_attr(
        windows,
        ignore = "a Windows named pipe does not fill the way this test's own setup needs"
    )]
    #[tokio::test(flavor = "multi_thread")]
    async fn the_refusal_a_fenced_caller_is_owed_is_written_after_the_withdrawal_ended_a_waiting_frame()
     {
        let (_temp, writable, writer, mut reader) = connected().await;
        let withdrawn = Arc::new(Withdrawal::default());
        let filling = tokio::spawn({
            let writable = writable.clone();
            let writer = Arc::clone(&writer);
            let withdrawn = Arc::clone(&withdrawn);
            async move {
                let frame = output_frame(16);
                while write_frame(&writable, &writer, &frame, &withdrawn, true).await {}
            }
        });
        until_a_frame_waits_whole(&writer).await;

        // The withdrawal, exactly as the service performs it: the latch set with the writer held.
        {
            let _sender = writer
                .lock()
                .expect("the connection writer is not poisoned");
            withdrawn.set();
        }
        tokio::time::timeout(Duration::from_secs(5), filling)
            .await
            .expect("the waiting frame stops at the withdrawal")
            .expect("the writing task");

        assert!(
            the_refusal_arrives(&writable, &writer, &withdrawn, &mut reader).await,
            "the refusal was written, and not refused for a frame the withdrawal left behind"
        );
    }

    /// A write that is given up while it waits for room, as a bound on an acceptance's write does,
    /// leaves nothing of its frame behind that a later frame would find part written.
    #[cfg_attr(
        windows,
        ignore = "a Windows named pipe does not fill the way this test's own setup needs"
    )]
    #[tokio::test(flavor = "multi_thread")]
    async fn a_write_given_up_while_it_waited_for_room_leaves_the_stream_clean_for_the_next_frame()
    {
        let (_temp, writable, writer, mut reader) = connected().await;
        let withdrawn = Arc::new(Withdrawal::default());
        let filling = tokio::spawn({
            let writable = writable.clone();
            let writer = Arc::clone(&writer);
            let withdrawn = Arc::clone(&withdrawn);
            async move {
                let frame = output_frame(16);
                while write_frame(&writable, &writer, &frame, &withdrawn, true).await {}
            }
        });
        until_a_frame_waits_whole(&writer).await;

        filling.abort();
        assert!(
            filling
                .await
                .expect_err("the task was ended")
                .is_cancelled(),
            "the write was given up while it waited"
        );

        assert!(
            the_refusal_arrives(&writable, &writer, &withdrawn, &mut reader).await,
            "the next frame was written, and not refused for a frame the ended write left behind"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn nothing_protected_is_begun_after_a_withdrawal() {
        // With room in the socket and nothing in flight, a protected frame produced under an
        // authority that has ended is not written at all: the check and the write are one step, so
        // there is no moment between them for the withdrawal to land in.
        let (_temp, writable, writer, mut reader) = connected().await;
        let withdrawn = Arc::new(Withdrawal::default());
        {
            let _sender = writer
                .lock()
                .expect("the connection writer is not poisoned");
            withdrawn.set();
        }
        assert!(
            !write_frame(&writable, &writer, &output_frame(16), &withdrawn, true).await,
            "a withdrawn registration writes nothing"
        );
        assert!(
            !writer
                .lock()
                .expect("the connection writer is not poisoned")
                .is_mid_frame(),
            "and nothing of it reached the socket"
        );
        assert!(
            tokio::time::timeout(
                Duration::from_millis(200),
                reader.read_message::<kr_protocol::envelope::ControlFrame>(),
            )
            .await
            .is_err(),
            "so the peer receives nothing"
        );
    }

    /// A statement's write is bounded whole: one that cannot get the connection's turn before its
    /// deadline is never offered, and, where a peer can hold part of a frame, one the peer has part
    /// of when the deadline passes is reported for the caller to end the connection over.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_bounded_write_reports_what_it_could_not_finish() {
        let (_temp, writable, writer, mut reader) = connected().await;
        let withdrawn = Withdrawal::default();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        assert!(write_within(&writable, &writer, &output_frame(16), &withdrawn, deadline).await);
        let _ = reader
            .read_message::<kr_protocol::envelope::ControlFrame>()
            .await
            .expect("the frame arrives whole");

        {
            let _turn = writable.turn.lock().await;
            let deadline = tokio::time::Instant::now() + Duration::from_millis(200);
            assert!(
                !write_within(&writable, &writer, &output_frame(16), &withdrawn, deadline).await,
                "the turn never came"
            );
        }
        assert!(
            !writer
                .lock()
                .expect("the connection writer is not poisoned")
                .is_mid_frame(),
            "nothing of it went"
        );

        // Larger than the socket holds, with the peer no longer reading. A Unix socket takes what
        // fits and leaves the rest of the frame waiting; a Windows pipe takes each slice whole into
        // a buffer of its own, so there a peer that stops reading never holds part of a frame.
        #[cfg(unix)]
        {
            let deadline = tokio::time::Instant::now() + Duration::from_millis(500);
            assert!(
                !write_within(
                    &writable,
                    &writer,
                    &output_frame(900 * 1024),
                    &withdrawn,
                    deadline
                )
                .await
            );
            assert!(
                writer
                    .lock()
                    .expect("the connection writer is not poisoned")
                    .is_mid_frame(),
                "the peer has part of it, so the caller ends the connection"
            );
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_withdrawn_registration_stops_a_span_that_takes_several_frames() {
        // A span larger than one frame is written as several, and the authority behind it can be
        // withdrawn between any two of them. Stopping the task that writes them is not enough on
        // its own: a task whose frames are all ready writes them without ever yielding to the
        // abort. Each frame therefore passes the withdrawal itself.
        let (_temp, writable, writer, mut reader) = connected().await;
        let (_subscription, replaced) = tokio::sync::oneshot::channel();
        let mut outlet = Outlet {
            writable,
            writer: Arc::clone(&writer),
            withdrawn: Arc::new(Withdrawal::default()),
            replaced,
        };
        let stream_id = StreamId::new("test".to_owned()).expect("a stream identifier");
        let bytes = vec![b'a'; MAX_OUTPUT_EVENT_BYTES * 3];
        let mut sequence = 0_u64;

        outlet.withdrawn.set();
        // Bounded, because the failure this guards against is a writer that goes on writing into a
        // socket nobody is reading: without the boundary the call does not return at all.
        let sent = tokio::time::timeout(
            Duration::from_secs(5),
            send_stream(&mut outlet, &stream_id, &mut sequence, 0, &bytes),
        )
        .await
        .expect("a withdrawn registration stops rather than waiting for a peer");
        assert!(!sent, "a withdrawn registration is delivered nothing");
        assert!(
            !writer
                .lock()
                .expect("the connection writer is not poisoned")
                .is_mid_frame(),
            "and nothing was left half written"
        );
        let nothing = tokio::time::timeout(
            Duration::from_millis(200),
            reader.read_message::<kr_protocol::envelope::ControlFrame>(),
        )
        .await;
        assert!(
            nothing.is_err(),
            "the peer receives no frame of a span whose authority has gone"
        );
    }

    /// An effect owed to the attachment `at` cursors, as a hub would queue it.
    fn owed_bell(at: u64) -> crate::output::OwedEffect {
        crate::output::OwedEffect {
            effect: Arc::new(kr_term::sideeffect::SideEffect {
                kind: kr_term::sideeffect::SideEffectKind::Bell,
                destination: kr_term::sideeffect::SideEffectDestination::HostEvent,
                at,
            }),
            bytes: Arc::new(vec![0x07]),
        }
    }

    /// A hub with one subscriber holding the effects at `cursors`, and the subscriber's stream. The
    /// hub is returned too and the caller keeps it, as a session keeps its hub while a delivery ends:
    /// only the stream's own `close` ends what the delivery reads.
    fn queued_effects(cursors: &[u64]) -> (crate::output::OutputHub, crate::output::OutputStream) {
        let attachment =
            kr_protocol::ids::AttachmentId::new(kr_protocol::scalars::Uuid::from_bytes([3; 16]));
        let mut hub = crate::output::OutputHub::new();
        let stream = hub.subscribe(attachment, 1 << 20, crate::output::Presentation::Direct);
        for cursor in cursors {
            assert_eq!(
                hub.publish_effect(attachment, &owed_bell(*cursor), 0),
                crate::output::EffectOutcome::Queued
            );
        }
        (hub, stream)
    }

    /// Settles a stream within a bound: a settlement that did not close its stream would wait for a
    /// producer that is still alive, and never return.
    async fn settled(
        outlet: &mut Outlet,
        stream_id: &StreamId,
        sequence: &mut u64,
        stream: &mut crate::output::OutputStream,
        opened: bool,
        failed: Option<Arc<kr_term::sideeffect::SideEffect>>,
    ) -> Vec<Arc<kr_term::sideeffect::SideEffect>> {
        tokio::time::timeout(
            Duration::from_secs(5),
            super::settle(outlet, stream_id, sequence, stream, opened, failed),
        )
        .await
        .expect("a settlement closes its stream, so it ends while the hub still holds the producer")
    }

    fn cursors(effects: &[Arc<kr_term::sideeffect::SideEffect>]) -> Vec<u64> {
        effects.iter().map(|effect| effect.at).collect()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_delivery_that_opened_writes_the_effects_it_owes_in_order_even_when_replaced() {
        let (_temp, writable, writer, mut reader) = connected().await;
        let (subscription, replaced) = tokio::sync::oneshot::channel();
        drop(subscription);
        let mut outlet = Outlet {
            writable,
            writer,
            withdrawn: Arc::new(Withdrawal::default()),
            replaced,
        };
        let stream_id = StreamId::new("test".to_owned()).expect("a stream identifier");
        let (_hub, mut stream) = queued_effects(&[4, 9, 12]);
        let mut sequence = 5_u64;
        let abandoned = settled(
            &mut outlet,
            &stream_id,
            &mut sequence,
            &mut stream,
            true,
            None,
        )
        .await;
        assert!(
            abandoned.is_empty(),
            "every effect was written: {abandoned:?}"
        );
        assert_eq!(sequence, 8, "three frames follow the five already written");
        for cursor in [4_u64, 9, 12] {
            let frame = reader
                .read_message::<kr_protocol::envelope::ControlFrame>()
                .await
                .expect("a frame arrives");
            let kr_protocol::envelope::ControlFrame::Notification(notification) = frame else {
                panic!("an effect is a notification: {frame:?}");
            };
            let event: kr_protocol::recovery::OutputEvent =
                notification.payload.to_typed().expect("an output event");
            assert_eq!(
                (event.cursor.get(), event.bytes.as_slice()),
                (cursor, &[0x07][..])
            );
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_delivery_that_wrote_nothing_but_a_gap_records_every_effect_and_writes_none() {
        let (_temp, writable, writer, mut reader) = connected().await;
        let (_subscription, replaced) = tokio::sync::oneshot::channel();
        let mut outlet = Outlet {
            writable,
            writer,
            withdrawn: Arc::new(Withdrawal::default()),
            replaced,
        };
        let stream_id = StreamId::new("test".to_owned()).expect("a stream identifier");
        let (_hub, mut stream) = queued_effects(&[1, 2]);
        let mut sequence = 1_u64;
        let abandoned = settled(
            &mut outlet,
            &stream_id,
            &mut sequence,
            &mut stream,
            false,
            None,
        )
        .await;
        assert_eq!(cursors(&abandoned), vec![1, 2]);
        assert_eq!(sequence, 1, "nothing was written");
        let nothing = tokio::time::timeout(
            Duration::from_millis(200),
            reader.read_message::<kr_protocol::envelope::ControlFrame>(),
        )
        .await;
        assert!(nothing.is_err(), "the peer was sent no frame");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_effect_the_delivery_could_not_write_is_kept_for_settlement_and_never_retried() {
        let (_temp, writable, writer, mut reader) = connected().await;
        let (_subscription, replaced) = tokio::sync::oneshot::channel();
        let mut outlet = Outlet {
            writable,
            writer,
            withdrawn: Arc::new(Withdrawal::default()),
            replaced,
        };
        let stream_id = StreamId::new("test".to_owned()).expect("a stream identifier");
        let (_hub, mut stream) = queued_effects(&[20, 30]);
        let mut sequence = 3_u64;
        let mut failed = None;
        // The connection's authority has been withdrawn before the first frame of the effect.
        outlet.withdrawn.set();
        let sent = super::deliver_effect(
            &mut outlet,
            &stream_id,
            &mut sequence,
            owed_bell(10),
            &mut failed,
        )
        .await;
        assert!(!sent, "the write stopped, so the delivery is ending");
        assert_eq!(
            failed.as_ref().map(|effect| effect.at),
            Some(10),
            "and the effect it was writing is the one it keeps"
        );
        // Settlement writes through an outlet of its own that nothing has withdrawn, so a retry of
        // the failed effect, or a write of the ones behind it, would reach the peer.
        let (_subscription_again, replaced_again) = tokio::sync::oneshot::channel();
        let mut settling = Outlet {
            writable: outlet.writable.clone(),
            writer: Arc::clone(&outlet.writer),
            withdrawn: Arc::new(Withdrawal::default()),
            replaced: replaced_again,
        };
        let abandoned = settled(
            &mut settling,
            &stream_id,
            &mut sequence,
            &mut stream,
            true,
            failed.take(),
        )
        .await;
        assert_eq!(
            cursors(&abandoned),
            vec![10, 20, 30],
            "that effect is recorded first and each one queued behind it after it, once"
        );
        let nothing = tokio::time::timeout(
            Duration::from_millis(200),
            reader.read_message::<kr_protocol::envelope::ControlFrame>(),
        )
        .await;
        assert!(nothing.is_err(), "none of them was sent to the peer");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_effect_the_delivery_wrote_is_not_kept() {
        let (_temp, writable, writer, mut reader) = connected().await;
        let (_subscription, replaced) = tokio::sync::oneshot::channel();
        let mut outlet = Outlet {
            writable,
            writer,
            withdrawn: Arc::new(Withdrawal::default()),
            replaced,
        };
        let stream_id = StreamId::new("test".to_owned()).expect("a stream identifier");
        let mut sequence = 0_u64;
        let mut failed = None;
        let sent = super::deliver_effect(
            &mut outlet,
            &stream_id,
            &mut sequence,
            owed_bell(10),
            &mut failed,
        )
        .await;
        assert!(sent);
        assert!(
            failed.is_none(),
            "an effect that reached the peer is not owed again"
        );
        assert_eq!(sequence, 1);
        reader
            .read_message::<kr_protocol::envelope::ControlFrame>()
            .await
            .expect("the peer received the effect");
    }

    fn a_gap() -> kr_protocol::recovery::HistoryGap {
        kr_protocol::recovery::HistoryGap {
            cause: Some(kr_protocol::recovery::HistoryGapCause::SessionCapacity),
            from_cursor: kr_protocol::scalars::U64::new(1),
            to_cursor: kr_protocol::scalars::U64::new(3),
        }
    }

    fn joined(bytes: &[u8], gap: Option<kr_protocol::recovery::HistoryGap>) -> super::JoinedScreen {
        super::JoinedScreen {
            cursor: 5,
            bytes: bytes.to_vec(),
            gap,
        }
    }

    /// An outlet over a real connection and the peer's reader. The sender is returned too: a delivery
    /// whose sender is dropped has been replaced, and begins no frame.
    async fn an_outlet() -> (
        kr_ipc::testing::TempHost,
        tokio::sync::oneshot::Sender<()>,
        Outlet,
        kr_ipc::framed::FrameReader,
    ) {
        an_outlet_over(connected().await)
    }

    fn an_outlet_over(
        connection: (
            kr_ipc::testing::TempHost,
            Writing,
            Arc<Mutex<kr_ipc::framed::FrameWriter>>,
            kr_ipc::framed::FrameReader,
        ),
    ) -> (
        kr_ipc::testing::TempHost,
        tokio::sync::oneshot::Sender<()>,
        Outlet,
        kr_ipc::framed::FrameReader,
    ) {
        let (temp, writable, writer, reader) = connection;
        let (subscription, replaced) = tokio::sync::oneshot::channel();
        let outlet = Outlet {
            writable,
            writer,
            withdrawn: Arc::new(Withdrawal::default()),
            replaced,
        };
        (temp, subscription, outlet, reader)
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_gap_notice_alone_is_not_the_beginning_of_a_stream_and_a_whole_screen_is() {
        let stream_id = StreamId::new("test".to_owned()).expect("a stream identifier");
        for (bytes, gap, opened, written) in [
            (&b""[..], Some(a_gap()), false, vec!["session.gap"]),
            (&b"a screen"[..], None, true, vec!["session.output"]),
            (
                &b"a screen"[..],
                Some(a_gap()),
                true,
                vec!["session.gap", "session.output"],
            ),
            (&b""[..], None, false, vec![]),
        ] {
            let (_temp, _subscription, mut outlet, mut reader) = an_outlet().await;
            let mut sequence = 0_u64;
            let sent =
                super::open_delivery(&mut outlet, &stream_id, &mut sequence, joined(bytes, gap))
                    .await;
            let what = format!("a screen of {} bytes after {gap:?}", bytes.len());
            assert_eq!(sent, Some(opened), "{what}");
            assert_eq!(sequence, written.len() as u64, "{what}");
            // What the peer was sent, in the order it arrived: the gap notice comes first and the
            // screen follows it at the cursor it was taken at.
            for (position, event) in written.iter().enumerate() {
                let frame = reader
                    .read_message::<kr_protocol::envelope::ControlFrame>()
                    .await
                    .expect("a frame arrives");
                let kr_protocol::envelope::ControlFrame::Notification(notification) = frame else {
                    panic!("an opening frame is a notification: {frame:?}");
                };
                assert_eq!(notification.event_type.as_str(), *event, "{what}");
                assert_eq!(notification.stream_id, stream_id, "{what}");
                assert_eq!(
                    notification.sequence.get(),
                    position as u64,
                    "frames are numbered as they are written: {what}"
                );
                if *event == "session.gap" {
                    let reported: kr_protocol::recovery::HistoryGap =
                        notification.payload.to_typed().expect("a gap");
                    assert_eq!(
                        reported,
                        a_gap(),
                        "the gap says what was lost, and not where the screen was taken: {what}"
                    );
                }
                if *event == "session.output" {
                    let output: kr_protocol::recovery::OutputEvent =
                        notification.payload.to_typed().expect("an output event");
                    assert_eq!(
                        (output.cursor.get(), output.bytes.as_slice()),
                        (5, bytes),
                        "{what}"
                    );
                }
            }
            let nothing = tokio::time::timeout(
                Duration::from_millis(100),
                reader.read_message::<kr_protocol::envelope::ControlFrame>(),
            )
            .await;
            assert!(nothing.is_err(), "no other frame was written: {what}");
        }
    }

    /// Runs a delivery and the peer reading it within a bound, so that a frame lost or a withdrawal
    /// ignored fails the test rather than hanging it.
    async fn bounded<T>(both: impl std::future::Future<Output = T>) -> T {
        tokio::time::timeout(Duration::from_secs(10), both)
            .await
            .expect("the delivery and the peer finish within the bound")
    }

    /// A screen of `chunks` frames, each byte telling which frame it belongs to.
    fn a_large_screen(chunks: usize) -> Vec<u8> {
        (0..chunks)
            .flat_map(|chunk| std::iter::repeat_n(b'a' + chunk as u8, MAX_OUTPUT_EVENT_BYTES))
            .collect()
    }

    async fn read_output(
        reader: &mut kr_ipc::framed::FrameReader,
    ) -> (u64, kr_protocol::recovery::OutputEvent) {
        let frame = reader
            .read_message::<kr_protocol::envelope::ControlFrame>()
            .await
            .expect("a frame arrives");
        let kr_protocol::envelope::ControlFrame::Notification(notification) = frame else {
            panic!("a frame of a screen is a notification: {frame:?}");
        };
        assert_eq!(notification.event_type.as_str(), "session.output");
        (
            notification.sequence.get(),
            notification.payload.to_typed().expect("an output event"),
        )
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_screen_of_several_frames_is_one_screen_at_one_cursor_whose_frames_follow_the_gap() {
        let stream_id = StreamId::new("test".to_owned()).expect("a stream identifier");
        let (_temp, _subscription, mut outlet, mut reader) = an_outlet().await;
        let screen = a_large_screen(3);
        let mut sequence = 0_u64;
        let (sent, read) = bounded(async {
            tokio::join!(
                super::open_delivery(
                    &mut outlet,
                    &stream_id,
                    &mut sequence,
                    joined(&screen, Some(a_gap())),
                ),
                async {
                    let gap = reader
                        .read_message::<kr_protocol::envelope::ControlFrame>()
                        .await
                        .expect("the gap notice arrives");
                    assert!(matches!(
                        gap,
                        kr_protocol::envelope::ControlFrame::Notification(ref notification)
                            if notification.event_type.as_str() == "session.gap"
                    ));
                    let mut read = Vec::new();
                    for _ in 0..3 {
                        read.push(read_output(&mut reader).await);
                    }
                    read
                }
            )
        })
        .await;
        assert_eq!(sent, Some(true), "every frame of the screen was written");
        assert_eq!(sequence, 4);
        for (position, (frame_sequence, output)) in read.iter().enumerate() {
            assert_eq!(*frame_sequence, position as u64 + 1);
            assert_eq!(
                output.cursor.get(),
                5,
                "the frames are parts of one screen at one cursor, not consecutive spans of a stream"
            );
            assert_eq!(
                output.bytes.as_slice(),
                &screen[position * MAX_OUTPUT_EVENT_BYTES..][..MAX_OUTPUT_EVENT_BYTES]
            );
        }
    }

    /// Unix only, because the limit this test sets is a Unix socket's send buffer. On Windows the
    /// pipe's own buffer decides what a connection holds, and a test cannot set it. A delivery
    /// stopped on its first write holds on every platform, and its test is not restricted.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn a_screen_stopped_after_its_first_frame_has_not_been_sent_the_beginning_of_its_stream()
    {
        let stream_id = StreamId::new("test".to_owned()).expect("a stream identifier");
        // The connection asks for a 4 KiB send buffer (the system may double it), far less than the
        // three frames after the first, 768 KiB, so the delivery cannot finish before the peer has
        // read the first and the withdrawal below has stopped it, whatever the host's own default is.
        let send_buffer = 4 * 1024;
        let (_temp, _subscription, mut outlet, mut reader) =
            an_outlet_over(connected_with(Some(send_buffer)).await);
        let screen = a_large_screen(4);
        let withdrawn = Arc::clone(&outlet.withdrawn);
        let mut sequence = 0_u64;
        let (sent, first) = bounded(async {
            tokio::join!(
                super::open_delivery(
                    &mut outlet,
                    &stream_id,
                    &mut sequence,
                    joined(&screen, None)
                ),
                async {
                    let first = read_output(&mut reader).await;
                    withdrawn.set();
                    first
                }
            )
        })
        .await;
        assert_eq!(first.0, 0);
        assert_eq!(
            first.1.bytes.as_slice(),
            &screen[..MAX_OUTPUT_EVENT_BYTES],
            "the first frame of the screen reached the peer"
        );
        assert_eq!(
            sent, None,
            "and the delivery stopped part way, which is not the beginning of a stream"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_delivery_stopped_while_it_opens_has_not_been_sent_the_beginning_of_its_stream() {
        let stream_id = StreamId::new("test".to_owned()).expect("a stream identifier");
        let (_temp, _subscription, mut outlet, mut reader) = an_outlet().await;
        let mut sequence = 0_u64;
        outlet.withdrawn.set();
        assert_eq!(
            super::open_delivery(
                &mut outlet,
                &stream_id,
                &mut sequence,
                joined(b"a screen", Some(a_gap())),
            )
            .await,
            None,
            "the first write stopped"
        );
        let nothing = tokio::time::timeout(
            Duration::from_millis(200),
            reader.read_message::<kr_protocol::envelope::ControlFrame>(),
        )
        .await;
        assert!(nothing.is_err(), "and nothing reached the peer");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn effects_owed_to_a_delivery_that_opened_with_a_gap_alone_are_recorded_and_none_written()
    {
        // The two halves of one delivery, joined: what the opening reports is what settlement acts
        // on, so a delivery that wrote only the gap notice before it was replaced writes no effect.
        let stream_id = StreamId::new("test".to_owned()).expect("a stream identifier");
        let (_temp, _subscription, mut outlet, mut reader) = an_outlet().await;
        let (_hub, mut stream) = queued_effects(&[7, 8]);
        let mut sequence = 0_u64;
        let opened = super::open_delivery(
            &mut outlet,
            &stream_id,
            &mut sequence,
            joined(b"", Some(a_gap())),
        )
        .await
        .expect("the gap notice was written");
        let abandoned = settled(
            &mut outlet,
            &stream_id,
            &mut sequence,
            &mut stream,
            opened,
            None,
        )
        .await;
        assert_eq!(cursors(&abandoned), vec![7, 8]);
        assert_eq!(sequence, 1, "only the gap notice was written");
        reader
            .read_message::<kr_protocol::envelope::ControlFrame>()
            .await
            .expect("the gap notice arrives");
        let nothing = tokio::time::timeout(
            Duration::from_millis(200),
            reader.read_message::<kr_protocol::envelope::ControlFrame>(),
        )
        .await;
        assert!(nothing.is_err(), "and no effect follows it");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_effect_published_to_a_closed_stream_is_refused_and_what_was_queued_is_kept() {
        let attachment =
            kr_protocol::ids::AttachmentId::new(kr_protocol::scalars::Uuid::from_bytes([4; 16]));
        let mut hub = crate::output::OutputHub::new();
        let mut stream = hub.subscribe(attachment, 1 << 20, crate::output::Presentation::Direct);
        assert_eq!(
            hub.publish_effect(attachment, &owed_bell(1), 0),
            crate::output::EffectOutcome::Queued
        );
        stream.close();
        assert_eq!(
            hub.publish_effect(attachment, &owed_bell(2), 0),
            crate::output::EffectOutcome::Refused,
            "the producer learns that nobody is reading"
        );
        assert!(matches!(
            stream.recv().await,
            Some(OutputDelivery::Effect(owed)) if owed.effect.at == 1
        ));
        assert!(stream.recv().await.is_none(), "and the stream then ends");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_closed_stream_ends_once_it_is_read_even_while_its_hub_still_holds_the_producer() {
        let attachment =
            kr_protocol::ids::AttachmentId::new(kr_protocol::scalars::Uuid::from_bytes([5; 16]));
        let mut hub = crate::output::OutputHub::new();
        let mut stream = hub.subscribe(attachment, 1 << 20, crate::output::Presentation::Direct);
        for cursor in [1, 2] {
            assert_eq!(
                hub.publish_effect(attachment, &owed_bell(cursor), 0),
                crate::output::EffectOutcome::Queued
            );
        }
        stream.close();
        // The hub is still in scope and still holds the producer's end: only the close ends the
        // stream, so a settlement that read until the producer was dropped would wait here for good.
        let drained = tokio::time::timeout(Duration::from_secs(5), async {
            let mut read = Vec::new();
            while let Some(delivery) = stream.recv().await {
                if let OutputDelivery::Effect(owed) = delivery {
                    read.push(owed.effect.at);
                }
            }
            read
        })
        .await
        .expect("a closed stream ends when what was queued has been read");
        assert_eq!(drained, vec![1, 2], "in the order they were queued");
        drop(hub);
    }

    /// The journal keeps what a detach was going to do, never the capability that asked for it.
    ///
    /// A line's capability is the caller proving it may ask, like a question's caller token, and
    /// section 11 keeps such a secret out of every durable record. The intent is what a recovering
    /// worker reads, and it is written to the journal and its write-ahead log; a token left in it
    /// would outlive the line it was minted for by as long as the journal is kept.
    #[test]
    fn a_detachs_recorded_intent_carries_no_line_capability() {
        use kr_protocol::attachment::SessionDetachParams;
        use kr_protocol::envelope::{ActionTarget, MutationRequest, ParamsValue};
        use kr_protocol::ids::{
            ActionId, ActionWindowId, EnvironmentId, RequestId, SessionEpoch, SessionId,
        };
        use kr_protocol::method::{Method, MethodVersion};
        use kr_protocol::scalars::{DurationMs, Nullable, Uuid};

        let params = SessionDetachParams {
            attachment_id: Nullable::null(),
            line_token: Nullable::some("a-line-capability".to_owned()),
            after_input: None,
            fenced_report: false,
        };
        let mutation = MutationRequest {
            request_id: RequestId::new(1),
            method: Method::SessionDetach.into(),
            method_version: MethodVersion::V1,
            action_id: ActionId::new(Uuid::from_bytes([0xAC; 16])),
            grant_id: Nullable::null(),
            target: ActionTarget {
                environment_id: EnvironmentId::new(Uuid::from_bytes([0xE0; 16])),
                session_id: Nullable::some(SessionId::new(Uuid::from_bytes([0x5E; 16]))),
                session_epoch: Nullable::some(SessionEpoch::V1),
                application_instance_id: Nullable::null(),
                agent_binding_revision: Nullable::null(),
            },
            expected: ParamsValue::empty(),
            action_window_id: ActionWindowId::new("host-issued-window-id".to_owned())
                .expect("a window name"),
            requested_ttl_ms: DurationMs::new(5_000),
            params: ParamsValue::from_typed(&params).expect("encodes"),
        };

        let intent = super::WorkerService::intent_of(&mutation, Method::SessionDetach)
            .expect("the intent is encoded");
        let recorded: MutationRequest =
            kr_cbor::from_canonical_slice(&intent, &kr_cbor::Limits::default())
                .expect("the intent reads back");
        let recorded: SessionDetachParams = recorded.params.to_typed().expect("decodes");
        assert!(
            !recorded.line_token.is_present(),
            "the capability is not in the durable record"
        );
        assert!(
            !intent
                .windows(b"a-line-capability".len())
                .any(|window| window == b"a-line-capability"),
            "and its bytes are nowhere in it"
        );
    }
}
