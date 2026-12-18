//! The draft a device keeps on a host it is paired with: one for each host, principal and session.
//!
//! The device makes the draft at the first bind and never before, keeps its identifier and its last
//! known revision in the folder of open transfers (`<hash>.draft`, JSON, version 1, written before
//! the call that uses it), and uses it again for a new window and after a restart.
//!
//! * **A lost answer is asked again exactly.** A `draft.create` or `draft.discard` is composed once;
//!   the whole request, window included, is kept in the entry before it is sent, and a later attempt
//!   sends that request again with `Session::repeat` on the next connection, so the host answers
//!   from its record. A request the host has no record of is refused for its window; only once that
//!   window and a margin have passed, on a clock that cannot be stepped, is the action known not to
//!   have happened. A new Clear always needs another press.
//! * **One operation at a time for a draft.** Binds, texts, ends, the start's sweep and the prompt
//!   that uses the draft take a turn for the host, principal and session until their last write.
//! * **The revision is known or it is not.** It is written as unknown before a bind goes out and as
//!   the host's answer after it. After a stop a new bind can end an empty entry, but only
//!   an explicit Clear or the person's own Remove from phone can release confirmed files. The
//!   host compares every binding.
//! * **Another layout is left alone.** An entry of another version is never read or overwritten; the
//!   operations that would need it say so.

mod clear;
mod publication;
mod retired;
mod submission;
pub use clear::{Review, Visit};
use retired::Retired;
pub(crate) use submission::Delivery;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use kr_client::services::AccountMark;
use kr_client::session::ComposedMutation;
use kr_client::transport::Reach;
use kr_client::{ClientError, Settled as Answered};
use kr_protocol::envelope::{ActionTarget, MutationRequest};
use kr_protocol::error::ErrorCode;
use kr_protocol::ids::{
    ActionId, DeviceId, DraftId, DraftRevision, EnvironmentId, SessionId, TransferId,
};
use kr_protocol::method::Method;
use kr_protocol::scalars::{Nullable, Uuid};
use kr_protocol::transfer::{
    AgentDraftAddAttachmentParams, AgentDraftAddAttachmentResult, AttachmentContribution,
    AttachmentHandle, DraftAttachment, DraftCreateParams, DraftCreateResult, DraftDiscardParams,
    DraftReadCondition, DraftRecord, DraftState, DraftUpdateParams, DraftUpdateResult,
    InsertionState,
};
use serde::{Deserialize, Serialize};

use crate::commands::{MUTATION_TTL, NoPreconditions};
use crate::error::{CommandError, Result};
use crate::open_transfers::{Paired, Who, host_words};

/// The format of an entry without a submitted action.
pub const DRAFT_VERSION: u32 = 1;

/// The host cannot check the files the person reviewed.
pub const UPDATE_THE_HOST: &str = "Update the host to review or clear draft files.";

/// What a bind is told when the session or the draft this file was for is gone on the host.
pub const GONE: &str =
    "the session or the draft this file was for is gone on the host: the file was not added to it";

/// What a text is told when the session or the draft it was for is gone on the host.
pub const GONE_FOR_TEXT: &str =
    "the session or the draft this message was for is gone on the host: the message was not sent";

/// What a text is told when this device keeps no draft for the session.
pub const NO_DRAFT: &str = "this device keeps no draft for this session: add a file to it first";

/// What a bind is told when the draft changed twice while the file was being added.
pub const CHANGED_AGAIN: &str =
    "the draft changed again while the file was being added: the file was not added";

/// An interrupted bind left earlier files on the draft.
pub const REMOVE_FIRST: &str = "The host kept this file. We couldn’t confirm the last change. To start over, choose Clear draft files, then Add again.";

/// Remove no longer describes the draft that this device holds.
pub const CHANGED_BEFORE_REMOVE: &str = "The files changed. Check the draft and try again.";

/// What an operation is told when the draft kept for the session cannot be read: a release that
/// this one does not know wrote it, or it is damaged.
pub const NEWER_DRAFT: &str = "this device keeps a draft for this session that this release cannot read: another release wrote it, or it is damaged";

/// What an operation is told when the host's answer to the creation of the draft has not been
/// received and the creation is not known to have failed.
pub const CREATE_PENDING: &str = "the host was asked to make a draft for this session and its answer has not been received: try again later";

/// What an operation is told when the host's answer to the end of the draft has not been received.
pub const DISCARD_PENDING: &str = "the host was asked to end the draft for this session and its answer has not been received: try again later";

const EXTENSION: &str = "draft";

/// The time after a window has ended that an absent record is waited out, as the grant attempts do.
const MARGIN_MS: u64 = 30_000;

/// The revision a stale-revision refusal says the draft is at.
///
/// The host writes "this draft is at revision N and the update expects M" to an update and "this draft
/// is at revision N and the binding expects M" to a bind. Anything else gives nothing, and the draft
/// is ended and not guessed at.
#[must_use]
pub fn revision_in(message: &str) -> Option<DraftRevision> {
    let rest = message.strip_prefix("this draft is at revision ")?;
    let (current, expected) = rest.split_once(" and the ")?;
    let expected = expected
        .strip_prefix("update expects ")
        .or_else(|| expected.strip_prefix("binding expects "))?;
    let digits = |text: &str| {
        (!text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit()))
            .then(|| text.parse::<u64>().ok())
            .flatten()
    };
    digits(expected)?;
    digits(current).map(DraftRevision::new)
}

/// A request kept whole, to be sent again exactly: canonical CBOR as hex, with the window and the
/// host and actor it was composed for.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct KeptRequest {
    action_id: ActionId,
    request: String,
    window_issued_at_ms: u64,
    window_valid_for_ms: u64,
    host: String,
    actor: String,
}

fn hex_of(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::new(), |mut text, byte| {
        let _ = write!(text, "{byte:02x}");
        text
    })
}

fn bytes_of(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) || !text.is_ascii() {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&text[at..at + 2], 16).ok())
        .collect()
}

impl KeptRequest {
    fn of(composed: &ComposedMutation) -> Result<Self> {
        let request = kr_cbor::to_canonical_vec(composed.request())
            .map_err(|error| CommandError::local_failure(error.to_string()))?;
        let (host, actor) = composed.reach().map_or_else(Default::default, |reach| {
            (reach.host.clone(), reach.actor.clone())
        });
        Ok(Self {
            action_id: composed.action_id(),
            request: hex_of(&request),
            window_issued_at_ms: composed.window_issued_at_ms(),
            window_valid_for_ms: composed.window_valid_for_ms(),
            host,
            actor,
        })
    }

    fn composed(&self) -> Result<ComposedMutation> {
        let unread = || CommandError::local_failure("the request this device kept cannot be read");
        let bytes = bytes_of(&self.request).ok_or_else(unread)?;
        let request: MutationRequest =
            kr_cbor::from_canonical_slice(&bytes, &kr_cbor::Limits::DEFAULT)
                .map_err(|_| unread())?;
        let reach = (!self.host.is_empty() && !self.actor.is_empty()).then(|| Reach {
            host: self.host.clone(),
            actor: self.actor.clone(),
        });
        Ok(ComposedMutation::restored(
            request,
            self.window_issued_at_ms,
            self.window_valid_for_ms,
            reach,
        ))
    }

    fn for_discard(&self, file: &DraftFile) -> Result<ComposedMutation> {
        let composed = self.composed()?;
        let request = composed.request();
        let params: DraftDiscardParams = request.params.to_typed().map_err(|_| mismatch())?;
        if request.action_id != self.action_id
            || request.method.as_str() != Method::DraftDiscard.as_str()
            || request.method_version != kr_protocol::method::MethodVersion::V1
            || request.grant_id.is_present()
            || request.target != file.target
            || request.expected
                != kr_protocol::envelope::ParamsValue::from_typed(&NoPreconditions {})
                    .map_err(|_| mismatch())?
            || Some(params.draft_id) != file.draft_id
            || hex_of(&kr_cbor::to_canonical_vec(request).map_err(|_| mismatch())?) != self.request
        {
            return Err(mismatch());
        }
        // Until the last pre-Clear frame expires, an omitted list can be looked up
        // on a replacement connection only. It never supplies a new request.
        if params.expected_transfer_ids.is_some() || params.expected_revision.is_some() {
            params.validate().map_err(|_| mismatch())?;
        }
        Ok(composed)
    }

    // A marker can accompany only a checked Clear of this same draft.
    // The original revision fixes the order. A newer list needs its own review.
    fn checked_for_submission(&self, file: &DraftFile) -> bool {
        let Ok(composed) = self.for_discard(file) else {
            return false;
        };
        let Ok(params) = composed.request().params.to_typed::<DraftDiscardParams>() else {
            return false;
        };
        let (Some(known), Some(requested), Some(ids)) = (
            file.revision,
            params.expected_revision,
            params.expected_transfer_ids,
        ) else {
            return false;
        };
        if requested != known {
            return requested > known;
        }
        let mut shown = file.clone();
        shown.keep_latest();
        shown
            .attachments
            .iter()
            .map(|item| item.handle.transfer_id)
            .eq(ids)
    }

    /// How long an absent record is waited out, from the first time this process sent the request.
    fn bound(&self) -> Duration {
        Duration::from_millis(self.window_valid_for_ms.saturating_add(MARGIN_MS))
    }
}

/// One draft, as the folder keeps it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct DraftFile {
    version: u32,
    environment_id: EnvironmentId,
    device_id: DeviceId,
    /// The account signed in when the draft was made, on a host whose grant answers to an
    /// organisation (the mark of the account, as text); none on a host with no organisation.
    account: Option<String>,
    session_id: SessionId,
    /// What the draft's calls are made on, as the creation named it.
    target: ActionTarget,
    draft_id: Option<DraftId>,
    /// The revision the host last gave, or none while it is not known.
    revision: Option<DraftRevision>,
    /// The `draft.create` that went out, kept until the host answers it.
    create: Option<KeptRequest>,
    /// The `draft.discard` that went out, kept until the host answers it.
    discard: Option<KeptRequest>,
    // A verified recovery ends the wait but cannot decide the old outcome. Keep only
    // the last such identity, with no executable frame. Older entries omit it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_unknown_discard: Option<DraftReadCondition>,
    // A test build of this change set wrote this flag for a draft that the host listed with
    // other files. Such a draft is now plainly unconfirmed (no revision, files kept), so the flag
    // is dropped when the record is read and never written. Remove this field one store
    // release after the first one that ships this change: no earlier release wrote it.
    #[serde(default, skip_serializing)]
    other_files: bool,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "submission::present"
    )]
    submission: Option<submission::Submission>,
    attachments: Vec<DraftAttachment>,
}

// A rebind can replace a grant or destination. It cannot change the published file.
fn same_file(a: &AttachmentHandle, b: &AttachmentHandle) -> bool {
    a.transfer_id == b.transfer_id
        && a.environment_id == b.environment_id
        && a.session_id == b.session_id
        && a.content_digest == b.content_digest
        && a.byte_len == b.byte_len
        && a.original_file_name == b.original_file_name
        && a.declared_media_type == b.declared_media_type
        && a.published_at_ms == b.published_at_ms
        && a.presented_as_image == b.presented_as_image
        && a.preview == b.preview
}

fn matches_binding(item: &DraftAttachment, environment: EnvironmentId, session: SessionId) -> bool {
    let handle = &item.handle;
    handle.environment_id == environment
        && handle.session_id.0 == Some(session)
        && item.read_grant.as_ref().is_none_or(|grant| {
            grant.transfer_id == handle.transfer_id
                && grant.environment_id == environment
                && grant.insertion_method == item.insertion_method
        })
}

impl DraftFile {
    fn belongs_to(&self, who: &Who) -> bool {
        self.device_id == who.device_id
            && who
                .environment_id
                .is_none_or(|id| id == self.environment_id)
            && self.account == who.account.map(AccountMark::to_hex)
    }

    fn consistent(&self) -> bool {
        if !self.submission_valid()
            || self.target.validate().is_err()
            || self.target.environment_id != self.environment_id
            || self
                .target
                .session_id
                .0
                .is_some_and(|id| id != self.session_id)
            || (self.draft_id.is_none() && !self.attachments.is_empty())
            || self.last_unknown_discard.is_some_and(|past| {
                self.draft_id.is_none()
                    || self.create.is_some()
                    || self
                        .discard
                        .as_ref()
                        .is_some_and(|pending| pending.action_id == past.action_id)
            })
            || self.account.as_deref().is_some_and(|text| {
                AccountMark::from_hex(text).is_none_or(|mark| mark.to_hex() != text)
            })
        {
            return false;
        }
        let mut seen = HashMap::new();
        for item in &self.attachments {
            if !matches_binding(item, self.environment_id, self.session_id) {
                return false;
            }
            let file = &item.handle;
            if let Some(previous) = seen.insert(file.transfer_id, file)
                && !same_file(previous, file)
            {
                return false;
            }
        }
        true
    }

    // Older writers appended a rebind. Keep all copies on disk until a confirmed bind or edit.
    // Retire this projection when this app can no longer open those entries.
    fn keep_latest(&mut self) {
        let mut seen = HashSet::new();
        self.attachments.reverse();
        self.attachments
            .retain(|item| seen.insert(item.handle.transfer_id));
        self.attachments.reverse();
    }
}

/// What the page sends to bind an uploaded file.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Bind {
    /// The session the draft is for.
    pub session_id: SessionId,
    /// The draft's text, when the draft is made.
    #[serde(default)]
    pub text: String,
    /// The published upload.
    pub transfer_id: TransferId,
    /// What the agent offered for the file.
    pub contribution: AttachmentContribution,
}

/// What a bind answers.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Bound {
    /// The draft.
    pub draft_id: DraftId,
    /// Its revision after the bind.
    pub revision: DraftRevision,
    /// The binding.
    pub attachment: DraftAttachment,
}

/// What a text update answers: the draft after it.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Updated {
    /// The draft.
    pub draft_id: DraftId,
    /// Its revision after the update.
    pub revision: DraftRevision,
    /// The text the host holds, from its answer.
    pub text: String,
}

/// What `draft_create` answers on a paired host: the draft this device keeps for the session.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KeptView {
    /// Whether a draft is made for the session.
    pub made: bool,
    /// The draft, when one is.
    pub draft_id: Option<DraftId>,
    /// Its last known revision.
    pub revision: Option<DraftRevision>,
    /// An original discard still blocks this entry.
    pub discard_pending: bool,
    /// A review could not determine an earlier discard's outcome.
    pub discard_unknown: bool,
    /// The marked action to ask about, never an instruction to resubmit.
    pub submitted_action_id: Option<ActionId>,
    /// Local identity of the exact press. It does not authorise any draft mutation.
    pub submitted_local_id: Option<String>,
    /// The files this device bound to it.
    pub attachments: Vec<DraftAttachment>,
}

/// The paired draft and ordered bindings shown at the press. Only Remove accepts an unknown revision.
#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct ShownDraft {
    draft_id: DraftId,
    revision: Nullable<DraftRevision>,
    transfer_ids: Vec<TransferId>,
}

impl ShownDraft {
    pub(crate) fn revision_for(&self, draft_id: DraftId) -> Result<DraftRevision> {
        self.revision
            .0
            .filter(|revision| self.draft_id == draft_id && revision.get() > 0)
            .ok_or_else(changed_draft)
    }

    fn matches(&self, file: &DraftFile) -> bool {
        file.draft_id == Some(self.draft_id)
            && file.revision == self.revision.0
            && file
                .attachments
                .iter()
                .map(|item| item.handle.transfer_id)
                .eq(self.transfer_ids.iter().copied())
    }

    fn confirmed(&self, file: &mut DraftFile) -> bool {
        // Match the projection shown by kept(), including an older writer's repeated bindings.
        file.keep_latest();
        self.revision.is_present()
            && file.create.is_none()
            && file.discard.is_none()
            && self.matches(file)
    }
}

pub(crate) fn changed_draft() -> CommandError {
    CommandError::stated(ErrorCode::DraftConflict, CHANGED_BEFORE_REMOVE)
}

/// What a read of a draft entry found.
enum Read {
    Absent,
    Entry(Box<DraftFile>),
    Retired(Box<Retired>),
    /// A file is there that this release does not read: another version, or unreadable.
    Other,
}

/// How the host answered a request that was sent or sent again.
enum Sent {
    /// The method's own result.
    Done(Answered),
    /// A refusal the host decided or a client refusal that proves the request did not take effect.
    Refused(ClientError),
    /// The request never left this client.
    NeverLeft(ClientError),
    /// The answer was lost or the host could not say.
    Uncertain(ClientError),
    /// Nothing is known and nothing was asked: this client is still accounting for the action, or the
    /// request is not for this connection.
    Unresolved,
}

/// What a discard step came to.
enum Step {
    Ended,
    Review,
    // Only the owner's explicit review can ask the host to prove the old execution has ended.
    Check(DraftReadCondition),
}

fn pending_discard() -> CommandError {
    CommandError::new(ErrorCode::OutcomeUnknown, DISCARD_PENDING)
}

/// The drafts this device keeps on the hosts it is paired with.
#[derive(Default)]
pub struct Drafts {
    #[cfg(all(test, feature = "testing", target_os = "linux"))]
    pub(crate) before_account: std::sync::OnceLock<crate::open_transfers::testing::Hold>,
    #[cfg(all(test, feature = "testing", target_os = "linux"))]
    staged: std::sync::OnceLock<crate::open_transfers::testing::Hold>,
    #[cfg(all(test, feature = "testing", target_os = "linux"))]
    permitted: std::sync::OnceLock<crate::open_transfers::testing::Hold>,
    #[cfg(all(test, feature = "testing", target_os = "linux"))]
    withdrawing: std::sync::OnceLock<crate::open_transfers::testing::Hold>,
    #[cfg(all(test, feature = "testing", target_os = "linux"))]
    scanning: std::sync::OnceLock<crate::open_transfers::testing::Hold>,
    #[cfg(all(test, feature = "testing", target_os = "linux"))]
    removing: std::sync::OnceLock<crate::open_transfers::testing::Hold>,

    root: Mutex<Option<PathBuf>>,
    reviews: Mutex<HashMap<Uuid, clear::Reviewed>>,
    // Only failed saves of an uncertain text edit need this local guard.
    // The digest covers the entire previous record, including older grants.
    uncertain_edits: Mutex<HashMap<Uuid, [u8; 32]>>,
    publication: Mutex<publication::Connections>,
    /// The turn each draft's operations take.
    turns: Mutex<HashMap<Uuid, Arc<tokio::sync::Mutex<()>>>>,
    /// When this process first sent or repeated each kept request.
    armed: Mutex<HashMap<String, Instant>>,
    /// How many times a freeing of other accounts' drafts freed something, so that a creation that
    /// was refused while another creation's freeing ran knows a place may be free.
    places_freed: std::sync::atomic::AtomicU64,
    /// A suite's hold on the freeing of other accounts' drafts, after it has collected their entries.
    #[cfg(feature = "testing")]
    collected: Mutex<Option<Arc<crate::open_transfers::testing::Hold>>>,
}

impl std::fmt::Debug for Drafts {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Drafts").finish_non_exhaustive()
    }
}

/// The entry's name: a draft of another account of the same host is another entry, so one account
/// never reads or extends the draft another left.
fn key_of(paired: &Paired, session_id: SessionId) -> Uuid {
    key_from(
        paired.environment_id,
        paired.device_id,
        session_id,
        &paired.account_id().unwrap_or_default(),
    )
}

/// The name of the entry `file` is kept under: the one it was made under, which the file records.
fn key_of_file(file: &DraftFile) -> Uuid {
    key_from(
        file.environment_id,
        file.device_id,
        file.session_id,
        file.account.as_deref().unwrap_or_default(),
    )
}

fn key_from(
    environment_id: EnvironmentId,
    device_id: DeviceId,
    session_id: SessionId,
    account: &str,
) -> Uuid {
    let text = format!("{environment_id}|{device_id}|{session_id}|{account}");
    let digest = kr_cbor::sha256(text.as_bytes());
    let mut bytes = [0_u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    Uuid::from_bytes(bytes)
}

/// What the host's answer to a `draft.discard` means for the entry kept for the draft.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Ended {
    /// The host holds no such draft or session. A step that no person's Clear made ends the
    /// entry; a person's Clear reports the refusal.
    Gone,
    /// An explicit mismatch always needs another review.
    Conflict,
    /// The host does not list the method: it is of an earlier build.
    OlderHost,
    /// Anything else: the draft may still stand.
    Failed,
}

fn discard_outcome(error: &ClientError) -> Ended {
    if error.code() == ErrorCode::DraftConflict {
        Ended::Conflict
    } else if gone(error) {
        Ended::Gone
    } else if host_cannot_discard(error) {
        Ended::OlderHost
    } else {
        Ended::Failed
    }
}

/// Whether the host refused a draft creation for the device's count of open drafts. The host gives
/// that refusal the code of a quota and words that name the bound; a draft that is too large has
/// the same code and other words, and no discard of another account's draft could help it.
fn is_the_count_refusal(error: &ClientError) -> bool {
    error.code() == ErrorCode::QuotaExceeded
        && host_words(error).is_some_and(|words| words.contains("drafts it may keep open"))
}

/// What a refused create is told as: when the host's own bound on drafts is reached and its build
/// cannot end one, the person is told to update the host. Otherwise nothing is added.
fn at_the_bound(discard_refused: bool, error: &ClientError) -> Option<CommandError> {
    (discard_refused && is_the_count_refusal(error))
        .then(|| CommandError::unsupported(UPDATE_THE_HOST))
}

/// Whether the host answered that the draft or its session is gone: its own words for no such
/// draft or no such session, and the code for a session that ended. No other refusal says so.
fn gone(error: &ClientError) -> bool {
    error.code() == ErrorCode::SessionClosed
        || (error.code() == ErrorCode::InvalidArgument
            && host_words(error).is_some_and(|words| {
                words.starts_with("no draft ") || words.starts_with("no session ")
            }))
}

fn host_cannot_discard(error: &ClientError) -> bool {
    matches!(error, ClientError::Host(refused)
        if refused.message == kr_transport::actor::METHOD_NOT_AVAILABLE)
}

/// What a send or a repeat came to.
fn sent_as(answered: kr_client::Result<Answered>, repeating: bool) -> Sent {
    match answered {
        Ok(settled @ Answered::Result(_)) => Sent::Done(settled),
        Ok(Answered::Receipt(_)) => Sent::Unresolved,
        Err(error @ ClientError::SubmissionUncertain { .. }) => Sent::Uncertain(error),
        Err(error @ ClientError::ConnectionEnded) if repeating => Sent::Uncertain(error),
        Err(error @ ClientError::ConnectionEnded) => Sent::NeverLeft(error),
        Err(error) if error.code() == ErrorCode::OutcomeUnknown => Sent::Uncertain(error),
        Err(
            ClientError::StillAccounting | ClientError::Misdirected { .. } | ClientError::OtherHost,
        ) => Sent::Unresolved,
        Err(error) => Sent::Refused(error),
    }
}

impl Drafts {
    /// Names the folder the entries live in.
    pub fn keep_at(&self, root: PathBuf) {
        *self.root.lock().unwrap_or_else(PoisonError::into_inner) = Some(root);
    }

    fn root(&self) -> Result<PathBuf> {
        self.root
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .ok_or_else(|| {
                CommandError::unavailable("this application has no place to keep a draft")
            })
    }

    fn path(&self, key: Uuid) -> Result<PathBuf> {
        Ok(self.root()?.join(format!("{key}.{EXTENSION}")))
    }

    /// The turn of the operations on one draft: held until the last write of the operation.
    async fn turn(
        &self,
        paired: &Paired,
        session_id: SessionId,
    ) -> tokio::sync::OwnedMutexGuard<()> {
        self.turn_by_key(key_of(paired, session_id)).await
    }

    async fn turn_by_key(&self, key: Uuid) -> tokio::sync::OwnedMutexGuard<()> {
        let lock = {
            let mut turns = self.turns.lock().unwrap_or_else(PoisonError::into_inner);
            Arc::clone(turns.entry(key).or_default())
        };
        lock.lock_owned().await
    }

    /// The turn of the draft when no operation holds it, and none otherwise.
    fn try_turn(
        &self,
        paired: &Paired,
        session_id: SessionId,
    ) -> Option<tokio::sync::OwnedMutexGuard<()>> {
        let lock = {
            let mut turns = self.turns.lock().unwrap_or_else(PoisonError::into_inner);
            Arc::clone(turns.entry(key_of(paired, session_id)).or_default())
        };
        lock.try_lock_owned().ok()
    }

    // Directory scans and direct reads must agree on both the entry and its name.
    fn read_file(path: &Path) -> Read {
        Self::try_read_file(path).unwrap_or_else(|error| {
            tracing::warn!(%error,"could not read a paired draft");
            Read::Other
        })
    }

    /// As [`Self::read_file`], but a read that fails for a reason other than a missing file is the
    /// error itself: a scan that must not mistake a record it could not read for one that is gone
    /// reads through this.
    fn try_read_file(path: &Path) -> std::io::Result<Read> {
        if path.extension().is_none_or(|ext| ext != EXTENSION) {
            return Ok(Read::Other);
        }
        let bytes = match std::fs::read(path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Read::Absent);
            }
            Err(error) => return Err(error),
        };
        let Ok(mut file) = serde_json::from_slice::<DraftFile>(&bytes) else {
            if let Ok(retired) = serde_json::from_slice::<Retired>(&bytes)
                && let Some(key) = retired.key()
                && path.file_stem().and_then(|s| s.to_str()) == Some(key.to_string().as_str())
            {
                return Ok(Read::Retired(Box::new(retired)));
            }
            return Ok(Read::Other);
        };
        // The flag is never written again, so a record read back after a write must not carry it either.
        file.other_files = false;
        if !file.consistent()
            || path
                .file_stem()
                .and_then(|s| s.to_str())
                .is_none_or(|name| name != key_of_file(&file).to_string())
        {
            return Ok(Read::Other);
        }
        Ok(Read::Entry(Box::new(file)))
    }

    fn edit_stamp(file: &DraftFile) -> Result<[u8; 32]> {
        serde_json::to_vec(file)
            .map(|bytes| kr_cbor::sha256(&bytes))
            .map_err(|error| unkept(std::io::Error::other(error)))
    }

    fn edit_unconfirmed(&self, file: &DraftFile) -> bool {
        let stamp = self
            .uncertain_edits
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&key_of_file(file))
            .copied();
        stamp.is_some_and(|old| !Self::edit_stamp(file).is_ok_and(|now| old != now))
    }

    // Persist the invalidation when storage becomes available. Keep the old
    // revision out of the view even if the exact write still cannot finish.
    fn invalidate_edit(&self, paired: &Paired, file: &mut DraftFile) {
        if !self.edit_unconfirmed(file) {
            return;
        }
        let before = file.clone();
        file.revision = None;
        if self.write_main(paired, Some(&before), file).is_ok() {
            let key = key_of_file(&before);
            if let Ok(previous) = Self::edit_stamp(&before) {
                let mut edits = self
                    .uncertain_edits
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                if edits.get(&key) == Some(&previous) {
                    edits.remove(&key);
                }
            }
        }
    }

    /// The entry kept for the session, none when there is none; a file of another layout is refused.
    fn entry(&self, paired: &Paired, session_id: SessionId) -> Result<Option<DraftFile>> {
        Ok(match self.slot(paired, session_id)? {
            Read::Entry(file) => Some(*file),
            _ => None,
        })
    }

    fn slot(&self, paired: &Paired, session_id: SessionId) -> Result<Read> {
        match Self::read_file(&self.path(key_of(paired, session_id))?) {
            Read::Absent => Ok(Read::Absent),
            Read::Retired(proof) if proof.belongs_to(&paired.who(), session_id) => {
                Ok(Read::Retired(proof))
            }
            Read::Entry(mut file)
                if file.session_id == session_id && file.belongs_to(&paired.who()) =>
            {
                self.invalidate_edit(paired, &mut file);
                Ok(Read::Entry(file))
            }
            _ => Err(CommandError::refused(NEWER_DRAFT)),
        }
    }

    // Keep the complete record that preceded this transition. A projected
    // binding list loses information the final comparison must retain.
    fn change(
        &self,
        paired: &Paired,
        file: &mut DraftFile,
        edit: impl FnOnce(&mut DraftFile),
    ) -> Result<()> {
        let mut next = file.clone();
        edit(&mut next);
        self.write_main(paired, Some(file), &next)?;
        *file = next;
        Ok(())
    }

    #[cfg(all(test, feature = "testing", target_os = "linux"))]
    fn write(&self, paired: &Paired, file: &DraftFile) -> Result<()> {
        let before = self.slot(paired, file.session_id)?;
        self.write_slot(paired, before.record(), file)
    }

    // The remote verdict is final. A replacement or a withdrawn link
    // forfeits local cleanup, without changing that verdict.
    fn remove_gone(&self, paired: &Paired, before: &DraftFile) {
        if let Err(error) = self.remove_main(paired, before) {
            tracing::debug!(%error,"could not remove the old paired draft");
        }
    }

    /// When this process first sent or repeated `action`.
    fn arm(&self, action: ActionId) -> Instant {
        *self
            .armed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(action.to_string())
            .or_insert_with(Instant::now)
    }

    fn disarm(&self, action: ActionId) {
        self.armed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&action.to_string());
    }

    fn fresh(&self, paired: &Paired, session_id: SessionId, target: &ActionTarget) -> DraftFile {
        DraftFile {
            version: DRAFT_VERSION,
            environment_id: paired.environment_id,
            device_id: paired.device_id,
            account: paired.account_id(),
            session_id,
            target: target.clone(),
            draft_id: None,
            revision: None,
            create: None,
            discard: None,
            last_unknown_discard: None,
            other_files: false,
            submission: None,
            attachments: Vec::new(),
        }
    }

    /// The draft kept for `session_id`: none when this device keeps none for the session.
    ///
    /// # Errors
    ///
    /// The refusal [`NEWER_DRAFT`] when the entry is there and cannot be read, because it was
    /// written by another release or is damaged: a draft this device may hold is never taken for
    /// none, so the page does not make a second one over it.
    pub fn kept(&self, paired: &Paired, session_id: SessionId) -> Result<KeptView> {
        let none = KeptView {
            discard_pending: false,
            discard_unknown: false,
            submitted_action_id: None,
            submitted_local_id: None,
            made: false,
            draft_id: None,
            revision: None,
            attachments: Vec::new(),
        };
        match self.entry(paired, session_id)? {
            Some(mut file) if file.draft_id.is_some() => {
                file.keep_latest();
                Ok(KeptView {
                    discard_pending: file.discard.is_some(),
                    discard_unknown: file.last_unknown_discard.is_some(),
                    submitted_action_id: file.submitted_action(),
                    submitted_local_id: file.submitted_local_id(),
                    made: true,
                    draft_id: file.draft_id,
                    revision: file.revision,
                    attachments: file.attachments,
                })
            }
            _ => Ok(none),
        }
    }

    /// Whether an entry of `who`'s account on this host holds an attachment that came from the
    /// transfer `transfer_id`.
    #[must_use]
    pub fn holds(&self, who: &Who, transfer_id: kr_protocol::ids::TransferId) -> bool {
        let Ok(root) = self.root() else { return false };
        let Ok(listing) = std::fs::read_dir(&root) else {
            return false;
        };
        listing.flatten().any(|item| {
            let Read::Entry(file) = Self::read_file(&item.path()) else {
                return false;
            };
            file.belongs_to(who)
                && file
                    .attachments
                    .iter()
                    .any(|attachment| attachment.handle.transfer_id == transfer_id)
        })
    }

    /// A paired draft names a session and no application. Its saved files also establish
    /// ownership, so only the requested binding can introduce a transfer.
    fn save_reply(
        &self,
        paired: &Paired,
        file: &mut DraftFile,
        expected: DraftRevision,
        draft: &DraftRecord,
        binding: Option<(&Bind, &DraftAttachment)>,
    ) -> Result<()> {
        let mut after = file.clone();
        Self::apply_reply(paired, &mut after, expected, draft, binding)?;
        self.write_main(paired, Some(file), &after)?;
        *file = after;
        Ok(())
    }

    fn apply_reply(
        paired: &Paired,
        file: &mut DraftFile,
        expected: DraftRevision,
        draft: &DraftRecord,
        binding: Option<(&Bind, &DraftAttachment)>,
    ) -> Result<()> {
        if !file.belongs_to(&paired.who())
            || !file.consistent()
            || Some(draft.draft_id) != file.draft_id
            || draft.environment_id != paired.environment_id
            || draft.session_id.0 != Some(file.session_id)
            || draft.application_instance_id.is_present()
            || draft.device_id.0.is_some_and(|id| id != paired.device_id)
            || draft.state != DraftState::Open
            || file.revision.is_none_or(|known| expected < known)
            || expected.get().checked_add(1) != Some(draft.revision.get())
        {
            return Err(mismatch());
        }
        file.keep_latest();
        if let Some((request, bound)) = binding {
            if bound.handle.transfer_id != request.transfer_id
                || !matches_binding(bound, file.environment_id, file.session_id)
                || bound.insertion_method != request.contribution.insertion_method
                || bound.external_destination != request.contribution.external_destination
                || bound.state != InsertionState::Recorded
                || draft.attachments.last() != Some(bound)
            {
                return Err(mismatch());
            }
            if let Some(index) = file
                .attachments
                .iter()
                .position(|item| item.handle.transfer_id == request.transfer_id)
            {
                if !same_file(&file.attachments[index].handle, &bound.handle) {
                    return Err(mismatch());
                }
                file.attachments.remove(index);
            }
            file.attachments.push(bound.clone());
        }
        if file.attachments.len() != draft.attachments.len() {
            return Err(mismatch());
        }
        for (kept, actual) in file.attachments.iter_mut().zip(&draft.attachments) {
            if !same_file(&kept.handle, &actual.handle)
                || kept.insertion_method != actual.insertion_method
                || kept.external_destination != actual.external_destination
                || !matches_binding(actual, file.environment_id, file.session_id)
            {
                return Err(mismatch());
            }
            kept.state = actual.state;
            kept.upstream_evidence.clone_from(&actual.upstream_evidence);
            kept.failure_detail.clone_from(&actual.failure_detail);
        }
        file.detach_submission();
        file.revision = Some(draft.revision);
        Ok(())
    }

    /// Binds a published upload to the draft kept for the session, making the draft at the first
    /// bind.
    ///
    /// # Errors
    ///
    /// Returns the host's refusal, and [`GONE`] when the host has no such session or draft.
    pub async fn bind(&self, paired: Paired, target: ActionTarget, bind: Bind) -> Result<Bound> {
        let _turn = self.turn(&paired, bind.session_id).await;
        let (mut file, mut exists, retired) = match self.slot(&paired, bind.session_id)? {
            Read::Entry(file) => (*file, true, None),
            Read::Retired(proof) => (
                self.fresh(&paired, bind.session_id, &target),
                false,
                Some(proof),
            ),
            Read::Absent => (self.fresh(&paired, bind.session_id, &target), false, None),
            Read::Other => return Err(changed_draft()),
        };
        if file.create.is_some() {
            self.resolve_create(&paired, &mut file).await?;
        }
        if file.discard.is_some() || (file.draft_id.is_some() && file.revision.is_none()) {
            // A stopped bind can leave earlier files that only the person may discard.
            if file.discard.is_some()
                || file.last_unknown_discard.is_some()
                || !file.attachments.is_empty()
            {
                return Err(CommandError::stated(ErrorCode::DraftConflict, REMOVE_FIRST));
            }
            self.finish_empty(&paired, &mut file).await?;
            file = self.fresh(&paired, bind.session_id, &target);
            exists = false;
        }
        if file.draft_id.is_none() {
            let prior = if exists {
                Read::Entry(Box::new(file.clone()))
            } else {
                retired.map_or(Read::Absent, Read::Retired)
            };
            self.make(&paired, &target, &bind, &mut file, prior).await?;
        }
        // Only a first bind can retry. A revision alone cannot confirm earlier files.
        let previous = file.submission.clone();
        let confirmed = file.revision;
        let mut expected = confirmed;
        for attempt in 0..2 {
            let (Some(draft_id), Some(expected_revision)) = (file.draft_id, expected) else {
                break;
            };
            // A stop or a lost reply leaves the confirmed files at an unknown revision.
            self.change(&paired, &mut file, |next| {
                next.detach_submission();
                next.revision = None;
            })?;
            let asked = paired
                .session
                .mutate(
                    Method::AgentDraftAddAttachment,
                    target.clone(),
                    None,
                    &NoPreconditions {},
                    &AgentDraftAddAttachmentParams {
                        draft_id,
                        expected_revision,
                        transfer_id: bind.transfer_id,
                        contribution: bind.contribution.clone(),
                    },
                    MUTATION_TTL,
                )
                .await;
            match asked {
                Ok(settled) => {
                    let result: AgentDraftAddAttachmentResult = settled.to_typed()?;
                    let mut after = file.clone();
                    after.revision = confirmed;
                    Self::apply_reply(
                        &paired,
                        &mut after,
                        expected_revision,
                        &result.draft,
                        Some((&bind, &result.attachment)),
                    )?;
                    self.write_main(&paired, Some(&file), &after)?;
                    return Ok(Bound {
                        draft_id,
                        revision: result.draft.revision,
                        attachment: result.attachment,
                    });
                }
                Err(error)
                    if !file.attachments.is_empty()
                        && (error.code() == ErrorCode::DraftConflict
                            || matches!(
                                &error,
                                ClientError::SubmissionUncertain { .. }
                                    | ClientError::OutcomeUnknown { .. }
                            )) =>
                {
                    return Err(CommandError::stated(ErrorCode::DraftConflict, REMOVE_FIRST));
                }
                Err(error) if error.code() == ErrorCode::DraftConflict => {
                    let said = host_words(&error).map_or_else(|| error.to_string(), str::to_owned);
                    let Some(revision) = revision_in(&said) else {
                        // A first bind has no confirmed files. The host must also see none.
                        self.finish_empty(&paired, &mut file).await?;
                        return Err(error.into());
                    };
                    if attempt == 0 {
                        let current = clear::authoritative(&paired, &file).await?;
                        if !current.files.is_empty() || current.revision != revision {
                            return Err(CommandError::stated(
                                ErrorCode::DraftConflict,
                                REMOVE_FIRST,
                            ));
                        }
                        expected = Some(current.revision);
                    } else {
                        self.change(&paired, &mut file, |next| next.revision = confirmed)?;
                        return Err(CommandError::unavailable(CHANGED_AGAIN));
                    }
                }
                Err(error) if gone(&error) => {
                    self.remove_gone(&paired, &file);
                    return Err(CommandError::refused(GONE));
                }
                Err(
                    error @ (ClientError::SubmissionUncertain { .. }
                    | ClientError::OutcomeUnknown { .. }),
                ) => {
                    if !paired.session.can_write() {
                        return Err(CommandError::stated(ErrorCode::DraftConflict, REMOVE_FIRST));
                    }
                    // An unseen first binding needs explicit review.
                    self.finish_empty(&paired, &mut file).await?;
                    return Err(error.into());
                }
                // Anything else did not change the draft: its revision is the one it was.
                Err(error) => {
                    self.change(&paired, &mut file, |next| {
                        next.revision = confirmed;
                        next.set_submission(previous.clone());
                    })?;
                    return Err(error.into());
                }
            }
        }
        Err(CommandError::unavailable(CHANGED_AGAIN))
    }

    /// Set text only on the displayed revision. The previous press cannot confirm a later edit.
    ///
    /// # Errors
    ///
    /// A stale press returns a draft conflict. A lost answer leaves the files with an unknown revision.
    pub async fn set_text(
        &self,
        paired: Paired,
        target: ActionTarget,
        session_id: SessionId,
        text: String,
        shown: ShownDraft,
    ) -> Result<Updated> {
        let _turn = self.turn(&paired, session_id).await;
        let mut file = self
            .entry(&paired, session_id)?
            .ok_or_else(|| CommandError::stated(ErrorCode::DraftConflict, NO_DRAFT))?;
        if target.environment_id != paired.environment_id
            || target.session_id.0 != Some(session_id)
            || !shown.confirmed(&mut file.clone())
        {
            return Err(changed_draft());
        }
        let draft_id = shown.draft_id;
        let expected_revision = shown.revision_for(draft_id)?;
        // A cancelled edit can have reached the host. Detach the copy before the write.
        let original = Self::edit_stamp(&file)?;
        let marked = file.submitted_action().map(|_| file.clone());
        if marked.is_some() {
            self.change(&paired, &mut file, |next| {
                next.detach_submission();
                next.revision = None;
            })?;
        }
        let asked = paired
            .session
            .mutate(
                Method::DraftUpdate,
                target,
                None,
                &NoPreconditions {},
                &DraftUpdateParams {
                    draft_id,
                    expected_revision,
                    text: text.clone(),
                },
                MUTATION_TTL,
            )
            .await;
        match asked {
            Ok(settled) => {
                let result: DraftUpdateResult = settled.to_typed()?;
                if result.draft.text != text {
                    return Err(mismatch());
                }
                if let Some(mut after) = marked {
                    after.detach_submission();
                    Self::apply_reply(&paired, &mut after, expected_revision, &result.draft, None)?;
                    self.write_main(&paired, Some(&file), &after)?;
                } else {
                    self.save_reply(&paired, &mut file, expected_revision, &result.draft, None)?;
                }
                Ok(Updated {
                    draft_id,
                    revision: result.draft.revision,
                    text: result.draft.text,
                })
            }
            Err(ClientError::Host(error)) if error.code == ErrorCode::DraftConflict => {
                self.change(&paired, &mut file, |next| next.revision = None)?;
                Err(changed_draft())
            }
            Err(error) if gone(&error) => {
                self.remove_gone(&paired, &file);
                Err(CommandError::refused(GONE_FOR_TEXT))
            }
            Err(
                error @ (ClientError::SubmissionUncertain { .. }
                | ClientError::OutcomeUnknown { .. }),
            ) => {
                // A marked edit already invalidated its revision before dispatch.
                // If another writer replaced our entry, its copy stays and the
                // host's answer to this edit is still unknown.
                if file.revision.is_some()
                    && let Err(local) = self.change(&paired, &mut file, |next| next.revision = None)
                    && local.code != ErrorCode::DraftConflict
                {
                    if self.may_publish(&paired) {
                        self.uncertain_edits
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .insert(key_of_file(&file), original);
                    }
                    tracing::warn!(
                        "could not save the unknown revision after an uncertain draft edit"
                    );
                }
                Err(error.into())
            }
            Err(error) => {
                if let Some(original) = marked {
                    self.write_main(&paired, Some(&file), &original)?;
                }
                Err(error.into())
            }
        }
    }

    /// Makes the draft: the request is composed once and kept whole before it is sent, and kept until
    /// the host answers it, so that a lost answer is asked again exactly and the host's record
    /// answers it.
    async fn make(
        &self,
        paired: &Paired,
        target: &ActionTarget,
        bind: &Bind,
        file: &mut DraftFile,
        mut before: Read,
    ) -> Result<()> {
        let freed_before = self.places_freed.load(std::sync::atomic::Ordering::Acquire);
        let mut asked_for_places = false;
        loop {
            let composed = paired
                .session
                .compose(
                    Method::DraftCreate,
                    ActionId::new(kr_ipc::new_uuid()),
                    target.clone(),
                    None,
                    &NoPreconditions {},
                    &DraftCreateParams {
                        environment_id: paired.environment_id,
                        device_id: Nullable::null(),
                        session_id: Nullable::some(bind.session_id),
                        application_instance_id: Nullable::null(),
                        text: bind.text.clone(),
                    },
                    MUTATION_TTL,
                )
                .await?;
            file.target = target.clone();
            file.create = Some(KeptRequest::of(&composed)?);
            self.write_slot(paired, before.record(), file)?;
            let action = composed.action_id();
            self.arm(action);
            return match sent_as(paired.session.send(&composed).await, false) {
                Sent::Done(settled) => self.made(paired, file, action, &settled).await,
                Sent::Refused(error) => {
                    // Retain the exact pending request through the final comparison.
                    paired.session.settle(action).await;
                    if gone(&error) {
                        self.remove_gone(paired, file);
                        return Err(CommandError::refused(GONE));
                    }
                    // The host counts open drafts for every account of this device, and an account
                    // cannot see the drafts another left. Free only entries with no confirmed
                    // attachments and retry once. A place another creation freed
                    // meanwhile may be available to this one.
                    if is_the_count_refusal(&error)
                        && !asked_for_places
                        && (self.free_places(paired).await
                            || self.places_freed.load(std::sync::atomic::Ordering::Acquire)
                                != freed_before)
                    {
                        asked_for_places = true;
                        before = Read::Entry(Box::new(file.clone()));
                        continue;
                    }
                    self.change(paired, file, |next| next.create = None)?;
                    let flag = !paired.session.transport().supports_draft_clear();
                    Err(at_the_bound(flag, &error).unwrap_or_else(|| error.into()))
                }
                Sent::NeverLeft(error) => {
                    paired.session.settle(action).await;
                    self.change(paired, file, |next| next.create = None)?;
                    Err(error.into())
                }
                Sent::Uncertain(error) => Err(error.into()),
                Sent::Unresolved => Err(CommandError::unavailable(CREATE_PENDING)),
            };
        }
    }

    /// Returns whether the desk freed a place after the host refused a new draft at the
    /// device's limit. The connection must support checked discard. Recheck each other
    /// account's draft under its own turn. Skip busy drafts, pending creations or discards,
    /// and any draft with attachments or an unknown revision.
    async fn free_places(&self, paired: &Paired) -> bool {
        if !paired.session.transport().supports_draft_clear() {
            return false;
        }
        let Ok(root) = self.root() else {
            return false;
        };
        let Ok(listing) = std::fs::read_dir(&root) else {
            return false;
        };
        let mut others = Vec::new();
        for item in listing.flatten() {
            let Read::Entry(file) = Self::read_file(&item.path()) else {
                continue;
            };
            if file.environment_id != paired.environment_id
                || file.device_id != paired.device_id
                || file.account == paired.account_id()
                || file.draft_id.is_none()
                || file.create.is_some()
            {
                continue;
            }
            let account = match &file.account {
                Some(text) => match AccountMark::from_hex(text) {
                    Some(mark) => Some(mark),
                    None => continue,
                },
                None => None,
            };
            others.push((
                Paired {
                    account,
                    ..paired.clone()
                },
                file,
            ));
        }
        #[cfg(feature = "testing")]
        self.hold_after_collecting();
        let mut freed = false;
        for (theirs, scanned) in others {
            let session_id = scanned.session_id;
            let Some(_turn) = self.try_turn(&theirs, session_id) else {
                continue;
            };
            let Ok(Some(mut file)) = self.entry(&theirs, session_id) else {
                continue;
            };
            // A bind can finish after the scan. Check the files under the draft's turn.
            if file != *scanned
                || file.draft_id.is_none()
                || file.create.is_some()
                || !file.attachments.is_empty()
            {
                continue;
            }
            // The storage is the draft's own account's: `theirs` names it, and carries the
            // connection in force.
            if file.discard.is_none()
                && file.last_unknown_discard.is_none()
                && file.revision.is_some()
                && matches!(
                    self.discard_once(&theirs, &mut file, None).await,
                    Ok(Step::Ended)
                )
            {
                freed = true;
            }
        }
        if freed {
            self.places_freed
                .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        }
        freed
    }

    /// The host's answer to the creation is kept, and the action leaves the client's book.
    async fn made(
        &self,
        paired: &Paired,
        file: &mut DraftFile,
        action: ActionId,
        settled: &Answered,
    ) -> Result<()> {
        let created: DraftCreateResult = settled.to_typed()?;
        self.change(paired, file, |next| {
            next.draft_id = Some(created.draft.draft_id);
            next.revision = Some(created.draft.revision);
            next.create = None;
        })?;
        paired.session.settle(action).await;
        Ok(())
    }

    /// Asks the host again, exactly, about the creation whose answer was lost. It ends with the
    /// draft made, or with the creation known not to have happened, or with an error that leaves it
    /// kept.
    async fn resolve_create(&self, paired: &Paired, file: &mut DraftFile) -> Result<()> {
        let Some(kept) = file.create.clone() else {
            return Ok(());
        };
        let composed = kept.composed()?;
        let action = kept.action_id;
        let armed = self.arm(action);
        let began = Instant::now();
        match sent_as(paired.session.repeat(&composed).await, true) {
            Sent::Done(settled) => self.made(paired, file, action, &settled).await,
            // A refusal for the window of another connection is the host having no record; it
            // counts only once the window and a margin have passed since this process first asked.
            Sent::Refused(error)
                if error.code() == ErrorCode::PermissionDenied
                    && began.duration_since(armed) >= kept.bound() =>
            {
                self.change(paired, file, |next| next.create = None)?;
                paired.session.settle(action).await;
                Ok(())
            }
            Sent::Refused(_) => {
                paired.session.settle(action).await;
                Err(CommandError::unavailable(CREATE_PENDING))
            }
            Sent::NeverLeft(_) | Sent::Uncertain(_) | Sent::Unresolved => {
                Err(CommandError::unavailable(CREATE_PENDING))
            }
        }
    }

    /// Automatic recovery may release an empty slot. A pending Clear is resolved
    /// only by its owner's screen. A stopped bind can already have reached the host.
    async fn finish_empty(&self, paired: &Paired, file: &mut DraftFile) -> Result<()> {
        if file.draft_id.is_none()
            || file.create.is_some()
            || file.discard.is_some()
            || !file.attachments.is_empty()
        {
            return Err(changed_draft());
        }
        match self.discard_once(paired, file, None).await? {
            Step::Ended => Ok(()),
            Step::Review => Err(changed_draft()),
            Step::Check(_) => Err(pending_discard()),
        }
    }

    fn unchanged(&self, paired: &Paired, file: &DraftFile) -> Result<()> {
        if self.entry(paired, file.session_id)?.as_ref() != Some(file) {
            return Err(changed_draft());
        }
        Ok(())
    }

    async fn discard_once(
        &self,
        paired: &Paired,
        file: &mut DraftFile,
        press: Option<(&Visit<'_>, &ShownDraft)>,
    ) -> Result<Step> {
        use kr_protocol::transfer::DraftDiscardResult;
        clear::require_clear(paired)?;
        let draft_id = file.draft_id.ok_or_else(changed_draft)?;
        let kept = file.discard.clone();
        let composed = if let Some(request) = &kept {
            // Resolution only. The original window, parameters and digest are immutable.
            if press.is_none() {
                return Err(CommandError::new(
                    ErrorCode::OutcomeUnknown,
                    DISCARD_PENDING,
                ));
            }
            request.for_discard(file)?
        } else {
            let params = match press {
                Some((_, shown)) => shown.params()?,
                None if file.attachments.is_empty() => {
                    let revision = match file.revision {
                        Some(known) => known,
                        None => {
                            // Only the owning account can recover a stopped first bind here.
                            // Carry the read revision as well as [] across the transaction.
                            let host = clear::authoritative(paired, file).await?;
                            if !host.files.is_empty() {
                                return Err(CommandError::stated(
                                    ErrorCode::DraftConflict,
                                    REMOVE_FIRST,
                                ));
                            }
                            host.revision
                        }
                    };
                    DraftDiscardParams {
                        draft_id,
                        expected_transfer_ids: Some(Vec::new()),
                        expected_revision: Some(revision),
                    }
                }
                None => return Err(changed_draft()),
            };
            paired
                .session
                .compose(
                    Method::DraftDiscard,
                    ActionId::new(kr_ipc::new_uuid()),
                    file.target.clone(),
                    None,
                    &NoPreconditions {},
                    &params,
                    MUTATION_TTL,
                )
                .await?
        };
        if let Some((visit, shown)) = press {
            visit.current().await?;
            if kept.is_none() {
                self.checked_entry(visit, shown, false)?;
            }
        }
        self.unchanged(paired, file)?;
        if kept.is_none() {
            let pending = KeptRequest::of(&composed)?;
            // A pending Clear blocks the prompt. A refusal must leave the
            // original submission available for its own receipt, even after restart.
            self.change(paired, file, |next| next.discard = Some(pending))?;
        }
        let _screen = if let Some((visit, _)) = press {
            match visit.check_link() {
                Ok(screen) => Some(screen),
                Err(error) => {
                    if kept.is_none() {
                        self.unchanged(paired, file)?;
                        self.change(paired, file, |next| next.discard = None)?;
                    }
                    return Err(error);
                }
            }
        } else {
            None
        };
        let action = composed.action_id();
        let armed = self.arm(action);
        let began = Instant::now();
        let answer = if kept.is_some() {
            paired.session.repeat(&composed).await
        } else {
            paired.session.send(&composed).await
        };
        // The durable frame owns recovery. A host answer releases this session's
        // accounting slot even if the screen disappears or the next file write fails.
        // Local refusals such as StillAccounting never own another caller's slot.
        if matches!(&answer, Ok(_) | Err(ClientError::Host(_)))
            || matches!(&answer,Err(ClientError::OutcomeUnknown{action_id,..})if *action_id==action)
        {
            paired.session.settle(action).await;
        }
        if let Some((visit, _)) = press {
            visit.current().await?;
        }
        self.unchanged(paired, file)?;
        let response = match answer {
            Err(ClientError::OutcomeUnknown { action_id, error })
                if action_id == action
                    && error.code == ErrorCode::OutcomeUnknown
                    && kept
                        .as_ref()
                        .is_some_and(|k| began.duration_since(armed) >= k.bound()) =>
            {
                // Only a real lookup on another connection can reach this branch.
                let actor = kr_transport::listener::device_principal(&paired.device_id);
                let payload_digest =
                    kr_protocol::digest::mutation_digest(composed.request(), &actor)
                        .map_err(|_| mismatch())?;
                return Ok(Step::Check(DraftReadCondition {
                    action_id: action,
                    payload_digest,
                }));
            }
            Ok(Answered::Receipt(receipt)) => {
                use kr_protocol::receipt::ReceiptState;
                let request = composed.request();
                let actor = kr_transport::listener::device_principal(&paired.device_id);
                if receipt.action_id != action
                    || receipt.actor_id != actor
                    || receipt.method != request.method
                    || receipt.method_version != request.method_version
                    || kr_protocol::digest::mutation_digest(request, &actor).ok()
                        != Some(receipt.payload_digest)
                {
                    return Err(mismatch());
                }
                match receipt.state {
                    ReceiptState::Applied => Ok(Step::Ended),
                    ReceiptState::Refused | ReceiptState::Rejected => Ok(Step::Review),
                    _ => {
                        return Err(CommandError::new(
                            ErrorCode::OutcomeUnknown,
                            DISCARD_PENDING,
                        ));
                    }
                }
            }
            other => match sent_as(other, kept.is_some()) {
                Sent::Done(value) => {
                    let result: DraftDiscardResult = value.to_typed()?;
                    if result.draft_id != draft_id {
                        return Err(mismatch());
                    }
                    Ok(Step::Ended)
                }
                Sent::Refused(error) => {
                    match discard_outcome(&error) {
                        Ended::Conflict => Ok(Step::Review),
                        Ended::Gone if press.is_none() => Ok(Step::Ended),
                        Ended::OlderHost => {
                            if kept.is_some() {
                                return Err(CommandError::unsupported(UPDATE_THE_HOST));
                            }
                            Err(CommandError::unsupported(UPDATE_THE_HOST))
                        }
                        _ if kept.is_some()
                            && (error.code() == ErrorCode::PermissionDenied
                                || error.code() == ErrorCode::UnsupportedCapability) =>
                        {
                            // Another connection cannot admit the old window. Do not make a
                            // new action, even after the window and margin have elapsed.
                            if kept
                                .as_ref()
                                .is_some_and(|k| began.duration_since(armed) < k.bound())
                            {
                                return Err(pending_discard());
                            }
                            Ok(Step::Review)
                        }
                        _ => Err(error.into()),
                    }
                }
                Sent::NeverLeft(error) => Err(error.into()),
                Sent::Uncertain(_) | Sent::Unresolved => {
                    return Err(CommandError::new(
                        ErrorCode::OutcomeUnknown,
                        DISCARD_PENDING,
                    ));
                }
            },
        };
        // An error looking up an older operation cannot erase its evidence.
        if kept.is_some() && response.is_err() {
            return response;
        }
        if matches!(response, Ok(Step::Ended)) {
            self.remove_main(paired, file)?;
        } else {
            self.change(paired, file, |next| next.discard = None)?;
        }
        self.disarm(action);
        response
    }

    /// Reads the listed sessions and releases only empty slots for unlisted ones. `in_force`
    /// says whether `paired` is still the pairing this device holds with the host.
    pub async fn sweep_after_reach(&self, paired: Paired, in_force: &(dyn Fn() -> bool + Sync)) {
        #[cfg(feature = "testing")]
        let mut ended = crate::open_transfers::testing::SweepNote {
            device: paired.device_id.get(),
            link: paired.link,
            read_failed: false,
        };
        let listed: kr_protocol::session::SessionListResult = match paired
            .session
            .read(
                Method::SessionList,
                &kr_protocol::session::SessionListParams {
                    environment_id: Nullable::null(),
                    include_closed: false,
                },
            )
            .await
        {
            Ok(listed) => listed,
            Err(_) => {
                #[cfg(feature = "testing")]
                {
                    ended.read_failed = true;
                }
                return;
            }
        };
        let ids: Vec<SessionId> = listed
            .sessions
            .iter()
            .map(|summary| summary.session_id)
            .collect();
        self.sweep(paired, &ids, in_force).await;
    }

    /// An unlisted session can still have confirmed or unseen files. Preserve them.
    /// Leave pending requests for the account and opening that can resolve them.
    ///
    /// A draft of another device is dropped only while `in_force` says that `paired` is still the
    /// pairing this device holds with the host: a pairing that has been replaced since the reach
    /// owes the newer pairing's drafts nothing. It is asked at the removal, under the draft's turn,
    /// after the file is read again.
    pub async fn sweep(
        &self,
        paired: Paired,
        listed: &[SessionId],
        in_force: &(dyn Fn() -> bool + Sync),
    ) {
        #[cfg(feature = "testing")]
        crate::open_transfers::testing::gate(
            paired.device_id.get(),
            crate::open_transfers::testing::Awaited::Sweeping,
        )
        .await;
        let Ok(root) = self.root() else { return };
        let Ok(listing) = std::fs::read_dir(&root) else {
            return;
        };
        for item in listing.flatten() {
            let path = item.path();
            let Read::Entry(file) = Self::read_file(&path) else {
                continue;
            };
            if file.environment_id != paired.environment_id {
                continue;
            }
            if file.device_id != paired.device_id {
                // Kept for a pairing that is not the one in force. The listing is old by now: under
                // the draft's turn the file is read again, and it goes only if it is still another
                // device's of this environment and this pairing is still the one in force.
                let _turn = self.turn_by_key(key_of_file(&file)).await;
                if let Read::Entry(again) = Self::read_file(&path)
                    && again == file
                    && again.environment_id == paired.environment_id
                    && again.device_id != paired.device_id
                    && in_force()
                    && self.may_publish(&paired)
                {
                    let _ = self.remove_foreign(&paired, &again);
                }
                continue;
            }
            if file.account != paired.account_id() {
                // Another account's: hidden, left as it is, and found again when its account reaches
                // the host.
                continue;
            }
            if listed.contains(&file.session_id) {
                continue;
            }
            let _turn = self.turn(&paired, file.session_id).await;
            // Read again under the turn: another operation may have changed it meanwhile.
            if in_force()
                && self.may_publish(&paired)
                && let Ok(Some(mut current)) = self.entry(&paired, file.session_id)
                && current == *file
                && file.attachments.is_empty()
                && file.discard.is_none()
                && file.last_unknown_discard.is_none()
                && file.create.is_none()
                && file.draft_id.is_some()
                && file.revision.is_some()
            {
                let _ = self.discard_once(&paired, &mut current, None).await;
            }
        }
    }
}

fn mismatch() -> CommandError {
    CommandError::invalid("the host's reply does not match this draft")
}

fn unkept(error: std::io::Error) -> CommandError {
    CommandError::local_failure(format!("this device could not keep the draft: {error}"))
}

/// What a suite keeps in the folder to stand for a draft that an earlier process left.
#[cfg(feature = "testing")]
impl Drafts {
    /// Stops every freeing of other accounts' drafts after it has collected their entries and before
    /// it takes the first turn, until the returned hold is released, and counts each that comes.
    pub fn hold_after_collecting_for_test(&self) -> Arc<crate::open_transfers::testing::Hold> {
        let hold = Arc::new(crate::open_transfers::testing::Hold::default());
        *self
            .collected
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(Arc::clone(&hold));
        hold
    }

    fn hold_after_collecting(&self) {
        let hold = self
            .collected
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if let Some(hold) = hold {
            hold.arrive(true);
        }
    }

    // Seed an earlier process's record without granting any connection permission.
    fn seed(&self, file: &DraftFile) {
        assert!(file.consistent());
        let path = self.path(key_of_file(file)).expect("the draft path");
        // Replacing a known record exercises the same final comparison as a
        // second application. Only the initial historical bytes are seeded.
        if let Read::Entry(original) = Self::read_file(&path) {
            self.replace_exact(&original, file, || true)
                .expect("the fixture still owns this copy");
            return;
        }
        std::fs::create_dir_all(path.parent().expect("the draft folder")).expect("the folder");
        crate::drafts::publish(
            &path,
            &serde_json::to_vec(file).expect("the record"),
            || Ok(()),
        )
        .expect("the entry is kept");
    }

    /// Keeps an entry for the draft of `session_id`, as an earlier process left it.
    ///
    /// # Panics
    ///
    /// Panics when the entry cannot be written.
    pub fn keep_for_test(
        &self,
        paired: &Paired,
        session_id: SessionId,
        target: &ActionTarget,
        draft_id: Option<DraftId>,
        revision: Option<DraftRevision>,
    ) {
        let mut file = self.fresh(paired, session_id, target);
        file.draft_id = draft_id;
        file.revision = revision;
        self.seed(&file);
    }

    /// Keeps an entry whose `draft.create` went out as `composed` and whose answer was lost.
    ///
    /// # Panics
    ///
    /// Panics when the entry cannot be written.
    pub fn keep_create_for_test(
        &self,
        paired: &Paired,
        session_id: SessionId,
        target: &ActionTarget,
        composed: &ComposedMutation,
    ) {
        let mut file = self.fresh(paired, session_id, target);
        file.create = Some(KeptRequest::of(composed).expect("the request encodes"));
        self.seed(&file);
    }

    /// Makes this process's first send of `action` `age` ago, so that a case reaches the end of the
    /// wait for a lost answer without waiting for it.
    ///
    /// # Panics
    ///
    /// Panics when the clock has not run for as long as `age`.
    pub fn armed_ago_for_test(&self, action: ActionId, age: Duration) {
        let then = Instant::now()
            .checked_sub(age)
            .expect("the clock has run for that long");
        self.armed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(action.to_string(), then);
    }

    /// Keeps the entry of a made draft whose `draft.discard` went out as `composed` and whose answer
    /// was lost.
    ///
    /// # Panics
    ///
    /// Panics when the entry cannot be written.
    pub fn keep_discard_for_test(
        &self,
        paired: &Paired,
        session_id: SessionId,
        target: &ActionTarget,
        draft_id: DraftId,
        revision: DraftRevision,
        composed: &ComposedMutation,
    ) {
        let mut file = self.fresh(paired, session_id, target);
        file.draft_id = Some(draft_id);
        file.revision = Some(revision);
        file.discard = Some(KeptRequest::of(composed).expect("the request encodes"));
        self.seed(&file);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kr_protocol::error::ProtocolError;

    fn refused(code: ErrorCode, message: &str) -> ClientError {
        ClientError::Host(ProtocolError::new(code, message))
    }

    /// KR-REQ-23.41: only the host's refusal of a creation for the device's count of open drafts
    /// frees another account's drafts: a draft that is too large has the same code and other words.
    #[test]
    fn only_the_count_refusal_of_a_creation_frees_other_accounts_drafts() {
        assert!(is_the_count_refusal(&refused(
            ErrorCode::QuotaExceeded,
            "this device holds 64 of the 64 drafts it may keep open: end a draft it no longer uses"
        )));
        assert!(!is_the_count_refusal(&refused(
            ErrorCode::QuotaExceeded,
            "this draft is larger than a result may be"
        )));
        assert!(!is_the_count_refusal(&refused(
            ErrorCode::ResourceUnavailable,
            "this device holds 64 of the 64 drafts it may keep open"
        )));
    }

    /// KR-REQ-23.41: a refusal distinguishes a missing draft from a conflict.
    #[test]
    fn a_refusal_of_a_discard_is_read_as_ended_older_or_failed() {
        let older = refused(
            ErrorCode::PermissionDenied,
            kr_transport::actor::METHOD_NOT_AVAILABLE,
        );
        assert_eq!(discard_outcome(&older), Ended::OlderHost);
        assert_eq!(
            discard_outcome(&refused(ErrorCode::InvalidArgument, "no draft 7")),
            Ended::Gone
        );
        assert_eq!(
            discard_outcome(&refused(ErrorCode::DraftConflict, "the draft was sent")),
            Ended::Conflict
        );
        assert_eq!(
            discard_outcome(&refused(ErrorCode::PermissionDenied, "not yours")),
            Ended::Failed
        );
    }

    /// KR-REQ-23.41: the approved sentence is told only when an earlier-build host's bound on drafts
    /// is reached, and not for any other refusal.
    #[test]
    fn update_the_host_is_told_only_at_the_bound_of_a_host_that_cannot_end_a_draft() {
        let bound = refused(
            ErrorCode::QuotaExceeded,
            "this device holds 64 of the 64 drafts it may keep open: end a draft it no longer uses",
        );
        let told = at_the_bound(true, &bound).expect("told at the bound");
        assert_eq!(told.message, UPDATE_THE_HOST);
        assert!(
            at_the_bound(false, &bound).is_none(),
            "a host that can end drafts"
        );
        assert!(
            at_the_bound(true, &refused(ErrorCode::InvalidArgument, "x")).is_none(),
            "no other refusal"
        );
        assert!(
            at_the_bound(
                true,
                &refused(
                    ErrorCode::QuotaExceeded,
                    "this draft is larger than a result may be"
                )
            )
            .is_none(),
            "a draft that is too large is not the bound, and ending another draft would not help it"
        );
    }
}

#[cfg(all(test, feature = "testing", target_os = "linux"))]
mod stored_environments {
    use super::*;
    use kr_protocol::ids::SessionEpoch;
    use kr_protocol::transfer::InsertionMethod;

    // The generator inserts the pinned a_handle helper from tests/drafts.rs.
    fn a_handle(index: u8, name: &str) -> kr_protocol::transfer::AttachmentHandle {
        use kr_protocol::ids::{EnvironmentId, TransferId};
        use kr_protocol::scalars::{Digest256, Nullable, TimestampMs, U64, Uuid};

        kr_protocol::transfer::AttachmentHandle {
            environment_id: EnvironmentId::new(Uuid::from_bytes([1; 16])),
            transfer_id: TransferId::new(Uuid::from_bytes([index + 10; 16])),
            session_id: Nullable::null(),
            byte_len: U64::new(4096),
            content_digest: Digest256::from_bytes([3; 32]),
            declared_media_type: "image/png".to_owned(),
            original_file_name: name.to_owned(),
            preview: Nullable::null(),
            presented_as_image: true,
            published_at_ms: TimestampMs::new(10),
            expires_at_ms: TimestampMs::new(20),
            submitted: false,
        }
    }

    fn check(layout: &str, index: usize) {
        let (connection, _, _) = crate::contact::tests::connection_of_an_account(14);
        let paired = Paired {
            device_id: DeviceId::new(Uuid::from_bytes([2; 16])),
            environment_id: connection.environment_id(),
            account: None,
            session: connection.session(),
            link: 1,
        };
        let session = SessionId::new(Uuid::from_bytes([3; 16]));
        let draft = DraftId::new(Uuid::from_bytes([4; 16]));
        let other = EnvironmentId::new(Uuid::from_bytes([5; 16]));
        assert_ne!(paired.environment_id, other);
        let target = ActionTarget {
            session_id: Nullable::some(session),
            session_epoch: Nullable::some(SessionEpoch::V1),
            ..ActionTarget::environment(paired.environment_id)
        };
        let attachment = |n, name| {
            let mut handle = a_handle(n, name);
            handle.environment_id = paired.environment_id;
            handle.session_id = Nullable::some(session);
            DraftAttachment {
                handle,
                insertion_method: InsertionMethod::TypedSubmission,
                state: InsertionState::Recorded,
                upstream_evidence: Nullable::null(),
                failure_detail: Nullable::null(),
                read_grant: Nullable::null(),
                external_destination: Nullable::null(),
            }
        };
        let a = attachment(1, "A.png");
        let b = attachment(2, "B.png");
        let mut latest = a.clone();
        latest.external_destination = Nullable::some("Project archive".to_owned());
        let (items, shown, revision) = match layout {
            "A" => (vec![a.clone()], vec![a], DraftRevision::new(2)),
            "AB" => (
                vec![a.clone(), b.clone()],
                vec![a, b],
                DraftRevision::new(3),
            ),
            "ABA" => (
                vec![a, b.clone(), latest.clone()],
                vec![b, latest],
                DraftRevision::new(4),
            ),
            _ => unreachable!(),
        };
        let root = tempfile::tempdir().expect("private fixture");
        let open = |name: &str| {
            let drafts = Drafts::default();
            drafts.keep_at(root.path().join(name));
            drafts
        };
        let original = open("original");
        original.admit_fixture(&paired);
        original.keep_for_test(&paired, session, &target, Some(draft), Some(revision));
        let key = key_of(&paired, session);
        let path = original.path(key).unwrap();
        let mut file: DraftFile = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        file.attachments = items;
        original.write(&paired, &file).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        let valid = || {
            let view = open("original")
                .kept(&paired, session)
                .expect("valid record");
            assert!(view.made);
            assert_eq!(view.draft_id, Some(draft));
            assert_eq!(view.revision, Some(revision));
            assert_eq!(view.attachments, shown);
            assert_eq!(std::fs::read(&path).unwrap(), bytes);
        };
        valid();

        // Change one handle in a separate copy. Neither read may alter either file.
        let mut copy = file.clone();
        copy.attachments[index].handle.environment_id = other;
        let altered = serde_json::to_vec(&copy).unwrap();
        assert_ne!(altered, bytes);
        copy.attachments[index].handle.environment_id = paired.environment_id;
        assert_eq!(serde_json::to_vec(&copy).unwrap(), bytes);
        let entries = root.path().join("copy");
        std::fs::create_dir(&entries).unwrap();
        let second_path = open("copy").path(key).unwrap();
        std::fs::write(&second_path, &altered).unwrap();
        let mut rejected = 0;
        for _ in 0..2 {
            let result = open("copy").kept(&paired, session);
            assert_eq!(std::fs::read(&second_path).unwrap(), altered);
            valid();
            match result {
                Err(error) => {
                    assert_eq!(error.message, NEWER_DRAFT);
                    rejected += 1;
                }
                Ok(view) => {
                    assert!(view.made);
                    assert_eq!(view.draft_id, Some(draft));
                    assert_eq!(view.revision, Some(revision));
                    let mut expected = shown.clone();
                    let transfer = file.attachments[index].handle.transfer_id;
                    let changed = expected
                        .iter_mut()
                        .find(|e| e.handle.transfer_id == transfer)
                        .unwrap();
                    changed.handle.environment_id = other;
                    assert_eq!(view.attachments, expected);
                }
            }
        }
        println!(
            "G71_RECORD layout={layout} index={index} rejected={rejected} reads=2 valid=3 unchanged=both"
        );
        assert_eq!(rejected, 2, "G71_RECORD inconsistent environment accepted");
    }

    // A test build wrote `otherFiles`. A record read back after a write must not carry it, or the
    // record in memory that the write came from would differ from the one on disk.
    // The fixture's connection starts a session, which needs a runtime.
    #[tokio::test]
    async fn an_older_record_with_the_removed_flag_is_read_without_it() {
        let (connection, _, _) = crate::contact::tests::connection_of_an_account(14);
        let paired = Paired {
            device_id: DeviceId::new(Uuid::from_bytes([2; 16])),
            environment_id: connection.environment_id(),
            account: None,
            session: connection.session(),
            link: 1,
        };
        let session = SessionId::new(Uuid::from_bytes([3; 16]));
        let target = ActionTarget {
            session_id: Nullable::some(session),
            session_epoch: Nullable::some(SessionEpoch::V1),
            ..ActionTarget::environment(paired.environment_id)
        };
        let root = tempfile::tempdir().expect("private fixture");
        let drafts = Drafts::default();
        drafts.keep_at(root.path().join("original"));
        drafts.admit_fixture(&paired);
        drafts.keep_for_test(
            &paired,
            session,
            &target,
            Some(DraftId::new(Uuid::from_bytes([4; 16]))),
            Some(DraftRevision::new(2)),
        );
        let path = drafts.path(key_of(&paired, session)).unwrap();
        let mut stored: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert!(stored.get("otherFiles").is_none());
        stored["otherFiles"] = serde_json::json!(true);
        std::fs::write(&path, serde_json::to_vec(&stored).unwrap()).unwrap();
        let Read::Entry(file) = Drafts::read_file(&path) else {
            panic!("the older record is read");
        };
        assert!(!file.other_files);
        assert!(drafts.kept(&paired, session).unwrap().made);
    }

    #[tokio::test]
    async fn repeated_last_is_rejected() {
        check("ABA", 2);
    }

    #[tokio::test]
    async fn single_is_rejected() {
        check("A", 0);
    }

    #[tokio::test]
    async fn unique_second_is_rejected() {
        check("AB", 1);
    }

    #[tokio::test]
    async fn unique_middle_is_rejected() {
        check("ABA", 1);
    }

    use kr_protocol::ids::GrantId;
    use kr_protocol::scalars::TimestampMs;
    use kr_protocol::transfer::AttachmentReadGrant;

    pub(super) fn example(organisation: bool) -> (Paired, DraftFile) {
        let (connection, _, _) = crate::contact::tests::connection_of_an_account(21);
        let paired = Paired {
            device_id: DeviceId::new(Uuid::from_bytes([2; 16])),
            environment_id: connection.environment_id(),
            account: organisation.then(|| AccountMark::from_bytes([17; 32])),
            session: connection.session(),
            link: 1,
        };
        let session = SessionId::new(Uuid::from_bytes([3; 16]));
        let target = ActionTarget {
            session_id: Nullable::some(session),
            session_epoch: Nullable::some(SessionEpoch::V1),
            ..ActionTarget::environment(paired.environment_id)
        };
        let mut file = Drafts::default().fresh(&paired, session, &target);
        file.draft_id = Some(DraftId::new(Uuid::from_bytes([4; 16])));
        file.revision = Some(DraftRevision::new(4));
        let attachment = |n, name| {
            let mut handle = a_handle(n, name);
            handle.environment_id = paired.environment_id;
            handle.session_id = Nullable::some(session);
            let insertion_method = InsertionMethod::ManualTerminalWorkflow;
            let grant = AttachmentReadGrant {
                grant_id: GrantId::new(Uuid::from_bytes([n + 20; 16])),
                transfer_id: handle.transfer_id,
                environment_id: handle.environment_id,
                insertion_method,
                host_path: format!("/fixture/{name}"),
                expires_at_ms: TimestampMs::new(20),
            };
            DraftAttachment {
                handle,
                insertion_method,
                state: InsertionState::Recorded,
                upstream_evidence: Nullable::null(),
                failure_detail: Nullable::null(),
                read_grant: Nullable::some(grant),
                external_destination: Nullable::null(),
            }
        };
        let a = attachment(1, "A.png");
        let b = attachment(2, "B.png");
        let mut newest = a.clone();
        newest.external_destination = Nullable::some("Project archive".to_owned());
        newest.read_grant.0.as_mut().unwrap().grant_id = GrantId::new(Uuid::from_bytes([27; 16]));
        file.attachments = vec![a, b, newest];
        (paired, file)
    }

    type Change = (&'static str, fn(&mut DraftFile));

    // Read each copy through the keeper and the same app state. The upload desk is empty.
    fn inspect(organisation: bool, changes: &[Change]) {
        let (paired, original) = example(organisation);
        let who = paired.who();
        let id = original.attachments[1].handle.transfer_id;
        let root = tempfile::tempdir().unwrap();
        let app = crate::AppState::new();
        let drafts = app.paired_drafts();
        drafts.keep_at(root.path().to_owned());
        let path = drafts.path(key_of(&paired, original.session_id)).unwrap();
        let mut refused = 0;
        for &(kind, change) in changes {
            let mut copy = original.clone();
            change(&mut copy);
            let bytes = serde_json::to_vec(&copy).unwrap();
            assert_ne!(bytes, serde_json::to_vec(&original).unwrap());
            std::fs::write(&path, &bytes).unwrap();
            let view = drafts.kept(&paired, original.session_id);
            let rejected = match view {
                Err(error) => {
                    assert_eq!(error.message, NEWER_DRAFT);
                    true
                }
                Ok(value) => {
                    assert!(value.made);
                    false
                }
            };
            let held = drafts.holds(&who, id);
            let other_held = drafts.holds(&who, original.attachments[0].handle.transfer_id);
            let app_held = app.holds_transfer(&who, id);
            assert_eq!(app_held, !organisation || held);
            assert_eq!(std::fs::read(&path).unwrap(), bytes);
            println!(
                "G71_CHECK org={organisation} kind={kind} refused={rejected} held={held} other={other_held} app={app_held} bytes=same"
            );
            if rejected && !held && !other_held {
                refused += 1;
            }
        }
        assert_eq!(refused, changes.len(), "G71_CHECK inconsistent entries");
    }

    #[tokio::test]
    async fn organisation_validates_each_handle_and_grant() {
        inspect(
            true,
            &[
                ("environment", |f| {
                    f.attachments[1].handle.environment_id =
                        EnvironmentId::new(Uuid::from_bytes([5; 16]))
                }),
                ("session", |f| {
                    f.attachments[1].handle.session_id =
                        Nullable::some(SessionId::new(Uuid::from_bytes([6; 16])))
                }),
                ("no_session", |f| {
                    f.attachments[1].handle.session_id = Nullable::null()
                }),
                ("grant_environment", |f| {
                    f.attachments[1]
                        .read_grant
                        .0
                        .as_mut()
                        .unwrap()
                        .environment_id = EnvironmentId::new(Uuid::from_bytes([5; 16]))
                }),
                ("grant_transfer", |f| {
                    f.attachments[1].read_grant.0.as_mut().unwrap().transfer_id =
                        TransferId::new(Uuid::from_bytes([7; 16]))
                }),
                ("grant_method", |f| {
                    f.attachments[1]
                        .read_grant
                        .0
                        .as_mut()
                        .unwrap()
                        .insertion_method = InsertionMethod::TypedSubmission
                }),
                ("earlier_grant", |f| {
                    f.attachments[0].read_grant.0.as_mut().unwrap().transfer_id =
                        TransferId::new(Uuid::from_bytes([8; 16]))
                }),
            ],
        );
    }

    #[tokio::test]
    async fn organisation_validates_the_stored_identity() {
        inspect(
            true,
            &[
                ("account", |f| {
                    f.account = Some(AccountMark::from_bytes([18; 32]).to_hex())
                }),
                ("no_account", |f| f.account = None),
                ("device", |f| {
                    f.device_id = DeviceId::new(Uuid::from_bytes([6; 16]))
                }),
                ("target_environment", |f| {
                    f.target.environment_id = EnvironmentId::new(Uuid::from_bytes([5; 16]))
                }),
                ("target_session", |f| {
                    f.target.session_id = Nullable::some(SessionId::new(Uuid::from_bytes([6; 16])))
                }),
            ],
        );
    }

    #[tokio::test]
    async fn individual_read_and_host_shortcut_are_distinct() {
        inspect(
            false,
            &[
                ("empty_account", |f| f.account = Some(String::new())),
                ("environment", |f| {
                    f.attachments[1].handle.environment_id =
                        EnvironmentId::new(Uuid::from_bytes([5; 16]))
                }),
                ("grant_method", |f| {
                    f.attachments[1]
                        .read_grant
                        .0
                        .as_mut()
                        .unwrap()
                        .insertion_method = InsertionMethod::TypedSubmission
                }),
            ],
        );
    }

    #[tokio::test]
    async fn valid_rebind_survives_reads_and_a_confirmed_edit() {
        for organisation in [false, true] {
            let (paired, file) = example(organisation);
            let root = tempfile::tempdir().unwrap();
            let app = crate::AppState::new();
            let drafts = app.paired_drafts();
            drafts.keep_at(root.path().to_owned());
            drafts.admit_fixture(&paired);
            drafts.write(&paired, &file).unwrap();
            let path = drafts.path(key_of_file(&file)).unwrap();
            let before = std::fs::read(&path).unwrap();
            let view = drafts.kept(&paired, file.session_id).unwrap();
            assert_eq!(view.attachments, file.attachments[1..]);
            assert_eq!(view.revision, file.revision);
            let id = file.attachments[1].handle.transfer_id;
            assert!(drafts.holds(&paired.who(), id));
            assert!(app.holds_transfer(&paired.who(), id));
            let other = Paired {
                account: Some(AccountMark::from_bytes([19; 32])),
                ..paired.clone()
            };
            assert!(!drafts.kept(&other, file.session_id).unwrap().made);
            assert!(!app.holds_transfer(&other.who(), id));
            assert_eq!(std::fs::read(&path).unwrap(), before);
            let mut reply = DraftRecord {
                draft_id: file.draft_id.unwrap(),
                environment_id: file.environment_id,
                revision: DraftRevision::new(5),
                device_id: Nullable::null(),
                session_id: Nullable::some(file.session_id),
                application_instance_id: Nullable::null(),
                state: DraftState::Open,
                text: "edited".to_owned(),
                attachments: view.attachments,
                created_at_ms: TimestampMs::new(10),
                updated_at_ms: TimestampMs::new(11),
            };
            let saved = reply.attachments.clone();
            reply.attachments[0]
                .read_grant
                .0
                .as_mut()
                .unwrap()
                .transfer_id = file.attachments[0].handle.transfer_id;
            assert!(
                drafts
                    .save_reply(
                        &paired,
                        &mut file.clone(),
                        file.revision.unwrap(),
                        &reply,
                        None
                    )
                    .is_err()
            );
            assert_eq!(std::fs::read(&path).unwrap(), before);
            reply.attachments = saved.clone();
            let mut entry = drafts.entry(&paired, file.session_id).unwrap().unwrap();
            drafts
                .save_reply(&paired, &mut entry, file.revision.unwrap(), &reply, None)
                .unwrap();
            let updated = std::fs::read(&path).unwrap();
            let now: DraftFile = serde_json::from_slice(&updated).unwrap();
            assert_eq!(now.version, DRAFT_VERSION);
            assert_eq!(now.revision, Some(reply.revision));
            assert_eq!(now.attachments, saved);
            let reopened = Drafts::default();
            reopened.keep_at(root.path().to_owned());
            reopened.admit_fixture(&paired);
            let again = reopened.kept(&paired, file.session_id).unwrap();
            assert_eq!(again.revision, Some(reply.revision));
            assert_eq!(again.attachments, saved);
            assert_eq!(std::fs::read(&path).unwrap(), updated);
            let mut rebound = saved[0].clone();
            rebound.read_grant.0.as_mut().unwrap().grant_id =
                GrantId::new(Uuid::from_bytes([41; 16]));
            let bind = Bind {
                session_id: file.session_id,
                transfer_id: id,
                text: String::new(),
                contribution: AttachmentContribution {
                    operation_id: "attach".to_owned(),
                    accepted_media_types: vec![rebound.handle.declared_media_type.clone()],
                    max_byte_len: rebound.handle.byte_len,
                    max_count: kr_protocol::scalars::U64::new(3),
                    insertion_method: rebound.insertion_method,
                    external_destination: rebound.external_destination.clone(),
                    model_media_capability: false,
                },
            };
            let mut current = reopened.entry(&paired, file.session_id).unwrap().unwrap();
            let revision = reply.revision;
            reply.revision = DraftRevision::new(6);
            reply.attachments = vec![saved[1].clone(), rebound.clone()];
            reopened
                .save_reply(
                    &paired,
                    &mut current,
                    revision,
                    &reply,
                    Some((&bind, &rebound)),
                )
                .unwrap();
            let finished = reopened.kept(&paired, file.session_id).unwrap();
            assert_eq!(finished.revision, Some(reply.revision));
            assert_eq!(finished.attachments, reply.attachments);
            let expected = ShownDraft {
                draft_id: reply.draft_id,
                revision: Nullable::some(reply.revision),
                transfer_ids: finished
                    .attachments
                    .iter()
                    .map(|a| a.handle.transfer_id)
                    .collect(),
            };
            reopened
                .send_shown(&paired.who(), file.session_id, &expected, async {
                    Ok(crate::commands::Settled {
                        receipt: None,
                        action_id: None,
                        value: Some(serde_json::json!({})),
                        answer_lost: false,
                    })
                })
                .await
                .unwrap();
            assert!(!path.try_exists().unwrap());
            println!(
                "G71_VALID org={organisation} legacy=3 shown=2 saved=2 edited=5 rebound=6 bad_reply=refused reopened=true sent=true"
            );
        }
    }

    #[tokio::test]
    async fn rejected_writes_and_cleanup_leave_the_evidence() {
        let (paired, file) = example(true);
        let root = tempfile::tempdir().unwrap();
        let drafts = Drafts::default();
        drafts.keep_at(root.path().to_owned());
        drafts.admit_fixture(&paired);
        drafts.write(&paired, &file).unwrap();
        let path = drafts.path(key_of_file(&file)).unwrap();
        let original = std::fs::read(&path).unwrap();
        let mut invalid = file.clone();
        invalid.attachments[0]
            .read_grant
            .0
            .as_mut()
            .unwrap()
            .insertion_method = InsertionMethod::TypedSubmission;
        assert_eq!(
            drafts.write(&paired, &invalid).unwrap_err().message,
            NEWER_DRAFT
        );
        assert_eq!(std::fs::read(&path).unwrap(), original);
        let other = Paired {
            device_id: DeviceId::new(Uuid::from_bytes([31; 16])),
            ..paired.clone()
        };
        assert_eq!(
            drafts.write(&other, &file).unwrap_err().message,
            NEWER_DRAFT
        );
        assert!(
            !drafts
                .path(key_of(&other, file.session_id))
                .unwrap()
                .try_exists()
                .unwrap()
        );
        let bytes = serde_json::to_vec(&invalid).unwrap();
        std::fs::write(&path, &bytes).unwrap();
        let expected = ShownDraft {
            draft_id: file.draft_id.unwrap(),
            revision: Nullable(file.revision),
            transfer_ids: file.attachments[1..]
                .iter()
                .map(|a| a.handle.transfer_id)
                .collect(),
        };
        let failed = drafts
            .send_shown(&paired.who(), file.session_id, &expected, async {
                panic!("an inconsistent entry reached submission")
            })
            .await
            .unwrap_err();
        assert_eq!(failed.message, NEWER_DRAFT);
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        drafts.sweep(other.clone(), &[], &|| true).await;
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        drafts.withdraw(file.device_id).clean();
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        let mut displaced = file.clone();
        displaced.device_id = other.device_id;
        let wrong_path = serde_json::to_vec(&displaced).unwrap();
        std::fs::write(&path, &wrong_path).unwrap();
        assert!(!drafts.holds(&other.who(), file.attachments[1].handle.transfer_id));
        drafts.sweep(paired.clone(), &[], &|| true).await;
        assert_eq!(std::fs::read(&path).unwrap(), wrong_path);
        println!("G71_PRESERVED write=refused sent=same sweep=same forgotten=same displaced=same");
    }

    fn confirmation(file: &DraftFile) -> ShownDraft {
        let mut shown = file.clone();
        shown.keep_latest();
        ShownDraft {
            draft_id: shown.draft_id.unwrap(),
            revision: Nullable(shown.revision),
            transfer_ids: shown
                .attachments
                .iter()
                .map(|a| a.handle.transfer_id)
                .collect(),
        }
    }

    fn prompt_answer(lost: bool, applied: bool) -> crate::commands::Settled {
        crate::commands::Settled {
            receipt: None,
            value: applied.then(|| serde_json::json!({})),
            action_id: Some(ActionId::new(Uuid::from_bytes([42; 16])).to_string()),
            answer_lost: lost,
        }
    }

    #[tokio::test]
    async fn cancelling_the_submission_releases_the_turn_and_keeps_the_draft() {
        use std::future::{Future, poll_fn};
        use std::task::Poll;
        let (paired, file) = example(true);
        let root = tempfile::tempdir().unwrap();
        let drafts = Drafts::default();
        drafts.keep_at(root.path().to_owned());
        drafts.admit_fixture(&paired);
        drafts.write(&paired, &file).unwrap();
        let path = drafts.path(key_of_file(&file)).unwrap();
        let before = std::fs::read(&path).unwrap();
        let shown = confirmation(&file);
        let who = paired.who();
        let entered = std::cell::Cell::new(false);
        {
            let mut call = Box::pin(drafts.send_shown(&who, file.session_id, &shown, async {
                entered.set(true);
                std::future::pending().await
            }));
            let polled = poll_fn(|cx| Poll::Ready(call.as_mut().poll(cx))).await;
            assert!(polled.is_pending() && entered.get());
            assert!(drafts.try_turn(&paired, file.session_id).is_none());
        }
        assert!(drafts.try_turn(&paired, file.session_id).is_some());
        assert_eq!(std::fs::read(&path).unwrap(), before);
        let turn = drafts.turn(&paired, file.session_id).await;
        {
            let mut waiting = Box::pin(drafts.send_shown(&who, file.session_id, &shown, async {
                panic!("cancelled before submission")
            }));
            assert!(
                poll_fn(|cx| Poll::Ready(waiting.as_mut().poll(cx)))
                    .await
                    .is_pending()
            );
        }
        drop(turn);
        assert!(drafts.try_turn(&paired, file.session_id).is_some());
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }

    #[tokio::test]
    async fn only_an_authoritative_answer_can_clear_the_exact_revision() {
        use kr_protocol::receipt::{Receipt, ReceiptState};
        use kr_protocol::scalars::{Digest256, U64};
        let (paired, file) = example(true);
        let root = tempfile::tempdir().unwrap();
        let drafts = Drafts::default();
        drafts.keep_at(root.path().to_owned());
        drafts.admit_fixture(&paired);
        drafts.write(&paired, &file).unwrap();
        let path = drafts.path(key_of_file(&file)).unwrap();
        let before = std::fs::read(&path).unwrap();
        let shown = confirmation(&file);
        let who = paired.who();
        for lost in [true, false] {
            let reply = drafts
                .send_shown(&who, file.session_id, &shown, async {
                    Ok(prompt_answer(lost, false))
                })
                .await
                .unwrap();
            assert_eq!(reply.answer_lost, lost);
            assert!(reply.action_id.is_some());
            assert_eq!(std::fs::read(&path).unwrap(), before);
        }
        let refused = drafts
            .send_shown(&who, file.session_id, &shown, async {
                Err(changed_draft())
            })
            .await
            .unwrap_err();
        assert_eq!(refused.code, ErrorCode::DraftConflict);
        assert_eq!(std::fs::read(&path).unwrap(), before);
        for &state in ReceiptState::ALL {
            drafts.write(&paired, &file).unwrap();
            let mut answer = prompt_answer(false, false);
            answer.receipt = Some(Receipt {
                action_id: ActionId::new(Uuid::from_bytes([42; 16])),
                actor_id: kr_protocol::ids::ActorId::new("local:1").unwrap(),
                method: Method::AgentPromptQueue.into(),
                method_version: kr_protocol::method::MethodVersion::V1,
                revision: U64::new(2),
                state,
                reason: Nullable::null(),
                payload_digest: Digest256::from_bytes([17; 32]),
                accepted_deadline_ms: Nullable::null(),
                error: Nullable::null(),
                error_withheld: false,
                updated_at_ms: TimestampMs::new(10),
            });
            drafts
                .send_shown(&who, file.session_id, &shown, async { Ok(answer) })
                .await
                .unwrap();
            if state == ReceiptState::Applied {
                assert!(!path.try_exists().unwrap());
            } else {
                assert_eq!(std::fs::read(&path).unwrap(), before);
            }
        }
        // Another writer can replace the entry without taking this process's turn.
        for change in 0..3 {
            drafts.write(&paired, &file).unwrap();
            let mut newer = file.clone();
            match change {
                0 => newer.revision = Some(DraftRevision::new(5)),
                1 => newer.draft_id = Some(DraftId::new(Uuid::from_bytes([49; 16]))),
                _ => newer.attachments.swap(1, 2),
            }
            let bytes = serde_json::to_vec(&newer).unwrap();
            drafts
                .send_shown(&who, file.session_id, &shown, async {
                    std::fs::write(&path, &bytes).unwrap();
                    Ok(prompt_answer(false, true))
                })
                .await
                .unwrap();
            assert_eq!(std::fs::read(&path).unwrap(), bytes);
        }
    }

    #[tokio::test]
    async fn a_restart_never_submits_an_unknown_or_superseded_revision() {
        let (paired, file) = example(false);
        let root = tempfile::tempdir().unwrap();
        let drafts = Drafts::default();
        drafts.keep_at(root.path().to_owned());
        drafts.admit_fixture(&paired);
        let shown = confirmation(&file);
        drafts.write(&paired, &file).unwrap();
        drafts
            .send_shown(&paired.who(), file.session_id, &shown, async {
                Ok(prompt_answer(true, false))
            })
            .await
            .unwrap();
        drop(drafts);
        let reopened = Drafts::default();
        reopened.keep_at(root.path().to_owned());
        reopened.admit_fixture(&paired);
        for revision in [None, Some(DraftRevision::new(5))] {
            let mut changed = file.clone();
            changed.revision = revision;
            reopened.write(&paired, &changed).unwrap();
            let error = reopened
                .send_shown(&paired.who(), file.session_id, &shown, async {
                    panic!("a stale press reached the transport")
                })
                .await
                .unwrap_err();
            assert_eq!(error.code, ErrorCode::DraftConflict);
            assert_eq!(
                std::fs::read(reopened.path(key_of_file(&file)).unwrap()).unwrap(),
                serde_json::to_vec(&changed).unwrap()
            );
        }
    }

    #[tokio::test]
    async fn stale_claims_never_poll_submission_or_change_legacy_bytes() {
        let (paired, file) = example(true);
        let root = tempfile::tempdir().unwrap();
        let drafts = Drafts::default();
        drafts.keep_at(root.path().to_owned());
        drafts.admit_fixture(&paired);
        drafts.write(&paired, &file).unwrap();
        let path = drafts.path(key_of_file(&file)).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        let who = paired.who();
        for field in 0..6 {
            let mut shown = confirmation(&file);
            match field {
                0 => shown.draft_id = DraftId::new(Uuid::from_bytes([99; 16])),
                1 => shown.revision = Nullable::some(DraftRevision::new(3)),
                2 => shown.revision = Nullable::null(),
                3 => shown.transfer_ids.reverse(),
                4 => shown.transfer_ids.truncate(1),
                _ => shown.transfer_ids[1] = shown.transfer_ids[0],
            }
            let error = drafts
                .send_shown(&who, file.session_id, &shown, async {
                    panic!("a stale press reached submission")
                })
                .await
                .unwrap_err();
            assert_eq!(error.code, ErrorCode::DraftConflict);
            assert_eq!(std::fs::read(&path).unwrap(), bytes);
        }
        let shown = confirmation(&file);
        let other = Who {
            account: Some(AccountMark::from_bytes([91; 32])),
            ..who.clone()
        };
        let offline = Who {
            environment_id: None,
            ..who.clone()
        };
        for owner in [other, offline] {
            let error = drafts
                .send_shown(&owner, file.session_id, &shown, async {
                    panic!("the wrong owner reached submission")
                })
                .await
                .unwrap_err();
            assert_eq!(error.code, ErrorCode::DraftConflict);
            assert_eq!(std::fs::read(&path).unwrap(), bytes);
        }
    }

    #[tokio::test]
    async fn a_queued_press_rechecks_the_entry_when_its_turn_arrives() {
        use std::future::{Future, poll_fn};
        use std::task::Poll;
        let (paired, mut file) = example(false);
        let root = tempfile::tempdir().unwrap();
        let drafts = Drafts::default();
        drafts.keep_at(root.path().to_owned());
        drafts.admit_fixture(&paired);
        drafts.write(&paired, &file).unwrap();
        let shown = confirmation(&file);
        let who = paired.who();
        let turn = drafts.turn(&paired, file.session_id).await;
        let mut waiting = Box::pin(drafts.send_shown(&who, file.session_id, &shown, async {
            panic!("an intervening update invalidated this press")
        }));
        assert!(
            poll_fn(|cx| Poll::Ready(waiting.as_mut().poll(cx)))
                .await
                .is_pending()
        );
        file.revision = Some(DraftRevision::new(5));
        drafts.write(&paired, &file).unwrap();
        drop(turn);
        let refusal = tokio::time::timeout(Duration::from_secs(5), waiting)
            .await
            .unwrap()
            .unwrap_err();
        assert_eq!(refusal.code, ErrorCode::DraftConflict);
        let path = drafts.path(key_of_file(&file)).unwrap();
        assert_eq!(
            std::fs::read(path).unwrap(),
            serde_json::to_vec(&file).unwrap()
        );
    }

    mod publication {
        use super::*;
        use crate::AppState;
        use crate::connection::{Connection, Standing};
        use crate::contact::{Cause, Outcome, Target};
        use kr_client::pairing::{checkpoint::PairingId, paired::PairedHost};
        use kr_protocol::grant::{EnvironmentSelector, GrantExpiry, HistoryScope, SessionSelector};
        use kr_protocol::ids::DeviceKeyRevision;
        use kr_protocol::pairing::{NetworkConfig, ProposedGrant};
        use kr_protocol::rights::ActionRight;
        use kr_protocol::scalars::CanonicalSet;

        mod shared_store;

        fn paired() -> PairedHost {
            let keys = kr_crypto::keys::DeviceKeys::generate()
                .expect("keys")
                .public_keys();
            PairedHost {
                host_device_id: DeviceId::new(kr_ipc::new_uuid()),
                host_key_revision: DeviceKeyRevision::new(1),
                host_endpoint_id: keys.transport,
                host_keys: keys,
                network_config: NetworkConfig::empty(),
                device_id: DeviceId::new(kr_ipc::new_uuid()),
                grant_id: GrantId::new(kr_ipc::new_uuid()),
                proposed_grant: ProposedGrant {
                    parent_grant_id: Nullable::null(),
                    environment_selector: EnvironmentSelector::Any,
                    session_selector: SessionSelector::Any,
                    actions: [ActionRight::HostManage].into_iter().collect(),
                    history: HistoryScope {
                        lower_bound_ms: Nullable::null(),
                        include_live_screen: true,
                        named_questions: CanonicalSet::new(),
                        named_approvals: CanonicalSet::new(),
                    },
                    expiry: GrantExpiry::Never,
                    organisation: Nullable::null(),
                },
                name: None,
                paired_at_ms: 0,
                device_key_revision: DeviceKeyRevision::new(1),
            }
        }

        use crate::drafts::{DraftDesk, SaveParams};

        fn desk(data: &Path) -> DraftDesk {
            let notes = DraftDesk::default();
            notes.keep_at(data.to_path_buf());
            notes
        }

        fn note(
            data: &Path,
            id: Option<(DraftId, DraftRevision)>,
            session: SessionId,
            text: &str,
        ) -> (DraftId, DraftRevision) {
            let saved = desk(data)
                .save(
                    SaveParams {
                        id: id.map(|p| p.0),
                        expected_revision: id.map(|p| p.1),
                        session_id: session,
                        application_instance_id: None,
                        agent_binding_revision: None,
                        state: DraftState::Open,
                        text: text.to_owned(),
                        attachments: vec![],
                    },
                    TimestampMs::new(1000),
                )
                .unwrap()
                .draft;
            (saved.id, saved.revision)
        }

        fn original_note(data: &Path, id: (DraftId, DraftRevision), text: &str) {
            let stored = desk(data).read().unwrap();
            assert_eq!(stored.drafts.len(), 1);
            let saved = &stored.drafts[0];
            assert_eq!((saved.id, saved.revision), id);
            assert_eq!(saved.text, text);
            assert!(stored.pending_removals.is_empty());
        }

        fn reply(file: &DraftFile) -> DraftRecord {
            let mut kept = file.clone();
            kept.keep_latest();
            DraftRecord {
                draft_id: file.draft_id.unwrap(),
                environment_id: file.environment_id,
                device_id: Nullable::null(),
                session_id: Nullable::some(file.session_id),
                application_instance_id: Nullable::null(),
                revision: DraftRevision::new(file.revision.unwrap().get() + 1),
                state: DraftState::Open,
                text: "host side".to_owned(),
                attachments: kept.attachments,
                created_at_ms: TimestampMs::new(10),
                updated_at_ms: TimestampMs::new(11),
            }
        }

        fn host() -> PairedHost {
            let mut host = paired();
            host.device_id = DeviceId::new(Uuid::from_bytes([2; 16]));
            host
        }

        fn connect(state: &AppState, host: &PairedHost, number: u8) {
            let (source, _, _) = crate::contact::tests::connection_of_an_account(number);
            let session = source.session();
            let environment = source.environment_id();
            drop(source);
            let connection = Connection::assembled(
                Arc::try_unwrap(session).expect("one session"),
                environment,
                Standing::Paired {
                    device_id: host.device_id,
                    rights: Vec::new(),
                    host: Box::new(host.clone()),
                },
                None,
                None,
            );
            drop(state.contact_owner().choose(
                &Target::Paired {
                    id: PairingId::of(host),
                    reference: "fixture".into(),
                    name: "silent".into(),
                },
                "fixture",
            ));
            state.connected(connection);
        }

        fn setup() -> (tempfile::TempDir, Arc<AppState>, PairedHost, DraftFile) {
            let (_, file) = example(false);
            let root = tempfile::tempdir().unwrap();
            let state = Arc::new(AppState::new());
            let host = host();
            state
                .paired_drafts()
                .keep_at(crate::open_transfers::kept_in(root.path()));
            connect(&state, &host, 21);
            (root, state, host, file)
        }

        enum Ending {
            Gone,
            Flush,
            Unknown,
            Refused,
        }
        fn forget(state: &AppState, host: &PairedHost, ending: Ending) {
            use crate::device::Removal;
            let result = state.forget_host(PairingId::of(host), "forgotten", |original| {
                assert_eq!(original, PairingId::of(host));
                match ending {
                    Ending::Gone => Ok(Removal::Gone(None)),
                    Ending::Flush => {
                        Ok(Removal::Gone(Some(CommandError::local_failure("storage"))))
                    }
                    Ending::Unknown => Ok(Removal::Unknown(CommandError::local_failure("storage"))),
                    Ending::Refused => Err(CommandError::refused("kept").into()),
                }
            });
            match ending {
                Ending::Gone => assert!(result.act.unwrap().is_none()),
                Ending::Flush | Ending::Unknown => assert!(result.act.unwrap().is_some()),
                Ending::Refused => assert!(result.act.is_err()),
            }
        }

        #[tokio::test]
        async fn an_add_reply_cannot_restore_a_forgotten_file() {
            let (root, state, host, mut file) = setup();
            let paired = state.paired_for(None).await.unwrap();
            let drafts = state.paired_drafts();
            let note_id = note(root.path(), None, file.session_id, "original");
            let note_path =
                crate::drafts::drafts_in(root.path()).join(format!("{}.draft", note_id.0));
            let note_bytes = std::fs::read(&note_path).unwrap();
            file.keep_latest();
            let added = file.attachments.pop().unwrap();
            let expected = file.revision.unwrap();
            let request = Bind {
                session_id: file.session_id,
                text: String::new(),
                transfer_id: added.handle.transfer_id,
                contribution: AttachmentContribution {
                    operation_id: "attach".to_owned(),
                    accepted_media_types: vec![added.handle.declared_media_type.clone()],
                    max_byte_len: added.handle.byte_len,
                    max_count: kr_protocol::scalars::U64::new(4),
                    insertion_method: added.insertion_method,
                    external_destination: added.external_destination.clone(),
                    model_media_capability: false,
                },
            };
            let answer = DraftRecord {
                draft_id: file.draft_id.unwrap(),
                environment_id: file.environment_id,
                session_id: Nullable::some(file.session_id),
                application_instance_id: Nullable::null(),
                device_id: Nullable::null(),
                state: DraftState::Open,
                revision: DraftRevision::new(expected.get() + 1),
                text: "reply".to_owned(),
                created_at_ms: TimestampMs::new(10),
                updated_at_ms: TimestampMs::new(11),
                attachments: vec![file.attachments[0].clone(), added.clone()],
            };

            let turn = drafts.turn(&paired, file.session_id).await;
            file.revision = None;
            drafts.write(&paired, &file).unwrap();
            let path = drafts.path(key_of_file(&file)).unwrap();
            let cleanup = state.paired_drafts();
            assert!(Arc::ptr_eq(&cleanup, &drafts));
            assert!(cleanup.try_turn(&paired, file.session_id).is_none());
            forget(&state, &host, Ending::Gone);
            assert!(!path.exists());
            file.revision = Some(expected);
            let saved = drafts.save_reply(
                &paired,
                &mut file,
                expected,
                &answer,
                Some((&request, &added)),
            );
            drop(turn);
            original_note(root.path(), note_id, "original");
            assert_eq!(std::fs::read(&note_path).unwrap(), note_bytes);
            assert!(!path.exists(), "a late Add restored the forgotten draft");
            assert_eq!(saved.unwrap_err().code, ErrorCode::PermissionDenied);
            assert_eq!(
                std::fs::read_dir(drafts.root().unwrap()).unwrap().count(),
                0
            );
        }

        #[tokio::test]
        async fn a_first_write_cannot_recreate_the_folder() {
            let (_root, state, host, file) = setup();
            let paired = state.paired().await.unwrap();
            let drafts = state.paired_drafts();
            assert!(!drafts.root().unwrap().exists());
            forget(&state, &host, Ending::Gone);
            let saved = drafts.write(&paired, &file);
            assert!(
                !drafts.root().unwrap().exists(),
                "a stale first write created a directory"
            );
            assert_eq!(saved.unwrap_err().code, ErrorCode::PermissionDenied);
        }

        #[tokio::test]
        async fn a_returned_identity_accepts_only_its_new_link() {
            let (_root, state, host, mut file) = setup();
            let first = state.paired().await.unwrap();
            let drafts = state.paired_drafts();
            drafts.write(&first, &file).unwrap();
            connect(&state, &host, 22);
            let second = state.paired().await.unwrap();
            assert!(second.link > first.link);
            drafts.write(&second, &file).unwrap();
            forget(&state, &host, Ending::Gone);
            connect(&state, &host, 23);
            let fresh = state.paired().await.unwrap();
            assert!(fresh.link > second.link);
            let path = drafts.path(key_of_file(&file)).unwrap();
            assert!(!path.exists());
            let old = file.clone();
            file.revision = Some(DraftRevision::new(11));
            drafts.write(&fresh, &file).unwrap();
            let now = std::fs::read(&path).unwrap();
            for stale in [
                first.clone(),
                second,
                Paired {
                    link: fresh.link,
                    ..first
                },
            ] {
                assert!(
                    drafts.write(&stale, &old).is_err(),
                    "a returned identity admitted an older owner"
                );
                assert_eq!(std::fs::read(&path).unwrap(), now);
            }
        }

        #[tokio::test]
        async fn disconnect_preserves_a_delivered_reply() {
            let (_root, state, _host, mut file) = setup();
            let paired = state.paired().await.unwrap();
            let drafts = state.paired_drafts();
            drafts.write(&paired, &file).unwrap();
            let answer = reply(&file);
            let expected = file.revision.unwrap();
            assert!(
                state
                    .contact_owner()
                    .ended(&paired.session, Outcome::Lost, Cause::Unreached, "offline")
                    .value
            );
            assert!(state.paired_snapshot().is_err());
            drafts
                .save_reply(&paired, &mut file, expected, &answer, None)
                .unwrap();
            assert_eq!(
                drafts.kept(&paired, file.session_id).unwrap().revision,
                Some(answer.revision)
            );
        }

        #[tokio::test]
        async fn refused_removal_preserves_bytes_and_permission() {
            let (_root, state, host, mut file) = setup();
            let paired = state.paired().await.unwrap();
            let drafts = state.paired_drafts();
            drafts.write(&paired, &file).unwrap();
            let path = drafts.path(key_of_file(&file)).unwrap();
            let prior = std::fs::read(&path).unwrap();
            forget(&state, &host, Ending::Refused);
            assert_eq!(std::fs::read(&path).unwrap(), prior);
            file.revision = Some(DraftRevision::new(8));
            drafts.write(&paired, &file).unwrap();
            assert_ne!(std::fs::read(&path).unwrap(), prior);
        }

        #[tokio::test]
        async fn unknown_removal_preserves_bytes_and_revokes_writes() {
            let (_root, state, host, file) = setup();
            let paired = state.paired().await.unwrap();
            let drafts = state.paired_drafts();
            drafts.write(&paired, &file).unwrap();
            let path = drafts.path(key_of_file(&file)).unwrap();
            let prior = std::fs::read(&path).unwrap();
            forget(&state, &host, Ending::Unknown);
            assert!(path.exists(), "unknown removal destroyed the record");
            assert!(drafts.write(&paired, &file).is_err());
            assert_eq!(std::fs::read(&path).unwrap(), prior);
        }

        #[tokio::test]
        async fn unproved_flush_after_rename_cannot_restore_the_file() {
            let (_root, state, host, mut file) = setup();
            let paired = state.paired().await.unwrap();
            let drafts = state.paired_drafts();
            drafts.write(&paired, &file).unwrap();
            let path = drafts.path(key_of_file(&file)).unwrap();
            let root = drafts.root().unwrap();
            let refused = kr_flush::testing::refuse_flushes_of(&root);
            file.revision = Some(DraftRevision::new(8));
            assert_eq!(
                drafts.write(&paired, &file).unwrap_err().code,
                ErrorCode::ResourceUnavailable
            );
            assert_eq!(
                drafts.entry(&paired, file.session_id).unwrap(),
                Some(file.clone())
            );
            forget(&state, &host, Ending::Flush);
            assert!(!path.exists());
            drop(refused);
            assert!(
                drafts.write(&paired, &file).is_err(),
                "a failed flush left permission to publish"
            );
        }

        #[tokio::test]
        async fn other_pairings_and_unknown_layouts_keep_their_bytes() {
            let (_root, state, host, file) = setup();
            let first = state.paired().await.unwrap();
            let drafts = state.paired_drafts();
            drafts.write(&first, &file).unwrap();
            let other_account = Paired {
                account: Some(AccountMark::from_bytes([19; 32])),
                ..first.clone()
            };
            let account_copy = DraftFile {
                account: other_account.account_id(),
                ..file.clone()
            };
            drafts.write(&other_account, &account_copy).unwrap();
            let mut other = host.clone();
            other.host_device_id = DeviceId::new(Uuid::from_bytes([77; 16]));
            other.device_id = DeviceId::new(Uuid::from_bytes([78; 16]));
            connect(&state, &other, 22);
            let second = state.paired().await.unwrap();
            let kept = DraftFile {
                device_id: other.device_id,
                ..file.clone()
            };
            drafts.write(&second, &kept).unwrap();
            let path = drafts.path(key_of_file(&kept)).unwrap();
            let prior = std::fs::read(&path).unwrap();
            let unknown = drafts.root().unwrap().join("unknown.draft");
            std::fs::write(&unknown, b"unrecognised").unwrap();
            forget(&state, &host, Ending::Gone);
            assert!(!drafts.path(key_of_file(&file)).unwrap().exists());
            assert!(!drafts.path(key_of_file(&account_copy)).unwrap().exists());
            assert_eq!(std::fs::read(&unknown).unwrap(), b"unrecognised");
            assert_eq!(std::fs::read(&path).unwrap(), prior);
            drafts.write(&second, &kept).unwrap();
        }
        #[tokio::test]
        async fn forget_after_staging_rejects_the_rename_and_cleans_the_private_copy() {
            let (_root, state, host, file) = setup();
            let paired = state.paired().await.unwrap();
            let drafts = state.paired_drafts();
            let hold = drafts.staged.get_or_init(Default::default);
            let writer = std::thread::spawn({
                let drafts = Arc::clone(&drafts);
                move || drafts.write(&paired, &file)
            });
            hold.until_passed(1).await;
            let root = drafts.root().unwrap();
            assert_eq!(std::fs::read_dir(&root).unwrap().count(), 1);
            assert!(drafts.publication.try_lock().is_ok());
            forget(&state, &host, Ending::Gone);
            hold.release();
            assert_eq!(
                writer.join().unwrap().unwrap_err().code,
                ErrorCode::PermissionDenied
            );
            assert_eq!(std::fs::read_dir(&root).unwrap().count(), 0);
        }

        #[tokio::test]
        async fn forget_waits_for_the_permitted_rename_then_finds_its_file() {
            let (_root, state, host, file) = setup();
            let paired = state.paired().await.unwrap();
            let drafts = state.paired_drafts();
            let hold = drafts.permitted.get_or_init(Default::default);
            let waiting = drafts.withdrawing.get_or_init(Default::default);
            let writer = std::thread::spawn({
                let drafts = Arc::clone(&drafts);
                let paired = paired.clone();
                let file = file.clone();
                move || drafts.write(&paired, &file)
            });
            hold.until_passed(1).await;
            assert!(drafts.publication.try_lock().is_err());
            let forgetter = std::thread::spawn(move || forget(&state, &host, Ending::Gone));
            waiting.until_passed(1).await;
            assert!(!forgetter.is_finished());
            hold.release();
            writer.join().unwrap().unwrap();
            forgetter.join().unwrap();
            assert_eq!(
                std::fs::read_dir(drafts.root().unwrap()).unwrap().count(),
                0
            );
            assert!(drafts.write(&paired, &file).is_err());
        }

        #[tokio::test]
        async fn same_id_must_wait_for_cleanup_without_blocking_another_device() {
            let (_root, state, mut host, file) = setup();
            let paired = state.paired().await.unwrap();
            let drafts = state.paired_drafts();
            drafts.write(&paired, &file).unwrap();
            let hold = drafts.scanning.get_or_init(Default::default);
            let forgetting = std::thread::spawn({
                let state = Arc::clone(&state);
                let host = host.clone();
                move || forget(&state, &host, Ending::Gone)
            });
            hold.until_passed(1).await;
            assert!(drafts.publication.try_lock().is_ok());
            state.under_the_choice_gate(|| connect(&state, &host, 24));
            assert!(state.paired_snapshot().is_err());
            let original = host.clone();
            host.device_id = DeviceId::new(Uuid::from_bytes([88; 16]));
            connect(&state, &host, 25);
            let other = state.paired().await.unwrap();
            let unrelated = DraftFile {
                device_id: other.device_id,
                ..file.clone()
            };
            drafts.write(&other, &unrelated).unwrap();
            hold.release();
            forgetting.join().unwrap();
            assert_eq!(
                drafts.entry(&other, file.session_id).unwrap(),
                Some(unrelated)
            );
            connect(&state, &original, 26);
            let returned = state.paired().await.unwrap();
            drafts.write(&returned, &file).unwrap();
            assert!(drafts.write(&paired, &file).is_err());
        }

        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn account_wait_cannot_register_a_forgotten_connection() {
            let (_root, state, host, file) = setup();
            let drafts = state.paired_drafts();
            let hold = drafts.before_account.get_or_init(Default::default);
            let waiting = tokio::spawn({
                let state = Arc::clone(&state);
                async move { state.paired_for(None).await }
            });
            hold.until_passed(1).await;
            assert_eq!(drafts.registered_links(), 1);
            forget(&state, &host, Ending::Gone);
            assert_eq!(drafts.registered_links(), 0);
            hold.release();
            let stale = waiting.await.unwrap().unwrap();
            assert!(drafts.write(&stale, &file).is_err());
            assert_eq!(drafts.registered_links(), 0);
            assert!(!drafts.root().unwrap().exists());
        }

        #[tokio::test]
        async fn sweep_checks_the_actual_installed_connection_and_prunes_expired_links() {
            let (_root, state, host, file) = setup();
            let drafts = state.paired_drafts();
            let (link, conn) = state.contact_owner().installed().unwrap();
            let session = conn.session();
            assert_eq!(drafts.registered_links(), 0);
            assert!(state.capture_sweep(host.device_id, file.environment_id, link, &session));
            assert_eq!(drafts.registered_links(), 1);
            let weak = Arc::downgrade(&session);
            drop(session);
            drop(conn);
            connect(&state, &host, 22);
            assert!(weak.upgrade().is_none());
            let next = state.paired().await.unwrap();
            assert_eq!(drafts.registered_links(), 1);
            forget(&state, &host, Ending::Gone);
            connect(&state, &host, 23);
            assert!(!state.capture_sweep(
                next.device_id,
                next.environment_id,
                next.link,
                &next.session
            ));
            assert!(drafts.write(&next, &file).is_err());
            let fresh = state.paired().await.unwrap();
            drafts.write(&fresh, &file).unwrap();
            assert_eq!(drafts.registered_links(), 1);
        }

        #[tokio::test]
        async fn rejection_before_rename_preserves_the_previous_file() {
            let (_root, state, _host, file) = setup();
            let paired = state.paired().await.unwrap();
            let drafts = state.paired_drafts();
            drafts.write(&paired, &file).unwrap();
            let path = drafts.path(key_of_file(&file)).unwrap();
            let prior = std::fs::read(&path).unwrap();
            let staged = crate::drafts::stage(&path, b"rejected").unwrap();
            let failure = crate::drafts::place_if(&staged, &path, || {
                Err::<(), _>(std::io::ErrorKind::NotConnected.into())
            })
            .unwrap_err();
            assert!(!failure.renamed);
            assert_eq!(std::fs::read(&path).unwrap(), prior);
            assert!(!staged.exists());
        }

        #[tokio::test]
        async fn a_failed_delete_cannot_restore_publication() {
            let (_root, state, host, file) = setup();
            let paired = state.paired().await.unwrap();
            let drafts = state.paired_drafts();
            drafts.write(&paired, &file).unwrap();
            let path = drafts.path(key_of_file(&file)).unwrap();
            let hold = drafts.removing.get_or_init(Default::default);
            let forgetting = std::thread::spawn(move || forget(&state, &host, Ending::Gone));
            hold.until_passed(1).await;
            let backup = path.with_extension("backup");
            std::fs::rename(&path, &backup).unwrap();
            std::fs::create_dir(&path).unwrap();
            hold.release();
            forgetting.join().unwrap();
            assert!(path.is_dir());
            assert!(backup.exists());
            assert_eq!(
                drafts.write(&paired, &file).unwrap_err().code,
                ErrorCode::PermissionDenied
            );
        }

        #[test]
        fn the_rename_guard_ends_before_the_directory_flush() {
            struct UntilRename {
                destination: PathBuf,
                _refusal: kr_flush::testing::RefusedFlushes,
            }
            impl Drop for UntilRename {
                fn drop(&mut self) {
                    assert_eq!(std::fs::read(&self.destination).unwrap(), b"after");
                }
            }
            let root = tempfile::tempdir().unwrap();
            let destination = root.path().join("publication.draft");
            std::fs::write(&destination, b"before").unwrap();
            let staged = crate::drafts::stage(&destination, b"after").unwrap();
            let result = crate::drafts::place_if(&staged, &destination, || {
                assert_eq!(std::fs::read(&destination).unwrap(), b"before");
                Ok(UntilRename {
                    destination: destination.clone(),
                    _refusal: kr_flush::testing::refuse_flushes_of(root.path()),
                })
            });
            assert!(result.is_ok(), "the flush still held the publication guard");
        }

        #[tokio::test]
        async fn a_delayed_sweep_cannot_rely_on_a_restored_pairing_id() {
            let (_root, state, host, file) = setup();
            let old = state.paired().await.unwrap();
            let drafts = state.paired_drafts();
            assert!(state.capture_sweep(old.device_id, old.environment_id, old.link, &old.session));
            forget(&state, &host, Ending::Gone);
            connect(&state, &host, 24);
            let fresh = state.paired().await.unwrap();
            let other = DraftFile {
                device_id: DeviceId::new(Uuid::from_bytes([99; 16])),
                ..file
            };
            drafts.seed(&other);
            let path = drafts.path(key_of_file(&other)).unwrap();
            let prior = std::fs::read(&path).unwrap();
            // The records again list this device ID. Only the new link may act on that read.
            drafts.sweep(old, &[], &|| true).await;
            assert_eq!(std::fs::read(&path).unwrap(), prior);
            drafts.sweep(fresh, &[], &|| true).await;
            assert!(!path.exists());
        }

        #[tokio::test]
        async fn removing_the_directory_after_forget_does_not_reauthorise_a_writer() {
            let (_root, state, host, file) = setup();
            let paired = state.paired().await.unwrap();
            let drafts = state.paired_drafts();
            drafts.write(&paired, &file).unwrap();
            forget(&state, &host, Ending::Gone);
            let directory = drafts.root().unwrap();
            std::fs::remove_dir(&directory).unwrap();
            assert!(drafts.write(&paired, &file).is_err());
            assert!(!directory.exists());
            connect(&state, &host, 25);
            let fresh = state.paired().await.unwrap();
            drafts.write(&fresh, &file).unwrap();
            assert_eq!(drafts.entry(&fresh, file.session_id).unwrap(), Some(file));
        }

        #[tokio::test]
        async fn a_reopened_store_requires_the_new_session_even_when_link_numbers_repeat() {
            let (root, state, host, file) = setup();
            let original = state.paired().await.unwrap();
            state.paired_drafts().write(&original, &file).unwrap();
            let path = state.paired_drafts().path(key_of_file(&file)).unwrap();
            let before = std::fs::read(&path).unwrap();
            drop(state);
            let next = AppState::new();
            let drafts = next.paired_drafts();
            drafts.keep_at(crate::open_transfers::kept_in(root.path()));
            connect(&next, &host, 21);
            let paired = next.paired().await.unwrap();
            assert_eq!(original.link, paired.link);
            assert!(!Arc::ptr_eq(&original.session, &paired.session));
            assert!(drafts.write(&original, &file).is_err());
            assert_eq!(std::fs::read(&path).unwrap(), before);
            assert_eq!(
                drafts.entry(&paired, file.session_id).unwrap(),
                Some(file.clone())
            );
            drafts.write(&paired, &file).unwrap();
        }

        #[tokio::test]
        async fn a_worker_must_still_have_permission_and_the_exact_copy() {
            use kr_protocol::scalars::Digest256;
            use std::fs::{OpenOptions, TryLockError};
            let (root, state, _host, file) = setup();
            let paired = state.paired().await.unwrap();
            let drafts = state.paired_drafts();
            drafts.write_main(&paired, None, &file).unwrap();
            let mut marked = file.clone();
            marked.last_unknown_discard = Some(DraftReadCondition {
                action_id: ActionId::new(kr_ipc::new_uuid()),
                payload_digest: Digest256::from_bytes([57; 32]),
            });
            let path = drafts.path(key_of_file(&file)).unwrap();
            let bytes = std::fs::read(&path).unwrap();
            let lock = root.path().join("paired-drafts.lock");
            let peer = OpenOptions::new()
                .read(true)
                .write(true)
                .open(&lock)
                .unwrap();
            let permitted = || {
                assert!(
                    matches!(
                        kr_flush::lock::try_exclusive(&peer),
                        Err(TryLockError::WouldBlock)
                    ),
                    "the worker changed the record outside the file lock"
                );
                assert!(
                    drafts.publication.try_lock().is_err(),
                    "the worker checked permission outside publication"
                );
                true
            };
            assert_eq!(
                drafts
                    .replace_exact(&file, &marked, || false)
                    .unwrap_err()
                    .code,
                ErrorCode::PermissionDenied
            );
            assert_eq!(
                drafts.remove_exact(&file, || false).unwrap_err().code,
                ErrorCode::PermissionDenied
            );
            assert_eq!(std::fs::read(&path).unwrap(), bytes);
            let different = DraftFile {
                device_id: DeviceId::new(kr_ipc::new_uuid()),
                ..file.clone()
            };
            assert!(drafts.replace_exact(&file, &different, || true).is_err());
            assert!(!drafts.path(key_of_file(&different)).unwrap().exists());
            drafts.replace_exact(&file, &marked, permitted).unwrap();
            let current = std::fs::read(&path).unwrap();
            assert_ne!(current, bytes);
            assert!(
                drafts.replace_exact(&file, &file, || true).is_err(),
                "a stale worker replaced a changed mark"
            );
            assert!(
                drafts.remove_exact(&file, || true).is_err(),
                "a stale worker removed a changed mark"
            );
            assert_eq!(std::fs::read(&path).unwrap(), current);
            let cleaning = drafts.withdraw(file.device_id);
            assert!(
                drafts.replace_exact(&marked, &file, || true).is_err(),
                "the worker wrote during cleanup"
            );
            assert!(
                drafts.remove_exact(&marked, || true).is_err(),
                "the worker removed during cleanup"
            );
            drop(cleaning);
            drafts.remove_exact(&marked, permitted).unwrap();
            assert!(!path.exists());
            kr_flush::lock::try_exclusive(&peer).expect("the guard ended");
            kr_flush::lock::release(&peer).unwrap();
            assert!(lock.is_file());
        }

        #[tokio::test]
        async fn a_staged_writer_rechecks_the_original_after_another_app_saves() {
            let (_root, state, _host, file) = setup();
            let paired = state.paired().await.unwrap();
            let drafts = state.paired_drafts();
            drafts.write_main(&paired, None, &file).unwrap();
            let other = Drafts::default();
            other.keep_at(drafts.root().unwrap());
            let staged = drafts.staged.get_or_init(Default::default);
            let writer = std::thread::spawn({
                let store = Arc::clone(&drafts);
                let before = file.clone();
                let link = paired.clone();
                move || {
                    let after = DraftFile {
                        revision: Some(DraftRevision::new(9)),
                        ..before.clone()
                    };
                    store.write_main(&link, Some(&before), &after)
                }
            });
            staged.until_passed(1).await;
            let next = DraftFile {
                revision: Some(DraftRevision::new(10)),
                ..file.clone()
            };
            let saved = other.replace_exact(&file, &next, || true);
            staged.release();
            saved.unwrap();
            let result = writer.join().unwrap();
            assert!(
                result.is_err(),
                "the outdated staged rename replaced another application's draft"
            );
            assert_eq!(result.unwrap_err().code, ErrorCode::DraftConflict);
            assert_eq!(drafts.entry(&paired, file.session_id).unwrap(), Some(next));
            assert_eq!(
                std::fs::read_dir(drafts.root().unwrap()).unwrap().count(),
                1
            );
            assert!(
                drafts.write_main(&paired, None, &file).is_err(),
                "a first write replaced an existing file"
            );
        }

        #[tokio::test]
        async fn forget_does_not_delete_a_replacement_after_its_directory_read() {
            let (_root, state, host, file) = setup();
            let paired = state.paired().await.unwrap();
            let drafts = state.paired_drafts();
            drafts.write_main(&paired, None, &file).unwrap();
            let other = Drafts::default();
            other.keep_at(drafts.root().unwrap());
            let removing = drafts.removing.get_or_init(Default::default);
            let pending = std::thread::spawn(move || forget(&state, &host, Ending::Gone));
            removing.until_passed(1).await;
            let next = DraftFile {
                revision: Some(DraftRevision::new(17)),
                ..file.clone()
            };
            let saved = other.replace_exact(&file, &next, || true);
            removing.release();
            saved.unwrap();
            pending.join().unwrap();
            assert!(
                drafts.kept(&paired, file.session_id).unwrap().made,
                "Forget removed a replacement after scanning"
            );
            assert_eq!(drafts.entry(&paired, file.session_id).unwrap(), Some(next));
            assert!(!drafts.may_publish_for_test(&paired));
        }

        #[tokio::test]
        async fn a_lock_open_failure_preserves_the_original_and_cleans_the_stage() {
            let (root, state, _host, file) = setup();
            let paired = state.paired().await.unwrap();
            let drafts = state.paired_drafts();
            drafts.seed(&file);
            let path = drafts.path(key_of_file(&file)).unwrap();
            let bytes = std::fs::read(&path).unwrap();
            let lock = root.path().join("paired-drafts.lock");
            std::fs::create_dir(&lock).unwrap();
            let next = DraftFile {
                revision: Some(DraftRevision::new(15)),
                ..file.clone()
            };
            assert!(
                drafts.write_main(&paired, Some(&file), &next).is_err(),
                "a write bypassed the unavailable lock"
            );
            assert!(
                drafts.remove_main(&paired, &file).is_err(),
                "a removal bypassed the unavailable lock"
            );
            assert_eq!(std::fs::read(&path).unwrap(), bytes);
            assert_eq!(
                std::fs::read_dir(drafts.root().unwrap()).unwrap().count(),
                1
            );
            std::fs::remove_dir(&lock).unwrap();
            drafts.write_main(&paired, Some(&file), &next).unwrap();
            drafts.remove_main(&paired, &next).unwrap();
            assert!(!path.try_exists().unwrap());
        }

        #[tokio::test]
        async fn a_delayed_save_cannot_overwrite_an_unrecognised_layout() {
            let (_root, state, _host, file) = setup();
            let paired = state.paired().await.unwrap();
            let drafts = state.paired_drafts();
            drafts.write_main(&paired, None, &file).unwrap();
            let path = drafts.path(key_of_file(&file)).unwrap();
            let opaque = b"future draft";
            std::fs::write(&path, opaque).unwrap();
            assert!(drafts.write_main(&paired, Some(&file), &file).is_err());
            assert!(drafts.remove_main(&paired, &file).is_err());
            assert_eq!(std::fs::read(&path).unwrap(), opaque);
        }

        // Remove from phone must not report success while the file stays: a record that cannot be
        // read is not a record that is gone.
        #[tokio::test]
        async fn remove_from_phone_fails_where_the_record_cannot_be_read() {
            let (_root, state, _host, file) = setup();
            let paired = state.paired().await.unwrap();
            let drafts = state.paired_drafts();
            let who = paired.who();
            let shown = confirmation(&file);
            drafts.write_main(&paired, None, &file).unwrap();
            let path = drafts.path(key_of_file(&file)).unwrap();
            let bytes = std::fs::read(&path).unwrap();

            // A directory under the record's own name cannot be read, as any user, root included.
            std::fs::remove_file(&path).unwrap();
            std::fs::create_dir(&path).unwrap();
            let failed = drafts
                .remove_local(&who, file.session_id, &shown, None, || true)
                .expect_err("the press reported a removal of a file that stays");
            assert_eq!(failed.code, ErrorCode::ResourceUnavailable);
            assert!(path.is_dir(), "the file is no longer named where it was");

            // A readable record is removed, whatever else in the folder cannot be read.
            std::fs::remove_dir(&path).unwrap();
            std::fs::write(&path, &bytes).unwrap();
            let stranger = drafts.path(Uuid::from_bytes([9; 16])).unwrap();
            std::fs::create_dir(&stranger).unwrap();
            drafts
                .remove_local(&who, file.session_id, &shown, None, || true)
                .unwrap();
            assert!(!path.exists());
            assert!(stranger.is_dir());

            // A record that is absent, with nothing unreadable beside it, leaves nothing to remove.
            std::fs::remove_dir(&stranger).unwrap();
            drafts
                .remove_local(&who, file.session_id, &shown, None, || true)
                .unwrap();
        }
    }
}
