//! The coordinator: what a delegation becomes, and what it never becomes.
//!
//! Section 15 ¶7 gives this module its shape. A delegation arrives at the native app on the
//! provider's read-only data channel; the paired device submits it to the host over its own
//! authenticated connection; the actor is that device under its ordinary grant intersected with
//! the voice grant and the session binding; **the coordinator proposes and the worker validates
//! normally**. The delegation event supplies an identifier and a timeline offset, and the paired
//! device hands the host the fragments of what the person said. The host reads them itself, with a
//! grammar of its own ([`crate::interpret`]): the device, the model and the provider name no
//! action, session or destination, so what the coordinator proposes comes from the words as the
//! host reads them and from the host's own state — never from what the model said the person
//! wants.
//!
//! # The order the checks run in
//!
//! 0. The set of fragments is within its bounds (count, size, order, how far back), the call exists
//!    and is this device's, the words are read, and the session they name is found among the
//!    sessions this call reaches by the number a person says. Any of these refuses the delegation
//!    and spends nothing.
//! 1. The voice session exists and belongs to this device.
//! 2. The delegation identifier belongs to this call's own timeline and has not been spent.
//! 3. The session read is one this voice session may reach.
//! 4. The authority: the voice grant and the device's ordinary grant, intersected now. It comes
//!    before the confirmation, so that a person is asked to confirm on the unlocked screen only
//!    what this host would then admit: an action that no effect carries, or that the grants do not
//!    reach, is refused without a challenge.
//! 5. **The confirmation**, for the five classes of section 15 ¶13 that need one.
//! 6. The destination the interpreter read from a clear confirmation, the verified approval details
//!    or the current turn identifier, for the three actions that need one. A prompt is sent only
//!    when the confirmation names the session the draft was composed for: the host resolves the
//!    number that was said to a session, compares it with the draft's session, and takes the draft
//!    in the same step. A composition starts its draft here too, and the host's answer holds it.
//! 7. The proposal goes to the host, which validates it the ordinary way, with the admission the
//!    delegation arrived under.
//!
//! # What cannot happen here
//!
//! There is no path from speech interruption to task cancellation, because interruption is not in
//! this vocabulary at all: playback is the native client's and this crate never sees it. The only
//! way to cancel a coding task is [`VoiceAction::CancelTurn`] with the agent's current turn
//! identifier, which is the typed request section 15 ¶13 names.
//!
//! And nothing reads an admission as execution. A host that accepted a proposal without performing
//! it answers [`VoiceDelegationOutcome::Admitted`], never `Performed`.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use kr_client::services::voice::{
    VoiceMetadata, VoiceProviderService, VoiceProviderTerms, VoiceRateQuote, VoiceStart,
};
use kr_protocol::agent::AgentMutationTarget;
use kr_protocol::grant::Grant;
use kr_protocol::ids::{
    ActionId, AuthorityRevision, DeviceId, EnvironmentId, GrantId, SessionId, VoiceSessionId,
};
use kr_protocol::rights::ActionRight;
use kr_protocol::scalars::{CanonicalSet, Digest256, Nullable, TimestampMs, U64};
use kr_protocol::voice::{
    VOICE_ADMISSION_NOTE, VOICE_APPEND_BYTES, VOICE_CONTEXT_MESSAGE_COUNT, VOICE_CONTEXT_TOKEN_CAP,
    VOICE_DELEGATION_NOTE, VoiceAction, VoiceActionPlan, VoiceConfirmationRequest,
    VoiceContextClass, VoiceDelegateParams, VoiceDelegateResult, VoiceDelegationId,
    VoiceDelegationOutcome, VoiceGrantParams, VoiceGrantResult, VoiceGrantStatement,
    VoiceManagedTerms, VoicePrepareParams, VoicePrepareProvider, VoicePrepareResult, VoiceRate,
    VoiceRefusal, VoiceSessionControl, VoiceSessionDescriptor, VoiceStartOutcome, VoiceStartParams,
    VoiceStartResult, VoiceStopParams, VoiceStopResult,
};
use kr_protocol::voice_host::{HOST_HEARTBEAT_SECONDS, VoiceEndReason, VoiceHostRefusal};

use crate::confirm::{ConfirmationLedger, issue_confirmation, verify_confirmation};
use crate::context::{SecretPatterns, select_context};
use crate::draft::{Confirming, Draft, NotTaken, PromptSubmission, READBACK_BYTES, readback};
use crate::error::{Result, VoiceError};
use crate::grant::{
    GrantBinding, PlannedVoiceGrant, call_expiry, permits, permitted_actions, plan_voice_grant,
};
use crate::interpret::{
    DelegationInterpreter, GrammarInterpreter, Misread, PromptBody, VerifiedApprovalAnswer,
    reads_as_confirmation,
};

/// What a person is told when this host has no voice service to broker a call through.
///
/// One sentence for the start that is refused and the preparation that explains why no start is
/// offered, so the two never describe the same host differently.
/// What a device is told when it would spend the owner's own key and is not one the owner gave
/// host-management authority.
const NOT_A_HOST_MANAGER: &str = "This host's OpenAI key can be used only from a device that has \
     host-management authority on this host.";

const NO_VOICE_SERVICE: &str = "this host has no voice service configured. A provider credential \
                                of your own, or the agent already running in the session, both \
                                still work.";

/// A call planned against the grants a device holds now, and not written.
///
/// A start and the preparation that describes one are planned by the same function, so the scope
/// a person is shown before a call is the scope a start would be given.
struct PlannedCall {
    /// The standing voice grant the call's own grant would be delegated from.
    standing: Grant,
    /// The session-bound grant a start would write.
    planned: PlannedVoiceGrant,
    /// The sessions the call would reach. Never empty.
    session_ids: CanonicalSet<SessionId>,
}

/// The domain a preparation digest covers.
const VOICE_PREPARE_DOMAIN: &str = "kr-voice/prepare/1";

/// The digest of what a planned call would be bound to through `provider`.
///
/// The sessions, the actions and the provider, and nothing that can change without changing what
/// a person would be agreeing to: a standing grant replaced by one of the same scope describes the
/// same call.
fn prepared_digest(call: &PlannedCall, provider: &str) -> Result<Digest256> {
    let scope = (&call.session_ids, &call.planned.plan.actions, provider);
    Ok(Digest256::from_bytes(kr_cbor::sha256(&kr_cbor::encode(
        &kr_cbor::signing_value(
            VOICE_PREPARE_DOMAIN,
            vec![kr_cbor::to_canonical_value(&scope)?],
        ),
    ))))
}

/// What a planned call is for.
#[derive(Clone, Copy)]
enum PlanFor {
    /// A start, whose grant is written with the call's own deadline at this revision.
    Start {
        closes_at_ms: u64,
        authority_revision: AuthorityRevision,
    },
    /// A description of a start. Nothing is written, so the expiry and revision the plan carries
    /// are the standing grant's own and are never read.
    Description,
}
use crate::seams::{
    ActionSubmitter, Admission, AfterDeferred, BrokerEffect, ContextRequest, ContextSource,
    Replaced, Revoked, Unbounded, VoiceAuthority,
};
use crate::session::{NewVoiceSession, VoiceSessionRecord, VoiceSessions};

/// A call this host could not end at the provider that created it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnclosedCall {
    /// The call, as the provider names it.
    pub call_id: String,
    /// The provider that created it, as it describes itself.
    pub provider: String,
    /// Why it could not be ended.
    pub error: String,
}

/// What the coordinator asks the host to do.
///
/// It is a proposal and nothing more. The host resolves it to one of its own methods and runs
/// every check that method carries; a proposal that arrived by speech is checked exactly as one
/// that arrived by typing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Proposal {
    /// The voice session proposing it.
    pub voice_session_id: VoiceSessionId,
    /// The paired device whose authority it runs under.
    pub device_id: DeviceId,
    /// The session-bound voice grant this proposal was admitted under.
    ///
    /// Carried so the host checks the same grant again at the moment of the effect. A proposal
    /// waits for the host between the check and the effect, and authority withdrawn inside that
    /// wait has to stop it.
    pub voice_grant_id: GrantId,
    /// The environment.
    pub environment_id: EnvironmentId,
    /// What to do.
    pub action: VoiceAction,
    /// The action identifier of the request that carried it.
    pub action_id: ActionId,
    /// The session it acts on, when it acts on one.
    pub session_id: Option<SessionId>,
    /// The delegation it was interpreted from.
    pub delegation_id: VoiceDelegationId,
    /// The plan the confirmation was bound to, so the host performs what was confirmed.
    pub plan: VoiceActionPlan,
    /// The approval being answered, when the action answers one.
    pub approval: Option<VerifiedApprovalAnswer>,
    /// The agent turn being cancelled, when the action cancels one.
    pub turn_id: Option<kr_protocol::ids::AgentTurnId>,
    /// The prompt to send, when the action submits one: the text that was read back, bound to the
    /// session and the revision it was composed against.
    pub prompt: Option<PromptSubmission>,
}

/// What the words of a delegation asked for, resolved against the call that heard them.
#[derive(Clone, Debug)]
struct Intent {
    /// What to do.
    action: VoiceAction,
    /// The session it acts on, when it acts on one.
    session_id: Option<SessionId>,
    /// The display number the words named, when they named one.
    number: Option<u64>,
    /// The session a clear spoken confirmation named, for an action that needs one.
    destination: Option<SessionId>,
    /// The approval answer, for an action that answers one.
    approval: Option<VerifiedApprovalAnswer>,
    /// The turn to cancel, for an action that cancels one.
    turn_id: Option<kr_protocol::ids::AgentTurnId>,
    /// The text of the prompt, for an action that composes one.
    body: Option<PromptBody>,
}

/// A composition that has asked the host and waits for its answer, which holds the draft.
#[derive(Clone, PartialEq, Eq)]
struct Composing {
    voice_session_id: VoiceSessionId,
    /// Which composition of its voice session this is. Only the newest holds a draft.
    generation: u64,
    text: PromptBody,
    destination: SessionId,
    /// The destination's display number, as the read-back names it.
    number: u64,
    delegation_id: VoiceDelegationId,
    offset_ms: u64,
    /// What the model is told to read aloud: the frame, the destination and the text.
    readback: String,
}

impl std::fmt::Debug for Composing {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Composing(..)")
    }
}

/// One call a change withdrew, with the provider that created it.
#[derive(Debug)]
struct Ending {
    call_id: String,
    provider: Option<Arc<dyn VoiceProviderService>>,
    /// What the starts that replayed this call run once it is resolved.
    afterwards: Vec<Callback>,
}

/// What a deferred call's start runs when the call is resolved.
struct Callback(AfterDeferred);

impl std::fmt::Debug for Callback {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("<callback>")
    }
}

/// Whether a replayed call is one this host may close, one a session holds, or one that waits.
enum Replayed {
    /// Nothing holds the call and no other device's start could. Carries the calls other starts
    /// deferred for the same call, which this close resolves.
    Closable(Vec<Ending>),
    /// A live voice session on this host holds the call.
    Held,
    /// Another device's start is in flight and may be about to hold the call.
    Waiting,
}

/// A call a provider created, in the shape the coordinator records it.
struct Created {
    call_id: String,
    provider_session_id: String,
    answer_sdp: String,
    model: String,
    control: VoiceSessionControl,
    disclosure: Vec<String>,
    replayed: bool,
    /// Held until the start has written the call's record or refused it, so that a provider that
    /// keeps the start open until then does not let go while the call is half published.
    _published: Option<Published>,
}

/// Tells the provider that a start's caller is done with the call it was given.
struct Published {
    provider: Arc<dyn VoiceProviderService>,
    call_id: String,
}

impl Drop for Published {
    fn drop(&mut self) {
        self.provider.start_published(&self.call_id);
    }
}

/// What running every check produced.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Proposed {
    /// The checks passed, and this is what the host is asked to do, with the composition it starts
    /// when it composes a prompt.
    Ready(Box<Proposal>, Option<Box<Composing>>),
    /// The action needs a confirmation on the device's unlocked screen, and this is the challenge
    /// that ceremony signs. Nothing has been admitted, and the delegation has not been spent.
    NeedsConfirmation(Box<VoiceConfirmationRequest>),
}

/// What running the checks of a delegation spends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Spend {
    /// The delegation's identifier: a first submission of it.
    Identifier,
    /// Nothing: the same action, answered again.
    Nothing,
}

/// Who is told that a call is ending, before its grant is revoked: the call, why, and when.
pub type CallEndObserver = Arc<dyn Fn(VoiceSessionId, VoiceEndReason, u64) + Send + Sync>;

/// What the host needs to control one running call that the host controls itself.
#[derive(Clone, Debug)]
pub struct HostCallTarget {
    /// The provider's side channel for the call.
    pub control: Arc<dyn kr_client::services::host_call::HostCallControl>,
    /// When the call started, in UTC milliseconds.
    pub started_at_ms: u64,
    /// When the call's own deadline falls, in UTC milliseconds.
    pub closes_at_ms: u64,
}

/// Where a call this host could not end is reported.
type UnclosedReport = Arc<dyn Fn(&UnclosedCall) + Send + Sync>;

/// Everything the coordinator holds.
pub struct Coordinator {
    /// Where a call this host could not end is reported.
    unclosed: Mutex<UnclosedReport>,
    /// Who is told that a call is ending.
    ends: Mutex<Option<CallEndObserver>>,
    context: Arc<dyn ContextSource>,
    authority: Arc<dyn VoiceAuthority>,
    submitter: Arc<dyn ActionSubmitter>,
    /// Reads what a person said into what they asked for.
    interpreter: Mutex<Arc<dyn DelegationInterpreter>>,
    /// The provider this coordinator brokers a managed call through, when one is configured.
    ///
    /// Replaceable while the coordinator runs, so that a provider the host's configuration cannot
    /// name, a backend of the person's own or a stand-in, can be attached to the service the
    /// daemon has already registered.
    provider: Mutex<Option<Arc<dyn VoiceProviderService>>>,
    host_device_id: DeviceId,
    environment_id: EnvironmentId,
    broker_origin: String,
    /// What a person is told where this host has no voice service to broker a call through.
    no_service: String,
    patterns: SecretPatterns,
    state: Arc<Mutex<State>>,
}

impl std::fmt::Debug for Coordinator {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Coordinator")
            .field("host_device_id", &self.host_device_id)
            .field("environment_id", &self.environment_id)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Default)]
struct State {
    sessions: VoiceSessions,
    ledger: ConfirmationLedger,
    /// Replayed calls this host could not close while another start was in flight.
    ///
    /// A call nobody holds is a call somebody is paying for, so it is closed rather than left to
    /// its own deadline; a call another start might be about to bind is left alone until that
    /// start has finished with it. Each is kept with the provider that created it, because the
    /// coordinator's own provider can be replaced in between.
    deferred: Vec<Ending>,
    /// The devices with a start in flight.
    ///
    /// A start asks the broker between reading a device's authority and recording what came back,
    /// and that wait is the window two starts can cross in. A device is in this set for the whole
    /// of its own start, so the second one is answered rather than run beside the first. Each is
    /// kept with whether its provider's call is bound to the account.
    starting: BTreeMap<DeviceId, bool>,
    /// How many calls bound to the account this host is ending at the provider: counted under the
    /// lock that removed their records, so a call is never between being recorded and being ended
    /// without being counted. A call on the owner's own key is not counted.
    closing: usize,
}

/// Whether the call a provider carries is bound to the account the host is signed in under. A call
/// whose provider is not known is taken to be.
fn is_account_bound(provider: Option<&Arc<dyn VoiceProviderService>>) -> bool {
    provider.is_none_or(|provider| provider.account_bound())
}

/// A call's close at the broker, held for as long as it runs, and counted from the moment the call's
/// record was removed.
///
/// Owned, so that a close the caller stopped waiting for can go on in a task of its own and still be
/// counted until it ends.
struct Closing {
    state: Arc<Mutex<State>>,
    count: usize,
}

impl Drop for Closing {
    fn drop(&mut self) {
        if let Ok(mut state) = self.state.lock() {
            state.closing = state.closing.saturating_sub(self.count);
        }
    }
}

/// One device's start, held for as long as it runs.
///
/// A guard rather than a pair of calls: every exit from `start` is a return, and a marker that a
/// failure path forgot to clear would stop that device starting a voice session again.
struct StartGate<'a> {
    state: &'a Mutex<State>,
    device_id: DeviceId,
}

impl Drop for StartGate<'_> {
    fn drop(&mut self) {
        if let Ok(mut state) = self.state.lock() {
            state.starting.remove(&self.device_id);
        }
    }
}

/// How long a stop waits for the voice service to confirm that it closed the call.
///
/// A phone gives a stop twenty seconds, and the service's own client waits as long for a close, so
/// a slow service would make a revocation that was made read as one that was not told. The wait is
/// bounded below that, with room left for the fence the withdrawal owes.
const BROKER_CLOSE_WAIT: std::time::Duration = std::time::Duration::from_secs(8);

/// Closes `call_id` at `provider` on a task of its own and waits for it up to
/// [`BROKER_CLOSE_WAIT`]. Says whether the service confirmed the close in that time. The task keeps
/// `closing`, so a close that outlasts the wait still counts as open until it ends.
async fn close_within_bound(
    provider: Arc<dyn VoiceProviderService>,
    call_id: String,
    closing: Closing,
) -> bool {
    let closed = tokio::spawn(async move {
        let _closing = closing;
        provider.close(&call_id).await.is_ok()
    });
    matches!(
        tokio::time::timeout(BROKER_CLOSE_WAIT, closed).await,
        Ok(Ok(true))
    )
}

impl Coordinator {
    /// Builds a coordinator over the host's three seams and its provider.
    ///
    /// `provider` is `None` on a host with no managed voice service configured, which is a
    /// complete host: every other voice method still works against a call the person's own
    /// provider is carrying, and starting a managed one says so rather than failing obscurely.
    #[must_use]
    pub fn new(
        context: Arc<dyn ContextSource>,
        authority: Arc<dyn VoiceAuthority>,
        submitter: Arc<dyn ActionSubmitter>,
        provider: Option<Arc<dyn VoiceProviderService>>,
        host_device_id: DeviceId,
        environment_id: EnvironmentId,
        broker_origin: impl Into<String>,
    ) -> Self {
        Self {
            unclosed: Mutex::new(Arc::new(|call| {
                eprintln!(
                    "kr-voice: the call {} could not be ended at {}, so it may still be \
                     metered until its own deadline: {}",
                    call.call_id, call.provider, call.error
                );
            })),
            ends: Mutex::new(None),
            context,
            authority,
            submitter,
            interpreter: Mutex::new(Arc::new(GrammarInterpreter)),
            provider: Mutex::new(provider),
            host_device_id,
            environment_id,
            broker_origin: broker_origin.into(),
            no_service: NO_VOICE_SERVICE.to_owned(),
            patterns: SecretPatterns::default(),
            state: Arc::new(Mutex::new(State::default())),
        }
    }

    /// Has this coordinator say `sentence` where it has no voice service, in place of the sentence
    /// of a host that selected none: a host whose configuration names a broker that it cannot
    /// reach says why. The sentence begins in lower case, as the default does.
    #[must_use]
    pub fn with_closed_because(mut self, sentence: String) -> Self {
        self.no_service = sentence;
        self
    }

    /// Replaces the interpreter that reads what a person said.
    ///
    /// The host never calls this: a coordinator reads with the product grammar from the moment it
    /// is built. A test of the daemon, or of this coordinator's own rules, uses it to script a
    /// request the grammar does not hold, because the rules for the actions beyond what the
    /// grammar reads have to be proved before speech can reach them.
    ///
    /// # Panics
    ///
    /// Panics when a thread holding the coordinator's interpreter panicked.
    #[cfg(feature = "testing")]
    pub fn attach_interpreter(&self, interpreter: Arc<dyn DelegationInterpreter>) {
        *self
            .interpreter
            .lock()
            .expect("the coordinator's interpreter") = interpreter;
    }

    /// Replaces the provider this coordinator brokers through.
    ///
    /// The seam is filled by the managed broker, by a backend of the person's own, or by nothing
    /// at all. Nothing else in this crate changes with it.
    #[must_use]
    pub fn with_provider(mut self, provider: Option<Arc<dyn VoiceProviderService>>) -> Self {
        *self.provider.get_mut().expect("the coordinator's provider") = provider;
        self
    }

    /// Says where a call this host could not end is reported, in place of this process's standard
    /// error.
    ///
    /// A call is ended through the provider that created it, and one that cannot be reached leaves
    /// the call to its own deadline. Nothing here retries it and no answer to a caller fails
    /// because of it: the failure is told to this, so that somebody can see which call is still
    /// running.
    ///
    /// # Panics
    ///
    /// Panics when a thread holding the coordinator's reporter panicked.
    pub fn report_unclosed_calls_to(&self, report: UnclosedReport) {
        *self.unclosed.lock().expect("the coordinator's reporter") = report;
    }

    /// Replaces the provider on a coordinator that is already running.
    ///
    /// The host registers its voice service while it starts, and a provider the configuration
    /// does not name is attached afterwards. A call already running keeps
    /// the provider it started on until it is stopped, because stopping it is what tells the
    /// provider the call has ended.
    ///
    /// # Panics
    ///
    /// Panics when a thread holding the coordinator's provider panicked.
    pub fn attach_provider(&self, provider: Option<Arc<dyn VoiceProviderService>>) {
        *self.provider.lock().expect("the coordinator's provider") = provider;
    }

    /// The provider this coordinator brokers through, as it stands now.
    ///
    /// # Panics
    ///
    /// Panics when a thread holding the coordinator's provider panicked.
    fn provider(&self) -> Option<Arc<dyn VoiceProviderService>> {
        self.provider
            .lock()
            .expect("the coordinator's provider")
            .clone()
    }

    /// Replaces the secret patterns this host strips as a secondary measure.
    #[must_use]
    pub fn with_secret_patterns(mut self, patterns: SecretPatterns) -> Self {
        self.patterns = patterns;
        self
    }

    /// Registers who is told that a call is ending, replacing an earlier observer.
    ///
    /// # Panics
    ///
    /// Panics when a thread holding the coordinator's observer panicked.
    pub fn on_call_end(&self, observer: CallEndObserver) {
        *self.ends.lock().expect("the coordinator's end observer") = Some(observer);
    }

    /// Tells the observer that a call is ending. Called before the call's grant is revoked, so a
    /// device that asks after the revocation is told why the call ended and not that it never was.
    fn call_ended(&self, voice_session_id: VoiceSessionId, reason: VoiceEndReason, now_ms: u64) {
        let observer = self
            .ends
            .lock()
            .expect("the coordinator's end observer")
            .clone();
        if let Some(observer) = observer {
            observer(voice_session_id, reason, now_ms);
        }
    }

    /// The side channel of one call this host controls itself, for the device that started it.
    ///
    /// # Errors
    ///
    /// [`VoiceHostRefusal::UnknownCall`] when no such call is live or its provider has no side
    /// channel for it, and [`VoiceHostRefusal::NotThisDevice`] when it is another device's.
    ///
    /// # Panics
    ///
    /// Panics when a thread holding the coordinator's lock panicked.
    pub fn host_call_target(
        &self,
        device_id: DeviceId,
        voice_session_id: VoiceSessionId,
    ) -> std::result::Result<HostCallTarget, VoiceHostRefusal> {
        let state = self.state.lock().expect("the coordinator's state");
        let record = state
            .sessions
            .iter()
            .find(|record| record.voice_session_id == voice_session_id)
            .ok_or(VoiceHostRefusal::UnknownCall)?;
        if record.device_id != device_id {
            return Err(VoiceHostRefusal::NotThisDevice);
        }
        let control = record
            .provider
            .as_ref()
            .zip(record.call_id.as_deref())
            .and_then(|(provider, call_id)| provider.host_control(call_id))
            .ok_or(VoiceHostRefusal::UnknownCall)?;
        Ok(HostCallTarget {
            control,
            started_at_ms: record.started_at_ms,
            closes_at_ms: record.closes_at_ms,
        })
    }

    /// The live voice sessions whose call spends the owner's own key, which a removal of that key
    /// ends. A session counts from the moment its record is written, before any host call is
    /// registered for it.
    ///
    /// # Panics
    ///
    /// Panics when a thread holding the coordinator's lock panicked.
    #[must_use]
    pub fn own_key_session_ids(&self) -> Vec<VoiceSessionId> {
        self.state
            .lock()
            .expect("the coordinator's state")
            .sessions
            .iter()
            .filter(|record| {
                record
                    .provider
                    .as_ref()
                    .is_some_and(|provider| provider.spends_the_owners_key())
            })
            .map(|record| record.voice_session_id)
            .collect()
    }

    /// How many voice sessions are live.
    ///
    /// # Panics
    ///
    /// Panics when a thread holding the coordinator's lock panicked, which would mean the
    /// coordinator's own state is no longer known.
    #[must_use]
    pub fn live_sessions(&self) -> usize {
        self.state
            .lock()
            .expect("the coordinator's state")
            .sessions
            .len()
    }

    /// Whether any call bound to the account can still need the account it was made under: one that is live, one whose
    /// start is waiting on the broker, one that is being ended at the broker, and a replayed one
    /// this host has yet to close.
    ///
    /// A live call counts until its record has been ended, past its own deadline too: only
    /// [`Self::end_calls_that_are_over`] takes a record out, and it ends the close under the account
    /// the call was made under before anything changes that account. A check that stopped counting
    /// a call at its deadline could let the account change while the record was still there to be
    /// closed.
    ///
    /// # Panics
    ///
    /// Panics when a thread holding the coordinator's lock panicked, which would mean the
    /// coordinator's own state is no longer known.
    #[must_use]
    pub fn account_calls_open(&self) -> bool {
        let state = self.state.lock().expect("the coordinator's state");
        state
            .sessions
            .iter()
            .any(|record| is_account_bound(record.provider.as_ref()))
            || state.starting.values().any(|bound| *bound)
            || state.closing > 0
            || state
                .deferred
                .iter()
                .any(|ending| is_account_bound(ending.provider.as_ref()))
    }

    /// Ends the live calls that are over without their device, and returns how many it ended.
    ///
    /// A call is over when its own deadline has passed, and when the managed service says it no
    /// longer holds the call open. A device that went silent never stops its call, and a host that
    /// waited for it would hold the call, and the account it was made under, for good. Each call
    /// is ended as a stop would end it: the call's grant is revoked first, then the record leaves, and
    /// the service is told so it can finalise the call. A grant that stands and cannot be revoked
    /// leaves the voice session known, and the next look ends it.
    ///
    /// A service that cannot be asked leaves the call as it is: the deadline then ends it. A call
    /// the device stops while this asks is the device's to end, and is not counted.
    ///
    /// # Panics
    ///
    /// Panics when a thread holding the coordinator's lock panicked.
    pub async fn end_calls_that_are_over(&self, now_ms: u64) -> usize {
        self.end_over(now_ms, false).await
    }

    /// The account's own sweep: [`Self::end_calls_that_are_over`] for the calls bound to the
    /// account alone. A call on the owner's own key is not bound to it, so a change of account
    /// neither ends it nor waits for it; the general sweep, which the voice tick runs, ends it at
    /// its own deadline.
    ///
    /// # Panics
    ///
    /// Panics when a thread holding the coordinator's lock panicked.
    pub async fn end_account_calls_that_are_over(&self, now_ms: u64) -> usize {
        self.end_over(now_ms, true).await
    }

    async fn end_over(&self, now_ms: u64, account_only: bool) -> usize {
        let live: Vec<VoiceSessionRecord> = {
            let state = self.state.lock().expect("the coordinator's state");
            state
                .sessions
                .iter()
                .filter(|record| !account_only || is_account_bound(record.provider.as_ref()))
                .cloned()
                .collect()
        };
        let mut over = Vec::new();
        for record in live {
            let reason = if record.closes_at_ms <= now_ms {
                Some(VoiceEndReason::Deadline)
            } else {
                match (record.provider.as_ref(), record.call_id.as_deref()) {
                    // Asked outside the lock, and only about a call a managed service holds.
                    (Some(provider), Some(call_id))
                        if matches!(provider.call_is_open(call_id).await, Ok(false)) =>
                    {
                        Some(VoiceEndReason::ProviderClosed)
                    }
                    _ => None,
                }
            };
            if let Some(reason) = reason {
                over.push((
                    record.voice_session_id,
                    record.device_id,
                    record.grant_id,
                    reason,
                ));
            }
        }
        let mut ended = 0;
        for (voice_session_id, device_id, grant_id, reason) in over {
            if self
                .end_held(voice_session_id, device_id, grant_id, reason, now_ms)
                .await
            {
                ended += 1;
            }
        }
        ended
    }

    /// Ends one voice session for a reason of the host's own: the grant is revoked first, then the
    /// record leaves, then the service is told so it can finalise the call. Says whether the session
    /// was ended here.
    ///
    /// The order is a stop's. A grant that has ended needs no revocation. One that stands, or that
    /// cannot be read (which is not the same as one that has ended), is revoked, and a revocation
    /// that fails leaves the voice session known with its live grant, so that a stop or the next
    /// look can end it, and a read under the grant is still answered. A session that left the
    /// registry meanwhile is its device's to end.
    async fn end_held(
        &self,
        voice_session_id: VoiceSessionId,
        device_id: DeviceId,
        grant_id: kr_protocol::ids::GrantId,
        reason: VoiceEndReason,
        now_ms: u64,
    ) -> bool {
        self.call_ended(voice_session_id, reason, now_ms);
        if !matches!(self.authority.grant(grant_id), Ok(None))
            && self
                .authority
                .revoke(grant_id, now_ms, &crate::seams::Unbounded)
                .is_err()
        {
            return false;
        }
        let Ok((record, _closing)) = self.take_session(voice_session_id, device_id) else {
            return false;
        };
        if let (Some(provider), Some(call_id)) = (record.provider.as_ref(), record.call_id.as_ref())
        {
            self.close_unbound(provider, call_id).await;
        }
        true
    }

    /// Ends one live call for a reason of the host's own that no sweep decides, as a stop would end
    /// it: the call's grant is revoked first, then the record leaves, then the provider is told to
    /// close the call. Says whether the call was ended here.
    ///
    /// Used when the host itself finds the call over, as when the device that holds it has not been
    /// heard from for too long ([`VoiceEndReason::Silence`]).
    ///
    /// # Panics
    ///
    /// Panics when a thread holding the coordinator's lock panicked.
    pub async fn end_call(
        &self,
        voice_session_id: VoiceSessionId,
        reason: VoiceEndReason,
        now_ms: u64,
    ) -> bool {
        let held = {
            let state = self.state.lock().expect("the coordinator's state");
            state
                .sessions
                .iter()
                .find(|record| record.voice_session_id == voice_session_id)
                .map(|record| (record.device_id, record.grant_id))
        };
        match held {
            Some((device_id, grant_id)) => {
                self.end_held(voice_session_id, device_id, grant_id, reason, now_ms)
                    .await
            }
            None => false,
        }
    }

    /// Ends the voice sessions of a device the host has revoked, and returns how many it ended.
    ///
    /// The device's revocation withdraws every grant it held, the voice grants among them. What it
    /// leaves is the calls: a voice session stays in the registry, and the call stays open at the
    /// service, until its own deadline. A device the host no longer pairs holds no call, so each
    /// of its voice sessions is ended as a stop would end it: its grant is revoked first when it
    /// is still live (a grant that cannot be revoked leaves its voice session known and its call
    /// open at the service, to be ended by the sweep of calls that are over at the call's
    /// deadline: a device the host revoked sends no stop), then the record leaves and the service
    /// is told so it can finalise the call.
    ///
    /// # Panics
    ///
    /// Panics when a thread holding the coordinator's lock panicked.
    pub async fn end_calls_of_revoked_device(&self, device_id: DeviceId, now_ms: u64) -> usize {
        let held: Vec<(VoiceSessionId, kr_protocol::ids::GrantId)> = {
            let state = self.state.lock().expect("the coordinator's state");
            state
                .sessions
                .iter()
                .filter(|record| record.device_id == device_id)
                .map(|record| (record.voice_session_id, record.grant_id))
                .collect()
        };
        let mut ended = 0;
        for (voice_session_id, grant_id) in held {
            if self
                .end_held(
                    voice_session_id,
                    device_id,
                    grant_id,
                    VoiceEndReason::Revocation,
                    now_ms,
                )
                .await
            {
                ended += 1;
            }
        }
        ended
    }

    /* ---------------------------------------------------------------- */
    /* voice.grant                                                       */
    /* ---------------------------------------------------------------- */

    /// Creates or replaces a device's standing voice grant.
    ///
    /// Section 15 ¶13: a person may broaden their own voice grant, and the change states which
    /// actions it permits. The statement comes back with the result rather than from a surface
    /// that might describe a different set from the one that was written.
    ///
    /// # Errors
    ///
    /// Returns an error when the device holds no ordinary grant, or the store refuses the write.
    ///
    /// # Panics
    ///
    /// Panics when a thread holding the coordinator's lock panicked.
    pub async fn grant(
        &self,
        params: &VoiceGrantParams,
        authority_revision: kr_protocol::ids::AuthorityRevision,
        now_ms: u64,
        admission: &dyn Admission,
    ) -> Result<VoiceGrantResult> {
        let device_grant = self
            .authority
            .device_grant(params.device_id, None)?
            .ok_or_else(|| {
                VoiceError::refused(
                    VoiceRefusal::OutsideDeviceGrant,
                    "this device holds no grant on this host, so it can hold no voice grant",
                )
            })?;
        let planned = plan_voice_grant(
            &device_grant,
            params.actions.0.as_ref(),
            &GrantBinding {
                parent_grant_id: None,
                issuer_device_id: self.host_device_id,
                environment_id: self.environment_id,
                session_ids: params.session_ids.clone(),
                expiry: device_grant.expiry,
                authority_revision,
            },
        )?;
        // Reading the grant this replaces, withdrawing it and writing the new one happen together
        // or not at all. Every one of the three is a synchronous call on the host's store, so
        // holding this coordinator's own lock across them is what makes the replacement atomic:
        // two changes arriving at once cannot each read the same standing grant, withdraw it and
        // leave two replacements standing. The broker is told afterwards, outside the lock.
        let (written, ending, ended_sessions, bound) = {
            let mut state = self.state.lock().expect("the coordinator's state");
            // Inside the lock, and immediately before the write. Waiting for this lock is the last
            // thing this change does, and an authority change whose admitted lifetime ran out
            // while it waited is one nobody is still holding a window for.
            Self::still_admitted(admission)?;
            let replaced = self.authority.standing_voice_grant(params.device_id)?;
            // Again, after the lookup: reading the store is itself a wait, on its own lock and on
            // the file underneath it, and the check that decides whether this change may happen
            // has to be the last thing before it does.
            Self::still_admitted(admission)?;
            let mut ending: Vec<Ending> = Vec::new();
            let mut ended_sessions: std::collections::BTreeSet<SessionId> =
                std::collections::BTreeSet::new();
            // The replacement is one change in the authority store: the one it replaces goes and
            // the new one is written together, or neither happens. A second standing grant beside
            // the first would leave the old scope authorising calls nobody can see in the new
            // statement, and the store's cascade is what ends the calls running under it. Written
            // in two parts, a failure of the second would leave the person with no grant at all
            // and their calls with no authority to stop.
            let written = match replaced.as_ref() {
                Some(replaced) => {
                    self.authority
                        .replace(replaced.grant_id, &planned.plan, now_ms, admission)
                }
                None => self
                    .authority
                    .issue(&planned.plan, admission)
                    .map(|grant| Replaced { grant, fence: None }),
            };
            // The calls under the grant that was replaced are stopped only once it was: a
            // replacement that failed left them their authority and their grant.
            if written.is_ok()
                && let Some(replaced) = replaced.as_ref()
            {
                for ended in state.sessions.stop_under(replaced.grant_id) {
                    self.call_ended(ended.voice_session_id, VoiceEndReason::Revocation, now_ms);
                    state.ledger.forget_session(ended.voice_session_id);
                    ended_sessions.extend(ended.session_ids.iter().copied());
                    if let Some(call_id) = ended.call_id {
                        ending.push(Ending {
                            call_id,
                            provider: ended.provider,
                            afterwards: Vec::new(),
                        });
                    }
                }
            }
            let bound = ending
                .iter()
                .filter(|ending| is_account_bound(ending.provider.as_ref()))
                .count();
            state.closing += bound;
            (written, ending, ended_sessions, bound)
        };
        let _closing = Closing {
            state: Arc::clone(&self.state),
            count: bound,
        };
        // Outside the lock, and after the authority is already gone: a call whose grant this
        // change withdrew is finalised rather than left metering until its own deadline. Each is
        // closed through the provider that created it.
        for ending in ending {
            if let Some(provider) = ending.provider.as_ref() {
                self.close_unbound(provider, &ending.call_id).await;
            }
        }
        let written = written?;
        // The old grant is gone when the workers hold the revision that refuses what was sent under
        // it, and the person is told whether they do: the barrier as the wait left it, cut to the
        // sessions of the calls the replacement ended.
        let barrier = match written.fence {
            Some(fence) => Some(fence.await?.within(&ended_sessions)),
            None => None,
        };
        let written = written.grant;

        let result = VoiceGrantResult {
            grant_id: written.grant_id,
            device_id: params.device_id,
            statement: VoiceGrantStatement::of(&planned.plan.actions),
            not_held_by_device: planned.not_held_by_device,
            barrier: Nullable::null(),
        };
        Ok(match barrier {
            Some(barrier) => result.with_barrier(barrier),
            None => result,
        })
    }

    /* ---------------------------------------------------------------- */
    /* voice.prepare                                                     */
    /* ---------------------------------------------------------------- */

    /// Answers what a voice session started now would be, before one exists.
    ///
    /// The checks a start makes and none of its effects: the device's grant and its standing
    /// voice grant are read and planned exactly as a start plans them, and nothing is written,
    /// reserved or created. The managed service is asked for its terms, which is a read that
    /// creates nothing on its side either, and they are carried in its own words.
    ///
    /// A service that cannot be read is an answer rather than a failure: the scope is this host's
    /// and is still worth showing, and the person is told why no managed call can start.
    ///
    /// # Errors
    ///
    /// Returns the refusal a start would give when the device holds no grant or no voice grant,
    /// or when the scope asked for is not one a call could be bound to.
    pub async fn prepare(
        &self,
        device_id: DeviceId,
        params: &VoicePrepareParams,
    ) -> Result<VoicePrepareResult> {
        let call = self.plan_call(device_id, &params.session_ids, PlanFor::Description)?;
        let provider = self.provider();
        // Bound to the provider a start would reach now. A provider attached or replaced before
        // the start is a different call from the one described, and the start says so.
        let prepared = prepared_digest(
            &call,
            &provider
                .as_ref()
                .map(|provider| provider.provider())
                .unwrap_or_default(),
        )?;
        let PlannedCall {
            planned,
            session_ids,
            ..
        } = call;
        // What a person selected. A class that needs no right of its own is carried as selected;
        // the history bound each item is held to applies when the call gathers it.
        let selected = params.selected.clone();

        let provider = match provider {
            None => VoicePrepareProvider::Unavailable {
                message: capitalised(&self.no_service),
            },
            Some(provider) => match provider.terms().await {
                Ok(VoiceProviderTerms::Managed(terms)) => match managed_terms(terms) {
                    Some(terms) => VoicePrepareProvider::Managed {
                        broker_origin: self.broker_origin.clone(),
                        terms: Box::new(terms),
                    },
                    None => VoicePrepareProvider::Unavailable {
                        message: "The managed service quoted a rate this host cannot show, so a \
                                  managed call cannot start from here."
                            .to_owned(),
                    },
                },
                Ok(VoiceProviderTerms::OwnKey(terms)) => {
                    // A phone never offers a call it would be refused, so the gate that decides
                    // whose key pays is asked here as well as at the start.
                    if self.holds_host_management(device_id)? {
                        VoicePrepareProvider::OwnKey {
                            model: terms.model,
                            disclosure: terms.disclosure,
                            held: terms.held,
                        }
                    } else {
                        VoicePrepareProvider::Unavailable {
                            message: NOT_A_HOST_MANAGER.to_owned(),
                        }
                    }
                }
                Ok(VoiceProviderTerms::Unquoted) => VoicePrepareProvider::Unavailable {
                    message: "This host's voice provider is not the managed service and quotes \
                              no managed terms."
                        .to_owned(),
                },
                Err(error) => VoicePrepareProvider::Unavailable {
                    message: format!(
                        "This host could not read the managed service's terms, so a managed call \
                         cannot start from here: {error}"
                    ),
                },
            },
        };

        Ok(VoicePrepareResult {
            session_ids,
            statement: VoiceGrantStatement::of(&planned.plan.actions),
            excluded: VoiceContextClass::ALL.iter().copied().collect(),
            selected,
            token_cap: VOICE_CONTEXT_TOKEN_CAP,
            message_count: VOICE_CONTEXT_MESSAGE_COUNT,
            prepared,
            provider,
        })
    }

    /// Plans a call for one device against the grants it holds now, and writes nothing.
    ///
    /// # Errors
    ///
    /// Returns a refusal when the device holds no grant or no voice grant, when the plan would
    /// reach sessions its grant does not cover, or when it would reach none.
    fn plan_call(
        &self,
        device_id: DeviceId,
        requested: &CanonicalSet<SessionId>,
        purpose: PlanFor,
    ) -> Result<PlannedCall> {
        let device_grant = self
            .authority
            .device_grant(device_id, None)?
            .ok_or_else(|| {
                VoiceError::refused(
                    VoiceRefusal::OutsideDeviceGrant,
                    "this device holds no grant on this host",
                )
            })?;
        let standing = self
            .authority
            .standing_voice_grant(device_id)?
            .ok_or_else(|| {
                VoiceError::refused(
                    VoiceRefusal::OutsideVoiceGrant,
                    "this device has no voice grant. Create one before starting a voice session.",
                )
            })?;

        // The sessions this call would reach, resolved once and here, before anything is described
        // or asked of a provider. Every one of them is held to both grants. Resolving an empty
        // request later, inside the grant planner, would take the device's ordinary grant for it,
        // and a call could then be described, and even created, for sessions the voice grant does
        // not cover.
        let session_ids = resolve_sessions(requested, &standing, &device_grant)?;

        let (expiry, authority_revision) = match purpose {
            // The call's grant expires on this host's own clock. A host that took its expiry from
            // a timestamp the service wrote would be letting the service decide how long its
            // authority lasts.
            PlanFor::Start {
                closes_at_ms,
                authority_revision,
            } => (call_expiry(closes_at_ms), authority_revision),
            PlanFor::Description => (standing.expiry, standing.authority_revision),
        };
        // The call's grant is delegated from the standing voice grant, so it reads no earlier than
        // the later of the two histories: the same bound a context read applies
        // ([`narrower_history`]), and one the standing grant can always narrow, which the device's
        // own history alone may not be when the voice grant began after the device's.
        let planned = plan_voice_grant(
            &narrower_history(&device_grant, &standing),
            Some(&permitted_actions(&standing)),
            &GrantBinding {
                parent_grant_id: Some(standing.grant_id),
                issuer_device_id: self.host_device_id,
                environment_id: self.environment_id,
                // Never empty: the planner reads an empty set as "whatever the device's grant
                // covers", which is exactly what a call must not be given.
                session_ids: session_ids.clone(),
                expiry,
                authority_revision,
            },
        )?;
        Ok(PlannedCall {
            standing,
            planned,
            session_ids,
        })
    }

    /* ---------------------------------------------------------------- */
    /* voice.start                                                       */
    /* ---------------------------------------------------------------- */

    /// Starts a voice session for one paired device.
    ///
    /// The broker is asked first and the grant is written afterwards, so a creation that did not
    /// produce a call leaves no authority behind. The three outcomes are section 15 ¶4's, and
    /// `creation_unknown` is a state rather than an error: nothing here retries it.
    ///
    /// # Errors
    ///
    /// Returns an error when the device holds no voice grant, when the offer is not one the broker
    /// will carry, or when the store refuses the write.
    ///
    /// # Panics
    ///
    /// Panics when a thread holding the coordinator's lock panicked.
    pub async fn start(
        &self,
        device_id: DeviceId,
        action_id: ActionId,
        params: &VoiceStartParams,
        authority_revision: kr_protocol::ids::AuthorityRevision,
        now_ms: u64,
        admission: &dyn Admission,
    ) -> Result<VoiceStartResult> {
        let answer = self
            .start_call(
                device_id,
                action_id,
                params,
                authority_revision,
                now_ms,
                admission,
            )
            .await;
        // Whatever this start came to, and after its own gate is released: a replayed call this
        // host left open because a start might bind it is closed once no start is left that
        // could. A start that was refused defers nothing of its own and still drains what another
        // one left behind.
        self.close_deferred().await;
        answer
    }

    async fn start_call(
        &self,
        device_id: DeviceId,
        action_id: ActionId,
        params: &VoiceStartParams,
        authority_revision: kr_protocol::ids::AuthorityRevision,
        now_ms: u64,
        admission: &dyn Admission,
    ) -> Result<VoiceStartResult> {
        let Some(provider) = self.provider() else {
            return Err(VoiceError::NotConfigured(self.no_service.clone()));
        };
        // One start at a time for one device. The broker call sits between reading this device's
        // authority and recording the call that came back, and two starts crossing in that window
        // can each decide about a call the other is about to bind. The second is told that one is
        // already running, which is what it would be told a moment later anyway.
        let Some(_gate) = self.begin_start(device_id, provider.account_bound()) else {
            return Ok(VoiceStartResult {
                outcome: VoiceStartOutcome::Unavailable {
                    reason: "session_in_progress".to_owned(),
                    message: "a voice session is already starting for this device".to_owned(),
                    alternatives: vec![
                        "Wait for the call that is starting, and use it.".to_owned(),
                    ],
                },
            });
        };
        let closes_at_ms = now_ms.saturating_add(u64::from(params.duration_seconds) * 1_000);
        let call = self.plan_call(
            device_id,
            &params.session_ids,
            PlanFor::Start {
                closes_at_ms,
                authority_revision,
            },
        )?;
        // The call is bound to what the person was shown or it is not made. Checked before the
        // provider is asked, so a changed scope costs nothing and creates nothing.
        if prepared_digest(&call, &provider.provider())? != params.prepared {
            return Ok(VoiceStartResult {
                outcome: VoiceStartOutcome::PreparationChanged {
                    message: "What this call would reach, what it could do or the service that \
                              would carry it changed after it was shown, so nothing was started. \
                              Read it again before starting."
                        .to_owned(),
                },
            });
        }
        // Whose key pays is decided before anything is written or asked of the provider, the hold's
        // row included.
        if provider.spends_the_owners_key() && !self.holds_host_management(device_id)? {
            return Ok(VoiceStartResult {
                outcome: VoiceStartOutcome::Unavailable {
                    reason: "host_management_required".to_owned(),
                    message: NOT_A_HOST_MANAGER.to_owned(),
                    alternatives: vec![
                        "The agent already running in the session, reached by typing.".to_owned(),
                    ],
                },
            });
        }
        // Asked before the host writes anything for this start, and again after: the first check
        // keeps a start whose window is already over from leaving a record, and the second one,
        // which stands immediately before the broker is asked, covers what the record's write
        // waited for.
        Self::still_admitted(admission)?;
        admission
            .before_the_broker(params.duration_seconds)
            .map_err(VoiceError::Host)?;
        let (answer, effect) = self
            .ask_the_broker(
                call,
                &provider,
                device_id,
                action_id,
                params,
                closes_at_ms,
                now_ms,
                admission,
            )
            .await;
        admission.after_the_broker(effect);
        answer
    }

    /// Asks the broker for the call, writes its grant, and says what came of it.
    ///
    /// Every exit names its effect, so the host that wrote a record before this point learns, for
    /// each way a start can end, whether a call of this attempt can still be running.
    #[allow(clippy::too_many_arguments)]
    async fn ask_the_broker(
        &self,
        call: PlannedCall,
        provider: &Arc<dyn VoiceProviderService>,
        device_id: DeviceId,
        action_id: ActionId,
        params: &VoiceStartParams,
        closes_at_ms: u64,
        now_ms: u64,
        admission: &dyn Admission,
    ) -> (Result<VoiceStartResult>, BrokerEffect) {
        let PlannedCall {
            standing,
            planned,
            session_ids,
            ..
        } = call;

        // The limit is the instant by which the request has to be written. It is read immediately
        // before the request is built and carried to the write as an instant, so what `begin`
        // waits for does not move it.
        let request = kr_client::services::voice::VoiceSessionRequest {
            offer_sdp: params.offer_sdp.clone(),
            host_id: self.environment_id.to_string(),
            duration_seconds: params.duration_seconds,
            reasoning_budget_minor: params.reasoning_budget_minor.0.map(U64::get),
            device_id: Some(device_id.to_string()),
            action_id,
            // The version the person was shown, passed on unchanged. The service is what knows
            // the rate it would charge now, so the comparison is its to make; this host only
            // makes sure the version that reaches it is the one the device named.
            expected_rate_version: params.expected_rate_version.0.clone(),
            // The product's device path names the version only; the figures behind it reach the
            // service once `voice.start` carries them.
            accepted_rate: None,
            send_by: admission.send_by(),
        };
        // What a provider writes before it asks for a call is written first, so that the check
        // below sits after that record, after the reads above, and immediately before the request:
        // creating the call is the first thing a start does that costs anything, a call created for
        // a start the host then refuses is a metered call nobody can use, and closing it afterwards
        // is only attempted. The same check runs again once the provider has answered, before the
        // call's grant is written.
        let attempt = match provider.begin(&request).await {
            Ok(attempt) => attempt,
            // Nothing was sent, so no call of this attempt can be running.
            Err(error) => return (Err(error.into()), BrokerEffect::NotAsked),
        };
        if let Err(refusal) = Self::still_admitted(admission) {
            // Nothing was sent, so the record `begin` wrote is the only thing to undo. Failing to
            // undo it changes nothing the caller can do, so its own error is not the answer.
            let _ = provider.abandon(attempt).await;
            return (Err(refusal), BrokerEffect::NotAsked);
        }
        let outcome = match provider.dispatch(attempt, &request).await {
            Ok(outcome) => outcome,
            Err(error) => {
                // Whether the request may have been carried out is the code's category: an error
                // of the category that says dispatch may have occurred leaves the outcome unknown,
                // and every other code is the client's own refusal or a failure before any byte
                // was written. A refusal code alone cannot say whether a call was closed, so this
                // is the only place a code is read for an effect.
                let effect = if error.code().retry_category()
                    == kr_protocol::error::RetryCategory::OutcomeUnknown
                {
                    BrokerEffect::Unknown
                } else {
                    BrokerEffect::Refused
                };
                return (Err(error.into()), effect);
            }
        };

        let session = match outcome {
            VoiceStart::CreationUnknown {
                attempt_id,
                message,
            } => {
                return (
                    Ok(VoiceStartResult {
                        outcome: VoiceStartOutcome::CreationUnknown {
                            attempt_id: attempt_id.unwrap_or_default(),
                            message,
                        },
                    }),
                    BrokerEffect::Unknown,
                );
            }
            VoiceStart::RateChanged { rate, message, .. } => {
                // Nothing was created, so there is nothing to close and no grant to write. The
                // person is shown the rate as it is now and decides again.
                return (
                    Ok(VoiceStartResult {
                        outcome: match protocol_rate(&rate) {
                            Some(rate) => VoiceStartOutcome::RateChanged { rate, message },
                            None => VoiceStartOutcome::Unavailable {
                                reason: "rate_changed".to_owned(),
                                message,
                                alternatives: vec![
                                    "Read the terms again before starting a voice session."
                                        .to_owned(),
                                ],
                            },
                        },
                    }),
                    BrokerEffect::Refused,
                );
            }
            VoiceStart::Refused(refusal) => {
                return (
                    Ok(VoiceStartResult {
                        outcome: VoiceStartOutcome::Unavailable {
                            reason: refusal.reason.as_str().to_owned(),
                            message: refusal.message.clone(),
                            alternatives: if refusal.alternatives.is_empty() {
                                vec![
                                    "A provider credential of your own, which uses no managed \
                                     credit."
                                        .to_owned(),
                                    "The agent already running in the session, reached by typing."
                                        .to_owned(),
                                ]
                            } else {
                                refusal.alternatives.clone()
                            },
                        },
                    }),
                    BrokerEffect::Refused,
                );
            }
            VoiceStart::Started(session) => Created {
                control: VoiceSessionControl::Broker {
                    origin: self.broker_origin.clone(),
                    control_path: session.control_path.clone(),
                    heartbeat_seconds: session.heartbeat_seconds,
                },
                call_id: session.call_id,
                provider_session_id: session.provider_session_id,
                answer_sdp: session.answer_sdp,
                model: session.model,
                disclosure: session.disclosure,
                replayed: session.replayed,
                _published: None,
            },
            // A call on the owner's own account: the host controls it, so the device is told to
            // send its writes and heartbeats here. It is never a replay: the host minted its
            // name, and no earlier attempt could have produced it.
            VoiceStart::StartedOwn(own) if provider.host_control(&own.call_id).is_none() => {
                // A call the host controls itself needs the provider's side channel to control it
                // by. Without one nobody could end it but its deadline, and a call nobody holds
                // is a call somebody is paying for: it is closed, and the start is answered as a
                // host with no voice service is.
                let effect = self.closed_or_open(provider, &own.call_id).await;
                provider.start_published(&own.call_id);
                return (
                    Err(VoiceError::NotConfigured(NO_VOICE_SERVICE.to_owned())),
                    effect,
                );
            }
            VoiceStart::StartedOwn(own) => Created {
                control: VoiceSessionControl::Host {
                    heartbeat_seconds: HOST_HEARTBEAT_SECONDS,
                },
                _published: Some(Published {
                    provider: Arc::clone(provider),
                    call_id: own.call_id.clone(),
                }),
                call_id: own.call_id,
                provider_session_id: own.provider_session_id,
                answer_sdp: own.answer_sdp,
                model: own.model,
                disclosure: own.disclosure,
                replayed: false,
            },
        };

        if session.replayed {
            // The service answered with the call an earlier attempt already produced. Issuing a
            // second grant for it would leave two pieces of authority over one call, and stopping
            // either would leave the other standing. The caller is told to use the call it has.
            //
            // The call is closed only when nothing holds it and nothing is about to. A call a live
            // voice session is running under is that session's, and closing it here would end a
            // call this host has just told the caller to go on using; a call another start is
            // still waiting on is one that start will bind or close itself.
            let effect = match self.replayed_standing(&session.call_id, provider, device_id) {
                Replayed::Closable(queued) => {
                    let effect = if self.close_unbound(provider, &session.call_id).await {
                        BrokerEffect::Closed
                    } else {
                        BrokerEffect::Open
                    };
                    // The starts that deferred this call take the result of this one close: the
                    // call is not closed a second time for them.
                    for ending in queued {
                        for Callback(closure) in ending.afterwards {
                            closure(effect);
                        }
                    }
                    effect
                }
                Replayed::Held => {
                    self.remember_deferred(&session.call_id, provider, None);
                    BrokerEffect::Handed
                }
                Replayed::Waiting => {
                    // Another start is still waiting on the broker and may be about to bind this
                    // call. It is remembered rather than dropped, and closed once no start is
                    // left that could hold it; the start's closure waits with it.
                    self.remember_deferred(&session.call_id, provider, admission.deferred());
                    BrokerEffect::Deferred
                }
            };
            return (
                Ok(VoiceStartResult {
                    outcome: VoiceStartOutcome::Unavailable {
                        reason: "session_in_progress".to_owned(),
                        message: "A managed call for this account is already running. Use the \
                                  call this device already holds, or stop it first."
                            .to_owned(),
                        alternatives: vec![
                            "Stop the call this device already holds and start a new one."
                                .to_owned(),
                        ],
                    },
                }),
                effect,
            );
        }

        // Everything after this can fail, and a failure leaves a metered call running that no
        // grant covers. The call is closed on the way out rather than left for the deadline.
        let voice_session_id = match new_identity() {
            Ok(identity) => VoiceSessionId::new(identity),
            Err(error) => {
                let effect = self.closed_or_open(provider, &session.call_id).await;
                return (Err(error), effect);
            }
        };
        // The child grant and the record of the call it belongs to are written together, under the
        // same lock a grant change takes, and against the standing grant this call was planned
        // for. Without that, a change that replaced the standing grant while the broker was
        // answering would revoke a child that had not been recorded yet and find no session to
        // stop, and this call would come back holding authority that was already withdrawn.
        let written = {
            let mut state = self.state.lock().expect("the coordinator's state");
            // The same check the grant change makes, at the same place: the broker's answer is the
            // longest wait this request has, and what is written after it has to be inside the
            // lifetime the host accepted.
            if let Err(error) = Self::still_admitted(admission) {
                drop(state);
                let effect = self.closed_or_open(provider, &session.call_id).await;
                return (Err(error), effect);
            }
            let current = self.authority.standing_voice_grant(device_id);
            match current {
                Ok(Some(current)) if current.grant_id == standing.grant_id => {
                    // And again after that lookup, because reading the store waits too: on its
                    // own lock and on the file underneath it.
                    if let Err(error) = Self::still_admitted(admission) {
                        Err(error)
                    } else {
                        match self.authority.issue(&planned.plan, admission) {
                            Ok(written) => {
                                state.sessions.start(NewVoiceSession {
                                    voice_session_id,
                                    device_id,
                                    grant_id: written.grant_id,
                                    parent_grant_id: standing.grant_id,
                                    session_ids: session_ids.clone(),
                                    call_id: Some(session.call_id.clone()),
                                    provider: Some(Arc::clone(provider)),
                                    started_at_ms: now_ms,
                                    closes_at_ms,
                                    disclosure: session.disclosure.clone(),
                                });
                                Ok(Some(written))
                            }
                            Err(error) => Err(error),
                        }
                    }
                }
                Ok(_) => Ok(None),
                Err(error) => Err(error),
            }
        };
        let written = match written {
            Ok(Some(written)) => written,
            // The voice grant this call was planned under is not the one this device holds any
            // more. Nothing was written, so nothing has to be unwound but the call itself.
            Ok(None) => {
                let effect = self.closed_or_open(provider, &session.call_id).await;
                return (
                    Ok(VoiceStartResult {
                        outcome: VoiceStartOutcome::Unavailable {
                            reason: "voice_grant_changed".to_owned(),
                            message: "this device's voice grant changed while the call was being \
                                      created, so the call was not kept. Start it again."
                                .to_owned(),
                            alternatives: vec!["Start the voice session again.".to_owned()],
                        },
                    }),
                    effect,
                );
            }
            Err(error) => {
                let effect = self.closed_or_open(provider, &session.call_id).await;
                return (Err(error), effect);
            }
        };

        (
            Ok(VoiceStartResult {
                outcome: VoiceStartOutcome::Started {
                    session: Box::new(VoiceSessionDescriptor {
                        voice_session_id,
                        grant_id: written.grant_id,
                        statement: VoiceGrantStatement::of(&planned.plan.actions),
                        session_ids,
                        call_id: session.call_id.clone(),
                        provider_session_id: session.provider_session_id.clone(),
                        answer_sdp: session.answer_sdp.clone(),
                        model: session.model.clone(),
                        control: session.control,
                        closes_at_ms: TimestampMs::new(closes_at_ms),
                        // The service's own words for this call, carried as they came. A host
                        // copy put in their place would be a second statement of what the
                        // operator can see.
                        disclosure: session.disclosure.clone(),
                    }),
                },
            }),
            BrokerEffect::Bound,
        )
    }

    /// Closes a call this host created and could not keep, and says whether the service confirmed
    /// the close: a close that failed leaves a call whose end is not confirmed.
    async fn closed_or_open(
        &self,
        provider: &Arc<dyn VoiceProviderService>,
        call_id: &str,
    ) -> BrokerEffect {
        if self.close_unbound(provider, call_id).await {
            BrokerEffect::Closed
        } else {
            BrokerEffect::Open
        }
    }

    /// Remembers a replayed call that this host has neither closed nor seen held, with what its
    /// start runs when the call is resolved.
    ///
    /// Devices that replay one call share one entry, and no closure is dropped: a closure joins
    /// the entry that already holds the call, whichever start made it.
    ///
    /// # Panics
    ///
    /// Panics when a thread holding the coordinator's lock panicked.
    fn remember_deferred(
        &self,
        call_id: &str,
        provider: &Arc<dyn VoiceProviderService>,
        closure: Option<AfterDeferred>,
    ) {
        let mut state = self.state.lock().expect("the coordinator's state");
        let theirs = provider.provider();
        let afterwards = closure.map(Callback).into_iter().collect::<Vec<_>>();
        if let Some(held) = state.deferred.iter_mut().find(|held| {
            held.call_id == call_id
                && held
                    .provider
                    .as_ref()
                    .is_some_and(|held| held.provider() == theirs)
        }) {
            held.afterwards.extend(afterwards);
        } else {
            state.deferred.push(Ending {
                call_id: call_id.to_owned(),
                provider: Some(Arc::clone(provider)),
                afterwards,
            });
        }
    }

    /// Marks one device as starting, when it is not already.
    ///
    /// `None` means a start for that device is already running, which is the answer the second
    /// one gets: a device holds one managed call, and two starts would be two pieces of authority
    /// over it.
    ///
    /// # Panics
    ///
    /// Panics when a thread holding the coordinator's lock panicked.
    fn begin_start(&self, device_id: DeviceId, account_bound: bool) -> Option<StartGate<'_>> {
        let mut state = self.state.lock().expect("the coordinator's state");
        state
            .starting
            .insert(device_id, account_bound)
            .is_none()
            .then(|| StartGate {
                state: &self.state,
                device_id,
            })
    }

    /// Refuses a change whose admission no longer stands before it reaches its write, with the
    /// refusal the host gave.
    ///
    /// Section 9 gives every mutation a deadline the host accepted it under, and an effect that
    /// happens after it is an effect nobody is holding a window for any more. What stops one is
    /// the host's to say: a fence it owes, a registration it has replaced or a deadline that has
    /// passed on its own clock, each under its own code and in its own words.
    /// Whether this device may spend the host owner's own key: the owner rule, from the pairing
    /// grant as this host lets it be used.
    ///
    /// A refusal the host could not decide is an error and never a "no", so a device the host
    /// could not read is not told it is not a manager.
    fn holds_host_management(&self, device_id: DeviceId) -> Result<bool> {
        self.authority.holds_host_management(device_id)
    }

    fn still_admitted(admission: &dyn Admission) -> Result<()> {
        admission.still_admitted().map_err(VoiceError::Host)
    }

    /// Closes the replayed calls this host deferred, now that nothing may be about to bind them,
    /// and runs what the starts that deferred them left to run.
    ///
    /// An entry is resolved once: its call is closed once, and then each closure that joined it
    /// runs once with the one effect. A call that a live session holds is handed over and not
    /// closed. The closures run after the coordinator's lock is released, because what they do
    /// waits on the host's own store.
    ///
    /// # Panics
    ///
    /// Panics when a thread holding the coordinator's lock panicked.
    async fn close_deferred(&self) {
        let (closing, handed, bound): (Vec<Ending>, Vec<Ending>, usize) = {
            let mut state = self.state.lock().expect("the coordinator's state");
            if !state.starting.is_empty() || state.deferred.is_empty() {
                (Vec::new(), Vec::new(), 0)
            } else {
                let held: Vec<(String, Option<String>)> = state
                    .sessions
                    .iter()
                    .filter_map(|record| {
                        record.call_id.clone().map(|call_id| {
                            (
                                call_id,
                                record.provider.as_ref().map(|provider| provider.provider()),
                            )
                        })
                    })
                    .collect();
                // Everything leaves the list: a call somebody bound after all is theirs to stop,
                // and everything else is closed here, each through the provider that created it.
                // A call is the pair of its identifier and that provider, because two providers
                // can name a call the same thing.
                let (handed, closing): (Vec<Ending>, Vec<Ending>) =
                    std::mem::take(&mut state.deferred)
                        .into_iter()
                        .partition(|ending| {
                            held.iter().any(|(call_id, provider)| {
                                call_id == &ending.call_id
                                    && match (provider.as_ref(), ending.provider.as_ref()) {
                                        (Some(held), Some(theirs)) => held == &theirs.provider(),
                                        _ => false,
                                    }
                            })
                        });
                let bound = closing
                    .iter()
                    .filter(|ending| is_account_bound(ending.provider.as_ref()))
                    .count();
                state.closing += bound;
                (closing, handed, bound)
            }
        };
        let _closing = Closing {
            state: Arc::clone(&self.state),
            count: bound,
        };
        for ending in handed {
            for Callback(closure) in ending.afterwards {
                closure(BrokerEffect::Handed);
            }
        }
        for ending in closing {
            let effect = match ending.provider.as_ref() {
                Some(provider) => self.closed_or_open(provider, &ending.call_id).await,
                None => BrokerEffect::Open,
            };
            for Callback(closure) in ending.afterwards {
                closure(effect);
            }
        }
    }

    /// Where a replayed call stands: closable, held by a live session, or waiting. A closable call
    /// takes with it the entry other starts deferred for it, so that one close resolves both.
    ///
    /// Both questions are answered in one critical section, because a start records its session
    /// under the same lock: a call is left alone when a live voice session holds it, and when
    /// another device's start is still in flight and may be about to hold it.
    ///
    /// # Panics
    ///
    /// Panics when a thread holding the coordinator's lock panicked.
    fn replayed_standing(
        &self,
        call_id: &str,
        provider: &Arc<dyn VoiceProviderService>,
        device_id: DeviceId,
    ) -> Replayed {
        let mut state = self.state.lock().expect("the coordinator's state");
        // A call belongs to the provider that created it. Two providers can name a call the same
        // thing, and two clients of one provider are the same provider, so what identifies a call
        // is its identifier and what the provider says it is.
        let theirs = provider.provider();
        let held = state.sessions.iter().any(|record| {
            record.call_id.as_deref() == Some(call_id)
                && record
                    .provider
                    .as_ref()
                    .is_some_and(|held| held.provider() == theirs)
        });
        let others_starting = state.starting.keys().any(|starting| *starting != device_id);
        if held {
            Replayed::Held
        } else if others_starting {
            Replayed::Waiting
        } else {
            let (queued, kept): (Vec<Ending>, Vec<Ending>) = std::mem::take(&mut state.deferred)
                .into_iter()
                .partition(|ending| {
                    ending.call_id == call_id
                        && ending
                            .provider
                            .as_ref()
                            .is_some_and(|held| held.provider() == theirs)
                });
            state.deferred = kept;
            Replayed::Closable(queued)
        }
    }

    /// Ends a call this host could not bind to a voice session.
    ///
    /// Told, not waited on, and a service that cannot be reached is not an error the caller sees:
    /// the caller's own answer is already decided, and the service's deadline closes the call in
    /// any case. The failure is reported ([`Self::report_unclosed_calls_to`]) and nothing else
    /// changes. Nothing here retries creation. The answer says whether the service confirmed the
    /// close, for a caller that has to know whether a call can still be running.
    async fn close_unbound(&self, provider: &Arc<dyn VoiceProviderService>, call_id: &str) -> bool {
        if let Err(error) = provider.close(call_id).await {
            let report = Arc::clone(&self.unclosed.lock().expect("the coordinator's reporter"));
            report(&UnclosedCall {
                call_id: call_id.to_owned(),
                provider: provider.provider(),
                error: error.to_string(),
            });
            return false;
        }
        true
    }

    /* ---------------------------------------------------------------- */
    /* voice.stop                                                        */
    /* ---------------------------------------------------------------- */

    /// Ends a voice session and revokes its grant immediately.
    ///
    /// Section 15 ¶8: the revocation is independent of provider billing finalisation. The grant
    /// goes first, while the voice session is still known, and the broker is told afterwards, so a
    /// broker that cannot be reached does not hold a revocation open. A revocation the store
    /// refuses leaves the voice session and its live grant known, so the stop can be asked again
    /// and a read under the grant is still answered. The answer waits for the broker's reply for
    /// `BROKER_CLOSE_WAIT` at most, which is less than the time a phone gives a stop, and says
    /// whether the broker confirmed the close. A close that is still going on after that is
    /// finished in the background, and counts as open until it ends. Section 15 ¶1: the
    /// terminal sessions it reached keep running, and they are named in the answer so nobody has to
    /// take that on trust.
    ///
    /// # Errors
    ///
    /// Returns an error when there is no such voice session for this device, or the store refuses
    /// the revocation.
    ///
    /// # Panics
    ///
    /// Panics when a thread holding the coordinator's lock panicked.
    pub async fn stop(
        &self,
        device_id: DeviceId,
        params: &VoiceStopParams,
        now_ms: u64,
    ) -> Result<VoiceStopResult> {
        // The grant is revoked before the voice session leaves the registry: a revocation that
        // fails must not leave a live grant that the voice session's own methods call unknown.
        let grant_id = {
            let state = self.state.lock().expect("the coordinator's state");
            state
                .sessions
                .of_device(params.voice_session_id, device_id)?
                .grant_id
        };
        self.call_ended(params.voice_session_id, VoiceEndReason::Stop, now_ms);
        let Revoked { at_ms, fence } =
            self.authority
                .revoke(grant_id, now_ms, &crate::seams::Unbounded)?;
        let (record, closing) = self.take_session(params.voice_session_id, device_id)?;

        let mut broker_notified = false;
        // Through the provider that created it, not through whatever this coordinator brokers
        // now: a service told to close a call it never created leaves the real one metering.
        if let (Some(provider), Some(call_id)) = (record.provider.as_ref(), record.call_id.as_ref())
        {
            // The grant is already gone, so the broker's answer decides nothing but whether the
            // phone has to close the call at the service itself. What the service does about the
            // money is settled on its own schedule and `session.closed` is what finalises it.
            broker_notified =
                close_within_bound(Arc::clone(provider), call_id.clone(), closing).await;
        }
        // Answered once the workers hold the revision that refuses whatever was sent under the
        // grant, when anything could have been: a stop that said the call was over while a close
        // could still reach a worker would say more than the host knows. What a worker that has
        // not acknowledged is owed is in the answer, as pending.
        let barrier = match fence {
            Some(fence) => Some(
                fence
                    .await?
                    .within(&record.session_ids.iter().copied().collect()),
            ),
            None => None,
        };

        let result = VoiceStopResult {
            voice_session_id: params.voice_session_id,
            revoked_grant_id: record.grant_id,
            revoked_at_ms: TimestampMs::new(at_ms),
            broker_notified,
            sessions_left_running: record.session_ids,
            barrier: Nullable::null(),
        };
        Ok(match barrier {
            Some(barrier) => result.with_barrier(barrier),
            None => result,
        })
    }

    /// Takes one device's voice session out of the registry, counted as closing for as long as the
    /// returned guard lives.
    ///
    /// Counted in the same step that removes the record: the call is ended at the broker after
    /// this, and has to be seen as open until it is.
    fn take_session(
        &self,
        voice_session_id: VoiceSessionId,
        device_id: DeviceId,
    ) -> Result<(VoiceSessionRecord, Closing)> {
        let mut state = self.state.lock().expect("the coordinator's state");
        let record = state.sessions.stop(voice_session_id, device_id)?;
        state.ledger.forget_session(voice_session_id);
        let bound = usize::from(is_account_bound(record.provider.as_ref()));
        state.closing += bound;
        Ok((
            record,
            Closing {
                state: Arc::clone(&self.state),
                count: bound,
            },
        ))
    }

    /* ---------------------------------------------------------------- */
    /* voice.context                                                     */
    /* ---------------------------------------------------------------- */

    /// What a context send checks again before each append: the voice session still reaches the
    /// session, the voice grant is live, the device's own grant covers the session, and both permit
    /// a briefing. Reads nothing. Gives the history bound the two grants allow now, in UTC
    /// milliseconds, or `None` for no bound, so the sender can tell that it narrowed.
    ///
    /// # Errors
    ///
    /// Returns the refusal [`Self::context`] would give at its checks, and an error when the host
    /// could not say.
    ///
    /// # Panics
    ///
    /// Panics when a thread holding the coordinator's lock panicked.
    pub fn context_allowed(
        &self,
        device_id: DeviceId,
        voice_session_id: VoiceSessionId,
        session_id: SessionId,
    ) -> Result<Option<u64>> {
        let (voice_grant_id, reaches) = {
            let state = self.state.lock().expect("the coordinator's state");
            let record = state.sessions.of_device(voice_session_id, device_id)?;
            (record.grant_id, record.reaches(session_id))
        };
        if !reaches {
            return Err(VoiceError::refused(
                VoiceRefusal::SessionOutsideVoiceSession,
                "this voice session does not reach that session",
            ));
        }
        let voice_grant = self.live_voice_grant(voice_grant_id)?;
        let device_grant = self
            .authority
            .device_grant(device_id, Some(session_id))?
            .ok_or_else(|| {
                VoiceError::refused(
                    VoiceRefusal::OutsideDeviceGrant,
                    "this device's grant does not cover that session",
                )
            })?;
        if !permits(&voice_grant, &device_grant, VoiceAction::Brief) {
            return Err(VoiceError::refused(
                VoiceRefusal::OutsideVoiceGrant,
                "this voice grant does not permit a briefing",
            ));
        }
        Ok(narrower_history(&device_grant, &voice_grant)
            .history
            .lower_bound_ms
            .0
            .map(|bound| bound.get()))
    }

    /// Selects the bounded context for one session.
    ///
    /// The selection uses the requesting device's own grant and nothing wider, and what comes back
    /// goes to the paired client. The host does not send it anywhere: section 15 ¶9 routes context
    /// from the paired client to the broker, and this host has no route to the broker for content.
    ///
    /// The answer is made from a read under the scope that stands when the read ends. When the
    /// grant changed during the read, the host is read again once under the new scope, so no
    /// count the host made under an earlier scope leaves in the answer.
    ///
    /// # Errors
    ///
    /// Returns an error when there is no such voice session, when the session is not one it may
    /// reach, when the voice grant does not permit briefing, when the host cannot read it, or when
    /// the grant changed again during the second read.
    ///
    /// # Panics
    ///
    /// Panics when a thread holding the coordinator's lock panicked.
    pub async fn context(
        &self,
        device_id: DeviceId,
        params: &kr_protocol::voice::VoiceContextParams,
    ) -> Result<kr_protocol::voice::VoiceContextResult> {
        let (voice_grant_id, disclosure) = {
            let state = self.state.lock().expect("the coordinator's state");
            let record = state
                .sessions
                .of_device(params.voice_session_id, device_id)?;
            (record.grant_id, record.disclosure.clone())
        };
        let mut request = ContextRequest {
            session_id: params.session_id,
            grant: self.context_scope(device_id, voice_grant_id, params)?,
            selected: params.selected.clone(),
        };
        let mut gathered = self.context.gather(&request).await?;
        // Checked again, now the read has finished, and at the moment of the check rather than at
        // the moment the request arrived. A read waits for the host; a stop, a grant change or
        // the call's own deadline during that wait withdraws the authority it was admitted under,
        // and what must not happen is *serving* that content, not reading it.
        let mut scope = self.context_scope(device_id, voice_grant_id, params)?;
        // What the host counted, it counted under the scope it was asked under: a number made
        // under a bound that has since moved says how much history lies on one side of a bound
        // this answer does not use. So an answer is served only from a read made under the scope
        // that stands when the read ends. When the scope moved, the host is asked once more under
        // the new one; when it moves again during that read, nothing is served, because there is
        // no scope left to say the answer was made under.
        if scope != request.grant {
            request.grant = scope;
            gathered = self.context.gather(&request).await?;
            scope = self.context_scope(device_id, voice_grant_id, params)?;
            if scope != request.grant {
                return Err(VoiceError::Host(kr_protocol::error::ProtocolError::new(
                    kr_protocol::error::ErrorCode::ResourceUnavailable,
                    "access to this history changed while it was read; ask again".to_owned(),
                )));
            }
        }
        let selection = select_context(&gathered, &scope, &params.selected, &self.patterns);

        Ok(kr_protocol::voice::VoiceContextResult {
            voice_session_id: params.voice_session_id,
            session_id: params.session_id,
            selection: selection.selection,
            provenance: selection.provenance,
            withheld: selection.withheld,
            // What the service told this call about who can read it, so what is sent goes under
            // the statement the person was given.
            disclosure,
        })
    }

    /// The scope a read of one session is made under, by the authority as it stands now: the
    /// requesting device's own grant with the narrower of the two history scopes.
    ///
    /// The narrower of the two is what "intersected" means for history as well as for rights. A
    /// device grant that later gained older history must not widen a voice grant that was written
    /// against the narrower bound.
    ///
    /// # Errors
    ///
    /// Returns a refusal when the voice session no longer reaches the session, when the voice
    /// grant has ended or does not permit a briefing, or when the device's grant does not cover
    /// the session.
    fn context_scope(
        &self,
        device_id: DeviceId,
        voice_grant_id: kr_protocol::ids::GrantId,
        params: &kr_protocol::voice::VoiceContextParams,
    ) -> Result<kr_protocol::grant::Grant> {
        {
            let state = self.state.lock().expect("the coordinator's state");
            let record = state
                .sessions
                .of_device(params.voice_session_id, device_id)?;
            if !record.reaches(params.session_id) {
                return Err(VoiceError::refused(
                    VoiceRefusal::SessionOutsideVoiceSession,
                    "this voice session does not reach that session",
                ));
            }
        }
        let voice_grant = self.live_voice_grant(voice_grant_id)?;
        let device_grant = self
            .authority
            .device_grant(device_id, Some(params.session_id))?
            .ok_or_else(|| {
                VoiceError::refused(
                    VoiceRefusal::OutsideDeviceGrant,
                    "this device's grant does not cover that session",
                )
            })?;
        if !permits(&voice_grant, &device_grant, VoiceAction::Brief) {
            return Err(VoiceError::refused(
                VoiceRefusal::OutsideVoiceGrant,
                "this voice grant does not permit a briefing",
            ));
        }
        Ok(narrower_history(&device_grant, &voice_grant))
    }

    /* ---------------------------------------------------------------- */
    /* voice.delegate                                                    */
    /* ---------------------------------------------------------------- */

    /// Spends the identifier of a delegation the provider announced to one call.
    ///
    /// The paired device is the only thing that sees the provider's data channel, so it is the
    /// only thing that can report one. An identifier is correlation data: spending it says the
    /// provider mentioned it, and says nothing about what anybody may do. What this host can check
    /// is that the offset is on this call's own timeline and that the identifier has not been
    /// spent. What has been spent outlives the call: the host keeps it
    /// ([`VoiceAuthority::spend_delegation`]).
    ///
    /// # Errors
    ///
    /// Returns a refusal when the offset falls outside the call's own timeline or the identifier
    /// has already been spent, and an error when the host cannot say.
    fn spend(
        &self,
        device_id: DeviceId,
        started_at_ms: u64,
        params: &VoiceDelegateParams,
        action_id: ActionId,
        now_ms: u64,
    ) -> Result<()> {
        let elapsed_ms = now_ms.saturating_sub(started_at_ms);
        // A delegation that happened before the call began, or after more time than the call has
        // run, is not this call's. The tolerance is one heartbeat interval, because the offset is
        // the provider's clock and the comparison is this host's.
        if params.offset_ms.get() > elapsed_ms.saturating_add(TIMELINE_TOLERANCE_MS) {
            return Err(VoiceError::refused(
                VoiceRefusal::UnannouncedDelegation,
                "that delegation is not on this call's own timeline",
            ));
        }
        // Through this call or any other this device has held, and whether it ended or the host
        // restarted since: a delegation identifier correlates to one moment of one conversation, so
        // the same identifier arriving again is that delegation arriving twice however it is
        // addressed.
        if !self
            .authority
            .spend_delegation(device_id, &params.delegation_id, action_id, now_ms)?
        {
            return Err(VoiceError::refused(
                VoiceRefusal::UnannouncedDelegation,
                "that delegation has already been submitted; one delegation is one action",
            ));
        }
        Ok(())
    }

    /// Issues the confirmation challenge one action needs.
    ///
    /// The digest is over the plan, so the challenge the person answers names what will actually
    /// be performed rather than what a caller said it wanted.
    ///
    /// # Errors
    ///
    /// Returns an error when the plan cannot be encoded or the generator is unavailable.
    ///
    /// # Panics
    ///
    /// Panics when a thread holding the coordinator's lock panicked.
    pub fn confirmation_challenge(
        &self,
        device_id: DeviceId,
        plan: &VoiceActionPlan,
        action_id: ActionId,
        now_ms: u64,
    ) -> Result<VoiceConfirmationRequest> {
        let digest = plan.digest()?;
        let mut state = self.state.lock().expect("the coordinator's state");
        state.ledger.sweep(now_ms);
        // One action, one challenge. Asking again for the same action of the same request returns
        // the challenge already outstanding for it, so a caller that never signs cannot make this
        // host issue an unbounded number of them.
        if let Some(existing) = state
            .ledger
            .outstanding_for(digest, action_id, device_id, now_ms)
        {
            return Ok(existing.clone());
        }
        drop(state);
        let request = issue_confirmation(plan, action_id, self.host_device_id, device_id, now_ms)?;
        let mut state = self.state.lock().expect("the coordinator's state");
        state.ledger.issue(&request);
        Ok(request)
    }

    /// Reads what one delegation says and proposes what it means.
    ///
    /// The fragments are read here, by the host, into the one action they ask for; the answer says
    /// what was read, so the person and a later repeat see the same thing. `admission` is the one
    /// the delegation arrived under, and goes with the proposal to the host, which asks it again
    /// where an effect that outlives the request becomes possible.
    ///
    /// # Errors
    ///
    /// Returns an error when the host could not be reached. Every rule that refuses the delegation
    /// answers [`VoiceDelegationOutcome::Refused`] instead, because a refusal is a decision rather
    /// than a failure and a caller that retried it would be retrying something settled.
    ///
    /// # Panics
    ///
    /// Panics when a thread holding the coordinator's lock panicked.
    pub async fn delegate(
        &self,
        device_id: DeviceId,
        action_id: ActionId,
        params: &VoiceDelegateParams,
        now_ms: u64,
        admission: &Arc<dyn Admission>,
    ) -> Result<VoiceDelegateResult> {
        let intent = match self.read(device_id, params).await {
            Ok(intent) => intent,
            Err(VoiceError::Refused { reason, detail }) => {
                return Ok(answer(
                    params,
                    None,
                    VoiceDelegationOutcome::Refused {
                        reason,
                        message: detail,
                    },
                ));
            }
            Err(other) => return Err(other),
        };
        let read = Some((intent.action, intent.session_id));
        match self
            .propose(
                device_id,
                action_id,
                params,
                &intent,
                now_ms,
                Spend::Identifier,
            )
            .await
        {
            Ok(Proposed::NeedsConfirmation(request)) => Ok(answer(
                params,
                read,
                VoiceDelegationOutcome::ConfirmationRequired {
                    request,
                    message: format!(
                        "{} needs a confirmation on the unlocked screen of the paired device, \
                         signed by that device. A statement in the conversation that you agreed \
                         is not one. Sign this challenge and submit the same delegation again.",
                        intent.action.as_str()
                    ),
                },
            )),
            Ok(Proposed::Ready(proposal, composing)) => {
                self.submit(
                    *proposal,
                    composing.map(|each| *each),
                    params,
                    now_ms,
                    admission,
                )
                .await
            }
            Err(VoiceError::Refused { reason, detail }) => Ok(answer(
                params,
                read,
                VoiceDelegationOutcome::Refused {
                    reason,
                    message: detail,
                },
            )),
            Err(other) => Err(other),
        }
    }

    /// Answers a delegation this host has already answered, once more, from what stands now.
    ///
    /// The host keeps what a delegation came to and gives it back to a caller whose reply was
    /// lost (section 23). An answer that carries content read from a session is not given back
    /// from what it said then: the read is made again, under every check a first submission
    /// passes, against the grants as they stand now. What is read again is what the first answer
    /// recorded (`kept`): the action and the session the fragments were read to ask for, and not a
    /// second reading of the fragments. The identifier is not spent again, because this is the
    /// same action. The host asks this only for an action whose effect is a read of its own
    /// state: repeating anything else would be a second effect.
    ///
    /// # Errors
    ///
    /// Returns the refusal the checks give when the call has ended or an authority it ran under
    /// no longer carries the action, and an error when the host could not be reached.
    ///
    /// # Panics
    ///
    /// Panics when a thread holding the coordinator's lock panicked.
    pub async fn restate(
        &self,
        device_id: DeviceId,
        action_id: ActionId,
        params: &VoiceDelegateParams,
        kept: &VoiceDelegateResult,
        now_ms: u64,
    ) -> Result<VoiceDelegateResult> {
        // A composition is not a read. Asking again for the prompt a person composed would hold
        // its draft for a read-back nobody is given, so the draft is dropped and the person is told
        // to say the prompt again.
        if kept.action.0 == Some(VoiceAction::ComposePrompt) {
            self.state
                .lock()
                .expect("the coordinator's state")
                .sessions
                .forget_draft_of(params.voice_session_id, &params.delegation_id);
            return Ok(answer(
                params,
                Some((VoiceAction::ComposePrompt, kept.session_id.0)),
                VoiceDelegationOutcome::Refused {
                    reason: VoiceRefusal::NotUnderstood,
                    message: "that prompt is not read back a second time, and its draft is \
                              dropped. Say the prompt again."
                        .to_owned(),
                },
            ));
        }
        match self
            .restate_proposal(device_id, action_id, params, kept, now_ms)
            .await?
        {
            // A read made again has no window of its own to ask again: it is made from the grants
            // as they stand now, and not from the window that admitted the first.
            Proposed::Ready(proposal, _) => {
                self.submit(
                    *proposal,
                    None,
                    params,
                    now_ms,
                    &(Arc::new(Unbounded) as Arc<dyn Admission>),
                )
                .await
            }
            Proposed::NeedsConfirmation(_) => Err(VoiceError::InvalidArgument(
                "only a read is answered again".to_owned(),
            )),
        }
    }

    /// Whether [`Self::restate`] would be allowed now, by the grants and the history bound as they
    /// stand, with nothing read and nothing submitted.
    ///
    /// # Errors
    ///
    /// Returns the refusal [`Self::restate`] would give at the checks, and an error when the host
    /// could not say.
    ///
    /// # Panics
    ///
    /// Panics when a thread holding the coordinator's lock panicked.
    pub async fn allows_restate(
        &self,
        device_id: DeviceId,
        action_id: ActionId,
        params: &VoiceDelegateParams,
        kept: &VoiceDelegateResult,
        now_ms: u64,
    ) -> Result<()> {
        match self
            .restate_proposal(device_id, action_id, params, kept, now_ms)
            .await?
        {
            Proposed::Ready(..) => Ok(()),
            Proposed::NeedsConfirmation(_) => Err(VoiceError::InvalidArgument(
                "only a read is answered again".to_owned(),
            )),
        }
    }

    /// The checks a read made again passes, ending in the proposal that would carry it out.
    async fn restate_proposal(
        &self,
        device_id: DeviceId,
        action_id: ActionId,
        params: &VoiceDelegateParams,
        kept: &VoiceDelegateResult,
        now_ms: u64,
    ) -> Result<Proposed> {
        let Some(action) = kept.action.0 else {
            return Err(VoiceError::InvalidArgument(
                "only a read is answered again".to_owned(),
            ));
        };
        let intent = Intent {
            action,
            session_id: kept.session_id.0,
            number: None,
            destination: None,
            approval: None,
            turn_id: None,
            body: None,
        };
        self.propose(
            device_id,
            action_id,
            params,
            &intent,
            now_ms,
            Spend::Nothing,
        )
        .await
    }

    /// Reads the fragments of a delegation into what they ask for, against the call that heard them.
    ///
    /// The set is checked first, then the call is found, then the words are read, and the session
    /// they name is found among the sessions the call reaches: a number that names none of them
    /// names no session, and a request that names none means the call's one session.
    async fn read(&self, device_id: DeviceId, params: &VoiceDelegateParams) -> Result<Intent> {
        params.check_fragments().map_err(|rule| {
            VoiceError::refused(
                VoiceRefusal::FragmentsRefused,
                format!("{rule}. Say it again."),
            )
        })?;
        let reached: Vec<SessionId> = {
            let state = self.state.lock().expect("the coordinator's state");
            state
                .sessions
                .of_device(params.voice_session_id, device_id)?
                .session_ids
                .iter()
                .copied()
                .collect()
        };
        let interpreter = Arc::clone(
            &self
                .interpreter
                .lock()
                .expect("the coordinator's interpreter"),
        );
        let interpreted = interpreter
            .interpret(&params.fragments)
            .map_err(|misread| {
                let reason = match misread {
                    Misread::NoDestination => VoiceRefusal::DestinationNotNamed,
                    Misread::NotARequest | Misread::UnreadableNumber => VoiceRefusal::NotUnderstood,
                };
                VoiceError::refused(reason, misread.detail())
            })?;
        let numbers =
            if interpreted.session_number.is_some() || interpreted.spoken_destination.is_some() {
                self.context.display_numbers(&reached).await?
            } else {
                Vec::new()
            };
        // The session a display number names among the sessions this call reaches: one, or none.
        let named = |number: u64| {
            let mut named = numbers
                .iter()
                .filter(|(_, each)| *each == number)
                .map(|(session_id, _)| *session_id);
            match (named.next(), named.next()) {
                (Some(session_id), None) => Ok(session_id),
                _ => Err(VoiceError::refused(
                    VoiceRefusal::SessionOutsideVoiceSession,
                    "this voice session does not reach a session with that number",
                )),
            }
        };
        let destination = interpreted
            .spoken_destination
            .as_ref()
            .map(|spoken| named(spoken.number))
            .transpose()?;
        let session_id = match interpreted.session_number {
            Some(number) => Some(named(number)?),
            None => match reached.as_slice() {
                [only] => Some(*only),
                _ if interpreted.action.in_default_scope() => {
                    return Err(VoiceError::refused(
                        VoiceRefusal::NotUnderstood,
                        "this voice session reaches more than one session. Say which, for \
                         example session 3.",
                    ));
                }
                _ => None,
            },
        };
        Ok(Intent {
            action: interpreted.action,
            session_id,
            number: interpreted.session_number,
            destination,
            approval: interpreted.approval,
            turn_id: interpreted.turn_id,
            body: interpreted.body,
        })
    }

    /// Submits what the checks admitted to the host, and reports what it did about it.
    async fn submit(
        &self,
        proposal: Proposal,
        composing: Option<Composing>,
        params: &VoiceDelegateParams,
        now_ms: u64,
        admission: &Arc<dyn Admission>,
    ) -> Result<VoiceDelegateResult> {
        let receipt = match self.submitter.submit(&proposal, admission).await {
            Ok(receipt) => receipt,
            Err(error) => {
                if let Some(composing) = &composing {
                    self.abandon(composing);
                }
                return Err(error);
            }
        };
        let read = Some((proposal.action, proposal.session_id));
        if let Some(composing) = composing {
            return Ok(answer(
                params,
                read,
                self.held(&composing, &proposal, &receipt, now_ms),
            ));
        }
        Ok(answer(
            params,
            read,
            if receipt.performed {
                VoiceDelegationOutcome::Performed {
                    action_id: receipt.action_id,
                    // What the host says it did leaves stripped with the patterns a context
                    // selection is stripped with, and cut to what a result may carry. A receipt
                    // is a short statement and not a selection: the host's read of a session
                    // names its description, directory and state and none of the text a
                    // selection leaves out, so the stripping and the cut are what apply to it.
                    summary: bounded(&self.patterns.strip(&receipt.summary).0),
                }
            } else {
                // Admitted and not performed. Never reported as done: the receipt is the
                // authority, and this says where to read it.
                VoiceDelegationOutcome::Admitted {
                    action_id: receipt.action_id,
                    note: VOICE_ADMISSION_NOTE.to_owned(),
                }
            },
        ))
    }

    /// Gives up a composition that came to nothing, unless a newer one has started.
    fn abandon(&self, composing: &Composing) {
        self.state
            .lock()
            .expect("the coordinator's state")
            .sessions
            .abandon_composition(composing.voice_session_id, composing.generation);
    }

    /// Holds the draft of a composition the host has answered, and says what the person is told.
    ///
    /// The host's answer holds a draft only when it carries the target the prompt will be sent to,
    /// the voice grant still stands, and no newer composition has started or the call ended while
    /// the host was asked. A composition that holds nothing is refused, never told as read back.
    fn held(
        &self,
        composing: &Composing,
        proposal: &Proposal,
        receipt: &crate::seams::HostReceipt,
        now_ms: u64,
    ) -> VoiceDelegationOutcome {
        let refuse = |reason, message: &str| {
            self.abandon(composing);
            VoiceDelegationOutcome::Refused {
                reason,
                message: message.to_owned(),
            }
        };
        // The target is the agent instance of the session the prompt is for; one read against any
        // other session is no target for this draft.
        let Some(target) = receipt.target.filter(|target| {
            receipt.performed && target.subject.session_id == composing.destination
        }) else {
            return refuse(
                VoiceRefusal::NoSuchEffect,
                "the host gave no target for that session's agent, so nothing is held. Say the \
                 prompt again once it can.",
            );
        };
        if let Err(VoiceError::Refused { reason, detail }) =
            self.live_voice_grant(proposal.voice_grant_id)
        {
            return refuse(reason, &detail);
        }
        let draft = Draft {
            text: composing.text.clone(),
            destination: composing.destination,
            number: composing.number,
            delegation_id: composing.delegation_id.clone(),
            offset_ms: composing.offset_ms,
            stored_at_ms: now_ms,
            readback_bytes: composing.readback.len(),
            target,
        };
        let held = self
            .state
            .lock()
            .expect("the coordinator's state")
            .sessions
            .hold_draft(composing.voice_session_id, composing.generation, draft);
        if !held {
            return VoiceDelegationOutcome::Refused {
                reason: VoiceRefusal::NotUnderstood,
                message: "that prompt was replaced, or the call ended, before it could be read \
                          back, and nothing is held. Say the prompt again."
                    .to_owned(),
            };
        }
        VoiceDelegationOutcome::Performed {
            action_id: receipt.action_id,
            summary: composing.readback.clone(),
        }
    }

    /// Starts the composition a delegation asks for: the draft's place in its voice session, and
    /// the read-back the model is told to read aloud, whole or not at all.
    ///
    /// Every composition drops the draft the voice session held before it, whether or not it
    /// comes to a draft, and one that is not later than the newest is refused and changes nothing.
    /// The read-back is never cut and never redacted, because a cut read-back is not the text
    /// that would be sent: a prompt too long to read back whole, or one the secret patterns would
    /// change, is refused. So is a prompt that itself reads as a confirmation to send, which the
    /// model would speak and a person might repeat.
    async fn begin_composing(
        &self,
        device_id: DeviceId,
        params: &VoiceDelegateParams,
        intent: &Intent,
    ) -> Result<Composing> {
        let (Some(text), Some(destination)) = (intent.body.clone(), intent.session_id) else {
            return Err(VoiceError::refused(
                VoiceRefusal::NotUnderstood,
                "a prompt names the session it is for and says what it asks",
            ));
        };
        let number = match intent.number {
            Some(number) => number,
            None => self
                .context
                .display_numbers(&[destination])
                .await?
                .iter()
                .find(|(session_id, _)| *session_id == destination)
                .map(|(_, number)| *number)
                .ok_or_else(|| {
                    VoiceError::refused(
                        VoiceRefusal::SessionOutsideVoiceSession,
                        "this voice session does not reach a session with a number",
                    )
                })?,
        };
        let generation = self
            .state
            .lock()
            .expect("the coordinator's state")
            .sessions
            .begin_composition(params.voice_session_id, device_id, params.offset_ms.get())?
            .ok_or_else(|| {
                VoiceError::refused(
                    VoiceRefusal::NotUnderstood,
                    "a later prompt has been composed since this one was said, and it is kept. \
                     Say this one again if you want it.",
                )
            })?;
        let readback = readback(number, text.as_str());
        let too_long = readback.len() > READBACK_BYTES;
        let secret = self.patterns.strip(&readback).1 > 0;
        let sends = reads_as_confirmation(text.as_str());
        if too_long || secret || sends {
            self.state
                .lock()
                .expect("the coordinator's state")
                .sessions
                .abandon_composition(params.voice_session_id, generation);
            return Err(VoiceError::refused(
                VoiceRefusal::NotUnderstood,
                if too_long {
                    format!(
                        "that prompt is too long to read back whole: with its framing it takes \
                         at most {READBACK_BYTES} bytes. Say a shorter one, or several."
                    )
                } else if sends {
                    "that prompt reads as a confirmation to send, so reading it back could be \
                     taken for one. Say it in other words."
                        .to_owned()
                } else {
                    "that prompt holds something that looks like a secret, which is not read back \
                     or held. Say it without it."
                        .to_owned()
                },
            ));
        }
        Ok(Composing {
            voice_session_id: params.voice_session_id,
            generation,
            text,
            destination,
            number,
            delegation_id: params.delegation_id.clone(),
            offset_ms: params.offset_ms.get(),
            readback,
        })
    }

    /// Runs every check and builds the proposal, or names the rule that refused.
    async fn propose(
        &self,
        device_id: DeviceId,
        action_id: ActionId,
        params: &VoiceDelegateParams,
        intent: &Intent,
        now_ms: u64,
        spend: Spend,
    ) -> Result<Proposed> {
        // 1 and 2: the call is this device's, and the delegation is on its timeline and unspent.
        // Spending the identifier is what makes a second submission of the same delegation
        // something other than a second action.
        let (voice_grant_id, reaches, started_at_ms) = {
            let state = self.state.lock().expect("the coordinator's state");
            let record = state
                .sessions
                .of_device(params.voice_session_id, device_id)?;
            (
                record.grant_id,
                intent
                    .session_id
                    .is_none_or(|session_id| record.reaches(session_id)),
                record.started_at_ms,
            )
        };
        if spend == Spend::Identifier {
            self.spend(device_id, started_at_ms, params, action_id, now_ms)?;
        }

        // 3: the session named is one this call may reach.
        if !reaches {
            return Err(VoiceError::refused(
                VoiceRefusal::SessionOutsideVoiceSession,
                "this voice session does not reach that session",
            ));
        }

        let mut plan = VoiceActionPlan {
            voice_session_id: params.voice_session_id,
            action: intent.action,
            session_id: Nullable(intent.session_id),
            delegation_id: Nullable::some(params.delegation_id.clone()),
            payload_digest: params.payload_digest()?,
        };

        // 4: the authority, intersected now rather than when the grant was written, and before a
        // challenge is issued: a person is asked to confirm on the device's unlocked screen only
        // what this host would then admit, so an action no effect carries, or one the grants do not
        // reach, is refused without asking anybody to confirm it.
        if intent.action.required_right().is_none() {
            return Err(VoiceError::refused(
                VoiceRefusal::NoSuchEffect,
                "this host has no effect that does that, so no grant can carry it",
            ));
        }
        let voice_grant = self.live_voice_grant(voice_grant_id)?;
        let device_grant = self
            .authority
            .device_grant(device_id, intent.session_id)?
            .ok_or_else(|| {
                VoiceError::refused(
                    VoiceRefusal::OutsideDeviceGrant,
                    "this device's grant does not cover that session",
                )
            })?;
        if !voice_grant.permits(ActionRight::VoiceUse)
            || !permitted_actions(&voice_grant).contains(&intent.action)
        {
            return Err(VoiceError::refused(
                VoiceRefusal::OutsideVoiceGrant,
                format!(
                    "this voice grant does not permit {}. If it was written without it, broaden \
                     the grant in settings, where the change states which actions it permits; a \
                     right this host's configuration has taken away is not given back there.",
                    intent.action.as_str()
                ),
            ));
        }
        if !permits(&voice_grant, &device_grant, intent.action) {
            return Err(VoiceError::refused(
                VoiceRefusal::OutsideDeviceGrant,
                format!(
                    "this device's own grant does not carry what {} needs, and a voice grant \
                     narrows it rather than adding to it",
                    intent.action.as_str()
                ),
            ));
        }

        // 5: the confirmation, for the classes that need one. An action in one of the five classes
        // is never admitted without a signature over its plan, whatever the words said.
        if intent.action.needs_unlocked_screen() {
            let Some(proof) = params.confirmation.0.as_ref() else {
                // The device has no other way to obtain the challenge this action needs, so the
                // answer to a first submission is the challenge itself. The identifier is given
                // back with it: the same delegation returns carrying the proof and becomes one
                // action, rather than being spent on an answer that admitted nothing.
                let request = self.confirmation_challenge(device_id, &plan, action_id, now_ms)?;
                if spend == Spend::Identifier {
                    self.authority.release_delegation(
                        device_id,
                        &params.delegation_id,
                        action_id,
                    )?;
                }
                return Ok(Proposed::NeedsConfirmation(Box::new(request)));
            };
            let signer = self
                .authority
                .device_identity_key(device_id)?
                .ok_or_else(|| {
                    VoiceError::refused(
                        VoiceRefusal::ConfirmationMismatch,
                        "this host holds no identity key for that device",
                    )
                })?;
            let mut state = self.state.lock().expect("the coordinator's state");
            verify_confirmation(
                &mut state.ledger,
                &plan,
                action_id,
                device_id,
                proof,
                &signer,
                now_ms,
            )?;
        }

        // 6: what the three remaining actions of section 15 ¶13 each need.
        let mut prompt = None;
        if intent.action.needs_spoken_destination() {
            let Some(destination) = intent.destination else {
                return Err(VoiceError::refused(
                    VoiceRefusal::DestinationNotNamed,
                    "submitting a prompt needs a clear spoken confirmation that names the \
                     destination session",
                ));
            };
            // Which session was named is checked here, and then against the draft's own. That the
            // words were a clear confirmation is the interpreter's: it gives a destination only
            // for an utterance that confirms.
            if intent.session_id != Some(destination) {
                return Err(VoiceError::refused(
                    VoiceRefusal::DestinationNotNamed,
                    "the spoken confirmation named a different session from the one this \
                     delegation acts on",
                ));
            }
            // The draft is checked and taken in one step, under the lock, so the prompt that was
            // read back is the one sent and it is sent once: nothing between the check and the
            // taking can replace it, and a second confirmation finds none.
            let confirming = Confirming {
                destination,
                first_start_ms: params
                    .fragments
                    .iter()
                    .map(|fragment| fragment.start_ms.get())
                    .min()
                    .unwrap_or(0),
                now_ms,
            };
            let taken = self
                .state
                .lock()
                .expect("the coordinator's state")
                .sessions
                .take_draft(params.voice_session_id, device_id, &confirming)?;
            let draft = taken.map_err(not_taken)?;
            let digest = draft_digest(&draft)?;
            plan.payload_digest = bound_digest(plan.payload_digest, digest)?;
            prompt = Some(PromptSubmission {
                text: draft.text,
                digest,
                target: draft.target,
            });
        }
        let composing = if intent.action == VoiceAction::ComposePrompt {
            Some(Box::new(
                self.begin_composing(device_id, params, intent).await?,
            ))
        } else {
            None
        };
        if intent.action.needs_verified_request() {
            let Some(answer) = intent.approval.as_ref() else {
                return Err(VoiceError::refused(
                    VoiceRefusal::ApprovalNotVerified,
                    "an approval decision needs the verified request's details and an explicit \
                     answer",
                ));
            };
            let Some(session_id) = intent.session_id else {
                return Err(VoiceError::refused(
                    VoiceRefusal::ApprovalNotVerified,
                    "an approval decision names the session the approval belongs to",
                ));
            };
            let held = self
                .context
                .approval_details(session_id, &answer.approval_request_id)
                .await?;
            if held != Some(answer.details_digest) {
                return Err(VoiceError::refused(
                    VoiceRefusal::ApprovalNotVerified,
                    "the details this answer was given for are not the ones this host holds for \
                     that approval",
                ));
            }
        }
        if intent.action == VoiceAction::CancelTurn && intent.turn_id.is_none() {
            return Err(VoiceError::refused(
                VoiceRefusal::TurnNotNamed,
                "cancelling an agent's work needs its typed request and the current turn \
                 identifier. Interrupting speech stops playback and nothing else.",
            ));
        }

        Ok(Proposed::Ready(
            Box::new(Proposal {
                voice_session_id: params.voice_session_id,
                device_id,
                voice_grant_id: voice_grant.grant_id,
                environment_id: self.environment_id,
                action: intent.action,
                action_id,
                session_id: intent.session_id,
                delegation_id: params.delegation_id.clone(),
                plan,
                approval: intent.approval.clone(),
                turn_id: intent.turn_id.clone(),
                prompt,
            }),
            composing,
        ))
    }

    /// The grant behind one voice session, when it stands at the moment of the decision.
    ///
    /// Revoked and expired are both the host's to decide, on its own clocks and its own recorded
    /// floor: a call that outlived its own deadline must stop authorising the request after it, and
    /// a wall clock wound back must not bring it back. A grant the host cannot say has ended,
    /// because the end is not on record, is a refusal with the host's own reason and not a
    /// grant that stands.
    fn live_voice_grant(
        &self,
        grant_id: kr_protocol::ids::GrantId,
    ) -> Result<kr_protocol::grant::Grant> {
        self.authority.grant(grant_id)?.ok_or_else(|| {
            VoiceError::refused(
                VoiceRefusal::OutsideVoiceGrant,
                "this voice session's grant has been revoked or has run out",
            )
        })
    }

    /// The sentence carried with every delegation this host accepts.
    #[must_use]
    pub const fn delegation_note() -> &'static str {
        VOICE_DELEGATION_NOTE
    }
}

/// What a person is told when a confirmation takes no draft.
fn not_taken(why: NotTaken) -> VoiceError {
    match why {
        NotTaken::NoDraft => VoiceError::refused(
            VoiceRefusal::NotUnderstood,
            "there is no prompt held to send. Compose one, and send it after you have heard it \
             read back.",
        ),
        NotTaken::Expired => VoiceError::refused(
            VoiceRefusal::NotUnderstood,
            "the prompt that was held has expired and is dropped. Say it again.",
        ),
        NotTaken::OtherDestination => VoiceError::refused(
            VoiceRefusal::DestinationNotNamed,
            "the spoken confirmation named a different session from the one the prompt was \
             composed for",
        ),
        NotTaken::BeforeTheReadBack => VoiceError::refused(
            VoiceRefusal::NotUnderstood,
            "say it after you have heard the draft",
        ),
    }
}

/// The domain a draft's digest covers.
const VOICE_DRAFT_DOMAIN: &str = "kr-voice/draft/1";

/// The domain the plan of a prompt's submission covers.
const VOICE_SUBMIT_DOMAIN: &str = "kr-voice/submit/1";

/// The digest of everything a draft is bound to: its text, the session it is for, the agent
/// instance and revision it was composed against, and the delegation that composed it.
fn draft_digest(draft: &Draft) -> Result<Digest256> {
    let bound: (&str, SessionId, &AgentMutationTarget, &VoiceDelegationId) = (
        draft.text.as_str(),
        draft.destination,
        &draft.target,
        &draft.delegation_id,
    );
    Ok(Digest256::from_bytes(kr_cbor::sha256(&kr_cbor::encode(
        &kr_cbor::signing_value(
            VOICE_DRAFT_DOMAIN,
            vec![kr_cbor::to_canonical_value(&bound)?],
        ),
    ))))
}

/// The digest of a delegation's words and the draft they sent, which the plan of a submission binds.
fn bound_digest(fragments: Digest256, draft: Digest256) -> Result<Digest256> {
    Ok(Digest256::from_bytes(kr_cbor::sha256(&kr_cbor::encode(
        &kr_cbor::signing_value(
            VOICE_SUBMIT_DOMAIN,
            vec![kr_cbor::to_canonical_value(&(fragments, draft))?],
        ),
    ))))
}

/// The sessions a call would reach: those it names, or the voice grant's own when it names none.
///
/// Refuses a voice grant over every session when no session is named, because a voice session
/// names what it reaches and "every session" is not a list; refuses a result that reaches no
/// session at all; and refuses any session either grant does not cover. The answer is never empty.
fn resolve_sessions(
    requested: &CanonicalSet<SessionId>,
    standing: &Grant,
    device_grant: &Grant,
) -> Result<CanonicalSet<SessionId>> {
    use kr_protocol::grant::SessionSelector;

    let resolved = if requested.is_empty() {
        match (&standing.session_selector, &device_grant.session_selector) {
            (SessionSelector::These { session_ids }, _) => session_ids.clone(),
            // A voice grant over every session narrows to the device's own named sessions.
            (SessionSelector::Any, SessionSelector::These { session_ids }) => session_ids.clone(),
            (SessionSelector::Any, SessionSelector::Any) => {
                return Err(VoiceError::refused(
                    VoiceRefusal::SessionOutsideVoiceSession,
                    "name the sessions this voice session may reach; a voice grant over every \
                     session is not one a call can be bound to",
                ));
            }
            (SessionSelector::Any, SessionSelector::None) | (SessionSelector::None, _) => {
                CanonicalSet::from_iter([])
            }
        }
    } else {
        requested.clone()
    };
    if resolved.is_empty() {
        // Checked before the provider is asked, so a call is never created for a voice session
        // that could reach nothing.
        return Err(VoiceError::refused(
            VoiceRefusal::OutsideVoiceGrant,
            "this device's voice grant covers no session, so a voice session would reach none",
        ));
    }
    if let Some(outside) = resolved
        .iter()
        .find(|session_id| !standing.session_selector.admits(**session_id))
    {
        return Err(VoiceError::refused(
            VoiceRefusal::OutsideVoiceGrant,
            format!("this device's voice grant does not cover session {outside}"),
        ));
    }
    if let Some(outside) = resolved
        .iter()
        .find(|session_id| !device_grant.session_selector.admits(**session_id))
    {
        return Err(VoiceError::refused(
            VoiceRefusal::OutsideDeviceGrant,
            format!("this device's grant does not cover session {outside}"),
        ));
    }
    Ok(resolved)
}

/// The service's rate in the protocol's shape, when every figure in it can be shown.
fn protocol_rate(quote: &VoiceRateQuote) -> Option<VoiceRate> {
    if !quote.readable() {
        return None;
    }
    Some(VoiceRate {
        version: quote.version.clone(),
        minor_units_per_second: U64::new(quote.amount_per_second()?),
        minimum_seconds: quote.minimum_seconds,
        currency: quote.currency.clone(),
    })
}

/// The service's terms in the protocol's shape, in its own words.
fn managed_terms(terms: VoiceMetadata) -> Option<VoiceManagedTerms> {
    let rate = protocol_rate(&terms.rate)?;
    Some(VoiceManagedTerms {
        enabled: terms.enabled,
        model: terms.model,
        disclosure: terms.disclosure,
        admission_note: terms.admission_note,
        delegation_note: terms.delegation_note,
        alternatives: terms.alternatives,
        rate,
        maximum_session_seconds: terms.maximum_session_seconds,
        minimum_request_seconds: terms.minimum_request_seconds,
        heartbeat_seconds: terms.heartbeat_seconds,
        context_bytes: terms.context_bytes,
    })
}

/// A refusal's sentence as a person reads it on its own, with its first letter raised.
fn capitalised(sentence: &str) -> String {
    let mut characters = sentence.chars();
    characters.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(characters).collect()
    })
}

/// The device's grant with the narrower of the two history scopes.
///
/// Rights are intersected where each action is decided; history is intersected here, because the
/// selection is built from one scope and that scope has to be the narrower one. The lower bound
/// takes the later of the two, and a scope with no retained history at all wins outright.
///
/// Public because the host reads a session under this scope too: an effect that reads content
/// answers under the same bound the context path applies, or it becomes the way round it.
#[must_use]
pub fn narrower_history(
    device_grant: &kr_protocol::grant::Grant,
    voice_grant: &kr_protocol::grant::Grant,
) -> kr_protocol::grant::Grant {
    let mut narrowed = device_grant.clone();
    let device_bound = device_grant.history.lower_bound_ms.0.map(TimestampMs::get);
    let voice_bound = voice_grant.history.lower_bound_ms.0.map(TimestampMs::get);
    narrowed.history.lower_bound_ms = match (device_bound, voice_bound) {
        (Some(device), Some(voice)) => Nullable::some(TimestampMs::new(device.max(voice))),
        // Either scope seeing no retained history means the selection sees none.
        _ => Nullable::null(),
    };
    narrowed.history.include_live_screen =
        device_grant.history.include_live_screen && voice_grant.history.include_live_screen;
    narrowed
}

/// How far a provider's offset may fall outside this host's reading of the call's length.
///
/// One heartbeat interval. The offset is measured on the provider's clock and compared against
/// this host's, so a tolerance is needed; a tolerance longer than one heartbeat would admit an
/// identifier from a call that ended.
const TIMELINE_TOLERANCE_MS: u64 = 20_000;

/// A delegation's answer: what was read from it, when it was read, and what became of it.
fn answer(
    params: &VoiceDelegateParams,
    read: Option<(VoiceAction, Option<SessionId>)>,
    outcome: VoiceDelegationOutcome,
) -> VoiceDelegateResult {
    VoiceDelegateResult {
        delegation_id: params.delegation_id.clone(),
        action: Nullable(read.map(|(action, _)| action)),
        session_id: Nullable(read.and_then(|(_, session_id)| session_id)),
        outcome,
    }
}

/// Cuts a host result to what one bounded context request may carry.
///
/// Section 15 ¶9 bounds an append at 500 provider tokens, which the broker enforces as 500 UTF-8
/// bytes. A result the coordinator returns longer than that is a result the paired client could
/// not send, so it is cut here, on a character boundary, with the cut made visible.
fn bounded(summary: &str) -> String {
    if summary.len() <= VOICE_APPEND_BYTES {
        return summary.to_owned();
    }
    let ellipsis = '…';
    let room = VOICE_APPEND_BYTES - ellipsis.len_utf8();
    let mut end = room;
    while end > 0 && !summary.is_char_boundary(end) {
        end -= 1;
    }
    let mut cut = summary[..end].to_owned();
    cut.push(ellipsis);
    cut
}

/// A fresh 128-bit identity from the operating system's generator.
fn new_identity() -> Result<kr_protocol::scalars::Uuid> {
    let mut bytes = [0u8; 16];
    kr_crypto::random_bytes(&mut bytes)?;
    // Version 4, variant 1, as every identifier this product generates is.
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    Ok(kr_protocol::scalars::Uuid::from_bytes(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_result_is_cut_to_what_one_context_request_carries() {
        let short = "applied the diff";
        assert_eq!(bounded(short), short);
        let long = "é".repeat(400);
        let cut = bounded(&long);
        assert!(cut.len() <= VOICE_APPEND_BYTES);
        assert!(cut.ends_with('…'));
    }

    #[test]
    fn a_generated_identity_is_a_version_four_identifier() {
        let identity = new_identity().expect("an identity");
        let bytes = identity.as_bytes();
        assert_eq!(bytes[6] & 0xf0, 0x40);
        assert_eq!(bytes[8] & 0xc0, 0x80);
    }
}
