//! The managed voice broker client.
//!
//! Section 15 ¶3: a managed call is created by one HTTPS request carrying the caller's own SDP
//! offer, the account authorisation, the selected host and the budget request, and answered with
//! the provider's SDP answer. Audio then flows directly between the native client and the
//! provider. The project key is never distributed and never appears here.
//!
//! # What this module supplies and what it does not
//!
//! The same division as [`super::relay`]: the HTTP exchange is the embedder's
//! ([`super::ServiceHttp`]) and the account token is the embedder's ([`AccountTokenSource`]).
//! What this module owns is the request shape, the exact bytes, and what each answer means.
//!
//! # What an answer means
//!
//! Three things can be true of a creation and only one of them is a running call, so
//! [`VoiceStart`] has three cases rather than a result and an error:
//!
//! * a call is running;
//! * the broker could not tell whether the provider created a session, or a gateway in front of the
//!   broker lost the broker's answer ([`VoiceStart::CreationUnknown`]). Section 15 ¶4 and the
//!   frozen provider profile both say the same thing about it: **nothing retries it
//!   automatically**, no SDP answer exists for that attempt, and the reservation is reconciled by
//!   the service. It is a state, not an error code;
//! * the broker refused, with a reason in its own vocabulary and the paths that still work.
//!
//! # The control socket
//!
//! The socket belongs to the device that holds the media, not to the host, so this module carries
//! the frames and the rules rather than a connection. Two rules are worth stating where a caller
//! reads them. The client sends **zero** raw provider control events: [`VoiceCommand`] is the
//! whole vocabulary, and the service decides what each becomes on the provider's wire. And an
//! event this build does not know is recorded by type and dropped ([`VoiceControlEvent::Unknown`])
//! rather than being interpreted, because an unknown event never reaches a host action.
//!
//! # The account token
//!
//! [`super::account::AccountToken`] holds it. Its [`fmt::Debug`] prints a placeholder, it has no
//! [`fmt::Display`], and the only way to the bytes is [`super::account::AccountToken::expose`],
//! which this module calls exactly once per request while building the `Authorization` header.

use std::fmt;
use std::sync::Arc;

use kr_protocol::error::ErrorCode;
use serde::{Deserialize, Serialize};

pub use kr_transport::clock::{ContinuousClock, ContinuousInstant};

use super::SendGate;
use super::ServiceFuture;
use super::account::AccountTokenSource;
pub use super::{ServiceHeader, ServiceHttp, ServiceHttpAnswer};
use crate::error::{ClientError, Result};
use crate::retry::UserAction;
use crate::shown::{ServiceMessage, Shown};

/// The scope an account token needs before it can start or control a managed call.
///
/// Authenticating an account is not the same as being entitled to spend its balance, so the scope
/// names the resource. The service refuses a token without it and says so.
pub const VOICE_SCOPE: &str = "voice";

/// Where brokered session creation answers.
pub const VOICE_SESSIONS_PATH: &str = "/api/voice/sessions";

/// Where a client reads the call its account already has.
///
/// A read, and the one voice route that answers for the account rather than for a call: it names
/// the account's open call, or says there is none.
pub const VOICE_CURRENT_PATH: &str = "/api/voice/sessions/current";

/// Where the service answers what a call started now would be, before one exists.
///
/// The one voice route that creates nothing: no provider session, no reservation and no call
/// record. A host reads it so a person is shown the model, the disclosure and the rate before they
/// decide whether to speak at all.
pub const VOICE_METADATA_PATH: &str = "/api/voice/metadata";

/// Seconds between heartbeats on the control socket while a native call is active.
pub const VOICE_HEARTBEAT_SECONDS: u32 = 20;

/// Seconds without a control socket after which the service closes the call.
pub const VOICE_CLIENT_ABSENT_SECONDS: u32 = 120;

/// How long a host waits for the service to say whether it still holds a call open.
///
/// A host asks while a person is waiting to sign in or out, so it asks for much less than a start
/// may take. A service that has not answered by then is one that could not be asked.
const CALL_READ_WITHIN: std::time::Duration = std::time::Duration::from_secs(10);

/// Seconds before the reservation ends at which the service closes the call.
pub const VOICE_CLOSE_LEAD_SECONDS: u32 = 15;

/// Shortest call the service will reserve.
pub const VOICE_MINIMUM_REQUEST_SECONDS: u32 = 60;

/// Largest control frame the service will read before refusing it.
pub const VOICE_CONTROL_FRAME_BYTES: usize = 4096;

/// Largest SDP offer the service will forward.
pub const VOICE_OFFER_BYTES: usize = 32_768;

/// Largest context append the service will send, in UTF-8 bytes.
pub const VOICE_CONTEXT_BYTES: usize = 500;

/// Context requests one call may make in a minute.
pub const VOICE_CONTEXT_PER_MINUTE: u32 = 60;

/// Context requests one call may make at once before it has to wait.
pub const VOICE_CONTEXT_BURST: u32 = 10;

/// Returns the path that ends one call without a control socket.
#[must_use]
pub fn voice_close_path(call_id: &str) -> String {
    format!("{VOICE_SESSIONS_PATH}/{}/close", encode_segment(call_id))
}

/// Returns the path of one call's control socket, as the service's contract writes it.
#[must_use]
pub fn voice_control_path(call_id: &str) -> String {
    format!("{VOICE_SESSIONS_PATH}/{}/control", encode_segment(call_id))
}

/// Whether two origins are one origin, in the one spelling this crate compares them in.
///
/// An origin this crate does not accept is no origin, and two of them are not the same one.
#[must_use]
pub fn same_origin(first: &str, second: &str) -> bool {
    let first = normalised_origin(first);
    !first.is_empty() && first == normalised_origin(second)
}

/// Percent-encodes one path segment.
///
/// A call identifier comes from the service and is a UUID today. It is encoded anyway, because a
/// client that trusted a remote value to be path-safe would be trusting the wrong party.
pub(crate) fn encode_segment(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            encoded.push(char::from(byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

/* -------------------------------------------------------------------------- */
/* The account token                                                           */
/* -------------------------------------------------------------------------- */

/* -------------------------------------------------------------------------- */
/* What a client sends                                                         */
/* -------------------------------------------------------------------------- */

/// What a caller asks for when it starts a managed call.
#[derive(Clone, PartialEq, Eq)]
pub struct VoiceSessionRequest {
    /// The caller's own SDP offer, as its WebRTC stack produced it.
    ///
    /// It is forwarded unchanged. Nothing here terminates media.
    pub offer_sdp: String,
    /// The host the call is about, as the device selected it. Recorded, never authority.
    pub host_id: String,
    /// Seconds of call the caller is asking to be authorised for.
    pub duration_seconds: u32,
    /// Minor units to hold for reasoning and tools, held separately from the call itself.
    pub reasoning_budget_minor: Option<u64>,
    /// The paired device asking, as the host knows it. Recorded, never authority.
    pub device_id: Option<String>,
    /// The action the device's `voice.start` was sent under: the identity of this start, so a
    /// provider that records an attempt before it dispatches it can say whose attempt it was.
    pub action_id: kr_protocol::ids::ActionId,
    /// The version of the rate the person was shown, as the metadata read answered it.
    ///
    /// The service starts a call only under the rate its request names, and answers a version that
    /// is no longer current with the rate as it is now ([`VoiceStart::RateChanged`]). A request
    /// that names none is refused here, before it is sent.
    pub expected_rate_version: Option<String>,
    /// The figures behind that version, as the person was shown them.
    ///
    /// When present, the service also refuses a start whose current price, minimum or currency
    /// differs ([`VoiceStart::RateChanged`]), so a new call is held at exactly what was accepted. A
    /// request without it is compared on the version alone. A request that repeats the offer of a
    /// running call is compared with that call instead: its version and figures with the ones the
    /// call recorded, and its currency with the service's own. A difference is `rate_changed` that
    /// names that call, whose own hold stands. A match gets that call with its first duration, so
    /// the figures bind its rate and not its duration or its hold.
    pub accepted_rate: Option<AcceptedRate>,
    /// The latest instant at which this request may still be written, on the clock the provider was
    /// given ([`ManagedVoiceBroker::with_continuous_clock`] for the managed broker, the
    /// constructor of the own-key provider for that one).
    ///
    /// The provider checks it after its own preparation (the account token and the transport's
    /// setup for the managed broker, the key and the request's body for the own-key provider) and
    /// immediately before the write, and sends nothing when the instant has been reached. `None`
    /// sets no limit. A limit on a broker that has no clock sends nothing: a limit that cannot be
    /// read is not one that has been kept.
    pub send_by: Option<ContinuousInstant>,
}

/// The price, the minimum and the currency of the quote a person was shown.
///
/// A version names a rate table, and a start that carries nothing else runs under whatever the
/// service quotes when the request arrives. With these figures the service compares what it would
/// charge now with what was accepted, and answers a difference as [`VoiceStart::RateChanged`] with
/// the rate as it is now, before it holds or charges anything.
///
/// A service that does not read the member refuses the whole request
/// ([`VoiceRefusalReason::InvalidRequest`]), which is the answer that says it cannot keep the
/// figures. A caller must not send that request again without them: the call would then run under
/// figures nobody accepted.
#[derive(Clone, PartialEq, Eq)]
pub struct AcceptedRate {
    /// Minor units per second, as the quote stated them.
    pub minor_units_per_second: u64,
    /// The shortest duration the provider sells, in seconds, as the quote stated it. At most 1800.
    pub minimum_seconds: u32,
    /// The currency code, spelled as the quote spelled it. Three UTF-16 code units, which is how the
    /// service counts its length: three characters for any code of ISO 4217.
    pub currency: String,
}

impl fmt::Debug for VoiceSessionRequest {
    /// What was asked for, and not the offer: a session description carries the connection's ICE
    /// credentials, so it is one of the values this module never renders.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("VoiceSessionRequest")
            .field("duration_seconds", &self.duration_seconds)
            .field(
                "expected_rate_version",
                &self.expected_rate_version.as_ref().map(|_| "<present>"),
            )
            .field("send_by", &self.send_by)
            .field("offer_sdp_bytes", &self.offer_sdp.len())
            .finish_non_exhaustive()
    }
}

/// The body of a creation request, in the spelling the service reads.
#[derive(Clone, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct CreationBody {
    offer_sdp: String,
    host_id: String,
    duration_seconds: u32,
    expected_rate_version: String,
    /// Minor units are decimal strings on this service's wire, as every amount of money is.
    #[serde(skip_serializing_if = "Option::is_none")]
    reasoning_budget: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    device_id: Option<String>,
    /// The figures behind the version, when the caller accepted them.
    #[serde(skip_serializing_if = "Option::is_none")]
    accepted_rate: Option<CreationAcceptedRate>,
}

/// The accepted rate in the spelling the service reads: the price a decimal string, as every
/// amount of money is, and exactly these three members.
#[derive(Clone, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct CreationAcceptedRate {
    minor_units_per_second: String,
    minimum_seconds: u32,
    currency: String,
}

/// The longest minimum, in seconds, that a quote can state: the longest call the service sells.
const ACCEPTED_MINIMUM_SECONDS_LIMIT: u32 = 1800;

/// The UTF-16 code units of a currency code, which is how the service counts its length.
const CURRENCY_CODE_UTF16_UNITS: usize = 3;

impl VoiceSessionRequest {
    /// Checks what this client can check before spending a request on it.
    ///
    /// The bounds are the service's own, and a caller that respects them is a caller whose
    /// refusals are about capacity rather than shape.
    fn body(&self) -> Result<CreationBody> {
        if !self.offer_sdp.starts_with("v=0") {
            return Err(local(
                "an offer is the SDP a WebRTC stack produced, starting with its version line",
            ));
        }
        if self.offer_sdp.len() > VOICE_OFFER_BYTES {
            return Err(local("an offer is at most 32768 bytes"));
        }
        if self.host_id.is_empty() || self.host_id.len() > 128 {
            return Err(local("a managed call names the host it is about"));
        }
        if self.duration_seconds < VOICE_MINIMUM_REQUEST_SECONDS {
            return Err(local("a managed call lasts at least 60 seconds"));
        }
        if self
            .device_id
            .as_ref()
            .is_some_and(|device| device.len() > 128)
        {
            return Err(local("a device identifier is a short string"));
        }
        // A start is accepted only under the rate it names. Sending one that names none would
        // spend a request on a refusal, and choosing a version here on the person's behalf would
        // accept terms they were never shown.
        let Some(expected_rate_version) = self
            .expected_rate_version
            .clone()
            .filter(|version| !version.is_empty())
        else {
            return Err(local(
                "a managed call names the version of the rate the person was shown, as the \
                 metadata read answered it",
            ));
        };
        // The figures are the service's to compare, and these are the bounds its reader holds
        // them to. A start outside them would be refused as malformed, so none is sent.
        let accepted_rate = match &self.accepted_rate {
            None => None,
            Some(rate) => {
                if rate.currency.encode_utf16().count() != CURRENCY_CODE_UTF16_UNITS {
                    return Err(local(
                        "an accepted rate names its currency by a code of three UTF-16 code units",
                    ));
                }
                if rate.minimum_seconds > ACCEPTED_MINIMUM_SECONDS_LIMIT {
                    return Err(local(
                        "an accepted minimum is at most the longest call, 1800 seconds",
                    ));
                }
                Some(CreationAcceptedRate {
                    minor_units_per_second: rate.minor_units_per_second.to_string(),
                    minimum_seconds: rate.minimum_seconds,
                    currency: rate.currency.clone(),
                })
            }
        };
        Ok(CreationBody {
            offer_sdp: self.offer_sdp.clone(),
            host_id: self.host_id.clone(),
            duration_seconds: self.duration_seconds,
            expected_rate_version,
            reasoning_budget: self.reasoning_budget_minor.map(|minor| minor.to_string()),
            device_id: self.device_id.clone(),
            accepted_rate,
        })
    }
}

/* -------------------------------------------------------------------------- */
/* What the service answers                                                    */
/* -------------------------------------------------------------------------- */

/// A reservation as the caller needs to see it: what is held and until when.
#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VoiceHold {
    /// The reservation.
    pub reservation_id: String,
    /// Seconds held for the call, or minor units held for reasoning.
    pub reserved: String,
    /// Largest charge the accepted quote authorises.
    pub ceiling: String,
    /// When the reservation ends, as an RFC 3339 instant.
    pub deadline: String,
}

/// The rate a call was authorised under. A later price change cannot enlarge it.
#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VoiceRateQuote {
    /// Operator-configured version of the rate table this call accepted.
    pub version: String,
    /// Minor units per second, as a decimal string.
    pub minor_units_per_second: String,
    /// Shortest duration the provider sells, charged whatever the call did.
    pub minimum_seconds: u32,
    /// ISO 4217 code the amounts are in.
    pub currency: String,
}

crate::debug_fields!(VoiceRateQuote { minimum_seconds });

impl VoiceRateQuote {
    /// Minor units per second as a number, when the service wrote one this client can read.
    ///
    /// The service writes every amount as a decimal string of whole minor units. Anything else —
    /// a sign, a fraction, an exponent, digits past what fits — is not a quote this client can
    /// show a person, and a quote a person cannot be shown is one nobody accepted.
    #[must_use]
    pub fn amount_per_second(&self) -> Option<u64> {
        let digits = self.minor_units_per_second.as_str();
        if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        digits.parse::<u64>().ok()
    }

    /// Returns true when every figure is one a person can be shown.
    #[must_use]
    pub fn readable(&self) -> bool {
        !self.version.is_empty() && !self.currency.is_empty() && self.amount_per_second().is_some()
    }
}

/// What the service answers about a call started now, before one exists.
///
/// Every value is the deployment's own configuration or a constant of its contract, and nothing in
/// it is about the caller. The wordings are the deployment's own, and a host carries them to a
/// person unchanged rather than keeping a second copy that could drift from them.
#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VoiceMetadata {
    /// Whether an operator has managed voice open. False is the circuit breaker: a call started
    /// now would be refused, and [`Self::alternatives`] is what still works.
    pub enabled: bool,
    /// The model a call started now would be asked for.
    pub model: String,
    /// What the provider and the service can see.
    pub disclosure: Vec<String>,
    /// What an append acknowledgement does not establish.
    pub admission_note: String,
    /// What a provider delegation identifier is.
    pub delegation_note: String,
    /// Paths that cost no managed credit.
    pub alternatives: Vec<String>,
    /// The rate a call started now would be quoted under.
    pub rate: VoiceRateQuote,
    /// The longest call the deployment authorises, in seconds.
    pub maximum_session_seconds: u32,
    /// The shortest call a caller may ask for, in seconds.
    pub minimum_request_seconds: u32,
    /// Seconds between heartbeats on the control socket.
    pub heartbeat_seconds: u32,
    /// The largest context append the service carries, in UTF-8 bytes.
    pub context_bytes: u32,
}

/// What the service recorded about how long starting the call took.
///
/// Both figures are the service's own. First audio and delegation latency are the client's to
/// measure, because only the client can hear the one and receives the other.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VoiceStartLatency {
    /// From the request arriving to the answer being releasable.
    pub creation_to_answer_ms: u64,
    /// From the provider session existing to the metering channel being durably ready.
    pub sideband_ready_ms: u64,
}

/// A call on the owner's own provider account that is running, and what the caller needs to use it.
///
/// There is no reservation, hold or rate: the call is not metered here, and the owner's own account
/// at the provider is charged. The call identifier is minted by this host and means something only
/// to it.
#[derive(Clone, PartialEq, Eq)]
pub struct OwnSession {
    /// This host's identifier for the call.
    pub call_id: String,
    /// The provider's own session identifier. Opaque; never parsed or constructed.
    pub provider_session_id: String,
    /// The provider's SDP answer, to be applied to the caller's own connection.
    pub answer_sdp: String,
    /// The model the call is running on.
    pub model: String,
    /// When this host closes the call, whatever else happens, in milliseconds since the epoch.
    pub closes_at_ms: u64,
    /// What the provider can see, stated where the caller reads it.
    pub disclosure: Vec<String>,
}

impl fmt::Debug for OwnSession {
    /// Which call is running and until when, and not the answer: a session description carries the
    /// connection's ICE credentials.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("OwnSession")
            .field("answer_sdp_bytes", &self.answer_sdp.len())
            .field("closes_at_ms", &self.closes_at_ms)
            .finish_non_exhaustive()
    }
}

/// A managed call that is running, and everything the caller needs to use it.
#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VoiceSession {
    /// The service's identifier for the call. The control socket is addressed by it.
    pub call_id: String,
    /// The creation attempt that produced it, recorded before the provider was asked.
    pub attempt_id: String,
    /// The provider's own session identifier. Opaque; never parsed or constructed.
    pub provider_session_id: String,
    /// The provider's SDP answer, to be applied to the caller's own connection.
    pub answer_sdp: String,
    /// The model the call is running on.
    pub model: String,
    /// When the service closes the call, whatever else happens.
    pub closes_at: String,
    /// When the reservation behind it ends.
    pub reservation_ends_at: String,
    /// Path on the service's origin the control socket is opened on.
    pub control_path: String,
    /// Seconds between heartbeats the client is expected to send.
    pub heartbeat_seconds: u32,
    /// The trusted metering channel was ready before this answer was released.
    pub sideband_ready: bool,
    /// The reservation held for the call.
    pub hold: VoiceHold,
    /// The separate reasoning hold, or null when none was asked for.
    pub reasoning_hold: Option<VoiceHold>,
    /// The rate the call was authorised under.
    pub rate: VoiceRateQuote,
    /// What the service recorded about starting it.
    pub latency: VoiceStartLatency,
    /// True when this answer is the one an earlier attempt already produced.
    ///
    /// A caller whose answer was lost asks again with the same offer and receives the same answer
    /// rather than a second metered session. It is not a reason to ask again by itself.
    pub replayed: bool,
    /// What the provider and the service can see, stated where the caller reads it.
    pub disclosure: Vec<String>,
}

impl fmt::Debug for VoiceSession {
    /// Which call is running and until when, and not the answer: a session description carries the
    /// connection's ICE credentials.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("VoiceSession")
            .field("answer_sdp_bytes", &self.answer_sdp.len())
            .field("replayed", &self.replayed)
            .finish_non_exhaustive()
    }
}

/// Why a managed call could not be started, in the service's own terms.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VoiceRefusalReason {
    /// The request was not one the service serves.
    InvalidRequest,
    /// No account token, or one without the scope that names this resource.
    Unauthorised,
    /// The account's own allowance or balance does not cover the call.
    AccountAllowance,
    /// Managed capacity is spent, or an operator has closed this path.
    ServiceCapacity,
    /// This account already has a managed call, and the offer is not that call's.
    SessionInProgress,
    /// The rate the start would run under is not the one the request named: its version is no longer
    /// current, or, when the request accepted figures, its price, minimum or currency differs under
    /// the version the request named. When the offer is one that a running call already answered,
    /// the request is compared with that call's own version and figures instead.
    ///
    /// The request recorded, held and charged nothing new. [`VoiceStart::RateChanged`] carries the
    /// quote as it is now; for a running call it carries that call's own quote and names the call,
    /// whose own hold stands.
    RateChanged,
    /// The provider refused the creation. Nothing was charged.
    ProviderRefused,
    /// The attempt was given back before it could start. Asking again starts a new one.
    AttemptReconciled,
    /// The provider may or may not have created a session, and the service cannot tell.
    CreationUnknown,
    /// A session was created and never became usable. That session is closed and reconciled.
    ReadinessUnavailable,
    /// This deployment has not been given what managed voice needs.
    NotConfigured,
    /// A reason this build does not know.
    ///
    /// Recorded rather than guessed at. A newer service naming a reason an older client has never
    /// heard of is a refusal it still has to report honestly.
    #[serde(other)]
    Unrecognised,
}

impl VoiceRefusalReason {
    /// Returns the stable wire string, or `unrecognised` for a reason this build does not know.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InvalidRequest => "invalid_request",
            Self::Unauthorised => "unauthorised",
            Self::AccountAllowance => "account_allowance",
            Self::ServiceCapacity => "service_capacity",
            Self::SessionInProgress => "session_in_progress",
            Self::RateChanged => "rate_changed",
            Self::ProviderRefused => "provider_refused",
            Self::AttemptReconciled => "attempt_reconciled",
            Self::CreationUnknown => "creation_unknown",
            Self::ReadinessUnavailable => "readiness_unavailable",
            Self::NotConfigured => "not_configured",
            Self::Unrecognised => "unrecognised",
        }
    }
}

impl crate::shown::Said for VoiceRefusalReason {
    fn said(&self) -> crate::shown::Shown {
        crate::shown::Shown::said(self.as_str())
    }
}

crate::display_as_said!(VoiceRefusalReason);

/// A refusal, as this client reports it.
#[derive(Clone, PartialEq, Eq)]
pub struct VoiceRefusal {
    /// The service's own reason.
    pub reason: VoiceRefusalReason,
    /// What a person is told. Safe to display, and never a provider credential.
    pub message: String,
    /// Paths that still work, when the refusal was about capacity or an allowance.
    pub alternatives: Vec<String>,
    /// The attempt, when one was recorded before the refusal.
    pub attempt_id: Option<String>,
    /// The call, when one was recorded before the refusal.
    pub call_id: Option<String>,
}

crate::debug_fields!(VoiceRefusal { reason });

/// What a creation request was answered with.
#[derive(Clone, PartialEq, Eq)]
pub enum VoiceStart {
    /// A managed call is running.
    Started(Box<VoiceSession>),
    /// A call on the owner's own provider account is running.
    ///
    /// It carries no hold, rate or reservation, because nothing here meters it: the owner's own
    /// account pays.
    StartedOwn(Box<OwnSession>),
    /// The provider may or may not hold a session for this attempt.
    ///
    /// A typed state rather than an error code. **Never retried automatically**: the provider
    /// creation is not idempotent, so asking again could pay for a second call while the first is
    /// still running. What a caller may do is tell the person and let them ask again.
    CreationUnknown {
        /// The attempt, for a later reconciliation to name. Absent when the service recorded none,
        /// or named none this client could read.
        attempt_id: Option<String>,
        /// What a person is told.
        message: String,
    },
    /// The rate the request named is no longer the one the service would charge: its version is no
    /// longer current, or, when the request accepted figures, its price, minimum or currency differs
    /// under the version the request named. When the offer is one that a running call already
    /// answered, the request is compared with that call's own version and figures instead.
    ///
    /// The request recorded, held and charged nothing new. `rate` is the quote as it is now, or, when
    /// `call_id` names a running call, that call's own quote, whose hold stands: a caller shows it to
    /// the person, and a request naming its version is that person's decision to make.
    RateChanged {
        /// The rate as the service quotes it now, or the running call's own rate when `call_id`
        /// names that call.
        rate: VoiceRateQuote,
        /// What a person is told.
        message: String,
        /// The running call whose own rate this is, when the same offer was presented again for
        /// a call that already exists.
        call_id: Option<String>,
    },
    /// The service refused, and what still works.
    Refused(Box<VoiceRefusal>),
}

impl fmt::Debug for VoiceStart {
    /// Which answer it is, and the session or the refusal as their own renderings give them. Never
    /// an identifier or a message, which are the service's text.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Started(session) => formatter.debug_tuple("Started").field(session).finish(),
            Self::StartedOwn(session) => {
                formatter.debug_tuple("StartedOwn").field(session).finish()
            }
            Self::CreationUnknown { .. } => formatter
                .debug_struct("CreationUnknown")
                .finish_non_exhaustive(),
            Self::RateChanged { rate, .. } => formatter
                .debug_struct("RateChanged")
                .field("rate", rate)
                .finish_non_exhaustive(),
            Self::Refused(refusal) => formatter.debug_tuple("Refused").field(refusal).finish(),
        }
    }
}

impl VoiceStart {
    /// The running managed call, when there is one.
    #[must_use]
    pub fn session(&self) -> Option<&VoiceSession> {
        match self {
            Self::Started(session) => Some(session),
            Self::StartedOwn(_)
            | Self::CreationUnknown { .. }
            | Self::RateChanged { .. }
            | Self::Refused(_) => None,
        }
    }

    /// Returns true when asking again with the same offer is safe.
    ///
    /// Only a refusal the service decided before it asked the provider. An unknown creation is
    /// never one of them, which is the whole point of the state. Nor is a changed rate: the same
    /// request is refused again, and one naming the new rate accepts terms, which only the person
    /// shown them can do.
    #[must_use]
    pub fn may_ask_again(&self) -> bool {
        match self {
            Self::Started(_)
            | Self::StartedOwn(_)
            | Self::CreationUnknown { .. }
            | Self::RateChanged { .. } => false,
            Self::Refused(refusal) => matches!(
                refusal.reason,
                VoiceRefusalReason::AttemptReconciled
                    | VoiceRefusalReason::ServiceCapacity
                    | VoiceRefusalReason::AccountAllowance
            ),
        }
    }
}

/// What ending a call did.
#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VoiceClosure {
    /// The call that ended.
    pub call_id: String,
    /// The state the service recorded for it.
    pub state: String,
    /// Seconds metered. Cumulative, never an increment to add to an earlier figure.
    pub usage_seconds: u64,
    /// True while the figure is the last one seen rather than a finalised one.
    ///
    /// Only `session.closed` finalises. A socket closing is not evidence of final usage.
    pub usage_provisional: bool,
}

/* -------------------------------------------------------------------------- */
/* The control socket's vocabulary                                             */
/* -------------------------------------------------------------------------- */

/// The six things a client may ask the service to do to a running call.
///
/// These are the service's names, not the provider's, and they are the whole vocabulary. Section
/// 15 ¶6: the client sends **zero** raw provider control events, and a request naming one is
/// refused by that name. `session.start`, `session.update`, `response.item.create`,
/// `response.create` and fork operations are excluded from this route entirely.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VoiceCommand {
    /// Stop caller audio reaching the model, without ending the call.
    Mute,
    /// Resume caller audio.
    Unmute,
    /// Add application-authored instructions. Never project text or caller text.
    Instructions,
    /// Add context the model may use without speaking it.
    Thinking,
    /// Add a result the model should communicate.
    Commentary,
    /// Finalise the call.
    Close,
}

impl VoiceCommand {
    /// Every command, in a fixed order.
    #[cfg(any(test, feature = "testing"))]
    pub const ALL: &'static [Self] = &[
        Self::Mute,
        Self::Unmute,
        Self::Instructions,
        Self::Thinking,
        Self::Commentary,
        Self::Close,
    ];

    /// Returns the stable wire string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Mute => "mute",
            Self::Unmute => "unmute",
            Self::Instructions => "instructions",
            Self::Thinking => "thinking",
            Self::Commentary => "commentary",
            Self::Close => "close",
        }
    }

    /// Returns the command for a wire string, or nothing.
    ///
    /// A provider event type resolves to nothing here, which is what makes "zero raw provider
    /// control events" a property of the type rather than a promise.
    #[must_use]
    #[cfg(any(test, feature = "testing"))]
    pub fn from_wire(value: &str) -> Option<Self> {
        Self::ALL
            .iter()
            .copied()
            .find(|command| command.as_str() == value)
    }

    /// Returns true when this command carries text. The other three carry none.
    #[must_use]
    pub const fn carries_text(self) -> bool {
        matches!(self, Self::Instructions | Self::Thinking | Self::Commentary)
    }
}

impl crate::shown::Said for VoiceCommand {
    fn said(&self) -> crate::shown::Shown {
        crate::shown::Shown::said(self.as_str())
    }
}

crate::display_as_said!(VoiceCommand);

/// One bounded context request, as it travels on the control socket.
#[derive(Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VoiceContextFrame {
    /// Always `context`.
    #[serde(rename = "type")]
    pub frame_type: &'static str,
    /// The caller's own identifier for this request. Answers quote it.
    pub id: String,
    /// The command.
    pub command: VoiceCommand,
    /// A delegation the provider has announced, or null for context belonging to the call.
    pub delegation_id: Option<String>,
    /// Plain text, bounded at [`VOICE_CONTEXT_BYTES`] UTF-8 bytes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
}

impl fmt::Debug for VoiceContextFrame {
    /// Which request and which command, and never the text: what a person said to a call is the
    /// content of the request and not a fact about it.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("VoiceContextFrame")
            .field("command", &self.command)
            .field(
                "delegation",
                &self.delegation_id.as_ref().map(|_| "<present>"),
            )
            .field(
                "content_bytes",
                &self.content.as_ref().map_or(0, String::len),
            )
            .finish_non_exhaustive()
    }
}

impl VoiceContextFrame {
    /// Builds one context request, checking what this client can check.
    ///
    /// # Errors
    ///
    /// Returns an error when the identifier is empty or over-long, when a command that carries no
    /// text is given some or a command that carries text is given none, or when the content is
    /// longer than the append bound.
    pub fn new(
        id: impl Into<String>,
        command: VoiceCommand,
        delegation_id: Option<String>,
        content: Option<String>,
    ) -> Result<Self> {
        let id = id.into();
        if id.is_empty() || id.len() > 128 {
            return Err(local("a context request identifies itself"));
        }
        if command.carries_text() != content.is_some() {
            return Err(local(
                "instructions, thinking and commentary carry text; mute, unmute and close do not",
            ));
        }
        if content
            .as_ref()
            .is_some_and(|text| text.len() > VOICE_CONTEXT_BYTES)
        {
            return Err(local("an append is at most 500 UTF-8 bytes"));
        }
        if delegation_id.as_ref().is_some_and(String::is_empty) {
            return Err(local("a delegation identifier is not empty"));
        }
        Ok(Self {
            frame_type: "context",
            id,
            command,
            delegation_id,
            content,
        })
    }
}

/// Something the service sent on the control socket.
///
/// The variants are the frames this build knows. Anything else is [`Self::Unknown`], which records
/// the type and carries nothing: section 15 ¶6 says an unknown event is never reflected into a
/// host action, and a variant with no payload is the shortest way to mean it.
#[derive(Clone, PartialEq, Eq)]
pub enum VoiceControlEvent {
    /// The call is attached and ready to carry context requests.
    Ready {
        /// The call.
        call_id: String,
        /// Delegations the provider has announced so far, oldest first.
        delegations: Vec<String>,
    },
    /// A heartbeat was received. The deadline it reports is unchanged by it.
    HeartbeatAcknowledged {
        /// Seconds left of the authorised call.
        remaining_seconds: u64,
    },
    /// The request was valid and has been sent to the provider.
    ContextAccepted {
        /// The request it answers.
        id: String,
    },
    /// The provider acknowledged the request.
    ///
    /// **Admission is not execution.** It says the context reached the model, and nothing about a
    /// host action having run or audio having been played. Host action receipts are the authority
    /// for that, and `note` is the service's own sentence saying so.
    ContextAdmitted {
        /// The request it answers.
        id: String,
        /// What admission does not establish, as the service stated it.
        note: String,
    },
    /// The request was refused. Nothing was sent to the provider.
    ContextRefused {
        /// The request it answers.
        id: String,
        /// The service's reason.
        reason: String,
        /// What a person is told.
        message: String,
    },
    /// What the provider has metered so far. Cumulative, never an increment.
    Usage {
        /// Seconds metered so far.
        seconds: u64,
        /// True while the figure is the last one seen rather than a finalised one.
        provisional: bool,
    },
    /// The call has ended.
    Closed {
        /// Why.
        reason: String,
        /// Seconds finalised, or the last cumulative figure when none was finalised.
        seconds: u64,
        /// True when no finalisation arrived.
        provisional: bool,
    },
    /// Something worth telling the client that is not an answer to a request.
    Notice {
        /// What it is about.
        notice: String,
        /// What a person is told.
        message: String,
    },
    /// The provider announced a delegation. Correlation data, and never authority.
    Delegation {
        /// The opaque provider identifier.
        delegation_id: String,
        /// Where in the call it happened, in milliseconds from the start.
        offset_ms: u64,
    },
    /// A frame this build does not know, recorded by type and dropped.
    Unknown {
        /// The type the service named.
        frame_type: String,
    },
}

impl fmt::Debug for VoiceControlEvent {
    /// Which event it is and its numbers. Never an identifier, a reason, a note or a message,
    /// which are the service's or the provider's text.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ready { delegations, .. } => formatter
                .debug_struct("Ready")
                .field("delegations", &delegations.len())
                .finish_non_exhaustive(),
            Self::HeartbeatAcknowledged { remaining_seconds } => formatter
                .debug_struct("HeartbeatAcknowledged")
                .field("remaining_seconds", remaining_seconds)
                .finish(),
            Self::ContextAccepted { .. } => formatter
                .debug_struct("ContextAccepted")
                .finish_non_exhaustive(),
            Self::ContextAdmitted { .. } => formatter
                .debug_struct("ContextAdmitted")
                .finish_non_exhaustive(),
            Self::ContextRefused { .. } => formatter
                .debug_struct("ContextRefused")
                .finish_non_exhaustive(),
            Self::Usage {
                seconds,
                provisional,
            } => formatter
                .debug_struct("Usage")
                .field("seconds", seconds)
                .field("provisional", provisional)
                .finish(),
            Self::Closed {
                seconds,
                provisional,
                ..
            } => formatter
                .debug_struct("Closed")
                .field("seconds", seconds)
                .field("provisional", provisional)
                .finish_non_exhaustive(),
            Self::Notice { .. } => formatter.debug_struct("Notice").finish_non_exhaustive(),
            Self::Delegation { offset_ms, .. } => formatter
                .debug_struct("Delegation")
                .field("offset_ms", offset_ms)
                .finish_non_exhaustive(),
            Self::Unknown { .. } => formatter.debug_struct("Unknown").finish_non_exhaustive(),
        }
    }
}

/// Reads one control-socket frame.
///
/// A frame whose type this build does not know becomes [`VoiceControlEvent::Unknown`] with its
/// type and nothing else. A frame whose type is known and whose shape is wrong is not a frame at
/// all, and `None` is that: inventing defaults for a malformed frame would be interpreting it.
#[must_use]
pub fn read_control_event(value: &serde_json::Value) -> Option<VoiceControlEvent> {
    let object = value.as_object()?;
    let frame_type = object.get("type")?.as_str()?;
    let text = |name: &str| object.get(name).and_then(serde_json::Value::as_str);
    let number = |name: &str| object.get(name).and_then(serde_json::Value::as_u64);
    let flag = |name: &str| object.get(name).and_then(serde_json::Value::as_bool);

    let event = match frame_type {
        "ready" => VoiceControlEvent::Ready {
            call_id: text("callId")?.to_owned(),
            delegations: object
                .get("delegations")?
                .as_array()?
                .iter()
                .map(|entry| entry.as_str().map(str::to_owned))
                .collect::<Option<Vec<String>>>()?,
        },
        "heartbeat_ack" => VoiceControlEvent::HeartbeatAcknowledged {
            remaining_seconds: number("remainingSeconds")?,
        },
        "context_accepted" => VoiceControlEvent::ContextAccepted {
            id: text("id")?.to_owned(),
        },
        "context_admitted" => VoiceControlEvent::ContextAdmitted {
            id: text("id")?.to_owned(),
            note: text("note")?.to_owned(),
        },
        "context_refused" => VoiceControlEvent::ContextRefused {
            id: text("id")?.to_owned(),
            reason: text("reason")?.to_owned(),
            message: text("message")?.to_owned(),
        },
        "usage" => VoiceControlEvent::Usage {
            seconds: number("seconds")?,
            provisional: flag("provisional")?,
        },
        "closed" => VoiceControlEvent::Closed {
            reason: text("reason")?.to_owned(),
            seconds: number("seconds")?,
            provisional: flag("provisional")?,
        },
        "notice" => VoiceControlEvent::Notice {
            notice: text("notice")?.to_owned(),
            message: text("message")?.to_owned(),
        },
        "delegation" => VoiceControlEvent::Delegation {
            delegation_id: text("delegationId")?.to_owned(),
            offset_ms: number("offsetMs")?,
        },
        other => VoiceControlEvent::Unknown {
            frame_type: other.to_owned(),
        },
    };
    Some(event)
}

/* -------------------------------------------------------------------------- */
/* The service                                                                 */
/* -------------------------------------------------------------------------- */

/// What a provider is, as a person is quoted it before a call.
#[derive(Clone, PartialEq)]
pub enum VoiceProviderTerms {
    /// A provider that publishes no terms: it is neither the managed service nor the owner's own
    /// account, and a person is quoted nothing for it.
    Unquoted,
    /// The managed service, with the terms it published.
    Managed(VoiceMetadata),
    /// The owner's own account at the provider.
    OwnKey(VoiceOwnKeyTerms),
}

crate::debug_as_name!(VoiceProviderTerms);

/// What a call on the owner's own provider account would be, in this host's own words.
#[derive(Clone, PartialEq, Eq)]
pub struct VoiceOwnKeyTerms {
    /// The model the call runs on.
    pub model: String,
    /// What a person is told before such a call.
    pub disclosure: Vec<String>,
    /// Whether this host holds the key a call needs. A call is not offered without it.
    pub held: bool,
}

crate::debug_fields!(VoiceOwnKeyTerms { held });

/// What a provider holds between the two halves of a start.
///
/// [`VoiceProviderService::begin`] returns one and [`VoiceProviderService::dispatch`] or
/// [`VoiceProviderService::abandon`] takes it back. A provider that writes nothing before it
/// dispatches holds nothing ([`StartAttempt::none`]); one that records the attempt first holds the
/// record's handle. What it holds is the provider's own, and dropping the attempt without either
/// call drops it, so a provider whose handle must undo something puts that in the handle's own
/// `Drop`.
pub struct StartAttempt {
    held: Option<Box<dyn std::any::Any + Send + Sync>>,
}

impl StartAttempt {
    /// An attempt that holds nothing: the provider writes nothing before it dispatches.
    #[must_use]
    pub fn none() -> Self {
        Self { held: None }
    }

    /// An attempt that holds `value`, the provider's own handle on what it recorded.
    #[must_use]
    pub fn holding<T: std::any::Any + Send + Sync>(value: T) -> Self {
        Self {
            held: Some(Box::new(value)),
        }
    }

    /// Takes back the handle this attempt holds, if it holds one of type `T`.
    #[must_use]
    pub fn into_held<T: std::any::Any>(self) -> Option<T> {
        self.held
            .and_then(|held| held.downcast::<T>().ok())
            .map(|held| *held)
    }
}

impl fmt::Debug for StartAttempt {
    /// That it exists and whether it holds anything, and never what it holds.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("StartAttempt")
            .field("holds", &self.held.is_some())
            .finish()
    }
}

/// Where a voice call is created: the managed broker, or the host's own provider account.
///
/// The interface is deliberately this small, because it is the seam every provider sits behind.
/// Nothing above it knows which one answered.
pub trait VoiceProviderService: Send + Sync + fmt::Debug {
    /// What a call started now would be: the model, the disclosure and, for the managed service,
    /// the rate and the limits.
    ///
    /// Reading it creates nothing and holds nothing. [`VoiceProviderTerms::Unquoted`] is a provider
    /// that publishes no terms: a person is quoted nothing for it.
    ///
    /// # Errors
    ///
    /// Returns a transport or protocol error, or the service's refusal, and an answer whose rate
    /// this client could not show a person.
    fn terms(&self) -> ServiceFuture<'_, VoiceProviderTerms>;

    /// Whether this provider's calls belong to the signed-in account.
    ///
    /// True for the managed service: its calls are made under the account, so an account change
    /// waits for them and ends them. False for a provider on the owner's own account, whose calls
    /// a sign-out neither waits for nor ends.
    fn account_bound(&self) -> bool;

    /// Whether a call on this provider is paid for with the host owner's own key.
    ///
    /// True only for the owner's own account: such a call is started only for a device the owner
    /// has given host-management authority. Nothing else answers true.
    fn spends_the_owners_key(&self) -> bool {
        false
    }

    /// The first half of a start: everything a provider writes down before it asks for a call.
    ///
    /// A provider that records an attempt does it here, so that the caller can check once more
    /// that the start is still wanted after the record exists and before anything is sent. The
    /// caller then calls [`dispatch`](Self::dispatch) with the attempt or, when it will not send,
    /// [`abandon`](Self::abandon).
    ///
    /// # Errors
    ///
    /// Returns the provider's refusal to start, or a transport or protocol error. Nothing was
    /// sent, and nothing is left recorded.
    fn begin<'a>(&'a self, request: &'a VoiceSessionRequest) -> ServiceFuture<'a, StartAttempt>;

    /// The second half of a start: creates one call from the caller's own SDP offer.
    ///
    /// # Errors
    ///
    /// Returns a transport or protocol error. A refusal by the service is an answer rather than
    /// an error: see [`VoiceStart::Refused`].
    fn dispatch<'a>(
        &'a self,
        attempt: StartAttempt,
        request: &'a VoiceSessionRequest,
    ) -> ServiceFuture<'a, VoiceStart>;

    /// Gives up an attempt that [`begin`](Self::begin) returned and nothing was sent for.
    ///
    /// # Errors
    ///
    /// Returns an error when the record could not be removed. The caller ignores it, because the
    /// start is over either way.
    fn abandon<'a>(&'a self, attempt: StartAttempt) -> ServiceFuture<'a, ()>;

    /// Ends one call and asks the service to finalise it.
    ///
    /// Idempotent: a repeat finishes whatever the first attempt could not. It never establishes
    /// final usage by itself, which only `session.closed` does.
    ///
    /// # Errors
    ///
    /// Returns a transport or protocol error.
    fn close<'a>(&'a self, call_id: &'a str) -> ServiceFuture<'a, VoiceClosure>;

    /// Whether the service still holds this call open.
    ///
    /// A service ends a call without its device: at the call's deadline, and when nothing has been
    /// on its control socket for a while. A host whose device went silent cannot be told so, and
    /// asks. `false` is an answer: the service holds no such call open for the account, or holds it
    /// closing. It creates nothing and ends nothing, and an answer is only as current as the read.
    ///
    /// A provider that has no way to know answers `true`: the call then ends at its own deadline.
    ///
    /// # Errors
    ///
    /// Returns a transport or protocol error, or the service's refusal. A caller then does not know
    /// and holds the call open.
    fn call_is_open<'a>(&'a self, call_id: &'a str) -> ServiceFuture<'a, bool>;

    /// Tells the provider that its caller has published the call `call_id`, which a start gave
    /// out, or refused it. A provider that holds the start open until then lets it go here; the
    /// call is the caller's from this point. It does nothing for a provider that holds nothing.
    fn start_published(&self, _call_id: &str) {}

    /// What this provider is, for a caller holding calls from more than one.
    ///
    /// A call identifier means something only to the provider that issued it, and two providers
    /// can name a call the same thing. A host that holds calls from both tells them apart by this
    /// and the identifier together, so it never ends one provider's call because another one
    /// named a call the same way. Two clients of the same service answer the same thing; the
    /// managed broker answers the origin it reaches.
    fn provider(&self) -> String;

    /// The host's handle on the side channel of one running call, for a provider whose call the
    /// host controls itself.
    ///
    /// A provider whose calls are controlled through a service of its own, as the managed broker's
    /// are, has none and answers `None`.
    fn host_control(
        &self,
        _call_id: &str,
    ) -> Option<std::sync::Arc<dyn super::host_call::HostCallControl>> {
        None
    }
}

/// One origin in the spelling this crate compares.
///
/// Lower case, and without the port a scheme implies. Nothing else is touched: an origin is
/// already a scheme, a host and an optional port by the time it is accepted.
fn normalised_origin(origin: &str) -> String {
    let lowered = origin.to_lowercase();
    let Some((scheme, rest)) = lowered
        .split_once("://")
        .map(|(scheme, rest)| (format!("{scheme}://"), rest.to_owned()))
    else {
        return lowered;
    };
    // The port, as a number rather than as the digits somebody wrote: `:0443` and `:443` are one
    // port, and the port a scheme implies is the same origin as no port at all.
    let (host, port) = match rest.rfind(':') {
        Some(at)
            if !rest[at + 1..].is_empty() && rest[at + 1..].chars().all(|c| c.is_ascii_digit()) =>
        {
            (rest[..at].to_owned(), rest[at + 1..].parse::<u32>().ok())
        }
        _ => (rest.clone(), None),
    };
    // A host is a host: nothing that could carry a path, a credential, a query, a fragment or an
    // escape is one, and an empty answer is what the caller refuses.
    // A host is letters, digits, hyphens and dots, or an address literal in brackets. Anything
    // else — an escape, a credential, a path, a space, a tab, another script — is not the spelling
    // this host compares, and an empty answer is what the caller refuses.
    let bracketed = host.starts_with('[') && host.ends_with(']');
    if host.is_empty()
        || (!bracketed
            && !host.chars().all(|character| {
                character.is_ascii_lowercase()
                    || character.is_ascii_digit()
                    || character == '-'
                    || character == '.'
            }))
    {
        return String::new();
    }
    // A host written as an address is the address, not its spelling: `[0:0:0:0:0:0:0:1]` and
    // `[::1]` are one host, and `127.1` is `127.0.0.1` written short. A second spelling of one
    // address would be a second service to a host that tells calls apart by their provider.
    let host = match host
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
    {
        Some(literal) => match literal.parse::<std::net::Ipv6Addr>() {
            Ok(address) => format!("[{address}]"),
            Err(_) => return String::new(),
        },
        // A host that looks like an address is an address, and an address has one spelling here
        // or none: four decimal parts. Anything else that is only digits, dots and the letters an
        // address can be written with is the same address written another way, and a second
        // spelling would be a second service to a host that tells calls apart by their provider.
        None if host.chars().all(|character| {
            character.is_ascii_hexdigit() || character == '.' || character == 'x'
        }) && host.chars().any(|character| character.is_ascii_digit()) =>
        {
            match host.parse::<std::net::Ipv4Addr>() {
                Ok(address) if address.to_string() == host => host,
                _ => return String::new(),
            }
        }
        None => host,
    };
    let implied = match scheme.as_str() {
        "https://" => Some(443),
        "http://" => Some(80),
        _ => None,
    };
    match port {
        Some(port) if Some(port) != implied => format!("{scheme}{host}:{port}"),
        _ => format!("{scheme}{host}"),
    }
}

#[cfg(test)]
mod origin_tests {
    use super::normalised_origin;

    /// KR-REQ-15.01: two clients of one service are one provider, whatever spelling each was
    /// configured with, and a client of another service is not.
    #[test]
    fn one_service_has_one_identity() {
        let canonical = normalised_origin("https://reach.example");
        for spelling in [
            "https://reach.example",
            "https://reach.example:443",
            "https://reach.example:0443",
            "HTTPS://Reach.Example",
        ] {
            assert_eq!(normalised_origin(spelling), canonical, "{spelling}");
        }
        assert_eq!(
            normalised_origin("http://[0:0:0:0:0:0:0:1]"),
            normalised_origin("http://[::1]")
        );
        assert_eq!(
            normalised_origin("http://127.1"),
            String::new(),
            "an address written short is not the one spelling this host compares"
        );
        assert!(normalised_origin("http://0x7f.0.0.1").is_empty());
        assert!(normalised_origin("http://0x7f000001").is_empty());
        assert!(normalised_origin("https://reach.\texample").is_empty());
        assert_eq!(
            normalised_origin("http://127.0.0.1"),
            "http://127.0.0.1".to_owned()
        );
        assert!(normalised_origin("https://%72each.example").is_empty());
        assert!(normalised_origin("https://user@reach.example").is_empty());
        assert!(normalised_origin("https://reach.example/path").is_empty());
        assert_ne!(
            normalised_origin("https://reach.example"),
            normalised_origin("https://other.example")
        );
        assert_ne!(
            normalised_origin("https://reach.example"),
            normalised_origin("https://reach.example:8443")
        );
    }
}

/// The managed voice broker client.
#[derive(Clone)]
pub struct ManagedVoiceBroker {
    origin: String,
    http: Arc<dyn ServiceHttp>,
    tokens: Arc<dyn AccountTokenSource>,
    /// The clock a request's `send_by` is read on. A broker that has none sends no request that
    /// names a limit.
    clock: Option<Arc<dyn ContinuousClock>>,
}

impl fmt::Debug for ManagedVoiceBroker {
    /// The origin as a diagnostic names one: an address may carry a user name and a password in
    /// front of its host.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ManagedVoiceBroker")
            .field("origin", &Shown::address(&self.origin))
            .finish_non_exhaustive()
    }
}

impl ManagedVoiceBroker {
    /// Builds a client against one origin.
    ///
    /// # Errors
    ///
    /// Returns an error when the origin is not an absolute HTTPS or HTTP address without a
    /// trailing slash, because a path built from it would otherwise be addressed somewhere else.
    pub fn new(
        origin: impl Into<String>,
        http: Arc<dyn ServiceHttp>,
        tokens: Arc<dyn AccountTokenSource>,
    ) -> Result<Self> {
        let origin = origin.into();
        if !(origin.starts_with("https://") || origin.starts_with("http://"))
            || origin.ends_with('/')
        {
            return Err(local(
                "a broker origin is an absolute address with no trailing slash",
            ));
        }
        // One service, one spelling. A call identifier means something only to the service that
        // issued it, so a host holding calls from more than one tells them apart by the origin;
        // two spellings of one address would be two services to it and one to everybody else.
        // Rather than guess which spellings mean the same address — a host written as a name, as
        // a shortened address literal or in another script all can — this refuses anything but
        // the one spelling it compares.
        if origin != normalised_origin(&origin) {
            return Err(local(
                "a broker origin is written in lower case, without the port its scheme implies \
                 and with an address literal in its canonical form",
            ));
        }
        if origin
            .split_once("://")
            .is_some_and(|(_, host)| !host.is_ascii())
        {
            return Err(local(
                "a broker origin's host is written in ASCII; an internationalised name is given \
                 in its encoded form",
            ));
        }
        Ok(Self {
            origin,
            http,
            tokens,
            clock: None,
        })
    }

    /// Gives the broker the continuous clock that a request's `send_by` is read on.
    ///
    /// It has to be the clock the limit was taken from: two clocks have two anchors, and an instant
    /// of one means nothing on the other.
    #[must_use]
    pub fn with_continuous_clock(mut self, clock: Arc<dyn ContinuousClock>) -> Self {
        self.clock = Some(clock);
        self
    }

    /// The origin this client addresses.
    #[must_use]
    pub fn origin(&self) -> &str {
        &self.origin
    }

    /// The value of the `authorization` header a request carries.
    async fn authorisation(&self) -> Result<String> {
        let token = self.tokens.token(VOICE_SCOPE).await?;
        // The one place the token is read. It goes into a header value and nowhere else: not into
        // the URL, not into the body, and not into any error this function returns.
        Ok(format!("Bearer {}", token.expose()))
    }

    /// Sends one authorised request and returns what came back.
    async fn exchange(&self, path: &str, body: Vec<u8>) -> Result<ServiceHttpAnswer> {
        let authorisation = self.authorisation().await?;
        let url = format!("{}{path}", self.origin);
        self.http
            .post_json(
                &url,
                &body,
                &[ServiceHeader::secret(
                    "authorization",
                    authorisation.as_str(),
                )],
            )
            .await
    }

    /// Reads one authorised address and returns what came back, waiting at most `within` for the
    /// service's answer.
    ///
    /// The limit is on the read alone. The token is taken first, under the account transport's own
    /// deadlines, because a token request that is stopped part way can leave a refresh that the
    /// service made and this host did not keep.
    async fn read(&self, path: &str, within: std::time::Duration) -> Result<ServiceHttpAnswer> {
        let authorisation = self.authorisation().await?;
        let url = format!("{}{path}", self.origin);
        tokio::time::timeout(
            within,
            self.http.get_json(
                &url,
                &[ServiceHeader::secret(
                    "authorization",
                    authorisation.as_str(),
                )],
            ),
        )
        .await
        .map_err(|_| {
            ClientError::refusal(
                ErrorCode::UpstreamUnavailable,
                Shown::said("the managed service did not answer in time"),
            )
        })?
    }

    /// Sends one authorised request and returns the `data` of its envelope.
    async fn call(&self, path: &str, body: Vec<u8>) -> Result<serde_json::Value> {
        let answer = self.exchange(path, body).await?;
        data_of(&answer)
    }
}

/// The refusal for a start whose send limit was reached before its request was written. Nothing
/// was sent; the person's next start can work.
pub(super) fn not_sent_in_time() -> ClientError {
    ClientError::refusal(
        ErrorCode::UpstreamUnavailable,
        Shown::said(
            "Nothing was started. This host waited too long before it could ask the voice \
             service, so it did not ask. A later start can work.",
        ),
    )
}

/// The gate a request's send limit sets, or `None` where the request names no limit. Every
/// provider takes its gate here and keeps it with [`SendGate::passed`], so the limit is compared
/// in one place and read on one clock. A limit that no clock can read is not one that can be kept,
/// so it is refused as a limit that was reached.
pub(super) fn send_gate(
    send_by: Option<ContinuousInstant>,
    clock: Option<&Arc<dyn ContinuousClock>>,
) -> Result<Option<SendGate>> {
    let Some(by) = send_by else {
        return Ok(None);
    };
    let Some(clock) = clock else {
        return Err(not_sent_in_time());
    };
    Ok(Some(SendGate {
        by,
        clock: Arc::clone(clock),
    }))
}

impl VoiceProviderService for ManagedVoiceBroker {
    fn terms(&self) -> ServiceFuture<'_, VoiceProviderTerms> {
        Box::pin(async move {
            // An empty object. The service refuses any member, because a member it ignored would
            // leave a caller believing it had asked for something.
            let data = self.call(VOICE_METADATA_PATH, b"{}".to_vec()).await?;
            read_metadata(data).map(VoiceProviderTerms::Managed)
        })
    }

    fn account_bound(&self) -> bool {
        true
    }

    fn provider(&self) -> String {
        // The origin this client reaches, in one spelling. Two clients of the same service are the
        // same provider however each was configured, and a client of another service is not, so
        // the spelling a caller happened to write must not decide whose call is whose.
        normalised_origin(&self.origin)
    }

    fn begin<'a>(&'a self, _request: &'a VoiceSessionRequest) -> ServiceFuture<'a, StartAttempt> {
        // The managed service holds an attempt on its own side and keeps its answer to a repeat,
        // so this host writes nothing before it asks.
        Box::pin(async { Ok(StartAttempt::none()) })
    }

    fn abandon<'a>(&'a self, _attempt: StartAttempt) -> ServiceFuture<'a, ()> {
        Box::pin(async { Ok(()) })
    }

    fn dispatch<'a>(
        &'a self,
        _attempt: StartAttempt,
        request: &'a VoiceSessionRequest,
    ) -> ServiceFuture<'a, VoiceStart> {
        Box::pin(async move {
            let body = serde_json::to_vec(&request.body()?).map_err(|error| {
                local(crate::shown!(
                    "a request could not be written: {}",
                    Shown::json(&error)
                ))
            })?;
            // Read rather than classified into an error: a creation has three outcomes and two of
            // them arrive as refusals on this wire. Turning an unknown creation into an error here
            // would leave a caller with a failure it might retry.
            let Some(gate) = send_gate(request.send_by, self.clock.as_ref())? else {
                let answer = self.exchange(VOICE_SESSIONS_PATH, body).await?;
                return Ok(read_start_answer(&answer));
            };
            // The token step runs to its end and is never timed: a token request that is stopped
            // part way can leave a refresh that the service made and this host did not keep. The
            // limit is checked after it, and after the transport's own setup, immediately before
            // the write. A limit that is reached sends nothing.
            let authorisation = self.authorisation().await?;
            let url = format!("{}{VOICE_SESSIONS_PATH}", self.origin);
            let answer = self
                .http
                .post_json_by(
                    &url,
                    &body,
                    &[ServiceHeader::secret(
                        "authorization",
                        authorisation.as_str(),
                    )],
                    &gate,
                )
                .await?
                .ok_or_else(not_sent_in_time)?;
            Ok(read_start_answer(&answer))
        })
    }

    fn close<'a>(&'a self, call_id: &'a str) -> ServiceFuture<'a, VoiceClosure> {
        Box::pin(async move {
            let data = self
                .call(&voice_close_path(call_id), b"{}".to_vec())
                .await?;
            serde_json::from_value(data).map_err(|error| {
                unreadable(
                    200,
                    crate::shown!(
                        "this client cannot read its closure answer: {}",
                        Shown::json(&error)
                    ),
                )
            })
        })
    }

    fn call_is_open<'a>(&'a self, call_id: &'a str) -> ServiceFuture<'a, bool> {
        Box::pin(async move {
            let answer = self.read(VOICE_CURRENT_PATH, CALL_READ_WITHIN).await?;
            // An account with no call open is an answer to this question, not a failure of it.
            if names_no_call(&answer) {
                return Ok(false);
            }
            // The refusal a service gives names its own reason, and an answer that is a success in
            // its body and not in its status is not one this client acts on: only a 200 describes
            // the account's call.
            let data = data_of(&answer)?;
            if answer.status != 200 {
                return Err(unreadable(
                    answer.status,
                    "the call its account has was not described by a plain success",
                ));
            }
            let current: CurrentCall = serde_json::from_value(data).map_err(|error| {
                unreadable(
                    200,
                    crate::shown!(
                        "this client cannot read the call its account has: {}",
                        Shown::json(&error)
                    ),
                )
            })?;
            // The account's open call is another call, or this one on its way out: this one is
            // over. A state this client does not know is read as open, because the call then ends
            // at its own deadline and no sooner than the service says.
            Ok(current.call_id == call_id && current.state != "closing")
        })
    }
}

/// The call an account has open, as the service describes it.
///
/// Only what the question needs is read: which call it is and what it is doing.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CurrentCall {
    call_id: String,
    state: String,
}

/// The words the service gives, with the code `NOT_FOUND`, when the account it was asked about has
/// no call open.
///
/// The service answers an address it does not serve with the same status and code and other words,
/// so the status and the code alone do not say that the account has no call. A call is read as over
/// only on the service's own sentence for that: a service that words it differently leaves every
/// call open until its own deadline, which ends it.
///
/// Delete this sentence, and read the answer by a reason the service names, when the service names
/// one.
const NO_CALL_ANSWER: &str = "This account has no managed call.";

/// Whether the service answered that the account has no call open.
///
/// Read from the answer's own words: a 404 that carries the service's `NOT_FOUND` for this route in
/// its envelope, and not one from something in front of it or the service's answer for an address
/// it does not serve.
fn names_no_call(answer: &ServiceHttpAnswer) -> bool {
    #[derive(Deserialize)]
    struct Envelope {
        ok: bool,
        error: Option<Named>,
    }

    #[derive(Deserialize)]
    struct Named {
        code: String,
        message: String,
    }

    answer.status == 404
        && super::json::read::<Envelope>(&answer.body).is_ok_and(|envelope| {
            !envelope.ok
                && envelope.error.is_some_and(|error| {
                    error.code == "NOT_FOUND" && error.message == NO_CALL_ANSWER
                })
        })
}

/// A start the service answered with a success this client cannot read: the call may be running,
/// so it is an unknown creation.
fn unreadable_start(attempt_id: Option<String>) -> VoiceStart {
    VoiceStart::CreationUnknown {
        attempt_id,
        message: "The managed service answered this start with something this client cannot \
                  read, so the call may have started."
            .to_owned(),
    }
}

/// A start whose answer a gateway lost: the call may have started, so it is an unknown creation.
fn lost_start() -> VoiceStart {
    VoiceStart::CreationUnknown {
        attempt_id: None,
        message: "The answer to this start was lost on its way back, so the call may have started."
            .to_owned(),
    }
}

/// Reads the service's terms, and refuses a rate this client could not show a person.
///
/// A start names the version of the rate a person was shown, so a quote that cannot be shown is
/// one that could never be accepted: carrying it on would put a Start in front of somebody with
/// nothing to agree to.
fn read_metadata(data: serde_json::Value) -> Result<VoiceMetadata> {
    let metadata: VoiceMetadata = serde_json::from_value(data).map_err(|error| {
        unreadable(
            200,
            crate::shown!("this client cannot read its terms: {}", Shown::json(&error)),
        )
    })?;
    if !metadata.rate.readable() {
        return Err(unreadable(
            200,
            "its terms quote a rate this client cannot show",
        ));
    }
    Ok(metadata)
}

/// The `data` of a service envelope, or the refusal it carried.
///
/// A voice refusal carries the ordinary service code and the voice reason beside it, and the
/// reason is what a caller acts on: an unknown creation is a state rather than a failure, and an
/// exhausted allowance comes with the paths that still work. A text that names one member twice
/// anywhere is neither an answer nor a refusal ([`super::json::read`]).
fn data_of(answer: &ServiceHttpAnswer) -> Result<serde_json::Value> {
    #[derive(Deserialize)]
    struct Envelope {
        ok: bool,
        #[serde(default)]
        data: Option<serde_json::Value>,
        #[serde(default)]
        error: Option<Refusal>,
    }

    #[derive(Deserialize)]
    struct Refusal {
        code: String,
        message: String,
        #[serde(default)]
        reason: Option<VoiceRefusalReason>,
    }

    let envelope = super::json::read::<Envelope>(&answer.body).map_err(|fault| {
        unreadable(
            answer.status,
            crate::shown!("its answer is not one this client reads: {}", fault),
        )
    })?;

    if envelope.ok {
        return envelope
            .data
            .ok_or_else(|| unreadable(answer.status, "its answer carries no data"));
    }

    let Some(refusal) = envelope.error else {
        return Err(unreadable(answer.status, "its refusal names no error"));
    };

    Err(ClientError::Refused {
        service_code: super::signed::named_code(&refusal.code),
        alternatives: super::alternatives::Alternatives::none(),
        error: crate::error::refusal(
            classify(&refusal.code, refusal.reason, answer.status),
            Shown::service(&ServiceMessage::from_refusal(refusal.message)),
        ),
        retry_after_seconds: None,
        action: action_for(refusal.reason),
    })
}

/// Reads one creation answer, whichever of the three things it is.
///
/// The service reports an unknown creation and an unavailable service as refusals with a voice
/// reason, and this is where the reason becomes the state a caller branches on. It is separate
/// from [`VoiceProviderService::dispatch`] so a caller holding an answer from anywhere, a recorded
/// exchange or a self-hosted broker, reads it the same way.
///
/// A success this client cannot read is an unknown creation: the service answers a start with
/// success once it has created the call and holds its reservation, so a call may be running behind
/// it. That is an `ok` answer whose call this client cannot read, which names the attempt where the
/// call names one that can be read, and a success status whose body is not the service's envelope.
/// Any other answer this client cannot read is a refusal for a reason it does not know, which
/// nothing asks again for either. A text that names one member twice anywhere is one this client
/// cannot read ([`super::json::read`]): which call is running, or why none is, would depend on the
/// reader.
#[must_use]
pub fn read_start_answer(answer: &ServiceHttpAnswer) -> VoiceStart {
    #[derive(Deserialize)]
    struct Envelope {
        ok: bool,
        #[serde(default)]
        data: Option<serde_json::Value>,
        #[serde(default)]
        error: Option<serde_json::Value>,
    }

    let Ok(envelope) = super::json::read::<Envelope>(&answer.body) else {
        // A gateway in front of the service answers 502 or 504 when the service's answer did not
        // reach it, which it can say after the service started the call.
        if matches!(answer.status, 502 | 504) {
            return lost_start();
        }
        // A success status says the service answered the start, and it answers success once the
        // call exists.
        if (200..300).contains(&answer.status) {
            return unreadable_start(None);
        }
        return refused(
            VoiceRefusalReason::Unrecognised,
            "The managed service answered something this client cannot read.".to_owned(),
        );
    };

    // The service's own refusal names its code. An envelope without one, on the statuses a gateway
    // gives when the service's answer did not reach it, is not the service's answer.
    let refusal_named = !envelope.ok
        && envelope
            .error
            .as_ref()
            .and_then(|error| error.get("code"))
            .is_some_and(serde_json::Value::is_string);
    if matches!(answer.status, 502 | 504) && !refusal_named {
        return lost_start();
    }

    if envelope.ok {
        let data = envelope.data.unwrap_or(serde_json::Value::Null);
        // The one member a later reconciliation names the attempt by, read on its own. The text
        // named no member twice, so it is the only one there is.
        let attempt_id = data
            .get("attemptId")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned);
        return match serde_json::from_value::<VoiceSession>(data) {
            Ok(session) => VoiceStart::Started(Box::new(session)),
            Err(_) => unreadable_start(attempt_id),
        };
    }

    let error = envelope.error.unwrap_or(serde_json::Value::Null);
    let reason = error
        .get("reason")
        .and_then(|value| serde_json::from_value::<VoiceRefusalReason>(value.clone()).ok())
        .unwrap_or(VoiceRefusalReason::Unrecognised);
    // The service's words, and each path it names, become shown text in the one place that
    // removes what a terminal acts on.
    let said =
        |text: &str| Shown::service(&ServiceMessage::from_refusal(text.to_owned())).into_string();
    let message = said(
        error
            .get("message")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("Managed voice could not start this call."),
    );
    let attempt_id = error
        .get("attemptId")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned);
    let call_id = error
        .get("callId")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned);

    if reason == VoiceRefusalReason::CreationUnknown {
        // A state, not an error code. Nothing here retries, and the caller may not either.
        return VoiceStart::CreationUnknown {
            attempt_id,
            message,
        };
    }

    if reason == VoiceRefusalReason::RateChanged {
        // The quote as it is now, which is what a person is shown before they decide again.
        // Without a readable one this stays an ordinary refusal: a rate nobody can be shown is
        // not one anybody can accept.
        if let Some(rate) = error
            .get("rate")
            .and_then(|value| serde_json::from_value::<VoiceRateQuote>(value.clone()).ok())
            .filter(VoiceRateQuote::readable)
        {
            return VoiceStart::RateChanged {
                rate,
                message,
                call_id,
            };
        }
    }

    VoiceStart::Refused(Box::new(VoiceRefusal {
        reason,
        message,
        alternatives: error
            .get("alternatives")
            .and_then(serde_json::Value::as_array)
            .map(|entries| {
                entries
                    .iter()
                    .filter_map(serde_json::Value::as_str)
                    .map(said)
                    .collect()
            })
            .unwrap_or_default(),
        attempt_id,
        call_id,
    }))
}

fn refused(reason: VoiceRefusalReason, message: String) -> VoiceStart {
    VoiceStart::Refused(Box::new(VoiceRefusal {
        reason,
        message,
        alternatives: Vec::new(),
        attempt_id: None,
        call_id: None,
    }))
}

/// The protocol code one refusal means.
fn classify(code: &str, reason: Option<VoiceRefusalReason>, status: u16) -> ErrorCode {
    match reason {
        Some(VoiceRefusalReason::CreationUnknown) => ErrorCode::OutcomeUnknown,
        Some(VoiceRefusalReason::ServiceCapacity) => ErrorCode::ServiceCapacity,
        Some(VoiceRefusalReason::AccountAllowance) => ErrorCode::QuotaExceeded,
        Some(VoiceRefusalReason::NotConfigured) => ErrorCode::HostNotConfigured,
        Some(VoiceRefusalReason::Unauthorised) => ErrorCode::PermissionDenied,
        Some(VoiceRefusalReason::SessionInProgress) => ErrorCode::SessionLimit,
        Some(VoiceRefusalReason::ProviderRefused | VoiceRefusalReason::ReadinessUnavailable) => {
            ErrorCode::UpstreamUnavailable
        }
        _ => match code {
            "UNAUTHENTICATED" | "FORBIDDEN" => ErrorCode::PermissionDenied,
            "RATE_LIMITED" => ErrorCode::RateLimited,
            "QUOTA_EXHAUSTED" => ErrorCode::QuotaExceeded,
            "NOT_CONFIGURED" => ErrorCode::HostNotConfigured,
            "INTERNAL" => ErrorCode::UpstreamUnavailable,
            _ if status >= 500 => ErrorCode::UpstreamUnavailable,
            _ => ErrorCode::InvalidArgument,
        },
    }
}

/// What a person does about one refusal.
fn action_for(reason: Option<VoiceRefusalReason>) -> UserAction {
    match reason {
        Some(VoiceRefusalReason::Unauthorised) => UserAction::SignIn,
        Some(VoiceRefusalReason::NotConfigured) => UserAction::FixConfiguration,
        Some(VoiceRefusalReason::InvalidRequest) => UserAction::Update,
        _ => UserAction::Wait,
    }
}

/// An answer this client could not read, classified by the status that carried it.
fn unreadable(status: u16, what: impl Into<Shown>) -> ClientError {
    let code = if (200..300).contains(&status) {
        ErrorCode::OutcomeUnknown
    } else if status >= 500 || status == 408 || status == 429 {
        ErrorCode::UpstreamUnavailable
    } else {
        ErrorCode::HostNotConfigured
    };
    ClientError::refusal(
        code,
        crate::shown!(
            "the managed service answered {} and {}",
            status,
            what.into()
        ),
    )
}

/// A request this client could not build, which is a local fault rather than an answer.
fn local(message: impl Into<Shown>) -> ClientError {
    ClientError::refusal(ErrorCode::InvalidArgument, message.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::account::AccountToken;

    #[test]
    fn a_rendering_of_a_call_carries_neither_its_offer_its_answer_nor_what_was_said() {
        use crate::services::rendering::{NEVER_RENDERED, renders_only};

        // A session description carries the connection's ICE credentials, and what a person said
        // to a call is the content of the request. Neither is a fact about the call.
        let offer = format!("v=0\r\na=ice-pwd:{NEVER_RENDERED}\r\n");
        let request = VoiceSessionRequest {
            offer_sdp: offer.clone(),
            host_id: "33333333-3333-3333-3333-333333333333".to_owned(),
            duration_seconds: 300,
            reasoning_budget_minor: Some(500),
            device_id: Some("44444444-4444-4444-4444-444444444444".to_owned()),
            action_id: kr_protocol::ids::ActionId::new(
                kr_transport::random::fresh_uuid_v4().expect("an identifier"),
            ),
            expected_rate_version: Some("2026-09-a".to_owned()),
            accepted_rate: None,
            send_by: None,
        };
        renders_only(
            &request,
            &format!(
                r#"VoiceSessionRequest{{duration_seconds:300,expected_rate_version:Some("<present>"),send_by:None,offer_sdp_bytes:{},..}}"#,
                offer.len()
            ),
        );

        let answer_sdp = format!("v=0\r\na=ice-pwd:{NEVER_RENDERED}\r\n");
        let session: VoiceSession = serde_json::from_value(serde_json::json!({
            "callId": "call-1",
            "attemptId": "attempt-1",
            "providerSessionId": "provider-1",
            "answerSdp": answer_sdp,
            "model": "a-model",
            "closesAt": "2026-09-21T10:00:00Z",
            "reservationEndsAt": "2026-09-21T10:05:00Z",
            "controlPath": "/api/voice/control",
            "heartbeatSeconds": 10,
            "sidebandReady": true,
            "hold": {
                "reservationId": "res-1", "reserved": "300", "ceiling": "500",
                "deadline": "2026-09-21T10:05:00Z"
            },
            "reasoningHold": serde_json::Value::Null,
            "rate": {
                "version": "1", "minorUnitsPerSecond": "2", "minimumSeconds": 60, "currency": "USD"
            },
            "latency": { "creationToAnswerMs": 120, "sidebandReadyMs": 40 },
            "replayed": false,
            "disclosure": []
        }))
        .expect("a session");
        renders_only(
            &session,
            &format!(
                r#"VoiceSession{{answer_sdp_bytes:{},replayed:false,..}}"#,
                answer_sdp.len()
            ),
        );

        // And the answer that carries the session renders through it rather than round it.
        let started = VoiceStart::Started(Box::new(session));
        assert!(!format!("{started:?}").contains(NEVER_RENDERED));
        assert!(!format!("{started:#?}").contains(NEVER_RENDERED));

        let frame = VoiceContextFrame::new(
            "request-1",
            VoiceCommand::Instructions,
            None,
            Some(NEVER_RENDERED.to_owned()),
        )
        .expect("a context request");
        renders_only(
            &frame,
            &format!(
                r#"VoiceContextFrame{{command:Instructions,delegation:None,content_bytes:{},..}}"#,
                NEVER_RENDERED.len()
            ),
        );
    }

    #[test]
    fn an_account_token_never_prints_itself() {
        let token = AccountToken::new("a-secret-value").expect("a token");
        let rendered = format!("{token:?}");
        assert!(!rendered.contains("a-secret-value"), "{rendered}");
        assert_eq!(token.expose(), "a-secret-value");
    }

    #[test]
    fn a_token_that_could_not_be_a_header_value_is_refused_without_quoting_it() {
        let error = AccountToken::new("line\nbreak").expect_err("refused");
        assert!(!error.to_string().contains("line"));
        assert!(AccountToken::new("").is_err());
    }

    #[test]
    fn an_unknown_creation_is_a_state_and_never_a_retry() {
        let answer = ServiceHttpAnswer {
            status: 503,
            body: br#"{"ok":false,"error":{"code":"INTERNAL","reason":"creation_unknown",
                "message":"The provider may hold a session for that attempt.",
                "attemptId":"attempt-1"}}"#
                .to_vec(),
        };
        let start = read_start_answer(&answer);
        assert!(matches!(
            &start,
            VoiceStart::CreationUnknown { attempt_id, .. }
                if attempt_id.as_deref() == Some("attempt-1")
        ));
        assert!(
            !start.may_ask_again(),
            "an unknown creation is never retried"
        );
    }

    /// KR-REQ-23.57: a gateway's 502 or 504 with no envelope of the service's can follow the
    /// service starting the call, so the start is an unknown creation, never a refusal a person
    /// could take for nothing having started. The controls: the service's own refusal on a 502 is
    /// read as the service said, and the terms and a closure, which are safe to ask for again,
    /// stay transient on a 503 and on a gateway's 502 or 504 alike.
    #[test]
    fn kr_req_23_57_a_gateway_that_lost_a_starts_answer_leaves_the_creation_unknown() {
        for status in [502, 504] {
            for body in [
                &b"<html><body>Bad Gateway</body></html>"[..],
                &b""[..],
                &br#"{"message":"The upstream did not answer."}"#[..],
                // An envelope with no refusal of the service's in it is not the service's answer.
                &br#"{"ok":false}"#[..],
                &br#"{"ok":false,"error":{"message":"No code."}}"#[..],
                &br#"{"ok":true}"#[..],
            ] {
                let start = read_start_answer(&ServiceHttpAnswer {
                    status,
                    body: body.to_vec(),
                });
                assert!(
                    matches!(
                        start,
                        VoiceStart::CreationUnknown {
                            attempt_id: None,
                            ..
                        }
                    ),
                    "{status}: {start:?}"
                );
                assert!(!start.may_ask_again());
            }
        }

        // The service's own refusal on a 502 is read as the service's.
        let start = read_start_answer(&ServiceHttpAnswer {
            status: 502,
            body: br#"{"ok":false,"error":{"code":"INTERNAL","reason":"provider_refused",
                "message":"The provider refused the call."}}"#
                .to_vec(),
        });
        let VoiceStart::Refused(refusal) = &start else {
            panic!("the service's refusal: {start:?}");
        };
        assert_eq!(refusal.reason, VoiceRefusalReason::ProviderRefused);

        // The terms and a closure are safe to ask for again, whoever gave up.
        for status in [502, 503, 504] {
            let error = data_of(&ServiceHttpAnswer {
                status,
                body: b"<html><body>Unavailable</body></html>".to_vec(),
            })
            .expect_err("no envelope");
            assert_eq!(error.code(), ErrorCode::UpstreamUnavailable, "{status}");
        }
    }

    #[test]
    fn a_capacity_refusal_carries_the_paths_that_still_work() {
        let answer = ServiceHttpAnswer {
            status: 503,
            body: br#"{"ok":false,"error":{"code":"INTERNAL","reason":"service_capacity",
                "message":"Managed capacity is spent.",
                "alternatives":["Use your own provider credential."]}}"#
                .to_vec(),
        };
        let VoiceStart::Refused(refusal) = read_start_answer(&answer) else {
            panic!("a refusal");
        };
        assert_eq!(refusal.reason, VoiceRefusalReason::ServiceCapacity);
        assert_eq!(refusal.alternatives.len(), 1);
    }

    /// KR-REQ-17.48: the words of a refused start and each path it names are shown text, so what a
    /// terminal acts on is removed from the words and from every path alike, and the rest stays as
    /// the service wrote it.
    #[test]
    fn kr_req_17_48_a_refused_starts_words_and_paths_lose_what_a_terminal_acts_on() {
        let answer = ServiceHttpAnswer {
            status: 503,
            body: br#"{"ok":false,"error":{"code":"INTERNAL","reason":"service_capacity",
                "message":"Managed capacity\u001b[31m is spent.",
                "alternatives":["Use \u001b[2Jyour own provider credential.","A path of its own."]}}"#
                .to_vec(),
        };
        let VoiceStart::Refused(refusal) = read_start_answer(&answer) else {
            panic!("a refusal");
        };
        assert_eq!(refusal.message, "Managed capacity[31m is spent.");
        assert_eq!(
            refusal.alternatives,
            ["Use [2Jyour own provider credential.", "A path of its own."]
        );
    }

    #[test]
    fn a_reason_this_build_does_not_know_is_recorded_rather_than_guessed_at() {
        let answer = ServiceHttpAnswer {
            status: 400,
            body: br#"{"ok":false,"error":{"code":"INVALID_REQUEST","reason":"something_new",
                "message":"A newer service."}}"#
                .to_vec(),
        };
        let VoiceStart::Refused(refusal) = read_start_answer(&answer) else {
            panic!("a refusal");
        };
        assert_eq!(refusal.reason, VoiceRefusalReason::Unrecognised);
    }

    /// KR-REQ-15.07: a success this client cannot read is an unknown creation. The service answers
    /// a start with success once it has created the call and holds its reservation, so a success
    /// whose call cannot be read, or a success status whose body is not the service's envelope, may
    /// have a call running behind it: never a refusal a person could take for nothing having
    /// started, and never asked again by itself. The attempt is named where the call names one
    /// that can be read.
    #[test]
    fn kr_req_15_07_a_success_this_client_cannot_read_is_an_unknown_creation() {
        let unknown = |start: &VoiceStart, attempt: Option<&str>| {
            assert!(
                matches!(
                    start,
                    VoiceStart::CreationUnknown { attempt_id, .. }
                        if attempt_id.as_deref() == attempt
                ),
                "{attempt:?}: {start:?}"
            );
            assert!(!start.may_ask_again(), "{start:?}");
        };
        let session: serde_json::Value =
            serde_json::from_str(&session_answer()).expect("the session answer");

        // A call this client cannot read, which names its attempt.
        let mut missing = session.clone();
        missing["data"]
            .as_object_mut()
            .expect("the call")
            .remove("answerSdp");
        let mut mistyped = session.clone();
        mistyped["data"]["heartbeatSeconds"] = serde_json::json!("ten");
        for answer in [missing, mistyped] {
            let start = read_start_answer(&ServiceHttpAnswer {
                status: 200,
                body: answer.to_string().into_bytes(),
            });
            unknown(&start, Some("attempt-1"));
        }

        // A success that names no attempt this client can read.
        for body in [
            serde_json::json!({"ok": true}),
            serde_json::json!({"ok": true, "data": null}),
            serde_json::json!({"ok": true, "data": "a call"}),
            serde_json::json!({"ok": true, "data": {"callId": "call-1", "attemptId": 7}}),
        ] {
            let start = read_start_answer(&ServiceHttpAnswer {
                status: 200,
                body: body.to_string().into_bytes(),
            });
            unknown(&start, None);
        }

        // A success status whose body is not the service's envelope.
        let truncated = session_answer();
        let truncated = &truncated[..truncated.len() / 2];
        for status in [200, 201] {
            for body in [
                &b"<html><body>OK</body></html>"[..],
                &b""[..],
                truncated.as_bytes(),
            ] {
                let start = read_start_answer(&ServiceHttpAnswer {
                    status,
                    body: body.to_vec(),
                });
                unknown(&start, None);
            }
        }
    }

    /// The controls: an answer that is not a success stays a refusal when this client cannot read
    /// it, whatever status carried it short of a gateway's.
    #[test]
    fn an_unreadable_answer_that_is_not_a_success_stays_a_refusal() {
        for status in [400, 403, 503] {
            for body in [&b"<html><body>No</body></html>"[..], &b""[..]] {
                let start = read_start_answer(&ServiceHttpAnswer {
                    status,
                    body: body.to_vec(),
                });
                let VoiceStart::Refused(refusal) = &start else {
                    panic!("{status}: a refusal: {start:?}");
                };
                assert_eq!(refusal.reason, VoiceRefusalReason::Unrecognised);
            }
        }
    }

    /// A session as the service answers a start with it, in the text it arrives as.
    fn session_answer() -> String {
        serde_json::json!({
            "ok": true,
            "data": {
                "callId": "call-1",
                "attemptId": "attempt-1",
                "providerSessionId": "provider-1",
                "answerSdp": "v=0\r\n",
                "model": "a-model",
                "closesAt": "2026-09-21T10:00:00Z",
                "reservationEndsAt": "2026-09-21T10:05:00Z",
                "controlPath": "/api/voice/control",
                "heartbeatSeconds": 10,
                "sidebandReady": true,
                "hold": {
                    "reservationId": "res-1", "reserved": "300", "ceiling": "500",
                    "deadline": "2026-09-21T10:05:00Z"
                },
                "reasoningHold": serde_json::Value::Null,
                "rate": {
                    "version": "1", "minorUnitsPerSecond": "2", "minimumSeconds": 60,
                    "currency": "USD"
                },
                "latency": { "creationToAnswerMs": 120, "sidebandReadyMs": 40 },
                "replayed": false,
                "disclosure": []
            }
        })
        .to_string()
    }

    /// KR-REQ-04.19: a session answer that names one member twice is not a call this client
    /// reads. Which call is running would depend on the reader, so no call is read from it, and
    /// nothing in it is either: it is a success this client cannot read, an unknown creation that
    /// names no attempt, and nothing asks again with the same offer.
    #[test]
    fn a_session_answer_that_names_a_member_twice_is_not_a_call_this_client_reads() {
        let answer = session_answer();
        let repeated = answer.replacen(
            r#""callId":"call-1""#,
            r#""callId":"call-1","callId":"call-2""#,
            1,
        );
        assert_ne!(
            repeated, answer,
            "the session names its call once to begin with"
        );
        let start = read_start_answer(&ServiceHttpAnswer {
            status: 200,
            body: repeated.into_bytes(),
        });
        assert!(
            matches!(
                start,
                VoiceStart::CreationUnknown {
                    attempt_id: None,
                    ..
                }
            ),
            "not a call this client reads: {start:?}"
        );
        assert!(!start.may_ask_again());

        // The control: the same answer naming it once is the call.
        let start = read_start_answer(&ServiceHttpAnswer {
            status: 200,
            body: answer.into_bytes(),
        });
        assert_eq!(
            start.session().map(|session| session.call_id.as_str()),
            Some("call-1")
        );
    }

    /// KR-REQ-04.19: a refusal that names its reason twice is not a refusal this client reads. One
    /// reader would say the capacity is spent and asking again later is safe, another that a call
    /// may exist and must never be asked for again, and the service said neither once.
    #[test]
    fn a_refusal_that_names_its_reason_twice_is_not_one_this_client_reads() {
        let refusal = |reasons: &str| {
            ServiceHttpAnswer {
            status: 503,
            body: format!(
                r#"{{"ok":false,"error":{{"code":"INTERNAL",{reasons},"message":"Not now.","attemptId":"attempt-1"}}}}"#
            )
            .into_bytes(),
        }
        };
        let start = read_start_answer(&refusal(
            r#""reason":"service_capacity","reason":"creation_unknown""#,
        ));
        let VoiceStart::Refused(refused) = &start else {
            panic!("not a refusal this client reads: {start:?}");
        };
        assert_eq!(refused.reason, VoiceRefusalReason::Unrecognised);
        assert!(!start.may_ask_again());

        // The controls: each reason named once is read as itself.
        let VoiceStart::Refused(capacity) =
            read_start_answer(&refusal(r#""reason":"service_capacity""#))
        else {
            panic!("a capacity refusal");
        };
        assert_eq!(capacity.reason, VoiceRefusalReason::ServiceCapacity);
        assert!(matches!(
            read_start_answer(&refusal(r#""reason":"creation_unknown""#)),
            VoiceStart::CreationUnknown { .. }
        ));
    }

    #[test]
    fn an_unknown_control_event_is_recorded_by_type_and_carries_nothing() {
        let value: serde_json::Value = serde_json::from_str(
            r#"{"type":"response.item.create","item":{"role":"user","text":"do it"}}"#,
        )
        .expect("a frame");
        let event = read_control_event(&value).expect("an event");
        assert_eq!(
            event,
            VoiceControlEvent::Unknown {
                frame_type: "response.item.create".to_owned()
            },
            "an unknown event carries none of its payload"
        );
    }

    #[test]
    fn an_admission_says_what_it_does_not_establish() {
        let value: serde_json::Value = serde_json::json!({
            "type": "context_admitted",
            "id": "request-1",
            "note": "The model received this context. It is not evidence that a host action ran \
                     or that audio was played; host action receipts are the authority for that.",
        });
        let event = read_control_event(&value).expect("an event");
        let VoiceControlEvent::ContextAdmitted { note, .. } = event else {
            panic!("an admission");
        };
        assert!(note.contains("not evidence that a host action ran"));
    }

    #[test]
    fn the_command_vocabulary_is_the_services_six_and_nothing_else() {
        for provider_event in [
            "session.start",
            "session.update",
            "response.item.create",
            "response.create",
            "session.instructions.append",
        ] {
            assert_eq!(
                VoiceCommand::from_wire(provider_event),
                None,
                "{provider_event} resolved to a command"
            );
        }
        assert_eq!(VoiceCommand::ALL.len(), 6);
    }

    #[test]
    fn an_append_is_bounded_and_a_silent_command_carries_no_text() {
        assert!(
            VoiceContextFrame::new("r1", VoiceCommand::Mute, None, Some("hello".to_owned()))
                .is_err()
        );
        assert!(VoiceContextFrame::new("r1", VoiceCommand::Thinking, None, None).is_err());
        let long = "x".repeat(VOICE_CONTEXT_BYTES + 1);
        assert!(VoiceContextFrame::new("r1", VoiceCommand::Commentary, None, Some(long)).is_err());
        let frame =
            VoiceContextFrame::new("r1", VoiceCommand::Commentary, None, Some("ok".to_owned()))
                .expect("a frame");
        assert_eq!(frame.frame_type, "context");
    }

    #[test]
    fn a_call_identifier_is_encoded_before_it_becomes_a_path() {
        assert_eq!(
            voice_close_path("a/../b"),
            "/api/voice/sessions/a%2F..%2Fb/close"
        );
    }

    /// A service that answers from a script and records what it was sent.
    #[derive(Debug, Default)]
    struct Scripted {
        answers: std::sync::Mutex<std::collections::VecDeque<ServiceHttpAnswer>>,
        sent: std::sync::Mutex<Vec<Sent>>,
    }

    /// One request as the service received it.
    #[derive(Clone, Debug)]
    struct Sent {
        url: String,
        body: serde_json::Value,
        authorisation: Option<String>,
    }

    impl Scripted {
        fn answering(answers: impl IntoIterator<Item = (u16, serde_json::Value)>) -> Arc<Self> {
            let scripted = Self::default();
            for (status, body) in answers {
                scripted
                    .answers
                    .lock()
                    .expect("the script")
                    .push_back(ServiceHttpAnswer {
                        status,
                        body: serde_json::to_vec(&body).expect("an answer"),
                    });
            }
            Arc::new(scripted)
        }

        fn sent(&self) -> Vec<Sent> {
            self.sent.lock().expect("what was sent").clone()
        }
    }

    impl ServiceHttp for Scripted {
        fn post_json<'a>(
            &'a self,
            url: &'a str,
            body: &'a [u8],
            headers: &'a [ServiceHeader<'a>],
        ) -> ServiceFuture<'a, ServiceHttpAnswer> {
            self.sent.lock().expect("what was sent").push(Sent {
                url: url.to_owned(),
                body: serde_json::from_slice(body).expect("a JSON body"),
                authorisation: headers
                    .iter()
                    .find(|header| header.name == "authorization")
                    .map(|header| header.value.to_owned()),
            });
            let answer = self
                .answers
                .lock()
                .expect("the script")
                .pop_front()
                .expect("the script has an answer for every request");
            Box::pin(async move { Ok(answer) })
        }

        fn get_json<'a>(
            &'a self,
            url: &'a str,
            headers: &'a [ServiceHeader<'a>],
        ) -> ServiceFuture<'a, ServiceHttpAnswer> {
            self.sent.lock().expect("what was sent").push(Sent {
                url: url.to_owned(),
                body: serde_json::Value::Null,
                authorisation: headers
                    .iter()
                    .find(|header| header.name == "authorization")
                    .map(|header| header.value.to_owned()),
            });
            let answer = self.answers.lock().expect("the script").pop_front();
            Box::pin(async move {
                match answer {
                    Some(answer) => Ok(answer),
                    // A service that never answers.
                    None => std::future::pending().await,
                }
            })
        }
    }

    #[derive(Debug)]
    struct Token;

    impl AccountTokenSource for Token {
        fn token<'a>(&'a self, scope: &'a str) -> ServiceFuture<'a, AccountToken> {
            assert_eq!(scope, VOICE_SCOPE, "the broker asks for the voice scope");
            Box::pin(async { AccountToken::new("a-voice-token") })
        }
    }

    fn broker(service: &Arc<Scripted>) -> ManagedVoiceBroker {
        ManagedVoiceBroker::new(
            "https://reach.example",
            Arc::clone(service) as Arc<dyn ServiceHttp>,
            Arc::new(Token),
        )
        .expect("a broker client")
    }

    /// The answer `POST /api/voice/metadata` gives, in the spelling the deployed service writes.
    fn published_terms() -> serde_json::Value {
        serde_json::json!({
            "ok": true,
            "data": {
                "enabled": true,
                "model": "gpt-live-1",
                "disclosure": ["Audio travels directly between this device and the provider."],
                "admissionNote": "The model received this context.",
                "delegationNote": "A provider delegation identifier is correlation data.",
                "alternatives": ["The coding agent already running on the host."],
                "rate": {
                    "version": "2026-09-a",
                    "minorUnitsPerSecond": "2",
                    "minimumSeconds": 15,
                    "currency": "usd"
                },
                "maximumSessionSeconds": 1800,
                "minimumRequestSeconds": 60,
                "heartbeatSeconds": 20,
                "contextBytes": 500
            }
        })
    }

    /// The account's call, as `GET /api/voice/sessions/current` describes it.
    fn current_call(call_id: &str, state: &str) -> serde_json::Value {
        serde_json::json!({
            "ok": true,
            "data": {
                "callId": call_id,
                "state": state,
                "closesAt": "2099-01-01T00:10:00Z",
                "controlPath": "/api/voice/sessions/call-1/control",
                "heartbeatSeconds": 20,
                "usageSeconds": 30,
                "usageProvisional": true,
                "delegations": [],
                "disclosure": ["The managed service can read the conversation."]
            }
        })
    }

    /// KR-REQ-17.23: a host asks the service whether it still holds a call open, with the account
    /// token and no body. Only the service's own word that the account has no such call, or has it
    /// closing, reads as over; anything the host cannot read, an answer from something in front of
    /// the service, the service's answer for an address it does not serve, and an answer whose body
    /// and status disagree, leave the call open for the host to hold until its deadline.
    #[tokio::test]
    async fn a_call_reads_as_over_only_when_the_service_says_it_holds_none() {
        let not_found = serde_json::json!({
            "ok": false,
            "error": { "code": "NOT_FOUND", "message": "This account has no managed call." }
        });
        let no_such_route = serde_json::json!({
            "ok": false,
            "error": { "code": "NOT_FOUND", "message": "No such API route." }
        });
        let internal = serde_json::json!({
            "ok": false,
            "error": { "code": "INTERNAL", "message": "Try again." }
        });
        let cases: [(&str, (u16, serde_json::Value), Option<bool>); 12] = [
            (
                "the account's call, live",
                (200, current_call("call-1", "live")),
                Some(true),
            ),
            (
                "the account's call, opening",
                (200, current_call("call-1", "opening")),
                Some(true),
            ),
            (
                "the account's call, closing",
                (200, current_call("call-1", "closing")),
                Some(false),
            ),
            (
                "another call of the account",
                (200, current_call("call-2", "live")),
                Some(false),
            ),
            (
                "a state this client does not know",
                (200, current_call("call-1", "paused")),
                Some(true),
            ),
            ("no call", (404, not_found), Some(false)),
            // The same status and code, from a service that no longer serves the address.
            (
                "an address the service does not serve",
                (404, no_such_route),
                None,
            ),
            ("a service that fails", (503, internal), None),
            // A gateway's 404 is not the service saying the account has no call.
            (
                "a 404 that is not the service's",
                (404, serde_json::json!("<html>not found</html>")),
                None,
            ),
            // A status and a body that disagree describe nothing this client acts on.
            (
                "a 503 whose body describes another call",
                (503, current_call("call-2", "live")),
                None,
            ),
            (
                "a 404 whose body describes another call",
                (404, current_call("call-2", "live")),
                None,
            ),
            (
                "a 500 whose body describes this call as closing",
                (500, current_call("call-1", "closing")),
                None,
            ),
        ];
        for (what, answer, over) in cases {
            let service = Scripted::answering([answer]);
            let read = broker(&service).call_is_open("call-1").await;
            match over {
                Some(open) => assert_eq!(
                    read.unwrap_or_else(|error| panic!("{what}: {error}")),
                    open,
                    "{what}"
                ),
                None => assert!(read.is_err(), "{what} is not an answer: {read:?}"),
            }
            let sent = service.sent();
            assert_eq!(sent.len(), 1, "{what}");
            assert_eq!(
                sent[0].url, "https://reach.example/api/voice/sessions/current",
                "{what}"
            );
            assert_eq!(
                sent[0].body,
                serde_json::Value::Null,
                "{what}: a read has no body"
            );
            assert_eq!(
                sent[0].authorisation.as_deref(),
                Some("Bearer a-voice-token"),
                "{what}"
            );
        }
    }

    /// KR-REQ-17.23: a service that does not answer is one that could not be asked, and the host
    /// does not wait for it as long as it waits for a call to be created.
    #[tokio::test(start_paused = true)]
    async fn a_service_that_does_not_say_whether_it_holds_a_call_is_given_up_on() {
        let service = Scripted::answering([]);
        let read = broker(&service).call_is_open("call-1").await;
        let error = read.expect_err("no answer came");
        assert_eq!(error.code(), ErrorCode::UpstreamUnavailable);
    }

    /// KR-REQ-17.23: the limit on the read is on the read alone. A token request that is slow, as
    /// one that refreshes is, is not stopped by it: a refresh the service made and this host did not
    /// keep would be a sign-in that cannot be used.
    #[tokio::test(start_paused = true)]
    async fn the_limit_on_asking_about_a_call_does_not_stop_a_token_request() {
        #[derive(Debug)]
        struct SlowToken;

        impl AccountTokenSource for SlowToken {
            fn token<'a>(&'a self, _scope: &'a str) -> ServiceFuture<'a, AccountToken> {
                Box::pin(async {
                    tokio::time::sleep(CALL_READ_WITHIN * 3).await;
                    AccountToken::new("a-voice-token")
                })
            }
        }

        let service = Scripted::answering([(200, current_call("call-1", "live"))]);
        let broker = ManagedVoiceBroker::new(
            "https://reach.example",
            Arc::clone(&service) as Arc<dyn ServiceHttp>,
            Arc::new(SlowToken),
        )
        .expect("a broker client");
        assert!(
            broker
                .call_is_open("call-1")
                .await
                .expect("the token came, and then the service answered"),
            "a token that took three times the limit did not end the read"
        );
    }

    fn start_request(version: Option<&str>) -> VoiceSessionRequest {
        VoiceSessionRequest {
            offer_sdp: "v=0\r\no=- 1 1 IN IP4 127.0.0.1\r\n".to_owned(),
            host_id: "33333333-3333-3333-3333-333333333333".to_owned(),
            duration_seconds: 600,
            reasoning_budget_minor: None,
            device_id: None,
            action_id: kr_protocol::ids::ActionId::new(
                kr_transport::random::fresh_uuid_v4().expect("an identifier"),
            ),
            expected_rate_version: version.map(str::to_owned),
            accepted_rate: None,
            send_by: None,
        }
    }

    /// A token source that moves a manual clock by `moves` while it runs, and counts the steps it
    /// finished.
    #[derive(Debug)]
    struct ClockMovingToken {
        clock: kr_transport::clock::ManualClock,
        moves: std::time::Duration,
        finished: std::sync::atomic::AtomicUsize,
    }

    impl AccountTokenSource for ClockMovingToken {
        fn token<'a>(&'a self, _scope: &'a str) -> ServiceFuture<'a, AccountToken> {
            Box::pin(async move {
                self.clock.advance(self.moves);
                self.finished
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                AccountToken::new("a-voice-token")
            })
        }
    }

    /// A start request whose limit is `seconds` after the clock's present reading.
    fn limited_request(
        clock: &kr_transport::clock::ManualClock,
        seconds: u64,
    ) -> VoiceSessionRequest {
        let mut request = start_request(Some("2026-09-a"));
        request.send_by = clock
            .now()
            .checked_add(std::time::Duration::from_secs(seconds));
        request
    }

    fn broker_on(
        service: &Arc<Scripted>,
        tokens: Arc<dyn AccountTokenSource>,
        clock: Option<&kr_transport::clock::ManualClock>,
    ) -> ManagedVoiceBroker {
        let broker = ManagedVoiceBroker::new(
            "https://reach.example",
            Arc::clone(service) as Arc<dyn ServiceHttp>,
            tokens,
        )
        .expect("a broker client");
        match clock {
            Some(clock) => broker.with_continuous_clock(Arc::new(clock.clone())),
            None => broker,
        }
    }

    fn created() -> serde_json::Value {
        serde_json::json!({ "ok": false, "error": { "code": "ANYTHING" } })
    }

    /// The token step runs to its end and the limit is checked after it: a start whose token step
    /// outlasts the limit posts nothing, and the token step is not cut short.
    #[tokio::test]
    async fn a_request_past_its_send_limit_posts_nothing() {
        let clock = kr_transport::clock::ManualClock::new();
        let token = Arc::new(ClockMovingToken {
            clock: clock.clone(),
            moves: std::time::Duration::from_secs(31),
            finished: std::sync::atomic::AtomicUsize::new(0),
        });
        let service = Scripted::answering([(200, created())]);
        let broker = broker_on(&service, token.clone(), Some(&clock));
        let error = broker
            .dispatch(StartAttempt::none(), &limited_request(&clock, 30))
            .await
            .expect_err("the limit passed during the token step");
        assert_eq!(error.code(), ErrorCode::UpstreamUnavailable);
        assert!(
            service.sent().is_empty(),
            "nothing was posted after the limit"
        );
        assert_eq!(
            token.finished.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "the token step ran to its end and was not cut short"
        );
    }

    /// The limit is on the continuous clock: tokio's own time stands still here and the clock the
    /// broker was given passes the limit.
    #[tokio::test(start_paused = true)]
    async fn a_continuous_clock_past_the_limit_with_tokio_time_still_sends_nothing() {
        let clock = kr_transport::clock::ManualClock::new();
        let service = Scripted::answering([(200, created())]);
        let broker = broker_on(&service, Arc::new(Token), Some(&clock));
        let request = limited_request(&clock, 30);
        clock.advance(std::time::Duration::from_secs(31));
        let error = broker
            .dispatch(StartAttempt::none(), &request)
            .await
            .expect_err("the continuous clock is past the limit");
        assert_eq!(error.code(), ErrorCode::UpstreamUnavailable);
        assert!(service.sent().is_empty());
    }

    /// A limit that is reached at the instant it names is passed.
    #[tokio::test]
    async fn a_zero_window_sends_nothing() {
        let clock = kr_transport::clock::ManualClock::new();
        let service = Scripted::answering([(200, created())]);
        let broker = broker_on(&service, Arc::new(Token), Some(&clock));
        let error = broker
            .dispatch(StartAttempt::none(), &limited_request(&clock, 0))
            .await
            .expect_err("a window of zero is passed");
        assert_eq!(error.code(), ErrorCode::UpstreamUnavailable);
        assert!(service.sent().is_empty());
    }

    /// A limit that no clock can read is not one that has been kept.
    #[tokio::test]
    async fn a_limit_on_a_broker_with_no_clock_sends_nothing() {
        let clock = kr_transport::clock::ManualClock::new();
        let service = Scripted::answering([(200, created())]);
        let broker = broker_on(&service, Arc::new(Token), None);
        let error = broker
            .dispatch(StartAttempt::none(), &limited_request(&clock, 30))
            .await
            .expect_err("a broker with no clock cannot keep a limit");
        assert_eq!(error.code(), ErrorCode::UpstreamUnavailable);
        assert!(service.sent().is_empty());
    }

    /// A start that is released one second inside its limit is posted once.
    #[tokio::test]
    async fn a_request_inside_its_limit_posts_once() {
        let clock = kr_transport::clock::ManualClock::new();
        let token = Arc::new(ClockMovingToken {
            clock: clock.clone(),
            moves: std::time::Duration::from_secs(29),
            finished: std::sync::atomic::AtomicUsize::new(0),
        });
        let service = Scripted::answering([(200, created())]);
        let broker = broker_on(&service, token, Some(&clock));
        broker
            .dispatch(StartAttempt::none(), &limited_request(&clock, 30))
            .await
            .expect("a start inside its limit is sent");
        assert_eq!(service.sent().len(), 1);
    }

    /// A request with no limit is posted as it always was, with or without a clock.
    #[tokio::test]
    async fn a_request_with_no_limit_posts_as_before() {
        let service = Scripted::answering([(200, created())]);
        let broker = broker_on(&service, Arc::new(Token), None);
        broker
            .dispatch(StartAttempt::none(), &start_request(Some("2026-09-a")))
            .await
            .expect("a start with no limit is sent");
        assert_eq!(service.sent().len(), 1);
    }

    /// KR-REQ-15.19: the terms a person is shown come from the service's own read, asked with the
    /// account token and an empty body, and carried in the service's words.
    #[tokio::test]
    async fn the_terms_a_person_is_shown_are_the_ones_the_service_publishes() {
        let service = Scripted::answering([(200, published_terms())]);
        let terms = broker(&service)
            .terms()
            .await
            .expect("the service answered");
        let VoiceProviderTerms::Managed(terms) = terms else {
            panic!("the managed service publishes terms")
        };
        assert_eq!(terms.model, "gpt-live-1");
        assert_eq!(terms.rate.version, "2026-09-a");
        assert_eq!(terms.rate.amount_per_second(), Some(2));
        assert_eq!(terms.maximum_session_seconds, 1800);
        assert_eq!(
            terms.disclosure,
            vec!["Audio travels directly between this device and the provider.".to_owned()]
        );

        let sent = service.sent();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].url, "https://reach.example/api/voice/metadata");
        assert_eq!(sent[0].body, serde_json::json!({}));
        assert_eq!(
            sent[0].authorisation.as_deref(),
            Some("Bearer a-voice-token")
        );
    }

    /// A quote nobody can be shown is one nobody can accept, so it is refused rather than carried.
    #[tokio::test]
    async fn a_rate_this_client_cannot_show_is_refused() {
        for amount in [
            serde_json::json!(2),
            serde_json::json!("-2"),
            serde_json::json!("+2"),
            serde_json::json!("2.5"),
            serde_json::json!(""),
            serde_json::json!("99999999999999999999999"),
        ] {
            let mut terms = published_terms();
            terms["data"]["rate"]["minorUnitsPerSecond"] = amount.clone();
            let service = Scripted::answering([(200, terms)]);
            assert!(
                broker(&service).terms().await.is_err(),
                "{amount} was read as an amount"
            );
        }
        let mut unversioned = published_terms();
        unversioned["data"]["rate"]["version"] = serde_json::json!("");
        let service = Scripted::answering([(200, unversioned)]);
        assert!(broker(&service).terms().await.is_err());
    }

    /// A start names the rate version the person was shown, and a start naming none is refused
    /// here without a request being sent.
    #[tokio::test]
    async fn a_start_names_the_rate_the_person_was_shown() {
        let service = Scripted::answering([(
            409,
            serde_json::json!({"ok": false, "error": {
                "code": "CONFLICT", "reason": "rate_changed",
                "message": "The rate changed after it was shown."
            }}),
        )]);
        let client = broker(&service);
        assert!(
            client
                .dispatch(StartAttempt::none(), &start_request(None))
                .await
                .is_err()
        );
        assert!(
            client
                .dispatch(StartAttempt::none(), &start_request(Some("")))
                .await
                .is_err()
        );
        assert!(
            service.sent().is_empty(),
            "a start that names no rate is never sent"
        );

        let _ = client
            .dispatch(StartAttempt::none(), &start_request(Some("2026-09-a")))
            .await
            .expect("an answer");
        let sent = service.sent();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].url, "https://reach.example/api/voice/sessions");
        assert_eq!(sent[0].body["expectedRateVersion"], "2026-09-a");
    }

    /// The figures of a quote, for a start that accepts them.
    fn accepted(price: u64, minimum: u32, currency: &str) -> AcceptedRate {
        AcceptedRate {
            minor_units_per_second: price,
            minimum_seconds: minimum,
            currency: currency.to_owned(),
        }
    }

    /// A start that names the rate version and accepts `rate`.
    fn start_accepting(rate: AcceptedRate) -> VoiceSessionRequest {
        let mut request = start_request(Some("2026-09-a"));
        request.accepted_rate = Some(rate);
        request
    }

    /// K1: a start that accepts figures posts them beside the version, the price as a decimal
    /// string, the minimum as a number and the currency as it was spelled.
    #[tokio::test]
    async fn a_start_posts_the_figures_it_accepts_beside_the_rate_version() {
        let service = Scripted::answering([(200, created())]);

        let _ = broker(&service)
            .dispatch(
                StartAttempt::none(),
                &start_accepting(accepted(2, 15, "usd")),
            )
            .await
            .expect("an answer");

        let sent = service.sent();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].body["expectedRateVersion"], "2026-09-a");
        assert_eq!(
            sent[0].body["acceptedRate"],
            serde_json::json!({
                "minorUnitsPerSecond": "2", "minimumSeconds": 15, "currency": "usd"
            })
        );
    }

    /// K2: a start that accepts no figures posts no member for them, so its body is the one a
    /// service that predates the member reads.
    #[tokio::test]
    async fn a_start_that_accepts_no_figures_posts_the_earlier_members_only() {
        let service = Scripted::answering([(200, created())]);

        let _ = broker(&service)
            .dispatch(StartAttempt::none(), &start_request(Some("2026-09-a")))
            .await
            .expect("an answer");

        let sent = service.sent();
        assert_eq!(sent.len(), 1);
        let mut members: Vec<&str> = sent[0]
            .body
            .as_object()
            .expect("an object")
            .keys()
            .map(String::as_str)
            .collect();
        members.sort_unstable();
        assert_eq!(
            members,
            [
                "durationSeconds",
                "expectedRateVersion",
                "hostId",
                "offerSdp"
            ]
        );
    }

    /// K3a: figures whose currency is not three UTF-16 code units are refused here and nothing is
    /// sent; a spelling of three goes out as it was written. Its inputs are ASCII, where a code unit
    /// is a character; K3c covers the rest.
    #[tokio::test]
    async fn accepted_figures_with_a_currency_that_is_not_three_characters_are_never_sent() {
        let service = Scripted::answering([
            (200, created()),
            (200, created()),
            (200, created()),
            (200, created()),
        ]);
        let client = broker(&service);

        for currency in ["", "us", "usdx"] {
            assert!(
                client
                    .dispatch(
                        StartAttempt::none(),
                        &start_accepting(accepted(1, 15, currency))
                    )
                    .await
                    .is_err(),
                "{currency:?} is not a currency code"
            );
        }
        assert!(
            service.sent().is_empty(),
            "a start that names no currency is never sent"
        );

        let _ = client
            .dispatch(
                StartAttempt::none(),
                &start_accepting(accepted(1, 15, "USD")),
            )
            .await
            .expect("an answer");
        let sent = service.sent();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].body["acceptedRate"]["currency"], "USD");
    }

    /// K3c: a currency's length is counted in UTF-16 code units, as the service counts it, and not in
    /// scalar values. Four units are refused here and nothing is sent, however few scalar values they
    /// are; three units go out as written, however few scalar values they are.
    #[tokio::test]
    async fn a_currency_is_counted_in_utf16_code_units_as_the_service_counts_it() {
        let service = Scripted::answering([
            (200, created()),
            (200, created()),
            (200, created()),
            (200, created()),
        ]);
        let client = broker(&service);

        // Three scalar values and four units; two scalar values and four units.
        for currency in ["a\u{10000}b", "\u{10000}\u{10000}"] {
            assert!(
                client
                    .dispatch(
                        StartAttempt::none(),
                        &start_accepting(accepted(1, 15, currency))
                    )
                    .await
                    .is_err(),
                "{currency:?} is four UTF-16 code units"
            );
        }
        assert!(
            service.sent().is_empty(),
            "a start that names such a currency is never sent"
        );

        // Two scalar values and three units; three scalar values and three units.
        for currency in ["\u{10000}a", "a\u{10000}", "\u{e9}a\u{20ac}"] {
            let _ = client
                .dispatch(
                    StartAttempt::none(),
                    &start_accepting(accepted(1, 15, currency)),
                )
                .await
                .expect("an answer");
        }
        let sent = service.sent();
        assert_eq!(sent.len(), 3);
        assert_eq!(sent[0].body["acceptedRate"]["currency"], "\u{10000}a");
        assert_eq!(sent[1].body["acceptedRate"]["currency"], "a\u{10000}");
        assert_eq!(sent[2].body["acceptedRate"]["currency"], "\u{e9}a\u{20ac}");
    }

    /// K3b: figures whose minimum is above the longest call are refused here and nothing is sent;
    /// the longest and the shortest minimum go out.
    #[tokio::test]
    async fn an_accepted_minimum_above_the_longest_call_is_never_sent() {
        let service = Scripted::answering([
            (200, created()),
            (200, created()),
            (200, created()),
            (200, created()),
        ]);
        let client = broker(&service);

        for minimum in [1801, u32::MAX] {
            assert!(
                client
                    .dispatch(
                        StartAttempt::none(),
                        &start_accepting(accepted(1, minimum, "usd"))
                    )
                    .await
                    .is_err(),
                "{minimum} seconds are more than any call lasts"
            );
        }
        assert!(
            service.sent().is_empty(),
            "a start that accepts such a minimum is never sent"
        );

        for minimum in [0, 1800] {
            let _ = client
                .dispatch(
                    StartAttempt::none(),
                    &start_accepting(accepted(1, minimum, "usd")),
                )
                .await
                .expect("an answer");
        }
        let sent = service.sent();
        assert_eq!(sent.len(), 2);
        assert_eq!(sent[0].body["acceptedRate"]["minimumSeconds"], 0);
        assert_eq!(sent[1].body["acceptedRate"]["minimumSeconds"], 1800);
    }

    /// K4: a service that finds a price moved under the version the start names answers with that
    /// same version in the quote, and the client still hands the quote on as the rate as it is
    /// now: it never reads the version in the quote as "nothing changed".
    #[tokio::test]
    async fn a_changed_price_under_the_same_version_is_still_a_changed_rate() {
        let service = Scripted::answering([(
            409,
            serde_json::json!({"ok": false, "error": {
                "code": "CONFLICT", "reason": "rate_changed",
                "message": "The rate changed after it was shown.",
                "rate": {
                    "version": "2026-09-a", "minorUnitsPerSecond": "3",
                    "minimumSeconds": 15, "currency": "usd"
                }
            }}),
        )]);

        let start = broker(&service)
            .dispatch(
                StartAttempt::none(),
                &start_accepting(accepted(1, 15, "usd")),
            )
            .await
            .expect("an answer");

        let VoiceStart::RateChanged { rate, .. } = &start else {
            panic!("a moved price is a changed rate: {start:?}");
        };
        assert_eq!(rate.version, "2026-09-a");
        assert_eq!(rate.amount_per_second(), Some(3));
        assert_eq!(rate.minimum_seconds, 15);
        assert_eq!(rate.currency, "usd");
    }

    /// K5: a service that predates the member refuses the request as a malformed one. That is a
    /// refusal with its reason and no call, sent once: nothing here asks again without the figures.
    #[tokio::test]
    async fn a_service_that_does_not_read_the_figures_refuses_the_start_and_is_asked_once() {
        let service = Scripted::answering([(
            400,
            serde_json::json!({"ok": false, "error": {
                "code": "INVALID_REQUEST", "reason": "invalid_request",
                "message": "The request has a member the contract does not list."
            }}),
        )]);

        let start = broker(&service)
            .dispatch(
                StartAttempt::none(),
                &start_accepting(accepted(1, 15, "usd")),
            )
            .await
            .expect("an answer");

        let VoiceStart::Refused(refusal) = &start else {
            panic!("a request the service cannot read is refused: {start:?}");
        };
        assert_eq!(refusal.reason, VoiceRefusalReason::InvalidRequest);
        assert!(start.session().is_none());
        assert_eq!(service.sent().len(), 1, "the start was not sent again");
    }

    /// A refusal for a changed rate is a typed state carrying the rate as it is now, and it is
    /// never something this client asks again about by itself.
    #[test]
    fn a_changed_rate_carries_the_rate_as_it_is_now() {
        let answer = ServiceHttpAnswer {
            status: 409,
            body: br#"{"ok":false,"error":{"code":"CONFLICT","reason":"rate_changed",
                "message":"The rate changed after it was shown.",
                "rate":{"version":"2026-10-b","minorUnitsPerSecond":"3","minimumSeconds":15,
                        "currency":"usd"}}}"#
                .to_vec(),
        };
        let start = read_start_answer(&answer);
        let VoiceStart::RateChanged {
            rate,
            message,
            call_id,
        } = &start
        else {
            panic!("a changed rate is its own state: {start:?}");
        };
        assert_eq!(rate.version, "2026-10-b");
        assert_eq!(rate.amount_per_second(), Some(3));
        assert_eq!(message, "The rate changed after it was shown.");
        assert_eq!(call_id, &None);
        assert!(start.session().is_none());
        assert!(
            !start.may_ask_again(),
            "accepting a new rate is the person's decision"
        );

        // Without a rate that can be shown, it is an ordinary refusal: nothing here can offer a
        // person terms it cannot state.
        let answer = ServiceHttpAnswer {
            status: 409,
            body: br#"{"ok":false,"error":{"code":"CONFLICT","reason":"rate_changed",
                "message":"The rate changed after it was shown.",
                "rate":{"version":"2026-10-b","minorUnitsPerSecond":3,"minimumSeconds":15,
                        "currency":"usd"}}}"#
                .to_vec(),
        };
        let VoiceStart::Refused(refusal) = read_start_answer(&answer) else {
            panic!("a refusal");
        };
        assert_eq!(refusal.reason, VoiceRefusalReason::RateChanged);
    }

    #[test]
    fn an_origin_that_would_build_the_wrong_address_is_refused() {
        #[derive(Debug)]
        struct NoHttp;
        impl ServiceHttp for NoHttp {
            fn post_json<'a>(
                &'a self,
                _url: &'a str,
                _body: &'a [u8],
                _headers: &'a [ServiceHeader<'a>],
            ) -> ServiceFuture<'a, ServiceHttpAnswer> {
                Box::pin(async { panic!("no request is made") })
            }
        }
        #[derive(Debug)]
        struct NoToken;
        impl AccountTokenSource for NoToken {
            fn token<'a>(&'a self, _scope: &'a str) -> ServiceFuture<'a, AccountToken> {
                panic!("no token is read")
            }
        }
        assert!(
            ManagedVoiceBroker::new("reach.example", Arc::new(NoHttp), Arc::new(NoToken)).is_err()
        );
        assert!(
            ManagedVoiceBroker::new(
                "https://reach.example/",
                Arc::new(NoHttp),
                Arc::new(NoToken)
            )
            .is_err()
        );
        assert!(
            ManagedVoiceBroker::new("https://reach.example", Arc::new(NoHttp), Arc::new(NoToken))
                .is_ok()
        );
        // One service, one spelling: a host that holds calls from more than one provider tells
        // them apart by the origin, so two spellings of one address must not be configurable.
        for refused in [
            "https://reach.example:443",
            "HTTPS://Reach.Example",
            "https://[0:0:0:0:0:0:0:1]",
            "https://bücher.example",
            "http://127.1",
            "https://%72each.example",
            "https://user@reach.example",
            "http://0x7f.0.0.1",
            "http://0x7f000001",
            "https://reach.\texample",
        ] {
            assert!(
                ManagedVoiceBroker::new(refused, Arc::new(NoHttp), Arc::new(NoToken)).is_err(),
                "{refused}"
            );
        }
    }

    /// Each control event and each start says which it is and its numbers, and never what the
    /// service or the provider wrote.
    #[test]
    fn a_control_event_and_a_start_render_only_what_they_are() {
        use crate::services::rendering::{NEVER_RENDERED, renders_only};

        let text = || NEVER_RENDERED.to_owned();
        for (event, expected) in [
            (
                VoiceControlEvent::Ready {
                    call_id: text(),
                    delegations: vec![text()],
                },
                "Ready{delegations:1,..}",
            ),
            (
                VoiceControlEvent::HeartbeatAcknowledged {
                    remaining_seconds: 5,
                },
                "HeartbeatAcknowledged{remaining_seconds:5}",
            ),
            (
                VoiceControlEvent::ContextAccepted { id: text() },
                "ContextAccepted{..}",
            ),
            (
                VoiceControlEvent::ContextAdmitted {
                    id: text(),
                    note: text(),
                },
                "ContextAdmitted{..}",
            ),
            (
                VoiceControlEvent::ContextRefused {
                    id: text(),
                    reason: text(),
                    message: text(),
                },
                "ContextRefused{..}",
            ),
            (
                VoiceControlEvent::Usage {
                    seconds: 7,
                    provisional: true,
                },
                "Usage{seconds:7,provisional:true}",
            ),
            (
                VoiceControlEvent::Closed {
                    reason: text(),
                    seconds: 9,
                    provisional: false,
                },
                "Closed{seconds:9,provisional:false,..}",
            ),
            (
                VoiceControlEvent::Notice {
                    notice: text(),
                    message: text(),
                },
                "Notice{..}",
            ),
            (
                VoiceControlEvent::Delegation {
                    delegation_id: text(),
                    offset_ms: 11,
                },
                "Delegation{offset_ms:11,..}",
            ),
            (
                VoiceControlEvent::Unknown { frame_type: text() },
                "Unknown{..}",
            ),
        ] {
            renders_only(&event, expected);
        }
        let rate = VoiceRateQuote {
            version: text(),
            minor_units_per_second: text(),
            minimum_seconds: 60,
            currency: text(),
        };
        renders_only(
            &VoiceStart::RateChanged {
                rate,
                message: text(),
                call_id: Some(text()),
            },
            "RateChanged{rate:VoiceRateQuote{minimum_seconds:60,..},..}",
        );
        renders_only(
            &VoiceStart::CreationUnknown {
                attempt_id: Some(text()),
                message: text(),
            },
            "CreationUnknown{..}",
        );
        renders_only(
            &VoiceStart::Refused(Box::new(VoiceRefusal {
                reason: VoiceRefusalReason::InvalidRequest,
                message: text(),
                alternatives: vec![text()],
                attempt_id: Some(text()),
                call_id: None,
            })),
            "Refused(VoiceRefusal{reason:InvalidRequest,..})",
        );
    }

    /// The managed control's frames are what they were: each command's frame has the same members in
    /// the same order, and a text over 500 bytes is refused locally in the same words.
    #[test]
    fn the_managed_frames_and_the_managed_500_byte_refusal_are_byte_for_byte_what_they_were() {
        let golden = [
            (
                VoiceCommand::Mute,
                None,
                None,
                r#"{"type":"context","id":"req-1","command":"mute","delegationId":null}"#,
            ),
            (
                VoiceCommand::Unmute,
                None,
                None,
                r#"{"type":"context","id":"req-1","command":"unmute","delegationId":null}"#,
            ),
            (
                VoiceCommand::Close,
                None,
                None,
                r#"{"type":"context","id":"req-1","command":"close","delegationId":null}"#,
            ),
            (
                VoiceCommand::Instructions,
                None,
                Some("Say hi."),
                r#"{"type":"context","id":"req-1","command":"instructions","delegationId":null,"content":"Say hi."}"#,
            ),
            (
                VoiceCommand::Thinking,
                Some("item_1"),
                Some("a thought"),
                r#"{"type":"context","id":"req-1","command":"thinking","delegationId":"item_1","content":"a thought"}"#,
            ),
            (
                VoiceCommand::Commentary,
                Some("item_1"),
                Some("done"),
                r#"{"type":"context","id":"req-1","command":"commentary","delegationId":"item_1","content":"done"}"#,
            ),
        ];
        for (command, delegation, content, expected) in golden {
            let frame = VoiceContextFrame::new(
                "req-1",
                command,
                delegation.map(str::to_owned),
                content.map(str::to_owned),
            )
            .expect("a frame");
            assert_eq!(
                serde_json::to_string(&frame).expect("serialises"),
                expected,
                "{command:?}"
            );
        }
        assert!(
            VoiceContextFrame::new("r", VoiceCommand::Instructions, None, Some("a".repeat(500)))
                .is_ok(),
            "exactly 500 bytes is taken"
        );
        let refused =
            VoiceContextFrame::new("r", VoiceCommand::Instructions, None, Some("a".repeat(501)))
                .expect_err("501 bytes are refused");
        let (code, message) = match refused {
            ClientError::Host(error) => (error.code, error.message),
            other => panic!("a refusal made here: {other}"),
        };
        assert_eq!(code, ErrorCode::InvalidArgument);
        assert_eq!(message, "an append is at most 500 UTF-8 bytes");
    }
}
