//! What the worker asks of the reader thread, and what the reader answers.
//!
//! Three questions, all answered on the reader's own thread because that is the only place the
//! answers are true:
//!
//! * `root.editor.fence` asks whether prior input is resolved. Its answer is evidence: which queues
//!   are clear and the atomically read state behind that claim.
//! * A launch asks the reader to install a command. The reader checks its actual buffer state and
//!   revision and then accepts or rejects atomically, so a command cannot be installed into a
//!   buffer that changed between the check and the install. Nothing is ever written into the
//!   pseudo-terminal: there is no wake marker and no launch string, because the process reading the
//!   terminal may not be the shell.
//! * A cancellation ends an operation that is waiting for another key, and keeps the edit buffer.
//!   Without it, a takeover during a partial escape sequence, a quoted insertion, a vi motion, an
//!   incomplete chord or a macro would wait for a key that is never coming.

use core::fmt;

use kr_protocol::error::ErrorCode;
use kr_protocol::ids::InputLeaseEpoch;
use kr_protocol::ids::SessionId;
use kr_protocol::root::{
    CwdRevision, EditorBufferRevision, FenceId, LaunchCommand, PromptGeneration, ReaderRevision,
    RootEditorFenceParams, RootEditorFenceResult,
};
use kr_protocol::scalars::{DurationMs, U64, Uuid};
use serde::{Deserialize, Serialize};

/// One launch transaction.
///
/// A fence cannot identify a transaction: the same fence stays valid after a transaction has timed
/// out, so a second launch would reserve the same fence and a late answer to the first would look
/// like an answer to the second. Each transaction gets its own identity, and an answer naming a
/// transaction the worker has finished with installs nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct LaunchTransactionId(pub Uuid);

impl LaunchTransactionId {
    /// Wraps a raw identifier.
    #[must_use]
    pub const fn new(value: Uuid) -> Self {
        Self(value)
    }

    /// Returns the raw identifier.
    #[must_use]
    #[cfg(any(test, feature = "testing"))]
    pub const fn get(self) -> Uuid {
        self.0
    }
}

impl fmt::Display for LaunchTransactionId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, formatter)
    }
}

/// A launch the worker put in the reader's mailbox.
///
/// It names the transaction and the fence it was reserved against, so a reader that has moved on
/// rejects it rather than installing a command the caller asked for under different circumstances.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LaunchMailboxRequest {
    /// The session.
    pub session_id: SessionId,
    /// This transaction.
    pub transaction: LaunchTransactionId,
    /// The fence reserved for it.
    pub fence_id: FenceId,
    /// What to install.
    pub command: LaunchCommand,
    /// The prompt generation the caller expects.
    pub expected_prompt_generation: PromptGeneration,
    /// The buffer revision the caller expects an empty buffer to be at.
    pub expected_buffer_revision: EditorBufferRevision,
    /// The working-directory revision the worker recorded at the reader boundary.
    ///
    /// Section 23 lists the working directory among this method's preconditions. The caller names
    /// the prompt and the buffer; the worker adds what it recorded, so a launch decided against one
    /// directory is not installed in another.
    pub expected_cwd_revision: CwdRevision,
    /// How long the reader has to decide, measured from when it receives this request.
    ///
    /// The worker sends the reader's own budget, 200 ms, which is shorter than the worker's 250 ms
    /// hold: past it, the reader installs nothing and answers `timeout`. The worker sends it whole,
    /// whatever time the request waits in its own queue, and the reader counts it from the moment
    /// it reads the request, so a request that waited long can leave a budget that ends after the
    /// hold. What the caller is told is the reader's answer, not the worker's timer: an acceptance
    /// the worker has already revoked is recorded as a late installation.
    pub deadline_ms: DurationMs,
}

/// The reader installed and submitted the command.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LaunchAccepted {
    /// The transaction being answered.
    pub transaction: LaunchTransactionId,
    /// What the reader installed, exactly as the request carried it.
    ///
    /// An argument vector is quoted by the integration for its own shell and installed as those
    /// literal arguments: nothing is assembled by interpolation, and the caller can see from the
    /// answer that what it asked for is what went in.
    pub installed: LaunchCommand,
    /// The fence it was installed under.
    pub fence_id: FenceId,
    /// The prompt generation at acceptance.
    pub prompt_generation: PromptGeneration,
    /// The buffer revision after the command was installed.
    pub buffer_revision: EditorBufferRevision,
    /// The reader revision that accepted it.
    pub reader_revision: ReaderRevision,
}

/// Why the reader did not install the command.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LaunchRejectionReason {
    /// The reader left before the mailbox was checked.
    EditorLeft,
    /// Input was already queued ahead of the launch.
    QueuedPriorInput,
    /// The input lease changed.
    LeaseChanged,
    /// The fence the transaction reserved is no longer valid.
    FenceInvalid,
    /// This is not the primary reader.
    NotPrimaryReader,
    /// The worker's hold expired before an answer arrived.
    Timeout,
    /// The buffer is not empty.
    BufferNotEmpty,
    /// The buffer revision is not the expected one.
    BufferRevisionMismatch,
    /// The prompt generation is not the expected one.
    PromptGenerationMismatch,
    /// The working directory has changed since the caller decided what to run.
    CwdRevisionMismatch,
    /// The worker revoked the transaction before the reader installed anything.
    ///
    /// The reader's confirmation, rather than the worker's own timer, is what makes "install no
    /// command" a fact: the frames on this endpoint are ordered, so a revocation the worker sent
    /// before the reader's atomic step and that has reached the reader is one it sees in that step.
    /// One still in transit is not seen, and the acceptance that results is recorded as a late
    /// installation.
    Revoked,
    /// The bridge ended before it confirmed what it had done with the transaction.
    ///
    /// The command may or may not be in the editor, and nothing left can say which. This is the one
    /// launch outcome a caller must never retry under the same action identifier.
    ConfirmationLost,
    /// The session is closing and installs nothing.
    SessionClosing,
    /// A function of the shell has the name of the line's first word, so it would run in the
    /// program's place.
    ///
    /// The shell's own state refuses the launch, and the same launch is refused again until the
    /// function is gone.
    FunctionShadowsLaunchWord,
    /// An alias of the shell holds the first word as the line writes it, so the line would be
    /// replaced.
    ///
    /// The shell's own state refuses the launch, and the same launch is refused again until the
    /// alias is gone.
    AliasShadowsLaunchWord,
    /// A global alias of the shell holds a word of the line as the line writes it, so the line
    /// would be replaced.
    ///
    /// The shell's own state refuses the launch, and the same launch is refused again until the
    /// alias is gone.
    GlobalAliasShadowsLaunchWord,
    /// An abbreviation of the shell holds a word of the line as the line writes it, so the editor
    /// could replace that word when it takes the line.
    ///
    /// The shell's own state refuses the launch, and the same launch is refused again until the
    /// abbreviation is gone.
    AbbreviationShadowsLaunchWord,
    /// The builtin that the line's first word names is disabled in the shell, so the shell would
    /// start a program of that name from its search path, or is replaced, so the shell would run
    /// the replacement.
    ///
    /// The shell's own state refuses the launch, and the same launch is refused again until the
    /// builtin is back.
    CommandBuiltinChanged,
    /// A hash entry that the person made by hand names the program of the line, so the shell would
    /// start the file the entry names and not the one its search finds.
    ///
    /// The shell's own state refuses the launch, and the same launch is refused again until the
    /// entry is gone.
    HashedProgramShadowsLaunchWord,
}

impl LaunchRejectionReason {
    /// Every reason, in declaration order.
    #[cfg(any(test, feature = "testing"))]
    pub const ALL: &'static [Self] = &[
        Self::EditorLeft,
        Self::QueuedPriorInput,
        Self::LeaseChanged,
        Self::FenceInvalid,
        Self::NotPrimaryReader,
        Self::Timeout,
        Self::BufferNotEmpty,
        Self::BufferRevisionMismatch,
        Self::PromptGenerationMismatch,
        Self::CwdRevisionMismatch,
        Self::Revoked,
        Self::ConfirmationLost,
        Self::SessionClosing,
        Self::FunctionShadowsLaunchWord,
        Self::AliasShadowsLaunchWord,
        Self::GlobalAliasShadowsLaunchWord,
        Self::AbbreviationShadowsLaunchWord,
        Self::CommandBuiltinChanged,
        Self::HashedProgramShadowsLaunchWord,
    ];

    /// Returns the stable wire string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::EditorLeft => "editor_left",
            Self::QueuedPriorInput => "queued_prior_input",
            Self::LeaseChanged => "lease_changed",
            Self::FenceInvalid => "fence_invalid",
            Self::NotPrimaryReader => "not_primary_reader",
            Self::Timeout => "timeout",
            Self::BufferNotEmpty => "buffer_not_empty",
            Self::BufferRevisionMismatch => "buffer_revision_mismatch",
            Self::PromptGenerationMismatch => "prompt_generation_mismatch",
            Self::CwdRevisionMismatch => "cwd_revision_mismatch",
            Self::Revoked => "revoked",
            Self::ConfirmationLost => "confirmation_lost",
            Self::SessionClosing => "session_closing",
            Self::FunctionShadowsLaunchWord => "function_shadows_launch_word",
            Self::AliasShadowsLaunchWord => "alias_shadows_launch_word",
            Self::GlobalAliasShadowsLaunchWord => "global_alias_shadows_launch_word",
            Self::AbbreviationShadowsLaunchWord => "abbreviation_shadows_launch_word",
            Self::CommandBuiltinChanged => "command_builtin_changed",
            Self::HashedProgramShadowsLaunchWord => "hashed_program_shadows_launch_word",
        }
    }

    /// Returns the error the `shell.launch` caller receives.
    ///
    /// An editor the transaction could not hold is `EDITOR_BUSY`, which is transient and invites the
    /// caller to try again. An editor whose own state had moved is `DRAFT_CONFLICT`: something was
    /// typed or changed locally, and repeating the same request would install a command against a
    /// buffer the person is using.
    #[must_use]
    pub const fn code(self) -> ErrorCode {
        match self {
            Self::EditorLeft
            | Self::QueuedPriorInput
            | Self::LeaseChanged
            | Self::FenceInvalid
            | Self::NotPrimaryReader
            | Self::Timeout
            | Self::Revoked => ErrorCode::EditorBusy,
            // Dispatch may have happened: the command could be in the editor and nothing left can
            // say. Never retried under the same action identifier.
            Self::ConfirmationLost => ErrorCode::OutcomeUnknown,
            Self::BufferNotEmpty
            | Self::BufferRevisionMismatch
            | Self::PromptGenerationMismatch
            | Self::CwdRevisionMismatch => ErrorCode::DraftConflict,
            Self::SessionClosing => ErrorCode::SessionClosed,
            // The shell's own configuration refuses the launch and the same launch is refused
            // again, so the caller is told what it is told for a shell that cannot do the
            // operation: stop, and the configuration is what changes.
            Self::FunctionShadowsLaunchWord
            | Self::AliasShadowsLaunchWord
            | Self::GlobalAliasShadowsLaunchWord
            | Self::AbbreviationShadowsLaunchWord
            | Self::CommandBuiltinChanged
            | Self::HashedProgramShadowsLaunchWord => ErrorCode::ShellIntegrationUnsupported,
        }
    }
}

/// The reader refused the launch, and installed nothing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LaunchRejection {
    /// The transaction being refused.
    pub transaction: LaunchTransactionId,
    /// The fence it was reserved against.
    pub fence_id: FenceId,
    /// Why.
    pub reason: LaunchRejectionReason,
    /// The prompt generation the reader is actually at.
    pub prompt_generation: PromptGeneration,
    /// The buffer revision it actually has.
    pub buffer_revision: EditorBufferRevision,
}

/// The reader thread's answer to a launch.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LaunchDecision {
    /// Installed and submitted.
    Accepted(LaunchAccepted),
    /// Refused, with nothing installed.
    Rejected(LaunchRejection),
}

impl LaunchDecision {
    /// Returns the rejection's reason, or `None` when the launch was installed.
    #[must_use]
    #[cfg(any(test, feature = "testing"))]
    pub const fn rejection(&self) -> Option<LaunchRejectionReason> {
        match self {
            Self::Accepted(_) => None,
            Self::Rejected(rejection) => Some(rejection.reason),
        }
    }
}

/// End the reader's pending key wait without losing the edit buffer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CancelKeyWait {
    /// The session.
    pub session_id: SessionId,
    /// This cancellation's position in the session's own sequence of them.
    ///
    /// Neither the reader's identity nor the epoch tells every cancellation from the next: a
    /// takeover and a departure can both cancel at one prompt in one reader, and a departure can
    /// happen at the epoch a takeover just produced. The sequence is what a report is matched on.
    pub sequence: U64,
    /// The input-lease epoch this cancellation belongs to.
    ///
    /// Two takeovers can happen at one prompt in one reader, so the reader's identity cannot tell
    /// one cancellation from the next. The epoch can: it is what the takeover produced, and it is
    /// what the report's own discards belong to.
    pub epoch: InputLeaseEpoch,
    /// The prompt generation the worker is cancelling at.
    pub prompt_generation: PromptGeneration,
    /// The reader revision it is cancelling.
    pub reader_revision: ReaderRevision,
}

/// Which incomplete operations a cancellation ended.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CancelledOperations {
    /// A partial escape sequence in the decoder.
    pub partial_escape: bool,
    /// A quoted insertion waiting for its character.
    pub quoted_insertion: bool,
    /// A vi motion waiting for its target.
    pub vi_motion: bool,
    /// An incomplete multikey sequence or chord.
    pub multikey_sequence: bool,
    /// A macro that was still feeding the reader.
    pub macro_input: bool,
}

impl CancelledOperations {
    /// Nothing was in progress.
    pub const NONE: Self = Self {
        partial_escape: false,
        quoted_insertion: false,
        vi_motion: false,
        multikey_sequence: false,
        macro_input: false,
    };

    /// Returns true when at least one operation was ended.
    #[must_use]
    #[cfg(any(test, feature = "testing"))]
    pub const fn any(self) -> bool {
        self.partial_escape
            || self.quoted_insertion
            || self.vi_motion
            || self.multikey_sequence
            || self.macro_input
    }
}

/// What a cancellation did.
///
/// `buffer_preserved` is the qualifying claim. A bridge that can end a key wait only by discarding
/// what the person has typed has no non-destructive cancellation path, and a report that says so is
/// treated as a refusal rather than as a completed transition.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CancellationReport {
    /// The cancellation being answered.
    pub sequence: U64,
    /// The epoch it was asked for.
    pub epoch: InputLeaseEpoch,
    /// The prompt the cancellation was asked for.
    pub prompt_generation: PromptGeneration,
    /// The reader revision it was asked for.
    ///
    /// A report that names another prompt generation or reader revision than the cancellation
    /// was asked of says nothing about the reader it was asked of, so it is ignored rather than
    /// acted on, and the cancellation stays outstanding.
    pub reader_revision: ReaderRevision,
    /// What was ended.
    pub cancelled: CancelledOperations,
    /// Whether the edit buffer survived.
    pub buffer_preserved: bool,
    /// Bytes of unread reader input that were discarded with the cancelled operations.
    pub discarded_bytes: U64,
}

/// What the worker asks the reader thread.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkerRequest {
    /// Resolve prior input so a fence can be published.
    Fence(RootEditorFenceParams),
    /// Install and submit a command.
    Launch(LaunchMailboxRequest),
    /// End a pending key wait and keep the buffer.
    Cancel(CancelKeyWait),
}

/// What the reader thread answers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BridgeAnswer {
    /// The answer to a fence exchange.
    Fence(RootEditorFenceResult),
    /// The answer to a launch.
    Launch(LaunchDecision),
    /// The answer to a cancellation.
    Cancel(CancellationReport),
}

impl LaunchDecision {
    /// Returns the transaction this answer belongs to.
    #[must_use]
    pub const fn transaction(&self) -> LaunchTransactionId {
        match self {
            Self::Accepted(accepted) => accepted.transaction,
            Self::Rejected(rejected) => rejected.transaction,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_held_editor_is_transient_and_a_changed_buffer_is_a_conflict() {
        for reason in [
            LaunchRejectionReason::EditorLeft,
            LaunchRejectionReason::QueuedPriorInput,
            LaunchRejectionReason::LeaseChanged,
            LaunchRejectionReason::FenceInvalid,
            LaunchRejectionReason::NotPrimaryReader,
            LaunchRejectionReason::Timeout,
            LaunchRejectionReason::Revoked,
        ] {
            assert_eq!(reason.code(), ErrorCode::EditorBusy, "{}", reason.as_str());
        }
        for reason in [
            LaunchRejectionReason::BufferNotEmpty,
            LaunchRejectionReason::BufferRevisionMismatch,
            LaunchRejectionReason::PromptGenerationMismatch,
        ] {
            assert_eq!(
                reason.code(),
                ErrorCode::DraftConflict,
                "{}",
                reason.as_str()
            );
        }
    }

    #[test]
    fn a_closing_session_installs_nothing() {
        assert_eq!(
            LaunchRejectionReason::SessionClosing.code(),
            ErrorCode::SessionClosed
        );
    }

    #[test]
    fn a_lost_confirmation_is_the_one_outcome_nobody_can_retry() {
        assert_eq!(
            LaunchRejectionReason::ConfirmationLost.code(),
            ErrorCode::OutcomeUnknown
        );
    }

    #[test]
    fn a_launch_the_shells_own_tables_would_change_is_refused_as_unsupported_not_as_a_draft() {
        for reason in [
            LaunchRejectionReason::FunctionShadowsLaunchWord,
            LaunchRejectionReason::AliasShadowsLaunchWord,
            LaunchRejectionReason::GlobalAliasShadowsLaunchWord,
            LaunchRejectionReason::AbbreviationShadowsLaunchWord,
            LaunchRejectionReason::CommandBuiltinChanged,
            LaunchRejectionReason::HashedProgramShadowsLaunchWord,
        ] {
            assert_eq!(
                reason.code(),
                ErrorCode::ShellIntegrationUnsupported,
                "{}",
                reason.as_str()
            );
        }
    }

    /// The refusal reasons of the release before the table checks, read as that release's own
    /// reader reads them: a closed list, which fails on a name it does not hold.
    #[derive(Debug, Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum ReasonOfTheReleaseBefore {
        EditorLeft,
        QueuedPriorInput,
        LeaseChanged,
        FenceInvalid,
        NotPrimaryReader,
        Timeout,
        BufferNotEmpty,
        BufferRevisionMismatch,
        PromptGenerationMismatch,
        CwdRevisionMismatch,
        Revoked,
        ConfirmationLost,
        SessionClosing,
    }

    #[test]
    fn a_worker_of_the_first_protocol_cannot_read_a_table_reason_and_is_not_offered_one() {
        use crate::contract::transport::{BRIDGE_PROTOCOL, BRIDGE_PROTOCOL_FIRST};

        // The release before took a hello that offered exactly this protocol and no other.
        const PROTOCOL_OF_THE_RELEASE_BEFORE: &str = "kr-shell-bridge/1";

        let mut unreadable = Vec::new();
        for reason in LaunchRejectionReason::ALL {
            let read = serde_json::from_value::<ReasonOfTheReleaseBefore>(
                serde_json::Value::String(reason.as_str().to_owned()),
            );
            if read.is_err() {
                unreadable.push(*reason);
            }
        }
        assert_eq!(
            unreadable,
            vec![
                LaunchRejectionReason::FunctionShadowsLaunchWord,
                LaunchRejectionReason::AliasShadowsLaunchWord,
                LaunchRejectionReason::GlobalAliasShadowsLaunchWord,
                LaunchRejectionReason::AbbreviationShadowsLaunchWord,
                LaunchRejectionReason::CommandBuiltinChanged,
                LaunchRejectionReason::HashedProgramShadowsLaunchWord,
            ],
            "the reasons the release before cannot read are the table reasons and no other"
        );
        // A reader that can send them offers a protocol that release does not speak, so it
        // refuses that reader's hello at the start instead of closing the link on a reason.
        assert_ne!(BRIDGE_PROTOCOL, PROTOCOL_OF_THE_RELEASE_BEFORE);
        assert_eq!(BRIDGE_PROTOCOL_FIRST, PROTOCOL_OF_THE_RELEASE_BEFORE);
    }

    #[test]
    fn every_rejection_reason_has_a_distinct_wire_string() {
        let mut names: Vec<&str> = LaunchRejectionReason::ALL
            .iter()
            .map(|reason| reason.as_str())
            .collect();
        let count = names.len();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), count);
    }

    fn epoch() -> InputLeaseEpoch {
        InputLeaseEpoch::new(4)
    }

    #[test]
    fn a_cancellation_report_names_the_epoch_its_discards_belong_to() {
        let report = CancellationReport {
            sequence: U64::new(1),
            epoch: epoch(),
            prompt_generation: PromptGeneration::new(4),
            reader_revision: ReaderRevision::new(1),
            cancelled: CancelledOperations {
                partial_escape: true,
                ..CancelledOperations::NONE
            },
            buffer_preserved: true,
            discarded_bytes: U64::new(2),
        };
        assert_eq!(report.epoch, epoch());
        assert!(report.cancelled.any());
    }

    #[test]
    fn a_cancellation_that_ended_nothing_is_visible_as_such() {
        assert!(!CancelledOperations::NONE.any());
        assert!(
            CancelledOperations {
                partial_escape: true,
                ..CancelledOperations::NONE
            }
            .any()
        );
    }
}
