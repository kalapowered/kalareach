//! The host's voice service: the coordinator, its seams and the five methods.
//!
//! `kr-voice` holds the rules and this module holds the host. The division is deliberate: the
//! coordinator depends on the protocol, the client and the cryptography and never on this daemon,
//! so what reaches it is what this module passes in. That is what makes the data boundary in
//! `docs/voice/README.md` something a reader can check by reading three implementations rather
//! than the whole daemon. One rule is this module's own and sits beside the seams rather than in
//! one of them: [`VoiceModule::read_frame`] gives a context read only while privacy mode is in
//! the state the read began in, because the text a read carries from the description host leaves
//! with the answer and not with the read.
//!
//! | Seam | What this module gives it |
//! | --- | --- |
//! | `ContextSource` | Session facts, every item filtered at `Surface::VoiceContext` under a viewer scope built from the requesting device's grant |
//! | `VoiceAuthority` | The grant store this host already keeps, and the device record that holds the identity key a confirmation is checked against |
//! | `ActionSubmitter` | The host's own dispatch, which validates a spoken proposal exactly as a typed one |
//!
//! Nothing here reaches the managed broker with content. The broker client is used to read the terms
//! the service publishes, and to create and to end a call; selected context and host results go
//! back to the paired client, which is what sends them.

mod authority;
mod context;
mod credentials;
mod host;
mod host_call;
pub mod own_key_calls;
#[cfg(feature = "testing")]
pub mod own_key_hooks;
mod submit;
mod worker_half;

use std::sync::Arc;

use kr_protocol::envelope::{
    ControlFrame, MutationRequest, Outcome, ParamsValue, Request, Response,
};
use kr_protocol::error::{ErrorCode, ProtocolError};
use kr_protocol::ids::{ActionId, AuthorityRevision, DeviceId, EnvironmentId};
use kr_protocol::method::Method;
use kr_voice::Coordinator;
use kr_voice::broker::{ManagedVoiceBroker, ServiceHttp, VoiceProviderService};

pub use authority::GrantAuthority;
pub use context::{
    FilteredContext, SessionFacts, SessionSnapshot, filtered, snapshot_of, snapshot_with,
};
pub use credentials::{OwnKey, VoiceCredentials};
pub use host::{ControllerDispatch, ControllerFacts};
pub use host_call::{
    ContextSelected, DelegationKind, DelegationRecord, FINAL_STATUS_KEEP_MS, FINAL_STATUS_RECORDS,
    FinalStatus, HostCall, HostCalls, NoteSupport, SendSupport, performed_words,
};
pub use submit::{HostDispatch, ProposalSubmitter, method_for};
pub use worker_half::{
    AT_OR_BEFORE_PRIVACY_CHANGE, BEFORE_PRIVACY_CHANGE_OR_START, KeptOut, MAX_HISTORY_PARTS,
    PRIVACY_ON, WorkerHalf, approval, decisions, message, messages, question,
};

use crate::error::{ControllerError, Result};

/// Who is asking, as this host resolved the actor.
///
/// Section 23 gives four of the five voice methods `PairedDevice` ingress and gives `voice.grant`
/// both: a device changes its own voice grant, and the person at this machine changes a device's.
/// The distinction is here rather than inside the coordinator, because it is a fact about the
/// connection the request arrived on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VoiceActor {
    /// A paired device, acting as itself over its own authenticated connection.
    Device(DeviceId),
    /// The person at this machine, on the host's own socket.
    Owner,
}

impl VoiceActor {
    /// The device this actor acts as, when it is one.
    #[must_use]
    pub const fn device(self) -> Option<DeviceId> {
        match self {
            Self::Device(device_id) => Some(device_id),
            Self::Owner => None,
        }
    }
}

/// How many times a read of a session's context is made when privacy mode changes while it is
/// made. The first read is the one that is given unless privacy mode moved; each read after it is
/// made under the state then in force.
const CONTEXT_READS: usize = 3;

/// What a device is told when privacy mode changed, on or off, while its context was read or while
/// the answer waited to be written: no context was sent.
pub(crate) const CONTEXT_MOVED: &str =
    "privacy mode changed while the context was read, so none was sent; ask again";

/// The environment's voice service.
#[derive(Debug)]
pub struct VoiceModule {
    coordinator: Coordinator,
    /// Where the coordinator reads a session, which also says whether privacy mode moved while it
    /// did.
    facts: Arc<dyn SessionFacts>,
    /// The managed broker's origin the coordinator was built with, empty where there is none.
    ///
    /// Kept beside the coordinator so `kr doctor` reports the broker this service is actually
    /// naming to devices, rather than what some other record says it should be.
    broker_origin: String,
    /// The calls on the owner's own key that this host controls itself: the phone's heartbeats,
    /// its notes and the news it has not yet been told.
    host_calls: HostCalls,
    /// Whether the tick that watches those calls is running.
    ticking: std::sync::atomic::AtomicBool,
    /// The time the voice service's own tasks decide on. The daemon sets its settled clock.
    clock: Clock,
    /// The grant seam, kept for the testing fault on its revocations.
    #[cfg(feature = "testing")]
    authority: Arc<GrantAuthority>,
}

/// A source of the current time, in milliseconds since the epoch.
#[derive(Clone)]
pub struct Clock(Arc<dyn Fn() -> u64 + Send + Sync>);

impl Clock {
    /// A clock that reads `read`.
    pub fn new(read: impl Fn() -> u64 + Send + Sync + 'static) -> Self {
        Self(Arc::new(read))
    }

    /// The time now.
    #[must_use]
    pub fn now_ms(&self) -> u64 {
        (self.0)()
    }
}

impl std::fmt::Debug for Clock {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Clock")
    }
}

impl VoiceModule {
    /// Builds the service over this host's own stores and connections.
    ///
    /// `broker_origin` is the managed broker the configuration document's voice section names,
    /// which a started session's descriptor tells the device, and empty where it names none. It
    /// is a provider origin, so the daemon takes it from that document and never from the
    /// environment it inherited.
    #[must_use]
    pub fn new(
        facts: Arc<dyn SessionFacts>,
        authority: Arc<GrantAuthority>,
        dispatch: Arc<dyn HostDispatch>,
        provider: Option<Arc<dyn VoiceProviderService>>,
        host_device_id: DeviceId,
        environment_id: EnvironmentId,
        broker_origin: String,
    ) -> Self {
        let host_calls = HostCalls::new();
        #[cfg(feature = "testing")]
        let held_authority = Arc::clone(&authority);
        let coordinator = Coordinator::new(
            Arc::new(FilteredContext::new(Arc::clone(&facts))),
            authority,
            Arc::new(ProposalSubmitter::new(dispatch)),
            provider,
            host_device_id,
            environment_id,
            broker_origin.clone(),
        );
        // A call that is ending is told to the call object before its grant goes, so a phone that
        // asks afterwards learns why it ended.
        let ending = host_calls.clone();
        coordinator.on_call_end(Arc::new(move |voice_session_id, reason, now_ms| {
            ending.end(voice_session_id, reason, now_ms);
        }));
        Self {
            facts,
            coordinator,
            broker_origin,
            host_calls,
            ticking: std::sync::atomic::AtomicBool::new(false),
            clock: Clock::new(|| kr_ipc::now_ms().get()),
            #[cfg(feature = "testing")]
            authority: held_authority,
        }
    }

    /// Makes every revocation of a grant fail, or lets them through again: a call whose end the
    /// host cannot complete keeps running, as it does when the grant store fails.
    #[cfg(feature = "testing")]
    pub fn refuse_grant_revocations(&self, on: bool) {
        self.authority.refuse_revocations(on);
    }

    /// Replaces the clock the voice service's own tasks decide on.
    #[must_use]
    pub fn with_clock(mut self, clock: Clock) -> Self {
        self.clock = clock;
        self
    }

    /// Takes the one place for the tick that watches the calls the host controls itself. Says
    /// whether it was free; the caller that takes it runs the tick and gives the place back.
    pub fn claim_tick(&self) -> bool {
        self.ticking
            .compare_exchange(
                false,
                true,
                std::sync::atomic::Ordering::SeqCst,
                std::sync::atomic::Ordering::SeqCst,
            )
            .is_ok()
    }

    /// Gives the tick's place back.
    pub fn release_tick(&self) {
        self.ticking
            .store(false, std::sync::atomic::Ordering::SeqCst);
    }

    /// Whether the voice tick has something to watch: a call this host controls itself, or a
    /// session on the owner's own key whose provider may have closed the call under it.
    #[must_use]
    pub fn needs_tick(&self) -> bool {
        !self.host_calls.is_empty() || !self.coordinator.own_key_session_ids().is_empty()
    }

    /// The calls on the owner's own key that this host controls itself.
    #[must_use]
    pub const fn host_calls(&self) -> &HostCalls {
        &self.host_calls
    }

    /// One pass of the voice service's own tick, at `now_ms`.
    ///
    /// While the host holds a call on the owner's own key it ends the calls that are over at their
    /// deadline or that the provider closed, with or without an account or a host call, and
    /// begins the closure of each call whose phone has not been heard from for
    /// [`kr_protocol::voice_host::HOST_CLIENT_ABSENT_SECONDS`], as a stop would (the grant first,
    /// then the provider).
    pub async fn tick(&self, now_ms: u64) {
        for voice_session_id in self.host_calls.tick(now_ms).await {
            self.coordinator
                .end_call(
                    voice_session_id,
                    kr_protocol::voice_host::VoiceEndReason::Silence,
                    now_ms,
                )
                .await;
        }
        self.coordinator.end_calls_that_are_over(now_ms).await;
    }

    /// Ends every call the host controls itself, as a stop would (the grant first, then the
    /// provider), for `reason`.
    pub async fn end_host_calls(
        &self,
        reason: kr_protocol::voice_host::VoiceEndReason,
        now_ms: u64,
    ) {
        // The sessions the coordinator holds, not the host calls registered so far: a session
        // whose host call is not registered yet is ended too.
        for voice_session_id in self.coordinator.own_key_session_ids() {
            self.coordinator
                .end_call(voice_session_id, reason, now_ms)
                .await;
        }
    }

    /// Has the service say `sentence` where it has no voice service, in place of the sentence of
    /// a host that selected none.
    #[must_use]
    pub fn with_closed_because(mut self, sentence: String) -> Self {
        self.coordinator = self.coordinator.with_closed_because(sentence);
        self
    }

    /// The managed broker's origin this service names to a device whose voice session starts,
    /// or an empty string where it names none.
    #[must_use]
    pub fn broker_origin(&self) -> &str {
        &self.broker_origin
    }

    /// Builds the managed broker client for the origin the configuration document names,
    /// presenting the account token `tokens` holds for it. `continuous` is the clock a start's
    /// send limit is read on: the daemon's own, so that the limit the admission sets and the check
    /// before the write count from one anchor.
    ///
    /// # Errors
    ///
    /// Returns why the broker client refuses the origin. The caller reports it and attaches no
    /// provider, so that the host still starts.
    pub fn managed_provider(
        origin: &str,
        http: Arc<dyn ServiceHttp>,
        tokens: Arc<dyn kr_client::services::AccountTokenSource>,
        continuous: Arc<dyn kr_transport::clock::ContinuousClock>,
    ) -> std::result::Result<Arc<dyn VoiceProviderService>, kr_client::ClientError> {
        Ok(Arc::new(
            ManagedVoiceBroker::new(origin, http, tokens)?.with_continuous_clock(continuous),
        ))
    }

    /// Replaces the provider this service brokers through.
    ///
    /// A caller with a provider of its own, a backend of the person's own or a stand-in, builds the
    /// service with it here. Nothing above the seam knows which one answered.
    #[must_use]
    pub fn with_provider(mut self, provider: Option<Arc<dyn VoiceProviderService>>) -> Self {
        self.coordinator = self.coordinator.with_provider(provider);
        self
    }

    /// Attaches a provider to the service this host has already registered.
    ///
    /// The daemon builds the managed broker itself when its configuration document names one, so
    /// this is for a provider that document cannot name: a backend of the person's own, or a
    /// stand-in. Until a provider is attached this host brokers no managed call, which is a
    /// complete host and says so.
    #[cfg(any(test, feature = "testing"))]
    pub fn attach_provider(&self, provider: Option<Arc<dyn VoiceProviderService>>) {
        self.coordinator.attach_provider(provider);
    }

    /// The coordinator, for a caller that needs it directly.
    ///
    /// A context read made through it carries no hold against privacy mode being enabled while it
    /// is made: the daemon's own reads go through [`Self::read_frame`].
    #[must_use]
    pub const fn coordinator(&self) -> &Coordinator {
        &self.coordinator
    }

    /// Returns true when this service serves `method`.
    #[must_use]
    pub const fn serves(method: Method) -> bool {
        matches!(
            method,
            Method::VoiceStart
                | Method::VoiceStop
                | Method::VoiceGrant
                | Method::VoiceDelegate
                | Method::VoiceContext
                | Method::VoicePrepare
                | Method::VoiceControl
                | Method::VoiceContextSend
        )
    }

    /// Checks that a voice mutation's envelope and its parameters name the same subject.
    ///
    /// A voice session belongs to this host rather than to one terminal session, so a voice
    /// mutation names the environment. The session a delegation acts on is read by the coordinator
    /// from the words in the parameters, and checked against what the voice session may reach.
    ///
    /// # Errors
    ///
    /// Returns an error when the envelope names a session, or the parameters are not the shape the
    /// method declares.
    pub fn check_subject(method: Method, mutation: &MutationRequest) -> Result<()> {
        if mutation.target.session_id.as_ref().is_some() {
            return Err(ControllerError::InvalidArgument(
                "a voice session belongs to this host, not to one terminal session".to_owned(),
            ));
        }
        match method {
            Method::VoiceStart => {
                let _: kr_protocol::voice::VoiceStartParams = parse(&mutation.params)?;
            }
            Method::VoiceStop => {
                let _: kr_protocol::voice::VoiceStopParams = parse(&mutation.params)?;
            }
            Method::VoiceGrant => {
                let _: kr_protocol::voice::VoiceGrantParams = parse(&mutation.params)?;
            }
            Method::VoiceDelegate => {
                let _: kr_protocol::voice::VoiceDelegateParams = parse(&mutation.params)?;
            }
            Method::VoiceControl => {
                let _: kr_protocol::voice_host::VoiceControlParams = parse(&mutation.params)?;
            }
            Method::VoiceContextSend => {
                let _: kr_protocol::voice_host::VoiceContextSendParams = parse(&mutation.params)?;
            }
            _ => {
                return Err(ControllerError::InvalidArgument(format!(
                    "{} is not a voice mutation",
                    method.as_str()
                )));
            }
        }
        Ok(())
    }

    /// Answers one of the two voice reads.
    ///
    /// `voice.prepare` describes a call before one exists and creates nothing; `voice.context`
    /// selects what a running call may be told. Both are this device's, under its own grants.
    pub async fn read_frame(&self, device_id: DeviceId, request: &Request) -> ControlFrame {
        let outcome = async {
            match request.method.method() {
                Some(Method::VoicePrepare) => {
                    let params: kr_protocol::voice::VoicePrepareParams = parse(&request.params)?;
                    value(
                        &self
                            .coordinator
                            .prepare(device_id, &params)
                            .await
                            .map_err(voice_error)?,
                    )
                }
                Some(Method::VoiceContext) => {
                    let params: kr_protocol::voice::VoiceContextParams = parse(&request.params)?;
                    value(&self.context_unmoved(device_id, &params).await?)
                }
                _ => Err(ControllerError::InvalidArgument(format!(
                    "{} is not a voice read",
                    request.method.as_str()
                ))),
            }
        }
        .await;
        frame(request.request_id, outcome)
    }

    /// Reads what a running call may be told of a session, and answers only with a reading that
    /// privacy mode did not move under.
    ///
    /// The context carries what a model wrote of the session and what the description host
    /// observed, and privacy mode removes both when it is enabled. A reading is made after the
    /// state is noted, and it is given only if privacy mode is still in that state when it ends:
    /// otherwise it is made again, under the state now in force, which carries neither while
    /// privacy mode is on. A device's answer is checked when the read ends and again where the
    /// frame is written, which holds the privacy state the read began under, whether privacy mode
    /// was on or off then: a state that has changed in any way by then, an off and an on again
    /// among them, replaces a successful context answer with the same refusal ([`CONTEXT_MOVED`]);
    /// a refusal the read gave is written as it is. Once the writer has begun a write attempt, a
    /// change can end the connection instead. An answer the privacy
    /// state keeps moving under is refused for the device to ask again.
    async fn context_unmoved(
        &self,
        device_id: DeviceId,
        params: &kr_protocol::voice::VoiceContextParams,
    ) -> Result<kr_protocol::voice::VoiceContextResult> {
        for _ in 0..CONTEXT_READS {
            let decided = self.facts.privacy();
            let read = self
                .coordinator
                .context(device_id, params)
                .await
                .map_err(voice_error)?;
            if self.facts.unmoved(decided) {
                return Ok(read);
            }
        }
        Err(ControllerError::Refused {
            code: ErrorCode::ResourceUnavailable,
            detail: CONTEXT_MOVED.to_owned(),
        })
    }

    /// Answers one of the four voice mutations.
    ///
    /// # Errors
    ///
    /// Returns the refusal the caller is given. The caller of this is the one that claims a voice
    /// change and retains what it produced, so this performs the effect once for that claim. A
    /// delegation is claimed like the others, and the coordinator spends the delegation's own
    /// identifier as well, so the same delegation under another action is not a second action.
    pub async fn answer(
        self: &Arc<Self>,
        actor: VoiceActor,
        mutation: &MutationRequest,
        method: Method,
        authority_revision: AuthorityRevision,
        now_ms: u64,
        admission: &Arc<dyn kr_voice::Admission>,
    ) -> Result<ParamsValue> {
        self.dispatch(
            actor,
            mutation,
            method,
            authority_revision,
            now_ms,
            admission,
        )
        .await
    }

    /// Answers a delegation this host has already answered, once more, from what stands now.
    ///
    /// The caller has found the delegation's retained answer and decided that the action is a read
    /// of this host's own state, which can be read again ([`Coordinator::restate`]).
    ///
    /// # Errors
    ///
    /// Returns the refusal the checks give: the call has ended, or the authority it ran under no
    /// longer carries the action.
    pub async fn answer_again(
        &self,
        device_id: DeviceId,
        mutation: &MutationRequest,
        kept: &kr_protocol::voice::VoiceDelegateResult,
        now_ms: u64,
    ) -> Result<ParamsValue> {
        let params: kr_protocol::voice::VoiceDelegateParams = parse(&mutation.params)?;
        value(
            &self
                .coordinator
                .restate(device_id, mutation.action_id, &params, kept, now_ms)
                .await
                .map_err(voice_error)?,
        )
    }

    /// Takes a call the host controls itself into the registry that answers its heartbeats.
    fn hold_a_host_call(
        &self,
        device_id: DeviceId,
        started: &kr_protocol::voice::VoiceStartResult,
    ) {
        use kr_protocol::voice::{VoiceSessionControl, VoiceStartOutcome};
        let VoiceStartOutcome::Started { session } = &started.outcome else {
            return;
        };
        if !matches!(session.control, VoiceSessionControl::Host { .. }) {
            return;
        }
        // The coordinator refuses a start whose provider has no side channel for the call, so a
        // host call that was started has one.
        if let Ok(target) = self
            .coordinator
            .host_call_target(device_id, session.voice_session_id)
        {
            self.host_calls.register(
                session.voice_session_id,
                device_id,
                target.started_at_ms,
                target.closes_at_ms,
                target.control,
            );
        }
    }

    /// Answers `voice.control` for a call the host controls itself.
    async fn control(
        &self,
        device_id: DeviceId,
        action_id: ActionId,
        params: &kr_protocol::voice_host::VoiceControlParams,
        now_ms: u64,
    ) -> kr_protocol::voice_host::VoiceControlAnswer {
        use kr_protocol::voice_host::{VoiceControlAnswer, VoiceControlArm};
        let call = match self
            .host_calls
            .of_device(params.voice_session_id, device_id)
        {
            Ok(call) => call,
            // A call that ended answers a heartbeat from its final status; everything else about
            // it is over.
            Err(reason) => {
                return match params.arm {
                    VoiceControlArm::Heartbeat { after_seq } => self.host_calls.heartbeat(
                        params.voice_session_id,
                        device_id,
                        after_seq.get(),
                        now_ms,
                    ),
                    _ => VoiceControlAnswer::Refused { reason },
                };
            }
        };
        match &params.arm {
            VoiceControlArm::Heartbeat { after_seq } => {
                call.phone_is_back(now_ms).await;
                self.host_calls.heartbeat(
                    params.voice_session_id,
                    device_id,
                    after_seq.get(),
                    now_ms,
                )
            }
            VoiceControlArm::Mute { muted } => call.mute(action_id, *muted, now_ms).await,
            VoiceControlArm::Note {
                note,
                delegation_id,
            } => {
                let support = ReadAgain {
                    coordinator: &self.coordinator,
                    facts: &*self.facts,
                    decided: self.facts.privacy(),
                    device_id,
                    clock: &self.clock,
                };
                call.note(
                    action_id,
                    *note,
                    delegation_id.0.as_ref().map(|id| id.as_str()),
                    &support,
                    now_ms,
                )
                .await
            }
            VoiceControlArm::Heard { delegation_id } => {
                call.heard(delegation_id.as_str(), now_ms).await
            }
        }
    }

    /// Answers `voice.context.send`: the selection goes to the model in paced appends, by the call
    /// object's own sender.
    async fn context_send(
        self: &Arc<Self>,
        device_id: DeviceId,
        action_id: ActionId,
        params: &kr_protocol::voice_host::VoiceContextSendParams,
        now_ms: u64,
    ) -> kr_protocol::voice_host::VoiceContextSendResult {
        use kr_protocol::voice_host::VoiceContextSendResult;
        match self
            .host_calls
            .of_device(params.voice_session_id, device_id)
        {
            Ok(call) => {
                let support = Arc::new(ModuleSend {
                    module: Arc::clone(self),
                    device_id,
                });
                call.send_context(action_id, params.clone(), support, now_ms)
                    .await
            }
            Err(reason) => VoiceContextSendResult::Refused { reason },
        }
    }

    async fn dispatch(
        self: &Arc<Self>,
        actor: VoiceActor,
        mutation: &MutationRequest,
        method: Method,
        authority_revision: AuthorityRevision,
        now_ms: u64,
        admission: &Arc<dyn kr_voice::Admission>,
    ) -> Result<ParamsValue> {
        let action_id: ActionId = mutation.action_id;
        let device_of = |actor: VoiceActor| {
            actor
                .device()
                .ok_or_else(|| ControllerError::PermissionDenied {
                    detail: "this voice method is reachable from a paired device".to_owned(),
                })
        };
        match method {
            Method::VoiceGrant => {
                let params: kr_protocol::voice::VoiceGrantParams = parse(&mutation.params)?;
                // Three cases, which are the registry's own two conditions. A device changes its
                // own voice grant, which is the resource owner acting on its own subject. The
                // person at this machine changes any device's, which is what the host's own socket
                // is. A device changing another device's needs host management, and this host does
                // not yet resolve that right for a device, so it is refused rather than guessed
                // at.
                if let Some(device_id) = actor.device()
                    && params.device_id != device_id
                {
                    return Err(ControllerError::PermissionDenied {
                        detail: "a device changes its own voice grant; changing another device's \
                                 needs host-management authority"
                            .to_owned(),
                    });
                }
                value(
                    &self
                        .coordinator
                        .grant(&params, authority_revision, now_ms, &**admission)
                        .await
                        .map_err(voice_error)?,
                )
            }
            Method::VoiceStart => {
                let params: kr_protocol::voice::VoiceStartParams = parse(&mutation.params)?;
                let device_id = device_of(actor)?;
                let started = self
                    .coordinator
                    .start(
                        device_id,
                        mutation.action_id,
                        &params,
                        authority_revision,
                        now_ms,
                        &**admission,
                    )
                    .await
                    .map_err(voice_error)?;
                self.hold_a_host_call(device_id, &started);
                value(&started)
            }
            Method::VoiceStop => {
                let params: kr_protocol::voice::VoiceStopParams = parse(&mutation.params)?;
                value(
                    &self
                        .coordinator
                        .stop(device_of(actor)?, &params, now_ms)
                        .await
                        .map_err(stop_error)?,
                )
            }
            Method::VoiceDelegate => {
                let params: kr_protocol::voice::VoiceDelegateParams = parse(&mutation.params)?;
                let device_id = device_of(actor)?;
                // A call the host controls itself is one whose side channel heard what the model
                // said: an identifier it never heard is not a delegation of this call.
                // A session on the owner's key whose host call is gone has nothing the provider
                // could have announced to: it is refused as an unannounced delegation is.
                let heard = match self
                    .host_calls
                    .of_device(params.voice_session_id, device_id)
                {
                    Ok(call) => call.announced(params.delegation_id.as_str()).await,
                    Err(_) => !self
                        .coordinator
                        .own_key_session_ids()
                        .contains(&params.voice_session_id),
                };
                if !heard {
                    return Err(voice_error(kr_voice::VoiceError::refused(
                        kr_protocol::voice::VoiceRefusal::UnannouncedDelegation,
                        "the provider never announced that delegation to this call",
                    )));
                }
                let answered = self
                    .coordinator
                    .delegate(device_id, action_id, &params, now_ms, admission)
                    .await
                    .map_err(voice_error)?;
                // What a note about this delegation's outcome is checked against, for a call the
                // host controls itself.
                if let Ok(call) = self
                    .host_calls
                    .of_device(params.voice_session_id, device_id)
                {
                    call.record_delegation(
                        params.delegation_id.as_str(),
                        DelegationRecord {
                            delegate_action_id: action_id,
                            params: params.clone(),
                            kept: answered.clone(),
                        },
                    );
                }
                value(&answered)
            }
            Method::VoiceControl => {
                let params: kr_protocol::voice_host::VoiceControlParams = parse(&mutation.params)?;
                value(
                    &self
                        .control(device_of(actor)?, action_id, &params, now_ms)
                        .await,
                )
            }
            Method::VoiceContextSend => {
                let params: kr_protocol::voice_host::VoiceContextSendParams =
                    parse(&mutation.params)?;
                value(
                    &self
                        .context_send(device_of(actor)?, action_id, &params, now_ms)
                        .await,
                )
            }
            _ => Err(ControllerError::InvalidArgument(format!(
                "{} is not a voice mutation",
                method.as_str()
            ))),
        }
    }
}

/// What a note about a performed delegation reads again: the coordinator's own re-read, under the
/// grants, the history bound and privacy mode as they stand now.
struct ReadAgain<'a> {
    coordinator: &'a Coordinator,
    facts: &'a dyn SessionFacts,
    /// Privacy mode as it stood when the note's request began; a read that privacy mode moved under
    /// is not given.
    decided: crate::privacy::Published,
    device_id: DeviceId,
    /// Read when each check is made, so a wait before it does not leave it on the time the note
    /// arrived at.
    clock: &'a Clock,
}

/// Whether a receipt's action is a session read, the one kind that a repeat or a note reads
/// again. Every other receipt goes back as it was kept, because an effect is never performed
/// again and a closed or sent thing is not proposed again.
pub(crate) fn rereads(kept: &kr_protocol::voice::VoiceDelegateResult) -> bool {
    kept.action
        .0
        .is_some_and(|action| method_for(action) == Some(Method::SessionRead))
}

/// What the host tells a device when the read behind a note failed, by what failed: a grant or the
/// history bound that no longer allows it is `outside_grant`, and a host that could not say is
/// `not_ready`, which keeps the note owed.
fn refusal_of_the_read(error: &kr_voice::VoiceError) -> kr_protocol::voice_host::VoiceHostRefusal {
    use kr_protocol::voice_host::VoiceHostRefusal;
    match error {
        kr_voice::VoiceError::Refused { .. } => VoiceHostRefusal::OutsideGrant,
        _ => VoiceHostRefusal::NotReady,
    }
}

impl NoteSupport for ReadAgain<'_> {
    fn now_ms(&self) -> u64 {
        self.clock.now_ms()
    }

    fn fresh_summary<'a>(
        &'a self,
        record: &'a DelegationRecord,
    ) -> kr_client::services::host_call::HostFuture<
        'a,
        std::result::Result<String, kr_protocol::voice_host::VoiceHostRefusal>,
    > {
        use kr_protocol::voice_host::VoiceHostRefusal;
        Box::pin(async move {
            // A completed write is told in the receipt's own words: it is not proposed again, and
            // a confirmed close is not asked to be confirmed a second time.
            if record.kept.action.0.is_some() && !rereads(&record.kept) {
                if !self.facts.unmoved(self.decided) {
                    return Err(VoiceHostRefusal::Privacy);
                }
                return match &record.kept.outcome {
                    kr_protocol::voice::VoiceDelegationOutcome::Performed { summary, .. } => {
                        Ok(summary.clone())
                    }
                    // A write that was not performed has no words of its own to be told again.
                    _ => Err(VoiceHostRefusal::NotSupportedByRecord),
                };
            }
            let again = self
                .coordinator
                .restate(
                    self.device_id,
                    record.delegate_action_id,
                    &record.params,
                    &record.kept,
                    self.clock.now_ms(),
                )
                .await
                .map_err(|error| refusal_of_the_read(&error))?;
            // Privacy mode removes what a model wrote and what the host observed: a read it moved
            // under is not given.
            if !self.facts.unmoved(self.decided) {
                return Err(VoiceHostRefusal::Privacy);
            }
            match again.outcome {
                kr_protocol::voice::VoiceDelegationOutcome::Performed { summary, .. } => {
                    Ok(summary)
                }
                _ => Err(VoiceHostRefusal::OutsideGrant),
            }
        })
    }

    fn allowed_now<'a>(
        &'a self,
        record: &'a DelegationRecord,
    ) -> kr_client::services::host_call::HostFuture<
        'a,
        std::result::Result<(), kr_protocol::voice_host::VoiceHostRefusal>,
    > {
        use kr_protocol::voice_host::VoiceHostRefusal;
        Box::pin(async move {
            if record.kept.action.0.is_none() || rereads(&record.kept) {
                self.coordinator
                    .allows_restate(
                        self.device_id,
                        record.delegate_action_id,
                        &record.params,
                        &record.kept,
                        self.clock.now_ms(),
                    )
                    .await
                    .map_err(|error| refusal_of_the_read(&error))?;
            }
            if self.facts.unmoved(self.decided) {
                Ok(())
            } else {
                Err(VoiceHostRefusal::Privacy)
            }
        })
    }
}

/// What a call's context sender reads of this host: the coordinator's selection and its checks, and
/// privacy mode, under the device that owns the call.
struct ModuleSend {
    module: Arc<VoiceModule>,
    device_id: DeviceId,
}

/// The stop a failed check of a running send is.
fn stop_of_the_check(error: &kr_voice::VoiceError) -> kr_protocol::voice_host::VoiceContextStop {
    use kr_protocol::voice::VoiceRefusal;
    use kr_protocol::voice_host::VoiceContextStop;
    match error.reason() {
        // The call is gone: what ended it is told as the call's own end.
        Some(VoiceRefusal::UnknownVoiceSession) => VoiceContextStop::Stop,
        _ => VoiceContextStop::Grant,
    }
}

impl SendSupport for ModuleSend {
    fn now_ms(&self) -> u64 {
        self.module.clock.now_ms()
    }

    fn select<'a>(
        &'a self,
        params: &'a kr_protocol::voice_host::VoiceContextSendParams,
    ) -> kr_client::services::host_call::HostFuture<
        'a,
        std::result::Result<ContextSelected, kr_protocol::voice_host::VoiceHostRefusal>,
    > {
        use kr_protocol::voice_host::VoiceHostRefusal;
        Box::pin(async move {
            let read = kr_protocol::voice::VoiceContextParams {
                voice_session_id: params.voice_session_id,
                session_id: params.session_id,
                selected: params.selected.clone(),
                delegation_id: params.delegation_id.clone(),
            };
            // The same rule as `voice.context`: a reading that privacy mode moved under is made
            // again, and given up on when it keeps moving.
            for _ in 0..CONTEXT_READS {
                let decided = self.module.facts.privacy();
                let lower_bound_ms = self
                    .module
                    .coordinator
                    .context_allowed(self.device_id, params.voice_session_id, params.session_id)
                    .map_err(|error| refusal_of_the_read(&error))?;
                let result = self
                    .module
                    .coordinator
                    .context(self.device_id, &read)
                    .await
                    .map_err(|error| refusal_of_the_read(&error))?;
                if self.module.facts.unmoved(decided) {
                    return Ok(ContextSelected {
                        selection: result.selection,
                        lower_bound_ms,
                        decided,
                    });
                }
            }
            Err(VoiceHostRefusal::Privacy)
        })
    }

    fn still_allowed<'a>(
        &'a self,
        params: &'a kr_protocol::voice_host::VoiceContextSendParams,
        selected: &'a ContextSelected,
    ) -> kr_client::services::host_call::HostFuture<
        'a,
        std::result::Result<(), kr_protocol::voice_host::VoiceContextStop>,
    > {
        use kr_protocol::voice_host::VoiceContextStop;
        Box::pin(async move {
            let bound = self
                .module
                .coordinator
                .context_allowed(self.device_id, params.voice_session_id, params.session_id)
                .map_err(|error| stop_of_the_check(&error))?;
            // A bound that moved later hides history the selection already holds.
            if bound.unwrap_or(0) > selected.lower_bound_ms.unwrap_or(0) {
                return Err(VoiceContextStop::History);
            }
            if !self.module.facts.unmoved(selected.decided) {
                return Err(VoiceContextStop::Privacy);
            }
            Ok(())
        })
    }
}

/// Reads one request's parameters.
fn parse<T: kr_protocol::wire::WireMessage>(params: &ParamsValue) -> Result<T> {
    params
        .to_typed()
        .map_err(|error| ControllerError::InvalidArgument(error.to_string()))
}

/// Writes one result.
fn value<T: serde::Serialize>(result: &T) -> Result<ParamsValue> {
    ParamsValue::from_typed(result)
        .map_err(|error| ControllerError::InvalidArgument(error.to_string()))
}

/// The daemon error one coordinator refusal becomes.
fn voice_error(error: kr_voice::VoiceError) -> ControllerError {
    let protocol = error.to_protocol_error();
    match protocol.code {
        ErrorCode::PermissionDenied => ControllerError::PermissionDenied {
            detail: protocol.message,
        },
        ErrorCode::InvalidArgument => ControllerError::InvalidArgument(protocol.message),
        ErrorCode::HostNotConfigured => ControllerError::NotConfigured(protocol.message),
        _ => ControllerError::Refused {
            code: protocol.code,
            detail: protocol.message,
        },
    }
}

/// The daemon error a refused stop becomes.
///
/// A voice session this host holds no record of (it ended, the host started again, or it is
/// another device's) is refused as an unknown session: a device that could not finish revoking its
/// call's grant asks again when it reaches this host, and that answer tells it there is nothing
/// left there to stop. It says nothing of a grant or of the fence this host owes its workers, which
/// this host keeps to itself. Every other refusal keeps its code, because none of them says the
/// grant is gone: the door answers `PERMISSION_DENIED` before it looks at the call.
fn stop_error(error: kr_voice::VoiceError) -> ControllerError {
    if error.reason() == Some(kr_protocol::voice::VoiceRefusal::UnknownVoiceSession) {
        return ControllerError::Refused {
            code: ErrorCode::UnknownSession,
            detail: error.to_protocol_error().message,
        };
    }
    voice_error(error)
}

/// The frame one answer becomes.
fn frame(request_id: kr_protocol::ids::RequestId, outcome: Result<ParamsValue>) -> ControlFrame {
    ControlFrame::Response(Response {
        request_id,
        outcome: match outcome {
            Ok(value) => Outcome::Ok(value),
            Err(error) => Outcome::Error(ProtocolError::new(error.code(), error.to_string())),
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use kr_client::services::ServiceHeader;
    use kr_protocol::hostinfo::configuration::{self, ConfigurationDocument};
    use kr_protocol::scalars::Nullable;

    /// A performed note's re-read that failed is told by what failed: a refusal of a grant or of the
    /// history bound is `outside_grant`, and a host that could not say is `not_ready`, which keeps
    /// the note owed.
    #[test]
    fn a_re_read_that_failed_is_told_by_what_failed() {
        use kr_protocol::voice::VoiceRefusal;
        use kr_protocol::voice_host::VoiceHostRefusal;
        for reason in [
            VoiceRefusal::OutsideVoiceGrant,
            VoiceRefusal::OutsideDeviceGrant,
            VoiceRefusal::SessionOutsideVoiceSession,
            VoiceRefusal::UnknownVoiceSession,
        ] {
            assert_eq!(
                refusal_of_the_read(&kr_voice::VoiceError::refused(reason, "refused")),
                VoiceHostRefusal::OutsideGrant,
                "{reason:?}"
            );
        }
        for error in [
            kr_voice::VoiceError::InvalidArgument("only a read is answered again".to_owned()),
            kr_voice::VoiceError::NotConfigured("no voice service".to_owned()),
            kr_voice::VoiceError::Host(ProtocolError::new(
                ErrorCode::ResourceUnavailable,
                "the host could not say",
            )),
        ] {
            assert_eq!(
                refusal_of_the_read(&error),
                VoiceHostRefusal::NotReady,
                "{error}"
            );
        }
    }

    /// An exchange that is never made: building a broker client does not reach the network.
    #[derive(Debug)]
    struct NoExchange;

    impl ServiceHttp for NoExchange {
        fn post_json<'a>(
            &'a self,
            _url: &'a str,
            _body: &'a [u8],
            _headers: &'a [ServiceHeader<'a>],
        ) -> kr_client::services::ServiceFuture<'a, kr_voice::broker::ServiceHttpAnswer> {
            Box::pin(std::future::pending())
        }
    }

    /// A token source that is never asked: building a broker client presents no token.
    #[derive(Debug)]
    struct NoToken;

    impl kr_client::services::AccountTokenSource for NoToken {
        fn token<'a>(
            &'a self,
            _scope: &'a str,
        ) -> kr_client::services::ServiceFuture<'a, kr_client::services::AccountToken> {
            Box::pin(std::future::pending())
        }
    }

    /// KR-REQ-26.14: a broker origin the configuration document accepts is one the managed broker
    /// accepts, so a device is never handed an origin its own client would refuse.
    ///
    /// The origins the document refuses are here too, so a rule loosened on one side and not the
    /// other fails this.
    #[test]
    fn every_broker_origin_the_document_accepts_is_one_the_broker_accepts() {
        let corpus = [
            "https://voice.example.com",
            "https://voice.example.com:8443",
            "http://127.0.0.1:8080",
            "http://[::1]:8080",
            "https://[2001:db8::1]",
            "https://voice.example:0443",
            "http://127.1",
            "http://[0:0:0:0:0:0:0:1]",
            "https://a1.be",
            "https://Voice.example.com",
            "https://voice.example.com/",
            "https://xn--zz.example",
            "http://voice.example.com",
        ];
        let mut accepted = 0;
        for origin in corpus {
            let mut document = ConfigurationDocument::empty();
            document.voice.broker_origin = Nullable::some(origin.to_owned());
            if configuration::validate(&document).is_err() {
                continue;
            }
            accepted += 1;
            assert!(
                VoiceModule::managed_provider(
                    origin,
                    Arc::new(NoExchange),
                    Arc::new(NoToken),
                    Arc::new(kr_transport::clock::SystemContinuousClock::new()),
                )
                .is_ok(),
                "{origin} validated and the managed broker refused it"
            );
            assert!(
                kr_protocol::service::GatewayOrigin::new(origin).is_ok(),
                "{origin} validated and the transport that reaches it refused it"
            );
        }
        assert_eq!(
            accepted, 5,
            "the first five origins are the ones the schema accepts"
        );
    }

    /// What the stand-ins below were asked, which the cases below read.
    static ASKED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

    fn asked_so_far() -> usize {
        ASKED.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn asked() -> kr_voice::VoiceError {
        ASKED.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        kr_voice::VoiceError::NotConfigured("the case's stand-in answers nothing".to_owned())
    }

    /// An authority that answers no question and counts each one asked.
    #[derive(Debug)]
    struct AuthorityAskedNothing;

    impl kr_voice::seams::VoiceAuthority for AuthorityAskedNothing {
        fn device_grant(
            &self,
            _device_id: DeviceId,
            _session_id: Option<kr_protocol::ids::SessionId>,
        ) -> kr_voice::Result<Option<kr_protocol::grant::Grant>> {
            Err(asked())
        }

        fn holds_host_management(&self, _device_id: DeviceId) -> kr_voice::Result<bool> {
            Err(asked())
        }

        fn grant(
            &self,
            _grant_id: kr_protocol::ids::GrantId,
        ) -> kr_voice::Result<Option<kr_protocol::grant::Grant>> {
            Err(asked())
        }

        fn standing_voice_grant(
            &self,
            _device_id: DeviceId,
        ) -> kr_voice::Result<Option<kr_protocol::grant::Grant>> {
            Err(asked())
        }

        fn issue(
            &self,
            _plan: &kr_voice::grant::VoiceGrantPlan,
            _admission: &dyn kr_voice::Admission,
        ) -> kr_voice::Result<kr_protocol::grant::Grant> {
            Err(asked())
        }

        fn replace(
            &self,
            _replaced: kr_protocol::ids::GrantId,
            _plan: &kr_voice::grant::VoiceGrantPlan,
            _now_ms: u64,
            _admission: &dyn kr_voice::Admission,
        ) -> kr_voice::Result<kr_voice::seams::Replaced> {
            Err(asked())
        }

        fn revoke(
            &self,
            _grant_id: kr_protocol::ids::GrantId,
            _now_ms: u64,
            _admission: &dyn kr_voice::Admission,
        ) -> kr_voice::Result<kr_voice::seams::Revoked> {
            Err(asked())
        }

        fn device_identity_key(
            &self,
            _device_id: DeviceId,
        ) -> kr_voice::Result<Option<kr_protocol::scalars::AuthorisationKey>> {
            Err(asked())
        }

        fn spend_delegation(
            &self,
            _device_id: DeviceId,
            _delegation_id: &kr_protocol::voice::VoiceDelegationId,
            _action_id: ActionId,
            _now_ms: u64,
        ) -> kr_voice::Result<bool> {
            Err(asked())
        }

        fn release_delegation(
            &self,
            _device_id: DeviceId,
            _delegation_id: &kr_protocol::voice::VoiceDelegationId,
            _action_id: ActionId,
        ) -> kr_voice::Result<()> {
            Err(asked())
        }
    }

    /// Session facts that answer no question but one: whether privacy mode moved.
    #[derive(Debug)]
    struct FactsAskedNothing {
        unmoved: bool,
    }

    impl crate::voice::SessionFacts for FactsAskedNothing {
        fn snapshot<'a>(
            &'a self,
            _session_id: kr_protocol::ids::SessionId,
        ) -> kr_voice::seams::VoiceFuture<'a, crate::voice::SessionSnapshot> {
            Box::pin(async { Err(asked()) })
        }

        fn approval_digest<'a>(
            &'a self,
            _session_id: kr_protocol::ids::SessionId,
            _approval_request_id: &'a kr_protocol::ids::ApprovalRequestId,
        ) -> kr_voice::seams::VoiceFuture<'a, Option<kr_protocol::scalars::Digest256>> {
            Box::pin(async { Err(asked()) })
        }

        fn display_number<'a>(
            &'a self,
            _session_id: kr_protocol::ids::SessionId,
        ) -> kr_voice::seams::VoiceFuture<'a, Option<u64>> {
            Box::pin(async { Err(asked()) })
        }

        fn privacy(&self) -> crate::privacy::Published {
            crate::privacy::Published::default()
        }

        fn unmoved(&self, _decided: crate::privacy::Published) -> bool {
            self.unmoved
        }
    }

    /// A context source that answers no question and counts each one asked.
    #[derive(Debug)]
    struct ContextAskedNothing;

    impl kr_voice::seams::ContextSource for ContextAskedNothing {
        fn gather<'a>(
            &'a self,
            _request: &'a kr_voice::seams::ContextRequest,
        ) -> kr_voice::seams::VoiceFuture<'a, kr_voice::seams::GatheredContext> {
            Box::pin(async { Err(asked()) })
        }

        fn approval_details<'a>(
            &'a self,
            _session_id: kr_protocol::ids::SessionId,
            _approval_request_id: &'a kr_protocol::ids::ApprovalRequestId,
        ) -> kr_voice::seams::VoiceFuture<'a, Option<kr_protocol::scalars::Digest256>> {
            Box::pin(async { Err(asked()) })
        }

        fn display_numbers<'a>(
            &'a self,
            _sessions: &'a [kr_protocol::ids::SessionId],
        ) -> kr_voice::seams::VoiceFuture<'a, Vec<(kr_protocol::ids::SessionId, u64)>> {
            Box::pin(async { Err(asked()) })
        }
    }

    /// A submitter that performs nothing and counts each proposal.
    #[derive(Debug)]
    struct SubmitterAskedNothing;

    impl kr_voice::seams::ActionSubmitter for SubmitterAskedNothing {
        fn submit<'a>(
            &'a self,
            _proposal: &'a kr_voice::Proposal,
            _admission: &'a Arc<dyn kr_voice::Admission>,
        ) -> kr_voice::seams::VoiceFuture<'a, kr_voice::seams::HostReceipt> {
            Box::pin(async { Err(asked()) })
        }
    }

    fn a_kept_delegation(
        action: kr_protocol::voice::VoiceAction,
        outcome: kr_protocol::voice::VoiceDelegationOutcome,
    ) -> DelegationRecord {
        let delegation_id =
            kr_protocol::voice::VoiceDelegationId::new("item_kept").expect("an identifier");
        DelegationRecord {
            delegate_action_id: ActionId::new(kr_protocol::scalars::Uuid::from_bytes([7; 16])),
            params: kr_protocol::voice::VoiceDelegateParams {
                voice_session_id: kr_protocol::ids::VoiceSessionId::new(
                    kr_protocol::scalars::Uuid::from_bytes([8; 16]),
                ),
                delegation_id: delegation_id.clone(),
                offset_ms: kr_protocol::scalars::U64::new(0),
                fragments: Vec::new(),
                confirmation: Nullable::null(),
            },
            kept: kr_protocol::voice::VoiceDelegateResult {
                delegation_id,
                action: Nullable::some(action),
                session_id: Nullable::null(),
                outcome,
            },
        }
    }

    /// The real note path over a real coordinator that answers nothing: a write that was performed
    /// and confirmed is told in the receipt's words, a read is read again under the grants, and a
    /// write that was only admitted is not told as done.
    #[tokio::test]
    async fn a_note_about_a_confirmed_close_is_told_in_the_receipts_words_and_a_read_is_read_again()
    {
        use kr_protocol::voice::{VoiceAction, VoiceDelegationOutcome};
        use kr_protocol::voice_host::VoiceHostRefusal;
        let coordinator = Coordinator::new(
            Arc::new(ContextAskedNothing),
            Arc::new(AuthorityAskedNothing),
            Arc::new(SubmitterAskedNothing),
            None,
            DeviceId::new(kr_protocol::scalars::Uuid::from_bytes([1; 16])),
            kr_protocol::ids::EnvironmentId::new(kr_protocol::scalars::Uuid::from_bytes([2; 16])),
            String::new(),
        );
        let clock = Clock::new(|| 1_700_000_000_000);
        let device_id = DeviceId::new(kr_protocol::scalars::Uuid::from_bytes([3; 16]));
        let performed = |action| {
            a_kept_delegation(
                action,
                VoiceDelegationOutcome::Performed {
                    action_id: ActionId::new(kr_protocol::scalars::Uuid::from_bytes([9; 16])),
                    summary: "Closed session 3.".to_owned(),
                },
            )
        };

        let facts = FactsAskedNothing { unmoved: true };
        let again = ReadAgain {
            coordinator: &coordinator,
            facts: &facts,
            decided: crate::privacy::Published::default(),
            device_id,
            clock: &clock,
        };
        let before = asked_so_far();
        assert_eq!(
            again
                .fresh_summary(&performed(VoiceAction::CloseSession))
                .await,
            Ok("Closed session 3.".to_owned()),
            "a confirmed close is told in the receipt's words"
        );
        assert_eq!(
            asked_so_far(),
            before,
            "the close is not proposed or confirmed a second time: nothing was asked"
        );

        assert_eq!(
            again
                .fresh_summary(&a_kept_delegation(
                    VoiceAction::CloseSession,
                    VoiceDelegationOutcome::Admitted {
                        action_id: ActionId::new(kr_protocol::scalars::Uuid::from_bytes([9; 16])),
                        note: "admitted".to_owned(),
                    },
                ))
                .await,
            Err(VoiceHostRefusal::NotSupportedByRecord),
            "an admitted write is never told as done"
        );
        assert_eq!(asked_so_far(), before);

        let read = again.fresh_summary(&performed(VoiceAction::Status)).await;
        assert_ne!(
            read,
            Ok("Closed session 3.".to_owned()),
            "a read is read again by the coordinator and is not told from the receipt"
        );
        assert!(
            read.is_err(),
            "the coordinator that could not say gives no words: {read:?}"
        );

        let moved = FactsAskedNothing { unmoved: false };
        let privacy = ReadAgain {
            facts: &moved,
            ..again
        };
        assert_eq!(
            privacy
                .fresh_summary(&performed(VoiceAction::CloseSession))
                .await,
            Err(VoiceHostRefusal::Privacy),
            "privacy mode that moved under a performed note gives nothing"
        );
    }
}
