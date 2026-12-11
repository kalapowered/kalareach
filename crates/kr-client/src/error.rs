//! What can go wrong for a client.

use kr_protocol::error::{ErrorCode, ProtocolError, RetryCategory};
use kr_protocol::method::{Method, MethodVersion};

use kr_transport::proxy::ProxyLoginKind;

use crate::retry::{Decision, Failure, RequestClass, UserAction};
use crate::services::alternatives::Alternatives;
use crate::shown::{Said, Shown};

/// A client failure.
///
/// What it says is a [`Shown`], so no rendering of it carries what a host, a service or a file
/// sent: [`Said`] is its `Display` and its `Debug`. Five variants hold another crate's value,
/// because other crates build them and match on what is inside ([`Self::Transport`],
/// [`Self::Ipc`], [`Self::Host`], [`Self::Refused`] and [`Self::OutcomeUnknown`]); each is rendered
/// through its reducer or door and none is this error's `source()`, so a logger that walks a source
/// chain meets only what this rendering says.
#[non_exhaustive]
pub enum ClientError {
    /// The transport failed.
    Transport(kr_transport::TransportError),
    /// The local socket or named pipe failed.
    Ipc(kr_ipc::IpcError),
    /// The host answered with an error.
    Host(ProtocolError),
    /// The request was not sent, or the connection was not made, because of the login the proxy
    /// asks for. After a refusal of the host's login the request is not sent again until the host
    /// restarts, except for [`ProxyLoginKind::Needed`], which keeps the retry the request had.
    ProxyLogin(ProxyLoginKind),
    /// A managed service refused the request.
    ///
    /// The refusal is the protocol error a caller branches on, and the delay beside it is what the
    /// service asked for, in seconds, when it said. It is separate from [`Self::Host`] for two
    /// reasons. Honouring a stated delay is the difference between backing off and being refused
    /// again, and a delay inside a message is a delay nothing can act on. And a service knows more
    /// about its own refusal than the required code set can carry: section 23 has one
    /// `PERMISSION_DENIED`, and a service uses it both for a caller that is not signed in and for
    /// an account that may not do this, so it says which by carrying the action. A service refusal
    /// is therefore this variant whether or not it named a delay.
    Refused {
        /// What the service said was wrong.
        error: ProtocolError,
        /// Seconds to wait before sending the same request again, when the service said.
        retry_after_seconds: Option<u64>,
        /// What a person does about it.
        ///
        /// The service classifies its own refusal, because it is the only thing that can. Section
        /// 23's required codes have one `PERMISSION_DENIED`, and a service uses it both for a
        /// caller that is not signed in and for an account that may not do this; the code cannot
        /// carry the difference and the service already knows it.
        action: UserAction,
        /// The code the service named, when it is one this client's contract names.
        ///
        /// A caller whose decision turns on which refusal it was reads it here: two service codes
        /// can share one protocol code and one action.
        service_code: Option<&'static str>,
        /// The alternatives the service named beside a refusal for a short budget: the paths that
        /// still work. They change what a person is told and nothing a caller does, so no
        /// decision reads them.
        alternatives: Alternatives,
    },
    /// A value could not be encoded or decoded as KR-CBOR-1.
    ///
    /// It holds what [`Shown::cbor`] says of the failure, which is how every KR-CBOR-1 failure
    /// becomes this: the conversion reduces it, so `?` cannot carry a decoder's own words.
    Cbor(Shown),
    /// The method's registry entry forbids this call shape.
    WrongEffect {
        /// The method that was called.
        method: Method,
        /// What the registry says it is.
        expected: &'static str,
        /// How it was called.
        actual: &'static str,
    },
    /// This build does not implement the method at that version.
    UnsupportedVersion {
        /// The method that was called.
        method: Method,
        /// The version this build implements.
        supported: MethodVersion,
        /// The version that was asked for.
        requested: MethodVersion,
    },
    /// The connection already has as many outstanding mutations as it is allowed.
    TooManyOutstandingMutations {
        /// The negotiated bound.
        limit: usize,
    },
    /// This client already holds as many unresolved actions as it will track.
    ///
    /// An unresolved action is never forgotten, so a client that cannot reach its host eventually
    /// stops submitting rather than accumulating uncertainty without bound.
    TooManyUnresolvedActions {
        /// The bound.
        limit: usize,
    },
    /// The host has not issued an action window for this connection.
    NoActionWindow,
    /// A composed mutation was handed to the wrong connection, and nothing was sent.
    ///
    /// The first send belongs to the connection that composed it, whose window admits it, and a
    /// repeat belongs to any other, which can only be answered from the host's record. Neither is
    /// the host's answer, and a caller that classifies answers must not take this for one.
    Misdirected {
        /// Whether the call was a repeat (otherwise the first send).
        repeating: bool,
    },
    /// A composed mutation was handed to a connection to another host, or acting as another user,
    /// than the one it was composed for, and nothing was sent.
    ///
    /// The host keeps its record of an action under the actor that sent it, so a repeat to
    /// another host or as another actor finds no record, and what it finds instead is a first
    /// admission or a refusal that says nothing of the action. It is not sent.
    OtherHost,
    /// This client is still accounting for the action, so it cannot carry another request, and
    /// nothing was sent.
    ///
    /// It is not the host's answer: the earlier request can still be in flight or have been
    /// answered, and a caller that classifies answers must not take this for a refusal of it.
    StillAccounting,
    /// None of the request was written: the caller's time for sending it had run out, or the
    /// caller no longer wanted it sent, or the connection could take no frame (it had ended, its
    /// writer was left in the middle of another frame, or its write failed before a byte went). The
    /// host reads no request and the action is not on this client's book.
    ///
    /// It is not the host's answer: the host never acted on the request. A caller that bounded the
    /// send ([`crate::session::Session::send_before`]) learns here that no request left, and may
    /// send the same request again. When the transport had begun to write the frame, the
    /// connection ended with it, so that the host reads a frame that stops short, and the answer
    /// is [`Self::ConnectionEnded`] and not this one.
    Withheld,
    /// The connection ended before the request was answered.
    ///
    /// A bounded send ([`crate::session::Session::send_before`]) that was stopped after part of its
    /// frame went is answered so: the connection ended with the frame, the host reads a frame that
    /// stops short and acts on none of it, and the request is not sent again on this connection.
    ConnectionEnded,
    /// The connection ended after a mutation was sent, so its outcome is unknown.
    ///
    /// The action identifier is named because section 9 forbids dispatching it again: the client
    /// asks the host what became of this action, and shows the user that the outcome is uncertain.
    /// It never submits the same intent under a new identifier to find out.
    SubmissionUncertain {
        /// The action whose outcome is unknown.
        action_id: kr_protocol::ids::ActionId,
    },
    /// The host answered that it cannot say whether a mutation happened, and this is the action.
    ///
    /// The client made and recorded the action's identifier before it sent the request, and the
    /// host's answer names none, so the two are carried together. The host's refusal is as it said
    /// it. The action stays unresolved: the caller asks the host what became of it, as for
    /// [`Self::SubmissionUncertain`], and never submits it again. Unlike a connection that ended,
    /// this answer says nothing against the connection it came on.
    OutcomeUnknown {
        /// The action whose outcome the host could not establish.
        action_id: kr_protocol::ids::ActionId,
        /// What the host said.
        error: ProtocolError,
    },
    /// The host requires a fresh snapshot before it will serve this stream again.
    ResyncRequired,
    /// No implementation of a managed service is configured.
    ServiceNotConfigured(&'static str),
    /// This device's draft store refused.
    ///
    /// Boxed because it carries a path and an operating-system failure, which would otherwise make
    /// every client failure as large as the largest one.
    Draft(Box<crate::drafts::DraftError>),
}

impl ClientError {
    /// Returns the stable code a caller reacts to.
    #[must_use]
    pub fn code(&self) -> ErrorCode {
        match self {
            Self::Host(error) | Self::Refused { error, .. } => error.code,
            Self::ProxyLogin(_) => ErrorCode::UpstreamUnavailable,
            Self::Transport(error) => error.to_protocol_error().code,
            Self::Ipc(error) => error.to_protocol_error().code,
            Self::Cbor(_)
            | Self::WrongEffect { .. }
            | Self::Misdirected { .. }
            | Self::OtherHost
            | Self::StillAccounting => ErrorCode::InvalidArgument,
            Self::Withheld => ErrorCode::ResourceUnavailable,
            Self::UnsupportedVersion { .. } => ErrorCode::UnsupportedSchema,
            Self::TooManyOutstandingMutations { .. }
            | Self::TooManyUnresolvedActions { .. }
            | Self::NoActionWindow => ErrorCode::ResourceUnavailable,
            Self::ConnectionEnded => ErrorCode::ResourceUnavailable,
            Self::SubmissionUncertain { .. } => ErrorCode::OutcomeUnknown,
            Self::OutcomeUnknown { error, .. } => error.code,
            Self::ResyncRequired => ErrorCode::ResyncRequired,
            Self::ServiceNotConfigured(_) => ErrorCode::HostNotConfigured,
            Self::Draft(error) => error.code(),
        }
    }

    /// The code a managed service named when it refused, when this client's contract names it.
    #[must_use]
    pub const fn service_code(&self) -> Option<&'static str> {
        match self {
            Self::Refused { service_code, .. } => *service_code,
            _ => None,
        }
    }

    /// The alternatives a managed service named when it refused for a short budget. Empty for
    /// every other failure, and for every refusal that named none, which is a fault.
    #[must_use]
    pub fn alternatives(&self) -> &Alternatives {
        match self {
            Self::Refused { alternatives, .. } => alternatives,
            _ => Self::NO_ALTERNATIVES,
        }
    }

    /// Whether the text a person reads of this failure already says when to try again or what to
    /// do meanwhile, because the refusal carries a delay or a list of alternatives that the text
    /// is composed from. A surface that would add a line of its own after the text, such as
    /// "Wait a moment and try again.", leaves it out when this is true.
    ///
    /// It reads the refusal's own fields, never a text: a service's words are data and can hold
    /// anything, so no text says what the fields say.
    #[must_use]
    pub fn says_its_own_next_step(&self) -> bool {
        match self {
            Self::Refused {
                retry_after_seconds,
                alternatives,
                ..
            } => retry_after_seconds.is_some() || !alternatives.is_empty(),
            _ => false,
        }
    }

    /// What a failure that is not a refusal names.
    pub(crate) const NO_ALTERNATIVES: &'static Alternatives = &Alternatives::none();

    /// Returns what the retry policy makes of this failure for a request of `class`.
    ///
    /// This is how a caller reaches the policy for everything the library does not retry itself:
    /// the recovery step, and the direct action a user interface offers instead of the code. The
    /// action is [`Self::user_action`]'s, so a caller reading the decision and a caller reading the
    /// action are told the same thing.
    #[must_use]
    pub fn decision(&self, class: RequestClass) -> Decision {
        let retry_after = match self {
            Self::Refused {
                retry_after_seconds,
                ..
            } => retry_after_seconds.map(std::time::Duration::from_secs),
            _ => None,
        };
        let mut decision = crate::retry::decision(
            Failure {
                code: self.code(),
                retry_after,
            },
            class,
        );
        decision.action = self.user_action();
        if self.stopped_by_proxy_login().is_some() {
            // The code alone would say `Transient`: the proxy will turn the same request away.
            decision.recovery = crate::retry::Recovery::Stop;
        }
        decision
    }

    /// The kind of the proxy-login failure this is, when the request was not sent and is not sent
    /// again until the host restarts: [`ProxyLoginKind::Needed`] is not one, because no login was
    /// refused and the request keeps the retry it had.
    #[must_use]
    pub fn stopped_by_proxy_login(&self) -> Option<ProxyLoginKind> {
        match self {
            Self::ProxyLogin(kind) if kind.stops_until_restart() => Some(*kind),
            _ => None,
        }
    }

    /// Returns the direct action a user interface offers for this failure.
    ///
    /// Section 23: the interface translates a code into a direct action and does not display raw
    /// protocol internals by default. The plain message is still there for a log or a details view.
    ///
    /// Most failures are translated by the code alone. The two that are not are the ones whose
    /// refuser knows more than its code can say: a managed service classifies its own refusal, and
    /// this device's draft store has its own answers, because a draft that will not fit is not a
    /// reason to update the application.
    #[must_use]
    pub fn user_action(&self) -> UserAction {
        match self {
            Self::Refused { action, .. } => *action,
            Self::Draft(error) => error.user_action(),
            other => crate::retry::user_action(other.code()),
        }
    }
}

impl From<ProtocolError> for ClientError {
    fn from(error: ProtocolError) -> Self {
        if error.code == ErrorCode::ResyncRequired {
            Self::ResyncRequired
        } else {
            Self::Host(error)
        }
    }
}

impl From<kr_transport::TransportError> for ClientError {
    fn from(error: kr_transport::TransportError) -> Self {
        Self::Transport(error)
    }
}

impl From<kr_ipc::IpcError> for ClientError {
    fn from(error: kr_ipc::IpcError) -> Self {
        Self::Ipc(error)
    }
}

/// A KR-CBOR-1 failure becomes what [`Shown::cbor`] says of it, and nothing else of it is kept.
impl From<kr_cbor::CborError> for ClientError {
    fn from(error: kr_cbor::CborError) -> Self {
        Self::Cbor(Shown::cbor(&error))
    }
}

impl Said for ClientError {
    fn said(&self) -> Shown {
        match self {
            Self::Transport(error) => Shown::transport(error),
            Self::Ipc(error) => Shown::ipc(error),
            Self::ProxyLogin(kind) => crate::shown!(
                "{}: {}",
                ErrorCode::UpstreamUnavailable,
                Shown::said(kind.clause())
            ),
            Self::Host(error) => crate::shown!("{}: {}", error.code, Shown::protocol(error)),
            Self::Refused {
                error,
                retry_after_seconds,
                ..
            } => match retry_after_seconds {
                Some(seconds) => crate::shown!(
                    "{}: {} (retry after {}s)",
                    error.code,
                    Shown::protocol(error),
                    *seconds
                ),
                None => crate::shown!("{}: {}", error.code, Shown::protocol(error)),
            },
            Self::Cbor(fault) => crate::shown!("the message was not canonical: {}", *fault),
            Self::WrongEffect {
                method,
                expected,
                actual,
            } => crate::shown!(
                "{} is a {} and cannot be called as a {}",
                *method,
                *expected,
                *actual
            ),
            Self::UnsupportedVersion {
                method,
                supported,
                requested,
            } => crate::shown!("{} is version {}, not {}", *method, *supported, *requested),
            Self::TooManyOutstandingMutations { limit } => {
                crate::shown!("{} mutations are already outstanding", *limit)
            }
            Self::TooManyUnresolvedActions { limit } => {
                crate::shown!("{} actions are already unresolved", *limit)
            }
            Self::NoActionWindow => Shown::said("no action window is current"),
            Self::Misdirected { repeating: false } => {
                Shown::said("a composed mutation is sent first on the connection that composed it")
            }
            Self::Misdirected { repeating: true } => Shown::said(
                "a mutation is repeated on a connection other than the one that composed it",
            ),
            Self::OtherHost => Shown::said(
                "a composed mutation is repeated only to the host, and as the user, it was composed \
                 for",
            ),
            Self::StillAccounting => Shown::said(
                "that action is one this client is still accounting for, so it cannot carry \
                 another request",
            ),
            Self::Withheld => Shown::said(
                "nothing of the request was written, because the time given for sending it ran \
                 out or the connection could take no frame",
            ),
            Self::ConnectionEnded => {
                Shown::said("the connection ended before the request was answered")
            }
            Self::SubmissionUncertain { action_id } => crate::shown!(
                "the outcome of action {} is unknown: the connection ended after it was sent",
                *action_id
            ),
            Self::OutcomeUnknown { action_id, error } => crate::shown!(
                "the host cannot say whether action {} happened: {}",
                *action_id,
                Shown::protocol(error)
            ),
            Self::ResyncRequired => Shown::said("the host requires a resynchronisation"),
            Self::ServiceNotConfigured(what) => {
                crate::shown!("no managed service is configured for {}", *what)
            }
            Self::Draft(error) => crate::shown!("{}", **error),
        }
    }
}

crate::display_as_said!(ClientError);
crate::debug_as_display!(ClientError);

/// No variant is this error's `source()`: what each says is in its own rendering, and the values
/// three of them hold are another crate's, whose own rendering is what this one exists to keep
/// out of a log.
impl std::error::Error for ClientError {}

/// What a host's refusal says of the action it answers.
///
/// The protocol sorts every code into a retry category, and a host's answer to a send falls into
/// three kinds by it. A client settles a send, drops it from what it keeps to retry or ask about,
/// and tells a person it was refused, only on a definite word. A send refused for now is not
/// settled by that word: a client that may send the same action again keeps it for that, and one
/// that never sends the action again takes it as not taken and acts anew. An unknown outcome stays
/// unknown. The places that decide this ask here, so the three kinds are told apart by one rule.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostWord {
    /// The host's own refusal outside the `Transient` and `OutcomeUnknown` categories: the action
    /// did not happen and will not.
    Definite,
    /// A transient refusal: nothing took effect now, and the same send may be tried again and may
    /// yet land.
    Transient,
    /// The host cannot establish whether the action happened.
    Unknown,
}

impl HostWord {
    /// What a refusal under `code` says.
    #[must_use]
    pub const fn of(code: ErrorCode) -> Self {
        match code.retry_category() {
            RetryCategory::Transient => Self::Transient,
            RetryCategory::OutcomeUnknown => Self::Unknown,
            RetryCategory::NoRetry | RetryCategory::Resync | RetryCategory::ConfigurationChange => {
                Self::Definite
            }
        }
    }

    /// Whether this is the host's definite word that the action did not happen.
    #[must_use]
    pub const fn is_definite(self) -> bool {
        matches!(self, Self::Definite)
    }
}

/// Whether a host's refusal under `code` is its definite word that the action did not happen.
#[must_use]
pub const fn is_definite(code: ErrorCode) -> bool {
    HostWord::of(code).is_definite()
}

/// A refusal this library makes itself, with the code a caller reacts to and what it says.
///
/// The one place a protocol error is built from text in this library and the command line, so the
/// message of every refusal either crate makes is a [`Shown`].
#[must_use]
pub fn refusal(code: ErrorCode, message: Shown) -> ProtocolError {
    ProtocolError::new(code, message.into_string())
}

impl ClientError {
    /// A refusal this library makes itself, as a client failure.
    #[must_use]
    pub fn refusal(code: ErrorCode, message: Shown) -> Self {
        Self::Host(refusal(code, message))
    }
}

/// What is known of one request that failed: whether the computer refused it, whether it cannot
/// have received it, or neither.
///
/// It is what a person is told and what decides whether the act is offered again. It comes from the
/// stage the request reached and the evidence of the operation, never from an error's type or code
/// alone: the library and its callers build [`ClientError::Host`] and [`ProtocolError`] values of
/// their own, so neither proves that the computer answered.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Known {
    /// The computer answered and refused the request.
    Refused,
    /// No request reached the computer: it cannot have received one. A part of a frame that left
    /// this device is no request, because the computer acts on no partial frame.
    NotSent,
    /// Anything else: a whole write, a lost answer, the computer's own word that it cannot say, or
    /// a stage the code lost.
    Unknown,
}

impl Known {
    /// What the computer's answer under `code` says of the request it answers: that it refused it,
    /// or, when the code is the computer's own word that it cannot say what became of the request,
    /// that nothing is known.
    ///
    /// The one word for a code. A caller that holds an answer read off the wire asks here, so a
    /// refusal under a code of the unknown class is never told as a refusal.
    #[must_use]
    pub const fn of_answer(code: ErrorCode) -> Self {
        match HostWord::of(code) {
            HostWord::Unknown => Self::Unknown,
            HostWord::Definite | HostWord::Transient => Self::Refused,
        }
    }
}

/// What the caller of [`ClientError::known`] can vouch for about where the error came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Evidence {
    /// The error came out of a submitted mutation ([`crate::session::Session::mutate`] or its send
    /// family). There the computer's refusals are answers, a connection that ended, a value that
    /// could not be encoded and a transport that failed arise only before a whole frame left (a
    /// frame cut short is no request), and a write that failed or a wait that ended is
    /// [`ClientError::SubmissionUncertain`].
    Submission,
    /// Any other caller: a read, a connection being opened, a conversion that lost its stage.
    Unplaced,
}

impl ClientError {
    /// What is known of the request that failed with this error, given what the caller can vouch
    /// for.
    ///
    /// The one sort of failures by what is known of the request. It names every variant and has no
    /// arm for the rest, so a new variant does not compile until it has a value. A variant that
    /// the library or a caller also builds from its own checks ([`Self::Host`],
    /// [`Self::ResyncRequired`], [`Self::Draft`]) has the value of its stage only under
    /// [`Evidence::Submission`], and is unknown where the stage is lost. An answer of the computer
    /// that says it cannot say ([`Known::of_answer`]) is unknown under every evidence.
    #[must_use]
    pub fn known(&self, evidence: Evidence) -> Known {
        let submitted = matches!(evidence, Evidence::Submission);
        match self {
            Self::Host(error) => {
                if submitted {
                    Known::of_answer(error.code)
                } else {
                    Known::Unknown
                }
            }
            Self::ResyncRequired => {
                if submitted {
                    Known::Refused
                } else {
                    Known::Unknown
                }
            }
            // A managed service's refusal is the service's own answer, and the library also builds
            // one with the code of an outcome that nobody can establish (a service that failed
            // during the request, or one that cannot account for a call): that is no refusal.
            Self::Refused { error, .. } => Known::of_answer(error.code),
            // The computer's own word that it cannot say, and a send whose outcome was lost.
            Self::OutcomeUnknown { .. } | Self::SubmissionUncertain { .. } => Known::Unknown,
            // A connection that ended is the computer's no-request only where the stage says so: a
            // send that was cut short ended with its frame, and the computer reads a payload that
            // stops short as an error before it decodes any of it, so it acts on no part of it
            // (`kr_transport::codec`, `FrameReader::read_message_within`, `read_length` and
            // `read_exact`). A value that could not be encoded, a transport and a local socket
            // that failed arise before a frame leaves, under a submission.
            Self::ConnectionEnded | Self::Cbor(_) | Self::Transport(_) | Self::Ipc(_) => {
                if submitted {
                    Known::NotSent
                } else {
                    Known::Unknown
                }
            }
            // The device's draft store also fails after a service took a publication, when it
            // writes the note of what was published. Only a submission, which no store step
            // follows, places the failure before the send.
            Self::Draft(_) => {
                if submitted {
                    Known::NotSent
                } else {
                    Known::Unknown
                }
            }
            Self::Withheld
            | Self::NoActionWindow
            | Self::TooManyOutstandingMutations { .. }
            | Self::TooManyUnresolvedActions { .. }
            | Self::Misdirected { .. }
            | Self::OtherHost
            | Self::StillAccounting
            | Self::WrongEffect { .. }
            | Self::UnsupportedVersion { .. }
            | Self::ServiceNotConfigured(_)
            | Self::ProxyLogin(_) => Known::NotSent,
        }
    }
}

/// The result of a client operation.
pub type Result<T> = std::result::Result<T, ClientError>;

#[cfg(test)]
mod tests {
    use super::*;

    /// A host's answer to a send is told apart by the retry category of its code, whatever the
    /// code: the three kinds are the categories, and nothing else is a definite word.
    #[test]
    fn every_code_is_told_by_its_category() {
        for code in ErrorCode::ALL {
            let word = HostWord::of(*code);
            match code.retry_category() {
                RetryCategory::Transient => assert_eq!(word, HostWord::Transient, "{code:?}"),
                RetryCategory::OutcomeUnknown => assert_eq!(word, HostWord::Unknown, "{code:?}"),
                _ => assert_eq!(word, HostWord::Definite, "{code:?}"),
            }
            assert_eq!(is_definite(*code), word == HostWord::Definite, "{code:?}");
        }
    }

    /// The codes a host answers a send with when it cannot take it now are not definite, among
    /// them the one it uses when the authority a request was decided under kept moving; its own
    /// refusals of a request are.
    #[test]
    fn the_codes_a_host_refuses_for_now_with_are_not_definite() {
        for code in [
            ErrorCode::ResourceUnavailable,
            ErrorCode::StorageUnavailable,
            ErrorCode::EditorBusy,
            ErrorCode::UpstreamUnavailable,
            ErrorCode::RateLimited,
            ErrorCode::EnvironmentUnavailable,
        ] {
            assert_eq!(HostWord::of(code), HostWord::Transient, "{code:?}");
        }
        assert_eq!(HostWord::of(ErrorCode::OutcomeUnknown), HostWord::Unknown);
        for code in [
            ErrorCode::PermissionDenied,
            ErrorCode::InvalidArgument,
            ErrorCode::DraftConflict,
            ErrorCode::IdConflict,
            ErrorCode::QuestionResolved,
        ] {
            assert!(is_definite(code), "{code:?}");
        }
    }

    /// What is known of a failed request comes from the variant and the evidence of the caller:
    /// the computer's own refusals are answers only where the caller holds an answer, and its word
    /// that it cannot say is never a refusal; a variant that can follow a write is unknown wherever
    /// the stage is lost; and a variant that is only ever raised before a whole frame left is not
    /// sent. Every variant has a row.
    #[test]
    fn what_is_known_of_a_failed_request_comes_from_the_variant_and_the_evidence() {
        use kr_protocol::scalars::Uuid;

        let action_id = kr_protocol::ids::ActionId::new(Uuid::from_bytes([0xa1; 16]));
        let said = || ProtocolError::new(ErrorCode::PermissionDenied, "the host said");
        let cannot_say = || ProtocolError::new(ErrorCode::OutcomeUnknown, "it cannot say");
        let service = |error: ProtocolError| ClientError::Refused {
            error,
            retry_after_seconds: None,
            action: UserAction::Wait,
            service_code: None,
            alternatives: Alternatives::none(),
        };
        // (error, evidence is a submission, evidence is not placed)
        let table = [
            (ClientError::Host(said()), Known::Refused, Known::Unknown),
            // A refusal for now is still the computer's refusal.
            (
                ClientError::Host(ProtocolError::new(ErrorCode::EditorBusy, "busy")),
                Known::Refused,
                Known::Unknown,
            ),
            // The computer's word that it cannot say is no refusal, as an answer or as a value.
            (
                ClientError::Host(cannot_say()),
                Known::Unknown,
                Known::Unknown,
            ),
            (ClientError::ResyncRequired, Known::Refused, Known::Unknown),
            (service(said()), Known::Refused, Known::Refused),
            (service(cannot_say()), Known::Unknown, Known::Unknown),
            (
                ClientError::Transport(kr_transport::TransportError::Bind("it".to_owned())),
                Known::NotSent,
                Known::Unknown,
            ),
            (
                ClientError::Ipc(kr_ipc::IpcError::Io {
                    operation: "reading",
                    path: std::path::PathBuf::new(),
                    source: std::io::Error::other("it"),
                }),
                Known::NotSent,
                Known::Unknown,
            ),
            (
                ClientError::ProxyLogin(ProxyLoginKind::Needed),
                Known::NotSent,
                Known::NotSent,
            ),
            (
                ClientError::WrongEffect {
                    method: Method::SessionClose,
                    expected: "a mutation",
                    actual: "a read",
                },
                Known::NotSent,
                Known::NotSent,
            ),
            (
                ClientError::UnsupportedVersion {
                    method: Method::SessionClose,
                    supported: MethodVersion::V1,
                    requested: MethodVersion(2),
                },
                Known::NotSent,
                Known::NotSent,
            ),
            // The store also fails after a service took a publication, so only a submission
            // places it before the send.
            (
                ClientError::Draft(Box::new(crate::drafts::DraftError::TooLarge {
                    len: 2,
                    limit: 1,
                })),
                Known::NotSent,
                Known::Unknown,
            ),
            (
                ClientError::OutcomeUnknown {
                    action_id,
                    error: ProtocolError::new(ErrorCode::OutcomeUnknown, "it cannot say"),
                },
                Known::Unknown,
                Known::Unknown,
            ),
            (
                ClientError::SubmissionUncertain { action_id },
                Known::Unknown,
                Known::Unknown,
            ),
            (ClientError::ConnectionEnded, Known::NotSent, Known::Unknown),
            (
                ClientError::Cbor(Shown::said("a value that cannot be encoded")),
                Known::NotSent,
                Known::Unknown,
            ),
            (ClientError::Withheld, Known::NotSent, Known::NotSent),
            (ClientError::NoActionWindow, Known::NotSent, Known::NotSent),
            (
                ClientError::TooManyOutstandingMutations { limit: 1 },
                Known::NotSent,
                Known::NotSent,
            ),
            (
                ClientError::TooManyUnresolvedActions { limit: 1 },
                Known::NotSent,
                Known::NotSent,
            ),
            (
                ClientError::Misdirected { repeating: false },
                Known::NotSent,
                Known::NotSent,
            ),
            (ClientError::OtherHost, Known::NotSent, Known::NotSent),
            (ClientError::StillAccounting, Known::NotSent, Known::NotSent),
            (
                ClientError::ServiceNotConfigured("a service"),
                Known::NotSent,
                Known::NotSent,
            ),
        ];
        for (error, submitted, unplaced) in &table {
            assert_eq!(error.known(Evidence::Submission), *submitted, "{error:?}");
            assert_eq!(error.known(Evidence::Unplaced), *unplaced, "{error:?}");
        }
        // A library refusal built from its own check is a `Host` value too: only the evidence of
        // the caller says whether the computer answered.
        let own = ClientError::refusal(ErrorCode::InvalidArgument, Shown::said("its own check"));
        assert_eq!(own.known(Evidence::Unplaced), Known::Unknown);
        // The word for a code is the one place that tells an answer from the computer's word that
        // it cannot say: every code but those of the unknown class is a refusal.
        for code in ErrorCode::ALL {
            let expected = if HostWord::of(*code) == HostWord::Unknown {
                Known::Unknown
            } else {
                Known::Refused
            };
            assert_eq!(Known::of_answer(*code), expected, "{code:?}");
        }
        assert_eq!(
            serde_json::to_value(Known::NotSent).expect("serialises"),
            "not_sent"
        );
    }
}
