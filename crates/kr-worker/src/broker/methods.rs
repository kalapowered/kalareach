//! The method groups the broker serves: agent state, the five agent mutations and the plugin
//! action call.
//!
//! Section 23's authority table says what each group requires, and this is where the half that is
//! about *this instance* is decided. The half that is about the *actor* is the method registry's,
//! and the worker's service asks that before anything here runs; the two are separate because a
//! caller can hold every right in the table and still be acting on a conversation that changed
//! underneath it.
//!
//! * **Agent state** binds to the exact instance, answers with the capability evidence it was
//!   answered under, and says how much the history filter withheld and whether a range was
//!   evicted.
//! * **Agent mutations** are five methods with five rights, and every one of them carries the
//!   binding revision it was prepared against. A revision behind the one in force is
//!   `STALE_SESSION`; a draft that moved is `DRAFT_CONFLICT`.
//! * **Plugin actions** check the registered action, the grant it declares, its effect class and
//!   the draft and request preconditions before an action token is issued.

use kr_protocol::agent::{
    AgentApprovalInspectParams, AgentApprovalInspectResult, AgentApprovalRespondParams,
    AgentApprovalRespondResult, AgentBindingState, AgentCancelParams, AgentCapabilitiesParams,
    AgentCapabilitiesResult, AgentCommand, AgentCommandsParams, AgentCommandsResult,
    AgentMutationResult, AgentMutationTarget, AgentPromptParams, AgentSnapshotParams,
    AgentSnapshotResult, AgentSteerParams, AgentSubject, AgentTerminalCommand,
    AgentTerminalCommandsParams, AgentTerminalCommandsResult, AgentTerminalCommandsState,
    ConversationService, PluginActionInvokeParams, PluginActionInvokeResult,
};
use kr_protocol::authority::EffectClass;
use kr_protocol::broker::{ActionName, ActionProvenance, ActionToken, BrokerGrant, BrokerGrants};
use kr_protocol::gateway::{PendingResource, PendingState, RichOperation};
use kr_protocol::ids::{
    ActorId, AgentBindingRevision, ApplicationInstanceId, BrokerBindingId, CapabilityId, GrantId,
    SessionId, StreamCursor,
};
use kr_protocol::scalars::{Nullable, TimestampMs, U64};
use kr_protocol::semantic::{SemanticContinuation, SemanticLimit};

use crate::broker::arbitration::Claim;
use crate::broker::connectors::{ConnectorSources, qualified_build};
use crate::broker::error::{BrokerError, Result};
use crate::broker::semantic::{HistoryFilter, SnapshotCarried};
use crate::broker::tokens::Invocation;
use crate::broker::{Broker, DispatchAdmission};

/// The broker's own mark on a prepared operation. Nothing outside the broker can make one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Admitted(());

impl Admitted {
    pub(crate) const fn new() -> Self {
        Self(())
    }
}

/// One prepared operation, on its way to the upstream.
#[derive(Clone, Debug)]
pub struct UpstreamRequest {
    /// Proof that the broker built this request.
    ///
    /// A prepared operation is what a transport is given to send. Only the broker's own admission
    /// makes one, so nothing outside it can assemble an operation and hand it to a transport as
    /// though this host had admitted it.
    #[allow(dead_code)]
    pub(crate) admitted: Admitted,
    /// The instance it acts on.
    pub application_instance_id: ApplicationInstanceId,
    /// The binding revision it was admitted at.
    pub binding_revision: kr_protocol::ids::AgentBindingRevision,
    /// What it asks for.
    pub operation: RichOperation,
    /// The conversation it acts in: the one the binding named when it was admitted, where the
    /// binding names one.
    pub thread_id: Option<kr_protocol::ids::AgentThreadId>,
    /// The turn it acts on, where it acts on one.
    pub turn_id: Option<kr_protocol::ids::AgentTurnId>,
    /// What the operation is, with everything the connector needs to encode it.
    pub body: UpstreamBody,
}

impl UpstreamRequest {
    /// What a channel's queue would take for this request, in the words of a refusal.
    pub(crate) const fn taking(&self) -> &'static str {
        match self.body {
            UpstreamBody::Prompt { .. } => "message",
            _ => "answer",
        }
    }
}

/// What one prepared operation actually asks for.
///
/// It is a union rather than bytes because the connector encodes it, and a connector cannot encode
/// what it was not told: an approval needs the request it answers and the decision chosen, and a
/// plugin action needs the package, the action and the draft it acts on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpstreamBody {
    /// A prompt, by the draft it lives in or the text it carries.
    Prompt {
        /// The draft, when the prompt is one.
        draft_id: Option<kr_protocol::ids::DraftId>,
        /// The text, when the prompt travels inline.
        text: Option<String>,
        /// Who sent it, as the host verified it.
        sender: crate::broker::channel_prompt::PromptSender,
        /// The files the prompt carries, each with the read grant its path names, in the order
        /// the person attached them. A connector whose table states no place for files refuses
        /// a prompt that carries any, and a channel carries none.
        attachments: Vec<crate::broker::ClaimedAttachment>,
    },
    /// Steering text for the turn the request names.
    Steer {
        /// What to steer with.
        text: String,
    },
    /// A cancellation of the turn the request names.
    Cancel,
    /// An answer to one pending approval.
    Approval {
        /// The resource being answered.
        resource_id: kr_protocol::ids::PendingResourceId,
        /// The upstream's own identifier for the request.
        upstream_request_id: kr_protocol::ids::UpstreamRequestId,
        /// The method the original request named.
        method: kr_protocol::ids::UpstreamMethod,
        /// The decision, one of the ones the request offered.
        option_id: String,
        /// The answer the core prepared from the connection's own qualified table.
        ///
        /// It names the connection the answer goes out on, so a connector cannot answer a
        /// resource other than the one that was admitted.
        response: crate::broker::gateway::PreparedResponse,
    },
    /// A registered plugin action.
    PluginAction {
        /// The package whose action it is.
        plugin_id: kr_protocol::ids::PluginId,
        /// The action.
        action: ActionName,
        /// The draft it acts on, where it acts on one.
        draft_id: Option<kr_protocol::ids::DraftId>,
        /// The revision that draft stood at when the invocation was admitted.
        ///
        /// The identifier alone does not say what it denotes: a draft that moves afterwards keeps
        /// its identifier and changes its content. The revision the host checked travels with it,
        /// so the upstream acts on the draft this invocation was admitted against or on nothing.
        draft_revision: Option<kr_protocol::scalars::U64>,
        /// The attachment an offer claimed from that draft, with the grant over its file.
        ///
        /// The receiver of the request reads the file the grant names and checks it against the
        /// digest and size here before it acknowledges the request, so that an acknowledgement
        /// follows the file being available to it.
        attachment: Option<crate::broker::ClaimedAttachment>,
        /// The action's own parameters, canonically encoded.
        parameters: Vec<u8>,
        /// The operation the validated plan prepares.
        ///
        /// It is absent until a plan has been validated against this invocation, and what is
        /// transmitted carries it, so the frame names the operation the host checked rather than
        /// only the action the caller asked for.
        operation: Option<kr_protocol::broker::PreparedOperation>,
        /// The action token this invocation runs under.
        ///
        /// Section 11 binds it to the actor, the grant, the revision, the action and the parameter
        /// hash, and the component that prepares the effect receives it: an effect plan may use
        /// only what this invocation permits.
        token: Option<ActionToken>,
    },
}

/// What the upstream answered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpstreamOutcome {
    /// The upstream's own identifier for the operation, where it gave one.
    pub upstream_request_id: Option<kr_protocol::ids::UpstreamRequestId>,
    /// The turn it applies to, where the upstream named one.
    pub turn_id: Option<kr_protocol::ids::AgentTurnId>,
    /// How the operation actually reached the upstream.
    pub provenance: ActionProvenance,
}

/// One prepared operation a transport has taken and has not finished with.
///
/// Handing bytes to a queue, writing them to a socket and the upstream acting on them are three
/// different facts, and a transport that answered the first as though it were the third would let
/// a receipt say `applied` for an operation that never left this host. So a transport answers with
/// this, and what comes back from it is what the upstream actually did. A channel's completed
/// write is not that: the channel reports it as [`BrokerError::ChannelEnd`], which settles
/// `unknown`.
pub struct PendingTransmission {
    flight: Flight,
    /// What an operation that was given up on claims the upstream's answer with, where the
    /// transport can say one came late.
    late: Option<crate::broker::duplex::LateHandle>,
}

enum Flight {
    /// The transport has already done everything it is going to do.
    Settled(Result<UpstreamOutcome>),
    /// The transport will say later.
    Carried(std::pin::Pin<Box<dyn core::future::Future<Output = Result<UpstreamOutcome>> + Send>>),
}

impl core::fmt::Debug for PendingTransmission {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match &self.flight {
            Flight::Settled(outcome) => formatter
                .debug_tuple("PendingTransmission::Settled")
                .field(outcome)
                .finish(),
            Flight::Carried(_) => formatter.write_str("PendingTransmission::Carried"),
        }
    }
}

impl PendingTransmission {
    /// A transport that has already finished with this operation.
    #[must_use]
    pub const fn settled(outcome: Result<UpstreamOutcome>) -> Self {
        Self {
            flight: Flight::Settled(outcome),
            late: None,
        }
    }

    /// A transport that will say what the upstream did once it knows.
    #[must_use]
    pub fn carried(
        work: impl core::future::Future<Output = Result<UpstreamOutcome>> + Send + 'static,
    ) -> Self {
        Self {
            flight: Flight::Carried(Box::pin(work)),
            late: None,
        }
    }

    /// Says what an operation that is given up on claims the upstream's late answer with.
    #[must_use]
    pub fn with_late(mut self, late: crate::broker::duplex::LateHandle) -> Self {
        self.late = Some(late);
        self
    }

    /// Returns what an operation that is given up on claims the upstream's late answer with,
    /// where the transport has one.
    #[must_use]
    pub fn late_handle(&self) -> Option<crate::broker::duplex::LateHandle> {
        self.late.clone()
    }

    /// Waits for the transport to say what the upstream did.
    ///
    /// # Errors
    ///
    /// Returns whatever the transport could not establish. `UPSTREAM_UNAVAILABLE` covers a frame
    /// that did not go, one that went in part and one the upstream never answered; section 11
    /// forbids opening a second backend or replaying an unknown request instead.
    pub async fn outcome(self) -> Result<UpstreamOutcome> {
        match self.flight {
            Flight::Settled(outcome) => outcome,
            Flight::Carried(work) => work.await,
        }
    }
}

/// What carries a prepared operation to one upstream.
///
/// The broker decides whether an operation may happen. This is what makes it happen, and it is a
/// seam because the thing that implements it is a connector's: section 12's bundled adapters are
/// the plugins repository's, and each one drives its own upstream over its own transport.
///
/// An instance with nothing bound here has no upstream this host can reach, and its mutations are
/// refused before the dispatch marker rather than reported as applied.
pub trait UpstreamDispatch: Send + Sync + core::fmt::Debug {
    /// Answers whether this transport can carry one operation at all, before anything is marked.
    ///
    /// Section 9 makes a refusal this host can decide a rejection rather than an outcome nobody
    /// can establish, and "this upstream has no method for steering" is such a refusal. It is
    /// asked during admission, so an operation the connector cannot encode is refused before the
    /// dispatch marker rather than discovered when the bytes were due.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::UnsupportedCapability`] for an operation this upstream's tables
    /// name no method for, or name one this build does not support.
    fn admit(&self, request: &UpstreamRequest) -> Result<()>;

    /// Hands one prepared operation to the transport.
    ///
    /// What comes back is the transmission, not its outcome: the operation has been taken, and
    /// [`PendingTransmission::outcome`] is what says whether it reached the upstream and what the
    /// upstream did with it.
    ///
    /// # Errors
    ///
    /// Returns whatever refuses the operation before anything is queued for it, which is the only
    /// point at which a transport can still refuse one outright.
    fn submit(&self, request: &UpstreamRequest) -> Result<PendingTransmission>;

    /// Does what [`UpstreamDispatch::submit`] does, for a caller that stops waiting for it at a
    /// deadline of its own.
    ///
    /// A transport that queues the operation for a channel says so through `gate` at the moment
    /// its queue takes it, and not by what it returns: the call can still be running when the
    /// caller gives up, and what it returns after that is nobody's to read. One that queues
    /// nothing of the kind has nothing to say, which is what this does.
    ///
    /// # Errors
    ///
    /// Returns what [`UpstreamDispatch::submit`] does.
    fn submit_gated(
        &self,
        request: &UpstreamRequest,
        gate: &SubmitGate,
    ) -> Result<PendingTransmission> {
        let _ = gate;
        self.submit(request)
    }

    /// How an operation this transport carries is recorded as having reached the application: a
    /// typed request is one the application answers, and a transport that writes on a bridge's
    /// channel says so.
    fn provenance(&self) -> ActionProvenance {
        ActionProvenance::UpstreamTypedRpc
    }

    /// Whether this transport queues `request` through the gate it is handed in
    /// [`UpstreamDispatch::submit_gated`].
    ///
    /// A caller that stops waiting for such a transport before its queue took the operation can
    /// say that nothing was sent. For any other transport it can only say that it does not know.
    fn queues_through_gate(&self, request: &UpstreamRequest) -> bool {
        let _ = request;
        false
    }
}

/// What the caller of a transport's call and the transport agree on about one operation: whether
/// the transport's queue has taken it.
///
/// The call that queues an operation runs on a thread of its own, and the caller waits for it only
/// until a deadline. A queue that took the operation just before the deadline is a fact the
/// caller must not lose with the call's return, and a queue that has not taken it by the deadline
/// must never take it after. Both are decided under one lock: the transport queues through
/// [`SubmitGate::queue`], and the caller's decision to stop waiting is [`SubmitGate::give_up`], so
/// exactly one of them is first.
#[derive(Debug, Default)]
pub struct SubmitGate {
    state: std::sync::Mutex<GateState>,
    /// Where this host's own tests stop the call that queued the operation, after the queue took
    /// it and before the call returns. Compiled away in every shipped build.
    #[cfg(feature = "testing")]
    after_queueing:
        std::sync::Mutex<Option<(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>)>>,
}

#[derive(Debug, Default)]
enum GateState {
    /// Nothing has queued the operation, and the caller still waits.
    #[default]
    Open,
    /// A channel's queue took the operation, and what it ends as is `detail`.
    Queued(String),
    /// The caller stopped waiting before any queue took the operation.
    GivenUp,
}

impl SubmitGate {
    /// Queues one operation with `queue`, which must not wait for anything, unless the caller has
    /// stopped waiting; a queue that takes it is a channel's, so the operation ends as a channel's
    /// end, with `detail`, whenever the caller stops waiting for it. `taking` names what the queue
    /// would have taken, for the words of the refusal when the caller stopped first.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::NotTransmitted`] when the caller stopped waiting first, and what
    /// `queue` returns.
    pub fn queue<T>(
        &self,
        detail: &str,
        taking: &str,
        queue: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if matches!(*state, GateState::GivenUp) {
            return Err(Self::stopped_waiting(taking));
        }
        let queued = queue()?;
        *state = GateState::Queued(detail.to_owned());
        drop(state);
        #[cfg(feature = "testing")]
        self.at_queueing_pause();
        Ok(queued)
    }

    /// What a caller is told when it stopped waiting before a channel's queue took `taking`, which
    /// is an answer or a message: nothing was sent.
    pub(crate) fn stopped_waiting(taking: &str) -> BrokerError {
        BrokerError::NotTransmitted(Box::new(BrokerError::UpstreamUnavailable {
            detail: format!(
                "The worker stopped waiting before the channel's queue took the {taking}. \
                 Nothing was sent."
            ),
        }))
    }

    /// Stops waiting for the operation. Returns the channel end it is if a queue took it, and
    /// otherwise stops any queue taking it afterwards.
    pub fn give_up(&self) -> Option<BrokerError> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let GateState::Queued(detail) = &*state {
            return Some(BrokerError::ChannelEnd {
                detail: detail.clone(),
            });
        }
        *state = GateState::GivenUp;
        None
    }

    /// Arms the pause for the next call that queues through this gate.
    #[cfg(feature = "testing")]
    pub(crate) fn arm_after_queueing(
        &self,
        pause: Option<(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>)>,
    ) {
        *self
            .after_queueing
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = pause;
    }

    /// Waits, blocking this thread, at an armed pause after the queue took the operation.
    #[cfg(feature = "testing")]
    fn at_queueing_pause(&self) {
        let armed = self
            .after_queueing
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some((arrived, go)) = armed {
            let _ = arrived.send(());
            let _ = go.recv();
        }
    }
}

/// Which component is answerable for one mutation reaching its upstream.
///
/// A fault disables the rich capabilities of the binding it happened to, and section 11 keeps
/// native traffic out of it. What that means for a mutation is decided here: the mutation is
/// checked against *its own* provider rather than against the instance's bindings as a set, so an
/// unrelated component that is still working cannot admit one through a component that is not.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Responsible {
    /// The instance's own transport carries it and no component gives it its meaning.
    ///
    /// A prompt, a steer and a cancellation are this: they are encoded by the connector that owns
    /// the connection, not by a component the broker holds a binding for.
    Transport,
    /// One component: the decoder that interpreted an approval, or the package whose action runs.
    Binding(BrokerBindingId),
}

/// The one transmission an admission authorises, and everything that authorises it.
///
/// It is private and it is consumed. A caller that takes it holds the only authority to transmit
/// this operation and, where the operation answers a pending resource, the only authority to
/// settle it. That is the difference a flag cannot make: a boolean says something was checked, and
/// this *is* the checked operation, with the bytes, the transport, the claim and the effect plan
/// that were admitted together.
#[derive(Debug)]
struct ExecutionPermit {
    /// The exact operation, with the arguments and resources it will execute.
    request: UpstreamRequest,
    /// What carries it, chosen when it was admitted.
    dispatch: std::sync::Arc<dyn UpstreamDispatch>,
    /// The claim that settles the resource this answer resolves, for the caller that transmits it.
    settlement: Option<Claim>,
    /// The approval it answers, as the broker admitted it.
    approval: Option<DispatchAdmission>,
    /// The token this invocation runs under.
    token: Option<ActionToken>,
    /// The draft this invocation was admitted against, as it stood then.
    draft: Option<crate::broker::DraftSnapshot>,
    /// The action declaration the admission checked, as it stood then.
    declared: Option<RegisteredAction>,
    /// The effect plan the component prepared, as validated against that token.
    ///
    /// A plugin action without one is not executable. The permit carries the plan rather than a
    /// flag saying one was seen, so what transmits is what was validated.
    plan: Option<kr_protocol::broker::PreparedEffect>,
    /// What counts this action as open work of its binding for as long as the permit is held.
    open: Option<OpenAction>,
}

/// One plugin action that a binding admitted and that nothing has sent or given up yet.
///
/// The binder's count of a binding's open work reads it: a binding that is due to end stays until
/// its admitted actions have gone, because the repeat asks the binding's grants and a binding that
/// is gone has none to ask. It is counted from the token's spend and it stops counting when it is
/// dropped. Until the permit is taken it is the permit's. Then it stays with the work that can
/// still ask the repeat or make the call: the thread that makes the transport's call holds it
/// ([`TakenAction::open_work`]) until its work has ended, whether its call returned, its repeat
/// refused the action, or it never started, so a deadline that stops the caller's wait does not
/// end the count. It is also dropped when the permit is given up or lost before any call. An
/// approval is counted by the resource it settles and never by this, so a request is not counted
/// twice.
#[derive(Debug)]
pub(crate) struct OpenAction {
    count: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

impl OpenAction {
    /// Counts one more open action in `count`.
    pub(crate) fn counted_in(count: std::sync::Arc<std::sync::atomic::AtomicUsize>) -> Self {
        count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Self { count }
    }
}

impl Drop for OpenAction {
    fn drop(&mut self) {
        self.count.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// The package grants that a plugin action's admission required of its binding.
///
/// The token's spend required the grant the action declares, and the effect's validation required
/// the grant the prepared operation needs. A narrower installation removes a grant at once and
/// moves no revision, so every later ask of the same admission puts the same question again, and
/// [`crate::broker::BrokerState::check_package_grants`] answers it from the binding's grants
/// alone, for the first admission and for each of them.
#[derive(Clone, Debug)]
pub(crate) struct PackageGrants {
    binding_id: BrokerBindingId,
    required: BrokerGrants,
}

impl PackageGrants {
    /// What the binding must hold for one grant.
    pub(crate) fn requiring(binding_id: BrokerBindingId, grant: BrokerGrant) -> Self {
        Self {
            binding_id,
            required: BrokerGrants::granted([grant]),
        }
    }

    /// The same, and one more grant.
    fn and(&self, grant: BrokerGrant) -> Self {
        let mut required = self.required.clone();
        required.insert(grant);
        Self {
            binding_id: self.binding_id,
            required,
        }
    }

    pub(crate) const fn binding_id(&self) -> BrokerBindingId {
        self.binding_id
    }

    pub(crate) const fn required(&self) -> &BrokerGrants {
        &self.required
    }
}

/// Permission to carry one agent mutation to its upstream, and everything it was admitted against.
///
/// Only the broker's own admissions make one, under its own lock, in one operation with the
/// checks. A caller holding one is therefore a caller whose complete invocation was valid against
/// the state the broker had at a single moment: a fence, a suspension, a turn change or a
/// capability invalidation cannot land *inside* that moment. What can land after it is what the
/// resource's own reservation answers: the admission holds the one transmission the resource has,
/// so a change that arrives later cannot turn this answer into a second one. An invocation whose
/// component returns a plan afterwards is a separate matter, and `validate_effect` rechecks the
/// present for it.
///
/// It carries the transport rather than naming it, so the submission does not have to go back to
/// the broker to find one, which is what lets a caller release its own locks before it transmits.
///
/// What it holds is one execution permit, taken once. Everything else on it is a fact a caller may
/// read and none of it is authority.
#[derive(Debug)]
pub struct MutationAdmission {
    permit: std::sync::Mutex<Option<ExecutionPermit>>,
    application_instance_id: ApplicationInstanceId,
    binding_revision: AgentBindingRevision,
    operation: RichOperation,
    responsible: Responsible,
    capability: Option<CapabilityId>,
    admitted_at: TimestampMs,
    provenance: ActionProvenance,
    /// The resource this answer resolves, where it answers one.
    resource_id: Option<kr_protocol::ids::PendingResourceId>,
    /// The action this invocation runs, where it runs one.
    action: Option<ActionName>,
    /// The turn the operation was admitted against, where it acts on one.
    turn_id: Option<kr_protocol::ids::AgentTurnId>,
    /// The deadline the host accepted for the action this admission carries out, once the host has
    /// said which one it is.
    accepted: Option<AcceptedUntil>,
    /// When the resource this answer resolves stops accepting an answer, where it has a deadline.
    resource_deadline: Option<TimestampMs>,
    /// The package grants the admission of a plugin action required, which the effect's validation
    /// adds to. It is not part of the permit, which the take consumes: the asks that follow the
    /// take read it.
    package: std::sync::Mutex<Option<PackageGrants>>,
}

/// What an admission is made against, and what a permit was admitted against, copied out of its
/// admission so that the broker's checks can be asked again on the thread that makes the
/// transport's call, where the permit itself cannot go.
///
/// It is the whole of what `BrokerState::checks` reads besides the broker's own
/// state and what the first admission adds to the question (`Ask::First`), so the admission and
/// every later ask put the same question.
#[derive(Clone, Debug)]
pub struct AdmittedAgainst {
    application_instance_id: ApplicationInstanceId,
    binding_revision: AgentBindingRevision,
    resource_id: Option<kr_protocol::ids::PendingResourceId>,
    /// The deadline the host accepted for the action this admission carries out, with the clock it
    /// is measured on, where the admission was made for one.
    accepted: Option<AcceptedUntil>,
    /// When the pending resource this admission answers stops accepting an answer.
    resource_deadline: Option<TimestampMs>,
    /// The package grants a plugin action's admission required, where it is one.
    package: Option<PackageGrants>,
}

/// Which ask of the broker's checks this is.
///
/// A component that stops being answerable, and a capability whose evidence lapses, say whether
/// rich work would work from now on. A revocation or a fault ends them without ending what the
/// broker already admitted, which finishes: so the first admission asks them and no later ask does.
/// An image refusal also withdraws evidence, but it holds the instance as well, and every later
/// ask refuses a held instance.
/// A package grant is authority, which a narrower installation removes at once: from the token's
/// spend on, every ask asks the grants a plugin action's admission required (the first ask has no
/// set yet, and the spend asks the action's grant), and an action whose grant is gone is refused
/// there, with nothing sent.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Ask<'a> {
    /// The first admission of a mutation, which also asks the component answerable for the
    /// dispatch and the capability the operation depends on.
    First {
        responsible: Responsible,
        capability: Option<&'a CapabilityId>,
    },
    /// Every later ask of an admission: the permit, the take and the marker.
    Again,
}

/// The deadline the host accepted for an action, on the continuous clock it was derived on.
#[derive(Clone, Debug)]
struct AcceptedUntil {
    clock: std::sync::Arc<dyn kr_transport::clock::ContinuousClock>,
    deadline: kr_transport::clock::ContinuousInstant,
}

/// The refusal for an answer that reaches a resource after its upstream deadline.
fn upstream_deadline_passed(
    resource_id: kr_protocol::ids::PendingResourceId,
    deadline: TimestampMs,
) -> BrokerError {
    BrokerError::PreconditionFailed {
        detail: format!(
            "{resource_id}'s upstream deadline passed at {}, so this answer would reach nothing",
            deadline.get()
        ),
    }
}

impl AdmittedAgainst {
    /// What a mutation is admitted against, before the admission exists: the instance and the
    /// binding revision the caller named.
    pub(crate) const fn new(
        application_instance_id: ApplicationInstanceId,
        binding_revision: AgentBindingRevision,
    ) -> Self {
        Self {
            application_instance_id,
            binding_revision,
            resource_id: None,
            accepted: None,
            resource_deadline: None,
            package: None,
        }
    }

    /// Refuses where a deadline that bounds this operation has passed.
    ///
    /// The accepted deadline is read on its own clock and the resource's on the wall clock reading
    /// the caller passes. Both are read by a caller that holds nothing between the reading and
    /// what the operation does next, so a deadline that ended while locks were waited for is
    /// seen here.
    ///
    /// # Errors
    ///
    /// Returns the refusal the admission gave for the same deadline: [`BrokerError::PermissionDenied`]
    /// for the accepted deadline and [`BrokerError::PreconditionFailed`] for the resource's.
    pub(crate) fn require_in_time(&self, wall_now: TimestampMs) -> Result<()> {
        if let Some(accepted) = self.accepted.as_ref()
            && accepted.clock.now() >= accepted.deadline
        {
            return Err(BrokerError::denied(
                crate::action::window::ACCEPTED_DEADLINE_PASSED,
            ));
        }
        if let (Some(resource_id), Some(deadline)) = (self.resource_id, self.resource_deadline)
            && deadline.get() <= wall_now.get()
        {
            return Err(upstream_deadline_passed(resource_id, deadline));
        }
        Ok(())
    }

    const fn application_instance_id(&self) -> ApplicationInstanceId {
        self.application_instance_id
    }

    const fn binding_revision(&self) -> AgentBindingRevision {
        self.binding_revision
    }

    const fn resource_id(&self) -> Option<kr_protocol::ids::PendingResourceId> {
        self.resource_id
    }

    /// The package grants the admission required of its binding, where it is a plugin action.
    pub(crate) const fn package(&self) -> Option<&PackageGrants> {
        self.package.as_ref()
    }
}

impl MutationAdmission {
    /// What this admission was made against, for the broker's checks to be asked again.
    #[must_use]
    pub fn admitted_against(&self) -> AdmittedAgainst {
        AdmittedAgainst {
            application_instance_id: self.application_instance_id,
            binding_revision: self.binding_revision,
            resource_id: self.resource_id,
            accepted: self.accepted.clone(),
            resource_deadline: self.resource_deadline,
            package: self.package_held().clone(),
        }
    }

    /// Records the deadline the host accepted for the action this admission carries out, on the
    /// clock it was derived on, so that the broker asks it again where an effect lands.
    pub(crate) fn hold_to_accepted_deadline(
        &mut self,
        clock: std::sync::Arc<dyn kr_transport::clock::ContinuousClock>,
        deadline: kr_transport::clock::ContinuousInstant,
    ) {
        self.accepted = Some(AcceptedUntil { clock, deadline });
    }

    pub(crate) fn new(
        request: UpstreamRequest,
        dispatch: std::sync::Arc<dyn UpstreamDispatch>,
        responsible: Responsible,
        capability: Option<CapabilityId>,
        admitted_at: TimestampMs,
    ) -> Self {
        Self {
            application_instance_id: request.application_instance_id,
            binding_revision: request.binding_revision,
            operation: request.operation,
            responsible,
            capability,
            admitted_at,
            provenance: dispatch.provenance(),
            resource_id: None,
            action: None,
            turn_id: request.turn_id.clone(),
            accepted: None,
            resource_deadline: None,
            package: std::sync::Mutex::new(None),
            permit: std::sync::Mutex::new(Some(ExecutionPermit {
                request,
                dispatch,
                settlement: None,
                approval: None,
                token: None,
                draft: None,
                declared: None,
                plan: None,
                open: None,
            })),
        }
    }

    fn package_held(&self) -> std::sync::MutexGuard<'_, Option<PackageGrants>> {
        self.package
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Records what the admission of a plugin action required of its binding, and counts the
    /// action as open work of that binding until its permit is dropped.
    pub(crate) fn with_package(self, package: PackageGrants, open: OpenAction) -> Self {
        if let Some(permit) = self.held().as_mut() {
            permit.open = Some(open);
        }
        *self.package_held() = Some(package);
        self
    }

    /// What the admission required of its binding, with the grant a prepared operation needs.
    pub(crate) fn package_needing(&self, grant: BrokerGrant) -> Option<PackageGrants> {
        self.package_held()
            .as_ref()
            .map(|package| package.and(grant))
    }

    /// Records what the effect's validation required of the binding, in what the admission holds.
    pub(crate) fn hold_package(&self, package: PackageGrants) {
        *self.package_held() = Some(package);
    }

    fn held(&self) -> std::sync::MutexGuard<'_, Option<ExecutionPermit>> {
        self.permit
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(crate) fn with_body(self, body: UpstreamBody) -> Self {
        if let Some(permit) = self.held().as_mut() {
            permit.request.body = body;
        }
        self
    }

    pub(crate) fn with_approval(mut self, claim: Claim, admission: DispatchAdmission) -> Self {
        self.provenance = admission.provenance;
        self.resource_id = Some(admission.resource.resource_id);
        self.resource_deadline = admission.resource.deadline_ms.as_ref().copied();
        if let Some(permit) = self.held().as_mut() {
            permit.settlement = Some(claim);
            permit.approval = Some(admission);
        }
        self
    }

    pub(crate) fn with_draft(self, draft: Option<crate::broker::DraftSnapshot>) -> Self {
        if let Some(permit) = self.held().as_mut() {
            permit.draft = draft;
        }
        self
    }

    pub(crate) fn with_declaration(self, declared: RegisteredAction) -> Self {
        if let Some(permit) = self.held().as_mut() {
            permit.declared = Some(declared);
        }
        self
    }

    pub(crate) fn with_action_token(mut self, token: ActionToken) -> Self {
        self.action = Some(token.action.clone());
        if let Some(permit) = self.held().as_mut() {
            // The token reaches the component that prepares the effect, so it travels with the
            // body the connector encodes rather than beside it.
            if let UpstreamBody::PluginAction { token: carried, .. } = &mut permit.request.body {
                *carried = Some(token.clone());
            }
            permit.token = Some(token);
        }
        self
    }

    /// Takes this admission's one execution permit.
    ///
    /// The second caller gets [`BrokerError::AlreadyTransmitted`] and nothing else: it does not
    /// transmit, and it does not settle the resource the first caller is answering. That is what
    /// keeps a losing concurrent call from recording the winner's answer as uncertain.
    fn take(&self) -> Result<ExecutionPermit> {
        let permit = self.held().take().ok_or(BrokerError::AlreadyTransmitted)?;
        // A plugin action transmits the plan this broker validated, and nothing else. An
        // invocation whose component returned a plan that was never checked has no permit to
        // execute, whatever else it holds.
        if matches!(permit.request.body, UpstreamBody::PluginAction { .. }) && permit.plan.is_none()
        {
            return Err(BrokerError::PreconditionFailed {
                detail: "this invocation's prepared effect has not been validated against the \
                         invocation it was prepared under"
                    .to_owned(),
            });
        }
        Ok(permit)
    }

    /// Returns the instance this mutation acts on.
    #[must_use]
    pub const fn application_instance_id(&self) -> ApplicationInstanceId {
        self.application_instance_id
    }

    /// Returns the binding revision it was admitted at.
    #[must_use]
    pub const fn binding_revision(&self) -> AgentBindingRevision {
        self.binding_revision
    }

    /// Returns the operation it carries.
    #[must_use]
    pub const fn operation(&self) -> RichOperation {
        self.operation
    }

    /// Returns which component is answerable for it.
    #[must_use]
    pub const fn responsible(&self) -> Responsible {
        self.responsible
    }

    /// Returns the capability it was rechecked against, where it names one.
    #[must_use]
    pub const fn capability(&self) -> Option<&CapabilityId> {
        self.capability.as_ref()
    }

    /// Returns the host time the admission was taken at.
    #[must_use]
    pub const fn admitted_at(&self) -> TimestampMs {
        self.admitted_at
    }

    /// Returns how the answer will be recorded as having reached the upstream.
    #[must_use]
    pub const fn provenance(&self) -> ActionProvenance {
        self.provenance
    }

    /// Returns the resource this answer resolves, where it answers one.
    #[must_use]
    pub const fn resource_id(&self) -> Option<kr_protocol::ids::PendingResourceId> {
        self.resource_id
    }

    /// Returns the action this invocation runs, where it runs one.
    #[must_use]
    pub const fn action(&self) -> Option<&ActionName> {
        self.action.as_ref()
    }

    /// Returns the turn the operation was admitted against, where it acts on one.
    #[must_use]
    pub const fn turn_id(&self) -> Option<&kr_protocol::ids::AgentTurnId> {
        self.turn_id.as_ref()
    }

    /// Asks the transport whether it can carry this operation, as the body now stands.
    ///
    /// It is asked once the operation is final, which for an answer is after the core has
    /// prepared it. Asking earlier would put a different operation to the transport than the one
    /// it will be given.
    pub(crate) fn check_transport(&self) -> Result<()> {
        let held = self.held();
        let permit = held.as_ref().ok_or(BrokerError::AlreadyTransmitted)?;
        permit.dispatch.admit(&permit.request)
    }

    /// Returns true when the permit has not been taken.
    #[must_use]
    pub fn executable(&self) -> bool {
        self.held().is_some()
    }

    /// Returns true when this invocation carries a validated effect plan.
    #[must_use]
    pub fn carries_a_validated_plan(&self) -> bool {
        self.held()
            .as_ref()
            .is_some_and(|permit| permit.plan.is_some())
    }

    /// Returns the claim held by this admission, where it answers an approval.
    #[must_use]
    pub fn claim(&self) -> Option<Claim> {
        self.held()
            .as_ref()
            .and_then(|permit| permit.settlement.clone())
    }
}

/// One admitted answer whose bytes are on their way to the upstream.
///
/// The marker is already committed, so the resource says an answer may have gone. What it becomes
/// is what the transmission says, and this object is the only thing that may say it: it holds the
/// claim the execution permit carried, and the claim is what settlement authority is.
///
/// Dropping one without waiting leaves the resource **uncertain**. That is not a defensive
/// default: an answer whose fate nobody waited for is an answer whose fate nobody can establish,
/// and section 11 never lets such a resource be answered a second time.
#[derive(Debug)]
pub struct AnswerInFlight<'a> {
    broker: &'a Broker,
    claim: Option<Claim>,
    pending: Option<PendingTransmission>,
    binding_revision: AgentBindingRevision,
    upstream_request_id: kr_protocol::ids::UpstreamRequestId,
    resource_id: kr_protocol::ids::PendingResourceId,
}

impl AnswerInFlight<'_> {
    /// Returns the resource this answer resolves.
    #[must_use]
    pub const fn resource_id(&self) -> kr_protocol::ids::PendingResourceId {
        self.resource_id
    }

    /// Waits for the transport, then settles the resource with what it says.
    ///
    /// # Errors
    ///
    /// Returns whatever the transport could not establish, after leaving the resource uncertain.
    pub async fn settled(mut self, now: TimestampMs) -> Result<AgentApprovalRespondResult> {
        let _ = now;
        let Some(pending) = self.pending.take() else {
            return Err(BrokerError::AlreadyTransmitted);
        };
        // The claim stays on `self` for the whole of the wait. A caller whose task is cancelled
        // here — an outer deadline, a connection ending — drops this object mid-await, and what
        // drops it finds the claim and leaves the resource uncertain. Taking the claim first
        // would lose it exactly in the case that most needs it.
        let outcome = pending.outcome().await;
        let Some(claim) = self.claim.take() else {
            return Err(BrokerError::AlreadyTransmitted);
        };
        // The settlement time is now, not when the admission was taken: the wait is what happened
        // in between, and a record that dated it to the admission would say the answer settled
        // before it went.
        let now = kr_ipc::now_ms();
        let outcome = match outcome {
            Ok(outcome) => outcome,
            Err(error) => {
                crate::broker::settled(self.broker.uncertain(&claim, now));
                return Err(error);
            }
        };
        let resolved = self.broker.resolve(&claim, now)?;
        Ok(AgentApprovalRespondResult {
            mutation: AgentMutationResult {
                binding_revision: self.binding_revision,
                provenance: outcome.provenance,
                upstream_request_id: Nullable::some(self.upstream_request_id.clone()),
                turn_id: Nullable::from(outcome.turn_id),
            },
            resource_id: self.resource_id,
            state: resolved.state,
        })
    }
}

impl Drop for AnswerInFlight<'_> {
    fn drop(&mut self) {
        let Some(claim) = self.claim.take() else {
            return;
        };
        // Nobody waited, or whoever did was cancelled. The marker is committed, so the answer may
        // have gone and nothing can establish whether it did. The time is now, because that is
        // when this host gave up on learning.
        crate::broker::settled(self.broker.uncertain(&claim, kr_ipc::now_ms()));
    }
}

/// One admitted answer whose dispatch marker is committed and whose bytes the transport has not
/// taken yet.
///
/// It holds the claim, so it is the settlement authority from the marker on. The transport's own
/// call is made with [`MarkedAnswer::transmission`], wherever the caller chooses, and its result
/// comes back through [`MarkedAnswer::submitted`] or [`MarkedAnswer::refused`].
///
/// Dropping one leaves the resource **uncertain**, as dropping an [`AnswerInFlight`] does: the
/// marker says the answer may have gone, and a caller that stops waiting for the transport cannot
/// establish that it did not.
#[derive(Debug)]
pub struct MarkedAnswer<'a> {
    broker: &'a Broker,
    claim: Option<Claim>,
    dispatch: std::sync::Arc<dyn UpstreamDispatch>,
    request: UpstreamRequest,
    binding_revision: AgentBindingRevision,
    upstream_request_id: kr_protocol::ids::UpstreamRequestId,
    resource_id: kr_protocol::ids::PendingResourceId,
}

impl<'a> MarkedAnswer<'a> {
    /// Returns what the transport is handed: the transport chosen at admission and the exact
    /// request. Neither is authority: the claim stays here.
    #[must_use]
    pub fn transmission(&self) -> (std::sync::Arc<dyn UpstreamDispatch>, UpstreamRequest) {
        (std::sync::Arc::clone(&self.dispatch), self.request.clone())
    }

    /// The transport took the answer: the claim goes with it to the wait for what it says.
    #[must_use]
    pub fn submitted(mut self, pending: PendingTransmission) -> AnswerInFlight<'a> {
        AnswerInFlight {
            broker: self.broker,
            claim: self.claim.take(),
            pending: Some(pending),
            binding_revision: self.binding_revision,
            upstream_request_id: self.upstream_request_id.clone(),
            resource_id: self.resource_id,
        }
    }

    /// The transport refused the answer after its marker, and the refusal is returned for the
    /// caller to report.
    ///
    /// A refusal that proves nothing was queued gives the claim back with its marker, so the
    /// resource is answerable again on an open connection and cancelled on one that has closed:
    /// the answer never left this host, and nothing is uncertain. Any other refusal leaves the
    /// resource uncertain, because the marker says the answer may have gone. So does a give-back
    /// the store cannot record: the row keeps its marker, and the resource stays one an answer may
    /// have gone for rather than one memory calls pending and the row refuses.
    #[must_use]
    pub fn refused(mut self, error: BrokerError) -> BrokerError {
        if error.proven_unsent()
            && let Some(claim) = self.claim.take()
            && self.broker.unsent(&claim, kr_ipc::now_ms()).is_err()
        {
            crate::broker::settled(self.broker.uncertain(&claim, kr_ipc::now_ms()));
        }
        drop(self);
        error
    }
}

impl Drop for MarkedAnswer<'_> {
    fn drop(&mut self) {
        let Some(claim) = self.claim.take() else {
            return;
        };
        // The marker is committed and nothing says what became of the bytes, so nothing can
        // establish that the answer did not go. The time is now, because that is when this host
        // stopped waiting.
        crate::broker::settled(self.broker.uncertain(&claim, kr_ipc::now_ms()));
    }
}

/// One admitted mutation whose permit is taken and whose bytes the transport has not taken yet.
///
/// A mutation settles no resource, so nothing is owed when one is dropped: its receipt is the
/// caller's to record.
#[derive(Debug)]
pub struct TakenMutation {
    dispatch: std::sync::Arc<dyn UpstreamDispatch>,
    request: UpstreamRequest,
    binding_revision: AgentBindingRevision,
    turn_id: Option<kr_protocol::ids::AgentTurnId>,
}

impl TakenMutation {
    /// Returns what the transport is handed: the transport chosen at admission and the request.
    #[must_use]
    pub fn transmission(&self) -> (std::sync::Arc<dyn UpstreamDispatch>, UpstreamRequest) {
        (std::sync::Arc::clone(&self.dispatch), self.request.clone())
    }

    /// The transport took the mutation: what follows is the wait for what the upstream did.
    #[must_use]
    pub fn submitted(self, pending: PendingTransmission) -> MutationInFlight {
        MutationInFlight {
            pending,
            binding_revision: self.binding_revision,
            turn_id: self.turn_id,
        }
    }
}

/// One admitted mutation whose bytes are on their way to the upstream.
#[derive(Debug)]
pub struct MutationInFlight {
    pending: PendingTransmission,
    binding_revision: AgentBindingRevision,
    turn_id: Option<kr_protocol::ids::AgentTurnId>,
}

impl MutationInFlight {
    /// Waits for the upstream to say what it did with the operation.
    ///
    /// # Errors
    ///
    /// Returns whatever the transport could not establish.
    pub async fn settled(self) -> Result<AgentMutationResult> {
        let outcome = self.pending.outcome().await?;
        Ok(AgentMutationResult {
            binding_revision: self.binding_revision,
            provenance: outcome.provenance,
            upstream_request_id: Nullable::from(outcome.upstream_request_id),
            turn_id: Nullable::from(outcome.turn_id.or(self.turn_id)),
        })
    }
}

/// One admitted plugin action whose permit is taken and whose bytes the transport has not taken
/// yet.
#[derive(Debug)]
pub struct TakenAction {
    dispatch: std::sync::Arc<dyn UpstreamDispatch>,
    request: UpstreamRequest,
    binding_revision: AgentBindingRevision,
    action: ActionName,
    turn_id: Option<kr_protocol::ids::AgentTurnId>,
    /// What keeps the action counted as open work of its binding until it is sent.
    open: Option<OpenAction>,
}

impl TakenAction {
    /// Returns what the transport is handed: the transport chosen at admission and the request.
    #[must_use]
    pub fn transmission(&self) -> (std::sync::Arc<dyn UpstreamDispatch>, UpstreamRequest) {
        (std::sync::Arc::clone(&self.dispatch), self.request.clone())
    }

    /// Hands the count of this action as open work to the thread that makes the transport's call,
    /// which holds it until its work has ended. Returns `None` once handed.
    pub(crate) fn open_work(&mut self) -> Option<OpenAction> {
        self.open.take()
    }

    /// The transport took the action: what follows is the wait for what the upstream did.
    #[must_use]
    pub fn submitted(self, pending: PendingTransmission) -> ActionInFlight {
        // The count stops here for a caller that made the call itself and kept it. One that gave
        // it to the thread that makes the call holds none, and that thread ends it.
        drop(self.open);
        ActionInFlight {
            pending,
            binding_revision: self.binding_revision,
            action: self.action,
            turn_id: self.turn_id,
        }
    }
}

/// One admitted plugin action whose bytes are on their way to the upstream.
#[derive(Debug)]
pub struct ActionInFlight {
    pending: PendingTransmission,
    binding_revision: AgentBindingRevision,
    action: ActionName,
    turn_id: Option<kr_protocol::ids::AgentTurnId>,
}

impl ActionInFlight {
    /// Waits for the upstream to say what it did with the invocation.
    ///
    /// # Errors
    ///
    /// Returns whatever the transport could not establish.
    pub async fn settled(self) -> Result<PluginActionInvokeResult> {
        let outcome = self.pending.outcome().await?;
        Ok(PluginActionInvokeResult {
            mutation: Nullable::some(AgentMutationResult {
                binding_revision: self.binding_revision,
                provenance: outcome.provenance,
                upstream_request_id: Nullable::from(outcome.upstream_request_id),
                turn_id: Nullable::from(outcome.turn_id.or(self.turn_id)),
            }),
            action: self.action,
        })
    }
}

/// One action a package registered, and everything the broker checks before it runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegisteredAction {
    /// The action's declared name.
    pub name: ActionName,
    /// Which of the three grants it needs.
    pub grant: BrokerGrant,
    /// Whether it reads or writes.
    ///
    /// Section 23's plugin-action row names the effect class among what is validated, and it is
    /// checked rather than inferred: an action declared as a read that arrives on the write path
    /// is a manifest and a call that disagree.
    pub effect: EffectClass,
    /// The capability the action needs, where it needs one.
    pub capability: Option<CapabilityId>,
    /// True when the action acts on a draft, so a draft must be named.
    pub needs_draft: bool,
    /// The operation the manifest declares this action performs, for an action a component
    /// prepares.
    ///
    /// An effect plan is compared with it, so a component cannot prepare one operation under an
    /// action declared for another. An answer has none: no component prepares it.
    pub operation: Option<kr_protocol::broker::PreparedOperation>,
    /// The parameter an answer carries its decision in, for an action that answers a pending
    /// request through the connector table's decision destination.
    ///
    /// Such an action is admitted as an answer to the resource the invocation names, and nothing
    /// else about it reaches a component.
    pub decision: Option<kr_plugin_sdk::ids::ParameterName>,
    /// The rights a caller acting under a grant must hold to invoke it: the ones the package
    /// contract names for its declared class, whatever the action is called.
    pub rights: kr_protocol::scalars::CanonicalSet<kr_protocol::rights::ActionRight>,
    /// True for an action the host carries out itself by redrawing the package's own document:
    /// it is admitted on its class's right and answered with its receipt, and nothing leaves the
    /// host.
    pub presentation: bool,
    /// True for an action the package's component prepares.
    pub component: bool,
    /// True for an action the host carries out itself as a cancellation of the running turn,
    /// written from the connector table's own template: no component prepares anything, and the
    /// host's plan is the declaration.
    pub host_cancel: bool,
    /// The parameters the declaration names, which every invocation's arguments are read against.
    pub parameters: kr_plugin_sdk::effect::ParameterSchema,
}

impl RegisteredAction {
    /// Registers one action the way its package declared it.
    ///
    /// The grant, the capability, whether it writes, the operation, the decision parameter and the
    /// rights a caller needs all follow from the declaration's effect class and implementation,
    /// so the installation and this host's tests register an action one way. An answer through
    /// the decision destination holds the approval interpreter grant and the approval
    /// capability, and carries its decision in the parameter the declaration names.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::InvalidArgument`] for a declaration this host does not register as
    /// an invocable action: decoding, which is a grant and not an action; terminal input, which
    /// is the input lease's and no plugin grant's; and an answer a component would prepare, which
    /// this host does not carry.
    pub fn from_declaration(
        declaration: &kr_plugin_sdk::effect::ActionDeclaration,
    ) -> Result<Self> {
        use kr_plugin_sdk::effect::{ActionImplementation, EffectClass as Declared};
        use kr_protocol::broker::PreparedOperation;
        let name = ActionName::new(declaration.id.as_str())
            .map_err(|error| BrokerError::invalid(format!("action name: {error}")))?;
        let capability = |name: &str| {
            CapabilityId::new(name)
                .map(Some)
                .map_err(|error| BrokerError::invalid(format!("capability name: {error}")))
        };
        let (grant, effect, capability, operation, decision) = match declaration.effect {
            Declared::Observe => (
                BrokerGrant::Observation,
                EffectClass::Read,
                None,
                None,
                None,
            ),
            Declared::UpstreamPrompt => (
                BrokerGrant::UpstreamAction,
                EffectClass::Write,
                capability("agent.prompt")?,
                Some(PreparedOperation::UpstreamSubmit),
                None,
            ),
            Declared::UpstreamCancel => (
                BrokerGrant::UpstreamAction,
                EffectClass::Write,
                capability("agent.cancel")?,
                Some(PreparedOperation::UpstreamCancel),
                None,
            ),
            Declared::UpstreamAttachment => (
                BrokerGrant::UpstreamAction,
                EffectClass::Write,
                capability("agent.prompt")?,
                Some(PreparedOperation::UpstreamAttachment),
                None,
            ),
            Declared::ApprovalRespond => {
                let ActionImplementation::DecisionDestination { decision } =
                    &declaration.implementation
                else {
                    return Err(BrokerError::invalid(format!(
                        "{name} answers an approval with a component's plan, and this host \
                         carries an answer only through the connector table's decision \
                         destination"
                    )));
                };
                (
                    BrokerGrant::ApprovalInterpreter,
                    EffectClass::Write,
                    capability("agent.approval")?,
                    None,
                    Some(decision.clone()),
                )
            }
            Declared::ApprovalDecode => {
                return Err(BrokerError::invalid(format!(
                    "{name} declares decoding, which is a grant a binding holds and not an \
                     action anybody invokes"
                )));
            }
            Declared::TerminalInput => {
                return Err(BrokerError::invalid(format!(
                    "{name} writes into the terminal, which is the input lease's to allow and no \
                     plugin grant's"
                )));
            }
        };
        Ok(Self {
            name,
            grant,
            effect,
            capability,
            needs_draft: operation == Some(PreparedOperation::UpstreamAttachment),
            operation,
            decision,
            rights: declaration.required_rights(),
            presentation: matches!(
                declaration.implementation,
                ActionImplementation::Presentation {}
            ),
            component: declaration.implementation.needs_component(),
            host_cancel: matches!(
                declaration.implementation,
                ActionImplementation::UpstreamCancel {}
            ),
            parameters: declaration.parameters.clone(),
        })
    }
}

/// One part of an `agent.snapshot`, and what its snapshot has carried.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SnapshotPart {
    /// The answer.
    pub result: AgentSnapshotResult,
    /// What the snapshot's parts have carried, this one included, when a later part continues it.
    ///
    /// `None` when this part is the snapshot's last: nothing was left out, or the parts together
    /// reached section 8's total, and what is asked for from the continuation is a snapshot of its
    /// own.
    pub carried: Option<SnapshotCarried>,
}

/// What a caller presents for an agent mutation.
#[derive(Clone, Debug)]
pub struct Caller {
    /// The host-verified actor.
    pub actor_id: ActorId,
    /// The grant record the actor's authority comes from, when one does.
    ///
    /// A local operating-system caller has none: its authority is the identity the listener
    /// authenticated, and section 23 leaves its grant null. Manufacturing one to fill the field
    /// would name a grant nothing issued.
    pub grant_id: Option<GrantId>,
    /// Where the request entered the host, as the host verified it.
    pub ingress: kr_protocol::actor::ActorIngress,
    /// The paired device the request came from, when it came from one.
    pub device_id: Option<kr_protocol::ids::DeviceId>,
}

impl Broker {
    /// Answers `agent.capabilities`.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::UnknownSubject`] when the instance is not one this worker serves.
    pub fn agent_capabilities(
        &self,
        params: &AgentCapabilitiesParams,
    ) -> Result<AgentCapabilitiesResult> {
        self.check_subject(&params.subject)?;
        Ok(AgentCapabilitiesResult {
            binding: self.binding_state(params.subject.application_instance_id)?,
            capabilities: self.capabilities(params.subject.application_instance_id),
        })
    }

    /// Answers `agent.snapshot`, filtered by the actor's own history filter, in an answer that
    /// encodes to at most `max_answer_bytes`, as the first part of a snapshot: nothing was carried
    /// before it ([`Broker::agent_snapshot_part`]).
    ///
    /// # Errors
    ///
    /// Returns what [`Broker::agent_snapshot_part`] does.
    pub fn agent_snapshot(
        &self,
        params: &AgentSnapshotParams,
        filter: &dyn HistoryFilter,
        max_answer_bytes: usize,
    ) -> Result<AgentSnapshotResult> {
        self.agent_snapshot_part(params, filter, max_answer_bytes, SnapshotCarried::NOTHING)
            .map(|part| part.result)
    }

    /// Answers one part of an `agent.snapshot` whose earlier parts carried `carried`, filtered by
    /// the actor's own history filter, in an answer that encodes to at most `max_answer_bytes`.
    ///
    /// The answer is measured before its first entry with everything in it that varies at its
    /// widest, and what is left is the part's allowance, so a part cut to it is an answer inside
    /// the bound whatever its counters and continuation turn out to be. Section 8's total is spent
    /// by the parts together: this one is paid for out of what `carried` left of it, and says what
    /// the snapshot has carried with it when a later part continues it.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::UnknownSubject`] when the instance is not one this worker serves,
    /// and [`BrokerError::InvalidArgument`] when the bound cannot carry the answer with no entry
    /// in it, or an entry of this history even with no text.
    pub fn agent_snapshot_part(
        &self,
        params: &AgentSnapshotParams,
        filter: &dyn HistoryFilter,
        max_answer_bytes: usize,
        carried: SnapshotCarried,
    ) -> Result<SnapshotPart> {
        self.check_subject(&params.subject)?;
        let binding = self.binding_state(params.subject.application_instance_id)?;
        let bound = u64::try_from(max_answer_bytes).unwrap_or(u64::MAX);
        let empty = widest_empty_snapshot(&binding);
        let allowance = bound.checked_sub(empty).ok_or_else(|| {
            BrokerError::InvalidArgument(format!(
                "this snapshot takes {empty} bytes before its first entry, and the answer may \
                 take {bound}"
            ))
        })?;
        // `from_node` names the first node the reader wants, which is what a continuation
        // carries. `replay` starts *after* the cursor it is given, so the cursor is one before.
        let from = params
            .from_node
            .as_ref()
            .and_then(|node| node.get().checked_sub(1))
            .map(StreamCursor::new);
        let replay = self.replay_part(
            params.subject.application_instance_id,
            from,
            filter,
            allowance,
            carried,
        )?;
        Ok(SnapshotPart {
            result: AgentSnapshotResult {
                binding,
                entries: replay.entries,
                continuation: Nullable::from(replay.continuation),
                history_gap: replay.history_gap,
                withheld_entries: U64::new(replay.withheld),
            },
            carried: replay.carried,
        })
    }

    /// Answers `agent.commands`.
    ///
    /// The list has no production writer and stays empty, on purpose: every installed application
    /// reads this list as completion for its message field, so a writer would make each of them
    /// send a slash line through the prompt path, which does not reach an agent's own command
    /// reader. The commands an agent's package declares are read through
    /// [`Broker::agent_terminal_commands`]. Remove `set_commands` and this field once no supported
    /// application calls this read.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::UnknownSubject`] when the instance is not one this worker serves.
    pub fn agent_commands(&self, params: &AgentCommandsParams) -> Result<AgentCommandsResult> {
        self.check_subject(&params.subject)?;
        Ok(AgentCommandsResult {
            binding: self.binding_state(params.subject.application_instance_id)?,
            commands: self.commands(params.subject.application_instance_id),
        })
    }

    /// Answers `agent.terminal_commands`: the commands the package bound to the instance declares
    /// for the agent's own terminal, where the agent's installed build is one it is qualified for.
    ///
    /// The list is derived here, from the instance's current binding and the package's table, at
    /// each read; the broker keeps no copy. A package declares commands, and the build is
    /// qualified, when the same test that opens a channel and builds the gateway's tables says so
    /// of the version the binding's signed record named for the executable's digest
    /// ([`qualified_build`]). A package that declares none, or an instance with no live binding,
    /// is `NoneDeclared` whatever the build; a build that no signed record names, or a newer one,
    /// is `BuildNotQualified` and gets no list.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::UnknownSubject`] when the instance is not one this worker serves.
    pub fn agent_terminal_commands(
        &self,
        params: &AgentTerminalCommandsParams,
        connectors: &ConnectorSources,
    ) -> Result<AgentTerminalCommandsResult> {
        self.check_subject(&params.subject)?;
        let instance = params.subject.application_instance_id;
        let binding = self.binding_state(instance)?;
        let live = self
            .state()
            .bindings
            .values()
            .find(|binding| {
                binding.application_instance_id == instance && !binding.ending && !binding.revoked
            })
            .map(|binding| {
                (
                    binding.package(),
                    binding
                        .executable
                        .as_ref()
                        .and_then(|executable| executable.version.clone()),
                )
            });
        let answer = |state, commands| AgentTerminalCommandsResult {
            binding: binding.clone(),
            state,
            commands,
        };
        let none = || answer(AgentTerminalCommandsState::NoneDeclared, Vec::new());
        let Some((package, version)) = live else {
            return Ok(none());
        };
        let Some(connector) = connectors.for_package(&package) else {
            return Ok(none());
        };
        let table = connector.table();
        let Some(declared) = table.terminal_commands.as_deref() else {
            return Ok(none());
        };
        if qualified_build(table, version.as_deref()).is_err() {
            return Ok(answer(
                AgentTerminalCommandsState::BuildNotQualified,
                Vec::new(),
            ));
        }
        Ok(answer(
            AgentTerminalCommandsState::Listed,
            declared
                .iter()
                .map(|command| AgentTerminalCommand {
                    name: command.name.clone(),
                    summary: command.summary.as_str().to_owned(),
                })
                .collect(),
        ))
    }

    /// Answers `agent.conversation`: whether this session has a conversation that its host serves,
    /// as far as the caller's history reaches.
    ///
    /// The session is served where an instance of it is qualified to have its words now (the one
    /// test of `BrokerState::words_route_of`), or where the newest moment of service is not
    /// before the caller's bound: what the mark keeps says when, so a caller whose history begins
    /// later is not told of service from before it. The host owner's own authority has no bound.
    /// The mark is the broker's own memory. It moves forward where service is proven (the
    /// evidence is renewed, a line is written) and before each change that ends it (the
    /// connection closes, a binding ends or is revoked, the instance ends), so that
    /// the answer stays `Served` after the instance ends for a caller whose history reaches that
    /// moment, and the end leaves the mark where it is.
    #[must_use]
    pub fn conversation_service(
        &self,
        filter: &crate::history_filter::HistoryFilter,
    ) -> ConversationService {
        let state = self.state();
        let live = state
            .instances
            .keys()
            .any(|instance| state.words_route_of(*instance).is_some());
        // The filter is the one place a bound is decided: the first moment it reaches on the
        // surface that the agent's log is read through, and none for a caller that reaches no
        // history.
        let first = filter.first_moment(crate::history_filter::Surface::SemanticSnapshot);
        let reaches = |at: TimestampMs| first.is_some_and(|first| at.get() >= first);
        if live || state.words_served_at.is_some_and(reaches) {
            ConversationService::Served
        } else {
            ConversationService::Absent
        }
    }

    /// Answers `agent.approval.inspect`: what the decoder read and offered for one pending
    /// resource of the instance the call names, and where that resource stands now.
    ///
    /// Section 11 asks for the publisher and the original request details to be open to
    /// inspection, and does not let sandboxing stand in for the decoder being truthful. So what
    /// comes back is the ledger's own record of the decoder's reading beside the request's
    /// original bytes, and nothing here vouches for the reading. The resource's state and the
    /// record are read under one lock, so the answer is of one moment: the live arbitration's
    /// state while it holds the resource, and the ledger's once it has gone.
    ///
    /// A resource of another instance, one no decoder interpreted and one this broker does not
    /// hold are refused with one text, so a caller that names a resource wrongly learns nothing
    /// about which of the three it named.
    ///
    /// The record is also held to the caller's history filter, at the moment the request arrived:
    /// section 10 admits content by when it was produced, and an interpretation written later
    /// does not make an old request newly visible. A grant that names this resource reaches the
    /// record however early the request arrived, while it can still be decided: pending, or
    /// claimed by an answer on its way. Once it has ended, the bound decides, as for any other
    /// record. A record the filter withholds is refused with the same text as one this broker does
    /// not hold, so the answer does not say that a record exists outside the caller's scope.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::UnknownSubject`] for a session this worker does not serve, for a
    /// resource the instance has no interpreted record of and for a record the filter withholds,
    /// and [`BrokerError::LedgerUnavailable`] when the ledger cannot be read.
    pub fn inspect_approval(
        &self,
        params: &AgentApprovalInspectParams,
        filter: &crate::history_filter::HistoryFilter,
    ) -> Result<AgentApprovalInspectResult> {
        self.check_subject(&params.subject)?;
        let unknown = || {
            BrokerError::unknown(format!(
                "application instance {} has no interpreted approval {}",
                params.subject.application_instance_id, params.resource_id
            ))
        };
        let state = self.state();
        let resource = match state.arbitration.get(params.resource_id) {
            Some(held) => held.resource.clone(),
            None => state
                .ledger
                .pending(params.resource_id)?
                .ok_or_else(unknown)?,
        };
        if resource.application_instance_id != params.subject.application_instance_id {
            return Err(unknown());
        }
        if filter
            .admit_approval(
                params.resource_id,
                resource.recorded_at.get(),
                resource.state,
            )
            .is_err()
        {
            return Err(unknown());
        }
        let decoding = state
            .ledger
            .decoding(params.resource_id)?
            .ok_or_else(unknown)?;
        Ok(AgentApprovalInspectResult {
            resource_id: params.resource_id,
            state: resource.state,
            recorded_at: resource.recorded_at,
            decoding,
        })
    }

    /// Admits one agent mutation, under the broker's own lock, in one operation.
    ///
    /// This is the gate every mutation passes: the session, the fence, the instance, its
    /// suspension, the binding revision, the turn, the component answerable for the dispatch, the
    /// capability and the transport, all against the state at one moment. What comes back is the
    /// authority to transmit, and it is the only thing that is.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::UnknownSubject`] for a session or instance this worker does not
    /// serve, [`BrokerError::UpstreamUnavailable`] while rich work is fenced,
    /// [`BrokerError::UnsupportedCapability`] when nothing carries the operation or the component
    /// answerable for it is disabled, [`BrokerError::StaleBinding`] when the revision has moved,
    /// and [`BrokerError::PreconditionFailed`] when rich mutations are suspended or the turn named
    /// is not the one running.
    #[allow(clippy::too_many_arguments)]
    fn admit_mutation(
        &self,
        caller: &Caller,
        target: &AgentMutationTarget,
        capability: &str,
        operation: RichOperation,
        turn_id: Option<kr_protocol::ids::AgentTurnId>,
        body: UpstreamBody,
        now: TimestampMs,
    ) -> Result<MutationAdmission> {
        let _ = caller;
        let capability_id = CapabilityId::new(capability)
            .map_err(|error| BrokerError::invalid(format!("capability name: {error}")))?;
        let admitted = self.state().admit_mutation_in(
            target,
            Some(capability_id),
            operation,
            turn_id,
            Responsible::Transport,
            body,
            None,
            now,
        )?;
        // And whether the transport can carry this operation at all. Asking here is what makes an
        // upstream with no method for the operation a rejection rather than a marker followed by
        // a refusal nobody can act on.
        admitted.check_transport()?;
        Ok(admitted)
    }

    /// Admits `agent.prompt.submit` or `agent.prompt.queue`.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::InvalidArgument`] when the call names neither a draft nor text, or
    /// both, and whatever the admission refuses.
    pub fn admit_prompt(
        &self,
        caller: &Caller,
        params: &AgentPromptParams,
        queued: bool,
        now: TimestampMs,
    ) -> Result<MutationAdmission> {
        params.validate().map_err(BrokerError::invalid)?;
        let (capability, operation) = if queued {
            ("agent.prompt.queue", RichOperation::PromptQueue)
        } else {
            ("agent.prompt", RichOperation::PromptSubmit)
        };
        let admitted = self.admit_mutation(
            caller,
            &params.target,
            capability,
            operation,
            None,
            UpstreamBody::Prompt {
                draft_id: params.draft_id.as_ref().copied(),
                text: params.text.as_ref().map(|text| text.as_str().to_owned()),
                sender: crate::broker::channel_prompt::PromptSender::of(caller),
                attachments: Vec::new(),
            },
            now,
        )?;
        // What an agent was last asked to do is what the session is doing, once the admission
        // has accepted it: a prompt that was refused, one that was only queued and one that names
        // a draft rather than carrying text say nothing here.
        if !queued
            && let (Some(facts), Some(text)) = (self.description_facts.get(), params.text.as_ref())
        {
            facts.note_intent(text.as_str());
        }
        Ok(admitted)
    }

    /// Admits `agent.turn.steer`.
    ///
    /// # Errors
    ///
    /// Returns whatever the admission refuses.
    pub fn admit_steer(
        &self,
        caller: &Caller,
        params: &AgentSteerParams,
        now: TimestampMs,
    ) -> Result<MutationAdmission> {
        self.admit_mutation(
            caller,
            &params.target,
            "agent.steer",
            RichOperation::TurnSteer,
            Some(params.turn_id.clone()),
            UpstreamBody::Steer {
                text: params.text.as_str().to_owned(),
            },
            now,
        )
    }

    /// Admits `agent.turn.cancel`.
    ///
    /// # Errors
    ///
    /// Returns whatever the admission refuses.
    pub fn admit_cancel(
        &self,
        caller: &Caller,
        params: &AgentCancelParams,
        now: TimestampMs,
    ) -> Result<MutationAdmission> {
        self.admit_mutation(
            caller,
            &params.target,
            "agent.cancel",
            RichOperation::TurnCancel,
            Some(params.turn_id.clone()),
            UpstreamBody::Cancel,
            now,
        )
    }

    /// Applies `agent.prompt.submit` or `agent.prompt.queue`.
    ///
    /// # Errors
    ///
    /// Returns whatever [`Broker::admit_prompt`] and the transport refuse.
    pub async fn agent_prompt(
        &self,
        caller: &Caller,
        params: &AgentPromptParams,
        queued: bool,
        now: TimestampMs,
    ) -> Result<AgentMutationResult> {
        let admitted = self.admit_prompt(caller, params, queued, now)?;
        self.dispatch_mutation(&admitted, now)?.settled().await
    }

    /// Applies `agent.turn.steer`.
    ///
    /// # Errors
    ///
    /// Returns whatever [`Broker::admit_steer`] and the transport refuse.
    pub async fn agent_steer(
        &self,
        caller: &Caller,
        params: &AgentSteerParams,
        now: TimestampMs,
    ) -> Result<AgentMutationResult> {
        let admitted = self.admit_steer(caller, params, now)?;
        self.dispatch_mutation(&admitted, now)?.settled().await
    }

    /// Applies `agent.turn.cancel`.
    ///
    /// # Errors
    ///
    /// Returns whatever [`Broker::admit_cancel`] and the transport refuse.
    pub async fn agent_cancel(
        &self,
        caller: &Caller,
        params: &AgentCancelParams,
        now: TimestampMs,
    ) -> Result<AgentMutationResult> {
        let admitted = self.admit_cancel(caller, params, now)?;
        self.dispatch_mutation(&admitted, now)?.settled().await
    }

    /// Admits `agent.approval.respond`: the mutation, the resource, the claim and the resource's
    /// one transmission, in one operation under the broker's lock.
    ///
    /// This is the encode, recheck and claim transaction as a method sees it, and the whole of it
    /// happens here so that nothing the checks read can move between them. What comes back holds
    /// the answer the core prepared from the connection's own table, so the bytes that go are the
    /// bytes that were admitted. The durable marker is not written here: `record_approval` writes
    /// it immediately before the bytes, under the permit this admission carries.
    ///
    /// # Errors
    ///
    /// Returns whatever the admission refuses, [`BrokerError::UnknownSubject`] when
    /// the resource is not one this broker holds, [`BrokerError::PermissionDenied`] when it
    /// belongs to another instance or its decoder may no longer answer,
    /// [`BrokerError::Arbitration`] when it has already been answered, and
    /// [`BrokerError::PreconditionFailed`] when the deadline has passed or the decision is not one
    /// the request offered.
    pub fn admit_approval(
        &self,
        caller: &Caller,
        params: &AgentApprovalRespondParams,
        now: TimestampMs,
    ) -> Result<MutationAdmission> {
        let mut state = self.state();
        state.admit_answer_in(caller, params, None, now)
    }

    /// Admits `agent.approval.respond` with the bytes a component encoded as the answer.
    ///
    /// Everything [`Self::admit_approval`] checks is checked again here, under the one lock, now:
    /// the encoding took time, and a native answer that arrived meanwhile has resolved the request,
    /// the thread may have changed and the grant or the decoder's trust may be gone. The bytes are
    /// adopted only if they pass the connection's checks of any response
    /// ([`Gateway::adopt_encoded`](crate::broker::gateway::Gateway::adopt_encoded)).
    ///
    /// # Errors
    ///
    /// As [`Self::admit_approval`], and [`BrokerError::InvalidArgument`] for bytes that are not an
    /// answer to the request.
    pub fn admit_encoded_approval(
        &self,
        caller: &Caller,
        params: &AgentApprovalRespondParams,
        encoded: &[u8],
        now: TimestampMs,
    ) -> Result<MutationAdmission> {
        let mut state = self.state();
        state.admit_answer_in(caller, params, Some(encoded), now)
    }

    /// Applies `agent.approval.respond`.
    ///
    /// # Errors
    ///
    /// Returns whatever [`Broker::admit_approval`] and the transport refuse.
    pub async fn agent_approval_respond(
        &self,
        caller: &Caller,
        params: &AgentApprovalRespondParams,
        now: TimestampMs,
    ) -> Result<(AgentApprovalRespondResult, MutationAdmission)> {
        let admitted = self.admit_approval(caller, params, now)?;
        let result = self.record_approval(&admitted, now)?.settled(now).await?;
        Ok((result, admitted))
    }

    /// Hands an admitted approval to its upstream, and returns the answer in flight.
    ///
    /// The marker is committed and the bytes are queued here, on the caller's own thread: it is
    /// [`Broker::mark_approval`] followed by the transport's call. What settles the resource is
    /// [`AnswerInFlight::settled`], because the resource's state is what the transmission says it
    /// is and that is not known yet: the permit's holder is the only caller that may settle, and
    /// this is the object it holds.
    ///
    /// # Errors
    ///
    /// Returns whatever the transport refuses, after leaving the resource uncertain: the marker is
    /// committed, so asking again could apply the answer twice. The exception is a refusal that
    /// proves nothing was queued ([`BrokerError::proven_unsent`]): the claim is given back with its
    /// marker cleared, so the resource is answerable again and asking again is safe, unless the
    /// store cannot record the give-back, which leaves the resource uncertain.
    pub fn record_approval(
        &self,
        admitted: &MutationAdmission,
        now: TimestampMs,
    ) -> Result<AnswerInFlight<'_>> {
        let marked = self.mark_approval(admitted, now)?;
        let (dispatch, request) = marked.transmission();
        match dispatch.submit(&request) {
            Ok(pending) => Ok(marked.submitted(pending)),
            Err(error) => Err(marked.refused(error)),
        }
    }

    /// Takes an admitted approval's permit and commits its dispatch marker, without handing it to
    /// the transport yet.
    ///
    /// What comes back holds the claim from the marker on, so the caller that waits for the
    /// transport keeps the settlement: the transport's own call can run anywhere, and however long
    /// it takes, the caller can stop waiting and leave the resource uncertain there and then, and
    /// nothing the transport does afterwards settles it again.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::InvalidArgument`] for an admission that answers no approval,
    /// [`BrokerError::AlreadyTransmitted`] for a permit already taken, and the marker's own failure,
    /// after giving the reservation back so the resource stays answerable.
    pub fn mark_approval(
        &self,
        admitted: &MutationAdmission,
        now: TimestampMs,
    ) -> Result<MarkedAnswer<'_>> {
        // The kind is checked before the permit is taken, so an admission handed to the wrong
        // entry point comes back unspent rather than being destroyed by the mistake.
        if admitted.resource_id().is_none() {
            return Err(BrokerError::invalid(
                "this admission does not carry an approval to answer",
            ));
        }
        // The permit is taken next, and taking it is what makes this caller the one that settles.
        // A second caller gets `AlreadyTransmitted` here and never reaches the transport or the
        // arbitration, so it cannot record the winner's answer as uncertain.
        let permit = admitted.take()?;
        let dispatch = permit.approval.ok_or_else(|| {
            BrokerError::invalid("this admission does not carry an approval to answer")
        })?;
        let claim = permit
            .settlement
            .ok_or_else(|| BrokerError::invalid("this admission holds no claim"))?;
        // What the admission was made against is read again now, with the permit taken: a
        // selection, a leave, an unlisted frame or a fence that came after the admission stops
        // this answer here, before any marker, and gives the claim back.
        if let Err(error) = self.recheck_permit(admitted, &permit.dispatch, &permit.request) {
            crate::broker::settled(self.release_claim(&claim, now));
            return Err(BrokerError::NotTransmitted(Box::new(error)));
        }
        // The marker goes in immediately before the bytes. Everything that could refuse this
        // answer has already refused it, so what remains after this point is the transport's own
        // failure, which is what uncertainty is for. A marker this host could not write has sent
        // nothing, so the reservation goes back and the resource stays answerable.
        #[cfg(feature = "testing")]
        self.at_commit_pause();
        if let Err(error) =
            self.commit_dispatch(&claim, &admitted.admitted_against(), &permit.request, now)
        {
            // No byte of this answer has been queued: what refused the marker is why, and the
            // resource is left to whoever now holds it, or answerable again if nobody does.
            crate::broker::settled(self.release_claim(&claim, now));
            return Err(BrokerError::NotTransmitted(Box::new(error)));
        }
        Ok(MarkedAnswer {
            broker: self,
            claim: Some(claim),
            dispatch: permit.dispatch,
            request: permit.request,
            binding_revision: admitted.binding_revision(),
            upstream_request_id: dispatch.upstream_request_id.clone(),
            resource_id: dispatch.resource.resource_id,
        })
    }

    /// Admits `plugin.action.invoke`: the action, the authority, the token and the transport, in
    /// one operation under the broker's lock.
    ///
    /// Section 23's row names four things this validates before anything runs: the registered
    /// action, the actor's grant, the effect class and the input, draft and request preconditions.
    /// The action token that comes out is the authority for the one invocation that follows, and
    /// it is issued and spent here so that the recheck it performs reads the same state the rest
    /// of the admission did.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::UnknownSubject`] for an action the package did not register,
    /// [`BrokerError::Grant`] when the binding does not hold the grant the action declares,
    /// [`BrokerError::InvalidArgument`] for an effect class that disagrees with the call, and
    /// [`BrokerError::PreconditionFailed`] when a draft the action needs was not named.
    pub fn admit_plugin_action(
        &self,
        caller: &Caller,
        binding_id: BrokerBindingId,
        params: &PluginActionInvokeParams,
        draft: Option<crate::broker::DraftSnapshot>,
        now: TimestampMs,
    ) -> Result<MutationAdmission> {
        // The draft arrives already read: the draft store is not the broker's, and calling it
        // under the broker's lock would hold every other caller behind it. What the admission
        // binds to is that snapshot.
        if draft.is_some() != params.draft_id.is_present() {
            return Err(BrokerError::PreconditionFailed {
                detail: "the draft this invocation names was not the one read for it".to_owned(),
            });
        }
        // The parameters are read once and written back in the one form this host will transmit.
        // What is hashed is that form, so the digest covers the bytes that go rather than a
        // spelling of them: two members of one name, or any other difference the encoder would
        // resolve later, cannot make the transmitted arguments differ from the hashed ones.
        let arguments = Self::executable_arguments(params)?;
        let mut state = self.state();
        // The declaration is read *inside* the admission. Reading it before the lock would let
        // `register_actions` replace it in between, so the grant, the effect class and the draft
        // requirement checked would belong to an action that is no longer registered.
        let registered = state.check_action_in(binding_id, params)?;
        if registered.needs_draft && draft.is_none() {
            return Err(BrokerError::PreconditionFailed {
                detail: format!("{} acts on a draft and this call named none", params.action),
            });
        }
        let invocation = Self::invocation_for(caller, &registered, params, arguments.clone());
        // A cancellation acts on the turn this instance is running, read here under the lock the
        // admission is made under: the action names none. A connector whose table writes the
        // cancellation needs it, and refuses the plan for want of it before the marker.
        let turn_id = if registered.operation
            == Some(kr_protocol::broker::PreparedOperation::UpstreamCancel)
        {
            state.running_turn(params.target.subject.application_instance_id)?
        } else {
            None
        };
        let admitted = state.admit_mutation_in(
            &params.target,
            registered.capability.clone(),
            RichOperation::PluginAction,
            turn_id,
            Responsible::Binding(binding_id),
            UpstreamBody::PluginAction {
                plugin_id: params.plugin_id.clone(),
                action: params.action.clone(),
                draft_id: params.draft_id.as_ref().copied(),
                // The revision the draft stood at when it was resolved for this admission. The
                // frame carries it, so what the upstream acts on is the draft this host checked
                // rather than whatever the identifier denotes by the time the bytes land.
                draft_revision: draft.as_ref().map(|snapshot| snapshot.revision),
                attachment: draft
                    .as_ref()
                    .and_then(|snapshot| snapshot.attachment.clone()),
                parameters: arguments.clone(),
                operation: None,
                token: None,
            },
            None,
            now,
        )?;
        let token = state.issue_token_in(binding_id, &invocation, now)?;
        // The token is spent here, before the effect: spending is what rechecks the binding, the
        // grant, the revision and the capability against the present, and doing it afterwards
        // would refuse an action that had already happened. Spending it under the same lock the
        // rest of the admission took is what leaves no window between the two. A refusal retires
        // the record rather than leaving a token nobody will spend.
        let spent = state
            .spend_token_in(&kr_protocol::broker::ActionTokenClaim::from(&token))
            .inspect_err(|_| {
                state.tokens.retire(&token.token_id);
            })?;
        // What the spend required of the binding is what every later ask of this admission puts
        // again, and the action is open work of the binding from here until its permit is gone.
        let package = PackageGrants::requiring(binding_id, invocation.grant);
        let open = state.count_open_action(binding_id);
        let admitted = admitted
            .with_action_token(spent)
            .with_draft(draft)
            .with_declaration(registered)
            .with_package(package, open);
        admitted.check_transport()?;
        Ok(admitted)
    }

    /// Admits `plugin.action.invoke` for an action the host carries out itself as a cancellation
    /// of the running turn.
    ///
    /// It is the admission a component's action makes, with the plan the declaration is: nothing
    /// is asked of a component, and the plan is validated against the token this admission issues
    /// and spends exactly as a component's is. The request that goes is the connector table's own
    /// template for a cancellation, filled in with the thread and the running turn this admission
    /// read.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::InvalidArgument`] for an action that is not registered as one the
    /// host cancels with, and whatever [`Broker::admit_plugin_action`] and the plan's validation
    /// refuse.
    pub fn admit_host_cancel(
        &self,
        caller: &Caller,
        binding_id: BrokerBindingId,
        params: &PluginActionInvokeParams,
        now: TimestampMs,
    ) -> Result<MutationAdmission> {
        let registered = self.check_action(binding_id, params)?;
        if !registered.host_cancel {
            return Err(BrokerError::invalid(format!(
                "{} is not registered as an action the host carries out as a cancellation",
                params.action
            )));
        }
        // A cancellation acts on the running turn and names no request.
        if params.resource_id.is_present() {
            return Err(BrokerError::invalid(format!(
                "{} cancels the running turn, and this call names a pending request",
                params.action
            )));
        }
        let admitted = self.admit_plugin_action(caller, binding_id, params, None, now)?;
        let effect = kr_protocol::broker::PreparedEffect {
            action: params.action.clone(),
            class: registered.effect,
            operation: kr_protocol::broker::PreparedOperation::UpstreamCancel,
            draft_id: Nullable::null(),
            argument_hash: kr_protocol::scalars::Digest256::from_bytes(kr_cbor::sha256(
                Self::executable_arguments(params)?.as_slice(),
            )),
        };
        if let Err(error) = self.validate_effect(&admitted, &effect) {
            // The admission spent a token and holds a permit; a refused plan leaves neither
            // behind.
            self.abandon(&admitted);
            return Err(error);
        }
        Ok(admitted)
    }

    /// Admits `plugin.action.invoke` for an action that answers a pending request through the
    /// connector table's decision destination, in one operation under the broker's lock.
    ///
    /// The plugin half comes first: the action is registered for this binding as an answer, and
    /// the binding holds the grant it needs; the call names the resource it answers; this binding
    /// is the resource's decoder, because the answer carries the decoder's meaning; and the
    /// decision is read from the call's parameters by the name the declaration gives it. Then the
    /// transaction `agent.approval.respond` makes: the target's revision, the fence, the
    /// instance, the resource's owner, state and deadline, the decision against the ones the
    /// interpretation offered, the claim, the resource's one transmission and the answer the core
    /// prepares from the connection's own table. No action token is issued: no component prepares
    /// anything, and the answer is written from the table under the approval's claim.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::InvalidArgument`] for a call that names no resource, an action that
    /// is not registered as an answer or parameters that carry no decision,
    /// [`BrokerError::Grant`] when the binding does not hold the grant the action needs,
    /// [`BrokerError::PermissionDenied`] when another binding interpreted the resource, and
    /// whatever [`Broker::admit_approval`]'s transaction refuses.
    pub fn admit_plugin_answer(
        &self,
        caller: &Caller,
        binding_id: BrokerBindingId,
        params: &PluginActionInvokeParams,
        now: TimestampMs,
    ) -> Result<MutationAdmission> {
        let mut state = self.state();
        let (resource_id, option_id) = state.read_plugin_answer(binding_id, params)?;
        state.admit_answer_in(
            caller,
            &AgentApprovalRespondParams {
                target: params.target,
                resource_id,
                option_id,
            },
            None,
            now,
        )
    }

    /// Admits `plugin.action.invoke` for an answering action with the bytes the binding's component
    /// encoded as the answer.
    ///
    /// Everything [`Self::admit_plugin_answer`] checks is checked again here, now, and the bytes
    /// are adopted only if they are an answer to the request.
    ///
    /// # Errors
    ///
    /// As [`Self::admit_plugin_answer`], and [`BrokerError::InvalidArgument`] for bytes that are
    /// not an answer to the request.
    pub fn admit_encoded_plugin_answer(
        &self,
        caller: &Caller,
        binding_id: BrokerBindingId,
        params: &PluginActionInvokeParams,
        encoded: &[u8],
        now: TimestampMs,
    ) -> Result<MutationAdmission> {
        let mut state = self.state();
        let (resource_id, option_id) = state.read_plugin_answer(binding_id, params)?;
        state.admit_answer_in(
            caller,
            &AgentApprovalRespondParams {
                target: params.target,
                resource_id,
                option_id,
            },
            Some(encoded),
            now,
        )
    }

    /// The first pass of `plugin.action.invoke` for an answering action: says whether the
    /// binding's component writes the answer, and if it does, checks what can be checked before it
    /// is asked and returns what it is asked.
    ///
    /// # Errors
    ///
    /// As [`Self::admit_plugin_answer`].
    pub fn plugin_answer_encoding(
        &self,
        binding_id: BrokerBindingId,
        params: &PluginActionInvokeParams,
        now: TimestampMs,
    ) -> Result<Option<crate::broker::encode::EncodeRequest>> {
        let state = self.state();
        let (resource_id, option_id) = state.read_plugin_answer(binding_id, params)?;
        state.answer_encoding_in(&params.target, resource_id, &option_id, now)
    }

    /// Takes an admitted plugin action's permit without handing it to the transport, so the caller
    /// can make the transport's own call wherever it chooses.
    ///
    /// Taking the permit is what refuses an invocation whose component returned a plan nobody
    /// validated: an admission with no validated plan has no permit to take.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::InvalidArgument`] for an admission that carries no action token,
    /// [`BrokerError::PreconditionFailed`] for one whose plan was not validated, and
    /// [`BrokerError::AlreadyTransmitted`] for a permit already taken.
    pub fn take_plugin_action(&self, admitted: &MutationAdmission) -> Result<TakenAction> {
        // The kind is checked before the permit is taken. An approval handed to this entry point
        // comes back unspent, with its claim, rather than being consumed by the mistake.
        if admitted.action().is_none() {
            return Err(BrokerError::invalid(
                "this admission carries no action token",
            ));
        }
        let permit = admitted.take()?;
        let token = permit
            .token
            .clone()
            .ok_or_else(|| BrokerError::invalid("this admission carries no action token"))?;
        if let Err(error) = self.recheck_permit(admitted, &permit.dispatch, &permit.request) {
            // Nothing will carry the action, so the token it spent goes with it.
            self.state().tokens.retire(&token.token_id);
            return Err(BrokerError::NotTransmitted(Box::new(error)));
        }
        Ok(TakenAction {
            turn_id: permit.request.turn_id.clone(),
            dispatch: permit.dispatch,
            request: permit.request,
            binding_revision: token.binding_revision,
            action: token.action,
            open: permit.open,
        })
    }

    /// Gives up one admission without transmitting it.
    ///
    /// The permit is taken and dropped, so nothing can execute the operation afterwards. What the
    /// admission reserved is given back with it: an approval's claim is released, and a plugin
    /// action's token is retired. A caller that abandons an admission leaves the resource exactly
    /// as it found it.
    pub fn abandon(&self, admitted: &MutationAdmission) {
        let Ok(permit) = admitted.take() else {
            return;
        };
        if let Some(claim) = permit.settlement.as_ref() {
            crate::broker::settled(self.release_claim(claim, admitted.admitted_at()));
        }
        if let Some(token) = permit.token.as_ref() {
            self.state().tokens.retire(&token.token_id);
        }
    }

    /// Checks that a caller's history reaches the pending resource it would answer, where
    /// `reached` says whether it does for the resource as it stands now.
    ///
    /// A resource the caller's history does not reach is refused with the text of a resource this
    /// broker does not hold, so an answer does not say that a request exists outside the caller's
    /// scope. Nothing is claimed and no marker is written.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::UnknownSubject`] for a resource this broker does not hold and for
    /// one `reached` refuses, and what the ledger's read fails with.
    pub fn check_reached(
        &self,
        resource_id: kr_protocol::ids::PendingResourceId,
        reached: impl FnOnce(&PendingResource) -> bool,
    ) -> Result<()> {
        let resource = self.state().resource(resource_id)?;
        if reached(&resource) {
            Ok(())
        } else {
            Err(BrokerError::unknown(format!(
                "no pending resource {resource_id}"
            )))
        }
    }

    /// Checks that one pending resource can be answered with the decision named.
    ///
    /// Everything this checks is checked before the receipt marker is written, so a refusal the
    /// host can make deterministically is a rejection rather than an outcome nobody can
    /// establish. It checks the resource's owner, that it is still open, that the upstream's own
    /// deadline has not passed, everything the claim itself rechecks, and that the decision is one
    /// the recorded interpretation actually offered.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::UnknownSubject`] when the resource is not one this broker holds,
    /// [`BrokerError::PermissionDenied`] when it belongs to another instance or its decoder may no
    /// longer answer, [`BrokerError::Arbitration`] when it has already been answered,
    /// [`BrokerError::StaleBinding`] when the source generation has moved, and
    /// [`BrokerError::PreconditionFailed`] when the deadline has passed, rich work is suspended or
    /// the decision is not one the request offered.
    pub fn check_answerable(
        &self,
        target: &AgentMutationTarget,
        resource_id: kr_protocol::ids::PendingResourceId,
        option_id: &str,
        now: TimestampMs,
    ) -> Result<()> {
        self.state()
            .check_answerable_in(target, resource_id, Some(option_id), now)
    }

    /// Checks that one pending resource can still be answered for the instance a call targets,
    /// whatever decision the answer carries.
    ///
    /// This is [`Broker::check_answerable`] without its last step: the resource's owner, that it
    /// is still open, that the upstream's own deadline has not passed, that an interpretation was
    /// recorded, and everything the claim rechecks. A call that names a pending resource before
    /// its decision is known is checked with this, so a resource the call cannot answer is refused
    /// for that resource's own reason before anything is marked.
    ///
    /// # Errors
    ///
    /// Returns what [`Broker::check_answerable`] returns, except the refusal of a decision the
    /// request did not offer.
    pub fn check_resource_answerable(
        &self,
        target: &AgentMutationTarget,
        resource_id: kr_protocol::ids::PendingResourceId,
        now: TimestampMs,
    ) -> Result<()> {
        self.state()
            .check_answerable_in(target, resource_id, None, now)
    }

    /// Checks everything a plugin action call can be refused for before anything is marked.
    ///
    /// This is the same work `plugin.action.invoke` does up to the point of issuing the token: the
    /// registered action, the instance's fence and transport, and the invocation's own authority,
    /// which is the grant, the binding revision and the capability. Running it first is what keeps
    /// a withdrawn grant from being discovered after the receipt marker.
    ///
    /// # Errors
    ///
    /// Returns whatever [`Broker::check_action`] returns, and
    /// [`BrokerError::Grant`], [`BrokerError::StaleBinding`] or
    /// [`BrokerError::UnsupportedCapability`] when the invocation's own authority does not hold.
    pub fn check_invocable(
        &self,
        caller: &Caller,
        binding_id: BrokerBindingId,
        params: &PluginActionInvokeParams,
        now: TimestampMs,
    ) -> Result<()> {
        let registered = self.check_action(binding_id, params)?;
        let invocation = Self::invocation_for(
            caller,
            &registered,
            params,
            Self::executable_arguments(params)?,
        );
        let mut state = self.state();
        state.admit_mutation_in(
            &params.target,
            registered.capability.clone(),
            RichOperation::PluginAction,
            None,
            Responsible::Binding(binding_id),
            UpstreamBody::Cancel,
            None,
            now,
        )?;
        state.check_invocation(binding_id, &invocation)?;
        // And there has to be a token to issue. A full table refuses every invocation whatever
        // the caller does, so it is refused here rather than after the marker.
        state.tokens.check_capacity()?;
        Ok(())
    }

    /// Returns the one encoding of an invocation's arguments this host will transmit.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::InvalidArgument`] when the arguments are not an encoding this host
    /// can carry to an upstream.
    pub(crate) fn executable_arguments(params: &PluginActionInvokeParams) -> Result<Vec<u8>> {
        let arguments: serde_json::Value = serde_json::from_slice(params.parameters.as_slice())
            .map_err(|error| {
                BrokerError::invalid(format!(
                    "{}'s parameters are not an encoding this host can carry to an upstream: \
                     {error}",
                    params.action
                ))
            })?;
        // Arguments whose top-level object names a member twice are refused rather than resolved,
        // for the reason a native frame that does is: the parse keeps the last one, another
        // participant in the same protocol may keep the first, and what this host hashed would
        // not be what the upstream acted on. The check is top-level, as the frame reader's is; a
        // nested repetition is normalised into the one form this host transmits.
        if let serde_json::Value::Object(members) = &arguments
            && crate::broker::gateway::count_member_names(params.parameters.as_slice())?
                != members.len()
        {
            return Err(BrokerError::invalid(format!(
                "{}'s parameters name a member more than once, and two readers of them could \
                 disagree",
                params.action
            )));
        }
        serde_json::to_vec(&arguments).map_err(|error| {
            BrokerError::invalid(format!(
                "{}'s parameters will not encode: {error}",
                params.action
            ))
        })
    }

    fn invocation_for(
        caller: &Caller,
        registered: &RegisteredAction,
        params: &PluginActionInvokeParams,
        arguments: Vec<u8>,
    ) -> Invocation {
        Invocation {
            actor_id: caller.actor_id.clone(),
            grant: registered.grant,
            grant_id: caller.grant_id,
            application_instance_id: params.target.subject.application_instance_id,
            binding_revision: params.target.binding_revision,
            action: params.action.clone(),
            draft_id: params.draft_id.as_ref().copied(),
            capability: registered
                .capability
                .clone()
                .map(|capability| (capability, None)),
            parameters: arguments,
        }
    }

    /// Validates the effect one component prepared against the token it prepared it under.
    ///
    /// Section 11: "Its effect plan can use only resources and operations permitted by that
    /// invocation." Four things are compared, and each of them is a way a component could ask for
    /// something it was not invited to do: the action, the operation's own grant, the effect class
    /// the action declared, and the draft the invocation named.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::Token`] when the plan is not the invocation's,
    /// [`BrokerError::Grant`] when the binding does not hold the grant the operation needs,
    /// [`BrokerError::InvalidArgument`] when the declared class disagrees with the operation, and
    /// [`BrokerError::PreconditionFailed`] when the draft the plan acts on is not the one the
    /// invocation named or is one this host cannot resolve.
    pub fn validate_effect(
        &self,
        admitted: &MutationAdmission,
        effect: &kr_protocol::broker::PreparedEffect,
    ) -> Result<()> {
        // Everything this invocation was admitted with, read once. The permit's lock is held only
        // for the read: what follows calls out to the draft store and then takes the broker's own
        // lock, and holding two locks across either would make the order they are taken in matter.
        let (token, declared, draft, arguments) = {
            let held = admitted.held();
            let permit = held.as_ref().ok_or(BrokerError::AlreadyTransmitted)?;
            let UpstreamBody::PluginAction { parameters, .. } = &permit.request.body else {
                return Err(BrokerError::invalid(
                    "an effect plan belongs to a plugin action and this admission carries another \
                     operation",
                ));
            };
            (
                permit.token.clone().ok_or_else(|| {
                    BrokerError::invalid("this admission carries no action token")
                })?,
                permit.declared.clone().ok_or_else(|| {
                    BrokerError::invalid("this admission carries no action declaration")
                })?,
                permit.draft.clone(),
                parameters.clone(),
            )
        };
        let binding_id = match admitted.responsible() {
            Responsible::Binding(binding_id) => binding_id,
            Responsible::Transport => {
                return Err(BrokerError::invalid(
                    "an effect plan belongs to a component invocation and this admission names \
                     none",
                ));
            }
        };
        // The arguments this plan is for are the arguments that will execute. The digest is
        // computed from them here rather than read from the plan: a hash a component supplied
        // says only that the component can write a hash.
        let computed =
            kr_protocol::scalars::Digest256::from_bytes(kr_cbor::sha256(arguments.as_slice()));
        if computed != token.parameter_hash {
            return Err(BrokerError::Token(
                kr_protocol::broker::TokenError::Mismatch {
                    field: "parameter_hash",
                },
            ));
        }
        if effect.argument_hash != computed {
            return Err(BrokerError::Token(
                kr_protocol::broker::TokenError::Mismatch {
                    field: "argument_hash",
                },
            ));
        }
        if effect.action != token.action {
            return Err(BrokerError::Token(
                kr_protocol::broker::TokenError::Mismatch { field: "action" },
            ));
        }
        // A read cannot arrive on the write path, and an operation that changes the upstream is
        // not a read whatever the plan calls it.
        if effect.class != EffectClass::Write || !effect.operation.writes() {
            return Err(BrokerError::invalid(format!(
                "{} changes the upstream and this plan declares it {:?}",
                effect.operation, effect.class
            )));
        }
        // The draft. A plan that names one names the invocation's own, whether the manifest
        // required a draft or not: a component invited to act on nothing cannot acquire a draft by
        // putting one in its plan.
        if effect.draft_id.as_ref() != token.draft_id.as_ref() {
            return Err(BrokerError::PreconditionFailed {
                detail: format!(
                    "this plan acts on {} and the invocation named {}",
                    effect
                        .draft_id
                        .as_ref()
                        .map_or_else(|| "no draft".to_owned(), ToString::to_string),
                    token
                        .draft_id
                        .as_ref()
                        .map_or_else(|| "none".to_owned(), ToString::to_string)
                ),
            });
        }
        // The draft store is not the broker's, so it was asked before this broker's lock was taken
        // and its answer is what this transaction is given.
        if let Some(named) = effect.draft_id.as_ref() {
            if !effect.operation.may_act_on_a_draft() {
                return Err(BrokerError::invalid(format!(
                    "{} acts on no draft and this plan named one",
                    effect.operation
                )));
            }
            let snapshot = draft.ok_or_else(|| BrokerError::PreconditionFailed {
                detail: format!("this plan acts on {named} and the invocation resolved no draft"),
            })?;
            if &snapshot.draft_id != named {
                return Err(BrokerError::PreconditionFailed {
                    detail: format!(
                        "this plan acts on {named} and the invocation was admitted against {}",
                        snapshot.draft_id
                    ),
                });
            }
        } else if declared.needs_draft {
            return Err(BrokerError::PreconditionFailed {
                detail: format!(
                    "{} acts on a draft and this plan named none",
                    effect.operation
                ),
            });
        }
        // And then one transaction. The declaration in force, the grant the operation needs and
        // the invocation's own authority are read together, and the plan becomes executable in
        // the same operation, so nothing any of them depends on can move between the last check
        // and the moment the permit will carry the plan.
        let state = self.state();
        let registered = state
            .registered_action_in(binding_id, &token.action)?
            .ok_or_else(|| {
                BrokerError::unknown(format!("{} is no longer a registered action", token.action))
            })?;
        if registered != declared {
            return Err(BrokerError::PreconditionFailed {
                detail: format!(
                    "{} was admitted under one declaration and another is registered now",
                    token.action
                ),
            });
        }
        let Some(declared) = registered.operation else {
            return Err(BrokerError::invalid(format!(
                "{} declares no operation a component prepares, and this plan prepares {}",
                token.action, effect.operation
            )));
        };
        if declared != effect.operation {
            return Err(BrokerError::invalid(format!(
                "{} is declared as {declared} and this plan prepares {}",
                token.action, effect.operation
            )));
        }
        if registered.effect != effect.class {
            return Err(BrokerError::invalid(format!(
                "{} is declared {:?} and this plan declares it {:?}",
                token.action, registered.effect, effect.class
            )));
        }
        // The operation's own grant, checked against the binding as it stands rather than against
        // the grant the token was issued under: a grant withdrawn while the component was working
        // is not a grant. An operation no plugin grant covers is refused outright.
        let needed = effect.operation.grant().ok_or_else(|| {
            BrokerError::denied(format!(
                "{} is not something a component grant carries, so no effect plan may ask for it",
                effect.operation
            ))
        })?;
        // The invocation's own authority, as it stands now. The token was spent to invite the
        // component to prepare this plan, so it is not proof of anything by the time the plan
        // arrives: a grant withdrawn, a thread selection advanced or a capability invalidated
        // while the component was working is a plan this host will not carry.
        state.check_invocation_for(binding_id, &token, registered.capability.clone())?;
        // The grant the operation needs joins the ones the spend required, and the admission holds
        // them all for each later ask.
        let package = admitted.package_needing(needed).ok_or_else(|| {
            BrokerError::invalid("this admission carries no package grants to require")
        })?;
        state.check_package_grants(&package)?;
        // The plan itself goes into the permit, and the operation it prepares goes into the body
        // that will be transmitted. What reaches the upstream is therefore the plan that was
        // checked, rather than an operation beside a flag saying a plan was seen.
        let mut held = admitted.held();
        let permit = held.as_mut().ok_or(BrokerError::AlreadyTransmitted)?;
        let mut prepared = permit.request.clone();
        if let UpstreamBody::PluginAction { operation, .. } = &mut prepared.body {
            *operation = Some(effect.operation);
        }
        // The transport is asked about the operation it will be given, now that the plan names
        // it: what the connection carries for this action has to be what the action's class
        // declares. A transport that refuses it leaves the permit with no plan to carry.
        permit.dispatch.admit(&prepared)?;
        permit.request = prepared;
        permit.plan = Some(effect.clone());
        admitted.hold_package(package);
        Ok(())
    }

    /// Admits one action the host carries out itself, by redrawing the package's own document.
    ///
    /// It is admitted on the right its class needs, which the service holds the caller to, and on
    /// what this broker holds now: the binding runs on the instance the call names, in this
    /// worker's session, at the binding revision the call was prepared at; its package registered
    /// the action as one it presents; the binding holds the grant the action's class needs; and
    /// its rich capabilities are not disabled. Nothing more: no token is issued, no plan is asked
    /// for, and nothing leaves the host. A call that names a draft or a pending request names
    /// something a presentation does not act on, and is refused.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::UnknownSubject`] for a session, binding, instance or action this
    /// broker does not hold, [`BrokerError::PermissionDenied`] for a binding bound to another
    /// instance, [`BrokerError::InvalidArgument`] for an action its package does not present or a
    /// call that names a draft or a pending request, [`BrokerError::Grant`] when the binding does
    /// not hold the action's grant, [`BrokerError::UnsupportedCapability`] while its rich
    /// capabilities are disabled, and [`BrokerError::StaleBinding`] when the binding revision has
    /// moved.
    pub fn admit_presentation(
        &self,
        binding_id: BrokerBindingId,
        params: &PluginActionInvokeParams,
    ) -> Result<()> {
        self.check_subject(&params.target.subject)?;
        self.state().admit_presentation_in(binding_id, params)
    }

    /// Checks everything a plugin action call declares, without running it.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::UnknownSubject`] for an action the package did not register,
    /// [`BrokerError::InvalidArgument`] for an effect class that disagrees with the call, and
    /// [`BrokerError::PreconditionFailed`] when a draft the action needs was not named.
    pub fn check_action(
        &self,
        binding_id: BrokerBindingId,
        params: &PluginActionInvokeParams,
    ) -> Result<RegisteredAction> {
        self.state().check_action_in(binding_id, params)
    }

    /// Carries one admitted mutation to the upstream, and records what it answered.
    ///
    /// The argument is a [`MutationAdmission`], which only the broker makes. That is the whole
    /// change from a result the caller could have built: an admission is proof that the complete
    /// invocation was valid against the broker's state at one moment, and a result is a shape.
    ///
    /// # Errors
    ///
    /// Returns whatever the transport itself refuses.
    pub fn dispatch_mutation(
        &self,
        admitted: &MutationAdmission,
        now: TimestampMs,
    ) -> Result<MutationInFlight> {
        let _ = now;
        let taken = self.take_mutation(admitted)?;
        let (dispatch, request) = taken.transmission();
        Ok(taken.submitted(dispatch.submit(&request)?))
    }

    /// Checks again, as the permit is taken, what a permit was admitted against: under the
    /// broker's lock, and then with the transport the admission chose.
    ///
    /// The admission checked the instance's binding, its suspension, the fence and the transport at
    /// one moment, and the bytes follow later. A conversation the terminal selected or left
    /// meanwhile, a frame of a method the table does not classify and a journal fault each change
    /// one of the first three, a connection that ended changes the last, and each stops a permit
    /// admitted before it, so what refuses it here has sent nothing. What nothing can order is the
    /// interval between the permit's taking and its bytes reaching the transport's queue: every
    /// frame the host writes names its thread, so one past this point reaches the thread the
    /// binding named at the admission, never another.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::PreconditionFailed`] while rich work is fenced or suspended,
    /// [`BrokerError::UnsupportedCapability`] for an instance that holds an image refusal,
    /// [`BrokerError::StaleBinding`] when the binding moved, [`BrokerError::UnknownSubject`] for an
    /// instance this broker no longer holds, and whatever the transport refuses.
    fn recheck_permit(
        &self,
        admitted: &MutationAdmission,
        dispatch: &std::sync::Arc<dyn UpstreamDispatch>,
        request: &UpstreamRequest,
    ) -> Result<()> {
        let against = admitted.admitted_against();
        self.recheck_broker(&against, request)?;
        // The transport is asked outside the broker's lock: it takes locks of its own, and the
        // binding can move while they are waited for. What the broker holds is read again after
        // them, so the last ask before the permit leaves is the broker's.
        dispatch.admit(request)?;
        self.recheck_broker(&against, request)
    }

    /// Asks the broker's checks again, immediately before the transport's call that takes the
    /// operation, on the thread that makes it: the hop to that thread waits for the blocking pool,
    /// and the binding can move in that wait.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::NotTransmitted`] with what refused, since nothing has been handed to
    /// the transport.
    pub fn recheck_before_submit(
        &self,
        against: &AdmittedAgainst,
        request: &UpstreamRequest,
    ) -> Result<()> {
        #[cfg(feature = "testing")]
        self.at_submit_pause();
        self.recheck_broker(against, request)
            .map_err(|refusal| BrokerError::NotTransmitted(Box::new(refusal)))
    }

    /// The broker's checks, asked again under its lock, with the deadlines read on the clocks as
    /// they stand at the end of the checks.
    fn recheck_broker(&self, admitted: &AdmittedAgainst, request: &UpstreamRequest) -> Result<()> {
        self.state()
            .checks(admitted, request, self.deadline_now(), Ask::Again)
    }

    /// Takes one admitted mutation's permit without handing it to the transport, so the caller
    /// can make the transport's own call wherever it chooses.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::InvalidArgument`] for an admission that answers a pending resource,
    /// which is recorded by the route that settles it, and [`BrokerError::AlreadyTransmitted`] for
    /// a permit already taken.
    pub fn take_mutation(&self, admitted: &MutationAdmission) -> Result<TakenMutation> {
        // An answer settles its resource, and this route does not settle anything. Refusing it
        // before the permit is taken leaves the approval's own admission intact.
        if admitted.resource_id().is_some() {
            return Err(BrokerError::invalid(
                "this admission answers a pending resource, and an answer is recorded by the \
                 route that settles it",
            ));
        }
        let permit = admitted.take()?;
        self.recheck_permit(admitted, &permit.dispatch, &permit.request)
            .map_err(|refusal| BrokerError::NotTransmitted(Box::new(refusal)))?;
        Ok(TakenMutation {
            turn_id: permit.request.turn_id.clone(),
            dispatch: permit.dispatch,
            request: permit.request,
            binding_revision: admitted.binding_revision(),
        })
    }

    /// Checks that a read names an instance this worker serves, in the session it says.
    fn check_subject(&self, subject: &AgentSubject) -> Result<()> {
        if self.serves_session(subject.session_id) {
            Ok(())
        } else {
            Err(BrokerError::unknown(format!(
                "this worker does not serve session {}",
                subject.session_id
            )))
        }
    }
}

impl crate::broker::BrokerState {
    /// The checks an admission of a mutation depends on, on the state the caller holds the lock of,
    /// against what the admission is made for (see [`AdmittedAgainst`]): that rich work is not
    /// fenced, that the instance exists and its mutations are not suspended, that it holds no image
    /// refusal (every later ask), that its binding is the one named, that the turn still fits the
    /// operation, that the component answerable for the dispatch and the capability the operation
    /// depends on are still working (the first admission's ask alone: see [`Ask`]), that an
    /// answer's decoder still holds its authority, that the binding of a plugin action still holds
    /// the package grants its admission required, and that no deadline that bounds the operation
    /// has passed at `wall_now`.
    ///
    /// The first admission asks it, and every later ask of the same admission asks it again, so
    /// that one list stands in both places. It makes no change: what the first admission does
    /// besides asking (counting a fenced refusal, taking the transport) stays with the caller.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::PreconditionFailed`] while rich work is fenced or suspended,
    /// [`BrokerError::UnsupportedCapability`] for an instance that holds an image refusal,
    /// [`BrokerError::StaleBinding`] when the binding moved, [`BrokerError::UnknownSubject`] for an
    /// instance this broker no longer holds or, for a plugin action, a binding that is gone,
    /// [`BrokerError::Grant`] for a package grant that was removed, and the refusal of the
    /// component, the capability or the deadline that stopped it.
    pub(crate) fn checks(
        &self,
        against: &AdmittedAgainst,
        request: &UpstreamRequest,
        wall_now: TimestampMs,
        ask: Ask<'_>,
    ) -> Result<()> {
        self.volatile.require_rich_work()?;
        let application_instance_id = against.application_instance_id();
        let instance = self
            .instances
            .get(&application_instance_id)
            .ok_or_else(|| crate::broker::unknown_instance(application_instance_id))?;
        if let Some(reason) = instance.suspension_reason() {
            return Err(BrokerError::mutations_suspended(reason));
        }
        // An image refusal withdrew this instance's evidence after the admission, so a permit
        // admitted before it is stopped here, with nothing sent. The first admission does not ask
        // it: an operation that names a capability is refused there for that evidence, and the
        // take refuses every other one.
        if matches!(ask, Ask::Again) && self.capabilities.is_held(application_instance_id) {
            return Err(BrokerError::UnsupportedCapability {
                detail: "the host cannot confirm that this installation's program still runs the code it checked, so nothing is sent for it".to_owned(),
            });
        }
        if instance.binding_revision != against.binding_revision() {
            return Err(BrokerError::StaleBinding {
                detail: format!(
                    "{} was prepared at binding revision {} and the binding is at {}",
                    request.operation,
                    against.binding_revision(),
                    instance.binding_revision
                ),
            });
        }
        // A turn starts or ends without moving the binding's revision: what the operation names
        // or needs of the turn is read again.
        crate::broker::check_turn(
            request.operation,
            request.turn_id.as_ref(),
            instance.turn_id.as_ref(),
        )?;
        if let Ask::First {
            responsible,
            capability,
        } = ask
        {
            self.check_responsible(application_instance_id, responsible)?;
            // The capability is rechecked independently of everything else, because it answers
            // its own question: the grant says whether this actor may, and this says whether it
            // would work. An operation that names none has none to recheck.
            if let Some(capability_id) = capability {
                self.capabilities
                    .recheck(application_instance_id, capability_id, None)?;
            }
        }
        // An answer is trusted to its decoder's authority, which an owner or a narrower
        // installation withdraws without moving the revision either.
        if let Some(resource_id) = against.resource_id() {
            self.recheck_answer_trust(resource_id)?;
        }
        // A plugin action is held to the grants its admission required of the package: a narrower
        // installation withdraws them at once and moves no revision either. A component's disabled
        // state and a capability's evidence are not authority and are not asked again, so a
        // revocation or a fault lets what was admitted finish.
        if let Some(package) = against.package() {
            self.check_package_grants(package)?;
        }
        // The deadlines last: nothing but the return stands between their reading and the caller.
        against.require_in_time(wall_now)
    }

    /// Reads an answering action's call under the broker's lock: the resource it answers and the
    /// decision it carries.
    ///
    /// The plugin half comes first: the action is registered for this binding as an answer, and the
    /// binding holds the grant it needs; the call names the resource it answers; this binding is the
    /// resource's decoder, because the answer carries the decoder's meaning; and the decision is read
    /// from the call's parameters by the name the declaration gives it.
    fn read_plugin_answer(
        &self,
        binding_id: BrokerBindingId,
        params: &PluginActionInvokeParams,
    ) -> Result<(kr_protocol::ids::PendingResourceId, String)> {
        let resource_id = params.resource_id.as_ref().copied().ok_or_else(|| {
            BrokerError::invalid(format!(
                "{} answers a pending request, and this call names none",
                params.action
            ))
        })?;
        let arguments: serde_json::Value = serde_json::from_slice(
            &crate::broker::Broker::executable_arguments(params)?,
        )
        .map_err(|error| {
            BrokerError::invalid(format!(
                "{}'s parameters will not read: {error}",
                params.action
            ))
        })?;
        let registered = self.check_action_in(binding_id, params)?;
        let decision = registered.decision.as_ref().ok_or_else(|| {
            BrokerError::invalid(format!(
                "{} is not registered as an answer to a pending request",
                params.action
            ))
        })?;
        let binding = self
            .bindings
            .get(&binding_id)
            .ok_or_else(|| crate::broker::unknown_binding(binding_id))?;
        if registered.grant != BrokerGrant::ApprovalInterpreter
            || !binding.grants.holds(registered.grant)
        {
            return Err(BrokerError::Grant(
                kr_protocol::broker::GrantError::NotHeld {
                    grant: BrokerGrant::ApprovalInterpreter,
                },
            ));
        }
        if self.decoder_of(resource_id)? != Some(binding_id) {
            return Err(BrokerError::denied(format!(
                "{resource_id} was not interpreted by {}, so an answer from it would not carry \
                 the meaning a person was shown",
                params.plugin_id
            )));
        }
        let option_id = arguments
            .get(decision.as_str())
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| {
                BrokerError::invalid(format!(
                    "{}'s parameters carry no {decision} to answer with",
                    params.action
                ))
            })?
            .to_owned();
        Ok((resource_id, option_id))
    }

    /// Admits one presentation action under the broker's lock. See [`Broker::admit_presentation`].
    fn admit_presentation_in(
        &self,
        binding_id: BrokerBindingId,
        params: &PluginActionInvokeParams,
    ) -> Result<()> {
        let binding = self
            .bindings
            .get(&binding_id)
            .ok_or_else(|| crate::broker::unknown_binding(binding_id))?;
        let application_instance_id = params.target.subject.application_instance_id;
        if binding.application_instance_id != application_instance_id {
            return Err(BrokerError::denied(format!(
                "binding {binding_id} is not bound to {application_instance_id}"
            )));
        }
        let registered = binding.actions.get(&params.action).ok_or_else(|| {
            BrokerError::unknown(format!(
                "{} is not an action {} registered",
                params.action, params.plugin_id
            ))
        })?;
        if !registered.presentation {
            return Err(BrokerError::invalid(format!(
                "{} is not an action its package presents",
                params.action
            )));
        }
        if params.draft_id.is_present() || params.resource_id.is_present() {
            return Err(BrokerError::invalid(format!(
                "{} redraws its package's own document, and acts on no draft and no pending \
                 request",
                params.action
            )));
        }
        binding.grants.require(registered.grant)?;
        if let Some(reason) = binding.rich_disabled.as_ref() {
            return Err(BrokerError::binding_disabled(reason));
        }
        let instance = self
            .instances
            .get(&application_instance_id)
            .ok_or_else(|| crate::broker::unknown_instance(application_instance_id))?;
        if instance.binding_revision != params.target.binding_revision {
            return Err(BrokerError::StaleBinding {
                detail: format!(
                    "{} was prepared at binding revision {} and the binding is at {}",
                    params.action, params.target.binding_revision, instance.binding_revision
                ),
            });
        }
        Ok(())
    }

    /// Checks, under one hold of the broker's lock, that a resource can be answered for `target`,
    /// with `option_id` when the answer's decision is known. See [`Broker::check_answerable`].
    ///
    /// One hold, because every step reads a resource that can change: a resource settled and
    /// forgotten between two steps would be refused by the later one as unknown rather than as
    /// ended.
    pub(crate) fn check_answerable_in(
        &self,
        target: &AgentMutationTarget,
        resource_id: kr_protocol::ids::PendingResourceId,
        option_id: Option<&str>,
        now: TimestampMs,
    ) -> Result<()> {
        // The ledger's record answers for a resource whose settlement is final, so it is refused
        // as ended, as it was while the live arbitration held it.
        let resource = self.resource(resource_id)?;
        if resource.application_instance_id != target.subject.application_instance_id {
            return Err(BrokerError::denied(format!(
                "{resource_id} belongs to another application instance"
            )));
        }
        // One resolution per pending resource. A resource that has already reached an answer,
        // been cancelled or been left uncertain is not answerable again, and saying so here is
        // what keeps the claim below from being the thing that discovers it.
        if resource.state != PendingState::Pending {
            return Err(BrokerError::Arbitration(
                kr_protocol::gateway::ArbitrationError::AlreadyResolved {
                    state: resource.state,
                },
            ));
        }
        // The same bound the claim uses: at the deadline the answer is already too late, so an
        // answer admitted here would be refused a moment later, after the marker.
        if let Some(deadline) = resource.deadline_ms.as_ref()
            && deadline.get() <= now.get()
        {
            return Err(upstream_deadline_passed(resource_id, *deadline));
        }
        let entry = self.ledger.decoding(resource_id)?.ok_or_else(|| {
            BrokerError::PreconditionFailed {
                detail: format!(
                    "{resource_id} has no recorded interpretation, so there is nothing to answer"
                ),
            }
        })?;
        // The rest is exactly what the claim rechecks: the instance's rich work is not suspended,
        // the request's generation is still the instance's own, and the decoder that interpreted
        // it may still encode the answer. Sharing that check is what keeps this from admitting
        // something the claim would refuse a moment later, after the marker.
        self.recheck_answerable(resource_id)?;
        match option_id {
            Some(option_id) if !entry.offers(option_id) => Err(BrokerError::PreconditionFailed {
                detail: format!("{option_id} is not one of the decisions this request offered"),
            }),
            _ => Ok(()),
        }
    }

    /// The answer transaction, under the broker's lock: the resource, the mutation, the claim and
    /// the resource's one transmission. See [`Broker::admit_approval`].
    fn admit_answer_in(
        &mut self,
        caller: &Caller,
        params: &AgentApprovalRespondParams,
        encoded: Option<&[u8]>,
        now: TimestampMs,
    ) -> Result<MutationAdmission> {
        let resource = self.resource(params.resource_id)?;
        if resource.application_instance_id != params.target.subject.application_instance_id {
            return Err(BrokerError::denied(format!(
                "{} belongs to another application instance",
                params.resource_id
            )));
        }
        // One resolution per pending resource. A resource that has already reached an answer, been
        // cancelled or been left uncertain is not answerable again, and saying so here is what
        // keeps the claim from being the thing that discovers it.
        if resource.state != PendingState::Pending {
            return Err(BrokerError::Arbitration(
                kr_protocol::gateway::ArbitrationError::AlreadyResolved {
                    state: resource.state,
                },
            ));
        }
        if let Some(deadline) = resource.deadline_ms.as_ref()
            && deadline.get() <= now.get()
        {
            return Err(upstream_deadline_passed(params.resource_id, *deadline));
        }
        // The answer is written by whoever read the request: the component that read it, which
        // writes it before this and hands the bytes in, or the connector's table, which writes it
        // here. The table does not stand in for a component, and a component's bytes are not
        // adopted for a request it did not read.
        match (self.encoder_of(params.resource_id)?, encoded) {
            (Some(_), None) => {
                return Err(BrokerError::PreconditionFailed {
                    detail: format!(
                        "{} was read by a component, which writes its answer, and this call \
                         carries none",
                        params.resource_id
                    ),
                });
            }
            (None, Some(_)) => {
                return Err(BrokerError::invalid(format!(
                    "{} was not read by a component, so no component's bytes answer it",
                    params.resource_id
                )));
            }
            _ => {}
        }
        // The component answerable for an approval is the decoder that interpreted it: it is the
        // one whose meaning the answer carries, and a fault in it disables this dispatch whatever
        // else is bound to the instance.
        let responsible = self
            .decoder_of(params.resource_id)?
            .map_or(Responsible::Transport, Responsible::Binding);
        let capability_id = CapabilityId::new("agent.approval")
            .map_err(|error| BrokerError::invalid(format!("capability name: {error}")))?;
        // The answer goes out on the connection whose resource it resolves, so the transport is
        // chosen from the resource here rather than being whichever one the instance last bound.
        // A connection that has gone is `UPSTREAM_UNAVAILABLE` before anything is claimed, not a
        // mismatch a writer finds after the marker.
        let connection = resource.request.connection;
        let transport = self
            .connection_dispatch
            .get(&connection)
            .cloned()
            .ok_or_else(|| BrokerError::UpstreamUnavailable {
                detail: format!(
                    "{} was asked on {connection} and nothing carries an answer out on it now",
                    params.resource_id
                ),
            })?;
        let admitted = self.admit_mutation_in(
            &params.target,
            Some(capability_id),
            RichOperation::ApprovalRespond,
            None,
            responsible,
            UpstreamBody::Cancel,
            Some(transport),
            now,
        )?;
        let claim = self.claim_in(params.resource_id, &caller.actor_id, now)?;
        // From here the claim is held, so anything that fails before the marker gives it back
        // rather than leaving the resource stuck behind a claim nobody will spend.
        let dispatch = match self.admit_dispatch_in(&claim, &params.option_id, encoded) {
            Ok(dispatch) => dispatch,
            Err(error) => {
                crate::broker::settled(self.release_claim_in(&claim, now));
                return Err(error);
            }
        };
        let body = UpstreamBody::Approval {
            resource_id: params.resource_id,
            upstream_request_id: dispatch.upstream_request_id.clone(),
            method: dispatch.method.clone(),
            option_id: params.option_id.clone(),
            response: dispatch.response.clone(),
        };
        let admitted = admitted
            .with_body(body)
            .with_approval(claim.clone(), dispatch);
        // The transport is asked about the answer it will actually be given, which is the frame
        // the core just prepared. A transport that cannot carry it gives the resource back, under
        // the lock this admission already holds: going back to the broker for it here would be a
        // second acquisition of a lock this frame never let go of.
        if let Err(error) = admitted.check_transport() {
            crate::broker::settled(self.release_claim_in(&claim, now));
            return Err(error);
        }
        Ok(admitted)
    }
}

/// How much a list's encoding can grow past the empty list's beyond its items: its length is
/// written ahead of it in one byte when it is empty and in at most nine.
const LIST_LENGTH_GROWTH: u64 = 8;

/// What an `agent.snapshot` answer carrying `binding` encodes to before its first entry, with
/// everything in it that varies at its widest.
///
/// The binding is the one the answer carries, measured as it is. The counters and the
/// continuation are not known until the part has been read, so they are measured at their
/// largest, and so is the length the entry list gains as it grows: a part cut against a narrower
/// measurement would be cut too generously, and the answer it ends up in would be larger than the
/// bound it was cut for.
fn widest_empty_snapshot(binding: &AgentBindingState) -> u64 {
    let widest = AgentSnapshotResult {
        binding: binding.clone(),
        entries: Vec::new(),
        continuation: Nullable::some(SemanticContinuation {
            limit: SemanticLimit::Bytes,
            limit_value: U64::new(u64::MAX),
            from_node: U64::new(u64::MAX),
            nodes: U64::new(u64::MAX),
            bytes: U64::new(u64::MAX),
        }),
        history_gap: true,
        withheld_entries: U64::new(u64::MAX),
    };
    crate::broker::semantic::encoded_bytes(&widest).saturating_add(LIST_LENGTH_GROWTH)
}

/// Builds one command an agent advertises.
#[must_use]
pub fn command(name: &str, summary: &str, parameter_encoding: &str) -> AgentCommand {
    AgentCommand {
        name: name.to_owned(),
        summary: summary.to_owned(),
        parameter_encoding: parameter_encoding.to_owned(),
    }
}

/// The instance one subject names.
#[must_use]
pub const fn subject(
    session_id: SessionId,
    application_instance_id: ApplicationInstanceId,
) -> AgentSubject {
    AgentSubject {
        session_id,
        application_instance_id,
    }
}

#[cfg(test)]
#[test]
fn terminal_commands_require_a_live_binding_with_matching_identity() {
    use crate::broker::binder::MatchedExecutable;
    use crate::broker::catalogue::{Admissions, testing};
    use crate::broker::connectors::{ConnectorSources, QualifiedExecutable, fixture};
    use kr_protocol::ids::{PluginId, PublisherId};
    use kr_protocol::scalars::{Digest256, Uuid};
    use serde_json::json;

    let root = tempfile::tempdir().expect("package directory");
    let path = root.path().join("session.sqlite");
    let journal = crate::journal::Journal::open(&path).expect("journal");
    let session = kr_protocol::ids::SessionId::new(Uuid::NIL);
    let instance = ApplicationInstanceId::new(Uuid::from_bytes([1; 16]));
    let id = BrokerBindingId::new(Uuid::from_bytes([2; 16]));
    let broker = Broker::open(
        Some(&path),
        session,
        std::sync::Arc::clone(journal.health()),
    )
    .expect("broker");
    broker
        .register_instance(
            instance,
            kr_protocol::broker::IntegrationMode::NativeBridge,
            None,
            None,
        )
        .expect("registered");
    let mut table: serde_json::Value =
        serde_json::from_str(&fixture::connector_json()).expect("table");
    table["terminal_commands"] = json!([{"name":"help","summary":"Show help."}]);
    let mut source = fixture::package_with_connector(
        root.path(),
        std::path::Path::new(fixture::FORWARDER),
        &fixture::Shape::claude_code(),
        table.to_string(),
    )
    .expect("package");
    let digest = Digest256::from_bytes(fixture::QUALIFIED_DIGEST);
    source.qualified = vec![QualifiedExecutable {
        digest,
        version: fixture::QUALIFIED_VERSION.to_owned(),
    }];
    let sources = ConnectorSources::new();
    let frame = testing::admit(
        &Admissions::new(),
        &sources,
        &broker,
        vec![testing::admitted(&source)],
        1,
    );
    broker
        .bind(
            id,
            instance,
            source.package_digest,
            frame,
            MatchedExecutable {
                path: "/usr/local/bin/claude".to_owned(),
                digest,
            },
            kr_ipc::now_ms(),
        )
        .expect("bind");
    let read = || {
        broker
            .agent_terminal_commands(
                &AgentTerminalCommandsParams {
                    subject: subject(session, instance),
                },
                &sources,
            )
            .expect("read")
    };
    assert_eq!(read().state, AgentTerminalCommandsState::Listed);
    let original = broker.binding_record(id).expect("bound");
    let mut annotation = original.clone();
    annotation.executable = None;
    broker.state().bindings.insert(id, annotation);
    let result = read();
    assert_eq!(result.state, AgentTerminalCommandsState::BuildNotQualified);
    assert!(result.commands.is_empty());
    for mut changed in [
        crate::broker::Binding {
            ending: true,
            ..original.clone()
        },
        crate::broker::Binding {
            plugin_id: PluginId::new("other/plugin").expect("id"),
            ..original.clone()
        },
        crate::broker::Binding {
            publisher_id: PublisherId::new("other").expect("publisher"),
            ..original.clone()
        },
        crate::broker::Binding {
            package_digest: Digest256::from_bytes([0x55; 32]),
            ..original.clone()
        },
    ] {
        changed.revoked = false;
        broker.state().bindings.insert(id, changed);
        let answer = read();
        assert_eq!(answer.state, AgentTerminalCommandsState::NoneDeclared);
        assert!(answer.commands.is_empty());
    }
    broker.state().bindings.insert(id, original);
    broker
        .state()
        .volatile
        .raise("storage", 0, kr_ipc::now_ms());
    let result = read();
    assert!(result.binding.rich_mutations_suspended);
    assert_eq!(
        result.binding,
        broker.binding_state(instance).expect("fence")
    );
}
