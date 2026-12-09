//! The client session: requests, receipts, events and the connection's freshness resource.
//!
//! One task reads the control stream and routes what arrives: a response to whoever is waiting on
//! that request identifier, a receipt to the receipt tracker, a notification to the event
//! subscribers, and a connection event to the session's own state. Everything a caller does goes
//! through [`Session`], which owns the bookkeeping the protocol requires:
//!
//! * the method registry decides the shape of a call, so a read cannot be submitted as a mutation
//!   and a mutation cannot be submitted without the freshness its entry demands;
//! * `action_id` is a fresh UUIDv4 the client generates, and it is recorded *before* the request is
//!   sent, so a connection that fails before the receipt arrives still leaves the client able to
//!   name the action whose outcome is uncertain;
//! * the outstanding-mutation bound is the one the connection negotiated, and a cancelled call
//!   returns its place in that bound rather than spending it;
//! * the current action window is whatever the host last issued, and the host renews it on the live
//!   connection without being asked.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use kr_protocol::authority::{EffectClass, FreshnessRequirement};
use kr_protocol::envelope::{
    ActionTarget, ControlEvent, ControlFrame, MutationRequest, Notification, Outcome, ParamsValue,
    Request, Response,
};
use kr_protocol::error::ErrorCode;
use kr_protocol::hello::ActionWindow;
use kr_protocol::ids::{ActionId, GrantId, RequestId, SessionId, StreamId};
use kr_protocol::launch_commands::{ShellLaunchCommandsListParams, ShellLaunchCommandsListResult};
use kr_protocol::method::Method;
use kr_protocol::organisation::{OrganisationListParams, OrganisationListResult};
use kr_protocol::receipt::{ActionReadParams, ActionReadResult, Receipt};
use kr_protocol::root::{ShellLaunchSurfaceParams, ShellLaunchSurfaceResult};
use kr_protocol::scalars::{DurationMs, Nullable};
use kr_protocol::session::{SessionReadParams, SessionReadResult};
use kr_protocol::transfer::{SessionImagesParams, SessionImagesResult};
use serde::Serialize;
use tokio::sync::{Mutex, broadcast, oneshot};

use crate::cursors::{Delivery, ReceiptTracker, StreamCursors};
use crate::error::{ClientError, HostWord, Result};
use crate::ordered::Ended;
use crate::retry::{Attempts, Failure, Recovery, RequestClass};
use crate::transport::{ControlTransport, Reach, SendOutcome};

/// How many events the session buffers for each subscriber.
///
/// A subscriber that falls this far behind is told so rather than being waited for: section 9 says
/// a slow client receives a resynchronisation requirement and cannot hold the host's loop.
pub const EVENT_BUFFER: usize = 1024;

/// What the host answered one request with.
#[derive(Clone)]
enum Answer {
    /// A read's response.
    Response(Response),
    /// A mutation's receipt.
    Receipt(Box<Receipt>),
}

impl std::fmt::Debug for Answer {
    /// Which kind of answer it is and, for a receipt, the action and its state; never a result.
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Response(_) => formatter.write_str("Response(..)"),
            Self::Receipt(receipt) => formatter
                .debug_struct("Receipt")
                .field("action_id", &receipt.action_id)
                .field("state", &receipt.state)
                .finish_non_exhaustive(),
        }
    }
}

/// What a read of a session's launch surface came to.
#[derive(Clone, PartialEq, Eq)]
pub enum LaunchSurfaceRead {
    /// The host served the read.
    Served(ShellLaunchSurfaceResult),
    /// The host does not serve the read: it is of a release that does not, or its session's worker
    /// is.
    NotServed,
}

impl std::fmt::Debug for LaunchSurfaceRead {
    /// Whether the host served the read, and never what it answered: the answer names the agents
    /// the host offers.
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Served(_) => formatter.write_str("Served(..)"),
            Self::NotServed => formatter.write_str("NotServed"),
        }
    }
}

/// What a read of a session's image list came to.
#[derive(Clone, PartialEq, Eq)]
pub enum SessionImagesRead {
    /// The host served one page of the list.
    Served(SessionImagesResult),
    /// The host is of a release that does not list a session's images.
    NotServed,
}

impl std::fmt::Debug for SessionImagesRead {
    /// Whether the host served the read, and never what it answered: a page holds thumbnails of
    /// the person's pictures.
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Served(_) => formatter.write_str("Served(..)"),
            Self::NotServed => formatter.write_str("NotServed"),
        }
    }
}

/// What a read of the host's saved launch commands came to.
#[derive(Clone, PartialEq, Eq)]
pub enum LaunchCommandsRead {
    /// The host served the read.
    Served(ShellLaunchCommandsListResult),
    /// The host does not serve the read: it is of a release that does not.
    NotServed,
    /// The host refused the read for a right this connection does not hold. It is no sign that
    /// the host is old.
    Refused,
}

impl std::fmt::Debug for LaunchCommandsRead {
    /// Whether the host served the read, and never what it answered: the answer holds the
    /// commands, which may name a secret.
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Served(_) => formatter.write_str("Served(..)"),
            Self::NotServed => formatter.write_str("NotServed"),
            Self::Refused => formatter.write_str("Refused"),
        }
    }
}

/// How the host settled one mutation.
///
/// Section 23 gives a mutation two kinds of answer and they mean different things. A response
/// correlates the request and carries the method's own result, which is what a caller needs to go
/// on with: the attachment a `session.attach` allocated, the lease a `input.acquire` took. A
/// receipt carries the action's durable execution state, which is what a caller asks about when it
/// does not know whether its action happened. A host sends whichever it has; this names which
/// arrived rather than making a caller guess.
#[derive(Clone)]
pub enum Settled {
    /// The host answered with the method's own result.
    Result(ParamsValue),
    /// The host answered with a receipt for the action.
    Receipt(Box<Receipt>),
}

impl std::fmt::Debug for Settled {
    /// Which kind of settlement it is and, for a receipt, the action and its state; never a result.
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Result(_) => formatter.write_str("Result(..)"),
            Self::Receipt(receipt) => formatter
                .debug_struct("Receipt")
                .field("action_id", &receipt.action_id)
                .field("state", &receipt.state)
                .finish_non_exhaustive(),
        }
    }
}

impl Settled {
    /// Returns the receipt, when the host answered with one.
    #[must_use]
    pub fn receipt(&self) -> Option<&Receipt> {
        match self {
            Self::Receipt(receipt) => Some(receipt),
            Self::Result(_) => None,
        }
    }

    /// Returns the method's result, when the host answered with one.
    #[must_use]
    pub const fn result(&self) -> Option<&ParamsValue> {
        match self {
            Self::Result(value) => Some(value),
            Self::Receipt(_) => None,
        }
    }

    /// Parses the method's result.
    ///
    /// # Errors
    ///
    /// Returns [`ClientError::Cbor`] when the result is not this type, and
    /// [`ClientError::Host`] when the host answered with a receipt instead of a result: an action
    /// whose receipt is all the host had has produced no result to parse.
    pub fn to_typed<R>(&self) -> Result<R>
    where
        R: kr_protocol::wire::WireMessage,
    {
        match self {
            Self::Result(value) => Ok(value.to_typed()?),
            Self::Receipt(receipt) => Err(ClientError::refusal(
                kr_protocol::error::ErrorCode::OutcomeUnknown,
                crate::shown!(
                    "action {} is {} and has no result yet",
                    receipt.action_id,
                    receipt.state.as_str()
                ),
            )),
        }
    }
}

/// Whom this connection owes an answer, and whether it can still give one.
///
/// The map and the ended flag are one thing under one synchronous lock. With two, a request could
/// be registered after the reader stopped and wait for an answer that is never coming; and a
/// waiter's destructor could not remove its own entry, because a destructor cannot await.
#[derive(Default)]
struct Waiters {
    pending: HashMap<RequestId, oneshot::Sender<Answer>>,
    ended: bool,
    /// What the host refused the connection with, when it did: the session ended with it.
    refusal: Option<kr_protocol::error::ProtocolError>,
}

impl std::fmt::Debug for Waiters {
    /// Whether the host refused the connection, and no more: its words arrived from the host and
    /// are not printed.
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Waiters")
            .field("pending", &self.pending.len())
            .field("ended", &self.ended)
            .field("refused", &self.refusal.is_some())
            .finish()
    }
}

/// One mutation this client sent and has not seen settled.
///
/// The identifier alone is not enough to act on: a person asking what happened needs to know which
/// intent is uncertain, and two cancelled calls leave two identifiers that would otherwise be
/// indistinguishable. The record is what a reconnect carries. It does not change, except that the book
/// marks an action the host refused for now ([`SubmittedAction::refused_for_now`]).
#[derive(Clone, PartialEq, Eq)]
pub struct SubmittedAction {
    /// The durable operation identity.
    pub action_id: ActionId,
    /// The method it asked for.
    pub method: Method,
    /// The exact subject it named.
    pub target: ActionTarget,
    /// The parameters it carried.
    ///
    /// Two calls of the same method on the same subject differ only here — two renames of one
    /// session to two labels, say — so without this a caller could not tell which of its own
    /// uncertain actions is which.
    pub params: ParamsValue,
    /// The request it was sent as, which correlates the host's answer.
    pub request_id: RequestId,
    /// Whether the caller settles this action, and no answer does.
    ///
    /// An action sent through [`Session::send`] or [`Session::repeat`] is one whose caller keeps
    /// its own record of the attempt, and stays unresolved here until the caller says what the
    /// answer came to ([`Session::settle`]), whatever the answer was: a refusal of any code is not
    /// a decision about an action whose outcome is being asked after.
    pub held: bool,
    /// Whether the host last refused this action for now, with a transient code. Only an action
    /// its caller does not hold is marked.
    ///
    /// The host performed nothing of it, so the caller may send it again under this identifier
    /// (`Session::mutate_continuing`), and the host performs an identifier at most once. A
    /// service that keeps the refusals it decides answers the same refusal again. Only the newest
    /// 64 such actions stay on the book, and they do not count toward [`MAX_UNRESOLVED_ACTIONS`]
    /// until a send under the identifier counts again.
    pub refused_for_now: bool,
}

crate::debug_fields!(SubmittedAction {
    action_id,
    method,
    request_id,
    held,
    refused_for_now
});

/// Whose identity a mutation is submitted under.
///
/// A first submission is a new intent and takes a new identifier. A continuation answers a demand
/// the host made about one action it has already settled by asking, and so has to carry that
/// action's own identifier: the host bound its demand to it, and anything else is a request it
/// never made.
#[derive(Clone, Copy, Debug)]
enum Continuation {
    /// A new intent.
    None,
    /// The action a host asked about, and whose answer this is.
    #[cfg_attr(
        not(any(test, feature = "testing")),
        expect(dead_code, reason = "built only by the call that continues an action")
    )]
    Of(ActionId),
}

impl Continuation {
    /// The identifier this submission goes out under.
    fn action_id(self) -> Result<ActionId> {
        match self {
            Self::None => Ok(ActionId::new(kr_transport::random::fresh_uuid_v4()?)),
            Self::Of(action_id) => Ok(action_id),
        }
    }

    /// Whether this submission reuses an identifier rather than minting one.
    const fn is_continuation(self) -> bool {
        matches!(self, Self::Of(_))
    }
}

/// A mutation built and not yet sent: the request, exactly, the connection it was built on, and the
/// host and actor it is for.
///
/// It is what a client keeps to ask the host again about an action whose answer it lost. The
/// request is kept whole, window included, because the host's record of an action is keyed by what
/// the action was, and a request composed anew under a later window is a different request for the
/// same action, which the host refuses. The host keys that record by the actor that sent the
/// request too, so a repeat is sent only to the host, and as the actor, it was composed for. It
/// never prints the request.
#[derive(Clone, PartialEq, Eq)]
pub struct ComposedMutation {
    request: MutationRequest,
    /// The session that composed it, none for one read back from a record kept across a restart.
    composed_on: Option<u64>,
    /// The host and actor it was composed for, none when the transport could not say.
    reach: Option<Reach>,
    window_issued_at_ms: u64,
    window_valid_for_ms: u64,
}

crate::debug_fields!(ComposedMutation {
    composed_on,
    window_issued_at_ms,
    window_valid_for_ms
});

impl ComposedMutation {
    /// A composed mutation read back from a record a client kept, for a connection that did not
    /// compose it. It can be repeated and never sent first, and not at all by a connection whose
    /// host and actor are not `reach`.
    ///
    /// Whether a connection issued the window it carries is decided by the window, so a restored
    /// request is not repeated on the connection that was issued it either.
    #[must_use]
    pub const fn restored(
        request: MutationRequest,
        window_issued_at_ms: u64,
        window_valid_for_ms: u64,
        reach: Option<Reach>,
    ) -> Self {
        Self {
            request,
            composed_on: None,
            reach,
            window_issued_at_ms,
            window_valid_for_ms,
        }
    }

    /// The request, for a client to keep.
    #[must_use]
    pub const fn request(&self) -> &MutationRequest {
        &self.request
    }

    /// The action the request carries.
    #[must_use]
    pub const fn action_id(&self) -> ActionId {
        self.request.action_id
    }

    /// The host and actor the request is for, for a client to keep.
    #[must_use]
    pub const fn reach(&self) -> Option<&Reach> {
        self.reach.as_ref()
    }

    /// When the host issued the window the request carries, in UTC milliseconds.
    #[must_use]
    pub const fn window_issued_at_ms(&self) -> u64 {
        self.window_issued_at_ms
    }

    /// How long the host said that window stays valid, in milliseconds.
    #[must_use]
    pub const fn window_valid_for_ms(&self) -> u64 {
        self.window_valid_for_ms
    }
}

/// A mutation exactly as it went out, window included.
///
/// The host keys its record of an action by the request, and the same request under a later window
/// is a different one. It is what an action the host refused for now is sent again as. It never
/// prints the request.
#[derive(Clone, PartialEq, Eq)]
struct SentRequest(MutationRequest);

crate::debug_fields!(SentRequest {});

/// What this client knows about its own mutations.
///
/// `correlations` is what lets the reader settle an action whose caller has gone: a correlated
/// answer names a request, and only this map knows which action that request carried.
#[derive(Clone, Debug, Default)]
struct Outcomes {
    receipts: ReceiptTracker,
    submitted: BTreeMap<ActionId, SubmittedAction>,
    correlations: HashMap<RequestId, ActionId>,
    /// The actions its caller does not hold that the host last refused for now, oldest first. They
    /// stay in `submitted`, and this is what bounds them.
    refused_for_now: VecDeque<ActionId>,
    /// The request each action its caller does not hold went out as. It goes when the host's
    /// answer settles the action or leaves it unresolved, and only an action refused for now keeps
    /// it for good. A send that gets no answer keeps it until the action is settled, within the
    /// bound on the book.
    sent: BTreeMap<ActionId, SentRequest>,
}

impl Outcomes {
    /// Settles the action one correlated answer belongs to, if it is still pending.
    ///
    /// An action its caller holds ([`SubmittedAction::held`]) stays: only the caller settles it.
    fn settle(&mut self, request_id: RequestId) {
        if let Some(action_id) = self.correlations.remove(&request_id)
            && !self
                .submitted
                .get(&action_id)
                .is_some_and(|action| action.held)
        {
            self.forget(action_id);
        }
    }

    /// Leaves the action one correlated answer belongs to on the book, as the host refused it for
    /// now: nothing took effect, and the same send may be tried again and may yet land.
    ///
    /// An action its caller does not hold is not listed for ever on this account. The host recorded
    /// nothing of it, so past [`MAX_REFUSED_FOR_NOW`] the oldest of them leaves the book, and a
    /// client that keeps refusing for now cannot fill the book with them.
    fn refuse_for_now(&mut self, request_id: RequestId) {
        let Some(action_id) = self.correlations.remove(&request_id) else {
            return;
        };
        let Some(action) = self
            .submitted
            .get_mut(&action_id)
            .filter(|action| !action.held)
        else {
            return;
        };
        action.refused_for_now = true;
        self.refused_for_now.retain(|listed| *listed != action_id);
        self.refused_for_now.push_back(action_id);
        while self.refused_for_now.len() > MAX_REFUSED_FOR_NOW {
            if let Some(oldest) = self.refused_for_now.pop_front() {
                self.forget(oldest);
            }
        }
    }

    /// Leaves the action one correlated answer belongs to on the book, neither settled nor marked:
    /// the host could not say what became of it, or accepted it and has not finished. The action is
    /// not sent again under its identifier, so the request it went out as is not kept.
    fn leave_unresolved(&mut self, request_id: RequestId) {
        if let Some(action_id) = self.correlations.remove(&request_id) {
            self.sent.remove(&action_id);
        }
    }

    /// The request an action the host refused for now went out as, when `asked` is the same send
    /// again: the same in everything but the window and the request identifier it carries now.
    ///
    /// A send again goes out as it first did. Composed anew it would carry the window the host has
    /// issued since, and a host that recorded the action under the request would take it for
    /// another request under the same identifier and refuse it. A request that differs in anything
    /// else, the evidence a host asked for, say, is another send and goes out as composed.
    fn sent_before(&self, asked: &MutationRequest) -> Option<MutationRequest> {
        let marked = self
            .submitted
            .get(&asked.action_id)
            .is_some_and(|action| action.refused_for_now);
        let SentRequest(sent) = self.sent.get(&asked.action_id).filter(|_| marked)?;
        let mut same = asked.clone();
        same.action_window_id = sent.action_window_id.clone();
        same.request_id = sent.request_id;
        (same == *sent).then(|| MutationRequest {
            request_id: asked.request_id,
            ..sent.clone()
        })
    }

    /// Takes one action off the book.
    fn forget(&mut self, action_id: ActionId) {
        self.submitted.remove(&action_id);
        self.sent.remove(&action_id);
        self.refused_for_now.retain(|listed| *listed != action_id);
    }

    /// Settles one action by the caller's word, whatever its answer was.
    fn settle_action(&mut self, action_id: ActionId) {
        self.forget(action_id);
        self.correlations.retain(|_, held| *held != action_id);
    }

    /// Refuses to reuse an identifier that still stands for something this client must report.
    ///
    /// Two records would otherwise share one identifier: the intent already submitted and the one
    /// arriving now. The book holds one record per action, so the first would be lost, and both
    /// requests would stay correlated to the same action, so whichever answered first would settle
    /// the other's submission as well. The book is how this client asks the host about an action,
    /// and an action whose outcome is unknown or whose receipt has not finished is exactly one it
    /// must still be able to ask about.
    fn refuse_replacement(&self, action_id: ActionId) -> Result<()> {
        // An action the host refused for now stays the client's to send again under its own
        // identifier: it is what the next send of it replaces.
        let unknown = self
            .submitted
            .get(&action_id)
            .is_some_and(|action| !action.refused_for_now);
        let receipted = self.receipts.get(&action_id).is_some();
        if unknown || receipted {
            return Err(ClientError::refusal(
                kr_protocol::error::ErrorCode::InvalidArgument,
                crate::shown::Shown::said(
                    "that action is one this client is still accounting for, so it cannot carry \
                 another request",
                ),
            ));
        }
        Ok(())
    }

    /// Records one submission and the request it went out as, or refuses when too many are already
    /// unresolved. An action its caller holds keeps no request here: the caller has it.
    fn submit(&mut self, action: SubmittedAction, sent: Option<SentRequest>) -> Result<()> {
        // The actions the host refused for now are let go past their own bound, so they are not
        // the ones that fill the book.
        let unresolved = self
            .submitted
            .len()
            .saturating_sub(self.refused_for_now.len());
        let counted = self
            .submitted
            .get(&action.action_id)
            .is_some_and(|held| !held.refused_for_now);
        if unresolved >= MAX_UNRESOLVED_ACTIONS && !counted {
            return Err(ClientError::TooManyUnresolvedActions {
                limit: MAX_UNRESOLVED_ACTIONS,
            });
        }
        self.correlations
            .insert(action.request_id, action.action_id);
        self.refused_for_now
            .retain(|listed| *listed != action.action_id);
        if let Some(sent) = sent {
            self.sent.insert(action.action_id, sent);
        } else {
            self.sent.remove(&action.action_id);
        }
        self.submitted.insert(action.action_id, action);
        Ok(())
    }
}

/// How many of this client's actions may be unresolved at once.
///
/// An unresolved action is one whose outcome this client has not seen settled, and it keeps one so
/// that it can ask the host what became of it. The bound is what stops "keep every one" becoming
/// "grow for ever". A client reaches it through
/// accepted actions whose receipts have not settled as much as through a host it cannot reach, and
/// either way submitting more would only add to the pile. A caller that knows an outcome is final
/// frees its place with [`Session::settle`]. The actions the host refused for now
/// ([`SubmittedAction::refused_for_now`]) are not among those, and have a bound of their own.
pub const MAX_UNRESOLVED_ACTIONS: usize = 1024;

/// How many of the actions the host refused for now stay on the book beside the ones it could not
/// establish. The host recorded nothing of them, so the oldest are let go past this.
const MAX_REFUSED_FOR_NOW: usize = 64;

/// An action window the host issued to a connection, and when this client received it.
///
/// A window's age is counted from when it arrived and not from the host's clock, which this client
/// cannot see: the host issues a window for a stated validity and renews it when half of that has
/// passed.
#[derive(Clone)]
pub(crate) struct Issued {
    pub(crate) window: ActionWindow,
    pub(crate) received_at: tokio::time::Instant,
}

impl Issued {
    /// How long the host said the window stands, from when it was issued.
    pub(crate) fn validity(&self) -> std::time::Duration {
        std::time::Duration::from_millis(self.window.valid_for_ms.get())
    }
}

/// What a lane that sends an upload's chunks on a data stream takes from the session: the windows
/// its reader receives, the counter request identifiers come from, and the transport.
///
/// A data stream runs under its connection's registration, grant, scope and windows, so the window
/// a chunk carries is the one the control stream's reader last delivered, and a request identifier
/// has to be unique among all the connection's, which the session's counter makes it.
#[derive(Clone)]
pub(crate) struct LaneSupport {
    pub(crate) windows: tokio::sync::watch::Receiver<Issued>,
    pub(crate) requests: Arc<AtomicU64>,
    pub(crate) transport: Arc<dyn ControlTransport>,
    pub(crate) connection: ConnectionWatch,
    pub(crate) local: LocalInput,
}

/// The answer to a request whose frame is already on the connection: it resolves when the host
/// answers, or when the connection ends.
pub type Answering = std::pin::Pin<Box<dyn std::future::Future<Output = Result<Settled>> + Send>>;

/// What a lane learns of its session's connection: that it has ended, and what the host refused it
/// with when it was the host that ended it.
#[derive(Clone)]
pub(crate) struct ConnectionWatch {
    state: Arc<SessionState>,
}

impl ConnectionWatch {
    /// Resolves once the connection has ended, at once when it already has.
    pub(crate) async fn ended(&self) {
        let mut ended = self.state.ended.subscribe();
        let _ = ended.wait_for(|ended| *ended).await;
    }

    /// Whether the connection has ended and what the host refused it with when it did, read
    /// together: the refusal is recorded before the end, and two reads could see one without the
    /// other.
    pub(crate) fn state(&self) -> (bool, Option<kr_protocol::error::ProtocolError>) {
        let waiters = self.state.waiters();
        (waiters.ended, waiters.refusal.clone())
    }
}

/// Writes raw input as ordered `input.write` requests on the session's own connection, which is how
/// a lane reaches a host on this machine: the connection that attached carries the typing, and the
/// host answers each request in the order it read them.
///
/// Raw input is the one write that is not a mutation. It is an ordered stream keyed by lease epoch
/// and sequence, with no durable de-duplication and nothing replayed on reconnection, so it carries
/// no action identifier and receives no receipt: the host's answer is the acknowledgement.
#[derive(Clone)]
pub(crate) struct LocalInput {
    transport: Arc<dyn ControlTransport>,
    state: Arc<SessionState>,
    next_request_id: Arc<AtomicU64>,
}

impl LocalInput {
    /// Whether a frame can still be written on the connection, read at once as a call's admission
    /// reads it. A connection that has lost its writing side stands, and the session's record has
    /// no end until the read loop reaches the peer's end.
    pub(crate) fn can_send(&self) -> bool {
        self.transport.can_send()
    }

    /// Writes one ordered batch of raw input and waits for the host's answer.
    ///
    /// # Errors
    ///
    /// Returns the host's refusal, including the lease refusal when the attachment no longer holds
    /// input, and the failure of the connection when it ended.
    pub(crate) async fn write(
        &self,
        params: &kr_protocol::input::InputWriteParams,
    ) -> Result<kr_protocol::input::InputWriteResult> {
        let entry = Method::InputWrite.entry();
        debug_assert!(
            entry.idempotency == kr_protocol::authority::IdempotencyBehaviour::OrderedStream,
            "input is written as an ordered stream"
        );
        let request_id = RequestId::new(self.next_request_id.fetch_add(1, Ordering::AcqRel));
        let waiter = register(&*self.transport, &self.state, request_id)?;
        let request = Request {
            request_id,
            method: Method::InputWrite.into(),
            method_version: entry.version,
            params: ParamsValue::from_typed(params)?,
        };
        // A write that fails after the host refused the connection is answered as the calls that
        // were waiting are: the waiter holds the refusal, and the host decided nothing else.
        if let Err(error) = self.transport.send(&ControlFrame::Request(request)).await
            && self.state.waiters().refusal.is_none()
        {
            return Err(error);
        }
        match waiter.wait().await? {
            Answer::Response(response) => match response.outcome {
                Outcome::Ok(value) => Ok(value.to_typed()?),
                Outcome::Error(error) => Err(ClientError::from(error)),
            },
            Answer::Receipt(_) => Err(ClientError::refusal(
                kr_protocol::error::ErrorCode::InvalidArgument,
                crate::shown::Shown::said("raw input is an ordered stream and receives no receipt"),
            )),
        }
    }
}

/// Registers a request, so that the reader hands the answer to the call that waits for it.
///
/// This is where every call is admitted, and it reads the transport as well as the session: a
/// connection that has lost its writing side has not ended in the session's record until the read
/// loop has read to the peer's end, and a call that is registered in that time is refused by the
/// transport before a byte of it goes and then answered as not known. A call that is refused here
/// is answered as the session answers for an ended connection, and nothing of it is recorded. The
/// transport is read with no wait, before the session's lock is taken.
fn register(
    transport: &dyn ControlTransport,
    state: &Arc<SessionState>,
    request_id: RequestId,
) -> Result<Waiter> {
    let can_send = transport.can_send();
    let mut waiters = state.waiters();
    if waiters.ended || !can_send {
        return Err(waiters
            .refusal
            .clone()
            .map_or(ClientError::ConnectionEnded, ClientError::Host));
    }
    let (sender, receiver) = oneshot::channel();
    waiters.pending.insert(request_id, sender);
    drop(waiters);
    Ok(Waiter {
        state: Arc::clone(state),
        request_id,
        receiver: Some(receiver),
    })
}

/// The shared state of one connection.
struct SessionState {
    waiters: std::sync::Mutex<Waiters>,
    /// The window the host last issued, which the reader replaces as each renewal arrives. A holder
    /// that waits for the next renewal waits on this.
    action_window: tokio::sync::watch::Sender<Issued>,
    /// Every action window the host issued to this connection, the current one included. A window
    /// admits a request on the connection it was issued to and on no other, so a request carrying
    /// one of these is one this connection could admit.
    issued_windows: std::sync::Mutex<Vec<kr_protocol::ids::ActionWindowId>>,
    cursors: Mutex<StreamCursors>,
    /// What each action's receipt last said, and which actions were sent without a settled outcome.
    ///
    /// One lock, because a reconnect copies both and a receipt moves an action from one to the
    /// other. Two locks would let a snapshot fall between the two writes and carry neither.
    outcomes: Mutex<Outcomes>,
    events: broadcast::Sender<Notification>,
    /// True once the connection has ended, which a holder of the session may wait for.
    ended: tokio::sync::watch::Sender<bool>,
    /// Raised each time the host answers a request on the connection with a word that
    /// [`suggests_withdrawal`] reads, except a read sent with [`Session::read_unsignalled`].
    in_doubt: tokio::sync::Notify,
    /// The requests whose refusal is not raised: those a holder asks to learn whether the host
    /// withdrew the connection, whose refusal is its answer and not a new question.
    unsignalled: std::sync::Mutex<std::collections::BTreeSet<RequestId>>,
    outstanding: AtomicU64,
    max_outstanding: u64,
}

crate::debug_fields!(SessionState {
    outstanding,
    max_outstanding
});

impl SessionState {
    /// Ends the session, waking every waiter.
    ///
    /// A waiter that is dropped rather than answered resolves as [`ClientError::ConnectionEnded`],
    /// which is what its caller is waiting to hear. Ending twice is harmless.
    fn end(&self) {
        let mut waiters = self.waiters();
        waiters.ended = true;
        waiters.pending.clear();
        drop(waiters);
        self.ended.send_replace(true);
    }

    fn waiters(&self) -> std::sync::MutexGuard<'_, Waiters> {
        self.waiters
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn answer(&self, request_id: RequestId, answer: Answer) {
        let waiter = self.waiters().pending.remove(&request_id);
        if let Some(sender) = waiter {
            let _ = sender.send(answer);
        }
    }
}

/// A client's connection to one host.
pub struct Session {
    /// Which session this is, among every one started in this process.
    id: u64,
    transport: Arc<dyn ControlTransport>,
    state: Arc<SessionState>,
    /// The next request identifier, shared with the lanes that send on data streams of this
    /// connection.
    next_request_id: Arc<AtomicU64>,
    /// Raised by the owner's close or drop, before the transport is closed: the reader stops
    /// reading, and reads a failure of the transport that comes after it as the close.
    stop: tokio::sync::watch::Sender<bool>,
    /// The reader of a session that is not ordered, which the owner's close aborts. The reader of
    /// an ordered session is not held: it may hold a notification or an end that its owner has
    /// still to take, and it ends itself, once that is delivered.
    reader: Option<tokio::task::JoinHandle<()>>,
}

/// The identity the next session started in this process takes.
static NEXT_SESSION: AtomicU64 = AtomicU64::new(1);

crate::debug_as_name!(Session);

impl Session {
    /// Starts a session on an authorised connection.
    ///
    /// The reader task begins immediately, because the host may send a window renewal or an event
    /// before the client asks for anything.
    ///
    /// # Errors
    ///
    /// Returns [`ClientError::ConnectionEnded`] when another session already reads this
    /// connection. Two sessions on one control stream would divide its frames between them.
    pub fn start(transport: Arc<dyn ControlTransport>) -> Result<Self> {
        Self::resume(transport, StreamCursors::new())
    }

    /// Starts a session that carries what a previous connection had reached.
    ///
    /// This is the client half of section 8's restoration: the cursors are the ones the ended
    /// session had reached (`Session::cursors`), after
    /// `StreamCursors::reconnected` kept each stream's
    /// content position and dropped the previous connection's event sequences.
    ///
    /// # Errors
    ///
    /// As [`Session::start`].
    pub fn resume(transport: Arc<dyn ControlTransport>, cursors: StreamCursors) -> Result<Self> {
        Self::begin(transport, cursors, None)
    }

    /// Starts a session whose owner takes every notification in the order the host sent it.
    ///
    /// The session's reader hands each notification, whole and unfiltered, to the returned
    /// [`crate::ordered::OrderedEvents`] through one channel of `capacity` items (a capacity of 0
    /// gives 1), and waits while the channel is full. A delivery that the host starts again at sequence 0 reaches the owner
    /// as it came, which the broadcast would not give it. The end of the connection comes through
    /// the same channel, behind every notification read before it, with how it ended
    /// ([`crate::ordered::Ended`]). The owner is in place before the first frame is read, so none
    /// is missed.
    ///
    /// The broadcast ([`Session::events`]) and the cursors work as they do on any session.
    /// Answers, receipts and window renewals are the session's own and never reach the channel.
    /// While the channel is full the reader reads nothing from the connection, so those wait
    /// too: the owner keeps draining the channel while a call waits for its answer. That holds for
    /// every call that waits for an answer, among them the creation of a lane on the network
    /// transport ([`Session::input_lane`]), which asks the host to open its streams.
    ///
    /// A lane for the connection's data streams works on an ordered session as on any other: it
    /// takes no notification from the channel or from the broadcast, and its sends reach the
    /// transport as ever.
    ///
    /// The owner's close or drop ([`Session::close`]) loses nothing the reader had taken: see
    /// [`crate::ordered::OrderedEvents::recv`].
    ///
    /// # Errors
    ///
    /// As [`Session::start`].
    pub fn start_ordered(
        transport: Arc<dyn ControlTransport>,
        capacity: usize,
    ) -> Result<(Self, crate::ordered::OrderedEvents)> {
        let (sender, events) = crate::ordered::channel(capacity);
        let session = Self::begin(transport, StreamCursors::new(), Some(sender))?;
        Ok((session, events))
    }

    fn begin(
        transport: Arc<dyn ControlTransport>,
        cursors: StreamCursors,
        ordered: Option<crate::ordered::OrderedSender>,
    ) -> Result<Self> {
        transport.claim_receiver()?;
        let (events, _) = broadcast::channel(EVENT_BUFFER);
        let limits = transport.limits();
        let initial = transport.initial_action_window();
        let state = Arc::new(SessionState {
            waiters: std::sync::Mutex::new(Waiters::default()),
            issued_windows: std::sync::Mutex::new(vec![initial.action_window_id.clone()]),
            action_window: tokio::sync::watch::channel(Issued {
                window: initial,
                received_at: tokio::time::Instant::now(),
            })
            .0,
            cursors: Mutex::new(cursors),
            outcomes: Mutex::new(Outcomes::default()),
            events,
            ended: tokio::sync::watch::channel(false).0,
            in_doubt: tokio::sync::Notify::new(),
            unsignalled: std::sync::Mutex::new(std::collections::BTreeSet::new()),
            outstanding: AtomicU64::new(0),
            max_outstanding: limits.max_outstanding_mutations.get(),
        });
        let (stop, stopped) = tokio::sync::watch::channel(false);
        let delivers_in_order = ordered.is_some();
        let reader = tokio::spawn(read_loop(
            Arc::clone(&transport),
            Arc::clone(&state),
            ordered,
            stopped,
        ));
        Ok(Self {
            id: NEXT_SESSION.fetch_add(1, Ordering::Relaxed),
            transport,
            state,
            next_request_id: Arc::new(AtomicU64::new(1)),
            stop,
            // An ordered reader is left to end itself, as the field says.
            reader: (!delivers_in_order).then_some(reader),
        })
    }

    /// What a lane for this connection's data streams takes from the session.
    pub(crate) fn lane_support(&self) -> LaneSupport {
        LaneSupport {
            windows: self.state.action_window.subscribe(),
            requests: Arc::clone(&self.next_request_id),
            transport: Arc::clone(&self.transport),
            connection: ConnectionWatch {
                state: Arc::clone(&self.state),
            },
            local: LocalInput {
                transport: Arc::clone(&self.transport),
                state: Arc::clone(&self.state),
                next_request_id: Arc::clone(&self.next_request_id),
            },
        }
    }

    /// The host this connection reaches and the actor it acts as, when the transport can say.
    #[must_use]
    pub fn reach(&self) -> Option<Reach> {
        self.transport.reach()
    }

    /// Returns the transport, for opening data streams.
    #[must_use]
    pub fn transport(&self) -> &Arc<dyn ControlTransport> {
        &self.transport
    }

    /// Whether a call can still be written on this connection: the session has not ended and the
    /// transport can still write ([`ControlTransport::can_send`]). It is false from the moment a
    /// frame that was cut short closes the connection or the peer's end leaves nothing to write
    /// with, which comes before the reader has read to the end of the control stream. It is read at
    /// once and never waits, and it is the question that admits a call: a call made while it is
    /// false is refused as not sent, and never registered and answered as not known.
    #[must_use]
    pub fn can_write(&self) -> bool {
        !self.state.waiters().ended && self.transport.can_send()
    }

    /// Returns the action window the host last issued.
    #[cfg(any(test, feature = "testing"))]
    pub async fn action_window(&self) -> ActionWindow {
        self.state.action_window.borrow().window.clone()
    }

    /// Subscribes to the events the host sends on this connection.
    #[must_use]
    pub fn events(&self) -> broadcast::Receiver<Notification> {
        self.state.events.subscribe()
    }

    /// Returns the cursors this session has reached.
    #[cfg(any(test, feature = "testing"))]
    pub async fn cursors(&self) -> StreamCursors {
        self.state.cursors.lock().await.clone()
    }

    /// Returns the receipts this session has seen.
    pub async fn receipts(&self) -> ReceiptTracker {
        self.state.outcomes.lock().await.receipts.clone()
    }

    /// Returns the actions this client submitted whose outcome it has not seen settled.
    ///
    /// A reconnecting client asks the host about these. It never resubmits one: section 9 forbids
    /// dispatching an identifier again because its receipt is incomplete. The exception is an
    /// action marked [`SubmittedAction::refused_for_now`]: the host decided nothing of it, and its
    /// caller may send it again under its identifier (`Session::mutate_continuing`).
    pub async fn submitted_actions(&self) -> Vec<SubmittedAction> {
        self.state
            .outcomes
            .lock()
            .await
            .submitted
            .values()
            .cloned()
            .collect()
    }

    /// Returns the receipts and the unsettled submissions together.
    ///
    /// A reconnect takes both in one step: a receipt that arrives between two separate reads would
    /// be missing from one and already removed from the other.
    #[cfg(any(test, feature = "testing"))]
    pub async fn outcomes(&self) -> (ReceiptTracker, Vec<SubmittedAction>) {
        let outcomes = self.state.outcomes.lock().await;
        (
            outcomes.receipts.clone(),
            outcomes.submitted.values().cloned().collect(),
        )
    }

    /// Records that a consumer applied everything up to `sequence` on `stream_id`.
    ///
    /// Only this moves the position a reconnect subscribes from. Receiving an event is not applying
    /// it: an event the connection delivered but nothing folded into its state has to arrive again.
    pub async fn applied(&self, stream_id: &StreamId, sequence: kr_protocol::ids::EventSequence) {
        self.state.cursors.lock().await.applied(stream_id, sequence);
    }

    /// Records that a snapshot at `sequence` was installed, which makes the stream usable again.
    #[cfg(test)]
    pub async fn installed_snapshot(
        &self,
        stream_id: &StreamId,
        sequence: kr_protocol::ids::EventSequence,
    ) {
        self.state
            .cursors
            .lock()
            .await
            .installed_snapshot(stream_id, sequence);
    }

    /// Calls a read method and parses its result.
    ///
    /// A read the registry marks idempotent is sent again when the host refuses it with a
    /// transient code, under [`crate::retry`]'s bounded attempt count and jittered backoff. The
    /// caller sees the last answer rather than each attempt. Every other refusal comes straight
    /// back, and [`ClientError::decision`] says what the policy makes of it.
    ///
    /// # Dropping the call
    ///
    /// The caller polls the call to its end. A call is not safe to drop at an await. Dropped while
    /// its frame is being written, it leaves what the transport leaves. A frame of which a part
    /// went closes the connection, on the network as on the local link: what went is no whole
    /// frame, so no request reaches the host from it, and a later call is refused as not sent. A
    /// frame of which nothing went is taken back and the connection stands, and a frame that went
    /// whole has reached the host with no one waiting for its answer.
    ///
    /// Dropped while it waits for the answer, or for a retry, it leaves nothing: its place among
    /// the waiting requests is given back, and an answer that comes later is not delivered to
    /// anyone. A late answer is still the host's word on the connection, though: one that
    /// suggests the host withdrew what the connection was admitted under still raises the doubt
    /// that [`Session::standing_in_doubt`] reports. A read sent with [`Session::read_unsignalled`] keeps its identifier on the list of such reads
    /// until its answer comes, so that a late answer raises nothing.
    ///
    /// # Errors
    ///
    /// Returns [`ClientError::WrongEffect`] when the registry says the method mutates, and the
    /// host's error when it refuses.
    pub async fn read<P, R>(&self, method: Method, params: &P) -> Result<R>
    where
        P: Serialize + ?Sized,
        R: kr_protocol::wire::WireMessage,
    {
        Ok(self
            .read_signalling(method, params, true)
            .await?
            .to_typed()?)
    }

    /// Reads as [`Self::read`] does and returns the host's answer as it came, before it is read
    /// into a type, for a caller that reads the one answer into more than one type.
    ///
    /// # Errors
    ///
    /// As [`Self::read`], except that an answer that cannot be read into a type is no error here:
    /// the caller reads it with [`ParamsValue::to_typed`].
    pub async fn read_value<P>(&self, method: Method, params: &P) -> Result<ParamsValue>
    where
        P: Serialize + ?Sized,
    {
        self.read_signalling(method, params, true).await
    }

    /// Reads as [`Self::read`] does, without raising [`Self::standing_in_doubt`] when the host
    /// refuses it as not permitted or answers it with an unknown outcome, however late the answer
    /// arrives.
    ///
    /// For a holder that asks the host whether it withdrew this connection: the question's own
    /// refusal is its answer, and must not start the question again.
    ///
    /// # Errors
    ///
    /// As [`Self::read`].
    pub async fn read_unsignalled<P, R>(&self, method: Method, params: &P) -> Result<R>
    where
        P: Serialize + ?Sized,
        R: kr_protocol::wire::WireMessage,
    {
        Ok(self
            .read_signalling(method, params, false)
            .await?
            .to_typed()?)
    }

    /// Reads a session's launch surface from a host that may be of a release that does not serve
    /// it.
    ///
    /// A host that does not list a method refuses it as it refuses any method it does not list,
    /// `PERMISSION_DENIED`, and a grant that has lost its right is refused the same way. The two
    /// are told apart by asking for what the same right reads, `session.read`: where that is
    /// refused too, the refusal is the grant's and is returned as it is, and that second call,
    /// which signals, is what raises [`Self::standing_in_doubt`]; where it is answered, the first
    /// read is asked once more, in case the host refused it for a reason that has passed, and a
    /// second refusal means the host does not serve the read. The first reads do not signal, since
    /// a host too old for the method is not one that withdrew the connection. A host that lists
    /// the method and whose session's worker is of a release that does not serve it refuses it as
    /// an unsupported capability, which is the same answer: the read is not served. Any other
    /// failure is returned as it is.
    ///
    /// # Errors
    ///
    /// Returns the host's error when it refuses the read for a reason other than not serving it,
    /// and any other failure of the connection.
    pub async fn read_launch_surface(&self, session_id: SessionId) -> Result<LaunchSurfaceRead> {
        let params = ShellLaunchSurfaceParams { session_id };
        let refused_as_unlisted = |error: &ClientError| matches!(error, ClientError::Host(refusal) if refusal.code == ErrorCode::PermissionDenied);
        let refused_as_unsupported = |error: &ClientError| matches!(error, ClientError::Host(refusal) if refusal.code == ErrorCode::UnsupportedCapability);
        match self
            .read_unsignalled(Method::ShellLaunchSurface, &params)
            .await
        {
            Ok(surface) => return Ok(LaunchSurfaceRead::Served(surface)),
            Err(error) if refused_as_unsupported(&error) => {
                return Ok(LaunchSurfaceRead::NotServed);
            }
            Err(error) if refused_as_unlisted(&error) => {}
            Err(error) => return Err(error),
        }
        let _: SessionReadResult = self
            .read(Method::SessionRead, &SessionReadParams { session_id })
            .await?;
        match self
            .read_unsignalled(Method::ShellLaunchSurface, &params)
            .await
        {
            Ok(surface) => Ok(LaunchSurfaceRead::Served(surface)),
            Err(error) if refused_as_unlisted(&error) || refused_as_unsupported(&error) => {
                Ok(LaunchSurfaceRead::NotServed)
            }
            Err(error) => Err(error),
        }
    }

    /// Reads one page of a session's image list from a host that may be of a release that does not
    /// list them.
    ///
    /// A host that does not list a method refuses it as it refuses any method it does not list: as
    /// not permitted, in the words [`kr_transport::actor::METHOD_NOT_AVAILABLE`]. That one refusal
    /// is [`SessionImagesRead::NotServed`]. Any other refusal as not permitted is a right the
    /// connection lost, and comes back as the host's refusal. The read is not signalled: a host too
    /// old for the method did not withdraw the connection, and a refusal of the read must not
    /// start the review of one that did.
    ///
    /// # Errors
    ///
    /// Returns the host's refusal for any reason but the method being unlisted, and any other
    /// failure of the connection.
    pub async fn read_session_images(
        &self,
        params: &SessionImagesParams,
    ) -> Result<SessionImagesRead> {
        match self
            .read_unsignalled::<_, SessionImagesResult>(Method::SessionImages, params)
            .await
        {
            Ok(page) => Ok(SessionImagesRead::Served(page)),
            Err(ClientError::Host(refused))
                if refused.code == ErrorCode::PermissionDenied
                    && refused.message == kr_transport::actor::METHOD_NOT_AVAILABLE =>
            {
                Ok(SessionImagesRead::NotServed)
            }
            Err(error) => Err(error),
        }
    }

    /// Reads the launch commands saved on a host that may be of a release that does not serve
    /// them.
    ///
    /// The read needs `host.manage`, and a host that does not list a method refuses it as it
    /// refuses any method it does not list, `PERMISSION_DENIED`, which a connection without the
    /// right is refused as well. The two are told apart by asking for what the same right reads at
    /// the host, `organisation.list`, not a session's read: where that is refused too, the right
    /// is missing and the read is [`LaunchCommandsRead::Refused`]; where it is answered, the first
    /// read is asked once more, in case the host refused it for a reason that has passed, and a
    /// second refusal means the host does not serve the read. None of these reads raises
    /// [`Self::standing_in_doubt`]: a connection that never held the right was not withdrawn, and a
    /// device that holds a share only is refused every time it asks. Any other failure is returned
    /// as it is.
    ///
    /// # Errors
    ///
    /// Returns the host's error when it refuses the read for a reason other than not permitting
    /// it, and any other failure of the connection.
    pub async fn read_launch_commands(&self) -> Result<LaunchCommandsRead> {
        let params = ShellLaunchCommandsListParams {};
        let refused = |error: &ClientError| matches!(error, ClientError::Host(refusal) if refusal.code == ErrorCode::PermissionDenied);
        match self
            .read_unsignalled(Method::ShellLaunchCommandsList, &params)
            .await
        {
            Ok(listed) => return Ok(LaunchCommandsRead::Served(listed)),
            Err(error) if refused(&error) => {}
            Err(error) => return Err(error),
        }
        match self
            .read_unsignalled::<_, OrganisationListResult>(
                Method::OrganisationList,
                &OrganisationListParams::default(),
            )
            .await
        {
            Ok(_) => {}
            Err(error) if refused(&error) => return Ok(LaunchCommandsRead::Refused),
            Err(error) => return Err(error),
        }
        match self
            .read_unsignalled(Method::ShellLaunchCommandsList, &params)
            .await
        {
            Ok(listed) => Ok(LaunchCommandsRead::Served(listed)),
            Err(error) if refused(&error) => Ok(LaunchCommandsRead::NotServed),
            Err(error) => Err(error),
        }
    }

    async fn read_signalling<P>(
        &self,
        method: Method,
        params: &P,
        signalling: bool,
    ) -> Result<ParamsValue>
    where
        P: Serialize + ?Sized,
    {
        let entry = method.entry();
        if entry.effect != EffectClass::Read {
            return Err(ClientError::WrongEffect {
                method,
                expected: "mutation",
                actual: "read",
            });
        }
        // The registry decides the class, not this call site. A read it does not mark idempotent
        // is not one section 23 permits an automatic retry for, whatever its effect class says.
        let class =
            if entry.idempotency == kr_protocol::authority::IdempotencyBehaviour::IdempotentRead {
                RequestClass::IdempotentRead
            } else {
                RequestClass::Dispatchable
            };
        // Encoded once. Each attempt is the same request, and encoding it again per attempt would
        // let a caller's value change under the retry.
        let params = ParamsValue::from_typed(params)?;
        let mut attempts = Attempts::new();
        loop {
            match self
                .send_read(method, entry.version, &params, signalling)
                .await?
            {
                Ok(value) => return Ok(value),
                Err(error) => {
                    let decision = attempts.decide(Failure::new(error.code), class);
                    let Recovery::Retry { delay } = decision.recovery else {
                        return Err(ClientError::from(error));
                    };
                    tokio::time::sleep(delay).await;
                }
            }
        }
    }

    /// Sends one read and returns the host's answer, or the client-side failure that stopped it.
    ///
    /// The two failures are separated because only one of them is a decision the policy makes: a
    /// host that refused said why, and a connection that ended did not. A transport failure is
    /// never retried here: the reconnect loop owns that, and a second request on a connection
    /// that has gone would fail the same way.
    async fn send_read(
        &self,
        method: Method,
        version: kr_protocol::method::MethodVersion,
        params: &ParamsValue,
        signalling: bool,
    ) -> Result<std::result::Result<ParamsValue, kr_protocol::error::ProtocolError>> {
        let request_id = self.next_request_id();
        let waiter = self.register(request_id)?;
        if !signalling {
            self.state
                .unsignalled
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(request_id);
        }
        let request = Request {
            request_id,
            method: method.into(),
            method_version: version,
            params: params.clone(),
        };
        // A write that fails after the host refused the connection is answered as the calls that
        // were waiting are: the waiter holds the refusal, and the host decided nothing else.
        if let Err(error) = self.transport.send(&ControlFrame::Request(request)).await
            && !self.connection_was_refused()
        {
            return Err(error);
        }

        match waiter.wait().await? {
            Answer::Response(response) => match response.outcome {
                Outcome::Ok(value) => Ok(Ok(value)),
                Outcome::Error(error) => Ok(Err(error)),
            },
            Answer::Receipt(_) => Err(ClientError::refusal(
                kr_protocol::error::ErrorCode::InvalidArgument,
                crate::shown::Shown::said("a read was answered with a receipt"),
            )),
        }
    }

    /// Submits a mutation and waits for the host to settle it.
    ///
    /// The identifier is generated here and recorded before the request is sent. A retry is a new
    /// request with the same identifier, which the host de-duplicates; a new intent is a new
    /// identifier.
    ///
    /// This library never sends a mutation again by itself, whatever the host refused it with.
    /// Section 23 permits an automatic retry for idempotent reads, transfer chunks and requests
    /// whose receipt proves no dispatch, and a mutation is none of those until its receipt says so.
    /// The caller decides, with [`ClientError::decision`] for
    /// [`crate::retry::RequestClass::Dispatchable`] to hand it the policy's answer. A caller that
    /// wants to ask the host what became of an action it lost the answer to composes the request
    /// first ([`Session::compose`]) and repeats exactly that request ([`Session::repeat`]); an
    /// exact repeat is a question, answered from the host's record, and not a retry.
    ///
    /// A host that refuses the mutation for now (a transient code) has decided nothing: the action
    /// stays on the unresolved list, with the others the host refused for now, of which the
    /// newest 64 are kept. A caller that wants the same send tried again sends it under its own
    /// identifier (`Session::mutate_continuing`), or composes it and sends it
    /// ([`Session::send`]); calling this again is a new intent under a new identifier. The host
    /// performs the identifier it is sent at most once.
    ///
    /// # Dropping the call
    ///
    /// The caller polls the call to its end. It is not safe to drop at an await, and it writes
    /// nothing until it is polled. Dropped while its frame is being written, it leaves what the
    /// transport leaves. A frame of which a part went closes the connection, on the network as on
    /// the local link: what went is no whole frame, so no request reaches the host from it, and a
    /// later call is refused as not sent. A frame of which nothing went is taken back and the
    /// connection stands, and a frame that went whole has reached the host with no one waiting for
    /// its answer. Dropped once the frame is written, it gives back its place among the outstanding
    /// mutations and its waiter. The action stays on the book as unresolved, and the session
    /// settles it when the host's definite answer comes, though no one waits for it. An answer
    /// that says the outcome is unknown leaves it there, and so does a transient refusal, which
    /// marks it as refused for now, and so does no answer. An action whose call was dropped inside
    /// the write is on the book in the same way. A caller that holds its own record of the action sends it with
    /// [`Session::send`] instead, which leaves the settling to the caller.
    ///
    /// # Errors
    ///
    /// Returns [`ClientError::WrongEffect`] for a read method,
    /// [`ClientError::TooManyOutstandingMutations`] at the negotiated bound, and
    /// [`ClientError::SubmissionUncertain`] when the connection ends after the request was sent:
    /// that error names the action whose outcome the client must ask about rather than resubmit.
    pub async fn mutate<P, E>(
        &self,
        method: Method,
        target: ActionTarget,
        grant_id: Option<GrantId>,
        expected: &E,
        params: &P,
        requested_ttl: DurationMs,
    ) -> Result<Settled>
    where
        P: Serialize + ?Sized,
        E: Serialize + ?Sized,
    {
        self.submit_mutation(
            Continuation::None,
            method,
            target,
            grant_id,
            expected,
            params,
            requested_ttl,
        )
        .await
    }

    /// Submits the evidence a host asked for, under the identity of the request that asked.
    ///
    /// Some methods answer a first submission by naming what else they need before they will act:
    /// a confirmation taken on the device's unlocked screen, for instance. The host binds that
    /// demand to the action it was asked about, so the answer has to come back as the same action.
    /// A fresh identifier here would be a second intent, and the host would refuse it for naming a
    /// request it never challenged.
    ///
    /// `continues` is therefore the identifier the host's own challenge carries, read out of the
    /// evidence the caller is submitting rather than chosen. Nothing about this weakens what the
    /// host checks: the host still compares the evidence against the action it issued the demand
    /// for, and a caller that names a different action is refused there.
    ///
    /// Only an action this client has already heard about can be continued. One whose outcome is
    /// still unknown is refused: its record is the only thing that can name the intent a person
    /// must be able to ask about, and replacing it with a second set of parameters would lose that
    /// intent while leaving two requests correlated to one action, either of whose answers would
    /// then settle the other. One whose receipt this client already holds is refused for the same
    /// reason. The book is how this client asks the host about an action, and this is where it
    /// would lose one. An
    /// action the host refused for now ([`Session::mutate`]) is the exception: the host decided
    /// nothing of it, and sending it again under its own identifier is how a client tries the
    /// same send again, which the host performs at most once. The same send goes out as it first
    /// did, with the action window it first carried even when the host has issued a later one,
    /// because the host keys its record of the action by the request. Sent so, it is a question
    /// about the action as much as a try: a host that holds an answer for the action gives it
    /// whatever has become of the window, and one that holds none cannot first-admit the request
    /// once its window has ended, so it refuses it in its definite word, which settles the send as
    /// not taken and is the caller's to be told. The library never composes the send anew under a
    /// later window for the caller, since replacing a window changes the request and is never an
    /// automatic retry: a caller that still wants the action sends a new request
    /// ([`Session::mutate`]). A send that differs in anything else goes out as composed now.
    ///
    /// In every other respect this is [`Session::mutate`], including the outstanding bound and the
    /// uncertainty an interrupted send leaves behind.
    ///
    /// # Errors
    ///
    /// The same as [`Session::mutate`], and a refusal when `continues` names an action this client
    /// is still waiting on or already holds a receipt for.
    #[allow(clippy::too_many_arguments)]
    #[cfg(any(test, feature = "testing"))]
    pub async fn mutate_continuing<P, E>(
        &self,
        continues: ActionId,
        method: Method,
        target: ActionTarget,
        grant_id: Option<GrantId>,
        expected: &E,
        params: &P,
        requested_ttl: DurationMs,
    ) -> Result<Settled>
    where
        P: Serialize + ?Sized,
        E: Serialize + ?Sized,
    {
        self.submit_mutation(
            Continuation::Of(continues),
            method,
            target,
            grant_id,
            expected,
            params,
            requested_ttl,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn submit_mutation<P, E>(
        &self,
        identity: Continuation,
        method: Method,
        target: ActionTarget,
        grant_id: Option<GrantId>,
        expected: &E,
        params: &P,
        requested_ttl: DurationMs,
    ) -> Result<Settled>
    where
        P: Serialize + ?Sized,
        E: Serialize + ?Sized,
    {
        let entry = method.entry();
        if entry.effect != EffectClass::Write {
            return Err(ClientError::WrongEffect {
                method,
                expected: "read",
                actual: "mutation",
            });
        }
        // The permit is returned when it is dropped, including when the caller cancels this future
        // part way through. Without that, eight cancelled calls would spend the connection's whole
        // mutation allowance for its lifetime.
        let _permit = MutationPermit::acquire(&self.state)?;

        // The registry decides whether this method needs the connection's freshness resource. A
        // method whose entry does not name one still carries the current window: the host derives
        // the accepted deadline from whichever bound is earliest, and a window it did not need
        // costs nothing.
        let action_window_id = {
            let issued = self.state.action_window.borrow();
            if entry.freshness == FreshnessRequirement::ActionWindow
                && issued.window.valid_for_ms.get() == 0
            {
                return Err(ClientError::NoActionWindow);
            }
            issued.window.action_window_id.clone()
        };

        let action_id = identity.action_id()?;
        let request_id = self.next_request_id();
        let waiter = self.register(request_id)?;
        let target_record = target.clone();
        let params_record = ParamsValue::from_typed(params)?;
        let mut mutation = MutationRequest {
            request_id,
            method: method.into(),
            method_version: entry.version,
            action_id,
            grant_id: Nullable(grant_id),
            target,
            expected: ParamsValue::from_typed(expected)?,
            action_window_id,
            requested_ttl_ms: requested_ttl,
            params: params_record.clone(),
        };
        // One lock from the look at what the host refused for now to the record of this send. An
        // answer that marks the action refused for now in between would otherwise let a send
        // that was composed anew, under the window the connection holds now, go out in place of
        // the one the host refused, which is the send the host keyed the action by.
        let mut outcomes = self.state.outcomes.lock().await;
        // The same send again, after the host refused it for now, goes out as it first did.
        if identity.is_continuation()
            && let Some(sent) = outcomes.sent_before(&mutation)
        {
            mutation = sent;
        }
        let sent = SentRequest(mutation.clone());

        // The frame is built and checked against the negotiated bound *before* the action is
        // recorded. A frame that cannot be sent was never sent, so it is a definite failure rather
        // than an unknown outcome.
        let frame = ControlFrame::Mutation(Box::new(mutation));
        // The bound in force is the smaller of the stream kind's ceiling and what the peer
        // negotiated, which is exactly what the writer will apply.
        let bound = usize::try_from(self.transport.limits().max_control_frame_len.get())
            .unwrap_or(usize::MAX)
            .saturating_sub(kr_protocol::frame::FRAME_LENGTH_PREFIX_LEN)
            .min(kr_protocol::frame::StreamKind::Control.max_payload_len());
        kr_cbor::to_canonical_vec_within(
            &frame,
            &kr_cbor::Limits::DEFAULT.with_max_message_len(bound),
        )?;

        // Recorded before the send: once the frame is on the wire the host may dispatch it, and a
        // client that cannot name the action cannot ask what happened to it. The correlation goes
        // in at the same time, so the reader can settle this action even if this caller goes away.
        //
        // A continuation is checked against the same book under the same lock, so nothing can
        // submit the action between the check and the record.
        if identity.is_continuation() {
            outcomes.refuse_replacement(action_id)?;
        }
        outcomes.submit(
            SubmittedAction {
                action_id,
                method,
                target: target_record,
                params: params_record,
                request_id,
                held: false,
                refused_for_now: false,
            },
            Some(sent),
        )?;
        drop(outcomes);
        if self.transport.send(&frame).await.is_err() && !self.connection_was_refused() {
            // The frame may or may not have reached the host, so the action stays on the pending
            // list and the caller is told the outcome is unknown. A host that refused the
            // connection decided nothing of it: the waiter holds that refusal.
            return Err(ClientError::SubmissionUncertain { action_id });
        }

        match waiter.wait().await {
            Ok(Answer::Receipt(receipt)) => Ok(Settled::Receipt(receipt)),
            Ok(Answer::Response(response)) => {
                // Whether this action is settled was decided where the answer was routed, and it
                // is not decided twice: an answer that says the outcome is unknown leaves the
                // action on the unresolved list, so that the client can ask the host what became
                // of it.
                match response.outcome {
                    Outcome::Error(error) => Err(refused_or_unknown(action_id, error)),
                    Outcome::Ok(value) => Ok(Settled::Result(value)),
                }
            }
            Err(_) => Err(ClientError::SubmissionUncertain { action_id }),
        }
    }

    /// Builds a mutation and sends nothing.
    ///
    /// It takes the connection's current action window, as [`Session::mutate`] does, and returns
    /// the whole request: the action identifier the caller chose, the window's identity and the
    /// requested time to live. Nothing is recorded in this session's book and nothing leaves, so a
    /// caller can write its own record of the attempt first and send afterwards
    /// ([`Session::send`]), and can ask the host again with exactly this request
    /// ([`Session::repeat`]).
    ///
    /// The identifier is the caller's because a caller may have to name it before it exists: an
    /// owner's confirmation of a transfer is asked for the action that will spend it.
    ///
    /// # Errors
    ///
    /// Returns [`ClientError::WrongEffect`] for a read method, [`ClientError::NoActionWindow`] when
    /// the host has issued no usable window, and [`ClientError::Cbor`] when the request does not
    /// encode or does not fit the connection's frame bound: a request that cannot be sent was never
    /// sent.
    #[allow(clippy::too_many_arguments)]
    pub async fn compose<P, E>(
        &self,
        method: Method,
        action_id: ActionId,
        target: ActionTarget,
        grant_id: Option<GrantId>,
        expected: &E,
        params: &P,
        requested_ttl: DurationMs,
    ) -> Result<ComposedMutation>
    where
        P: Serialize + ?Sized,
        E: Serialize + ?Sized,
    {
        let entry = method.entry();
        if entry.effect != EffectClass::Write {
            return Err(ClientError::WrongEffect {
                method,
                expected: "read",
                actual: "mutation",
            });
        }
        let window = {
            let issued = self.state.action_window.borrow();
            if entry.freshness == FreshnessRequirement::ActionWindow
                && issued.window.valid_for_ms.get() == 0
            {
                return Err(ClientError::NoActionWindow);
            }
            issued.window.clone()
        };
        let request = MutationRequest {
            // Replaced by whichever session sends it.
            request_id: RequestId::new(0),
            method: method.into(),
            method_version: entry.version,
            action_id,
            grant_id: Nullable(grant_id),
            target,
            expected: ParamsValue::from_typed(expected)?,
            action_window_id: window.action_window_id,
            requested_ttl_ms: requested_ttl,
            params: ParamsValue::from_typed(params)?,
        };
        self.check_frame(&request)?;
        Ok(ComposedMutation {
            request,
            composed_on: Some(self.id),
            reach: self.transport.reach(),
            window_issued_at_ms: window.issued_at_ms.get(),
            window_valid_for_ms: window.valid_for_ms.get(),
        })
    }

    /// Sends a composed mutation for the first time, on the connection that composed it.
    ///
    /// The window it carries is bound to this connection, so this is the one connection that can
    /// admit it. The action is recorded here before the request is sent, as [`Session::mutate`]
    /// records it, and stays unresolved until the caller settles it ([`Session::settle`]),
    /// whatever the answer was.
    ///
    /// # Dropping the call
    ///
    /// As [`Session::mutate`]: the caller polls the call to its end. A drop inside the write of the
    /// frame leaves what the transport leaves. A frame of which a part went closes the connection,
    /// on the network as on the local link: what went is no whole frame, so no request reaches the
    /// host from it, and a later call is refused as not sent. A frame of which nothing went is taken
    /// back and the connection stands, and a frame that went whole has reached the host with no one
    /// waiting for its answer. A drop once the frame is written, at the wait for the answer, gives
    /// back the request's place and its waiter and leaves the action on the book as held and
    /// unresolved until its owner settles it ([`Session::settle`]): an answer that comes later does
    /// not clear it. An action whose call was dropped inside the write stays on the book in the same
    /// way.
    ///
    /// # Errors
    ///
    /// Returns a refusal when the mutation was composed on another connection, which cannot admit
    /// it, or when this client is still accounting for the action; and otherwise as
    /// [`Session::mutate`].
    pub async fn send(&self, composed: &ComposedMutation) -> Result<Settled> {
        if composed.composed_on != Some(self.id) {
            return Err(ClientError::Misdirected { repeating: false });
        }
        self.submit_composed(composed, None).await
    }

    /// Sends a composed mutation for the first time as [`Session::send`] does, and returns once its
    /// frame is written whole to the connection, with the future that resolves at the host's
    /// answer.
    ///
    /// For a request that must be on the connection before its owner closes it, as a view's
    /// detach is: the owner waits for the write and not for the host, then closes
    /// ([`Session::close`]). "Whole" says that the transport's writer took the frame; the library
    /// cannot say that a peer has read it. A close ends the request's answer with the session's
    /// end ([`ClientError::SubmissionUncertain`]): the action stays on the book as unresolved.
    ///
    /// # Dropping the call
    ///
    /// The caller polls the call to its end, as for [`Session::send`]. A drop inside the write
    /// leaves what the transport leaves. A frame of which a part went closes the connection, on
    /// the network as on the local link: what went is no whole frame, so no request reaches the
    /// host from it, and a later call is refused as not sent. A frame of which nothing went is
    /// taken back and the connection stands, and a frame that went whole has reached the host with
    /// no one waiting for its answer. The answer's future, once returned, is safe to drop and gives
    /// back the request's place among the outstanding ones. The action it left stays on the book
    /// as held and unresolved until its owner settles it ([`Session::settle`]): an answer that
    /// comes later does not clear it.
    ///
    /// # Errors
    ///
    /// As [`Session::send`], for everything that happens before the frame is written. The call
    /// refuses, each time before a byte is written and with nothing sent:
    /// - a mutation composed on another connection ([`ClientError::Misdirected`]);
    /// - a method that this build does not have ([`ClientError::Cbor`]);
    /// - one over the bound of outstanding mutations
    ///   ([`ClientError::TooManyOutstandingMutations`]);
    /// - a connection that has ended or that the host refused, with the host's refusal when it
    ///   gave one ([`ClientError::ConnectionEnded`] or the refusal), as the registration of the
    ///   request refuses it;
    /// - a frame over the negotiated bound ([`ClientError::Cbor`]);
    /// - an action that this client is still accounting for ([`ClientError::StillAccounting`]);
    /// - one over the bound of unresolved actions ([`ClientError::TooManyUnresolvedActions`]).
    pub async fn send_whole(&self, composed: &ComposedMutation) -> Result<Answering> {
        if composed.composed_on != Some(self.id) {
            return Err(ClientError::Misdirected { repeating: false });
        }
        self.submit_written(composed, None, true).await
    }

    /// Sends a composed mutation for the first time as [`Session::send`] does, and returns once its
    /// frame is written to the connection, with the future that resolves at the host's answer.
    ///
    /// For a caller that must have a later write follow this frame on the connection without
    /// waiting for the host to answer it. The frame is written whole under the connection's turn
    /// before this returns, so a frame written after the return is read by the host after it. The
    /// answer's future holds the mutation's place among the outstanding ones until it resolves.
    ///
    /// The send is bound by `limit`, which only an input lane gives: the time and the lane's wish
    /// are looked at as [`Session::send_before`] looks at its own, so that waiting for the
    /// connection's turn and writing the frame take the limit's time together.
    ///
    /// # Errors
    ///
    /// Returns [`ClientError::Withheld`] when the limit stopped the send before any of the frame
    /// went, [`ClientError::ConnectionEnded`] when it stopped it after part of the frame went, and
    /// otherwise as [`Session::send`], for everything that happens before the frame is written.
    pub async fn send_written(
        &self,
        composed: &ComposedMutation,
        limit: &crate::input::SendLimit,
    ) -> Result<Answering> {
        self.send_whole_before(composed, limit.not_after(), limit.wanted())
            .await
    }

    /// As [`Session::send_before`], with the answer separate from the write.
    ///
    /// # Errors
    ///
    /// Only [`ClientError::SubmissionUncertain`] can indicate a complete frame on write failure.
    /// After a successful write, the answer can still be lost.
    pub async fn send_whole_before(
        &self,
        composed: &ComposedMutation,
        not_after: tokio::time::Instant,
        wanted: &(dyn Fn() -> bool + Send + Sync),
    ) -> Result<Answering> {
        if composed.composed_on != Some(self.id) {
            return Err(ClientError::Misdirected { repeating: false });
        }
        self.submit_written(composed, Some((not_after, wanted)), true)
            .await
    }

    /// Sends a mutation once on the session that composed it, without retrying.
    /// Settlement and cancellation follow [`Session::mutate`].
    ///
    /// # Errors
    ///
    /// Returns [`ClientError::Misdirected`] for another session. Other errors follow [`Session::send`].
    pub async fn send_once(&self, composed: &ComposedMutation) -> Result<Settled> {
        self.submit_once(composed, None).await
    }

    /// The session settles this send on a definite response, even if the caller stops waiting.
    pub(crate) async fn send_once_before(
        &self,
        composed: &ComposedMutation,
        not_after: tokio::time::Instant,
        wanted: &(dyn Fn() -> bool + Send + Sync),
    ) -> Result<Settled> {
        self.submit_once(composed, Some((not_after, wanted))).await
    }

    async fn submit_once(
        &self,
        composed: &ComposedMutation,
        limit: Option<(tokio::time::Instant, &(dyn Fn() -> bool + Send + Sync))>,
    ) -> Result<Settled> {
        if composed.composed_on != Some(self.id) {
            return Err(ClientError::Misdirected { repeating: false });
        }
        self.submit_written(composed, limit, false).await?.await
    }

    /// Sends a composed mutation for the first time as [`Session::send`] does, and writes nothing
    /// after `not_after`, or once `wanted` says no.
    ///
    /// For a request that is only good while something the caller read before sending still
    /// holds. The time and `wanted` are looked at where it matters, once this connection holds the
    /// right to write, so waiting for the book or for another sender's write counts against it.
    /// When none of the frame had gone by the time the send stopped, no request was delivered and
    /// the action is not on the book: the answer is [`ClientError::Withheld`], and the same
    /// request can be sent again under the same identifier. When part of it had gone, the
    /// connection ended with it, so that the host reads a frame that stops short and acts on none
    /// of it; the action is not on the book either, and the answer is
    /// [`ClientError::ConnectionEnded`]: the request is not sent again on this connection. Every
    /// outcome after the frame was taken whole is as for [`Session::send`].
    ///
    /// # Errors
    ///
    /// Returns [`ClientError::Withheld`] when none of the frame went: `not_after` had passed or
    /// `wanted` said no, or the connection's writer could take no frame (a cut that came first has
    /// left it in the middle of another frame, the connection has ended, or its write failed before
    /// a byte went). Returns [`ClientError::ConnectionEnded`] when part of the frame went and the
    /// connection ended with it. And otherwise as [`Session::send`].
    pub async fn send_before(
        &self,
        composed: &ComposedMutation,
        not_after: tokio::time::Instant,
        wanted: &(dyn Fn() -> bool + Send + Sync),
    ) -> Result<Settled> {
        self.send_whole_before(composed, not_after, wanted)
            .await?
            .await
    }

    /// Asks the host again with exactly the request that was composed, on another connection.
    ///
    /// This is how a client asks what became of an action whose answer it lost: the host answers a
    /// repeat of an action from the record it kept of it, before it looks at the window, and the
    /// window the request carries admits nothing on a connection other than the one it was issued
    /// to. So a repeat can only ever be answered from that record, and can never be the first
    /// admission of the action; the host performs an action at most once however often it is asked.
    /// A repeat on the connection that composed the request is refused for that reason.
    ///
    /// The library never repeats by itself. The action is recorded in this session's book like any
    /// other and stays unresolved until the caller settles it ([`Session::settle`]), so a second
    /// lost answer still leaves something to report. A repeat gets no new deadline: the host
    /// answers it from its record or not at all.
    ///
    /// # Errors
    ///
    /// Returns a refusal when this is the connection that composed the request or was issued its
    /// window ([`ClientError::Misdirected`]), when it reaches another host or acts as another actor
    /// than the request was composed for ([`ClientError::OtherHost`]), or when this client is still
    /// accounting for the action ([`ClientError::StillAccounting`]); and otherwise as
    /// [`Session::mutate`].
    pub async fn repeat(&self, composed: &ComposedMutation) -> Result<Settled> {
        // Whether this connection composed the request is decided by the window it carries as well
        // as by the record of it: a request read back from a kept record names no session, and its
        // window still admits it here when the host has not seen it.
        if composed.composed_on == Some(self.id)
            || self
                .state
                .issued_windows
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .contains(&composed.request.action_window_id)
        {
            return Err(ClientError::Misdirected { repeating: true });
        }
        // The host keeps its record under the actor that sent the request. Sent to another host or
        // as another actor it would find none, which is a first admission or a refusal that says
        // nothing of the action; it is not sent.
        match (&composed.reach, self.transport.reach()) {
            (Some(composed_for), Some(this)) if *composed_for == this => {}
            _ => return Err(ClientError::OtherHost),
        }
        self.submit_composed(composed, None).await
    }

    /// Reads what the host recorded of an action, and lets that record settle the action here.
    ///
    /// An action whose answer was lost, or whose answer said the host could not establish its
    /// outcome, stays on the unresolved list so that the client can ask the host what became of
    /// it, until its caller releases it ([`Session::settle`]). A record that says
    /// it was applied, refused or rejected is the host deciding what became of it, so the action
    /// leaves the list, as it would have had the answer come. A record that says less settles
    /// nothing, and an action its caller holds ([`Session::send`] and [`Session::repeat`]) stays
    /// until the caller settles it.
    ///
    /// # Errors
    ///
    /// Returns the host's refusal, as [`Session::read`] does.
    pub async fn read_receipt(&self, params: &ActionReadParams) -> Result<ActionReadResult> {
        self.read_receipt_with(params, None).await
    }

    /// Read once and check the original submission before updating the receipt book.
    ///
    /// # Errors
    ///
    /// A mismatched or unreadable receipt leaves the outcome unknown. Transport and
    /// host errors follow [`Self::read_receipt`].
    pub async fn read_receipt_checked(
        &self,
        params: &ActionReadParams,
        verify: impl Fn(&Receipt) -> bool + Sync,
    ) -> Result<ActionReadResult> {
        self.read_receipt_with(params, Some(&verify)).await
    }

    async fn read_receipt_with(
        &self,
        params: &ActionReadParams,
        verify: Option<&(dyn Fn(&Receipt) -> bool + Sync)>,
    ) -> Result<ActionReadResult> {
        let read: ActionReadResult = if let Some(verify) = verify {
            let method = Method::ActionRead;
            let value = self
                .send_read(
                    method,
                    method.entry().version,
                    &ParamsValue::from_typed(params)?,
                    true,
                )
                .await??;
            value
                .to_typed::<ActionReadResult>()
                .ok()
                .filter(|answer| {
                    answer.receipt.action_id == params.action_id && verify(&answer.receipt)
                })
                .ok_or_else(|| {
                    ClientError::refusal(
                        ErrorCode::OutcomeUnknown,
                        crate::shown::Shown::said(
                            "the receipt does not match the submitted action",
                        ),
                    )
                })?
        } else {
            self.read(Method::ActionRead, params).await?
        };
        if read.receipt.action_id == params.action_id && read.receipt.state.is_terminal() {
            let mut outcomes = self.state.outcomes.lock().await;
            outcomes.receipts.record(read.receipt.clone());
            if !outcomes
                .submitted
                .get(&params.action_id)
                .is_some_and(|action| action.held)
            {
                outcomes.settle_action(params.action_id);
            }
        }
        Ok(read)
    }

    /// Settles an action by the caller's word, once it has decided what the answers came to.
    ///
    /// Two uses need this, and both are the caller's word. An action sent through
    /// [`Session::send`] or [`Session::repeat`] is settled here, because the library settles every
    /// other action itself, as the host answers it. And a caller may release an action whose
    /// outcome the host could not establish, when it knows that outcome is final: the transport
    /// the host used confirms nothing and will say
    /// nothing later, so no receipt will ever settle it. The release frees the place the action
    /// holds under [`MAX_UNRESOLVED_ACTIONS`]. The host's journal keeps the receipt as it was and
    /// still answers a repeat of the identifier with it; only this client's book lets go.
    pub async fn settle(&self, action_id: ActionId) {
        self.state.outcomes.lock().await.settle_action(action_id);
    }

    /// Checks a request against the negotiated frame bound, before anything is recorded.
    fn check_frame(&self, request: &MutationRequest) -> Result<()> {
        let frame = ControlFrame::Mutation(Box::new(request.clone()));
        // The bound in force is the smaller of the stream kind's ceiling and what the peer
        // negotiated, which is exactly what the writer will apply.
        let bound = usize::try_from(self.transport.limits().max_control_frame_len.get())
            .unwrap_or(usize::MAX)
            .saturating_sub(kr_protocol::frame::FRAME_LENGTH_PREFIX_LEN)
            .min(kr_protocol::frame::StreamKind::Control.max_payload_len());
        kr_cbor::to_canonical_vec_within(
            &frame,
            &kr_cbor::Limits::DEFAULT.with_max_message_len(bound),
        )?;
        Ok(())
    }

    /// Records a composed mutation as held by its caller and sends it under a request identifier
    /// of this session's.
    async fn submit_composed(
        &self,
        composed: &ComposedMutation,
        limit: Option<(tokio::time::Instant, &(dyn Fn() -> bool + Send + Sync))>,
    ) -> Result<Settled> {
        self.submit_written(composed, limit, true).await?.await
    }

    /// Records a composed mutation and sends it as [`Session::submit_composed`] does, and returns
    /// once the frame is written to the connection, with the future of the host's answer.
    async fn submit_written(
        &self,
        composed: &ComposedMutation,
        limit: Option<(tokio::time::Instant, &(dyn Fn() -> bool + Send + Sync))>,
        held: bool,
    ) -> Result<Answering> {
        let Some(method) = composed.request.method.method() else {
            return Err(ClientError::Cbor(crate::shown::Shown::said(
                "a composed mutation names a method this build lacks",
            )));
        };
        let permit = MutationPermit::acquire(&self.state)?;
        let action_id = composed.request.action_id;
        let request_id = self.next_request_id();
        let waiter = self.register(request_id)?;
        let mut request = composed.request.clone();
        request.request_id = request_id;
        self.check_frame(&request)?;
        let sent = (!held).then(|| SentRequest(request.clone()));
        let frame = ControlFrame::Mutation(Box::new(request));
        {
            let mut outcomes = self.state.outcomes.lock().await;
            outcomes
                .refuse_replacement(action_id)
                .map_err(|_| ClientError::StillAccounting)?;
            outcomes.submit(
                SubmittedAction {
                    action_id,
                    method,
                    target: composed.request.target.clone(),
                    params: composed.request.params.clone(),
                    request_id,
                    held,
                    refused_for_now: false,
                },
                sent,
            )?;
        }
        let written = match limit {
            None => self
                .transport
                .send(&frame)
                .await
                .map(|()| SendOutcome::Whole),
            Some((not_after, wanted)) => {
                self.transport.send_before(&frame, not_after, wanted).await
            }
        };
        // A send that stopped or failed may have ended the connection under itself: a frame cut
        // short closes it. The session records that end here, before it says that the send
        // stopped, so that whoever is told reads the end with it and need not wait for the control
        // stream's own end to be read.
        if !matches!(written, Ok(SendOutcome::Whole)) && self.transport.is_closed() {
            self.state.end();
        }
        match written {
            Ok(SendOutcome::Whole) => {}
            // A host that refused the connection decided nothing of the request: the waiter holds
            // that refusal, whether the write failed or the frame was withheld.
            Ok(SendOutcome::NoneWent) | Err(_) if self.connection_was_refused() => {}
            Ok(SendOutcome::NoneWent) => {
                // None of it went: the record made before the send is withdrawn with the request,
                // and the same request can be sent again.
                self.state.outcomes.lock().await.settle_action(action_id);
                return Err(ClientError::Withheld);
            }
            Ok(SendOutcome::PartWent) => {
                // Part of it went and the connection ended with it, so that the host reads a frame
                // that stops short and acts on none of it: the record is withdrawn with the
                // request, and the request is not sent again on this connection.
                self.state.outcomes.lock().await.settle_action(action_id);
                return Err(ClientError::ConnectionEnded);
            }
            Err(_) => return Err(ClientError::SubmissionUncertain { action_id }),
        }
        Ok(Box::pin(async move {
            // The permit stands until the answer, as it does for a caller that waits.
            let _permit = permit;
            match waiter.wait().await {
                Ok(Answer::Receipt(receipt)) => Ok(Settled::Receipt(receipt)),
                Ok(Answer::Response(response)) => match response.outcome {
                    Outcome::Error(error) => Err(refused_or_unknown(action_id, error)),
                    Outcome::Ok(value) => Ok(Settled::Result(value)),
                },
                Err(_) => Err(ClientError::SubmissionUncertain { action_id }),
            }
        }))
    }

    /// Subscribes to a session's event streams from the cursor the parameters name.
    ///
    /// Section 8 fixes the order: subscribe from a cursor *before* installing the snapshot, so the
    /// host can return the state at that cursor and queue everything after it. The parameters come
    /// from [`crate::cursors::Restoration::subscribe_params`], which is what keeps the cursor this
    /// asks for the one the client actually holds.
    ///
    /// # Errors
    ///
    /// Returns the host's refusal, including [`ClientError::ResyncRequired`] when the client's
    /// position is no longer usable.
    #[cfg(any(test, feature = "testing"))]
    pub async fn subscribe_events(
        &self,
        params: &kr_protocol::recovery::EventsSubscribeParams,
    ) -> Result<kr_protocol::recovery::EventsSubscribeResult> {
        self.read(Method::EventsSubscribe, params).await
    }

    /// Takes a session's snapshot and the cursor it was taken at.
    ///
    /// # Errors
    ///
    /// Returns the host's refusal.
    #[cfg(test)]
    pub async fn events_snapshot(
        &self,
        params: &kr_protocol::recovery::EventsSnapshotParams,
    ) -> Result<kr_protocol::recovery::EventsSnapshotResult> {
        self.read(Method::EventsSnapshot, params).await
    }

    /// Reads one page of a session's retained output history.
    ///
    /// # Errors
    ///
    /// Returns the host's refusal.
    #[cfg(any(test, feature = "testing"))]
    pub async fn history_page(
        &self,
        params: &kr_protocol::recovery::HistoryPageParams,
    ) -> Result<kr_protocol::recovery::HistoryPageResult> {
        self.read(Method::HistoryPage, params).await
    }

    /// Reads what an installed decoder read of one approval request and the decisions it offered.
    ///
    /// The answer is the record the host's approval ledger keeps: whose package's decoder read the
    /// request, the request's original bytes and their digest, the decisions offered in the
    /// upstream's order, the upstream's deadline and where the request stands now. It states what
    /// the decoder offered, not that the decoder read the request correctly, and the original bytes
    /// are there for a person to check the one against the other.
    ///
    /// # Errors
    ///
    /// Returns the host's refusal. A resource of another instance, one no decoder interpreted and
    /// one the host does not hold are one refusal, and the host does not say which it was.
    #[cfg(any(test, feature = "testing"))]
    pub async fn inspect_approval(
        &self,
        params: &kr_protocol::agent::AgentApprovalInspectParams,
    ) -> Result<kr_protocol::agent::AgentApprovalInspectResult> {
        self.read(Method::AgentApprovalInspect, params).await
    }

    /// Records that a consumer applied a stream's content up to `cursor`.
    ///
    /// This is the position the next subscription resumes from, so only a consumer that has folded
    /// the content into its state moves it.
    #[cfg(any(test, feature = "testing"))]
    pub async fn applied_content(&self, stream_id: &StreamId, cursor: kr_protocol::scalars::U64) {
        self.state
            .cursors
            .lock()
            .await
            .applied_content(stream_id, cursor);
    }

    /// Forgets every per-connection sequence and keeps every content position.
    ///
    /// A client that carries its cursors onto a new connection calls this: the host numbers a
    /// fresh subscription's events from its own beginning, so the previous connection's sequences
    /// would make the first event of the new one read as a duplicate.
    #[cfg(any(test, feature = "testing"))]
    pub async fn reconnected(&self) {
        self.state.cursors.lock().await.reconnected();
    }

    /// Resolves once the connection has ended, whichever end ended it.
    ///
    /// The event stream does not say so: it belongs to the session, which lives as long as a holder
    /// keeps it, so a holder that wants to know the host went away waits here.
    pub async fn closed(&self) {
        let mut ended = self.state.ended.subscribe();
        // The value is read once the subscription exists, so an end that came first is not missed.
        let _ = ended.wait_for(|ended| *ended).await;
    }

    /// How many requests wait for an answer now, which a case reads to see what a dropped call left.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn waiting_requests(&self) -> usize {
        self.state.waiters().pending.len()
    }

    /// What the host refused the connection with, when it did: the first error it answered with
    /// request identifier zero. The session ended with it, and every call was answered with it as a
    /// host's answer to the call, so a caller that must tell a refusal of the connection from a
    /// refusal of its own request asks here.
    #[must_use]
    pub fn connection_refusal(&self) -> Option<kr_protocol::error::ProtocolError> {
        self.state.waiters().refusal.clone()
    }

    /// Whether the host has refused the connection: a call whose own write failed is then answered
    /// with that refusal, which the reader has already given every waiting call.
    fn connection_was_refused(&self) -> bool {
        self.state.waiters().refusal.is_some()
    }

    /// Resolves when the host answers a request on this connection as not permitted or with an
    /// outcome it does not know, except a read sent with [`Self::read_unsignalled`], whose answer
    /// raises nothing.
    ///
    /// Either word is what a host that has withdrawn what the connection was admitted under says:
    /// it refuses everything on the connection as not permitted, and it tells a request it carried
    /// out while the connection was withdrawn that what became of it is not shown. It does not
    /// close the connection, so nothing else says the connection is dead. A holder that owns the
    /// connection uses this to ask the host again, over another connection, whether it was the
    /// connection the host withdrew; either word may also be the host's answer for the request's
    /// own reasons, which that question tells apart. What became of the request's action is
    /// decided by the answer alone, as ever, and not by this. Answers that arrive while nobody
    /// waits are kept as one, so a holder is told once it asks, and told once for any number that
    /// arrived meanwhile.
    pub async fn standing_in_doubt(&self) {
        self.state.in_doubt.notified().await;
    }

    /// Ends the session and the connection, waking every waiting call.
    ///
    /// The transition is synchronous, so a caller that drops this future still leaves the session
    /// ended and every waiter woken.
    ///
    /// The reader reads nothing more, and this returns at once. The owner of an ordered delivery
    /// ([`Session::start_ordered`]) still gets everything the reader had already taken from the
    /// connection, in order: each notification, then the end, with the cause the reader had read
    /// ([`crate::ordered::Ended`]), or as [`crate::ordered::Ended::Finished`] when it had read none,
    /// and then the channel's end. Dropping the session does the same.
    pub fn close(&self) {
        self.stop_reading();
    }

    /// Stops the reader, ends the session and closes the connection.
    fn stop_reading(&self) {
        // The signal comes first, so that a reader that finds the transport failing because of the
        // close below has already been told that the owner closed it.
        self.stop.send_replace(true);
        self.transport.close();
        self.state.end();
        if let Some(reader) = &self.reader {
            reader.abort();
        }
    }

    fn register(&self, request_id: RequestId) -> Result<Waiter> {
        register(&*self.transport, &self.state, request_id)
    }

    fn next_request_id(&self) -> RequestId {
        RequestId::new(self.next_request_id.fetch_add(1, Ordering::AcqRel))
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // A dropped session ends its connection. Leaving it open would hold the transport, its
        // streams and its queued traffic with nothing left to read or answer them.
        self.stop_reading();
    }
}

/// One outstanding mutation's place in the connection's bound.
#[derive(Debug)]
struct MutationPermit {
    state: Arc<SessionState>,
}

impl MutationPermit {
    fn acquire(state: &Arc<SessionState>) -> Result<Self> {
        let taken = state.outstanding.fetch_add(1, Ordering::AcqRel);
        if taken >= state.max_outstanding {
            state.outstanding.fetch_sub(1, Ordering::AcqRel);
            return Err(ClientError::TooManyOutstandingMutations {
                limit: usize::try_from(state.max_outstanding).unwrap_or(usize::MAX),
            });
        }
        Ok(Self {
            state: Arc::clone(state),
        })
    }
}

impl Drop for MutationPermit {
    fn drop(&mut self) {
        self.state.outstanding.fetch_sub(1, Ordering::AcqRel);
    }
}

/// One registered request, deregistered if its caller goes away before the answer arrives.
#[derive(Debug)]
struct Waiter {
    state: Arc<SessionState>,
    request_id: RequestId,
    receiver: Option<oneshot::Receiver<Answer>>,
}

impl Waiter {
    async fn wait(mut self) -> Result<Answer> {
        let Some(receiver) = self.receiver.take() else {
            unreachable!("a waiter waits once");
        };
        receiver.await.map_err(|_| ClientError::ConnectionEnded)
    }
}

impl Drop for Waiter {
    fn drop(&mut self) {
        // A cancelled call leaves nothing behind. The lock is synchronous and is never held across
        // an await, so this always removes the entry rather than hoping to.
        self.state.waiters().pending.remove(&self.request_id);
    }
}

/// Reads the control stream until it ends, routing what arrives.
///
/// `ordered` is where an ordered delivery's notifications and end go; it belongs to this task and
/// to no state that a lane or an answer shares, so the channel ends when this task does. `stopped`
/// is raised by the owner's close or drop. It stops the reading and nothing else: a notification or
/// an end that this task already holds is delivered, whatever the owner did after it was read.
async fn read_loop(
    transport: Arc<dyn ControlTransport>,
    state: Arc<SessionState>,
    ordered: Option<crate::ordered::OrderedSender>,
    mut stopped: tokio::sync::watch::Receiver<bool>,
) {
    let ended = loop {
        let read = tokio::select! {
            biased;
            () = until_raised(&mut stopped) => break Ended::Finished,
            read = transport.recv() => read,
        };
        let frame = match read {
            Ok(Some(frame)) => frame,
            // A read's end is classified by what the transport returned: each transport returns
            // the clean end for this side's own close, by its own knowledge of that close, and
            // every other error is a failure that keeps its cause, a later close or not.
            Ok(None) => break Ended::Finished,
            Err(error) => break Ended::Failed(error),
        };
        if !route(&state, frame, ordered.as_ref()).await {
            // The host's refusal of the connection is recorded before the reader stops on it; a
            // frame a client may not receive records nothing.
            let refusal = state.waiters().refusal.clone();
            break refusal.map_or(Ended::Unexpected, Ended::Refused);
        }
    };
    // The control stream has ended, so the connection goes with it: closing revokes every data
    // stream it authorised and releases the transport rather than leaving queued traffic on a
    // connection nothing is reading. Every waiter learns that its answer is not coming.
    transport.close();
    state.end();
    // Told last, behind every notification the owner of an ordered delivery was handed. This waits
    // for room in the owner's channel and holds no lock; it ends when the owner has taken the item
    // or has dropped its end. The channel ends when `ordered` is dropped here.
    if let Some(ordered) = ordered {
        ordered.end(ended).await;
    }
}

/// Resolves once the owner has closed or dropped the session.
async fn until_raised(stopped: &mut tokio::sync::watch::Receiver<bool>) {
    let _ = stopped.wait_for(|stop| *stop).await;
}

/// What a host's refusal of a mutation is, given the action the mutation carried.
///
/// A host that says it cannot establish whether the action happened has not refused it, and the
/// client holds the identifier the host's answer lacks, so the two travel together.
fn refused_or_unknown(
    action_id: ActionId,
    error: kr_protocol::error::ProtocolError,
) -> ClientError {
    if error.code.retry_category() == kr_protocol::error::RetryCategory::OutcomeUnknown {
        ClientError::OutcomeUnknown { action_id, error }
    } else {
        ClientError::from(error)
    }
}

/// Returns what one response says of the action it answered.
///
/// A result, and a refusal outside the transient and unknown-outcome categories, is the host's
/// definite word. An error whose retry category is an unknown outcome has settled nothing: the host
/// is saying it does not know whether the action happened. A transient one has not either: nothing
/// took effect now, and the same send may be tried again and may yet land.
fn word_of(response: &Response) -> HostWord {
    match &response.outcome {
        Outcome::Ok(_) => HostWord::Definite,
        Outcome::Error(error) => HostWord::of(error.code),
    }
}

/// Whether a response is one a host that withdrew what the connection was admitted under gives:
/// a refusal as not permitted, or an unknown outcome, which is how it tells a request it carried
/// out while the connection was withdrawn that what became of it is not shown.
///
/// This is about the connection and not about the action: what the response says of the action is
/// [`word_of`]'s, and the two decisions are kept apart so that neither follows from the other.
fn suggests_withdrawal(response: &Response) -> bool {
    match &response.outcome {
        Outcome::Ok(_) => false,
        Outcome::Error(error) => {
            error.code == kr_protocol::error::ErrorCode::PermissionDenied
                || HostWord::of(error.code) == HostWord::Unknown
        }
    }
}

/// Takes the host's refusal of the connection: the first error answered with request identifier
/// zero. The session ends with it, and every call, one waiting and one made later, is answered with
/// that error in the form of a host's answer to the call, in place of a connection that ended.
/// Returns whether this was the first such error; any later one changes nothing.
async fn refused_by_the_host(
    state: &Arc<SessionState>,
    error: &kr_protocol::error::ProtocolError,
) -> bool {
    let pending = {
        let mut waiters = state.waiters();
        if waiters.refusal.is_some() {
            return false;
        }
        waiters.refusal = Some(error.clone());
        waiters.ended = true;
        std::mem::take(&mut waiters.pending)
    };
    for (request_id, sender) in pending {
        let response = Response {
            request_id,
            outcome: Outcome::Error(error.clone()),
        };
        match word_of(&response) {
            HostWord::Definite => state.outcomes.lock().await.settle(request_id),
            HostWord::Transient => state.outcomes.lock().await.refuse_for_now(request_id),
            HostWord::Unknown => state.outcomes.lock().await.leave_unresolved(request_id),
        }
        let _ = sender.send(Answer::Response(response));
    }
    state.ended.send_replace(true);
    true
}

/// Routes one frame, and returns whether the session may continue.
///
/// A frame that does not belong on this ingress ends the session. The union is closed so that a
/// receiver can *name* what arrived rather than guess at it, and naming it is only worth anything
/// if the receiver then refuses it: a host that sent a client a worker's startup handshake is not
/// a host this client understands, and carrying on would mean deciding, frame by frame, which of
/// its messages to believe.
async fn route(
    state: &Arc<SessionState>,
    frame: ControlFrame,
    ordered: Option<&crate::ordered::OrderedSender>,
) -> bool {
    match frame {
        ControlFrame::Response(response) => {
            let request_id = response.request_id;
            let unsignalled = state
                .unsignalled
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&request_id);
            if suggests_withdrawal(&response) && !unsignalled {
                state.in_doubt.notify_one();
            }
            // Request identifier zero is no request of this client's, which numbers its own from
            // one: an error with it is the host's word on the connection itself, which it refuses.
            if request_id == RequestId::new(0)
                && let Outcome::Error(error) = &response.outcome
            {
                return !refused_by_the_host(state, error).await;
            }
            // A correlated answer settles the action *when it is definite*. Most are: the host
            // reached a decision about whatever the request carried, and settling it here rather
            // than in the caller means a caller that has gone away does not leave its action
            // pending for ever. An answer that says the outcome is unknown is not a decision: the
            // action stays on the unresolved list so the client can ask what became of it rather
            // than assume. A transient refusal is not a
            // decision either: the action stays, to be sent again under the same identifier.
            match word_of(&response) {
                HostWord::Definite => state.outcomes.lock().await.settle(request_id),
                HostWord::Transient => state.outcomes.lock().await.refuse_for_now(request_id),
                HostWord::Unknown => state.outcomes.lock().await.leave_unresolved(request_id),
            }
            state.answer(request_id, Answer::Response(response));
        }
        ControlFrame::Receipt(answer) => {
            let request_id = answer.request_id;
            let receipt = answer.receipt;
            {
                let mut outcomes = state.outcomes.lock().await;
                outcomes.receipts.record(receipt.clone());
                outcomes.leave_unresolved(request_id);
                if receipt.state.is_terminal()
                    && !outcomes
                        .submitted
                        .get(&receipt.action_id)
                        .is_some_and(|action| action.held)
                {
                    outcomes.forget(receipt.action_id);
                }
            }
            state.answer(request_id, Answer::Receipt(Box::new(receipt)));
        }
        ControlFrame::Notification(notification) => {
            // A gap leaves the stream owing a snapshot, which the cursors record: no later event
            // can establish a position on top of state with a hole in it. The event is still
            // delivered, because a subscriber that is rebuilding wants to know why, but a duplicate
            // is not: a subscriber that already applied it would apply it twice.
            let delivery = state.cursors.lock().await.accept(&notification);
            let broadcast = delivery != Delivery::Duplicate;
            match ordered {
                None => {
                    if broadcast {
                        let _ = state.events.send(notification);
                    }
                }
                Some(ordered) => {
                    // The broadcast and the cursors see it as on any session, and the owner of an
                    // ordered delivery gets it whole after them, however it numbers: the owner
                    // decides what a restarted sequence means. The wait for room in the owner's
                    // channel holds no lock.
                    if broadcast && state.events.receiver_count() > 0 {
                        let _ = state.events.send(notification.clone());
                    }
                    ordered.deliver(notification).await;
                }
            }
        }
        ControlFrame::Event(ControlEvent::ActionWindowRenewed(window)) => {
            {
                let mut issued = state
                    .issued_windows
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if !issued.contains(&window.action_window_id) {
                    issued.push(window.action_window_id.clone());
                }
            }
            state.action_window.send_replace(Issued {
                window,
                received_at: tokio::time::Instant::now(),
            });
        }
        ControlFrame::Event(ControlEvent::Keepalive) => {}
        // The events of a worker's input lane belong to the control daemon's link to a worker.
        ControlFrame::Event(
            ControlEvent::InputWindow(_)
            | ControlEvent::InputCredit(_)
            | ControlEvent::InputLaunchReserved(_),
        ) => return false,
        // A client never receives a request or a mutation: the host does not call the client. The
        // rest of the union belongs to the host's own local endpoints — the local opening frames,
        // a worker's startup handshake, the generation and revision exchange, and a mutation one
        // host process forwarded to another. None of them is a frame a network peer may send a
        // client. They are named rather than swept up by a wildcard, so a variant added later has
        // to be decided here instead of quietly joining this list.
        ControlFrame::Request(_)
        | ControlFrame::Mutation(_)
        | ControlFrame::Hello(_)
        | ControlFrame::HelloAck(_)
        | ControlFrame::Rendezvous(_)
        | ControlFrame::LaunchSpec(_)
        | ControlFrame::WorkerReady(_)
        | ControlFrame::WorkerFailed(_)
        | ControlFrame::VerifyChallenge(_)
        | ControlFrame::VerifyProof(_)
        | ControlFrame::ControllerRole(_)
        | ControlFrame::GenerationChallenge(_)
        | ControlFrame::GenerationToken(_)
        | ControlFrame::GenerationAccepted(_)
        | ControlFrame::AuthorityRevision(_)
        | ControlFrame::AuthorityRevisionAck(_)
        | ControlFrame::LocalAccess(_)
        | ControlFrame::LocalAccessAck(_)
        // A daemon's plugin admissions and a worker's report on them are that pair's own.
        | ControlFrame::PluginAdmissions(_)
        | ControlFrame::PluginAdmissionsAck(_)
        // A worker's request for the plugin runtime and the daemon's answer are that pair's own.
        | ControlFrame::PluginRuntimeWanted(_)
        | ControlFrame::PluginRuntimeState(_)
        | ControlFrame::DraftWanted(_)
        | ControlFrame::DraftAnswer(_)
        | ControlFrame::Forwarded(_)
        | ControlFrame::ForwardedRead(_)
        // A marked retained answer travels between a host and a worker, never to a client: what a
        // client submitted is answered as its own action, retained or performed.
        | ControlFrame::RetainedResponse(_)
        | ControlFrame::AcceptanceDelivered(_)
        // The control daemon's attention link to a worker, which is a local endpoint's too.
        | ControlFrame::AttentionSources(_)
        | ControlFrame::AttentionSourcePage(_)
        | ControlFrame::AttentionText(_)
        | ControlFrame::AttentionTextAnswer(_)
        | ControlFrame::AttentionBarrier(_)
        | ControlFrame::AttentionBarrierAcknowledged(_)
        // The control daemon's privacy notice to a worker and the worker's answer.
        | ControlFrame::PrivacyGeneration(_)
        | ControlFrame::PrivacyGenerationAck(_)
        // The control daemon's request for a session's description facts, and the worker's page.
        | ControlFrame::DescriptionFacts(_)
        | ControlFrame::DescriptionFactsPage(_)
        // The control daemon's request that a worker perform the disclosed checks, and the
        // worker's findings.
        | ControlFrame::DesktopChecks(_)
        | ControlFrame::DesktopChecksAnswer(_)
        // The binding of a worker's input lane and the worker's answer: the control daemon's.
        | ControlFrame::InputLane(_)
        | ControlFrame::InputLaneReady(_)
        // The control daemon's three calls about an offered file, and the worker's answers.
        | ControlFrame::OfferSource(_)
        | ControlFrame::OfferSourceAnswer(_)
        | ControlFrame::OfferConfirm(_)
        | ControlFrame::OfferConfirmAnswer(_)
        | ControlFrame::OfferClose(_)
        | ControlFrame::OfferCloseAnswer(_) => return false,
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::rendering::{NEVER_RENDERED, renders_only};

    fn receipt() -> Receipt {
        Receipt {
            action_id: ActionId::new(kr_protocol::scalars::Uuid::from_bytes([1; 16])),
            actor_id: kr_protocol::ids::ActorId::new("device:test").expect("a principal"),
            method: Method::SessionCreate.into(),
            method_version: kr_protocol::method::MethodVersion::V1,
            revision: kr_protocol::scalars::U64::new(2),
            state: kr_protocol::receipt::ReceiptState::Dispatching,
            reason: Nullable::null(),
            payload_digest: kr_protocol::scalars::Digest256::from_bytes([0; 32]),
            accepted_deadline_ms: Nullable::null(),
            error: Nullable::null(),
            error_withheld: false,
            updated_at_ms: kr_protocol::scalars::TimestampMs::new(0),
        }
    }

    /// An answer and a settlement render which kind they are and, for a receipt, the action and
    /// its state, exactly: never a result a host sent.
    #[test]
    fn an_answer_and_a_settlement_render_only_their_kind_and_the_receipts_place() {
        let result =
            ParamsValue::from_typed(&BTreeMap::from([("text", NEVER_RENDERED)])).expect("a result");
        let receipt_rendered = "Receipt{action_id:ActionId(Uuid(\
                                01010101-0101-0101-0101-010101010101)),state:Dispatching,..}";
        renders_only(&Settled::Result(result.clone()), "Result(..)");
        renders_only(&Settled::Receipt(Box::new(receipt())), receipt_rendered);
        renders_only(
            &Answer::Response(kr_protocol::envelope::Response {
                request_id: RequestId::new(1),
                outcome: kr_protocol::envelope::Outcome::Ok(result),
            }),
            "Response(..)",
        );
        renders_only(&Answer::Receipt(Box::new(receipt())), receipt_rendered);
    }
}
