//! The three narrow seams the host implements.
//!
//! This crate never opens a store, never reaches a worker and never performs an effect. It reads
//! through [`ContextSource`], decides against what [`VoiceAuthority`] gives it, and proposes
//! through [`ActionSubmitter`]. Keeping them narrow is what makes the data-access boundary in the
//! crate documentation checkable rather than asserted: there is no other way in or out.

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use kr_protocol::action::RevocationBarrier;
use kr_protocol::grant::Grant;
use kr_protocol::ids::{ActionId, ApprovalRequestId, DeviceId, GrantId, SessionId};
use kr_protocol::scalars::{CanonicalSet, Digest256};
use kr_protocol::voice::{VoiceAction, VoiceContextClass, VoiceDelegationId};

use crate::error::Result;

/// A boxed future, so every seam stays usable behind a trait object.
pub type VoiceFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T>> + Send + 'a>>;

/* -------------------------------------------------------------------------- */
/* Reading                                                                     */
/* -------------------------------------------------------------------------- */

/// One piece of content, with the moment it was produced.
///
/// The moment is not decoration. The coordinator applies the grant's history lower bound to every
/// item it is handed, so an item that cannot say when it was produced is an item that cannot be
/// admitted. A decision waiting on a person is the one kind it does not test for age: the moment
/// still places it in the selection's interval.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContextItem {
    /// The text.
    pub text: String,
    /// When it was produced, in UTC milliseconds.
    pub produced_at_ms: u64,
}

impl ContextItem {
    /// Builds an item.
    #[must_use]
    pub fn new(text: impl Into<String>, produced_at_ms: u64) -> Self {
        Self {
            text: text.into(),
            produced_at_ms,
        }
    }
}

/// One piece of content from a class the person selected on top of the default.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectedItem {
    /// Which class it belongs to.
    pub class: VoiceContextClass,
    /// The content.
    pub item: ContextItem,
}

/// A run of content the host's filter kept back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WithheldRun {
    /// Why, in the filter's own words.
    pub reason: String,
    /// How many items.
    pub count: u64,
}

/// What the coordinator asks the host to gather.
///
/// The grant is the **requesting device's**. There is no owner variant and no flag that widens the
/// scope, because section 10 says voice selection intersects the requesting device's scope and
/// cannot use the host owner's broader history by default: a parameter that could express the
/// wider scope would be a parameter somebody could pass.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContextRequest {
    /// The session the context is about.
    pub session_id: SessionId,
    /// The grant the host already checked, and the only scope the selection may use.
    pub grant: Grant,
    /// Content classes the person selected on top of the default.
    pub selected: CanonicalSet<VoiceContextClass>,
}

/// What the host gathered, already filtered.
///
/// Every field here has passed the shared host-side filter at `Surface::VoiceContext` under a
/// viewer scope built from [`ContextRequest::grant`]. The coordinator applies the grant's lower
/// bound again before it uses any of it, so this is a statement the host makes and the coordinator
/// checks rather than one it takes on trust.
///
/// A count in [`Self::withheld`] is made under the scope of the request it answers, and the
/// coordinator serves an answer only when that is the scope that stands when the read ends: when
/// the grant changed during the read, it asks again under the new scope and uses nothing of the
/// first answer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GatheredContext {
    /// The session's description, when the host has one.
    pub session_description: Option<ContextItem>,
    /// The current working directory.
    pub working_directory: Option<ContextItem>,
    /// The active application.
    pub active_application: Option<ContextItem>,
    /// Summaries of the decisions waiting on a person, newest last. They are current state, so the
    /// coordinator does not hold them to the bound's age.
    pub pending_decisions: Vec<ContextItem>,
    /// Semantic messages, oldest first. The coordinator keeps the last twenty.
    pub recent_messages: Vec<ContextItem>,
    /// Content from the classes the person selected.
    pub selected: Vec<SelectedItem>,
    /// The resources the gathering read, as the host names them.
    pub resources: Vec<String>,
    /// What the filter kept back inside the history the grant reaches, so a gap is visible rather
    /// than silent. What lies before the grant's history lower bound is not in the list: a number
    /// for it would say how much history there is before the bound.
    pub withheld: Vec<WithheldRun>,
}

/// Where the coordinator reads a session's content.
pub trait ContextSource: Send + Sync + fmt::Debug {
    /// Gathers what this device may see of one session.
    ///
    /// The implementation passes every item through the shared host-side history filter at
    /// `Surface::VoiceContext`, under a viewer scope built from the request's grant and from
    /// nothing else, and reports what it kept back.
    ///
    /// # Errors
    ///
    /// Returns an error when the session cannot be read.
    fn gather<'a>(&'a self, request: &'a ContextRequest) -> VoiceFuture<'a, GatheredContext>;

    /// Reads the details of one approval request, as the host holds them.
    ///
    /// Section 15 ¶13: an approval decision requires the verified request's details. The
    /// coordinator compares the digest the device answered against this, so a model that invented
    /// the details is refused rather than believed.
    ///
    /// # Errors
    ///
    /// Returns an error when the approval cannot be read.
    fn approval_details<'a>(
        &'a self,
        session_id: SessionId,
        approval_request_id: &'a ApprovalRequestId,
    ) -> VoiceFuture<'a, Option<Digest256>>;

    /// Reads the display number of each of `sessions`, as a person says it.
    ///
    /// A person names a session by its number ("session 3"), and a call reaches a set of sessions
    /// by identity. This is how the coordinator finds which of the call's own sessions the number
    /// named; it asks about no session the call does not reach. A session the host holds no
    /// number for has no entry.
    ///
    /// # Errors
    ///
    /// Returns an error when the host's records cannot be read: a lookup that fails is not the
    /// answer for a session without a number.
    fn display_numbers<'a>(
        &'a self,
        sessions: &'a [SessionId],
    ) -> VoiceFuture<'a, Vec<(SessionId, u64)>>;
}

/* -------------------------------------------------------------------------- */
/* Deciding                                                                    */
/* -------------------------------------------------------------------------- */

/// What a withdrawal of authority leaves to wait for.
///
/// A grant a worker could still be acting under is not gone until that worker holds the revision
/// that refuses it. The host raises that fence as the withdrawal commits; this is the wait for it,
/// to be awaited outside any lock and before the withdrawal is answered, and it ends with the
/// barrier as it stands: every worker that acknowledged, and those that did not, named as pending.
/// A barrier that could not be raised at all is the error. Dropping it does not cancel the fence:
/// a caller that stops waiting stops waiting to answer, and the host raises the fence all the same.
pub type Fence = Pin<Box<dyn Future<Output = Result<RevocationBarrier>> + Send>>;

/// A grant withdrawn.
pub struct Revoked {
    /// When, in UTC milliseconds, by the host's own reading.
    pub at_ms: u64,
    /// The wait for the workers, when the withdrawal owes one.
    pub fence: Option<Fence>,
}

impl fmt::Debug for Revoked {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Revoked")
            .field("at_ms", &self.at_ms)
            .field("fence", &self.fence.is_some())
            .finish()
    }
}

/// A grant written in place of one that was withdrawn.
pub struct Replaced {
    /// The new grant.
    pub grant: Grant,
    /// The wait for the workers, when the withdrawal of the old one owes one.
    pub fence: Option<Fence>,
}

impl fmt::Debug for Replaced {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Replaced")
            .field("grant", &self.grant)
            .field("fence", &self.fence.is_some())
            .finish()
    }
}

/// Where the coordinator reads and writes grants.
///
/// The store is the host's one authority store. This crate reads through its public interface and
/// intersects at decision time; it keeps no authority of its own and holds no second store.
///
/// These calls are synchronous because the host's grant store is: a decision that took a future
/// would be a decision a subject could move underneath. None of them takes a moment to decide at.
/// A grant is live only when it is redeemed, unrevoked and unexpired, and whether it has expired is
/// the host's to say: on its own continuous clock and its own reading of UTC through the clock
/// floor it has written down, which a wall clock wound back does not move. A host that cannot
/// say, because the floor an end was found on is not on record yet, answers with a refusal that
/// gives its reason. An expiry this crate read from a moment the caller passed in would be a
/// decision on raw UTC.
pub trait VoiceAuthority: Send + Sync + fmt::Debug {
    /// Returns the ordinary grant this device holds for `session_id`, when it holds one.
    ///
    /// # Errors
    ///
    /// Returns an error when the store cannot be read, and the host's own refusal when no grant
    /// stands and an end that decides it is not on record.
    fn device_grant(
        &self,
        device_id: DeviceId,
        session_id: Option<SessionId>,
    ) -> Result<Option<Grant>>;

    /// Says whether this device is an owner device: a paired device whose record stands and whose
    /// pairing grant, read as this host lets it be used, holds host management.
    ///
    /// This is the host's own owner rule. It is not [`device_grant`](Self::device_grant), which
    /// answers the widest live grant the device holds, a share included: a share that carries host
    /// management does not make a device an owner.
    ///
    /// # Errors
    ///
    /// Returns an error when the store cannot be read, and the host's own refusal when the pairing
    /// grant has no standing the host can state because an end that decides it is not on record.
    fn holds_host_management(&self, device_id: DeviceId) -> Result<bool>;

    /// Returns the grant with this identity, when it stands.
    ///
    /// # Errors
    ///
    /// Returns an error when the store cannot be read, and the host's own refusal when the grant
    /// has no standing the host can state because an end that decides it is not on record.
    fn grant(&self, grant_id: GrantId) -> Result<Option<Grant>>;

    /// Returns this device's standing voice grant, when it has one.
    ///
    /// The standing grant is what `voice.grant` wrote: the voice actions this person chose to
    /// permit. A call's own grant is delegated from it, so withdrawing this one ends the calls
    /// running under it.
    ///
    /// # Errors
    ///
    /// Returns an error when the store cannot be read, and the host's own refusal when none stands
    /// and an end that decides it is not on record.
    fn standing_voice_grant(&self, device_id: DeviceId) -> Result<Option<Grant>>;

    /// Writes a grant the coordinator planned.
    ///
    /// `admission` is the window this change arrived under, and it is asked again inside the
    /// store's own transaction: a write waits for a lock and for a file, and the last check before
    /// an authority change has to be inside the thing that performs it.
    ///
    /// # Errors
    ///
    /// Returns an error when the grant cannot be written, or the admission has run out.
    fn issue(
        &self,
        plan: &crate::grant::VoiceGrantPlan,
        admission: &dyn Admission,
    ) -> Result<Grant>;

    /// Writes a grant the coordinator planned in place of the one it replaces, which is withdrawn
    /// with everything delegated from it, as one change: the whole of it happens or none of it
    /// does.
    ///
    /// The host's authority store does this in one transaction, so a failure of the new grant
    /// leaves the old one standing and the calls running under it as they were. `admission` is
    /// asked inside that transaction, as it is for a write or a revocation alone. The answer
    /// carries the [`Fence`] the withdrawal owes, for the caller to wait for once it holds no lock.
    ///
    /// # Errors
    ///
    /// Returns an error when either half cannot be written, or the admission has run out, and then
    /// nothing is changed.
    fn replace(
        &self,
        replaced: GrantId,
        plan: &crate::grant::VoiceGrantPlan,
        now_ms: u64,
        admission: &dyn Admission,
    ) -> Result<Replaced>;

    /// Revokes a grant and everything delegated from it, and reports when.
    ///
    /// `admission` is asked inside the store's own transaction, for the same reason. The answer
    /// carries the [`Fence`] the withdrawal owes, for the caller to wait for before it tells
    /// anybody the grant is gone.
    ///
    /// # Errors
    ///
    /// Returns an error when the revocation cannot be written, or the admission has run out.
    fn revoke(&self, grant_id: GrantId, now_ms: u64, admission: &dyn Admission) -> Result<Revoked>;

    /// The device identity key that signs this device's authority-bearing requests.
    ///
    /// Section 15 ¶8's confirmation is checked against this key and never against a session key.
    ///
    /// # Errors
    ///
    /// Returns an error when the device record cannot be read.
    fn device_identity_key(
        &self,
        device_id: DeviceId,
    ) -> Result<Option<kr_protocol::scalars::AuthorisationKey>>;

    /// Spends one delegation identifier for a device, and says whether this call was the one that
    /// spent it.
    ///
    /// A delegation identifier belongs to one moment of one conversation, so the same identifier
    /// arriving again is that delegation arriving twice: through the call it came in, through any
    /// other, after a call has ended and after the host has restarted. The host keeps what it has
    /// spent for as long as it keeps the record of an action (section 9), which is longer than any
    /// call lives. `true` is a first spend, made under `action_id`; `false` is an identifier that
    /// was spent before.
    ///
    /// # Errors
    ///
    /// Returns an error when the host cannot say, and then nothing is spent.
    fn spend_delegation(
        &self,
        device_id: DeviceId,
        delegation_id: &VoiceDelegationId,
        action_id: ActionId,
        now_ms: u64,
    ) -> Result<bool>;

    /// Takes back the spend [`Self::spend_delegation`] made under `action_id`, because the answer
    /// admitted nothing: a challenge the device has to sign, which the same delegation returns
    /// carrying. A spend made under another action is left as it is.
    ///
    /// # Errors
    ///
    /// Returns an error when the host cannot record that, and the identifier stays spent.
    fn release_delegation(
        &self,
        device_id: DeviceId,
        delegation_id: &VoiceDelegationId,
        action_id: ActionId,
    ) -> Result<()>;
}

/* -------------------------------------------------------------------------- */
/* Admission                                                                   */
/* -------------------------------------------------------------------------- */

/// Whether the admission a change arrived under still stands.
///
/// Section 9 gives every mutation a deadline the host accepted it under, measured on the host's
/// own clock. An effect that happens after it is an effect nobody holds a window for. The
/// coordinator cannot read that clock — it is the host's, and it is not the wall clock a voice
/// deadline is written in — so it asks the host the question instead of converting the answer.
///
/// The answer is the host's own refusal when it is no, with its own code and its own words: a
/// fence the host owes, a registration it has replaced or a deadline that has passed are three
/// different things for a caller to be told, and the coordinator carries the one it was given.
pub trait Admission: Send + Sync + fmt::Debug {
    /// Says whether the change may still reach its effect.
    ///
    /// # Errors
    ///
    /// Returns the host's refusal when the change may not.
    fn still_admitted(&self) -> std::result::Result<(), kr_protocol::error::ProtocolError>;

    /// How long the change has left under the deadline the host accepted it under, when it has
    /// one. An effect that outlives the request is held to what is left.
    fn time_left(&self) -> Option<std::time::Duration> {
        None
    }

    /// The connection the change arrived on, when it arrived on one.
    fn connection(&self) -> Option<kr_protocol::ids::ConnectionId> {
        None
    }

    /// Called once by a voice start, after its own checks and before the managed service is asked.
    /// An error stops the start there: nothing is asked and nothing else of the admission is
    /// called, so the host's own words reach the caller as they are.
    ///
    /// # Errors
    ///
    /// Returns the host's refusal when the service may not be asked.
    fn before_the_broker(
        &self,
        _duration_seconds: u32,
    ) -> std::result::Result<(), kr_protocol::error::ProtocolError> {
        Ok(())
    }

    /// Called once by a voice start that called `before_the_broker` successfully, with what its
    /// request to the service came to. Never called when `before_the_broker` was not.
    fn after_the_broker(&self, _effect: BrokerEffect) {}

    /// The latest instant at which the start's request may still be written, on the continuous
    /// clock the managed service client was given. Read once, immediately before the request is
    /// built. `None` sets no limit, as for a caller with no window of its own.
    fn send_by(&self) -> Option<crate::broker::ContinuousInstant> {
        None
    }

    /// What to run when a replayed call this start could not close or hand over is resolved
    /// later, by another start. `None` leaves nothing to run.
    fn deferred(&self) -> Option<AfterDeferred> {
        None
    }
}

/// What a start's request to the managed service came to, as far as this host can know it.
///
/// The host ends the record it wrote before the request only when the effect says that no call of
/// this attempt can still be running unreconciled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BrokerEffect {
    /// The service was not asked: a check after `before_the_broker` refused the start.
    NotAsked,
    /// The request was not carried out, or the service answered and created nothing: the client
    /// sent nothing, refused before any byte left, or the service refused the start.
    Refused,
    /// The request may have been carried out, and no call is known: the outcome is unknown.
    Unknown,
    /// A call exists and this host holds it: it is bound to a voice session that `voice.stop` ends.
    Bound,
    /// The service answered with a call that a live session on this host already holds.
    Handed,
    /// A call was created and this host closed it, and the service confirmed the close.
    Closed,
    /// A call was created and this host could not confirm that it closed.
    Open,
    /// The service answered with a call that another start may be about to bind, so the call is
    /// resolved later and its closure runs then.
    Deferred,
}

/// What a start leaves to run when its deferred call is resolved, with the effect the call came
/// to: [`BrokerEffect::Handed`], [`BrokerEffect::Closed`] or [`BrokerEffect::Open`].
pub type AfterDeferred = Box<dyn FnOnce(BrokerEffect) + Send>;

/// An admission that never runs out, for a caller with no window of its own.
#[derive(Clone, Copy, Debug)]
pub struct Unbounded;

impl Admission for Unbounded {
    fn still_admitted(&self) -> std::result::Result<(), kr_protocol::error::ProtocolError> {
        Ok(())
    }
}

/* -------------------------------------------------------------------------- */
/* Proposing                                                                   */
/* -------------------------------------------------------------------------- */

/// What the host did about one proposal.
///
/// A receipt, because a receipt is what section 15 ¶10 makes authoritative. Nothing in this crate
/// reports an action as done from anything else.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostReceipt {
    /// The action the host performed.
    pub action_id: ActionId,
    /// Whether the effect happened. False means the host admitted the request and did not perform
    /// it, which is reported as admitted and never as done.
    pub performed: bool,
    /// One line about what happened, for the coordinator to speak.
    pub summary: String,
    /// The agent instance and revision a composition was read against, for the one action that
    /// composes a prompt. The coordinator holds the draft against them and the confirmation that
    /// sends it carries them to the host; every other action leaves it empty.
    pub target: Option<kr_protocol::agent::AgentMutationTarget>,
}

/// Where the coordinator proposes an effect.
///
/// The coordinator proposes and the host validates normally: nothing here bypasses a check because
/// the request arrived by speech.
pub trait ActionSubmitter: Send + Sync + fmt::Debug {
    /// Submits one proposal and returns the host's receipt.
    ///
    /// `admission` is the one the delegation arrived under. An effect that outlives the request
    /// that asked for it asks it again where the effect becomes possible, because everything
    /// between the coordinator's checks and that moment can wait.
    ///
    /// # Errors
    ///
    /// Returns an error when the host refused the proposal or could not be reached.
    fn submit<'a>(
        &'a self,
        proposal: &'a crate::delegate::Proposal,
        admission: &'a Arc<dyn Admission>,
    ) -> VoiceFuture<'a, HostReceipt>;
}

/// The action a proposal carries, as the host reads it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProposalKind(pub VoiceAction);
