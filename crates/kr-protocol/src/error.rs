//! Protocol error codes, retry categories and the error object.
//!
//! Section 23 requires an error to carry a stable code, a plain message, a retry category and an
//! optional opaque diagnostic identifier. The codes below are the complete required set. A code is
//! a stable wire string: renaming one is a protocol change, not a refactor.
//!
//! Typed resource states such as `permission_required`, pending revocation and voice
//! `creation_unknown` are **not** error codes. They belong to their own result schemas and must
//! not appear as alternative spellings here. `restart_required` is not a host result at all: it is
//! the setup assistant's state, worked out from two readings of a capability, and is no error code
//! either.

use core::fmt;
use core::str::FromStr;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::ids::DiagnosticId;
use crate::scalars::Nullable;

/// How a client may react to an error.
///
/// Only idempotent reads, transfer chunks and requests whose receipt proves no dispatch may retry
/// automatically.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RetryCategory {
    /// Do not retry automatically. A new user action, a new subject version or a new action
    /// identifier is required.
    NoRetry,
    /// A transient condition. Only an idempotent read, a transfer chunk or a request whose receipt
    /// proves no dispatch may retry, under jittered exponential backoff.
    Transient,
    /// The client's view is stale. Request a new snapshot and resume from the returned cursor.
    Resync,
    /// A configuration or software change is required. Retrying the same request cannot succeed.
    ConfigurationChange,
    /// Dispatch may have occurred. Never retry this action identifier; show the unknown result and
    /// require a new identifier for an explicit later user request.
    OutcomeUnknown,
}

impl RetryCategory {
    /// Returns true when an automatic retry of an idempotent request is permitted.
    #[must_use]
    pub const fn permits_automatic_retry(self) -> bool {
        matches!(self, Self::Transient)
    }
}

macro_rules! error_codes {
    ($($variant:ident => $wire:literal, $retry:ident, $doc:literal;)+) => {
        /// A stable protocol error code.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
        pub enum ErrorCode {
            $(
                #[doc = $doc]
                #[serde(rename = $wire)]
                $variant,
            )+
        }

        impl ErrorCode {
            /// Every defined code, in declaration order.
            pub const ALL: &'static [Self] = &[$(Self::$variant,)+];

            /// Returns the stable wire string.
            #[must_use]
            pub const fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $wire,)+
                }
            }

            /// Returns the code for a wire string.
            #[must_use]
            pub fn from_wire(value: &str) -> Option<Self> {
                match value {
                    $($wire => Some(Self::$variant),)+
                    _ => None,
                }
            }

            /// Returns the retry category the specification assigns to this code.
            #[must_use]
            pub const fn retry_category(self) -> RetryCategory {
                match self {
                    $(Self::$variant => RetryCategory::$retry,)+
                }
            }
        }
    };
}

error_codes! {
    InvalidArgument => "INVALID_ARGUMENT", ConfigurationChange,
        "A field is missing, malformed or outside its permitted range.";
    UnsupportedSchema => "UNSUPPORTED_SCHEMA", ConfigurationChange,
        "The negotiated protocol major version, method version or object schema is not supported.";
    UnsupportedCapability => "UNSUPPORTED_CAPABILITY", ConfigurationChange,
        "The requested capability is not offered by this peer or this binding.";
    PermissionDenied => "PERMISSION_DENIED", ConfigurationChange,
        "The verified actor does not hold the rights this effect requires, or the effect is not listed.";
    PairingExpired => "PAIRING_EXPIRED", NoRetry,
        "The invitation passed its deadline. A new invitation requires another owner action.";
    PairingRejected => "PAIRING_REJECTED", NoRetry,
        "The issuing owner denied or cancelled the pairing candidate.";
    PairingAuthFailed => "PAIRING_AUTH_FAILED", ConfigurationChange,
        "A pairing confirmation tag or proof did not verify. An authentication failure needs a \
         configuration or software change, and the cause stays ambiguous: a wrong secret, a wrong \
         origin and a stale paired key are not distinguished. A failed key confirmation is never \
         retried automatically.";
    PairingAttemptsExhausted => "PAIRING_ATTEMPTS_EXHAUSTED", NoRetry,
        "The invitation consumed its failed-confirmation allowance.";
    RendezvousUnavailable => "RENDEZVOUS_UNAVAILABLE", Transient,
        "The configured rendezvous service could not be reached or has no capacity.";
    RendezvousConfigError => "RENDEZVOUS_CONFIG_ERROR", ConfigurationChange,
        "The local rendezvous configuration is wrong, for example an unusable origin.";
    UnknownSession => "UNKNOWN_SESSION", NoRetry,
        "No session with that identity exists in this environment.";
    AmbiguousSession => "AMBIGUOUS_SESSION", NoRetry,
        "The supplied selector matched more than one session.";
    AmbiguousAttachment => "AMBIGUOUS_ATTACHMENT", NoRetry,
        "The supplied selector matched more than one attachment.";
    TerminalUnavailable => "TERMINAL_UNAVAILABLE", Transient,
        "No terminal could be opened or the requested terminal is not usable.";
    TerminalProbeFailed => "TERMINAL_PROBE_FAILED", Transient,
        "The terminal profile probe did not complete, so the capability set is unknown.";
    InputIncompatible => "INPUT_INCOMPATIBLE", ConfigurationChange,
        "The client's input encoder cannot produce bytes this terminal profile accepts.";
    SessionClosed => "SESSION_CLOSED", NoRetry,
        "The session has closed. A history request never starts execution.";
    SessionLimit => "SESSION_LIMIT", Transient,
        "The environment already holds its maximum number of live or creating sessions.";
    ResourceUnavailable => "RESOURCE_UNAVAILABLE", Transient,
        "A required local resource, such as a pseudoterminal or process slot, is unavailable.";
    HostNotConfigured => "HOST_NOT_CONFIGURED", ConfigurationChange,
        "The per-user controller is not installed or configured; the response names the setup action.";
    EnvironmentUnavailable => "ENVIRONMENT_UNAVAILABLE", Transient,
        "The named execution environment is not running or cannot be reached.";
    DesktopUnavailable => "DESKTOP_UNAVAILABLE", Transient,
        "No usable desktop session exists for a request that needs one.";
    StaleSession => "STALE_SESSION", NoRetry,
        "The named session identity or epoch is no longer current.";
    LeaseLost => "LEASE_LOST", NoRetry,
        "The input lease or dispatch lease is no longer held. Acquire it again explicitly.";
    GeometryNotOwner => "GEOMETRY_NOT_OWNER", NoRetry,
        "The actor is not the current geometry owner for this session.";
    DraftConflict => "DRAFT_CONFLICT", NoRetry,
        "The subject changed under the request: an intervening edit, or a preflight conflict.";
    EditorBusy => "EDITOR_BUSY", Transient,
        "The trusted root editor is not in a state that permits this operation.";
    IdConflict => "ID_CONFLICT", NoRetry,
        "The action identifier was reused with a different payload digest.";
    UpstreamUnavailable => "UPSTREAM_UNAVAILABLE", Transient,
        "The upstream agent or provider interface could not be reached.";
    OutcomeUnknown => "OUTCOME_UNKNOWN", OutcomeUnknown,
        "Dispatch may have occurred without a confirmed outcome. Never retried automatically.";
    ResyncRequired => "RESYNC_REQUIRED", Resync,
        "The client fell behind its stream. Request a new snapshot and resume from its cursor.";
    QuotaExceeded => "QUOTA_EXCEEDED", NoRetry,
        "An allowance is exhausted. A retry cannot succeed until the allowance changes.";
    RateLimited => "RATE_LIMITED", Transient,
        "The caller exceeded a rate limit.";
    ServiceCapacity => "SERVICE_CAPACITY", Transient,
        "A managed service has no capacity. This is not a host failure.";
    ClockUntrusted => "CLOCK_UNTRUSTED", ConfigurationChange,
        "Wall-clock trust is unresolved, so an expiry-dependent object cannot be proved valid.";
    StorageUnavailable => "STORAGE_UNAVAILABLE", Transient,
        "A required durable store is unavailable or full, so no durable mutation is accepted.";
    ShellIntegrationUnsupported => "SHELL_INTEGRATION_UNSUPPORTED", ConfigurationChange,
        "The running shell has no managed integration for this operation.";
    AttachmentIntegrity => "ATTACHMENT_INTEGRITY", NoRetry,
        "A chunk digest, total size or whole-file digest did not match.";
    RepositoryUntrusted => "REPOSITORY_UNTRUSTED", ConfigurationChange,
        "The catalogue root, generation or signature is not trusted by this host.";
    PackageUnavailableOffline => "PACKAGE_UNAVAILABLE_OFFLINE", Transient,
        "The package is not present locally and no repository is reachable.";
    PluginGrantRequired => "PLUGIN_GRANT_REQUIRED", ConfigurationChange,
        "The plugin needs a capability grant that has not been given.";
    PluginDisabled => "PLUGIN_DISABLED", ConfigurationChange,
        "The plugin is installed but disabled in this environment.";
    QuestionResolved => "QUESTION_RESOLVED", NoRetry,
        "The question was already answered or cancelled.";
    QuestionExpired => "QUESTION_EXPIRED", NoRetry,
        "The question passed its expiry before an answer arrived.";
    NotInKrSession => "NOT_IN_KR_SESSION", ConfigurationChange,
        "The caller is not running inside a KalaReach session, so this operation has no subject.";
    OwnerConfirmationRequired => "OWNER_CONFIRMATION_REQUIRED", NoRetry,
        "A fresh owner confirmation bound to this exact action digest is required.";
    CausalLimit => "CAUSAL_LIMIT", NoRetry,
        "The causal budget for this chain of automated runs is exhausted.";
    SourceChanged => "SOURCE_CHANGED", NoRetry,
        "The source revision changed under a staging snapshot or capture.";
    LibraryUnavailable => "LIBRARY_UNAVAILABLE", NoRetry,
        "The program's security library did not start, so the program did not run. A second \
         attempt in the same process cannot succeed, and the client has nothing to do.";
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// A wire string that is not a defined error code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownErrorCode;

impl fmt::Display for UnknownErrorCode {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("unknown error code")
    }
}

impl std::error::Error for UnknownErrorCode {}

impl FromStr for ErrorCode {
    type Err = UnknownErrorCode;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::from_wire(value).ok_or(UnknownErrorCode)
    }
}

/// Maximum length in bytes of an error message.
pub const MAX_ERROR_MESSAGE_LEN: usize = 1024;

/// The error object returned in a response or recorded on a receipt.
///
/// The message is plain text for a person or a log. The user interface translates the code into a
/// direct action and does not display protocol internals by default.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProtocolError {
    /// The stable code.
    pub code: ErrorCode,
    /// A plain message. It never carries credentials or command text.
    pub message: String,
    /// How the client may react. It must equal [`ErrorCode::retry_category`] for the code.
    pub retry: RetryCategory,
    /// An opaque identifier for correlating this failure with host diagnostics.
    pub diagnostic_id: Nullable<DiagnosticId>,
    /// True when a worker refused a request because the connection it arrived on no longer speaks
    /// for the controller generation that holds the worker's authority. The refusal is the same
    /// `PERMISSION_DENIED` every other refusal of authority is; the member says that the
    /// connection itself is spent, so a controller that reads it ends the link instead of keeping
    /// it for the next request, and stops the worker's lease with it.
    ///
    /// It travels from a worker to the control daemon on this machine, which ends the link and does
    /// not pass the member on to a device. It is absent from the wire when it is false, so every
    /// other error is byte for byte what a reader built before this member expects. The omission
    /// and the default go for different reasons. The omission stays until no reader of a build
    /// before this member can still be given an error, because such a reader rejects a member it
    /// does not know: a device, a shell integration bridge, or a worker or daemon of an earlier
    /// build. The default stays until no error written without the member can still be read, and
    /// that includes every error this build stores or sends while the omission stands: a plugin
    /// receipt keeps its error in storage.
    #[serde(default, skip_serializing_if = "core::ops::Not::not")]
    pub link_fenced: bool,
}

impl ProtocolError {
    /// Builds an error with the retry category the specification assigns to `code`.
    #[must_use]
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            retry: code.retry_category(),
            diagnostic_id: Nullable::null(),
            link_fenced: false,
        }
    }

    /// Marks this error as the refusal of a link that no longer holds a worker's authority
    /// ([`Self::link_fenced`]).
    #[must_use]
    pub fn for_a_fenced_link(mut self) -> Self {
        self.link_fenced = true;
        self
    }

    /// Attaches an opaque diagnostic identifier.
    #[must_use]
    pub fn with_diagnostic_id(mut self, diagnostic_id: DiagnosticId) -> Self {
        self.diagnostic_id = Nullable::some(diagnostic_id);
        self
    }

    /// Returns true when the retry category matches the code and the message is inside its bound.
    #[must_use]
    pub fn is_consistent(&self) -> bool {
        self.retry == self.code.retry_category() && self.message.len() <= MAX_ERROR_MESSAGE_LEN
    }
}

impl fmt::Display for ProtocolError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for ProtocolError {}

/// The longest error code word a store keeps, in bytes.
const MAX_KEPT_CODE_LEN: usize = 64;

/// Returns whether `text` is spelt as a wire error code: a capital letter, then capital letters,
/// digits and underscores, at most [`MAX_KEPT_CODE_LEN`] bytes in all.
fn is_wire_word(text: &str) -> bool {
    let mut bytes = text.bytes();
    bytes.next().is_some_and(|first| first.is_ascii_uppercase())
        && text.len() <= MAX_KEPT_CODE_LEN
        && bytes.all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_')
}

/// An error code as a store keeps it: the wire word, whether or not this build defines it.
///
/// A store written by a later build can hold a code this build has no variant for. A kept code is
/// the word itself, so a record never changes its bytes when a code is added, and a reader asks
/// [`Self::reading`] what the word means to this build. It is for what a store keeps. A message on
/// the wire carries [`ErrorCode`], the closed list.
///
/// It writes as the string and reads only a string spelt as a code, so a word that is not one is
/// refused when a record is decoded. Its schema is a constant string schema, so a new code moves
/// no digest.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct KeptErrorCode(String);

impl KeptErrorCode {
    /// The kept form of a code this build defines.
    #[must_use]
    pub fn of(code: ErrorCode) -> Self {
        Self(code.as_str().to_owned())
    }

    /// The wire word.
    #[must_use]
    pub fn wire(&self) -> &str {
        &self.0
    }

    /// What this build makes of the word.
    #[must_use]
    pub fn reading(&self) -> CodeReading<'_> {
        match ErrorCode::from_wire(&self.0) {
            Some(code) => CodeReading::Known(code),
            None => CodeReading::NotKnown(&self.0),
        }
    }
}

impl fmt::Display for KeptErrorCode {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// Text that is not spelt as an error code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotACodeWord;

impl fmt::Display for NotACodeWord {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("not an error code word")
    }
}

impl std::error::Error for NotACodeWord {}

impl FromStr for KeptErrorCode {
    type Err = NotACodeWord;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        is_wire_word(value)
            .then(|| Self(value.to_owned()))
            .ok_or(NotACodeWord)
    }
}

impl Serialize for KeptErrorCode {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for KeptErrorCode {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde::de::Error as _;
        let text = String::deserialize(deserializer)?;
        text.parse().map_err(|_| {
            D::Error::custom("an error code is capital letters, digits and underscores")
        })
    }
}

impl JsonSchema for KeptErrorCode {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "KeptErrorCode".into()
    }

    fn schema_id() -> std::borrow::Cow<'static, str> {
        "kalareach::KeptErrorCode".into()
    }

    fn json_schema(_generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
        schemars::json_schema!({
            "type": "string",
            "pattern": "^[A-Z][A-Z0-9_]{0,63}$",
            "description": "An error code as a store keeps it: the wire word, whether or not the reader defines it."
        })
    }
}

/// What a reader makes of a kept error code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CodeReading<'a> {
    /// A code this build defines.
    Known(ErrorCode),
    /// A word spelt as a code that this build does not define, such as a code of a later build.
    NotKnown(&'a str),
}

impl<'a> CodeReading<'a> {
    /// Reads the text a store kept as a code, or returns `None` when the text is not spelt as one.
    #[must_use]
    pub fn of_text(text: &'a str) -> Option<Self> {
        if let Some(code) = ErrorCode::from_wire(text) {
            return Some(Self::Known(code));
        }
        is_wire_word(text).then_some(Self::NotKnown(text))
    }

    /// The word as the wire spells it.
    #[must_use]
    pub fn word(&self) -> &'a str {
        match self {
            Self::Known(code) => code.as_str(),
            Self::NotKnown(word) => word,
        }
    }

    /// The code a reader may act on. A word this build does not define is read as an outcome that
    /// is not known: the record is of an action that was claimed, and what it came to is not
    /// established. It is never a definite refusal.
    #[must_use]
    pub fn conservative(&self) -> ErrorCode {
        match self {
            Self::Known(code) => *code,
            Self::NotKnown(_) => ErrorCode::OutcomeUnknown,
        }
    }

    /// The words a reader keeps for an error: `said` as it stands for a defined code, and for a
    /// word this build does not define `said` followed by a note that names the word. The result
    /// stays within [`MAX_ERROR_MESSAGE_LEN`] bytes where the note is added: `said` is cut to make
    /// room, never the note.
    #[must_use]
    pub fn naming(&self, said: &str) -> String {
        let Self::NotKnown(word) = self else {
            return said.to_owned();
        };
        let note = format!("the error code {word} is not one this build defines");
        if said.is_empty() {
            return note;
        }
        let mut end = said
            .len()
            .min(MAX_ERROR_MESSAGE_LEN.saturating_sub(note.len() + 2));
        while !said.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}; {note}", &said[..end])
    }
}

/// The error a store kept, with its code as the wire word.
///
/// It has the members of [`ProtocolError`], in the same order and under the same names, and
/// writes the same bytes for every error whose code this build defines. A record written by a
/// later build under a code this build does not define reads here, which [`ProtocolError`] cannot
/// do.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct KeptError {
    /// The code, as the wire spells it.
    pub code: KeptErrorCode,
    /// A plain message.
    pub message: String,
    /// How the client may react.
    pub retry: RetryCategory,
    /// An opaque identifier for correlating this failure with host diagnostics.
    pub diagnostic_id: Nullable<DiagnosticId>,
    /// As [`ProtocolError::link_fenced`]. The omission stands for the reason given there. The
    /// default stands while a record written without the member can still be read: a plugin
    /// receipt keeps its error in storage.
    #[serde(default, skip_serializing_if = "core::ops::Not::not")]
    pub link_fenced: bool,
}

impl From<ProtocolError> for KeptError {
    fn from(error: ProtocolError) -> Self {
        Self {
            code: KeptErrorCode::of(error.code),
            message: error.message,
            retry: error.retry,
            diagnostic_id: error.diagnostic_id,
            link_fenced: error.link_fenced,
        }
    }
}

impl KeptError {
    /// The error as this build defines it, or the kept code when this build does not define it.
    ///
    /// # Errors
    ///
    /// Returns the kept code when it is a word this build has no variant for.
    pub fn reading(&self) -> Result<ProtocolError, &KeptErrorCode> {
        match self.code.reading() {
            CodeReading::Known(code) => Ok(ProtocolError {
                code,
                message: self.message.clone(),
                retry: self.retry,
                diagnostic_id: self.diagnostic_id.clone(),
                link_fenced: self.link_fenced,
            }),
            CodeReading::NotKnown(_) => Err(&self.code),
        }
    }

    /// The error a reader acts on: the kept error when this build defines its code, and otherwise
    /// `OUTCOME_UNKNOWN` with the message and a note that names the word.
    #[must_use]
    pub fn conservative(&self) -> ProtocolError {
        match self.reading() {
            Ok(error) => error,
            Err(code) => ProtocolError::new(
                ErrorCode::OutcomeUnknown,
                code.reading().naming(&self.message),
            ),
        }
    }
}

/// The failure a store kept for an action, read back by a reader that acts only on codes it
/// defines.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeptFailure {
    /// The code to act on.
    pub code: ErrorCode,
    /// What the failure said.
    pub detail: String,
}

impl KeptFailure {
    /// Reads a failure back from the code text and the words a store kept.
    ///
    /// A code this build defines is what it was. A word spelt as a code that this build does not
    /// define reads as `OUTCOME_UNKNOWN`, and the detail names the word. Text that is not spelt as
    /// a code reads as `OUTCOME_UNKNOWN` too and is not copied into the detail. `said` makes the
    /// words the store kept, or the words for a store that kept none; it is given the code as it
    /// may be shown.
    #[must_use]
    pub fn read(code: &str, said: impl FnOnce(&str) -> String) -> Self {
        let reading = CodeReading::of_text(code);
        let shown = reading
            .as_ref()
            .map_or("a code this build cannot read", CodeReading::word);
        let said = said(shown);
        match reading {
            Some(reading) => Self {
                code: reading.conservative(),
                detail: reading.naming(&said),
            },
            None => Self {
                code: ErrorCode::OutcomeUnknown,
                detail: said,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// KR-REQ-09.12: an error that does not mark a spent link is the frame a reader built before
    /// the marker expects, which rejects a member it does not know; one that marks it says so, and
    /// reads back marked.
    #[test]
    fn a_marker_is_on_the_wire_only_for_a_refusal_of_a_spent_link() {
        let ordinary = ProtocolError::new(ErrorCode::PermissionDenied, "refused");
        let json = serde_json::to_value(&ordinary).expect("encodes");
        assert!(json.get("link_fenced").is_none(), "{json}");
        let decoded: ProtocolError = serde_json::from_value(json).expect("decodes");
        assert_eq!(decoded, ordinary);
        assert!(!decoded.link_fenced);

        let marked = ordinary.for_a_fenced_link();
        let json = serde_json::to_value(&marked).expect("encodes");
        assert_eq!(
            json.get("link_fenced"),
            Some(&serde_json::Value::Bool(true))
        );
        let decoded: ProtocolError = serde_json::from_value(json).expect("decodes");
        assert_eq!(decoded, marked);
        assert!(decoded.link_fenced);
        assert_eq!(decoded.code, ErrorCode::PermissionDenied);
    }

    const LATER: &str = "A_CODE_FROM_A_LATER_BUILD";

    fn cbor<T: Serialize>(value: &T) -> Vec<u8> {
        kr_cbor::to_canonical_vec(value).expect("encodes as CBOR")
    }

    fn from_cbor<T: serde::de::DeserializeOwned + Serialize>(
        bytes: &[u8],
    ) -> Result<T, kr_cbor::CborError> {
        kr_cbor::from_canonical_slice(bytes, &kr_cbor::Limits::DEFAULT)
    }

    /// A store keeps the word of every defined code, and a record written under a kept code is the
    /// record written under the code itself: the same JSON text and the same CBOR bytes.
    #[test]
    fn a_kept_code_writes_the_bytes_of_the_defined_code_for_every_code() {
        for code in ErrorCode::ALL {
            let kept = KeptErrorCode::of(*code);
            assert_eq!(kept.wire(), code.as_str());
            assert_eq!(kept.reading(), CodeReading::Known(*code));
            assert_eq!(
                serde_json::to_string(&kept).expect("encodes"),
                serde_json::to_string(code).expect("encodes"),
                "{code}"
            );
            assert_eq!(cbor(&kept), cbor(code), "{code}");
            let back: KeptErrorCode = from_cbor(&cbor(code)).expect("a defined code decodes");
            assert_eq!(back, kept, "{code}");
            let back: KeptErrorCode =
                serde_json::from_str(&serde_json::to_string(code).expect("encodes"))
                    .expect("a defined code decodes");
            assert_eq!(back, kept, "{code}");
        }
    }

    /// An error kept under a defined code is byte for byte the protocol error, whatever else it
    /// holds, and reads back as the same protocol error.
    #[test]
    fn a_kept_error_writes_the_bytes_of_the_protocol_error_for_every_code() {
        let diagnostic = crate::ids::DiagnosticId::new("diag-7f3a").expect("an identifier");
        for code in ErrorCode::ALL {
            let plain = ProtocolError::new(*code, "a message");
            let identified =
                ProtocolError::new(*code, "another message").with_diagnostic_id(diagnostic.clone());
            let fenced = ProtocolError::new(*code, "a third message").for_a_fenced_link();
            let everything = ProtocolError::new(*code, "a fourth message")
                .with_diagnostic_id(diagnostic.clone())
                .for_a_fenced_link();
            for error in [plain, identified, fenced, everything] {
                let kept = KeptError::from(error.clone());
                assert_eq!(
                    serde_json::to_string(&kept).expect("encodes"),
                    serde_json::to_string(&error).expect("encodes"),
                    "{error:?}"
                );
                assert_eq!(cbor(&kept), cbor(&error), "{error:?}");
                let from_json: KeptError =
                    serde_json::from_str(&serde_json::to_string(&error).expect("encodes"))
                        .expect("decodes");
                let from_bytes: KeptError = from_cbor(&cbor(&error)).expect("decodes");
                assert_eq!(from_json, kept);
                assert_eq!(from_bytes, kept);
                assert_eq!(kept.reading().expect("a defined code"), error);
                assert_eq!(kept.conservative(), error);
            }
        }
    }

    /// A word spelt as a code that this build does not define is kept with its word, written back
    /// as it came, and read as not known.
    #[test]
    fn a_word_no_build_here_defines_is_kept_as_the_word_and_reads_as_not_known() {
        let kept: KeptErrorCode =
            serde_json::from_str(&format!("\"{LATER}\"")).expect("a code word decodes");
        assert_eq!(kept.wire(), LATER);
        assert_eq!(kept.reading(), CodeReading::NotKnown(LATER));
        assert_eq!(
            serde_json::to_string(&kept).expect("encodes"),
            format!("\"{LATER}\"")
        );
        let from_bytes: KeptErrorCode = from_cbor(&cbor(&LATER)).expect("a code word decodes");
        assert_eq!(from_bytes, kept);
        assert_eq!(cbor(&from_bytes), cbor(&LATER));
        assert!(ErrorCode::from_wire(LATER).is_none());
    }

    /// A kept code accepts the words the wire spells, up to sixty-four bytes, and nothing else, in
    /// either form: a stored record that carries other text is refused when it is decoded.
    #[test]
    fn text_that_is_not_spelt_as_a_code_is_refused_when_a_record_is_decoded() {
        let longest = format!("A{}", "B".repeat(63));
        let kept: KeptErrorCode =
            serde_json::from_str(&format!("\"{longest}\"")).expect("sixty-four bytes decode");
        assert_eq!(kept.wire(), longest);
        for text in [
            "",
            "a_code",
            "Mixed_Case",
            "1_FIRST_A_DIGIT",
            "_FIRST_AN_UNDERSCORE",
            "HAS-A-DASH",
            "HAS A SPACE",
            "HAS_A_NEWLINE\n",
            "HAS_A_BACKTICK`",
            "ÉCODE",
            &format!("A{}", "B".repeat(64)),
        ] {
            assert!(
                serde_json::from_str::<KeptErrorCode>(&serde_json::to_string(text).expect("text"))
                    .is_err(),
                "JSON accepted {text:?}"
            );
            assert!(
                from_cbor::<KeptErrorCode>(&cbor(&text)).is_err(),
                "CBOR accepted {text:?}"
            );
            assert!(text.parse::<KeptErrorCode>().is_err(), "{text:?}");
            assert_eq!(CodeReading::of_text(text), None, "{text:?}");
        }
        assert!(serde_json::from_str::<KeptErrorCode>("7").is_err());
        assert!(serde_json::from_str::<KeptErrorCode>("null").is_err());
        assert!(serde_json::from_str::<KeptErrorCode>("[65]").is_err());
    }

    /// The schema of a kept code names no code, so a new code moves no digest, and neither kept
    /// type is part of the wire surface.
    #[test]
    fn the_schema_of_a_kept_code_names_no_code_and_the_types_stay_off_the_wire() {
        let schema = crate::schema::schema_for::<KeptError>().to_string();
        for code in ErrorCode::ALL {
            assert!(!schema.contains(code.as_str()), "{code} is in {schema}");
        }
        assert!(schema.contains("KeptErrorCode"), "{schema}");
        let wire = crate::schema::protocol_schema().to_string();
        assert!(!wire.contains("KeptErrorCode"), "on the wire surface");
        assert!(!wire.contains("KeptError"), "on the wire surface");
    }

    /// An error kept under a word this build does not define reads, and a reader that acts on it
    /// is given an outcome that is not known with the word named: never a definite code, and
    /// never a message beyond the bound.
    #[test]
    fn an_error_kept_under_a_word_no_build_here_defines_reads_as_an_outcome_not_known() {
        let json = format!(
            "{{\"code\":\"{LATER}\",\"message\":\"the work stopped\",\"retry\":\"no_retry\",\"diagnostic_id\":null}}"
        );
        let kept: KeptError = serde_json::from_str(&json).expect("decodes");
        assert_eq!(kept.reading().expect_err("not defined").wire(), LATER);
        assert_eq!(serde_json::to_string(&kept).expect("encodes"), json);
        let conservative = kept.conservative();
        assert_eq!(conservative.code, ErrorCode::OutcomeUnknown);
        assert_eq!(conservative.retry, RetryCategory::OutcomeUnknown);
        assert!(conservative.message.starts_with("the work stopped"));
        assert!(conservative.message.contains(LATER), "{conservative:?}");
        assert!(conservative.is_consistent());

        let long = KeptError {
            message: "é".repeat(2000),
            ..kept.clone()
        };
        let cut = long.conservative();
        assert!(
            cut.message.len() <= MAX_ERROR_MESSAGE_LEN,
            "{}",
            cut.message.len()
        );
        assert!(cut.message.contains(LATER));
        assert!(cut.is_consistent());

        let unknown_member = json.replace("\"retry\"", "\"extra\":1,\"retry\"");
        assert!(serde_json::from_str::<KeptError>(&unknown_member).is_err());
    }

    /// A reader that keeps a failure as text reads it back by what this build defines: a defined
    /// code as it was, a word it does not define as an outcome not known that names the word, and
    /// text that is no code word as an outcome not known that copies none of it.
    #[test]
    fn a_failure_kept_as_text_reads_back_without_a_definite_code_for_a_word_not_known() {
        let said = |_: &str| "a chunk".to_owned();
        let known = KeptFailure::read("ATTACHMENT_INTEGRITY", said);
        assert_eq!(known.code, ErrorCode::AttachmentIntegrity);
        assert_eq!(known.detail, "a chunk");

        let later = KeptFailure::read(LATER, said);
        assert_eq!(later.code, ErrorCode::OutcomeUnknown);
        assert!(later.detail.starts_with("a chunk"), "{}", later.detail);
        assert!(later.detail.contains(LATER), "{}", later.detail);

        let none_kept = KeptFailure::read(LATER, |shown| format!("recorded as {shown}"));
        assert_eq!(none_kept.code, ErrorCode::OutcomeUnknown);
        assert!(none_kept.detail.contains(&format!("recorded as {LATER}")));
        let defined_none = KeptFailure::read("SOURCE_CHANGED", |shown| format!("as {shown}"));
        assert_eq!(defined_none.code, ErrorCode::SourceChanged);
        assert_eq!(defined_none.detail, "as SOURCE_CHANGED");

        let hostile = "run `rm -rf ~` in /Users/someone\n";
        let bad = KeptFailure::read(hostile, said);
        assert_eq!(bad.code, ErrorCode::OutcomeUnknown);
        assert_eq!(bad.detail, "a chunk");
        let bad_none = KeptFailure::read(hostile, |shown| format!("recorded as {shown}"));
        assert_eq!(bad_none.code, ErrorCode::OutcomeUnknown);
        assert!(!bad_none.detail.contains("rm -rf"), "{}", bad_none.detail);
        assert!(!bad_none.detail.contains("/Users"), "{}", bad_none.detail);

        let long = KeptFailure::read(LATER, |_| "é".repeat(2000));
        assert!(long.detail.len() <= MAX_ERROR_MESSAGE_LEN);
        assert!(long.detail.contains(LATER));
    }
}
