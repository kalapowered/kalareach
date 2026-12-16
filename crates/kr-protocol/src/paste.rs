//! Pasting the path of an uploaded file into a session's terminal, as `input.paste_path`.
//!
//! A person uploads a file from a paired device and binds it to a draft. An agent in a terminal
//! can use the file only when its path stands in the agent's prompt, so the device asks the host to
//! write that path into the session's terminal. The host does the work after its own checks: it
//! reads the path from the upload's own record, quotes it and writes it as one paste, with no Enter.
//! The device never learns the path, and nothing it receives holds the path.
//!
//! The method answers with a closed word, and a refusal is a [`PasteReason`]. The words are the
//! only text the device shows for the method, so they come from one table in this module
//! ([`PasteReason::words`], [`PasteOutcome::words`]) and the device matches an answer against its
//! generated copy of it.
//!
//! # What each answer means
//!
//! * [`PasteOutcome::Pasted`]: the terminal took the whole batch. It says nothing about whether the
//!   program read it.
//! * [`PasteOutcome::PastedWithOpenRequest`]: the same, and at the same moment a request from the
//!   agent was open, so the path can stand in that request's answer field.
//! * [`PasteOutcome::NotPasted`]: the batch was cut before its first byte. The host put the file's
//!   binding back, and the same paste can be made again. It is an answer of the method, with the
//!   draft's revision as the settlement left it.
//! * [`PasteReason::NotPasted`] is the refusal with the same words, for a host that cannot say more
//!   than that nothing was written, and has no revision to give.
//! * [`PasteReason::PartMayBePasted`]: the batch was cut after its first byte, or nothing says
//!   what became of it. The file stays bound, it is never written again by a repeat of the action,
//!   and the code is the outcome-unknown code.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::error::ErrorCode;
use crate::ids::{ActionId, ApplicationInstanceId, EnvironmentId};
use crate::ids::{
    AttachmentId, DraftId, DraftRevision, InputLeaseEpoch, InputSequence, SessionId, TransferId,
};
use crate::insertion::PasteSettlement;
use crate::scalars::{Digest256, Nullable, U64};
use crate::transfer::{DraftState, InsertionState};

/// Parameters of `input.paste_path`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InputPastePathParams {
    /// The session.
    pub session_id: SessionId,
    /// The attachment that holds the input lease and pastes.
    pub attachment_id: AttachmentId,
    /// The lease epoch the paste belongs to. A stale epoch is refused under
    /// [`PasteReason::TerminalControlChanged`] and never acquires implicitly.
    pub epoch: InputLeaseEpoch,
    /// The next position of the caller's ordered input stream, as the caller counts it. The paste
    /// takes no position of its own: when the worker's next position is another number, a key of
    /// the caller is still on its way or was never delivered, and the paste is refused under
    /// [`PasteReason::KeySequenceChanged`].
    pub next_sequence: InputSequence,
    /// The draft the file is bound to.
    pub draft_id: DraftId,
    /// The file, which is the draft's attachment.
    pub transfer_id: TransferId,
    /// The exact draft revision displayed at the press.
    pub shown_revision: DraftRevision,
    /// The immutable revision at which the selected file was bound.
    pub binding_occurrence: DraftRevision,
}

/// Both ends of the link support checked claims and settlement reads.
pub const PASTE_SETTLEMENT_CAPABILITY: &str = "paste.settlement";

/// Check the selection on the connection that carries the operation.
#[must_use]
pub fn supports_paste_settlement(
    capabilities: &crate::scalars::CanonicalSet<crate::ids::CapabilityId>,
) -> bool {
    capabilities
        .iter()
        .any(|id| id.as_str() == PASTE_SETTLEMENT_CAPABILITY)
}

/// Read the owner's current list and, when requested, proof for one paste.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InputPasteReadParams {
    /// The session the draft targets.
    pub session_id: SessionId,
    /// The device's draft.
    pub draft_id: DraftId,
    /// Null before the first paste. Supply the exact kept action for recovery.
    pub action: Nullable<PasteAction>,
}

/// The request identity within this owner, session and draft.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PasteAction {
    /// The original paste action.
    pub action_id: ActionId,
    /// The digest of the original request, including both revisions.
    pub payload_digest: Digest256,
    /// The selected transfer.
    pub transfer_id: TransferId,
    /// The draft revision the person saw.
    pub shown_revision: DraftRevision,
    /// The draft revision at which this binding was added.
    pub binding_occurrence: DraftRevision,
}

/// One file in binding order. Only the owner can read these fields.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PasteFile {
    /// The transfer, even when two files have the same name.
    pub transfer_id: TransferId,
    /// The original name supplied with the upload.
    pub original_file_name: String,
    /// Size in bytes.
    pub byte_len: U64,
    /// Null when the store cannot prove the revision at bind.
    pub binding_occurrence: Nullable<DraftRevision>,
    /// Current insertion state.
    pub state: InsertionState,
    /// Whether the binding is available for a new paste, subject to a fresh claim.
    pub eligible: bool,
}

/// The committed disposition of one exact action.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PasteProof {
    /// The action the daemon matched.
    pub action: PasteAction,
    /// An unknown disposition never establishes whether the paste happened.
    pub settlement: PasteSettlement,
    /// The draft revision committed with that disposition.
    pub draft_revision: DraftRevision,
}

/// The draft and any matching proof from one snapshot.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InputPasteReadResult {
    /// The session the draft targets.
    pub session_id: SessionId,
    /// The draft the caller owns.
    pub draft_id: DraftId,
    /// Its environment.
    pub environment_id: EnvironmentId,
    /// Its application, if any.
    pub application_instance_id: Nullable<ApplicationInstanceId>,
    /// Current draft state.
    pub state: DraftState,
    /// Current draft revision.
    pub revision: DraftRevision,
    /// Current bindings in order.
    pub files: Vec<PasteFile>,
    /// Null without proof. Absence does not establish a refusal or permit a retry.
    pub settlement: Nullable<PasteProof>,
}

/// What a paste that was made came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PasteOutcome {
    /// The terminal took the whole batch.
    Pasted,
    /// The terminal took the whole batch, and a request from the agent was open at that moment.
    PastedWithOpenRequest,
    /// The batch was cut before its first byte, and the file's binding is as it was.
    NotPasted,
}

impl PasteOutcome {
    /// Every outcome, in declaration order.
    pub const ALL: [Self; 3] = [Self::Pasted, Self::PastedWithOpenRequest, Self::NotPasted];

    /// The words the device shows for the outcome.
    #[must_use]
    pub const fn words(self) -> &'static str {
        match self {
            Self::Pasted => "Pasted.",
            Self::PastedWithOpenRequest => {
                "Pasted. At the same moment the agent asked for a decision, so the path can be in \
                 that request's answer field. Look at the terminal before you press Enter."
            }
            Self::NotPasted => "Not pasted.",
        }
    }
}

/// The result of `input.paste_path`, and nothing else: the path is in no answer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InputPastePathResult {
    /// What the paste came to.
    pub outcome: PasteOutcome,
    /// The draft's revision once the host settled the paste. A paste that was made takes the file
    /// off the draft; one that was not made puts the file's binding back. Either way the draft
    /// changed, so a device applies this revision and no other.
    pub draft_revision: DraftRevision,
}

/// Why a paste was refused or has no known outcome.
///
/// A refusal carries these words as the error's message and nothing else about the file. Each
/// variant serialises as its words, so the generated types hold the table and a device matches an
/// error's message against it. [`Self::code`] is the code the error is reported under.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum PasteReason {
    /// The lease or the holder is not the caller's any more.
    #[serde(rename = "Terminal control changed.")]
    TerminalControlChanged,
    /// The caller's next position differs from the worker's, in either direction.
    #[serde(rename = "The key sequence changed. Paste again.")]
    KeySequenceChanged,
    /// The program does not read its input and the room for what waits for it is full.
    #[serde(rename = "The program does not read its input now.")]
    ProgramNotReading,
    /// The program has not asked the terminal for pasted text.
    #[serde(rename = "This program is not set to take a paste now.")]
    PasteModeOff,
    /// A key of the caller is open: a frame of keys that is not finished, or a paste that is not
    /// closed.
    #[serde(rename = "A key of yours is not finished. Try again.")]
    KeyUnfinished,
    /// The program in front is not one this host pastes for, or its group cannot be told.
    #[serde(rename = "Paste path does not work with the program in front.")]
    ProgramInFront,
    /// A request from the agent is open: any wait of the session, or an approval that is pending,
    /// claimed or uncertain.
    #[serde(rename = "A request from the agent is open. Answer it, then paste again.")]
    RequestOpen,
    /// The file is not the caller's, is not bound, has expired, or cannot be claimed.
    #[serde(rename = "This file cannot be pasted now.")]
    FileUnavailable,
    /// The file's path holds a control character: C0, DEL, or a character from U+0080 to U+009F.
    #[serde(rename = "This file's path cannot be pasted.")]
    PathNotPastable,
    /// This host, or the program in front of its terminal, cannot paste a path at all: a Windows
    /// host, or a foreground group that cannot be read. This is decided before the program is
    /// checked.
    #[serde(rename = "Paste path is not available here.")]
    NotAvailable,
    /// The worker of the session is of another build than the host's daemon.
    #[serde(rename = "Start a new session to use Paste path.")]
    NewSessionNeeded,
    /// Nothing was written, and no more is known: the host that was asked closed the exchange with
    /// no answer.
    #[serde(rename = "Not pasted.")]
    NotPasted,
    /// The batch was cut after its first byte, or nothing says what became of it.
    #[serde(rename = "Part of the path can be in the terminal. Look before you press Enter.")]
    PartMayBePasted,
}

impl PasteReason {
    /// Every reason, in declaration order.
    pub const ALL: [Self; 13] = [
        Self::TerminalControlChanged,
        Self::KeySequenceChanged,
        Self::ProgramNotReading,
        Self::PasteModeOff,
        Self::KeyUnfinished,
        Self::ProgramInFront,
        Self::RequestOpen,
        Self::FileUnavailable,
        Self::PathNotPastable,
        Self::NotAvailable,
        Self::NewSessionNeeded,
        Self::NotPasted,
        Self::PartMayBePasted,
    ];

    /// The words of the reason: the error's message, and what the device shows.
    #[must_use]
    pub const fn words(self) -> &'static str {
        match self {
            Self::TerminalControlChanged => "Terminal control changed.",
            Self::KeySequenceChanged => "The key sequence changed. Paste again.",
            Self::ProgramNotReading => "The program does not read its input now.",
            Self::PasteModeOff => "This program is not set to take a paste now.",
            Self::KeyUnfinished => "A key of yours is not finished. Try again.",
            Self::ProgramInFront => "Paste path does not work with the program in front.",
            Self::RequestOpen => "A request from the agent is open. Answer it, then paste again.",
            Self::FileUnavailable => "This file cannot be pasted now.",
            Self::PathNotPastable => "This file's path cannot be pasted.",
            Self::NotAvailable => "Paste path is not available here.",
            Self::NewSessionNeeded => "Start a new session to use Paste path.",
            Self::NotPasted => "Not pasted.",
            Self::PartMayBePasted => {
                "Part of the path can be in the terminal. Look before you press Enter."
            }
        }
    }

    /// The code the refusal is reported under.
    ///
    /// A lost lease is not retried. A sequence that moved, a program that does not read and a paste
    /// that was not made can succeed when asked again. The other reasons are conflicts with the
    /// draft or the terminal as they stand. A path that cannot be quoted is an invalid argument.
    /// A host that cannot paste, or a worker that must be started again, is an unsupported
    /// capability. A cut after the first byte is an outcome that is not known.
    #[must_use]
    pub const fn code(self) -> ErrorCode {
        match self {
            Self::TerminalControlChanged => ErrorCode::LeaseLost,
            Self::KeySequenceChanged | Self::ProgramNotReading | Self::NotPasted => {
                ErrorCode::ResourceUnavailable
            }
            Self::PasteModeOff
            | Self::KeyUnfinished
            | Self::ProgramInFront
            | Self::RequestOpen
            | Self::FileUnavailable => ErrorCode::DraftConflict,
            Self::PathNotPastable => ErrorCode::InvalidArgument,
            Self::NotAvailable | Self::NewSessionNeeded => ErrorCode::UnsupportedCapability,
            Self::PartMayBePasted => ErrorCode::OutcomeUnknown,
        }
    }

    /// The reason whose words are `words`, when there is one.
    #[must_use]
    pub fn of_words(words: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|reason| reason.words() == words)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::RetryCategory;

    #[test]
    fn paste_settlement_requires_both_revisions_on_the_request_claim_and_report() {
        use crate::insertion::{PasteBegin, PasteReport};
        use crate::scalars::Uuid;
        use crate::signal::SignalAgent;
        fn check_guard<T: crate::wire::WireMessage + std::fmt::Debug + Eq>(value: T) {
            let encoded = kr_cbor::to_canonical_value(&value).expect("encoded");
            assert_eq!(crate::wire::from_value::<T>(&encoded).expect("read"), value);
            let kr_cbor::CanonicalValue::Map(map) = encoded else {
                panic!("a closed object")
            };
            for absent in [
                vec!["shown_revision"],
                vec!["binding_occurrence"],
                vec!["shown_revision", "binding_occurrence"],
            ] {
                let mut changed = kr_cbor::CanonicalMap::new();
                for (name, entry) in map.entries() {
                    if !absent.contains(&name.as_str()) {
                        changed
                            .insert(name.clone(), entry.clone())
                            .expect("distinct field");
                    }
                }
                assert!(
                    crate::wire::from_value::<T>(&kr_cbor::CanonicalValue::Map(changed)).is_err()
                );
            }
        }
        let shown_revision = DraftRevision::new(9);
        let binding_occurrence = DraftRevision::new(6);
        let draft_id = DraftId::new(Uuid::from_bytes([4; 16]));
        let transfer_id = TransferId::new(Uuid::from_bytes([5; 16]));
        let action_id = ActionId::new(Uuid::from_bytes([6; 16]));
        let payload_digest = Digest256::from_bytes([7; 32]);
        let attempt = U64::new(1);
        let product = SignalAgent::Codex;
        let group = U64::new(20);
        check_guard(InputPastePathParams {
            session_id: SessionId::new(Uuid::from_bytes([2; 16])),
            attachment_id: AttachmentId::new(Uuid::from_bytes([3; 16])),
            epoch: InputLeaseEpoch::new(1),
            next_sequence: InputSequence::new(1),
            draft_id,
            transfer_id,
            shown_revision,
            binding_occurrence,
        });
        check_guard(PasteBegin {
            action_id,
            draft_id,
            transfer_id,
            shown_revision,
            binding_occurrence,
            attempt,
            payload_digest,
            product,
            group,
            deadline_boot_ms: U64::new(1000),
        });
        check_guard(PasteReport {
            action_id,
            draft_id,
            transfer_id,
            shown_revision,
            binding_occurrence,
            attempt,
            payload_digest,
            product,
            group,
            outcome: PasteSettlement::PastedWithOpenRequest,
        });
    }

    #[test]
    fn paste_settlement_preserves_a_warning_and_keeps_the_old_binding_distinct() {
        use crate::scalars::Uuid;
        let transfer_id = TransferId::new(Uuid::from_bytes([3; 16]));
        let action = PasteAction {
            action_id: ActionId::new(Uuid::from_bytes([4; 16])),
            payload_digest: Digest256::from_bytes([1; 32]),
            transfer_id,
            shown_revision: DraftRevision::new(3),
            binding_occurrence: DraftRevision::new(2),
        };
        let current = PasteFile {
            transfer_id,
            original_file_name: "report.pdf".to_owned(),
            byte_len: U64::new(123),
            binding_occurrence: Nullable::some(DraftRevision::new(6)),
            state: InsertionState::Recorded,
            eligible: true,
        };
        let older = PasteFile {
            transfer_id: TransferId::new(Uuid::from_bytes([8; 16])),
            binding_occurrence: Nullable::null(),
            state: InsertionState::Unknown,
            eligible: false,
            ..current.clone()
        };
        let result = InputPasteReadResult {
            session_id: SessionId::new(Uuid::from_bytes([1; 16])),
            draft_id: DraftId::new(Uuid::from_bytes([2; 16])),
            environment_id: EnvironmentId::new(Uuid::from_bytes([7; 16])),
            application_instance_id: Nullable::null(),
            state: DraftState::Open,
            revision: DraftRevision::new(7),
            files: vec![older, current],
            settlement: Nullable::some(PasteProof {
                action: action.clone(),
                settlement: PasteSettlement::PastedWithOpenRequest,
                draft_revision: DraftRevision::new(5),
            }),
        };
        let encoded = kr_cbor::to_canonical_value(&result).expect("review");
        let read = crate::wire::from_value::<InputPasteReadResult>(&encoded).expect("read");
        assert_eq!(read, result);
        let proof = read.settlement.as_ref().unwrap();
        assert_eq!(proof.action, action);
        assert_eq!(proof.settlement, PasteSettlement::PastedWithOpenRequest);
        assert_eq!(read.files[1].transfer_id, action.transfer_id);
        assert_ne!(
            read.files[1].binding_occurrence.0,
            Some(action.binding_occurrence)
        );
        let mut hidden = serde_json::to_value(&result).expect("JSON");
        hidden["settlement"] = serde_json::Value::Null;
        let unknown =
            serde_json::from_value::<InputPasteReadResult>(hidden.clone()).expect("no proof");
        assert!(!unknown.settlement.is_present());
        for name in ["host_path", "read_grant", "product", "group", "text"] {
            let mut extra = hidden.clone();
            extra["files"][0][name] = serde_json::json!("private");
            assert!(serde_json::from_value::<InputPasteReadResult>(extra).is_err());
        }
    }

    /// The words a device is never shown for this method: they say more than the host knows.
    const NEVER_SAID: [&str; 8] = [
        "attached",
        "sent",
        "submitted",
        "received",
        "readable",
        "at the prompt",
        "hidden",
        "waiting",
    ];

    /// Each reason is its own words on the wire, so the generated types hold the table, and the
    /// words come back to the reason that has them.
    #[test]
    fn a_reason_is_written_as_its_words_and_read_back_from_them() {
        for reason in PasteReason::ALL {
            let written = serde_json::to_string(&reason).expect("a reason is text");
            assert_eq!(written, format!("{:?}", reason.words()), "{reason:?}");
            let read: PasteReason = serde_json::from_str(&written).expect("a reason reads back");
            assert_eq!(read, reason);
            assert_eq!(PasteReason::of_words(reason.words()), Some(reason));
        }
        assert_eq!(PasteReason::of_words("Pasted."), None);
    }

    /// The table is closed: no two reasons have the same words and no two outcomes have, every
    /// sentence ends in a full stop, none holds a character outside printable ASCII, and none says
    /// what the host does not know. The one sentence an outcome and a reason share is the one that
    /// says nothing was written.
    #[test]
    fn the_words_are_distinct_plain_sentences_that_claim_no_more_than_the_host_knows() {
        let reasons: Vec<&str> = PasteReason::ALL
            .iter()
            .map(|reason| reason.words())
            .collect();
        let outcomes: Vec<&str> = PasteOutcome::ALL
            .iter()
            .map(|outcome| outcome.words())
            .collect();
        for list in [&reasons, &outcomes] {
            for (index, words) in list.iter().enumerate() {
                assert!(words.ends_with('.'), "{words}");
                assert!(
                    words.chars().all(|c| (' '..='~').contains(&c)),
                    "{words} holds a character that is not printable ASCII"
                );
                let lower = words.to_ascii_lowercase();
                for never in NEVER_SAID {
                    assert!(!lower.contains(never), "{words} says {never:?}");
                }
                for other in &list[index + 1..] {
                    assert_ne!(words, other, "two entries have the same words");
                }
            }
        }
        let shared: Vec<&&str> = outcomes
            .iter()
            .filter(|words| reasons.contains(words))
            .collect();
        assert_eq!(shared, [&"Not pasted."]);
    }

    /// Each reason is reported under the code its kind of failure has, and a cut after the first
    /// byte is the one reason that is an unknown outcome.
    #[test]
    fn each_reason_has_the_code_its_kind_of_failure_has() {
        use ErrorCode::{
            DraftConflict, InvalidArgument, LeaseLost, OutcomeUnknown, ResourceUnavailable,
            UnsupportedCapability,
        };
        let table = [
            (PasteReason::TerminalControlChanged, LeaseLost),
            (PasteReason::KeySequenceChanged, ResourceUnavailable),
            (PasteReason::ProgramNotReading, ResourceUnavailable),
            (PasteReason::PasteModeOff, DraftConflict),
            (PasteReason::KeyUnfinished, DraftConflict),
            (PasteReason::ProgramInFront, DraftConflict),
            (PasteReason::RequestOpen, DraftConflict),
            (PasteReason::FileUnavailable, DraftConflict),
            (PasteReason::PathNotPastable, InvalidArgument),
            (PasteReason::NotAvailable, UnsupportedCapability),
            (PasteReason::NewSessionNeeded, UnsupportedCapability),
            (PasteReason::NotPasted, ResourceUnavailable),
            (PasteReason::PartMayBePasted, OutcomeUnknown),
        ];
        assert_eq!(table.len(), PasteReason::ALL.len());
        for (reason, code) in table {
            assert_eq!(reason.code(), code, "{reason:?}");
        }
        for reason in PasteReason::ALL {
            let unknown = reason.code().retry_category() == RetryCategory::OutcomeUnknown;
            assert_eq!(
                unknown,
                reason == PasteReason::PartMayBePasted,
                "{reason:?}"
            );
        }
    }

    /// The result carries the closed outcome and the revision and nothing else, and the outcomes
    /// are written as the closed words of the method's result.
    #[test]
    fn the_result_is_a_closed_outcome_and_a_revision() {
        let written = [
            (PasteOutcome::Pasted, "pasted"),
            (
                PasteOutcome::PastedWithOpenRequest,
                "pasted_with_open_request",
            ),
            (PasteOutcome::NotPasted, "not_pasted"),
        ];
        for (outcome, word) in written {
            assert_eq!(
                serde_json::to_string(&outcome).expect("an outcome is text"),
                format!("\"{word}\"")
            );
        }
    }
}
