//! What a worker asks the control daemon about a draft, and what the daemon answers, on the
//! rendezvous endpoint.
//!
//! The control daemon owns the drafts and the transfers they hold. A worker whose agent is offered
//! an attachment reads the draft first, then claims the one binding it is about to offer, and
//! reports what became of the offer. Each request is one exchange on its own connection and is
//! answered only to the process the daemon recorded for the session it names, so a process that is
//! not that session's worker reads nothing and claims nothing. The worker names the actor the
//! action is for; the daemon looks for the draft among that actor's.
//!
//! The claim and the report name an owner, which is the action the offer was made for. A repeat of
//! a claim by its owner is answered with the same grant and the draft as it now stands, so a reply
//! that was lost does not leave a binding that nothing owns; a report names the owner it was claimed
//! by, so a worker that did not claim a binding cannot settle it.
//!
//! A worker that submits a draft's text and attachments in one request reads the draft's
//! submission instead of its facts: the facts and the text, from one revision, for a draft the
//! daemon has already recorded as sent to the worker's session. Its claims are made `at_submission`,
//! which is the one test of an offer's claim that changes: the draft is expected to have been sent
//! to the session, where an offer's claim expects it not to have been.
//!
//! A worker that pastes a file's path into the terminal for a person claims a binding that is
//! inserted by hand, and reports the paste ([`PasteBegin`], [`PasteReport`]). The claim and its
//! report name the action, the binding's attempt and the digest of the action's payload, so a
//! repeat of the action is answered from what the daemon recorded and the same action with another
//! payload is refused. The daemon settles the paste, and its answer holds the draft's new revision.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::broker::ActionProvenance;
use crate::error::ProtocolError;
use crate::ids::{
    ActionId, ActorId, ApplicationInstanceId, DraftId, DraftRevision, SessionId, TransferId,
};
use crate::scalars::{Digest256, Nullable, U64};
use crate::signal::SignalAgent;
use crate::transfer::{AttachmentReadGrant, DraftState, InsertionMethod, InsertionState};

/// The longest an upstream's evidence or an offer's failure detail is, in bytes.
///
/// Each is text a client shows and the draft keeps, and a draft's reply carries one per binding.
/// The daemon keeps the room for the longest one of every offer it has claimed, so a report can
/// always be recorded.
pub const MAX_INSERTION_REPORT_BYTES: usize = 512;

/// A worker's question about a draft, with the session and the actor it asks for.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DraftWanted {
    /// The session whose worker asks. The daemon answers only the process it recorded for it.
    pub session_id: SessionId,
    /// The actor the action is for, as the daemon vouched for it to the worker.
    pub actor_id: ActorId,
    /// What is asked.
    pub step: DraftStep,
}

/// What a worker asks.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "snake_case")]
pub enum DraftStep {
    /// What the draft holds, without its text.
    Facts {
        /// The draft.
        draft_id: DraftId,
    },
    /// What the draft holds and its text, read together, for a draft already sent to the worker's
    /// session by a prompt.
    Submission {
        /// The draft.
        draft_id: DraftId,
    },
    /// Claim one binding to be offered to the agent.
    Begin(InsertionBegin),
    /// Report what became of an offer.
    Report(InsertionReport),
    /// Claim one binding of a draft whose files are inserted by hand, to paste its path into the
    /// terminal.
    PasteBegin(PasteBegin),
    /// Report what became of a paste.
    PasteReport(PasteReport),
}

/// A claim of one binding for one offer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InsertionBegin {
    /// The action the offer is made for, which owns the claim.
    pub action_id: ActionId,
    /// The draft.
    pub draft_id: DraftId,
    /// The attachment.
    pub transfer_id: TransferId,
    /// The attempt the worker read: the binding's order in its draft. A binding bound again is a
    /// new attempt.
    pub attempt: U64,
    /// How many attachments the package's contribution lets a draft hold.
    pub max_count: U64,
    /// The latest moment the claim may be made, on the machine's boot clock in milliseconds. The
    /// daemon makes no claim after it, so a claim the worker gave up on cannot commit later.
    pub deadline_boot_ms: U64,
    /// Whether the claim is made for the submission of the prompt that sent the draft. The daemon
    /// then expects the draft to have been sent to the worker's session, and skips the one refusal
    /// of an offer's claim that says it was; every other test stands. The worker states it of its
    /// own action, which the daemon cannot check against the prompt.
    ///
    /// Absent from the wire when false, so the claim of an offer is byte for byte what a worker
    /// of a release that wrote no such member sends and reads.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub at_submission: bool,
}

/// What an offer came to.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InsertionReport {
    /// The action the offer was made for.
    pub action_id: ActionId,
    /// The draft.
    pub draft_id: DraftId,
    /// The attachment.
    pub transfer_id: TransferId,
    /// The attempt that was claimed.
    pub attempt: U64,
    /// What it came to.
    pub outcome: ReportedOutcome,
}

/// What an offer came to, as the worker knows it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, tag = "outcome", rename_all = "snake_case")]
pub enum ReportedOutcome {
    /// The upstream took it, and this is how the worker knows.
    AcceptedByAgent {
        /// How the worker knows. A write into the terminal is never evidence.
        provenance: ActionProvenance,
        /// The upstream's own evidence.
        evidence: String,
    },
    /// The offer was refused, or nothing was offered. The draft and the upload are retained.
    Failed {
        /// Why, for the person.
        detail: String,
    },
    /// The offer may have reached the upstream and nothing says whether it was taken.
    Unknown {
        /// What is known.
        detail: String,
    },
}

/// A claim of one binding for one paste of its path into the terminal.
///
/// The claim is of a binding that a person inserts by hand, which a typed offer refuses, and it is
/// made for one action. The daemon records the claim with the grant's identity, the product and the
/// foreground group, and the worker compares both again at the write.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PasteBegin {
    /// The action the paste is made for, which owns the claim.
    pub action_id: ActionId,
    /// The draft.
    pub draft_id: DraftId,
    /// The attachment.
    pub transfer_id: TransferId,
    /// The exact draft revision displayed at the press.
    pub shown_revision: DraftRevision,
    /// The immutable revision at which the selected file was bound.
    pub binding_occurrence: DraftRevision,
    /// The attempt the worker read: the binding's order in its draft.
    pub attempt: U64,
    /// The digest of the action's payload. A repeat of the action with another payload is a
    /// conflict, and a settlement of the action is read by it.
    pub payload_digest: Digest256,
    /// The product of the program in front, in the host's own table.
    pub product: SignalAgent,
    /// The foreground process group of the terminal when the claim was made. The daemon keeps it
    /// with the claim, and the worker writes only while the group is still this one.
    pub group: U64,
    /// The latest moment the claim may be made, on the machine's boot clock in milliseconds. The
    /// daemon makes no claim after it, so a claim the worker gave up on cannot commit later.
    pub deadline_boot_ms: U64,
}

/// What a paste came to, as the worker settles it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PasteReport {
    /// The action the paste was made for.
    pub action_id: ActionId,
    /// The draft.
    pub draft_id: DraftId,
    /// The attachment.
    pub transfer_id: TransferId,
    /// The exact draft revision displayed at the press.
    pub shown_revision: DraftRevision,
    /// The immutable revision at which the selected file was bound.
    pub binding_occurrence: DraftRevision,
    /// The attempt that was claimed.
    pub attempt: U64,
    /// The digest of the action's payload, as the claim carried it.
    pub payload_digest: Digest256,
    /// The product the claim named.
    pub product: SignalAgent,
    /// The foreground process group the claim named.
    pub group: U64,
    /// What it came to.
    pub outcome: PasteSettlement,
}

/// How a paste is settled in the daemon's record.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PasteSettlement {
    /// The terminal took the whole batch. The binding is removed, the draft's revision advances,
    /// both grants of the file are revoked and the result is kept.
    Pasted,
    /// The terminal took the batch while the agent had an open request.
    PastedWithOpenRequest,
    /// The claim was made and nothing was dispatched: the worker gave up before the write, or its
    /// claim had no answer until its deadline passed. The binding is put back, as it was.
    Restored,
    /// The write was refused inside the boundary and the refusal proves that nothing was written.
    /// The binding is put back, as it was.
    Refused,
    /// The batch was cut after its first byte, or nothing says what became of it. The binding is
    /// in the unknown state, and nothing writes the path again for the action.
    Unknown,
}

/// What a settled paste left of the draft.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PasteReported {
    /// How the paste was settled. A repeat of a report is answered with the settlement the first
    /// one made.
    pub settlement: PasteSettlement,
    /// The draft's revision once the settlement was committed, which is the revision the worker
    /// answers the device with.
    pub draft_revision: DraftRevision,
}

/// The daemon's answer to a [`DraftWanted`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "snake_case")]
pub enum DraftAnswer {
    /// What the draft holds.
    Facts(DraftFacts),
    /// What the draft holds and its text, from one revision.
    Submission(Box<DraftSubmission>),
    /// The claim.
    Claim(Box<InsertionClaim>),
    /// The report is recorded, and the binding is in this state.
    Reported(InsertionState),
    /// The claim of a paste, with the narrow read grant over the one file.
    PasteClaim(Box<InsertionClaim>),
    /// The report of a paste is recorded.
    PasteReported(PasteReported),
    /// The daemon refused. The error's retry category says whether asking again can succeed.
    Refused(ProtocolError),
}

/// What a draft holds, without its text.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DraftFacts {
    /// The draft.
    pub draft_id: DraftId,
    /// Its revision.
    pub revision: DraftRevision,
    /// Its state.
    pub state: DraftState,
    /// The session it targets.
    pub session_id: Nullable<SessionId>,
    /// The application instance it targets.
    pub application_instance_id: Nullable<ApplicationInstanceId>,
    /// Its bindings, in the order they were bound.
    pub bindings: Vec<BindingFacts>,
}

/// A draft as its submission needs it: what it holds and its text, both of one revision.
///
/// The facts never carry the text, so that every offer can read them; the submission is the one
/// answer that does.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DraftSubmission {
    /// What the draft holds, at the revision its text was read at.
    pub facts: DraftFacts,
    /// The draft's text, as stored. It may be empty.
    pub text: String,
}

/// One binding of a draft, without the attachment's name.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BindingFacts {
    /// The attachment.
    pub transfer_id: TransferId,
    /// The binding's attempt.
    pub attempt: U64,
    /// How it was offered to be inserted.
    pub insertion_method: InsertionMethod,
    /// What became of the offer.
    pub state: InsertionState,
    /// The media type the upload was declared with.
    pub media_type: String,
    /// The upload's size in bytes.
    pub byte_len: U64,
    /// The upload's whole-file digest.
    pub content_digest: Digest256,
    /// Where the bytes leave this environment for, when the binding recorded one.
    pub external_destination: Nullable<String>,
}

/// A claim the daemon made.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InsertionClaim {
    /// The draft as the claim left it.
    pub facts: DraftFacts,
    /// The narrow read grant over the one file. It is revoked when the offer is reported and when
    /// the session ends.
    pub grant: AttachmentReadGrant,
}
