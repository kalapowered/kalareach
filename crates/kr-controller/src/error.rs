//! What the control daemon can fail with, and the protocol code each failure is reported under.

use kr_ipc::start_refusal::StartRefusalLine;
use kr_protocol::error::{ErrorCode, ProtocolError};
use kr_protocol::ids::GrantId;

/// What is wrong with a grants row this build cannot read, in the order the reader finds it: the
/// first fault is the class.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DamageClass {
    /// A column holds a value of another type than the column's; the field is the column's name.
    ColumnOfAnotherType(&'static str),
    /// The grant record in the row does not decode.
    RecordDoesNotDecode,
    /// The row's key is not the identifier of the grant it holds.
    KeyNamesAnotherGrant,
    /// The recipient column is not the recipient the record names.
    RecipientColumnDisagrees,
    /// The parent column is not the parent the record names.
    ParentColumnDisagrees,
}

impl DamageClass {
    /// The fault in a few words, as the doctor and the repair name it.
    #[must_use]
    pub fn phrase(self) -> &'static str {
        match self {
            Self::ColumnOfAnotherType(_) => "a column holds a value of the wrong type",
            Self::RecordDoesNotDecode => "its record does not decode",
            Self::KeyNamesAnotherGrant => "its key does not name the grant it holds",
            Self::RecipientColumnDisagrees => "its recipient column does not match its record",
            Self::ParentColumnDisagrees => "its parent column does not match its record",
        }
    }

    /// The code a row of this class is reported under: a column of another type is a storage
    /// fault, every other class an invalid stored value.
    #[must_use]
    pub fn code(self) -> ErrorCode {
        match self {
            Self::ColumnOfAnotherType(_) => ErrorCode::StorageUnavailable,
            _ => ErrorCode::InvalidArgument,
        }
    }
}

/// The sentence a grants row that cannot be read is refused with.
fn grants_row_sentence(key: Option<GrantId>, class: DamageClass, detail: Option<&str>) -> String {
    let whose = key.map_or_else(|| "with a malformed key".to_owned(), |key| key.to_string());
    let why = match class {
        DamageClass::RecordDoesNotDecode => {
            detail.unwrap_or("its record does not decode").to_owned()
        }
        DamageClass::ColumnOfAnotherType(column) => {
            format!("its {column} column holds a value of the wrong type")
        }
        other => other.phrase().to_owned(),
    };
    format!("the grants row of grant {whose} cannot be read: {why}")
}

/// A control-daemon failure.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ControllerError {
    /// The registry could not be read or written.
    #[error("the environment registry is unavailable: {detail}")]
    RegistryUnavailable {
        /// What went wrong.
        detail: String,
    },
    /// Another controller already holds this environment.
    #[error("another control daemon already owns environment {environment}")]
    AlreadyRunning {
        /// The environment.
        environment: String,
    },
    /// The environment has reached its admission limit.
    #[error("environment {environment} already has {live} of {limit} sessions")]
    SessionLimit {
        /// The environment.
        environment: String,
        /// How many sessions are live or creating.
        live: u64,
        /// The configured limit.
        limit: u64,
    },
    /// The host cannot hold another session: a resource a create needs is short.
    ///
    /// Reported before a reservation is recorded and before anything is spawned.
    #[error("this host cannot start another session, short of {resource}: {detail}")]
    ResourceShort {
        /// Which resource: `storage`, `terminals` or `processes`.
        resource: &'static str,
        /// What was found and what a create needs.
        detail: String,
    },
    /// A paired device holds as many connections to this host as the host allows, and the host has
    /// heard from every one of them within the time a connection in use is heard from, so it
    /// ends none of them for a new one.
    ///
    /// The refusal is for now: the host takes a new connection once one of the others has been
    /// silent for long enough, and a device that is refused asks again by itself.
    #[error(
        "this device already holds as many connections to this host as the host allows, and all \
         of them are in use; the host takes a new one when one has gone quiet, and this device \
         asks again by itself"
    )]
    ConnectionsInUse,
    /// A configuration edit was refused.
    ///
    /// An edit is validated before a revision is applied, so this is what a caller is told
    /// instead of a document that was written and then found to be wrong.
    #[error("this configuration edit was refused: {0}")]
    Configuration(String),
    /// A step of a refresh that asks the platform failed. A person is told the step by its role and
    /// the class of its failure, and none of what the program printed.
    #[error("{}", crate::bridge::diagnosis::platform(*access, *step, failure).as_str())]
    Platform {
        /// The access class of the environment.
        access: kr_protocol::identity::EnvironmentAccess,
        /// The step.
        step: crate::bridge::platform::Step,
        /// How it failed.
        failure: crate::bridge::platform::StepFailure,
    },
    /// A worker could not be started.
    #[error("could not start a worker: {detail}")]
    Supervision {
        /// What went wrong.
        detail: String,
    },
    /// This daemon refuses to start, and says why: the start was made where it cannot go on, as
    /// when it is not in the login session an earlier daemon's work still runs in, or the registry
    /// holds what this build cannot read. Another daemon's hold of the environment is no such
    /// refusal.
    #[error("{detail}")]
    RefusedToStart {
        /// What was found and what to do about it.
        detail: String,
    },
    /// A worker did not present a valid startup claim.
    #[error("the worker's startup claim was refused: {detail}")]
    RendezvousRefused {
        /// What went wrong.
        detail: String,
    },
    /// The named session is not in this environment.
    #[error("no session {session}")]
    UnknownSession {
        /// The identifier that was named.
        session: String,
    },
    /// The session has closed.
    #[error("session {session} has closed")]
    SessionClosed {
        /// The identifier that was named.
        session: String,
    },
    /// The managed shell integration this request asked for is not available.
    #[error("{0}")]
    ShellIntegrationUnsupported(String),
    /// The freshness window this request is bound to admits nothing here: it is unknown, belongs to
    /// another connection or boot, or has expired on the connection that issued it. A first
    /// admission is refused for it, and an exact repeat of an action this host holds a claim or a
    /// record for is answered from that instead.
    #[error("{detail}")]
    WindowExpired {
        /// What went wrong.
        detail: String,
    },
    /// A create token was reused with a different request.
    #[error("create token {token} was already used with a different request")]
    IdConflict {
        /// The token that was reused.
        token: String,
    },
    /// The caller's authority does not reach this operation.
    #[error("{detail}")]
    PermissionDenied {
        /// What went wrong.
        detail: String,
    },
    /// The method is not reachable from this caller.
    #[error("{method} is not reachable from a local caller")]
    NotListed {
        /// The method that was named.
        method: String,
    },
    /// The request is not valid.
    #[error("{0}")]
    InvalidArgument(String),
    /// A grants row this build cannot read.
    #[error("{}", grants_row_sentence(*.key, *.class, .detail.as_deref()))]
    GrantRowDamaged {
        /// The row's key, when it is an identifier.
        key: Option<GrantId>,
        /// What is wrong with the row.
        class: DamageClass,
        /// The decoder's own words, for a record that does not decode.
        detail: Option<String>,
    },
    /// A file this daemon had to read or write could not be reached.
    #[error("could not {operation}: {detail}")]
    Storage {
        /// What was being attempted.
        operation: &'static str,
        /// What went wrong.
        detail: String,
    },
    /// What became of the action is not known.
    ///
    /// Section 9 makes this its own answer rather than a failure: the intent may have been
    /// dispatched, so nothing may report it as refused and nothing may retry it automatically.
    #[error("{detail}")]
    Uncertain {
        /// What is not known.
        detail: String,
    },
    /// This host's clock cannot currently say whether something has expired.
    ///
    /// The wall clock is behind a moment this host has already recorded, by more than a
    /// correction accounts for. Section 9 does not let a host decide an expiry in the caller's
    /// favour on a clock it cannot trust.
    #[error("{detail}")]
    ClockUntrusted {
        /// What is wrong with the clock.
        detail: String,
    },
    /// This host could not take a reading of its clocks that it may decide from.
    ///
    /// The two readings of the continuous clock that bracket a reading of the others were too far
    /// apart in each of three tries, so a pause could lie between the pair. It finds nothing wrong
    /// with the clock: it sets no distrust and spends no confirmation. What held-up tries read of
    /// the wall clock is kept as evidence, so it can raise the durable mark and write an owed
    /// anchor, and a later try takes a new reading.
    #[error("{detail}")]
    ClockNotRead {
        /// What happened, and what was and was not changed.
        detail: String,
    },
    /// A subject this daemon forwarded to refused the request.
    ///
    /// The code is the subject's. A worker that refuses a reused action identifier with
    /// `ID_CONFLICT`, or expired authority with `PERMISSION_DENIED`, is telling the caller
    /// something section 9 gives a defined meaning; reporting all of it as an invalid argument
    /// would throw that away. The words are the subject's own, except for a spoken prompt: its
    /// refusal keeps the subject's code and carries a sentence of this host's, because the
    /// subject's words may quote the prompt, which this host never retains.
    #[error("{detail}")]
    Refused {
        /// The subject's own code.
        code: ErrorCode,
        /// The subject's own words, or this host's sentence for a spoken prompt.
        detail: String,
    },
    /// Local IPC failed.
    #[error("{0}")]
    Ipc(#[from] kr_ipc::IpcError),
    /// The directory a session works in could not be made.
    ///
    /// It is reported under the code of what failed, and says which directory it was before it
    /// says why, so that a message cut at the first path still tells a person what failed.
    #[error("the host could not make the session's directory: {0}")]
    SessionDirectory(#[source] kr_ipc::IpcError),
    /// A proof failed.
    #[error("{0}")]
    Verification(#[from] kr_ipc::verify::VerificationError),
    /// The host is not configured for this operation.
    #[error("{0}")]
    NotConfigured(String),
    /// A refusal of an action that had already changed something, with what was changed said
    /// after it.
    #[error("{refusal}. {said}")]
    AfterAnEffect {
        /// The refusal, whose code this failure is reported under.
        refusal: Box<ControllerError>,
        /// What was done before the refusal.
        said: &'static str,
    },
}

impl ControllerError {
    /// Builds a registry failure.
    pub fn registry(error: impl std::fmt::Display) -> Self {
        Self::RegistryUnavailable {
            detail: error.to_string(),
        }
    }

    /// Builds a supervision failure.
    pub fn supervision(detail: impl std::fmt::Display) -> Self {
        Self::Supervision {
            detail: detail.to_string(),
        }
    }

    /// Builds the refusal to start that says `detail`.
    pub fn refused_to_start(detail: impl std::fmt::Display) -> Self {
        Self::RefusedToStart {
            detail: detail.to_string(),
        }
    }

    /// The line the daemon writes to its log, as process `daemon`, when this failure is a refusal to
    /// start: the refusal in the daemon's own words, which the command that started it reads back.
    /// `None` for every other failure, among them another daemon's hold of the environment, which
    /// the command waits out.
    #[must_use]
    pub fn start_refusal_line(&self, daemon: u32) -> Option<String> {
        match self {
            Self::RefusedToStart { detail } => {
                Some(StartRefusalLine::new(daemon, detail).written())
            }
            _ => None,
        }
    }

    /// Builds a refusal from what a subject answered.
    #[must_use]
    pub fn refused(error: &ProtocolError) -> Self {
        Self::Refused {
            code: error.code,
            detail: error.message.clone(),
        }
    }

    /// What a caller is told when this host will not show it what became of an action that was, or
    /// may have been, carried out.
    ///
    /// The refusal to show it is about what the caller may be shown, not about the action: a
    /// definite refusal is taken for the host's word that nothing was done, so the caller is told
    /// that what became of the action is not known.
    #[must_use]
    pub fn outcome_not_shown() -> Self {
        Self::Uncertain {
            detail: "this action may have been carried out, and this host does not report what \
                     became of it in this answer"
                .to_owned(),
        }
    }

    /// This refusal, for an action that had already changed something when it was refused: `said`
    /// follows the refusal's own words, so the person is told what was done beside what stopped the
    /// rest, and the door that tells the answer knows that the refusal does not say nothing was
    /// done ([`crate::given::Given::after_an_effect`]).
    #[must_use]
    pub fn after_an_effect(self, said: &'static str) -> Self {
        Self::AfterAnEffect {
            refusal: Box::new(self),
            said,
        }
    }

    /// What a repeat of an action is told while the attempt that claimed it is still running.
    ///
    /// That attempt carries the action out, or has, so a transient word, which says nothing took
    /// effect, would be false: what became of the action is not known yet, and the caller asks
    /// again under the same identifier for the answer.
    #[must_use]
    pub fn attempt_still_running() -> Self {
        Self::Uncertain {
            detail: "another attempt under this action identifier has not finished, so what \
                     became of the action is not known yet"
                .to_owned(),
        }
    }

    /// What a repeat of an action is told when this host holds the claim of its first attempt and no
    /// record of what the attempt came to.
    ///
    /// A claim with no outcome is an attempt that is still carrying the action out, or one that
    /// ended without recording what it did, and the host cannot tell which. The action is not
    /// performed again either way. The repeat is not promised an answer now: asking again under the
    /// same action gives the record once the claim is settled, which a running attempt does when it
    /// ends, and the daemon does for a claim left unrecorded when it next starts.
    #[must_use]
    pub fn claim_without_outcome() -> Self {
        Self::Uncertain {
            detail: "this host holds the claim of an earlier attempt at this action and no record \
                     of what it came to: that attempt is still running, or it ended without \
                     recording what it did, and the host cannot tell which; the action is not \
                     performed again, and asking again under the same action gives the record \
                     once the claim is settled, which a running attempt does when it ends and \
                     this host does for an unrecorded one when it next starts"
                .to_owned(),
        }
    }

    /// What a repeat of an action is told when the record of its first attempt cannot be read.
    ///
    /// `records` names what this host keeps the record in. A record that cannot be read is not one
    /// that is absent: an earlier attempt may have carried the action out, so the repeat is neither
    /// performed nor refused for something it did not do, and the caller asks again under the same
    /// identifier for the answer once the record can be read.
    #[must_use]
    pub fn record_unreadable(records: &str) -> Self {
        Self::Uncertain {
            detail: format!(
                "this host's record of its {records} cannot be read now, so whether an earlier \
                 attempt at this action was carried out is not known; asking again under the \
                 same action says what it did once the record can be read"
            ),
        }
    }

    /// What a repeat of an action is told of the failure of the read of its first attempt's record.
    ///
    /// A store that cannot be read is [`Self::record_unreadable`]: a transient word would say that
    /// nothing took effect, and an earlier attempt may have carried the action out. Any other
    /// failure is this host's word about the action, such as a reused identifier, and is told as it
    /// is.
    #[must_use]
    pub fn found_unreadable(self, records: &str) -> Self {
        if self.code() == ErrorCode::StorageUnavailable {
            Self::record_unreadable(records)
        } else {
            self
        }
    }

    /// What an action is told when the service refused it, this host could not record the refusal,
    /// no record of the action can be read, and another copy of the action may have been performed.
    ///
    /// A refusal that cannot be written down is not told as a definite one: it can be a word about
    /// what another copy of the action did, and a client takes a definite refusal for the host's
    /// word that nothing was done. A transient word would say the same.
    #[must_use]
    pub fn refusal_not_recorded() -> ProtocolError {
        ProtocolError::new(
            ErrorCode::OutcomeUnknown,
            "this request was refused and this host could not record the refusal; whether another \
             attempt at this action was carried out is not known",
        )
    }

    /// What a repeat is told of the failure of the read of its first attempt's record, on a path
    /// that answers in wire errors.
    ///
    /// As [`Self::found_unreadable`], for a service whose own errors have already become the wire's.
    /// A reused identifier and every other word the service decided keep their codes.
    #[must_use]
    pub fn found_unreadable_on_the_wire(error: ProtocolError, records: &str) -> ProtocolError {
        if error.code == ErrorCode::StorageUnavailable {
            Self::record_unreadable(records).to_protocol_error()
        } else {
            error
        }
    }

    /// Builds a rendezvous refusal.
    pub fn rendezvous(detail: impl std::fmt::Display) -> Self {
        Self::RendezvousRefused {
            detail: detail.to_string(),
        }
    }

    /// Returns the stable protocol code this failure is reported under.
    #[must_use]
    pub fn code(&self) -> ErrorCode {
        match self {
            Self::AfterAnEffect { refusal, .. } => refusal.code(),
            Self::RegistryUnavailable { .. } | Self::Storage { .. } => {
                ErrorCode::StorageUnavailable
            }
            Self::AlreadyRunning { .. } => ErrorCode::ResourceUnavailable,
            Self::SessionLimit { .. } => ErrorCode::SessionLimit,
            Self::Supervision { .. }
            | Self::Platform { .. }
            | Self::RefusedToStart { .. }
            | Self::ResourceShort { .. }
            | Self::ClockNotRead { .. }
            | Self::ConnectionsInUse => ErrorCode::ResourceUnavailable,
            Self::RendezvousRefused { .. } | Self::Verification(_) | Self::WindowExpired { .. } => {
                ErrorCode::PermissionDenied
            }
            Self::UnknownSession { .. } => ErrorCode::UnknownSession,
            Self::SessionClosed { .. } => ErrorCode::SessionClosed,
            Self::IdConflict { .. } => ErrorCode::IdConflict,
            Self::NotListed { .. } | Self::PermissionDenied { .. } => ErrorCode::PermissionDenied,
            Self::InvalidArgument(_) | Self::Configuration(_) => ErrorCode::InvalidArgument,
            Self::GrantRowDamaged { class, .. } => class.code(),
            Self::Uncertain { .. } => ErrorCode::OutcomeUnknown,
            Self::ClockUntrusted { .. } => ErrorCode::ClockUntrusted,
            Self::Refused { code, .. } => *code,
            Self::ShellIntegrationUnsupported(_) => ErrorCode::ShellIntegrationUnsupported,
            Self::Ipc(error) | Self::SessionDirectory(error) => error.code(),
            Self::NotConfigured(_) => ErrorCode::HostNotConfigured,
        }
    }

    /// Whether this refusal is a grants row this build cannot read, also behind an effect.
    #[must_use]
    pub fn is_a_damaged_grants_row(&self) -> bool {
        self.damage_class().is_some()
    }

    /// The class of the grants row this refusal names, also behind an effect.
    #[must_use]
    pub fn damage_class(&self) -> Option<DamageClass> {
        match self {
            Self::GrantRowDamaged { class, .. } => Some(*class),
            Self::AfterAnEffect { refusal, .. } => refusal.damage_class(),
            _ => None,
        }
    }

    /// Renders the failure as a protocol error a client can be given.
    #[must_use]
    pub fn to_protocol_error(&self) -> ProtocolError {
        ProtocolError::new(self.code(), self.to_string())
    }
}

/// The result of a control-daemon operation.
pub type Result<T> = std::result::Result<T, ControllerError>;

#[cfg(test)]
mod tests {
    use super::*;

    /// A daemon that refuses to start in another login session writes its reason as the refusal
    /// line, naming itself; a daemon that lost the environment to another one, or failed for any
    /// other reason, writes none, so its starter keeps waiting for the daemon that holds it.
    #[test]
    fn only_a_refusal_to_start_is_written_as_the_refusal_line() {
        let reason =
            "this daemon did not start: this environment's work is still running elsewhere";
        let written = ControllerError::refused_to_start(reason)
            .start_refusal_line(4242)
            .expect("a refusal to start has a line");
        let line = StartRefusalLine::parse(&written).expect("a line of the grammar");
        assert_eq!((line.daemon(), line.reason()), (4242, reason));

        let held = ControllerError::AlreadyRunning {
            environment: "someone".to_owned(),
        };
        assert_eq!(held.start_refusal_line(4242), None);
        assert_eq!(
            ControllerError::supervision("no worker").start_refusal_line(1),
            None
        );
    }
}
