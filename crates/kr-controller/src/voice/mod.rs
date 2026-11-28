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
mod host;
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
use kr_voice::broker::{ManagedVoiceBroker, ManagedVoiceService, ServiceHttp};

pub use authority::GrantAuthority;
pub use context::{
    FilteredContext, SessionFacts, SessionSnapshot, filtered, snapshot_of, snapshot_with,
};
pub use host::{ControllerDispatch, ControllerFacts};
pub use submit::{HostDispatch, ProposalSubmitter, method_for};
pub use worker_half::{
    AT_OR_BEFORE_PRIVACY_CHANGE, BEFORE_PRIVACY_CHANGE_OR_START, MAX_HISTORY_PARTS, PRIVACY_ON,
    WorkerHalf, approval, decisions, message, messages, question,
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
        provider: Option<Arc<dyn ManagedVoiceService>>,
        host_device_id: DeviceId,
        environment_id: EnvironmentId,
        broker_origin: String,
    ) -> Self {
        Self {
            facts: Arc::clone(&facts),
            coordinator: Coordinator::new(
                Arc::new(FilteredContext::new(facts)),
                authority,
                Arc::new(ProposalSubmitter::new(dispatch)),
                provider,
                host_device_id,
                environment_id,
                broker_origin.clone(),
            ),
            broker_origin,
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
    ) -> std::result::Result<Arc<dyn ManagedVoiceService>, kr_client::ClientError> {
        Ok(Arc::new(
            ManagedVoiceBroker::new(origin, http, tokens)?.with_continuous_clock(continuous),
        ))
    }

    /// Replaces the provider this service brokers through.
    ///
    /// A caller with a provider of its own, a backend of the person's own or a stand-in, builds the
    /// service with it here. Nothing above the seam knows which one answered.
    #[must_use]
    pub fn with_provider(mut self, provider: Option<Arc<dyn ManagedVoiceService>>) -> Self {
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
    pub fn attach_provider(&self, provider: Option<Arc<dyn ManagedVoiceService>>) {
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
        &self,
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

    async fn dispatch(
        &self,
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
                value(
                    &self
                        .coordinator
                        .start(
                            device_of(actor)?,
                            &params,
                            authority_revision,
                            now_ms,
                            &**admission,
                        )
                        .await
                        .map_err(voice_error)?,
                )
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
                value(
                    &self
                        .coordinator
                        .delegate(device_of(actor)?, action_id, &params, now_ms, admission)
                        .await
                        .map_err(voice_error)?,
                )
            }
            _ => Err(ControllerError::InvalidArgument(format!(
                "{} is not a voice mutation",
                method.as_str()
            ))),
        }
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
    use kr_protocol::hostinfo::configuration::{self, ConfigurationDocument};
    use kr_protocol::scalars::Nullable;

    /// An exchange that is never made: building a broker client does not reach the network.
    #[derive(Debug)]
    struct NoExchange;

    impl ServiceHttp for NoExchange {
        fn post_json<'a>(
            &'a self,
            _url: &'a str,
            _body: &'a [u8],
            _headers: &'a [(&'a str, &'a str)],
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
}
