//! The transfer service: uploads, attachment handles, drafts, read grants, recovery and sweeps.
//!
//! One service per environment. It owns `transfers.sqlite`, the private staging area and the
//! authorised directories every transfer resolves through. The methods are synchronous: they talk
//! to SQLite and to files, so a host on an asynchronous runtime performs them on a blocking task
//! rather than pretending the work is not there.
//!
//! The separations section 12 and section 14 require are structural here, not conventions.
//!
//! * [`TransferService::upload_finish`] publishes a handle. It does not touch a draft.
//! * [`TransferService::draft_add_attachment`] binds a handle to a draft and records that the
//!   adapter was asked. It does not submit anything, and a failed insertion leaves both the draft
//!   and the published attachment exactly where they were.
//! * Submission is [`TransferService::record_prompt`], which only changes what retention applies.
//!   Acceptance by the agent is [`TransferService::record_insertion_outcome`] with upstream
//!   evidence, and nothing else sets it.

use std::collections::BTreeSet;
use std::ops::ControlFlow;
use std::path::Path;
use std::sync::{Arc, Mutex};

use kr_flush::NameKind;
use kr_ipc::paths::EnvironmentPaths;
use kr_protocol::error::ErrorCode;
use kr_protocol::ids::{
    ActionId, ActorId, AgentBindingRevision, ApplicationInstanceId, DraftId, DraftRevision,
    EnvironmentId, GrantId, SessionId, TransferId,
};
use kr_protocol::insertion::{
    BindingFacts, DraftFacts, DraftSubmission, InsertionBegin, InsertionClaim, InsertionReport,
    MAX_INSERTION_REPORT_BYTES, PasteBegin, PasteReport, PasteReported, PasteSettlement,
    ReportedOutcome,
};
use kr_protocol::paste::{InputPasteReadParams, InputPasteReadResult};
use kr_protocol::scalars::{Bytes, Digest256, Nullable, TimestampMs, U64, Uuid};
use kr_protocol::transfer::{
    AgentDraftAddAttachmentParams, AgentDraftAddAttachmentResult, AttachmentHandle,
    AttachmentPreview, AttachmentReadGrant, ChunkBitmap, ChunkLayout, DOWNLOAD_SNAPSHOT_LIFETIME,
    DraftAttachment, DraftCreateParams, DraftCreateResult, DraftDiscardParams, DraftDiscardResult,
    DraftReadParams, DraftReadResult, DraftRecord, DraftState, DraftUpdateParams,
    DraftUpdateResult, InsertionMethod, InsertionState, MAX_MEDIA_TYPE_LEN,
    MAX_ORIGINAL_FILE_NAME_LEN, SessionImage, SessionImagesCursor, SessionImagesResult,
    UNFINISHED_UPLOAD_LIFETIME, UNUSED_ATTACHMENT_LIFETIME, UploadBeginParams, UploadBeginResult,
    UploadCancelParams, UploadCancelResult, UploadChunkParams, UploadChunkResult,
    UploadFinishParams, UploadFinishResult, UploadState, UploadStatusParams, UploadStatusResult,
};

use crate::authority::{AuthorisedDirectory, AuthorisedFile, ObjectPolicy, RelativeName};
use crate::clock::Clock;
use crate::error::{Result, TransferError};
use crate::prompt_markers::Carried;
use crate::staging::{StagingArea, StorageName};
use crate::store::{
    ActionFailure, ActionOutcome, ActionRecord, BindingRow, DraftRow, GrantRow, Limits, Noting,
    PasteRecord, PasteRow, RetainedAction, ScopeRow, SnapshotState, Store, UploadRow,
};

/// How long a narrow read grant over one attachment lives.
///
/// Long enough for an adapter to hand the path to an agent and for the agent to open it; short
/// enough that a grant left behind stops naming anything.
pub const READ_GRANT_LIFETIME_MS: u64 = 15 * 60 * 1000;

/// How large a read is when the service walks a whole file.
const READ_BUFFER_LEN: usize = 256 * 1024;

/// How many candidates a read of a session's images takes from the store of prompt markers at a
/// time: the journal is asked about each, and a batch the journal rejects wholly is followed by
/// the next.
const SESSION_IMAGES_BATCH: usize = 32;

/// What a host tells the sweep about retention: its sessions' and its own clock's.
///
/// A submitted attachment follows its session's retention policy rather than the seven-day
/// unused-attachment window, and the transfer service is not the owner of that policy. The host
/// answers for its own sessions.
///
/// The sweep asks once, after it has read the attachments, and about exactly the sessions those
/// attachments name. What the host answers is a view taken after those attachments were read, so
/// every session they name was already one the host knew when it answered. An attachment that is
/// submitted to some other session after the question was asked is not judged by the answer.
///
/// Everything else the sweep lets go of it lets go of by the wall clock, and whether that clock
/// can be believed is the host's to say: the service reads the time, and the host owns the
/// contract that decides what a reading is worth.
pub trait SessionRetention {
    /// Returns those of `sessions` whose retention still covers what was submitted to them.
    ///
    /// # Errors
    ///
    /// Returns a failure when the host cannot tell. The sweep then stops, because it reads a
    /// session the host does not list as one that has ended and removes what was submitted to it,
    /// and declining to delete is the answer that cannot lose a file.
    fn retained(&self, sessions: &BTreeSet<SessionId>) -> Result<BTreeSet<SessionId>>;

    /// Returns whether the host can prove where its wall clock stands at `reading`.
    ///
    /// `reading` is the service's own reading of the wall clock. The sweep expires a transfer, and
    /// forgets a de-duplication record, by counting a retention from a reading of it. A clock that
    /// went backwards and has not been established again makes a reading worth nothing: a record
    /// stamped while it was wrong looks older, or younger, than it is. While this answers no, the
    /// sweep lets go of nothing that only the wall clock says is old, and every other part of it
    /// still runs.
    ///
    /// Asked once for each part of the sweep that has something due by the service's own reading,
    /// before that part lets go of anything: a sweep with nothing to let go of costs the host
    /// nothing. The part counts from the earlier of `reading` and one taken after the answer.
    fn clock_is_proven(&self, reading: TimestampMs) -> bool;
}

/// A retention that keeps every submitted attachment with its session, and takes the service's own
/// clock as proven.
///
/// What a host uses before it has a retention policy to apply: declining to delete a submitted
/// attachment is the answer that cannot lose a file, and a host with no time contract has nothing
/// better to say about the clock than what the service reads.
#[derive(Clone, Copy, Debug, Default)]
pub struct RetainEverything;

impl SessionRetention for RetainEverything {
    fn retained(&self, sessions: &BTreeSet<SessionId>) -> Result<BTreeSet<SessionId>> {
        Ok(sessions.clone())
    }

    fn clock_is_proven(&self, _reading: TimestampMs) -> bool {
        true
    }
}

/// What a paired device is held to and shown when it reserves an upload.
///
/// The person at this machine passes none: they are held to no count of staged uploads and are
/// told the environment's staged total.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeviceView {
    /// How many uploads the device may keep staged ([`crate::store::Store::staged_uploads`] counts them). A
    /// device at the limit is refused the next reservation until an upload ends.
    pub staged_upload_limit: u64,
}

/// What one expiry sweep did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Sweep {
    /// Unfinished uploads that outlived the twenty-four-hour window.
    pub expired_uploads: usize,
    /// Published attachments whose retention has ended.
    pub expired_attachments: usize,
    /// Download snapshots that outlived their expiry.
    pub expired_snapshots: usize,
    /// Payloads of closed transfers that were still on disk and have now been removed.
    pub removed_payloads: usize,
    /// Payloads that still could not be removed. Their bytes stay charged.
    pub unremovable_payloads: usize,
    /// Action claims whose effect had settled and whose result is now recorded.
    pub resolved_claims: usize,
    /// De-duplication records older than the protocol's retention.
    pub forgotten_actions: usize,
}

/// What one recovery pass resolved.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Recovery {
    /// Publications that were interrupted after verification and have now completed.
    pub completed_publications: usize,
    /// Publications whose payload is gone, or is no longer the bytes that were verified, and are
    /// now invalidated.
    pub unresolved_publications: usize,
    /// Action claims whose effect finished without their result being recorded.
    pub resolved_claims: usize,
    /// Snapshots whose construction an earlier daemon never finished, now failed and released.
    pub interrupted_snapshots: usize,
    /// Payloads of closed uploads that were still on disk and have now been removed.
    pub removed_payloads: usize,
    /// Payloads that still could not be removed. Their bytes stay charged and the next pass
    /// tries again.
    pub unremovable_payloads: usize,
    /// Payloads no row accounted for at all, removed by reconciliation.
    pub orphans_removed: usize,
}

/// The action one mutation is performed under.
///
/// A mutation whose idempotency is its action identifier commits this together with the state it
/// changes, in one transaction. A second attempt at the same action therefore finds the first
/// already recorded and changes nothing, whether it arrives after the reply was lost or beside it
/// on another connection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Action {
    /// The actor performing it.
    pub actor_id: ActorId,
    /// The durable operation identity.
    pub action_id: Uuid,
    /// The method being performed.
    pub method: String,
    /// The digest of the payload it was submitted with.
    pub payload_digest: Digest256,
    /// What the host asks of it where it begins an effect.
    pub admission: Admission,
}

/// What a host asks of a mutation where it begins a new effect.
///
/// The service takes its own lock and opens its own transaction, after whatever the host checked
/// before calling it, and either can wait. So the host's question is asked here, inside the lock,
/// at each place a mutation begins an effect that is new: before its first write, and again around
/// the commit that makes the effect durable. An answer a call has already given, from the record
/// an earlier attempt left, is not a new effect, and neither is finishing a publication or a
/// cancellation whose claim is already committed: those carry out what an admission that stood
/// then began, and a registration withdrawn since is withdrawn by the barrier that follows it.
///
/// The service has one connection to its store, held behind its own lock, and opened only by the
/// daemon that holds the environment; no other writer can hold the store while a call holds that
/// lock, so the wait for the store's transaction is the wait for the lock this asks inside.
pub trait AdmissionHook: Send + Sync {
    /// Asks whether the admission the mutation arrived under still stands, before its first write.
    ///
    /// # Errors
    ///
    /// Returns the refusal the host's check gave: nothing has been written.
    fn ask(&self) -> std::result::Result<(), kr_protocol::error::ProtocolError>;

    /// Runs `commit`, which makes one new effect durable, with the admission held standing across
    /// it, or refuses without running it.
    ///
    /// `commit` is synchronous, is one store transaction (including its sync to disk) and takes no
    /// lock of the host's, and nothing else is asked of the hook from inside it.
    ///
    /// # Errors
    ///
    /// Returns the refusal the host's check gave: `commit` did not run.
    fn run(
        &self,
        commit: &mut dyn FnMut(),
    ) -> std::result::Result<(), kr_protocol::error::ProtocolError>;
}

/// The question a host asks of a mutation ([`AdmissionHook`]), or none.
#[derive(Clone, Default)]
pub struct Admission(Option<Arc<dyn AdmissionHook>>);

impl Admission {
    /// An admission that asks the host `hook`.
    #[must_use]
    pub fn new(hook: Arc<dyn AdmissionHook>) -> Self {
        Self(Some(hook))
    }

    /// An admission that asks nothing, for a caller whose action carries none.
    #[must_use]
    pub const fn none() -> Self {
        Self(None)
    }

    /// Asks before the first write of a new effect.
    fn ask(&self) -> Result<()> {
        match &self.0 {
            Some(hook) => hook.ask().map_err(TransferError::NotAdmitted),
            None => Ok(()),
        }
    }

    /// Runs the one commit of a new effect with the admission held across it.
    fn commit<T>(&self, work: impl FnOnce() -> Result<T>) -> Result<T> {
        let Some(hook) = &self.0 else {
            return work();
        };
        let mut work = Some(work);
        let mut outcome: Option<Result<T>> = None;
        hook.run(&mut || {
            if let Some(work) = work.take() {
                outcome = Some(work());
            }
        })
        .map_err(TransferError::NotAdmitted)?;
        outcome.unwrap_or_else(|| {
            Err(TransferError::store(
                "the commit of an admitted effect did not run",
            ))
        })
    }
}

impl std::fmt::Debug for Admission {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_tuple("Admission")
            .field(&self.0.is_some())
            .finish()
    }
}

impl PartialEq for Admission {
    fn eq(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (None, None) => true,
            (Some(held), Some(other)) => Arc::ptr_eq(held, other),
            _ => false,
        }
    }
}

impl Eq for Admission {}

/// Asks the admission `action` carries, before the first write of a new effect. A call that
/// carries no action asks nothing.
fn ask_admission(action: Option<&Action>) -> Result<()> {
    action.map_or(Ok(()), |action| action.admission.ask())
}

/// Runs the commit of a new effect under the admission `action` carries.
fn commit_admitted<T>(action: Option<&Action>, work: impl FnOnce() -> Result<T>) -> Result<T> {
    match action {
        Some(action) => action.admission.commit(work),
        None => work(),
    }
}

impl Action {
    /// Builds the row this action is retained as, with the result it produced.
    fn retained(&self, result: Vec<u8>, recorded_at_ms: TimestampMs) -> RetainedAction {
        RetainedAction {
            actor_id: self.actor_id.clone(),
            action_id: self.action_id,
            method: self.method.clone(),
            payload_digest: self.payload_digest,
            subject: None,
            result: Some(result),
            failure: None,
            recorded_at_ms,
        }
    }

    /// Builds the row this action is claimed as, for an effect whose result comes later.
    ///
    /// A publication and a cancellation are each more than one step, and the claim belongs to the
    /// first: there is no handle to record yet, and no bytes have been released yet. The transfer
    /// it acts on is recorded with it, so an interrupted claim is resolvable from that transfer's
    /// own state. The result is filled in when the last step has happened.
    fn claimed_for(&self, transfer_id: TransferId, recorded_at_ms: TimestampMs) -> RetainedAction {
        RetainedAction {
            actor_id: self.actor_id.clone(),
            action_id: self.action_id,
            method: self.method.clone(),
            payload_digest: self.payload_digest,
            subject: Some(transfer_id),
            result: None,
            failure: None,
            recorded_at_ms,
        }
    }

    /// Builds the row this action is retained as when its effect ends in `refusal`, which the
    /// same transaction records beside the state the effect changed.
    fn refused(
        &self,
        transfer_id: TransferId,
        refusal: &TransferError,
        recorded_at_ms: TimestampMs,
    ) -> RetainedAction {
        RetainedAction {
            failure: Some(ActionFailure {
                code: refusal.code().as_str().to_owned(),
                detail: refusal.to_string(),
            }),
            ..self.claimed_for(transfer_id, recorded_at_ms)
        }
    }
}

/// Reads one action's record through a journal lock the caller already holds.
///
/// The same three answers as [`TransferService::recorded`], for the callers that have to decide
/// under the lock their mutation holds rather than before it.
fn recorded_with<T: serde::de::DeserializeOwned + serde::Serialize>(
    store: &Store,
    action: Option<&Action>,
) -> Result<Recorded<T>> {
    let Some(action) = action else {
        return Ok(Recorded::Absent);
    };
    let Some(record) = store.retained_action(&action.actor_id, action.action_id)? else {
        return Ok(Recorded::Absent);
    };
    if record.method != action.method || record.payload_digest != action.payload_digest {
        return Err(TransferError::IdConflict {
            action: action.action_id.to_string(),
            method: record.method,
        });
    }
    match (record.result, record.error_code) {
        (Some(result), _) => Ok(Recorded::Answered(
            kr_cbor::from_canonical_slice(&result, &kr_cbor::Limits::DEFAULT)
                .map_err(TransferError::store)?,
        )),
        // The failure this action produced, under the code it produced. A repeat is owed what
        // happened, not a fresh refusal in a different category.
        (None, Some(code)) => {
            let failure = kr_protocol::error::KeptFailure::read(&code, |shown| {
                record.error_detail.unwrap_or_else(|| {
                    format!("action {} was recorded as {shown}", action.action_id)
                })
            });
            Err(TransferError::Retained {
                code: failure.code,
                detail: failure.detail,
            })
        }
        (None, None) => Ok(Recorded::Claimed),
    }
}

/// The method name `upload.finish` is retained under.
const UPLOAD_FINISH: &str = "upload.finish";
/// The method name `upload.cancel` is retained under.
const UPLOAD_CANCEL: &str = "upload.cancel";

/// What a claim's outcome turned out to be.
enum Settled {
    /// The effect produced this encoded result.
    Result(Vec<u8>),
    /// The effect ended as this refusal.
    Failure(ErrorCode, String),
}

/// What this actor's record of one action says.
enum Recorded<T> {
    /// The action produced this answer, and every copy of it is owed the same one.
    Answered(T),
    /// The action has claimed its effect and its result is not recorded yet.
    Claimed,
    /// This actor has no record of the action.
    Absent,
}

/// What a re-read says about the bytes behind a payload whose identity was checked.
enum PayloadIntegrity {
    /// The bytes are the ones the publication recorded.
    Verified,
    /// The identity is the recorded one and the bytes are not. The detail says what was found.
    Altered(String),
}

impl PayloadIntegrity {
    /// Reads a payload back through the handle whose identity was already checked.
    ///
    /// Identity is the cheap first gate, and it answers one question: was this object replaced by
    /// one the filesystem gave a different identifier? It does not say the object was not rewritten
    /// in place, and on a filesystem that hands a new file the identifier a removal has just freed
    /// it does not say the object was not replaced either. The digest is what decides, and this is
    /// where it is compared.
    ///
    /// The handle is the one the identity was read from, so the bytes hashed here belong to the
    /// object that passed that gate rather than to whatever the name resolves to now.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StagingUnavailable`] when the read fails. A read that fails says
    /// nothing about the bytes, which is why it is not an answer about them.
    fn of(file: &mut AuthorisedFile, byte_len: u64, digest: Digest256) -> Result<Self> {
        let (found, length) = digest_of(file)?;
        if length != byte_len || found != digest {
            return Ok(Self::Altered(format!(
                "the payload is {length} bytes with a different digest, and the verification \
                 recorded {byte_len}: these are not the bytes that were verified"
            )));
        }
        Ok(Self::Verified)
    }
}

/// What a mutation names in its parameters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Subject {
    /// A transfer.
    Transfer(TransferId),
    /// A draft.
    Draft(DraftId),
}

/// The subject a stored transfer or draft belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StoredSubject {
    /// The environment that owns it.
    pub environment_id: EnvironmentId,
    /// The session it is bound to, when it has one.
    pub session_id: Option<kr_protocol::ids::SessionId>,
    /// The application it targets, when it has one.
    pub application_instance_id: Option<kr_protocol::ids::ApplicationInstanceId>,
}

/// A retained mutation outcome.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RetainedOutcome {
    /// The mutation succeeded, and this is the canonically encoded result it returned.
    Ok(Vec<u8>),
    /// The mutation failed, and this is the error it returned.
    Error {
        /// The stable protocol code.
        code: ErrorCode,
        /// The message.
        detail: String,
    },
}

/// What a test does at one of the points a call can be stopped at.
#[cfg(feature = "testing")]
pub(crate) type RaceHookCallback = dyn Fn(&mut Store, TransferId) + Send + Sync;

#[cfg(feature = "testing")]
#[derive(Clone)]
pub(crate) struct RaceHook(pub(crate) Arc<RaceHookCallback>);

#[cfg(feature = "testing")]
impl core::fmt::Debug for RaceHook {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("RaceHook(..)")
    }
}

/// What a test does in a sweep once the host has answered about its clock.
#[cfg(feature = "testing")]
pub(crate) type ClockAnswerHookCallback = dyn Fn(&TransferService) + Send + Sync;

#[cfg(feature = "testing")]
#[derive(Clone)]
pub(crate) struct ClockAnswerHook(pub(crate) Arc<ClockAnswerHookCallback>);

#[cfg(feature = "testing")]
impl core::fmt::Debug for ClockAnswerHook {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("ClockAnswerHook(..)")
    }
}

/// What a test does with the result a call is about to record on its claim.
#[cfg(feature = "testing")]
pub(crate) type CompletionHookCallback = dyn Fn(&Store, &Action, &[u8]) + Send + Sync;

#[cfg(feature = "testing")]
#[derive(Clone)]
pub(crate) struct CompletionHook(pub(crate) Arc<CompletionHookCallback>);

#[cfg(feature = "testing")]
impl core::fmt::Debug for CompletionHook {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("CompletionHook(..)")
    }
}

/// Where a test can stop a finish to do what another request could do at that point.
#[cfg(feature = "testing")]
#[derive(Clone, Copy, Debug)]
enum RacePoint {
    /// After the state was read and before the journal is taken to decide from it.
    Finish,
    /// After the checks and before the staged file is opened.
    StagedOpen,
    /// After the staged file was verified and before the publication is claimed.
    PostVerification,
}

/// The hooks a test sets on a service.
///
/// Another request's step between two of a call's own cannot be produced on demand by running two
/// threads, so a test stops the call at the point and does the step itself, with the journal held,
/// and the call goes on from what it left. They exist only with the `testing` feature.
#[cfg(feature = "testing")]
#[derive(Debug, Default)]
pub(crate) struct RaceHooks {
    finish: std::sync::RwLock<Option<RaceHook>>,
    staged_open: std::sync::RwLock<Option<RaceHook>>,
    post_verification: std::sync::RwLock<Option<RaceHook>>,
    completion: std::sync::RwLock<Option<CompletionHook>>,
    /// Runs in a sweep once the host has said it can prove its clock, before the sweep takes the
    /// journal to forget what is old. No journal guard is held when it runs.
    after_the_clock_answer: std::sync::RwLock<Option<ClockAnswerHook>>,
    /// Runs at each point of the staging of an offered file's copy, with no guard held.
    pub(crate) offer_hold: std::sync::RwLock<Option<crate::download::OfferHold>>,
}

/// The transfer service of one environment.
#[derive(Debug)]
pub struct TransferService {
    pub(crate) environment_id: EnvironmentId,
    pub(crate) store: Mutex<Store>,
    pub(crate) staging: StagingArea,
    /// Serialises the operations that move or remove a payload file.
    ///
    /// Publishing, resolving an interrupted publication, cancelling and sweeping all decide from
    /// which name holds a file and then act on it. Two of them at once could each see a different
    /// half of the other's work: one renames while the other looks at both names and concludes the
    /// file is gone. This is the boundary that stops that. It is always taken **before** the
    /// journal's lock and never after, which is what keeps the two from deadlocking.
    pub(crate) payloads: Mutex<()>,
    pub(crate) clock: Arc<dyn Clock>,
    /// Set to stage every snapshot by copying its bytes, even where the filesystem clones.
    pub(crate) copy_snapshots: std::sync::atomic::AtomicBool,
    /// The largest file an offer's snapshot may hold, in bytes.
    pub(crate) offer_cap: std::sync::atomic::AtomicU64,
    #[cfg(feature = "testing")]
    pub(crate) race_hooks: RaceHooks,
}

impl TransferService {
    /// Whether this environment's transfer store holds a record of the actor's action, read
    /// through a connection of its own that waits for nothing the service is doing.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the store cannot be read.
    pub fn holds_action(
        paths: &EnvironmentPaths,
        actor_id: &kr_protocol::ids::ActorId,
        action_id: Uuid,
    ) -> Result<bool> {
        crate::store::Store::holds_action(
            &crate::staging::StagingArea::store_path(paths),
            actor_id,
            action_id,
        )
    }

    /// Opens the service for an environment, creating its store and staging area on first use,
    /// against the clock the host supplies.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] or [`TransferError::StagingUnavailable`] when
    /// either cannot be prepared.
    pub fn with_clock(paths: &EnvironmentPaths, clock: Arc<dyn Clock>) -> Result<Self> {
        let root = StagingArea::prepare_root(paths)?;
        let mut store = Store::open(StagingArea::store_path(paths), paths.environment_id())?;
        let staging_name = store.staging_name(&StagingArea::random_name(), Limits::default())?;
        // The directory is decided against what the journal recorded before anything is created
        // in it.
        let (staging, settled) =
            StagingArea::open(&root, &staging_name, store.staging_identity()?)?;
        // The staging directory's own identity is recorded the first time it is opened and checked
        // every time after. A directory replaced at the same name is refused rather than used:
        // the name is not a secret, and what makes this area this environment's is the object.
        // The directory is checked together with the filesystem it was recorded on, so another
        // filesystem that gives it the recorded inode is refused as well. The same directory on a
        // filesystem that is numbered differently since (a container that started again) is the
        // recorded one, and what was recorded under the old number moves to the new one, so that
        // the payloads recorded beside it are still the objects they were.
        match settled {
            Some(settled) => store.settle_staging(&settled)?,
            None => store.set_staging_identity(staging.recorded()?)?,
        }
        Ok(Self {
            environment_id: paths.environment_id(),
            store: Mutex::new(store),
            staging,
            payloads: Mutex::new(()),
            clock,
            copy_snapshots: std::sync::atomic::AtomicBool::new(false),
            offer_cap: std::sync::atomic::AtomicU64::new(kr_protocol::offer::OFFER_MAX_BYTES),
            #[cfg(feature = "testing")]
            race_hooks: RaceHooks::default(),
        })
    }

    /// Stops a sweep once the host has said it can prove its clock, before it takes the journal to
    /// forget what is old, and runs `hook` with no journal guard held.
    #[doc(hidden)]
    #[cfg(feature = "testing")]
    pub fn set_after_the_clock_answer_hook<F>(&self, hook: F)
    where
        F: Fn(&TransferService) + Send + Sync + 'static,
    {
        *self
            .race_hooks
            .after_the_clock_answer
            .write()
            .expect("not poisoned") = Some(ClockAnswerHook(Arc::new(hook)));
    }

    /// Stops a finish after it read the state and before it decides from it, and runs `hook`.
    #[doc(hidden)]
    #[cfg(feature = "testing")]
    pub fn set_finish_race_hook<F>(&self, hook: F)
    where
        F: Fn(&mut Store, TransferId) + Send + Sync + 'static,
    {
        *self.race_hooks.finish.write().expect("not poisoned") = Some(RaceHook(Arc::new(hook)));
    }

    /// Removes the hook [`Self::set_finish_race_hook`] set.
    #[doc(hidden)]
    #[cfg(feature = "testing")]
    pub fn clear_finish_race_hook(&self) {
        *self.race_hooks.finish.write().expect("not poisoned") = None;
    }

    /// Stops a finish before it opens the staged file, and runs `hook`.
    #[doc(hidden)]
    #[cfg(feature = "testing")]
    pub fn set_staged_open_race_hook<F>(&self, hook: F)
    where
        F: Fn(&mut Store, TransferId) + Send + Sync + 'static,
    {
        *self.race_hooks.staged_open.write().expect("not poisoned") =
            Some(RaceHook(Arc::new(hook)));
    }

    /// Removes the hook [`Self::set_staged_open_race_hook`] set.
    #[doc(hidden)]
    #[cfg(feature = "testing")]
    pub fn clear_staged_open_race_hook(&self) {
        *self.race_hooks.staged_open.write().expect("not poisoned") = None;
    }

    /// Stops a finish after it verified the staged file, and runs `hook`.
    #[doc(hidden)]
    #[cfg(feature = "testing")]
    pub fn set_post_verification_race_hook<F>(&self, hook: F)
    where
        F: Fn(&mut Store, TransferId) + Send + Sync + 'static,
    {
        *self
            .race_hooks
            .post_verification
            .write()
            .expect("not poisoned") = Some(RaceHook(Arc::new(hook)));
    }

    /// Removes the hook [`Self::set_post_verification_race_hook`] set.
    #[doc(hidden)]
    #[cfg(feature = "testing")]
    pub fn clear_post_verification_race_hook(&self) {
        *self
            .race_hooks
            .post_verification
            .write()
            .expect("not poisoned") = None;
    }

    /// Stops a call that is about to record the result of its claim, and runs `hook` with the
    /// encoded result it was going to record.
    #[doc(hidden)]
    #[cfg(feature = "testing")]
    pub fn set_completion_hook<F>(&self, hook: F)
    where
        F: Fn(&Store, &Action, &[u8]) + Send + Sync + 'static,
    {
        *self.race_hooks.completion.write().expect("not poisoned") =
            Some(CompletionHook(Arc::new(hook)));
    }

    /// Removes the hook [`Self::set_completion_hook`] set.
    #[doc(hidden)]
    #[cfg(feature = "testing")]
    pub fn clear_completion_hook(&self) {
        *self.race_hooks.completion.write().expect("not poisoned") = None;
    }

    /// Runs the hook a test set for `point`, if it set one, with the journal held.
    #[cfg(feature = "testing")]
    fn race(&self, point: RacePoint, transfer_id: TransferId) -> Result<()> {
        let hooks = &self.race_hooks;
        let slot = match point {
            RacePoint::Finish => &hooks.finish,
            RacePoint::StagedOpen => &hooks.staged_open,
            RacePoint::PostVerification => &hooks.post_verification,
        };
        let hook = slot.read().expect("not poisoned").clone();
        if let Some(hook) = hook {
            let mut store = self.locked()?;
            (hook.0)(&mut store, transfer_id);
        }
        Ok(())
    }

    /// Stages every snapshot by copying its bytes, even where the filesystem offers a clone.
    ///
    /// The two ways of taking a snapshot make different promises, and the weaker one has to be
    /// reachable on a machine whose filesystem offers the stronger one: a qualification run that
    /// only ever clones never exercises what a copy has to prove about its source. Setting this
    /// asks for the copy. It changes nothing else, because a copy is what a filesystem without a
    /// clone does anyway.
    pub fn copy_snapshots(&self, on: bool) {
        self.copy_snapshots
            .store(on, std::sync::atomic::Ordering::Relaxed);
    }

    /// Returns the environment this service owns.
    #[must_use]
    pub const fn environment_id(&self) -> EnvironmentId {
        self.environment_id
    }

    /// Returns the staging area, for a caller that needs to name its directories.
    #[must_use]
    pub const fn staging(&self) -> &StagingArea {
        &self.staging
    }

    /// Returns the environment's configured limits.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the row cannot be read.
    pub fn limits(&self) -> Result<Limits> {
        self.locked()?.limits()
    }

    /// Replaces the environment's configured limits.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the row cannot be written.
    pub fn set_limits(&self, limits: Limits) -> Result<()> {
        self.locked()?.set_limits(limits)
    }

    /// Returns how many bytes this environment has staged.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the sums cannot be read.
    pub fn staged_byte_len(&self) -> Result<u64> {
        self.locked()?.staged_byte_len()
    }

    /// Registers a directory as an authorised read scope and returns its identity.
    ///
    /// The directory is opened once, here. Every read beneath it afterwards resolves through that
    /// handle, so a rename of the path never hands the scope an unrelated tree.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::Escape`] when the directory cannot be opened, or
    /// [`TransferError::StoreUnavailable`] when the row cannot be written.
    pub fn register_scope(&self, purpose: &str, root: &Path) -> Result<GrantId> {
        let directory = AuthorisedDirectory::open_root(self.environment_id, root)?;
        let scope_id = GrantId::new(kr_ipc::new_uuid());
        self.locked()?.register_scope(&ScopeRow {
            scope_id,
            environment_id: self.environment_id,
            root_path: directory.display_path().display().to_string(),
            root: directory.recorded()?,
            purpose: purpose.to_owned(),
            revoked: false,
        })?;
        Ok(scope_id)
    }

    /// Revokes a read scope, which stops further bytes from every transfer opened through it.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the row cannot be written.
    pub fn revoke_scope(&self, scope_id: GrantId) -> Result<()> {
        self.locked()?.revoke_scope(scope_id)
    }

    /// Reserves an upload's declared size and returns its identity, layout and expiry.
    ///
    /// The payload file is created before the row that names it, and the directory that names the
    /// file is flushed before the row is committed, so a record never claims a file the storage
    /// has not made durable.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::WrongEnvironment`] for another environment,
    /// [`TransferError::InvalidArgument`] for a size or a declaration this service will not accept,
    /// limit, or when a device already keeps as many uploads as it may, or
    /// [`TransferError::Concurrency`] when the caller already holds as many transfers as it may.
    ///
    /// `device` is what a paired device is held to and shown. The answer tells a device how many
    /// bytes its own principal has staged and a refusal for the environment's bytes names the
    /// environment's limit and nothing another principal holds; the person at this machine, who
    /// passes none, is told the environment's total.
    pub fn upload_begin(
        &self,
        actor: &ActorId,
        params: &UploadBeginParams,
        action: Option<&Action>,
        device: Option<DeviceView>,
    ) -> Result<UploadBeginResult> {
        self.check_environment(params.environment_id)?;
        let declared = params.declared_byte_len.get();
        check_media_type(&params.declared_media_type)?;
        check_original_name(&params.original_file_name)?;
        let now = self.clock.now_ms();
        let transfer_id = TransferId::new(kr_ipc::new_uuid());
        let storage = StorageName::derive(transfer_id, &params.original_file_name);
        let expires_at_ms =
            TimestampMs::new(now.get().saturating_add(UNFINISHED_UPLOAD_LIFETIME.get()));
        let layout = ChunkLayout::for_length(declared);
        let mut store = self.locked()?;
        let limits = store.limits()?;
        if declared > limits.max_file_len {
            return Err(TransferError::QuotaExceeded {
                detail: format!(
                    "a file is at most {} bytes in this environment, and this one declares \
                     {declared}",
                    limits.max_file_len
                ),
            });
        }
        // These two refusals are the ones a first attempt at this same action could have caused:
        // it holds the transfer slot, and it charged the bytes. So they are answered from the
        // record when there is one, rather than telling a retry that its own reservation is in
        // the way.
        let open = store.open_transfers(actor)?;
        if open >= limits.max_concurrent_transfers {
            let refusal = TransferError::Concurrency {
                detail: format!(
                    "this device already holds {open} of {} concurrent transfers; finish or cancel \
                     one first",
                    limits.max_concurrent_transfers
                ),
            };
            drop(store);
            return self.refuse_unless_performed(action, refusal);
        }
        if let Some(device) = device {
            let kept = store.staged_uploads(actor)?;
            if kept >= device.staged_upload_limit {
                let refusal = TransferError::QuotaExceeded {
                    detail: format!(
                        "this device keeps {kept} of the {} uploads it may have staged: cancel an \
                         upload that is still receiving, send the files that are waiting to a \
                         session, or let an unused file expire, which it does after {} days",
                        device.staged_upload_limit,
                        UNUSED_ATTACHMENT_LIFETIME.get() / (24 * 60 * 60 * 1000)
                    ),
                };
                drop(store);
                return self.refuse_unless_performed(action, refusal);
            }
        }
        let staged = store.staged_byte_len()?;
        let after = staged.saturating_add(declared);
        if after > limits.max_staged_len {
            // A device is told the environment's limit and not what anyone else holds of it.
            let detail = if device.is_some() {
                format!(
                    "this environment stages at most {} bytes in all, and the {declared} this \
                     upload declares do not fit in what is left of that",
                    limits.max_staged_len
                )
            } else {
                format!(
                    "this environment has {staged} of {} staged bytes, and {declared} more would \
                     exceed it",
                    limits.max_staged_len
                )
            };
            let refusal = TransferError::QuotaExceeded { detail };
            drop(store);
            return self.refuse_unless_performed(action, refusal);
        }
        // What a device is shown is the bytes its own principal has staged, this reservation
        // included, and not the environment's.
        let shown = match device {
            Some(_) => store.staged_byte_len_of(actor)?.saturating_add(declared),
            None => after,
        };
        // Everything above wrote nothing. A repeat of an action this service already performed is
        // answered from its record, which is no new effect, and anything else asks the host here,
        // under the lock, before the staging file is created: the file is the first write.
        if let Recorded::Answered(answered) = recorded_with(&store, action)? {
            return Ok(answered);
        }
        ask_admission(action)?;
        // The payload file exists before the row does, so a row can never name a file that was
        // refused, and the exclusive create is what proves the name was unused.
        let incomplete = storage.incomplete()?;
        let file = self.staging.incomplete().create_new(&incomplete)?;
        let payload_identity = file.identity();
        drop(file);
        self.staging.incomplete().sync(NameKind::File)?;
        let result = UploadBeginResult {
            transfer_id,
            environment_id: params.environment_id,
            layout,
            received_chunks: ChunkBitmap::empty(layout.chunk_count.get()).encode(),
            expires_at_ms,
            staged_byte_len: U64::new(shown),
            staged_byte_limit: U64::new(limits.max_staged_len),
        };
        let retained = match action {
            Some(action) => Some(action.retained(
                kr_cbor::to_canonical_vec(&result).map_err(TransferError::store)?,
                now,
            )),
            None => None,
        };
        let row = UploadRow {
            transfer_id,
            environment_id: params.environment_id,
            session_id: params.session_id.0,
            device_id: params.device_id.0,
            actor_id: actor.clone(),
            declared_byte_len: declared,
            declared_digest: params.declared_digest,
            declared_media_type: params.declared_media_type.clone(),
            original_file_name: params.original_file_name.clone(),
            stored_name: storage.published()?.as_str().to_owned(),
            state: UploadState::Receiving,
            invalid_reason: None,
            reserved_byte_len: declared,
            content_digest: None,
            payload_identity: Some(payload_identity),
            cleanup_pending: false,
            preview: None,
            preview_unavailable: None,
            created_at_ms: now,
            expires_at_ms,
            published_at_ms: None,
            submitted_at_ms: None,
        };
        match commit_admitted(action, || store.insert_upload(&row, retained.as_ref())) {
            // Another attempt at the same action won the transaction. Nothing was written, so the
            // file this attempt created goes with it and the caller is answered from the record.
            Ok(ActionOutcome::AlreadyPerformed) => {
                drop(store);
                let _ = self.staging.incomplete().remove(&incomplete);
                self.retained_result(action)
            }
            Ok(ActionOutcome::Committed) => Ok(result),
            Err(error) => {
                drop(store);
                // Nothing names the file yet, so the failed reservation takes it with it.
                let _ = self.staging.incomplete().remove(&incomplete);
                Err(error)
            }
        }
    }

    /// Reports an upload's verified chunk status, and its handle once it is published.
    ///
    /// This is how a lost reply to `upload.finish` is resolved: a published upload answers with
    /// the handle it already has, and no second file is created.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::UnknownTransfer`] when this principal has no such transfer. One
    /// another principal began is refused by the same answer, so a caller learns nothing about
    /// which identifiers exist.
    pub fn upload_status(
        &self,
        actor: &ActorId,
        params: &UploadStatusParams,
    ) -> Result<UploadStatusResult> {
        let store = self.locked()?;
        let row = upload_of(&store, params.transfer_id, actor)?;
        let layout = ChunkLayout::for_length(row.declared_byte_len);
        let chunks = store.chunks(params.transfer_id)?;
        let mut bitmap = ChunkBitmap::empty(layout.chunk_count.get());
        let mut received = 0_u64;
        for chunk in &chunks {
            bitmap.insert(chunk.index.get());
            received = received.saturating_add(chunk.byte_len.get());
        }
        let handle = if row.state == UploadState::Published {
            Nullable::some(handle_of(&row)?)
        } else {
            Nullable::null()
        };
        Ok(UploadStatusResult {
            transfer_id: row.transfer_id,
            environment_id: row.environment_id,
            state: row.state,
            layout,
            received_chunks: bitmap.encode(),
            received_byte_len: U64::new(received),
            expires_at_ms: row.expires_at_ms,
            handle,
            invalid_reason: Nullable(row.invalid_reason.clone()),
        })
    }

    /// Accepts one chunk, verifying its length and digest before anything is written.
    ///
    /// A duplicate that matches what was recorded is acknowledged and nothing is rewritten. A
    /// duplicate that conflicts invalidates the upload: two different byte sequences claimed the
    /// same position, and there is no honest way to choose.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::Integrity`] when the bytes do not match their own descriptor,
    /// [`TransferError::WrongState`] when the upload is not receiving, or
    /// [`TransferError::InvalidArgument`] for an index or a length the layout does not have.
    pub fn upload_chunk(
        &self,
        actor: &ActorId,
        params: &UploadChunkParams,
        action: Option<&Action>,
    ) -> Result<UploadChunkResult> {
        // Before anything is written or invalidated: a repeat of this action gets the answer it
        // already produced, and an identifier carrying a different payload is refused without
        // touching the upload.
        if let Recorded::Answered(answered) = self.recorded(action)? {
            return Ok(answered);
        }
        let index = params.chunk.index.get();
        let now = self.clock.now_ms();
        let mut store = self.locked()?;
        let row = upload_of(&store, params.transfer_id, actor)?;
        // Read again, under the lock this mutation holds. The read before the lock keeps an
        // ordinary repeat from reaching this far; this one is what makes the decision atomic with
        // the write, so two copies that both saw nothing cannot both act.
        match recorded_with(&store, action)? {
            Recorded::Answered(answered) => return Ok(answered),
            Recorded::Claimed | Recorded::Absent => {}
        }
        // From here the call writes: the host's question is asked now, under the lock and after the
        // record that would have answered the call, and before the expiry `check_live` may write.
        ask_admission(action)?;
        self.check_live(&mut store, action, &row, "a chunk cannot be accepted")?;
        let layout = ChunkLayout::for_length(row.declared_byte_len);
        let expected_len = layout.length_of(index).ok_or_else(|| {
            TransferError::invalid(format!(
                "this upload has {} chunks, so there is no chunk {index}",
                layout.chunk_count.get()
            ))
        })?;
        if params.chunk.byte_len.get() != expected_len {
            return Err(TransferError::invalid(format!(
                "chunk {index} of this upload is {expected_len} bytes, and the descriptor declares \
                 {}",
                params.chunk.byte_len.get()
            )));
        }
        if params.bytes.len() as u64 != expected_len {
            return Err(TransferError::invalid(format!(
                "chunk {index} of this upload is {expected_len} bytes, and {} arrived",
                params.bytes.len()
            )));
        }
        // The bytes are checked against their own descriptor first. A transmission fault is the
        // caller's to retry and leaves the upload alone.
        let digest = Digest256::from_bytes(kr_cbor::sha256(params.bytes.as_slice()));
        if digest != params.chunk.digest {
            return Err(TransferError::integrity(format!(
                "chunk {index} does not match the digest it declares"
            )));
        }
        let mut duplicate = false;
        if let Some(recorded) = store.chunk(params.transfer_id, index)? {
            if recorded.digest == digest && recorded.byte_len == params.chunk.byte_len {
                duplicate = true;
            } else {
                let reason = format!(
                    "chunk {index} arrived twice with different content, so this upload cannot be \
                     completed under the same identifier"
                );
                let refusal = TransferError::integrity(&reason);
                // The refusal is recorded under the action in the transaction that invalidates the
                // upload, so a copy or a repeat of this action is refused as this one is and not as
                // an upload that has ended.
                let retained =
                    action.map(|action| action.refused(params.transfer_id, &refusal, now));
                let outcome = commit_admitted(action, || {
                    store.close_upload(
                        params.transfer_id,
                        UploadState::Invalidated,
                        Some(&reason),
                        now,
                        retained.as_ref(),
                    )
                })?;
                drop(store);
                if outcome == ActionOutcome::AlreadyPerformed {
                    return self.retained_result(action);
                }
                // The refusal is what was recorded, so it is what this call returns whatever the
                // removal does. The row is marked for cleanup and its bytes stay charged until the
                // payload is gone; a removal that fails is retried by the next recovery or sweep.
                let _ = self.discard_payloads(&row);
                return Err(refusal);
            }
        }
        // The result is built before the transaction that commits it, because the transaction
        // carries the action this call is performed under: two copies of one action must not
        // commit two rows and then answer differently.
        let recorded = store.chunks(params.transfer_id)?;
        let mut bitmap = ChunkBitmap::empty(layout.chunk_count.get());
        let mut received = 0_u64;
        for chunk in &recorded {
            bitmap.insert(chunk.index.get());
            received = received.saturating_add(chunk.byte_len.get());
        }
        if !duplicate {
            bitmap.insert(index);
            received = received.saturating_add(expected_len);
        }
        let result = UploadChunkResult {
            transfer_id: params.transfer_id,
            index: params.chunk.index,
            duplicate,
            received_chunks: bitmap.encode(),
            received_byte_len: U64::new(received),
        };
        let retained = match action {
            Some(action) => Some(action.retained(
                kr_cbor::to_canonical_vec(&result).map_err(TransferError::store)?,
                now,
            )),
            None => None,
        };
        if !duplicate {
            let offset = layout.offset_of(index).unwrap_or_default();
            let mut file = self.open_incomplete(&row)?;
            write_at(&mut file, offset, params.bytes.as_slice())?;
        }
        // The journal row follows the bytes. A row with no bytes behind it would let the
        // verification trust a hole. The action is claimed in the same transaction as the row, so
        // a second copy of this action finds it claimed and answers from the record rather than
        // computing its own answer.
        match commit_admitted(action, || {
            store.record_chunk(params.transfer_id, params.chunk, now, retained.as_ref())
        })? {
            ActionOutcome::Committed => Ok(result),
            ActionOutcome::AlreadyPerformed => {
                drop(store);
                self.retained_result(action)
            }
        }
    }

    /// Verifies the whole file and publishes the attachment handle.
    ///
    /// The declared size and digest must be the ones `upload.begin` recorded: a client that has
    /// changed its mind about what it is sending needs a new upload identifier, because the
    /// reservation, the layout and every chunk already accepted belong to the first declaration.
    ///
    /// The publish is two commits with a recoverable state between them, and the identity of the
    /// verified object is what ties them together. The row records that identity and that digest
    /// before the file moves; the object is then opened, checked against the identity and read back
    /// against the digest, so a file that took the name in between is invalidated rather than
    /// published, and so is one rewritten where it lies.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::Integrity`] when the file does not verify,
    /// [`TransferError::SourceChanged`] when the declaration changed, or
    /// [`TransferError::WrongState`] when the upload cannot be finished.
    pub fn upload_finish(
        &self,
        actor: &ActorId,
        params: &UploadFinishParams,
        action: Option<&Action>,
    ) -> Result<UploadFinishResult> {
        let now = self.clock.now_ms();
        // The record first. A repeat of this action gets the answer it already produced, and an
        // identifier carrying a different payload is refused before anything is read or moved.
        if let Recorded::Answered(answered) = self.recorded(action)? {
            return Ok(answered);
        }
        // A published upload is answered before anything is read. This is the retry after a lost
        // reply, and it must never produce a second file. An interrupted publish is resolved here
        // too, so a caller does not have to wait for the next start to learn what happened.
        {
            let row = {
                let store = self.locked()?;
                upload_of(&store, params.transfer_id, actor)?
            };
            match row.state {
                UploadState::Published => {
                    return self.finish_published(&row, params, action);
                }
                UploadState::Publishing => {
                    return self.finish_publishing(actor, params, action, now);
                }
                _ => {}
            }
        }
        #[cfg(feature = "testing")]
        self.race(RacePoint::Finish, params.transfer_id)?;
        let row = {
            let mut store = self.locked()?;
            let row = upload_of(&store, params.transfer_id, actor)?;
            // Another copy of this action can have published it while this one was reading the
            // state above. Under the lock, the record decides before the state does: a copy is
            // owed the answer its action produced, not a refusal for a state its own action
            // reached.
            if let Recorded::Answered(answered) = recorded_with(&store, action)? {
                return Ok(answered);
            }
            match row.state {
                UploadState::Published => {
                    drop(store);
                    return self.finish_published(&row, params, action);
                }
                UploadState::Publishing => {
                    drop(store);
                    return self.finish_publishing(actor, params, action, now);
                }
                // An upload that has already ended will never publish, and that is this action's
                // answer: recorded on its own claim, so a copy of it, and the sweep that may be
                // resolving claims behind this call, cannot produce a second one. An invalidated row
                // answers with the reason it recorded; any other ended state answers as that state.
                UploadState::Cancelled | UploadState::Invalidated | UploadState::Expired => {
                    drop(store);
                    return self.refuse_publication(action, publication_refusal(&row));
                }
                _ => {}
            }
            // The answers a record or a state gives are behind this; what follows can write, an
            // expiry first, so the host's question is asked under the lock before it.
            ask_admission(action)?;
            self.check_live(&mut store, action, &row, "it cannot be finished")?;
            check_declaration(&row, params)?;
            let layout = ChunkLayout::for_length(row.declared_byte_len);
            let chunks = store.chunks(params.transfer_id)?;
            let mut bitmap = ChunkBitmap::empty(layout.chunk_count.get());
            for chunk in &chunks {
                bitmap.insert(chunk.index.get());
            }
            if !bitmap.is_complete() {
                let missing = bitmap.missing();
                return Err(TransferError::WrongState {
                    transfer: row.transfer_id.to_string(),
                    state: row.state.as_str(),
                    detail: format!(
                        "{} of {} chunks are still missing, the first being {}",
                        missing.len(),
                        layout.chunk_count.get(),
                        missing.first().copied().unwrap_or_default()
                    ),
                });
            }
            row
        };
        #[cfg(feature = "testing")]
        self.race(RacePoint::StagedOpen, params.transfer_id)?;
        // The whole-file verification and the preview happen without the store lock: they read the
        // payload, which for a large file takes long enough that holding the journal would stop
        // every other transfer in this environment.
        let mut file = match self.open_incomplete(&row) {
            Ok(file) => file,
            // Another copy of this action can have moved the payload between the checks above and
            // this open. Its answer is this call's answer; anything else is the failure it is.
            Err(error) => {
                if let Recorded::Answered(answered) = self.recorded(action)? {
                    return Ok(answered);
                }
                // A copy that has claimed the publication but not yet recorded its result leaves
                // no answer to read, and the staged name it renamed is gone. The row says what
                // became of the payload, and this call is owed that rather than the open's
                // failure, which would reach the caller as a refusal of a publication that
                // succeeded. Every other failure is the storage failure it is.
                return self.answer_from_row(actor, params, action, now, error);
            }
        };
        let payload_identity = file.identity();
        let (digest, byte_len) = digest_of(&mut file)?;
        if byte_len != row.declared_byte_len || digest != row.declared_digest {
            let reason = if byte_len == row.declared_byte_len {
                "the staged file does not match the digest this upload declared".to_owned()
            } else {
                format!(
                    "the staged file is {byte_len} bytes and this upload declared {}",
                    row.declared_byte_len
                )
            };
            drop(file);
            let payloads = self.payloads.lock().map_err(|_| poisoned())?;
            // Conditional on the state this call read before it spent time verifying the file. A
            // cancellation that landed in between has already closed this transfer and removed
            // its payload, and that terminal state is not this failure's to overwrite. The host's
            // question is asked again here: verifying the file took as long as the file is large,
            // and what the invalidation writes is this action's effect.
            let mut store = self.locked()?;
            // So is the record: another request can have taken this action's identifier since the
            // check at the top of the call, and an identifier carrying a different payload is
            // refused before anything is moved. Under the lock, the record decides again.
            match recorded_with(&store, action)? {
                Recorded::Answered(answered) => return Ok(answered),
                // A copy that has claimed the publication is deciding what became of this
                // upload, and its answer is what this call is owed: not an integrity refusal that
                // nothing records, which would leave two copies of one action told different
                // things. The row says what the copy did.
                Recorded::Claimed => {
                    drop(store);
                    drop(payloads);
                    return self.answer_from_row(
                        actor,
                        params,
                        action,
                        now,
                        TransferError::integrity(reason),
                    );
                }
                Recorded::Absent => {}
            }
            ask_admission(action)?;
            let moved = commit_admitted(action, || {
                store.close_upload_from(
                    row.transfer_id,
                    row.state,
                    UploadState::Invalidated,
                    Some(&reason),
                    now,
                )
            })?;
            drop(store);
            if moved {
                self.discard_payloads(&row)?;
            }
            drop(payloads);
            return Err(TransferError::integrity(reason));
        }
        let (preview, preview_unavailable) =
            match crate::preview::generate(file.handle_mut(), &row.declared_media_type) {
                Ok(preview) => (Some(preview), None),
                Err(refusal) => (None, Some(refusal.to_string())),
            };
        let encoded_preview = match &preview {
            Some(preview) => {
                Some(kr_cbor::to_canonical_vec(preview).map_err(TransferError::store)?)
            }
            None => None,
        };
        #[cfg(feature = "testing")]
        self.race(RacePoint::PostVerification, params.transfer_id)?;
        // Taken before the journal's lock, and held over both commits, so a cancellation, a
        // sweep or a recovery cannot act on this payload between them.
        let payloads = self.payloads.lock().map_err(|_| poisoned())?;
        let mut store = self.locked()?;
        // Rechecked under the lock: a cancellation could have landed while the file was read.
        let row = upload_of(&store, params.transfer_id, actor)?;
        if row.state == UploadState::Published {
            drop(store);
            drop(payloads);
            return self.finish_published(&row, params, action);
        }
        if row.state == UploadState::Publishing {
            drop(store);
            drop(payloads);
            return self.finish_publishing(actor, params, action, now);
        }
        if matches!(
            row.state,
            UploadState::Cancelled | UploadState::Invalidated | UploadState::Expired
        ) {
            // The upload ended while this call was reading the file. What ended it is the answer,
            // recorded on this action's own claim, so a copy of this action reads the same one
            // rather than a refusal in another category.
            drop(store);
            drop(payloads);
            return self.refuse_publication(action, publication_refusal(&row));
        }
        if !row.state.accepts_chunks() {
            return Err(TransferError::WrongState {
                transfer: row.transfer_id.to_string(),
                state: row.state.as_str(),
                detail: "it cannot be finished".to_owned(),
            });
        }
        // The intent is durable before the file moves, and it carries the identity of the object
        // that was verified, so an interrupted publish is resolved from the record rather than
        // guessed at.
        // The action is claimed in the same transaction as the intent, which is the commit that
        // makes this publication this action's. It is claimed without a result, because the handle
        // does not exist until the second commit; the result is filled in below. A second copy of
        // this action finds the claim and resolves the same publication rather than starting
        // another one.
        let claim = action.map(|action| action.claimed_for(row.transfer_id, now));
        // Verifying the file waited without the lock, so the host's question is asked again now,
        // before the claim that makes this publication this action's.
        ask_admission(action)?;
        let claim_outcome = commit_admitted(action, || {
            store.begin_publish(
                row.transfer_id,
                &crate::store::Publication {
                    content_digest: digest,
                    payload_identity,
                    preview: encoded_preview.as_deref(),
                    preview_unavailable: preview_unavailable.as_deref(),
                },
                now,
                claim.as_ref(),
            )
        })?;
        drop(store);
        drop(file);
        if claim_outcome == ActionOutcome::AlreadyPerformed {
            // Another copy of this action owns this publication. This one moves nothing: the file
            // it verified belongs to the transfer that copy is publishing, which may not even be
            // this one. The answer is the record's, and a claim with no result yet means the
            // caller asks again.
            drop(payloads);
            return match self.recorded(action)? {
                Recorded::Answered(answered) => Ok(answered),
                _ => Err(TransferError::OutcomeUnknown {
                    action: action
                        .map(|action| action.action_id.to_string())
                        .unwrap_or_default(),
                }),
            };
        }
        let published = UploadRow {
            content_digest: Some(digest),
            payload_identity: Some(payload_identity),
            preview: encoded_preview,
            preview_unavailable: preview_unavailable.clone(),
            state: UploadState::Publishing,
            ..row
        };
        self.resolve_publication(&published, now)?;
        drop(payloads);
        let store = self.locked()?;
        let row = upload_of(&store, params.transfer_id, actor)?;
        drop(store);
        if row.state != UploadState::Published {
            // This call's own claim, answered with what became of the publication it recorded. A
            // claim left open would be filled by the next recovery pass, and until then a copy of
            // this action would be told the outcome is unknown or refused for a state this action
            // reached itself.
            return self.refuse_publication(action, publication_refusal(&row));
        }
        let result = UploadFinishResult {
            handle: handle_of(&row)?,
            already_published: false,
            preview_unavailable: Nullable(preview_unavailable.clone()),
        };
        // The claim carried no result, because the handle did not exist yet. It does now, so the
        // record is completed with it and a later repeat is answered with this handle rather than
        // told the outcome is unknown. Nothing replaces a result already recorded.
        self.complete_claim(action, result)
    }

    /// Answers a finish from what became of its upload, for a call that found a copy of its own
    /// action in the middle of deciding that.
    ///
    /// A published upload answers with its handle, a publication under way is finished and
    /// answered, and an upload that ended answers with the refusal its state gives, recorded on
    /// this action's claim. In any other state nothing has been decided about the upload, and the
    /// failure this call came with is its answer.
    fn answer_from_row(
        &self,
        actor: &ActorId,
        params: &UploadFinishParams,
        action: Option<&Action>,
        now: TimestampMs,
        otherwise: TransferError,
    ) -> Result<UploadFinishResult> {
        let current = {
            let store = self.locked()?;
            upload_of(&store, params.transfer_id, actor)?
        };
        match current.state {
            UploadState::Published => self.finish_published(&current, params, action),
            UploadState::Publishing => self.finish_publishing(actor, params, action, now),
            // An upload that ended took its payload with it, and the row says how it ended. That
            // is the answer every copy of this action is owed, rather than one copy reading the
            // state and another reading the absence of a file.
            UploadState::Cancelled | UploadState::Invalidated | UploadState::Expired => {
                self.refuse_publication(action, publication_refusal(&current))
            }
            _ => Err(otherwise),
        }
    }

    fn finish_published(
        &self,
        row: &UploadRow,
        params: &UploadFinishParams,
        action: Option<&Action>,
    ) -> Result<UploadFinishResult> {
        check_declaration(row, params)?;
        let mine = match self.recorded(action)? {
            Recorded::Answered(answered) => return Ok(answered),
            Recorded::Claimed => true,
            Recorded::Absent => false,
        };
        let result = UploadFinishResult {
            handle: handle_of(row)?,
            already_published: !mine,
            preview_unavailable: Nullable(row.preview_unavailable.clone()),
        };
        self.complete_claim(action, result)
    }

    fn finish_publishing(
        &self,
        actor: &ActorId,
        params: &UploadFinishParams,
        action: Option<&Action>,
        now: TimestampMs,
    ) -> Result<UploadFinishResult> {
        let publishing = {
            let store = self.locked()?;
            upload_of(&store, params.transfer_id, actor)?
        };
        check_declaration(&publishing, params)?;
        let payloads = self.payloads.lock().map_err(|_| poisoned())?;
        let publishing = {
            let store = self.locked()?;
            upload_of(&store, params.transfer_id, actor)?
        };
        if publishing.state == UploadState::Publishing {
            self.resolve_publication(&publishing, now)?;
        }
        drop(payloads);
        let store = self.locked()?;
        let row = upload_of(&store, params.transfer_id, actor)?;
        match row.state {
            UploadState::Published => {
                let published_at = row.preview_unavailable.clone();
                let handle = handle_of(&row)?;
                drop(store);
                let mine = match self.recorded(action)? {
                    Recorded::Answered(answered) => return Ok(answered),
                    Recorded::Claimed => true,
                    Recorded::Absent => false,
                };
                let result = UploadFinishResult {
                    handle,
                    already_published: !mine,
                    preview_unavailable: Nullable(published_at),
                };
                self.complete_claim(action, result)
            }
            _ => {
                drop(store);
                self.refuse_publication(action, publication_refusal(&row))
            }
        }
    }

    /// Completes, or invalidates, one publication whose intent is already durable.
    ///
    /// Called by `upload.finish` for the publication it just recorded, by a retried finish, and by
    /// recovery at startup. All three answer the same question: which name holds the object whose
    /// identity the row recorded, and are its bytes the ones that were verified?
    ///
    /// * The published name holding those bytes means the move landed and only the row was behind.
    /// * The incomplete name holding them means the move did not land, and the verified bytes are
    ///   still there to move.
    /// * A name that holds the recorded identity over different bytes is a payload rewritten in
    ///   place, or a replacement on a filesystem that hands a new file the identifier a removal
    ///   has just freed. The digest decides, so the upload is invalidated: nothing publishes a
    ///   handle over bytes this service never verified.
    /// * Neither name holding it means no handle can name it either, so the upload is invalidated.
    ///
    /// Only a failure that says nothing about the payload is reported: the journal, the storage, or
    /// the staging directory no longer being the directory this service opened. Every answer about
    /// the payload itself leaves the row terminal and its payloads discarded, so recovery resolves
    /// the rows behind this one instead of stopping on it and finding the same payload again at
    /// every start.
    fn resolve_publication(&self, row: &UploadRow, now: TimestampMs) -> Result<()> {
        let identity = row.payload_identity.ok_or_else(|| {
            TransferError::store("a publication was recorded without the identity it verified")
        })?;
        let storage = StorageName::derive(row.transfer_id, &row.original_file_name);
        let published = storage.published()?;
        let incomplete = storage.incomplete()?;
        let expires_at_ms = TimestampMs::new(
            row.published_at_ms
                .unwrap_or(now)
                .get()
                .saturating_add(UNUSED_ATTACHMENT_LIFETIME.get()),
        );
        let verified = row.content_digest.ok_or_else(|| {
            TransferError::store("a publication was recorded without the digest it verified")
        })?;
        if let Some(mut file) = self.holds(self.staging.complete(), &published, identity)? {
            if let PayloadIntegrity::Altered(detail) =
                PayloadIntegrity::of(&mut file, row.declared_byte_len, verified)?
            {
                return self.abandon_publication(row, &detail, now);
            }
            // Flushed here too. A first attempt can have renamed and then failed before its own
            // flush, and this is the path that answers for it.
            self.staging.complete().sync(NameKind::File)?;
            self.staging.incomplete().sync(NameKind::File)?;
            self.locked()?
                .complete_publish(row.transfer_id, now, expires_at_ms)?;
            return Ok(());
        }
        if let Some(mut file) = self.holds(self.staging.incomplete(), &incomplete, identity)? {
            let integrity = PayloadIntegrity::of(&mut file, row.declared_byte_len, verified)?;
            // Closed before the move. The bytes have been read, the move belongs to the staging
            // area rather than to this handle, and the platforms do not agree on what is allowed
            // while one is held.
            drop(file);
            if let PayloadIntegrity::Altered(detail) = integrity {
                return self.abandon_publication(row, &detail, now);
            }
            // The move checks again before every attempt that the incomplete name still holds the
            // verified object, since on Windows it waits while another program holds the file: a
            // name something else took meanwhile is not moved. After an attempt was refused the
            // bytes are read again as well, since a payload rewritten in place keeps its identity
            // and the move waited long enough for that. Either way the publication is abandoned.
            let mut attempts = 0_u32;
            let still_verified = || {
                attempts += 1;
                let mut file = match self.holds(self.staging.incomplete(), &incomplete, identity) {
                    Ok(Some(file)) => file,
                    Ok(None) => {
                        return ControlFlow::Break(Ok(
                            "the incomplete name no longer holds the object that was verified"
                                .to_owned(),
                        ));
                    }
                    Err(error) => return ControlFlow::Break(Err(error)),
                };
                if attempts == 1 {
                    return ControlFlow::Continue(());
                }
                match PayloadIntegrity::of(&mut file, row.declared_byte_len, verified) {
                    Ok(PayloadIntegrity::Verified) => ControlFlow::Continue(()),
                    Ok(PayloadIntegrity::Altered(detail)) => ControlFlow::Break(Ok(detail)),
                    Err(error) => ControlFlow::Break(Err(error)),
                }
            };
            match self.staging.incomplete().rename_into(
                &incomplete,
                self.staging.complete(),
                &published,
                still_verified,
            )? {
                ControlFlow::Continue(()) => {}
                ControlFlow::Break(Err(error)) => return Err(error),
                ControlFlow::Break(Ok(reason)) => {
                    return self.abandon_publication(row, &reason, now);
                }
            }
            // The name is durable before the record that depends on it. Without this the journal
            // could say `published` while the rename was still only in the page cache.
            self.staging.complete().sync(NameKind::File)?;
            self.staging.incomplete().sync(NameKind::File)?;
            if self
                .holds(self.staging.complete(), &published, identity)?
                .is_none()
            {
                // Something took the published name between the move and this read, so a handle
                // over that name would not name the bytes that were verified.
                return self.abandon_publication(
                    row,
                    "the published name does not hold the object that was verified",
                    now,
                );
            }
            self.locked()?
                .complete_publish(row.transfer_id, now, expires_at_ms)?;
            return Ok(());
        }
        // Only a row that is still publishing. A cancellation that closed this transfer and
        // removed its payload is the other explanation for finding neither name, and it is not an
        // integrity failure to be overwritten with one.
        self.abandon_publication(
            row,
            "the verified payload is not in the staging area, so no handle can name it",
            now,
        )
    }

    /// Invalidates a publication no handle can name, and discards whatever its names still hold.
    ///
    /// One exit for every publication that cannot be completed, so all of them leave the same
    /// state behind: a terminal row carrying the reason, neither name holding a payload, the bytes
    /// released, and nothing for the next recovery pass to find.
    ///
    /// The transition is conditional on the row still publishing, and the removal happens only
    /// when the transition did. A row something else has moved on belongs to that state, and so
    /// does its payload: a publication another copy of the same finish completed must not have its
    /// attachment removed, and a cancellation that already closed this transfer is not an integrity
    /// failure to be overwritten with one. Whatever such a state left to clean up is marked on its
    /// own row, which the cleanup retry in this same pass picks up.
    fn abandon_publication(&self, row: &UploadRow, detail: &str, now: TimestampMs) -> Result<()> {
        let invalidated = self.locked()?.close_upload_from(
            row.transfer_id,
            UploadState::Publishing,
            UploadState::Invalidated,
            Some(detail),
            now,
        )?;
        if !invalidated {
            return Ok(());
        }
        self.discard_payloads(row)
    }

    /// Returns the open object when `name` in `directory` is the one whose identity was recorded.
    ///
    /// Opened without following a link and checked through the handle, so a replacement the
    /// filesystem gave a different identifier reads as absent rather than as the verified file. The
    /// handle comes back with the answer, because the bytes behind it are what decides the
    /// publication and reopening the name would be a second resolution to race. A name that is not
    /// there is `None`; a storage failure is reported, because it says nothing about what is there.
    fn holds(
        &self,
        directory: &AuthorisedDirectory,
        name: &RelativeName,
        identity: crate::authority::ObjectIdentity,
    ) -> Result<Option<AuthorisedFile>> {
        match directory.open_read(name, ObjectPolicy::HostOwnedFile) {
            Ok(file) => Ok((file.identity() == identity).then_some(file)),
            Err(crate::authority::Escape::NotFound { .. }) => Ok(None),
            // A link or the wrong kind of object has taken the name. It is not the verified file,
            // and saying so is what lets the caller look at the other name.
            Err(
                crate::authority::Escape::Link { .. } | crate::authority::Escape::WrongKind { .. },
            ) => Ok(None),
            Err(error) => Err(TransferError::from(error)),
        }
    }

    /// Removes whichever payload names a closed upload may still hold, and releases its bytes.
    ///
    /// The reservation is released only when the payload is gone, so a removal that fails leaves
    /// the row marked for cleanup and the bytes charged. Recovery retries it.
    fn discard_payloads(&self, row: &UploadRow) -> Result<()> {
        let storage = StorageName::derive(row.transfer_id, &row.original_file_name);
        self.staging.incomplete().remove(&storage.incomplete()?)?;
        self.staging.complete().remove(&storage.published()?)?;
        // The removals are durable before the charge is released. Without this a power loss could
        // bring a name back after SQLite had already forgotten it was spending bytes.
        self.staging.incomplete().sync(NameKind::File)?;
        self.staging.complete().sync(NameKind::File)?;
        self.locked()?.release_payload(row.transfer_id)
    }

    /// Cancels an unfinished upload and releases its reservation.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::UnknownTransfer`] when nothing is named, or
    /// [`TransferError::WrongState`] when the upload is already published.
    pub fn upload_cancel(
        &self,
        actor: &ActorId,
        params: &UploadCancelParams,
        action: Option<&Action>,
    ) -> Result<UploadCancelResult> {
        // The record first, so a repeat neither closes a row again nor removes a payload twice.
        if let Recorded::Answered(answered) = self.recorded(action)? {
            return Ok(answered);
        }
        let now = self.clock.now_ms();
        // Before the journal's lock, and held across the removal: a cancellation and a publish
        // are the two things that move the same payload, and this is what keeps them apart.
        let payloads = self.payloads.lock().map_err(|_| poisoned())?;
        let mut store = self.locked()?;
        let row = upload_of(&store, params.transfer_id, actor)?;
        match row.state {
            UploadState::Published => {
                return Err(TransferError::WrongState {
                    transfer: row.transfer_id.to_string(),
                    state: row.state.as_str(),
                    detail: "a published attachment is removed by its retention, not cancelled"
                        .to_owned(),
                });
            }
            // Cancelling something already closed is the same answer twice, which is what a
            // repeated cancellation has to be. When this call carries an action that closed it,
            // the answer is the one that action recorded: a copy of the winning cancellation must
            // not be told that it released nothing.
            UploadState::Cancelled | UploadState::Invalidated | UploadState::Expired => {
                drop(store);
                // One read, three answers. Answered: that is the answer, whoever produced it.
                // Claimed: this action closed the row and its removal may not have finished, so
                // any copy of it finishes that and records what it released. Absent: this call
                // found a transfer something else had closed, and released nothing.
                match self.recorded(action)? {
                    Recorded::Answered(answered) => {
                        drop(payloads);
                        return Ok(answered);
                    }
                    Recorded::Claimed => {
                        self.discard_payloads(&row)?;
                        drop(payloads);
                        let result = UploadCancelResult {
                            transfer_id: row.transfer_id,
                            state: UploadState::Cancelled,
                            // The reservation this upload made, which is its declared size. The
                            // row's own reserved field is zeroed by the release, so a copy that
                            // reads the row after another copy released it must not take the
                            // answer from there.
                            released_byte_len: U64::new(row.declared_byte_len),
                        };
                        return self.complete_claim(action, result);
                    }
                    Recorded::Absent => {
                        drop(payloads);
                        return Ok(UploadCancelResult {
                            transfer_id: row.transfer_id,
                            state: row.state,
                            released_byte_len: U64::ZERO,
                        });
                    }
                }
            }
            UploadState::Receiving | UploadState::Publishing => {}
        }
        // The action is claimed in the same transaction as the close, and claimed *without* a
        // result: the bytes are not released until the payload is gone, and a reply that said they
        // were would be wrong. The result is recorded once the release has actually happened. The
        // answers a record or a state gives are behind this, so the host's question is asked now.
        ask_admission(action)?;
        let claim = action.map(|action| action.claimed_for(row.transfer_id, now));
        let outcome = commit_admitted(action, || {
            store.close_upload(
                row.transfer_id,
                UploadState::Cancelled,
                None,
                now,
                claim.as_ref(),
            )
        })?;
        drop(store);
        if outcome == ActionOutcome::AlreadyPerformed {
            // Another copy of this action closed it. That copy owns the payload removal and the
            // answer both callers get; a claim with no result yet means this caller asks again.
            drop(payloads);
            return match self.recorded(action)? {
                Recorded::Answered(answered) => Ok(answered),
                _ => Err(TransferError::OutcomeUnknown {
                    action: action
                        .map(|action| action.action_id.to_string())
                        .unwrap_or_default(),
                }),
            };
        }
        // Both names, because a cancellation can arrive on an upload whose publish had already
        // moved the file. The reservation is released only once the payload is gone.
        self.discard_payloads(&row)?;
        drop(payloads);
        let result = UploadCancelResult {
            transfer_id: row.transfer_id,
            state: UploadState::Cancelled,
            released_byte_len: U64::new(row.declared_byte_len),
        };
        // Recorded now, because now it is true.
        self.complete_claim(action, result)
    }

    /// Returns one published attachment's handle, for the principal that owns it.
    ///
    /// The actor is not optional. A handle names bytes, and a principal that did not upload them
    /// has no claim on them: a transfer identifier is opaque, but it is not a credential.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::UnknownTransfer`] when nothing this principal owns is named, or
    /// [`TransferError::WrongState`] when the upload is not published.
    pub fn attachment_handle(
        &self,
        actor: &ActorId,
        transfer_id: TransferId,
    ) -> Result<AttachmentHandle> {
        let store = self.locked()?;
        let row = upload_of(&store, transfer_id, actor)?;
        self.check_environment(row.environment_id)?;
        if row.state != UploadState::Published {
            return Err(TransferError::WrongState {
                transfer: transfer_id.to_string(),
                state: row.state.as_str(),
                detail: "there is no attachment handle until an upload is published".to_owned(),
            });
        }
        handle_of(&row)
    }

    /// Returns the session and application a stored transfer or draft belongs to.
    ///
    /// A mutation's envelope names its subject and its parameters name the transfer or the draft.
    /// Neither one proves the other, so a host that has to check the two agree needs the stored
    /// subject, which is what this is. A subject nothing this principal owns is named for is
    /// refused the same way every other unknown identifier is.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::UnknownTransfer`] or [`TransferError::UnknownDraft`] when nothing
    /// this principal owns is named.
    pub fn stored_subject(&self, actor: &ActorId, subject: Subject) -> Result<StoredSubject> {
        let store = self.locked()?;
        match subject {
            Subject::Transfer(transfer_id) => {
                let row = upload_of(&store, transfer_id, actor)?;
                Ok(StoredSubject {
                    environment_id: row.environment_id,
                    session_id: row.session_id,
                    application_instance_id: None,
                })
            }
            Subject::Draft(draft_id) => {
                let row = draft_of(&store, draft_id, actor)?;
                Ok(StoredSubject {
                    environment_id: row.environment_id,
                    session_id: row.session_id,
                    application_instance_id: row.application_instance_id,
                })
            }
        }
    }

    /// Returns where `actor`'s upload belongs when it is receiving chunks and has not expired, for a
    /// host that decides whether to take a stream of its chunks.
    ///
    /// An upload that is unknown, another principal's, no longer receiving or expired is refused by
    /// the one answer every unknown identifier is, so a caller learns nothing about which
    /// identifiers exist or what became of them.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::UnknownTransfer`] for each of those.
    pub fn receiving_upload(
        &self,
        actor: &ActorId,
        transfer_id: TransferId,
    ) -> Result<StoredSubject> {
        // The time is read once the store is held, so that an upload that expired while the lookup
        // waited for the store is refused.
        let store = self.locked()?;
        let now = self.clock.now_ms();
        let row = upload_of(&store, transfer_id, actor)?;
        if !row.state.accepts_chunks() || row.expires_at_ms.get() <= now.get() {
            return Err(unknown(transfer_id));
        }
        Ok(StoredSubject {
            environment_id: row.environment_id,
            session_id: row.session_id,
            application_instance_id: None,
        })
    }

    /// Returns how many drafts `actor` holds open: the ones no prompt has sent to a session, whose
    /// target session has not ended and whose files the agent has not all taken, which is what
    /// [`Self::draft_create`] counts against a bound.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the count cannot be read.
    pub fn open_drafts(&self, actor: &ActorId) -> Result<u64> {
        self.locked()?.open_drafts(actor)
    }

    /// Returns the sessions the drafts `actor` holds open target: the places a host that knows of a
    /// closed session can free by recording its end ([`Self::end_session_insertions`]).
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the sessions cannot be read.
    pub fn open_draft_sessions(&self, actor: &ActorId) -> Result<BTreeSet<SessionId>> {
        self.locked()?.open_draft_sessions(actor)
    }

    /// Creates a durable draft.
    ///
    /// `open_limit` is how many open drafts `actor` may hold, `None` for an actor with no bound. A
    /// draft is open until a prompt sends it to a session, its target session ends, the agent has
    /// taken every file bound to it, or [`Self::draft_discard`] ends it. The count
    /// and the write are one transaction, taken after the host has been asked about the action's
    /// admission, so an actor whose admission no longer stands is told that and never how many
    /// drafts it holds. A repeat of a create this service already performed is answered from its
    /// record, before the count.
    ///
    /// `binding_revision` is the binding revision of the application the draft names that the
    /// request was made under, and is absent when the draft names none. It is kept with the draft,
    /// which is sent only under that revision.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::WrongEnvironment`] for another environment,
    /// [`TransferError::SessionEnded`] when the draft targets a session that has ended,
    /// [`TransferError::QuotaExceeded`] when `actor` already holds `open_limit` open drafts, or
    /// [`TransferError::StoreUnavailable`] when the write fails, or when the draft names an
    /// application and the journal still holds sessions of an earlier build that are not settled
    /// ([`Noting::Owed`] or [`Noting::Held`]). A repeat of a create already performed is answered
    /// before that refusal.
    pub fn draft_create(
        &self,
        actor: &ActorId,
        params: &DraftCreateParams,
        binding_revision: Option<AgentBindingRevision>,
        action: Option<&Action>,
        open_limit: Option<u64>,
    ) -> Result<DraftCreateResult> {
        self.check_environment(params.environment_id)?;
        let now = self.clock.now_ms();
        let draft_id = DraftId::new(kr_ipc::new_uuid());
        let row = DraftRow {
            draft_id,
            environment_id: params.environment_id,
            actor_id: actor.clone(),
            device_id: params.device_id.0,
            session_id: params.session_id.0,
            application_instance_id: params.application_instance_id.0,
            agent_binding_revision: binding_revision,
            revision: DraftRevision::new(1),
            state: DraftState::Open,
            text: params.text.clone(),
            created_at_ms: now,
            updated_at_ms: now,
        };
        let result = DraftCreateResult {
            draft: self.draft_record(&row, &[])?,
        };
        let mut worst = result.clone();
        worst_case(&mut worst.draft);
        check_result_size(&worst, "this draft")?;
        let retained = match action {
            Some(action) => Some(action.retained(
                kr_cbor::to_canonical_vec(&result).map_err(TransferError::store)?,
                now,
            )),
            None => None,
        };
        let mut store = self.locked()?;
        // A repeat of an action this service already performed is answered from its record, which
        // is no new effect; anything else asks the host before the draft is written.
        if let Recorded::Answered(answered) = recorded_with(&store, action)? {
            return Ok(answered);
        }
        ask_admission(action)?;
        // A draft that names an application keeps the binding revision it was written under, and
        // a build before this one keeps none: it records a prompt that names the draft under
        // whichever revision the prompt is made under. A journal that still holds sessions of an
        // earlier build may be read by such a build until they have ended, so no draft of this
        // kind is made in it until then, as no attachment is offered from it
        // ([`Self::insertion_begin`]). A repeat of a create already performed was answered above.
        if row.application_instance_id.is_some() && store.noting()? != Noting::Done {
            return Err(TransferError::store(
                "the journal still holds sessions of an earlier build, so no draft that names an \
                 application can be made until they have ended",
            ));
        }
        let outcome = commit_admitted(action, || {
            store.insert_draft(&row, retained.as_ref(), open_limit)
        })?;
        drop(store);
        match outcome {
            // The guard above is dropped with the statement, so reading the retained record does
            // not take the same lock twice.
            ActionOutcome::AlreadyPerformed => self.retained_result(action),
            ActionOutcome::Committed => Ok(result),
        }
    }

    /// Replaces a draft's text at its exact revision.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::DraftConflict`] when the expected revision is not current, and
    /// [`TransferError::IdConflict`] when the action identifier carried another payload.
    pub fn draft_update(
        &self,
        actor: &ActorId,
        params: &DraftUpdateParams,
        action: Option<&Action>,
    ) -> Result<DraftUpdateResult> {
        let now = self.clock.now_ms();
        let mut store = self.locked()?;
        let row = draft_of(&store, params.draft_id, actor)?;
        self.check_environment(row.environment_id)?;
        if row.revision != params.expected_revision {
            // The revision this update expects can be one its own first attempt moved past, so
            // the record answers before the conflict does.
            let refusal = TransferError::DraftConflict {
                detail: format!(
                    "this draft is at revision {} and the update expects {}",
                    row.revision.get(),
                    params.expected_revision.get()
                ),
            };
            drop(store);
            return self.refuse_unless_performed(action, refusal);
        }
        // The result is built before the transaction, because the transaction commits it beside
        // the state it changes.
        let bindings = store.bindings(params.draft_id)?;
        let handles = self.handles_of(&store, &bindings)?;
        let updated = DraftRow {
            revision: crate::store::next_revision(params.expected_revision)?,
            text: params.text.clone(),
            updated_at_ms: now,
            ..row
        };
        let result = DraftUpdateResult {
            draft: self.compose_draft(&updated, &bindings, &handles)?,
        };
        let mut worst = result.clone();
        worst_case(&mut worst.draft);
        check_result_size(&worst, "this draft")?;
        let retained = match action {
            Some(action) => Some(action.retained(
                kr_cbor::to_canonical_vec(&result).map_err(TransferError::store)?,
                now,
            )),
            None => None,
        };
        // The reads above wrote nothing, and the refusal for a stale revision is behind them.
        ask_admission(action)?;
        match commit_admitted(action, || {
            store.update_draft(
                params.draft_id,
                params.expected_revision,
                &params.text,
                now,
                retained.as_ref(),
            )
        })? {
            Some(_) => Ok(result),
            None => {
                drop(store);
                // Either the revision moved between the read and the write, or this action had
                // already been performed. The record says which, and an identifier that carried
                // another payload is a reused identifier, not a stale revision.
                self.refuse_unless_performed(
                    action,
                    TransferError::DraftConflict {
                        detail: "this draft's revision moved while the update was written"
                            .to_owned(),
                    },
                )
            }
        }
    }

    /// Ends a draft the caller made, and releases what it holds.
    ///
    /// One transaction deletes the draft with its attachment and prompt records and revokes the
    /// read grants of its attachments. Nothing an upload owns is touched: its bytes, their charge,
    /// the session it was bound to and its expiry are the upload's. A draft a prompt named, and one
    /// with an attachment the agent was offered or took, are the record of what the agent was given:
    /// they are refused whole and stay in the journal, whether or not their session has ended.
    ///
    /// An action this service already performed is answered from its record before the draft is
    /// looked for, because the draft that action ended is gone and a repeat is owed the answer, not
    /// an unknown draft. The host is asked about the action's admission before the used-draft check
    /// is made, so a caller whose admission no longer stands is told nothing of the draft.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::UnknownDraft`] for a draft that is gone and for one another
    /// principal holds, in the same words, [`TransferError::DraftConflict`] for changed files,
    /// a stale revision or a draft in use, [`TransferError::WrongEnvironment`] for another environment's, and
    /// [`TransferError::StoreUnavailable`] when the write fails.
    pub fn draft_discard(
        &self,
        actor: &ActorId,
        params: &DraftDiscardParams,
        action: Option<&Action>,
    ) -> Result<DraftDiscardResult> {
        if action.is_some_and(|request| &request.actor_id != actor) {
            return Err(TransferError::UnknownDraft {
                draft: params.draft_id.to_string(),
            });
        }
        let now = self.clock.now_ms();
        let result = DraftDiscardResult {
            draft_id: params.draft_id,
        };
        let retained = match action {
            Some(action) => Some(action.retained(
                kr_cbor::to_canonical_vec(&result).map_err(TransferError::store)?,
                now,
            )),
            None => None,
        };
        let mut store = self.locked()?;
        if let Recorded::Answered(answered) = recorded_with(&store, action)? {
            return Ok(answered);
        }
        let row = draft_of(&store, params.draft_id, actor)?;
        self.check_environment(row.environment_id)?;
        ask_admission(action)?;
        let outcome = commit_admitted(action, || {
            store.discard_draft(&row, params, retained.as_ref())
        })?;
        drop(store);
        match outcome {
            ActionOutcome::AlreadyPerformed => self.retained_result(action),
            ActionOutcome::Committed => Ok(result),
        }
    }

    /// Reads the owner's draft revision and ordered file list, including expired bindings.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::UnknownDraft`] for both a missing draft and another owner's
    /// draft, or an error if the complete snapshot cannot be read or sent.
    pub fn draft_read(&self, actor: &ActorId, params: &DraftReadParams) -> Result<DraftReadResult> {
        if params.after_discard.is_some() {
            return Err(TransferError::invalid("the discard needs a paired route"));
        }
        let result = self.locked()?.draft_read(actor, params.draft_id)?;
        self.checked_review(result)
    }

    /// Read after the controller proves the exact discard cannot run again.
    /// Any journal row takes precedence, including an unfinished claim.
    ///
    /// # Errors
    ///
    /// Returns an error if the owner, journal or snapshot cannot be verified.
    pub fn draft_read_after_discard(
        &self,
        actor: &ActorId,
        draft_id: DraftId,
        action_id: ActionId,
    ) -> Result<Option<DraftReadResult>> {
        let mut store = self.locked()?;
        if store.retained_action(actor, action_id.get())?.is_some() {
            return Ok(None);
        }
        self.checked_review(store.draft_read(actor, draft_id)?)
            .map(Some)
    }

    fn checked_review(&self, result: DraftReadResult) -> Result<DraftReadResult> {
        self.check_environment(result.environment_id)?;
        check_result_size(&result, "the draft file list")?;
        Ok(result)
    }

    /// Binds a completed attachment to a draft and records that the adapter was asked.
    ///
    /// This is the whole of what the transfer service does about insertion. The binding starts at
    /// [`InsertionState::Recorded`], which says an adapter was asked and nothing more; the agent
    /// has accepted nothing until [`Self::record_insertion_outcome`] is given upstream evidence.
    /// Nothing here submits a prompt.
    ///
    /// The attachment and the draft must both belong to the caller, and where both name a session
    /// it must be the same one: an attachment bound to one session would otherwise be retained
    /// against it while a draft for another session held it. A draft names the session it targets
    /// or, once a prompt has sent it to one, that session, and an attachment bound to a draft that
    /// was sent is held by the session from then on.
    ///
    /// `open_limit` is how many open drafts `actor` may hold, `None` for an actor with no bound. A
    /// draft whose every file the agent took does not count, and a new binding makes it count
    /// again: that binding is refused when `actor` already holds `open_limit` open drafts, in the
    /// same words as a create. A binding to a draft that already counts, or that a prompt sent,
    /// changes no count and is not asked.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::DraftConflict`] for a stale revision,
    /// [`TransferError::IdConflict`] when the action identifier carried another payload,
    /// [`TransferError::WrongState`] when the attachment is not published,
    /// [`TransferError::SessionEnded`] when the session of the draft or of the attachment has
    /// ended, [`TransferError::QuotaExceeded`] when the binding would bring a draft back into the
    /// count and `actor` already holds `open_limit` open drafts, and
    /// [`TransferError::InvalidArgument`] when the declared contribution does not admit it.
    pub fn draft_add_attachment(
        &self,
        actor: &ActorId,
        params: &AgentDraftAddAttachmentParams,
        action: Option<&Action>,
        open_limit: Option<u64>,
    ) -> Result<AgentDraftAddAttachmentResult> {
        let now = self.clock.now_ms();
        let mut store = self.locked()?;
        let row = draft_of(&store, params.draft_id, actor)?;
        self.check_environment(row.environment_id)?;
        // The attachment is loaded under the same lock as the binding, through the same
        // actor-authorised lookup the upload methods use.
        let upload = upload_of(&store, params.transfer_id, actor)?;
        self.check_environment(upload.environment_id)?;
        if upload.state != UploadState::Published {
            return Err(TransferError::WrongState {
                transfer: params.transfer_id.to_string(),
                state: upload.state.as_str(),
                detail: "only a published attachment can be bound to a draft".to_owned(),
            });
        }
        // The session a draft is for is the one it targets, or the one it was sent to.
        let sent_to = store.draft_sent_to(params.draft_id)?;
        let draft_session = row.session_id.or(sent_to);
        if let (Some(attachment_session), Some(draft_session)) = (upload.session_id, draft_session)
            && attachment_session != draft_session
        {
            return Err(TransferError::invalid(format!(
                "this attachment belongs to session {attachment_session} and the draft targets \
                 {draft_session}"
            )));
        }
        let handle = handle_of(&upload)?;
        check_contribution(&params.contribution, &handle)?;
        let existing = store.bindings(params.draft_id)?;
        // An attachment that is being offered to the agent, or that the agent accepted, is not
        // bound again: a second binding would write over the claim, or over the evidence.
        if let Some(held) = existing
            .iter()
            .find(|binding| binding.transfer_id == params.transfer_id)
            && matches!(
                held.state,
                InsertionState::Inserting | InsertionState::AcceptedByAgent
            )
        {
            return Err(TransferError::DraftConflict {
                detail: format!(
                    "{} is {} on this draft, so it cannot be bound again",
                    params.transfer_id,
                    held.state.as_str()
                ),
            });
        }
        if existing.len() as u64 >= params.contribution.max_count.get()
            && !existing
                .iter()
                .any(|binding| binding.transfer_id == params.transfer_id)
        {
            return Err(TransferError::invalid(format!(
                "this operation accepts {} attachments and the draft already holds {}",
                params.contribution.max_count.get(),
                existing.len()
            )));
        }
        if row.revision != params.expected_revision {
            // As for an update: a binding's own first attempt is one explanation for the revision
            // having moved, and one action answers once.
            let refusal = TransferError::DraftConflict {
                detail: format!(
                    "this draft is at revision {} and the binding expects {}",
                    row.revision.get(),
                    params.expected_revision.get()
                ),
            };
            drop(store);
            return self.refuse_unless_performed(action, refusal);
        }
        // A method that needs the agent to open the file gets a narrow read grant over that one
        // file, inside the staging area and outside every repository. A typed submission is given
        // none when it is added; the claim of an offer gives it one.
        let grant = if params.contribution.insertion_method.needs_read_grant() {
            Some(self.read_grant_for(&handle, params.contribution.insertion_method, now)?)
        } else {
            None
        };
        // An attachment with no session of its own becomes the draft's when it is bound, in the
        // same transaction as the binding.
        let session_for_attachment = upload
            .session_id
            .is_none()
            .then_some(draft_session)
            .flatten();
        let ordinal = existing
            .iter()
            .map(|binding| binding.ordinal)
            .max()
            .unwrap_or(-1)
            .checked_add(1)
            .ok_or_else(|| TransferError::DraftConflict {
                detail: "the binding order cannot advance".to_owned(),
            })?;
        let next = crate::store::next_revision(row.revision)?;
        let binding = BindingRow {
            draft_id: params.draft_id,
            transfer_id: params.transfer_id,
            insertion_method: params.contribution.insertion_method,
            state: InsertionState::Recorded,
            upstream_evidence: None,
            failure_detail: None,
            grant_id: grant.as_ref().map(|grant| grant.grant_id),
            // Recorded with the binding, so the draft still discloses where the bytes go once the
            // call that declared it has returned.
            external_destination: params.contribution.external_destination.0.clone(),
            bound_at_ms: now,
            ordinal,
            binding_occurrence: Some(next),
            claimed_by: None,
            claim_grant: None,
        };
        let updated = DraftRow {
            revision: next,
            updated_at_ms: now,
            ..row
        };
        let mut bindings = existing
            .into_iter()
            .filter(|held| held.transfer_id != params.transfer_id)
            .collect::<Vec<_>>();
        bindings.push(binding.clone());
        bindings.sort_by_key(|held| held.ordinal);
        let mut handles = self.handles_of(&store, &bindings)?;
        let position = bindings
            .iter()
            .position(|held| held.transfer_id == params.transfer_id);
        // Neither the session this binding assigns nor the grant it carries is in the store yet,
        // so the reply names both from the rows that are about to be committed with it. Otherwise
        // the first reply would say the attachment belongs to no session while the committed row
        // says it belongs to the draft's, and the retained reply would keep that wrong value.
        if let Some(session_id) = session_for_attachment
            && let Some(slot) = position.and_then(|position| handles.get_mut(position))
        {
            slot.0.session_id = Nullable::some(session_id);
        }
        // An attachment bound to a draft that was sent to a session is held by it from here.
        let submitted_at = sent_to.map(|_| now);
        if submitted_at.is_some()
            && let Some(slot) = position.and_then(|position| handles.get_mut(position))
        {
            slot.0.submitted = true;
        }
        if let Some(grant) = &grant
            && let Some(slot) = position.and_then(|position| handles.get_mut(position))
        {
            slot.1 = Some(AttachmentReadGrant {
                grant_id: grant.grant_id,
                environment_id: grant.environment_id,
                transfer_id: grant.transfer_id,
                insertion_method: grant.insertion_method,
                host_path: grant.host_path.clone(),
                expires_at_ms: grant.expires_at_ms,
            });
        }
        let draft = self.compose_draft(&updated, &bindings, &handles)?;
        let attachment = draft
            .attachments
            .iter()
            .find(|attachment| attachment.handle.transfer_id == params.transfer_id)
            .cloned()
            .ok_or_else(|| TransferError::store("the binding that was written is not readable"))?;
        let result = AgentDraftAddAttachmentResult { draft, attachment };
        let mut worst = result.clone();
        worst_case(&mut worst.draft);
        check_result_size(&worst, "this draft with the attachment bound to it")?;
        let retained = match action {
            Some(action) => Some(action.retained(
                kr_cbor::to_canonical_vec(&result).map_err(TransferError::store)?,
                now,
            )),
            None => None,
        };
        // Everything above read, or built a row nothing has written: the binding is the first
        // write, and the host's question is asked under the lock before it.
        ask_admission(action)?;
        match commit_admitted(action, || {
            store.bind_attachment(
                &binding,
                params.expected_revision,
                grant.as_ref(),
                retained.as_ref(),
                session_for_attachment,
                submitted_at,
                open_limit,
            )
        })? {
            Some(_) => Ok(result),
            None => {
                drop(store);
                self.refuse_unless_performed(
                    action,
                    TransferError::DraftConflict {
                        detail: "this draft's revision moved while the binding was written"
                            .to_owned(),
                    },
                )
            }
        }
    }

    /// Records `sessions` as ended, because they have no worker any more, and ends the offers made
    /// to their agents.
    ///
    /// An insertion is the adapter's offer of an attachment to a live session's agent, so it ends
    /// with the session's worker. Every binding that no upstream evidence confirmed, of a draft that
    /// targets one of the sessions or was sent to one or of an upload that is the session's, is
    /// failed, and its draft takes a revision.
    /// An insertion the agent accepted stays accepted, and the completed upload is untouched: its
    /// handle, its bytes and its digest are what they were. A binding or a prompt for a draft of an
    /// ended session is refused from then on ([`TransferError::SessionEnded`]). The call is the same
    /// for a session already ended. Returns how many bindings it failed.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the journal cannot be written; nothing is
    /// recorded then.
    pub fn end_session_insertions(&self, sessions: &BTreeSet<SessionId>) -> Result<usize> {
        if sessions.is_empty() {
            return Ok(0);
        }
        let now = self.clock.now_ms();
        self.locked()?.end_sessions(sessions, now)
    }

    /// What a draft holds, without its text, for the worker of the session it targets.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::UnknownDraft`] for a draft that is not the actor's or targets
    /// another session, and [`TransferError::DraftConflict`] for one that targets no session or
    /// has already been sent to one by a prompt.
    pub fn insertion_facts(
        &self,
        actor: &ActorId,
        session_id: SessionId,
        draft_id: DraftId,
    ) -> Result<DraftFacts> {
        let store = self.locked()?;
        let row = draft_of(&store, draft_id, actor)?;
        self.check_environment(row.environment_id)?;
        check_targets(&store, &row, session_id, Sent::Never)?;
        let bindings = store.bindings(draft_id)?;
        let handles = self.handles_of(&store, &bindings)?;
        let facts = facts_of(&row, &bindings, &handles);
        check_result_size(&facts, "this draft's facts")?;
        Ok(facts)
    }

    /// What a draft holds and its text, from one revision, for the worker of the session it
    /// targets.
    ///
    /// The row, its text and its bindings are read under one hold of the store, so the facts and
    /// the text are of the revision the facts name.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::UnknownDraft`] for a draft that is not the actor's or targets
    /// another session, [`TransferError::DraftConflict`] for one that targets no session or has
    /// not been sent to one by a prompt, and [`TransferError::QuotaExceeded`] for one whose
    /// submission does not fit a reply.
    pub fn insertion_submission(
        &self,
        actor: &ActorId,
        session_id: SessionId,
        draft_id: DraftId,
    ) -> Result<DraftSubmission> {
        let store = self.locked()?;
        let row = draft_of(&store, draft_id, actor)?;
        self.check_environment(row.environment_id)?;
        check_targets(&store, &row, session_id, Sent::ToTheSession)?;
        let bindings = store.bindings(draft_id)?;
        let handles = self.handles_of(&store, &bindings)?;
        let submission = DraftSubmission {
            facts: facts_of(&row, &bindings, &handles),
            text: row.text.clone(),
        };
        check_result_size(&submission, "this draft's submission")?;
        Ok(submission)
    }

    /// Claims one binding for an offer to the agent, and issues the read grant over its file.
    ///
    /// One transaction: the draft is open, targets the worker's session and has not been sent by a
    /// prompt (a claim made `at_submission` expects it to have been sent to that session instead,
    /// and every other test stands); the binding is at the attempt the worker read and is
    /// `recorded`; its attachment is published, so there is a file to offer; the draft holds no
    /// more attachments than the operation accepts; the claim's deadline has not passed, read once
    /// the store is held; and the draft, as the claim leaves it and with the longest report of
    /// every offer in flight added, still fits the reply that carries it. The binding becomes
    /// `inserting` for the offer's owner, the grant is written, and the draft takes one revision.
    /// A repeat by the owner of a claim that stands is answered with the same grant and the draft
    /// as it now stands, so a reply that was lost leaves nothing behind.
    ///
    /// The claim is refused while the journal still holds sessions of earlier builds
    /// ([`Noting`]): a build that cannot read an `inserting` binding could open such a journal.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::DraftConflict`] for any condition above that does not hold,
    /// [`TransferError::SessionEnded`] for a session that has ended, [`TransferError::QuotaExceeded`]
    /// when the room is not there, and [`TransferError::StoreUnavailable`] while the journal is
    /// unsettled.
    pub fn insertion_begin(
        &self,
        actor: &ActorId,
        session_id: SessionId,
        begin: &InsertionBegin,
        boot_clock: &dyn kr_ipc::clock::SharedClock,
    ) -> Result<InsertionClaim> {
        let now = self.clock.now_ms();
        let mut store = self.locked()?;
        let row = draft_of(&store, begin.draft_id, actor)?;
        self.check_environment(row.environment_id)?;
        check_targets(
            &store,
            &row,
            session_id,
            if begin.at_submission {
                Sent::ToTheSession
            } else {
                Sent::Never
            },
        )?;
        let owner = owner_of(actor, begin.action_id);
        let attempt = attempt_of(begin.attempt)?;
        let bindings = store.bindings(begin.draft_id)?;
        let existing = bindings
            .iter()
            .find(|binding| binding.transfer_id == begin.transfer_id)
            .cloned()
            .ok_or_else(|| {
                TransferError::invalid(format!("{} is not bound to this draft", begin.transfer_id))
            })?;
        let handles = self.handles_of(&store, &bindings)?;
        // A repeat by the owner: the claim stands, and so does its grant.
        if existing.state == InsertionState::Inserting
            && existing.claimed_by.as_deref() == Some(owner.as_str())
            && existing.ordinal == attempt
            && let Some(grant) = existing.claim_grant
        {
            let grant = self.read_grant_of(&store, grant)?;
            return Ok(InsertionClaim {
                facts: facts_of(&row, &bindings, &handles),
                grant,
            });
        }
        if store.noting()? != Noting::Done {
            return Err(TransferError::store(
                "the journal still holds sessions of an earlier build, so no attachment can be \
                 offered to an agent until they have ended",
            ));
        }
        // Read now, with the store held, and before the grant is prepared and the commit made: a
        // claim that waited for the store is judged by the time it got it. The report of an action
        // that gave up at the deadline is made after the deadline and needs the store as well, so
        // it either follows this claim, which then settles, or comes first, and this claim finds
        // the deadline passed and is refused.
        if boot_clock.boot_elapsed_ms() >= begin.deadline_boot_ms.get() {
            return Err(TransferError::DraftConflict {
                detail: "the deadline of the action this claim is for has passed".to_owned(),
            });
        }
        if row.state != DraftState::Open {
            return Err(TransferError::DraftConflict {
                detail: format!(
                    "this draft is {}, so nothing is offered from it",
                    row.state.as_str()
                ),
            });
        }
        if existing.state != InsertionState::Recorded || existing.ordinal != attempt {
            return Err(TransferError::DraftConflict {
                detail: format!(
                    "{} is {} at attempt {} and the claim is for attempt {attempt}",
                    begin.transfer_id,
                    existing.state.as_str(),
                    existing.ordinal
                ),
            });
        }
        if existing.insertion_method != InsertionMethod::TypedSubmission {
            return Err(TransferError::invalid(format!(
                "{} is inserted by {}, and only a typed submission is offered by a worker",
                begin.transfer_id,
                existing.insertion_method.as_str()
            )));
        }
        if bindings.len() as u64 > begin.max_count.get() {
            return Err(TransferError::DraftConflict {
                detail: format!(
                    "this operation accepts {} attachments and the draft holds {}",
                    begin.max_count.get(),
                    bindings.len()
                ),
            });
        }
        let position = bindings
            .iter()
            .position(|binding| binding.transfer_id == begin.transfer_id)
            .ok_or_else(|| TransferError::store("the binding that was read is not there"))?;
        let upload = store
            .upload(begin.transfer_id)?
            .ok_or_else(|| unknown(begin.transfer_id))?;
        // The grant is over the staged file, which exists while the attachment is published. An
        // attachment that expired unused has no file left, and a claim would send the receiver to
        // nothing.
        if upload.state != UploadState::Published {
            return Err(TransferError::DraftConflict {
                detail: format!(
                    "{} is {} and not published, so there is no file to offer",
                    begin.transfer_id,
                    upload.state.as_str()
                ),
            });
        }
        let grant = self.read_grant_for(&handle_of(&upload)?, existing.insertion_method, now)?;
        let claimed = BindingRow {
            state: InsertionState::Inserting,
            upstream_evidence: None,
            failure_detail: None,
            claimed_by: Some(owner),
            claim_grant: Some(grant.grant_id),
            bound_at_ms: now,
            ..existing
        };
        let updated = DraftRow {
            revision: crate::store::next_revision(row.revision)?,
            updated_at_ms: now,
            ..row.clone()
        };
        let mut after = bindings.clone();
        after[position] = claimed.clone();
        let draft = self.compose_draft(&updated, &after, &handles)?;
        check_room(&draft, "this draft with the attachment being offered")?;
        let facts = facts_of(&updated, &after, &handles);
        let read_grant = AttachmentReadGrant {
            grant_id: grant.grant_id,
            environment_id: grant.environment_id,
            transfer_id: grant.transfer_id,
            insertion_method: grant.insertion_method,
            host_path: grant.host_path.clone(),
            expires_at_ms: grant.expires_at_ms,
        };
        store
            .bind_attachment(&claimed, row.revision, Some(&grant), None, None, None, None)?
            .ok_or_else(|| TransferError::DraftConflict {
                detail: "this draft's revision moved while the claim was written".to_owned(),
            })?;
        Ok(InsertionClaim {
            facts,
            grant: read_grant,
        })
    }

    /// Records what became of an offer, for the owner that claimed it, on the report of the worker
    /// of `session_id`.
    ///
    /// Only the owner's own claim is settled, at the attempt it was made for. Acceptance needs
    /// upstream evidence, and a write into the terminal is not evidence. An identical report
    /// repeated is answered with the state it recorded; a report that differs from what was
    /// recorded is refused. The text of the evidence or the detail is cut to the bound a draft's
    /// reply keeps room for. The claim's read grant is revoked with the report.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::UnknownDraft`] when nothing is named,
    /// [`TransferError::DraftConflict`] when the binding was not claimed by this owner at this
    /// attempt or was recorded otherwise, [`TransferError::SessionEnded`] when the session of the
    /// draft has ended, and [`TransferError::InvalidArgument`] when the attachment is not bound to
    /// that draft or acceptance carries no evidence.
    pub fn record_insertion_outcome(
        &self,
        actor: &ActorId,
        session_id: SessionId,
        report: &InsertionReport,
    ) -> Result<InsertionState> {
        let now = self.clock.now_ms();
        let mut store = self.locked()?;
        let row = draft_of(&store, report.draft_id, actor)?;
        self.check_environment(row.environment_id)?;
        // A report for a session that has ended cannot change what that end decided, whoever makes
        // it, and an exact repeat of one is no exception: it is said before anything is answered
        // as it stands.
        if store.session_has_ended(report.draft_id, report.transfer_id)? {
            return Err(TransferError::SessionEnded);
        }
        // Only the worker of the session the draft targets settles an offer from it, and is told
        // anything of one, a repeat included.
        if row.session_id != Some(session_id) {
            return Err(TransferError::UnknownDraft {
                draft: report.draft_id.to_string(),
            });
        }
        let owner = owner_of(actor, report.action_id);
        let attempt = attempt_of(report.attempt)?;
        let bindings = store.bindings(report.draft_id)?;
        let position = bindings
            .iter()
            .position(|binding| binding.transfer_id == report.transfer_id)
            .ok_or_else(|| {
                TransferError::invalid(format!("{} is not bound to this draft", report.transfer_id))
            })?;
        let existing = bindings[position].clone();
        let (state, evidence, detail) = match &report.outcome {
            ReportedOutcome::AcceptedByAgent {
                provenance,
                evidence,
            } => {
                if *provenance == kr_protocol::broker::ActionProvenance::TerminalInput {
                    return Err(TransferError::PermissionDenied {
                        detail: "bytes written into the terminal are not evidence that an agent \
                                 took an attachment"
                            .to_owned(),
                    });
                }
                let evidence = cut_to(evidence.trim(), MAX_INSERTION_REPORT_BYTES);
                if evidence.is_empty() {
                    return Err(TransferError::invalid(
                        "acceptance by an agent is recorded only with the upstream evidence for \
                         it",
                    ));
                }
                (InsertionState::AcceptedByAgent, Some(evidence), None)
            }
            ReportedOutcome::Failed { detail } => (
                InsertionState::Failed,
                None,
                Some(cut_to(detail, MAX_INSERTION_REPORT_BYTES)),
            ),
            ReportedOutcome::Unknown { detail } => (
                InsertionState::Unknown,
                None,
                Some(cut_to(detail, MAX_INSERTION_REPORT_BYTES)),
            ),
        };
        let claimed =
            existing.claimed_by.as_deref() == Some(owner.as_str()) && existing.ordinal == attempt;
        // The report the binding was settled with, repeated, is answered as it stands: its
        // acknowledgement was lost, and nothing it says is new.
        if claimed
            && existing.state != InsertionState::Inserting
            && existing.state == state
            && existing.upstream_evidence == evidence
            && existing.failure_detail == detail
        {
            return Ok(existing.state);
        }
        if !claimed {
            return Err(TransferError::DraftConflict {
                detail: format!(
                    "{} was not claimed by this action at attempt {attempt}",
                    report.transfer_id
                ),
            });
        }
        if existing.state != InsertionState::Inserting {
            return Err(TransferError::DraftConflict {
                detail: format!(
                    "{} was recorded as {} and this report says otherwise",
                    report.transfer_id,
                    existing.state.as_str()
                ),
            });
        }
        let settled = BindingRow {
            state,
            upstream_evidence: evidence,
            failure_detail: detail,
            bound_at_ms: now,
            ..existing
        };
        // The draft this outcome produces has to fit the frame that carries it, with the room the
        // other offers in flight keep for theirs.
        {
            let mut after = bindings.clone();
            after[position] = settled.clone();
            let handles = self.handles_of(&store, &after)?;
            let updated = DraftRow {
                revision: crate::store::next_revision(row.revision)?,
                updated_at_ms: now,
                ..row.clone()
            };
            let composed = self.compose_draft(&updated, &after, &handles)?;
            check_room(&composed, "this draft with the outcome recorded on it")?;
        }
        store
            // The outcome changes the binding's state and nothing about which session owns the
            // attachment.
            .bind_attachment(&settled, row.revision, None, None, None, None, None)?
            .ok_or_else(|| TransferError::DraftConflict {
                detail: "this draft's revision moved while the outcome was written".to_owned(),
            })?;
        Ok(state)
    }

    /// Returns the owner's ordered bindings and any matching settlement from one snapshot.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::UnknownDraft`] for a missing draft, another owner or a different
    /// session. Refuses a partial or oversized reply.
    pub fn paste_read(
        &self,
        actor: &ActorId,
        params: &InputPasteReadParams,
    ) -> Result<InputPasteReadResult> {
        let view = self
            .locked()?
            .paste_read(actor, params, self.clock.now_ms())?;
        check_result_size(&view, "the binding review")?;
        Ok(view)
    }

    /// Claims one binding for a paste of its file's path into the terminal, and issues the read
    /// grant over its file.
    ///
    /// The claim is one transaction, as [`TransferService::insertion_begin`] makes one, for a
    /// binding that a person inserts by hand, which a typed offer refuses: the draft is open,
    /// targets the worker's session and has not been sent by a prompt; the binding is at the attempt
    /// the worker read and is `recorded`; its attachment is published, so there is a file to paste;
    /// the claim's deadline has not passed, read once the store is held; and the draft, as the claim
    /// leaves it, still fits the reply that carries it. The binding becomes `inserting` for the
    /// action, the grant is written, the draft takes one revision and the record of the paste is
    /// made with the product and the foreground group, which the worker compares again at the
    /// write. The number of files a draft holds is no bound here.
    ///
    /// The record of the action is read first. A repeat by the owner of a claim that stands is
    /// answered with the same grant and the draft as it now stands; the same action with another
    /// payload, draft, file, attempt, product or group is a conflict, and so is an action that was
    /// settled: a paste is made again by a new action.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::IdConflict`] when the action was used for another paste,
    /// [`TransferError::DraftConflict`] for any other condition above that does not hold,
    /// [`TransferError::SessionEnded`] for a session that has ended,
    /// [`TransferError::QuotaExceeded`] when the room is not there, and
    /// [`TransferError::StoreUnavailable`] while the journal is unsettled.
    pub fn paste_begin(
        &self,
        actor: &ActorId,
        session_id: SessionId,
        begin: &PasteBegin,
        boot_clock: &dyn kr_ipc::clock::SharedClock,
    ) -> Result<InsertionClaim> {
        let now = self.clock.now_ms();
        let mut store = self.locked()?;
        let row = draft_of(&store, begin.draft_id, actor)?;
        self.check_environment(row.environment_id)?;
        check_targets(&store, &row, session_id, Sent::Never)?;
        let owner = owner_of(actor, begin.action_id);
        let attempt = attempt_of(begin.attempt)?;
        let bindings = store.bindings(begin.draft_id)?;
        let handles = self.handles_of(&store, &bindings)?;
        if let Some(held) = store.paste(actor, begin.action_id.get())? {
            if held.draft_id != begin.draft_id
                || held.transfer_id != begin.transfer_id
                || held.attempt != attempt
                || held.session_id != session_id
                || held.shown_revision != Some(begin.shown_revision)
                || held.binding_occurrence != Some(begin.binding_occurrence)
                || held.payload_digest != begin.payload_digest
            {
                return Err(TransferError::IdConflict {
                    action: begin.action_id.to_string(),
                    method: "input.paste_path".to_owned(),
                });
            }
            // A repeat by the owner: the claim stands, and so does its grant.
            if held.record == PasteRecord::Claimed
                && held.product == begin.product.as_str()
                && held.foreground_group == begin.group.get()
                && let Some(existing) = bindings
                    .iter()
                    .find(|binding| binding.transfer_id == begin.transfer_id)
                && existing.state == InsertionState::Inserting
                && existing.claimed_by.as_deref() == Some(owner.as_str())
                && existing.ordinal == attempt
                && existing.binding_occurrence == Some(begin.binding_occurrence)
                && let Some(grant) = existing.claim_grant
            {
                let grant = self.read_grant_of(&store, grant)?;
                return Ok(InsertionClaim {
                    facts: facts_of(&row, &bindings, &handles),
                    grant,
                });
            }
            return Err(TransferError::DraftConflict {
                detail: "this action's paste was claimed or settled already; a paste that is made \
                         again is a new action"
                    .to_owned(),
            });
        }
        let existing = bindings
            .iter()
            .find(|binding| binding.transfer_id == begin.transfer_id)
            .cloned()
            .ok_or_else(|| {
                TransferError::invalid(format!("{} is not bound to this draft", begin.transfer_id))
            })?;
        if store.noting()? != Noting::Done {
            return Err(TransferError::store(
                "the journal still holds sessions of an earlier build, so no file can be pasted \
                 until they have ended",
            ));
        }
        // Read now, with the store held, as a claim of an offer reads it: a claim that waited for
        // the store is judged by the time it got it, and a worker that gave up at the deadline
        // reports after it.
        if boot_clock.boot_elapsed_ms() >= begin.deadline_boot_ms.get() {
            return Err(TransferError::DraftConflict {
                detail: "the deadline of the action this claim is for has passed".to_owned(),
            });
        }
        if row.state != DraftState::Open {
            return Err(TransferError::DraftConflict {
                detail: format!(
                    "this draft is {}, so nothing is pasted from it",
                    row.state.as_str()
                ),
            });
        }
        if existing.state != InsertionState::Recorded || existing.ordinal != attempt {
            return Err(TransferError::DraftConflict {
                detail: format!(
                    "{} is {} at attempt {} and the claim is for attempt {attempt}",
                    begin.transfer_id,
                    existing.state.as_str(),
                    existing.ordinal
                ),
            });
        }
        // Check again inside the transaction before taking the claim.
        if row.revision != begin.shown_revision
            || existing.binding_occurrence != Some(begin.binding_occurrence)
        {
            return Err(TransferError::DraftConflict {
                detail: "the selected binding or draft changed before the claim".to_owned(),
            });
        }
        if existing.insertion_method != InsertionMethod::ManualTerminalWorkflow {
            return Err(TransferError::invalid(format!(
                "{} is inserted by {}, and only a file inserted by hand is pasted",
                begin.transfer_id,
                existing.insertion_method.as_str()
            )));
        }
        let position = bindings
            .iter()
            .position(|binding| binding.transfer_id == begin.transfer_id)
            .ok_or_else(|| TransferError::store("the binding that was read is not there"))?;
        let upload = store
            .upload(begin.transfer_id)?
            .ok_or_else(|| unknown(begin.transfer_id))?;
        // The grant is over the staged file, which exists while the attachment is published.
        if upload.state != UploadState::Published {
            return Err(TransferError::DraftConflict {
                detail: format!(
                    "{} is {} and not published, so there is no file to paste",
                    begin.transfer_id,
                    upload.state.as_str()
                ),
            });
        }
        let grant = self.read_grant_for(&handle_of(&upload)?, existing.insertion_method, now)?;
        let claimed = BindingRow {
            state: InsertionState::Inserting,
            upstream_evidence: None,
            failure_detail: None,
            claimed_by: Some(owner),
            claim_grant: Some(grant.grant_id),
            bound_at_ms: now,
            ..existing
        };
        let updated = DraftRow {
            revision: crate::store::next_revision(row.revision)?,
            updated_at_ms: now,
            ..row.clone()
        };
        let mut after = bindings.clone();
        after[position] = claimed.clone();
        let draft = self.compose_draft(&updated, &after, &handles)?;
        check_room(&draft, "this draft with the attachment being pasted")?;
        let facts = facts_of(&updated, &after, &handles);
        let read_grant = AttachmentReadGrant {
            grant_id: grant.grant_id,
            environment_id: grant.environment_id,
            transfer_id: grant.transfer_id,
            insertion_method: grant.insertion_method,
            host_path: grant.host_path.clone(),
            expires_at_ms: grant.expires_at_ms,
        };
        let paste = PasteRow {
            actor_id: actor.clone(),
            action_id: begin.action_id.get(),
            session_id,
            draft_id: begin.draft_id,
            transfer_id: begin.transfer_id,
            attempt,
            shown_revision: Some(begin.shown_revision),
            binding_occurrence: Some(begin.binding_occurrence),
            open_request: None,
            payload_digest: begin.payload_digest,
            product: begin.product.as_str().to_owned(),
            foreground_group: begin.group.get(),
            record: PasteRecord::Claimed,
            draft_revision: None,
            recorded_at_ms: now,
        };
        store
            .claim_paste(&paste, &claimed, row.revision, &grant)?
            .ok_or_else(|| TransferError::DraftConflict {
                detail: "this draft's revision moved while the claim was written".to_owned(),
            })?;
        Ok(InsertionClaim {
            facts,
            grant: read_grant,
        })
    }

    /// Records what became of a paste, for the owner that claimed it, on the report of the worker
    /// of `session_id`, and answers with how it was settled and the draft's revision then.
    ///
    /// The record of the action is read before the binding is looked for: a paste that was made
    /// removed its binding, and the record is what answers a repeat of the report, with the same
    /// settlement and revision. A report that differs from the one recorded is refused. A paste that
    /// was made removes the one binding, advances the draft's revision once and revokes both
    /// grants of the file in one transaction; one that was not made, or was refused inside the
    /// boundary with proof that nothing was written, puts the binding back as `recorded`; one that
    /// may have been made leaves the binding `unknown`, and nothing pastes it again. With
    /// `withheld`, the daemon being under privacy mode, the record keeps that the paste was
    /// settled and nothing of how, and a repeat is answered that the result is not kept.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::UnknownDraft`] for a worker that did not claim the paste,
    /// [`TransferError::IdConflict`] for another payload than the claim's,
    /// [`TransferError::DraftConflict`] when no paste was claimed under the action, the report does
    /// not match the claim or says otherwise than the record, [`TransferError::SessionEnded`] when
    /// the session of the draft has ended, and a retained refusal under the code of an unknown
    /// outcome for a repeat of a report settled under privacy mode.
    pub fn paste_report(
        &self,
        actor: &ActorId,
        session_id: SessionId,
        report: &PasteReport,
        withheld: bool,
    ) -> Result<PasteReported> {
        let now = self.clock.now_ms();
        let mut store = self.locked()?;
        let Some(held) = store.paste(actor, report.action_id.get())? else {
            return Err(TransferError::DraftConflict {
                detail: "no paste was claimed under this action".to_owned(),
            });
        };
        // Only the worker of the session that claimed the paste settles it, and is told anything of
        // it, a repeat included.
        if held.session_id != session_id {
            return Err(TransferError::UnknownDraft {
                draft: report.draft_id.to_string(),
            });
        }
        let attempt = attempt_of(report.attempt)?;
        if held.payload_digest != report.payload_digest {
            return Err(TransferError::IdConflict {
                action: report.action_id.to_string(),
                method: "input.paste_path".to_owned(),
            });
        }
        if held.draft_id != report.draft_id
            || held.transfer_id != report.transfer_id
            || held.attempt != attempt
            || held.shown_revision != Some(report.shown_revision)
            || held.binding_occurrence != Some(report.binding_occurrence)
        {
            return Err(TransferError::DraftConflict {
                detail: format!(
                    "{} was not claimed by this action at attempt {attempt}",
                    report.transfer_id
                ),
            });
        }
        let wanted = PasteRecord::from(report.outcome);
        let warning = (wanted == PasteRecord::Pasted)
            .then_some(report.outcome == PasteSettlement::PastedWithOpenRequest);
        match held.record {
            // A report settled under privacy mode keeps no result to answer a repeat with.
            PasteRecord::Withheld => {
                return Err(TransferError::Retained {
                    code: ErrorCode::OutcomeUnknown,
                    detail: "the result of this paste is not kept".to_owned(),
                });
            }
            PasteRecord::Claimed => {}
            settled if settled == wanted && held.open_request == warning => {
                let draft_revision = held.draft_revision.ok_or_else(|| {
                    TransferError::store("a settled paste has no revision recorded")
                })?;
                return Ok(PasteReported {
                    settlement: report.outcome,
                    draft_revision,
                });
            }
            settled => {
                return Err(TransferError::DraftConflict {
                    detail: format!(
                        "this paste was settled as {} and this report says otherwise",
                        settled.as_str()
                    ),
                });
            }
        }
        if held.product != report.product.as_str() || held.foreground_group != report.group.get() {
            return Err(TransferError::DraftConflict {
                detail: "the product or the group of this report is not the claim's".to_owned(),
            });
        }
        if store.session_has_ended(report.draft_id, report.transfer_id)? {
            return Err(TransferError::SessionEnded);
        }
        let row = draft_of(&store, report.draft_id, actor)?;
        self.check_environment(row.environment_id)?;
        let owner = owner_of(actor, report.action_id);
        let bindings = store.bindings(report.draft_id)?;
        let existing = bindings
            .iter()
            .find(|binding| binding.transfer_id == report.transfer_id)
            .filter(|binding| {
                binding.state == InsertionState::Inserting
                    && binding.claimed_by.as_deref() == Some(owner.as_str())
                    && binding.ordinal == attempt
                    && binding.binding_occurrence == Some(report.binding_occurrence)
            })
            .ok_or_else(|| TransferError::DraftConflict {
                detail: format!(
                    "{} is not claimed by this action at attempt {attempt}",
                    report.transfer_id
                ),
            })?;
        let draft_revision = store
            .settle_paste(&held, existing, report.outcome, row.revision, now, withheld)?
            .ok_or_else(|| TransferError::DraftConflict {
                detail: "this draft's revision moved while the outcome was written".to_owned(),
            })?;
        Ok(PasteReported {
            settlement: report.outcome,
            draft_revision,
        })
    }

    /// Records that a draft is sent to a session, which is what moves its attachments onto the
    /// session's retention.
    ///
    /// Submission itself is a separate action performed elsewhere: this records its consequence for
    /// storage and nothing else, and it is recorded when the prompt is about to be sent, so that
    /// nothing that happens to the prompt afterwards can leave a file this host was asked to hand
    /// to a session on the seven-day window. A draft is sent to one session ([`Store::record_prompt`]),
    /// and an attachment bound to it afterwards is the session's too, so recording the draft again
    /// is safe and adds nothing to the journal; it writes the markers of the files the draft holds
    /// then, and a file that has none gets its first marker from the next record that names it.
    /// The draft must still be at the content revision the caller confirmed.
    /// Returns how many attachments the draft holds.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::UnknownDraft`] when the draft is not this actor's,
    /// [`TransferError::NotAdmitted`] when the admission the prompt arrived under no longer stands
    /// where the record is made, [`TransferError::DraftConflict`] for a stale content revision or a draft written for
    /// another application than `application_instance_id`, the one the prompt is for, or under
    /// another binding revision of it than `binding_revision`, the one the prompt names, and what
    /// [`Store::record_prompt`] returns otherwise.
    #[expect(
        clippy::too_many_arguments,
        reason = "a prompt's record is the draft it sends, the session, application and binding \
                  revision it is for, the privacy generation it arrived under and the admission \
                  it must still stand under; none of them can be derived from another"
    )]
    pub fn record_prompt(
        &self,
        actor: &ActorId,
        draft_id: DraftId,
        expected_revision: DraftRevision,
        session_id: SessionId,
        application_instance_id: ApplicationInstanceId,
        binding_revision: AgentBindingRevision,
        privacy_generation: u64,
        admission: &Admission,
    ) -> Result<usize> {
        let now = self.clock.now_ms();
        let mut store = self.locked()?;
        draft_of(&store, draft_id, actor)?;
        // The record is a write that outlasts the prompt, so it is made only under an admission
        // that still stands: the service takes its own lock and opens its own transaction, and
        // both wait, so a deadline that passed or a registration that was withdrawn while the
        // prompt was queued is refused here and records nothing.
        admission.ask()?;
        let (attachments, carried) = admission.commit(|| {
            store.record_prompt(
                draft_id,
                expected_revision,
                session_id,
                application_instance_id,
                binding_revision,
                now,
            )
        })?;
        // The markers are written after the journal's commit and outside the admission's hold,
        // under the lock this call took, so no other writer comes between the two: a marker
        // exists only for a binding that the journal's transaction read and found not failed. A
        // marker that cannot be written, a closed store, or a stop between the two commits does
        // not fail the prompt, which the journal's record decides; the failure is not reported.
        let _ = store.keep_prompt_markers(draft_id, session_id, &carried, now, privacy_generation);
        Ok(attachments)
    }

    /// Tells the store of prompt markers how this daemon started, before anything is served.
    ///
    /// `restart_bound` is set when the privacy record could not vouch for the moment privacy mode
    /// last took effect and its generation is above nought. The store then puts every marker it
    /// held at its open behind its restart fence, for this start and every later one. It does the
    /// same when `generation` is below the highest generation among the markers above the fence,
    /// which a record that was lost or put back shows. A fence that cannot be raised closes the
    /// store of prompt markers for this boot: prompts are still recorded and no marker is written.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the journal's lock is poisoned.
    pub fn note_restart(&self, generation: u64, restart_bound: bool) -> Result<()> {
        self.locked()?.note_restart(generation, restart_bound);
        Ok(())
    }

    /// Lists one page of the images session `session_id` was sent, newest first: the files of
    /// `environment_id` that a recorded prompt carried to it, each with its thumbnail and the moment
    /// of the first prompt marker stored for it.
    ///
    /// `carried` is what the door decided the read is held to, `after` is the position the page
    /// before this one ended at, and the page is filled while its whole encoding stays within
    /// `size_budget` bytes, measured as it is sent: with the cursor of its last file when a file
    /// follows it and with none when it ends the list. The door's decision is the authority: this
    /// checks nothing about the caller. A session with no image is answered with an empty page and
    /// no cursor.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the page cannot be read.
    pub fn session_images(
        &self,
        environment_id: EnvironmentId,
        session_id: SessionId,
        carried: Carried,
        after: Option<&SessionImagesCursor>,
        size_budget: u64,
    ) -> Result<SessionImagesResult> {
        self.check_environment(environment_id)?;
        // The service's one lock is held for the whole read, so the markers the scan names and the
        // journal rows it checks them against are read together.
        let store = self.locked()?;
        let read = store.read_prompt_markers().map_err(TransferError::store)?;
        let mut page = Page::default();
        let mut next = Nullable::null();
        let mut at = after.map(|cursor| (cursor.sent_at_ms.get(), cursor.transfer_id.get()));
        // The listed file the page has not taken yet. A file is placed once the one after it is
        // known, so the page is measured as it will be sent: with a cursor when a file follows
        // its last file, and with none when it is the end of the list.
        let mut held: Option<SessionImage> = None;
        let mut ended = false;
        'scan: loop {
            let batch = read
                .batch(session_id.get(), carried, at, SESSION_IMAGES_BATCH)
                .map_err(TransferError::store)?;
            let last_batch = batch.len() < SESSION_IMAGES_BATCH;
            for candidate in &batch {
                at = Some((candidate.carried_at_ms, candidate.transfer_id));
                let Some(row) =
                    store.listed_upload(candidate.transfer_id, candidate.draft_id, session_id)?
                else {
                    continue;
                };
                let listed = SessionImage {
                    handle: handle_of(&row)?,
                    sent_at_ms: TimestampMs::new(candidate.carried_at_ms),
                };
                if let Some(taken) = held.replace(listed)
                    && place(&mut page, taken, true, size_budget)? == Placed::PageFull
                {
                    ended = true;
                    break 'scan;
                }
            }
            if last_batch {
                break;
            }
        }
        if !ended
            && let Some(last) = held
            && place(&mut page, last, false, size_budget)? == Placed::PageFull
        {
            ended = true;
        }
        if ended && let Some(kept) = page.images.last() {
            // The page ends at the first file that does not fit, and the cursor is the position
            // of the file before it: a page is never left with a cursor and no file after it.
            next = Nullable::some(cursor_of(kept));
        }
        Ok(SessionImagesResult {
            images: page.images,
            next,
        })
    }

    /// Returns where the journal stands with the sessions whose agents may be sent a prompt that
    /// names a draft without this host being told ([`Self::note_unseen_prompt_sessions`]): owed the
    /// noting, holding the noted sessions, or done.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the journal cannot be read.
    pub fn noting(&self) -> Result<Noting> {
        self.locked()?.noting()
    }

    /// Notes `sessions` as ones whose agents may be sent a prompt that names a draft without this
    /// host being told, and that the noting is done.
    ///
    /// A worker of a build that predates the control daemon's record of draft prompts takes one on
    /// its own socket, so the host cannot know which drafts the session's agent has been sent. The
    /// sweep therefore keeps an attachment that such a session names as it keeps what was submitted
    /// to the session: an attachment that belongs to it, or one that a draft holds that targets it
    /// or holds another attachment that belongs to it. Nothing is recorded per draft, so a binding
    /// made at any time, in any order, between any drafts is covered when the sweep looks.
    ///
    /// The host notes every session it knows when a daemon of this build first starts over a journal
    /// an earlier build wrote ([`Noting::Owed`]), which are the sessions of earlier builds, and
    /// notes nothing after. A journal this build makes is [`Noting::Done`] from the start.
    ///
    /// An attachment that none of those relations ties to a session, one held only by a draft that
    /// names no session included, stays on the seven-day window of an unused attachment. The host
    /// cannot tell which draft a prompt it was not told of sent, and keeping every attachment a
    /// draft holds while any noted session is retained would end that window indefinitely, since
    /// the registry keeps a record of every session it has listed.
    ///
    /// What an earlier worker was sent stays with its session for as long as the session does, and
    /// the registry keeps a record of every session it has listed, so the sessions noted here are
    /// not retained any less as time passes. The noting ends instead when no session noted here can
    /// run a worker, which each of them reaches once its worker has ended and the host has
    /// confirmed it: the host then calls [`Self::settle_unseen_prompt_sessions`], which puts what
    /// each names under its retention and forgets the sessions.
    ///
    /// Remove this, the settling, the sweep's reading of the noted sessions and the journal's
    /// unsettled schema version once no supported upgrade can start from a journal still at that
    /// version, and have the build that removes them refuse such a journal.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the journal cannot be written; nothing is
    /// noted then.
    pub fn note_unseen_prompt_sessions(&self, sessions: &BTreeSet<SessionId>) -> Result<()> {
        let now = self.clock.now_ms();
        self.locked()?.note_unseen_prompt_sessions(sessions, now)
    }

    /// Returns the sessions noted by [`Self::note_unseen_prompt_sessions`] and not yet settled by
    /// [`Self::settle_unseen_prompt_sessions`].
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the journal cannot be read.
    pub fn unseen_prompt_sessions(&self) -> Result<BTreeSet<SessionId>> {
        self.locked()?.unseen_prompt_sessions()
    }

    /// Ends the noting of the sessions whose agents may have been sent a prompt that names a draft
    /// without this host being told: what each noted session names is put under that session's
    /// retention, as it would be had a prompt this host knows of submitted it, and the sessions are
    /// forgotten, so the sweep reads none of them after. Returns how many attachments were put under
    /// a session.
    ///
    /// The host calls this once no noted session can run a worker, because only then is what a
    /// session names, as the relations read it, all there will be: a session that cannot take a
    /// prompt cannot be sent one. A session whose worker is still running, or may be, is kept noted.
    /// An attachment that a noted session names and that belongs to none becomes that session's: it
    /// follows that session's retention alone from then on, and can be bound to no draft for
    /// another session. Where two noted sessions name it, it goes to the first by identifier.
    ///
    /// Both tables the noting kept in the journal go with it, and the journal moves to the schema
    /// version that holds nothing noted ([`Noting::Done`]), so no later start notes the sessions
    /// again.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the journal cannot be written; nothing is
    /// settled then.
    pub fn settle_unseen_prompt_sessions(&self) -> Result<usize> {
        let now = self.clock.now_ms();
        self.locked()?.settle_unseen_prompt_sessions(now)
    }

    /// Returns one draft with its bindings.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::UnknownDraft`] when nothing is named.
    pub fn draft(&self, actor: &ActorId, draft_id: DraftId) -> Result<DraftRecord> {
        let store = self.locked()?;
        let row = draft_of(&store, draft_id, actor)?;
        let bindings = store.bindings(draft_id)?;
        let handles = self.handles_of(&store, &bindings)?;
        drop(store);
        let record = self.compose_draft(&row, &bindings, &handles)?;
        // The same budget a mutation is held to. A record too large to send is refused with the
        // reason rather than turned into a frame the connection cannot carry.
        check_result_size(&record, "this draft")?;
        Ok(record)
    }

    /// Returns one narrow read grant, refusing a revoked or expired one.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::PermissionDenied`] when the grant is unknown, revoked or expired.
    pub fn read_grant(&self, grant_id: GrantId) -> Result<AttachmentReadGrant> {
        let store = self.locked()?;
        let row = store
            .grant(grant_id)?
            .ok_or_else(|| TransferError::PermissionDenied {
                detail: format!("{grant_id} is not a read grant this environment issued"),
            })?;
        self.check_environment(row.environment_id)?;
        if row.revoked {
            return Err(TransferError::PermissionDenied {
                detail: format!("read grant {grant_id} has been revoked"),
            });
        }
        if row.expires_at_ms.get() <= self.clock.now_ms().get() {
            return Err(TransferError::PermissionDenied {
                detail: format!("read grant {grant_id} has expired"),
            });
        }
        Ok(AttachmentReadGrant {
            grant_id: row.grant_id,
            environment_id: row.environment_id,
            transfer_id: row.transfer_id,
            insertion_method: row.insertion_method,
            host_path: row.host_path,
            expires_at_ms: row.expires_at_ms,
        })
    }

    /// Resolves everything an earlier daemon left unfinished.
    ///
    /// Two jobs, both idempotent.
    ///
    /// A publication interrupted between its two commits is resolved from the identity the row
    /// recorded and the digest it verified: whichever name holds that object says what happened,
    /// and the digest says whether its bytes are still the ones that were verified. A row whose
    /// object is in neither place, or whose bytes are no longer those, is invalidated, because no
    /// handle can name it. Neither of those stops the pass: the row ends invalidated and the rows
    /// behind it are resolved in the same pass. A storage or journal failure still does stop it,
    /// because it says nothing about what the staging area holds.
    ///
    /// A payload whose upload is closed but whose bytes are still on disk is removed, and only then
    /// is its reservation released. That is the other half of the cleanup contract: a removal that
    /// failed, or a daemon that died between the row and the unlink, leaves bytes charged and a row
    /// marked, and this is what retries it.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the journal cannot be read or written.
    pub fn recover(&self) -> Result<Recovery> {
        let now = self.clock.now_ms();
        let payloads = self.payloads.lock().map_err(|_| poisoned())?;
        let mut recovery = Recovery::default();
        let pending = self.locked()?.uploads_in(&[UploadState::Publishing])?;
        for row in pending {
            self.resolve_publication(&row, now)?;
            let resolved = self.locked()?.upload(row.transfer_id)?;
            match resolved.map(|row| row.state) {
                Some(UploadState::Published) => recovery.completed_publications += 1,
                _ => recovery.unresolved_publications += 1,
            }
        }
        // Nothing here yet: claims are resolved below, after the cleanup they depend on.
        // A snapshot whose construction was interrupted is a reservation with no caller behind
        // it: nothing will ever open it, and its bytes and its transfer slot stay charged until
        // something closes it. Nothing is being staged yet at this point, so every reserving row
        // found here is one an earlier daemon left.
        let reserving = self
            .locked()?
            .snapshots_in(crate::store::SnapshotState::Reserving)?;
        for row in reserving {
            self.release_snapshot_held(
                &row,
                crate::store::SnapshotState::Failed,
                Some("this snapshot was still being staged when its daemon ended"),
                now,
            )?;
            recovery.interrupted_snapshots += 1;
        }
        let (removed, unremovable) = self.retry_cleanup()?;
        recovery.removed_payloads = removed;
        recovery.unremovable_payloads = unremovable;
        recovery.orphans_removed = self.reconcile_orphans()?;
        // After the cleanup, because a cancellation's answer is true only once its payload is gone.
        // A claim with no result is a two-commit effect that was interrupted between its commits;
        // a repeat completes it from the row too, and this is what settles one whose caller never
        // comes back.
        recovery.resolved_claims = self.resolve_claims()?;
        drop(payloads);
        Ok(recovery)
    }

    /// Completes every action claim whose effect has since settled.
    ///
    /// A claim with no result is a two-commit effect that was interrupted between its commits. The
    /// transfer it names has a state now, and that state is the answer: published means the handle,
    /// and anything terminal means the refusal the repeat would have been given.
    fn resolve_claims(&self) -> Result<usize> {
        let claims = self.locked()?.unfinished_claims()?;
        let mut resolved = 0;
        for claim in claims {
            let Some(transfer_id) = claim.transfer else {
                continue;
            };
            let Some(row) = self.locked()?.upload(transfer_id)? else {
                continue;
            };
            // The method decides the shape of the answer. A claim made for a finish is never
            // completed with a cancellation's result, whatever became of the transfer, because a
            // caller decodes the reply as the shape its own method returns.
            let settled = match (claim.method.as_str(), row.state) {
                (UPLOAD_FINISH, UploadState::Published) => {
                    let result = UploadFinishResult {
                        handle: handle_of(&row)?,
                        // This claim is what published it, which is what the live paths record.
                        already_published: false,
                        preview_unavailable: Nullable(row.preview_unavailable.clone()),
                    };
                    Settled::Result(
                        kr_cbor::to_canonical_vec(&result).map_err(TransferError::store)?,
                    )
                }
                // A publication that ended in neither of those ways ended as a refusal, and the
                // repeat is owed that refusal rather than a handle that names nothing: the one a
                // retry of the finish is given, so that recovery and a retry record the same
                // answer under the same code and the same words, whichever way the upload ended.
                (
                    UPLOAD_FINISH,
                    UploadState::Invalidated | UploadState::Expired | UploadState::Cancelled,
                ) => {
                    let refusal = publication_refusal(&row);
                    Settled::Failure(refusal.code(), refusal.to_string())
                }
                // Cancelled *and* released: the bytes are only back in the budget once the payload
                // is gone, and a result that said otherwise would be wrong. A row still marked for
                // cleanup is left to the next pass, which runs after the retry that removes it.
                (UPLOAD_CANCEL, UploadState::Cancelled) if !row.cleanup_pending => {
                    let result = UploadCancelResult {
                        transfer_id,
                        state: row.state,
                        // The reservation this upload made, not the field the release zeroed.
                        released_byte_len: U64::new(row.declared_byte_len),
                    };
                    Settled::Result(
                        kr_cbor::to_canonical_vec(&result).map_err(TransferError::store)?,
                    )
                }
                // Still in flight, or ended in a way this claim's method does not describe. The
                // record stays open and the next pass looks again.
                _ => continue,
            };
            let wrote = match settled {
                Settled::Result(encoded) => self.locked()?.complete_action(
                    &claim.actor_id,
                    claim.action_id,
                    &claim.method,
                    claim.payload_digest,
                    &encoded,
                )?,
                Settled::Failure(code, detail) => self.locked()?.fail_action(
                    &claim.actor_id,
                    claim.action_id,
                    &claim.method,
                    claim.payload_digest,
                    code.as_str(),
                    &detail,
                )?,
            };
            if wrote {
                resolved += 1;
            }
        }
        Ok(resolved)
    }

    /// Removes every payload a closed transfer left behind, and releases its bytes.
    ///
    /// Returns how many were removed and how many still could not be.
    pub(crate) fn retry_cleanup(&self) -> Result<(usize, usize)> {
        let mut removed = 0;
        let mut unremovable = 0;
        // Both lists are bound to locals first. A guard in the head of a `for` loop lives for the
        // whole body, and the body takes the journal again.
        let uploads = self.locked()?.uploads_needing_cleanup()?;
        for row in uploads {
            match self.discard_payloads(&row) {
                Ok(()) => removed += 1,
                // A removal that still fails keeps its row marked and its bytes charged. The next
                // pass tries again rather than forgetting the file exists.
                Err(_) => unremovable += 1,
            }
        }
        let snapshots = self.locked()?.snapshots_needing_cleanup()?;
        for row in snapshots {
            match self.discard_snapshot_payload(&row) {
                Ok(()) => removed += 1,
                Err(_) => unremovable += 1,
            }
        }
        Ok((removed, unremovable))
    }

    /// Removes every payload in the staging areas that no row accounts for.
    ///
    /// This is the cleanup ownership of a file created before its row was. `upload.begin` creates
    /// the payload first, so a daemon that died between the create and the commit, or a commit that
    /// failed and whose own removal failed too, leaves a name with nothing behind it. Every name in
    /// these three areas is derived from a transfer identifier, so the journal can be asked about
    /// each one.
    fn reconcile_orphans(&self) -> Result<usize> {
        let mut removed = 0;
        for directory in [
            self.staging.incomplete(),
            self.staging.complete(),
            self.staging.snapshots(),
        ] {
            let entries =
                std::fs::read_dir(directory.display_path()).map_err(TransferError::staging)?;
            let mut removed_here = 0;
            for entry in entries {
                let Ok(entry) = entry else { continue };
                let name = entry.file_name().to_string_lossy().to_string();
                let Ok(relative) = RelativeName::parse(&name) else {
                    continue;
                };
                let Some(transfer_id) = StorageName::transfer_of(&name) else {
                    continue;
                };
                let accounted = {
                    let store = self.locked()?;
                    let upload = store.upload(transfer_id)?;
                    let snapshot = store.snapshot(transfer_id)?;
                    upload.is_some_and(|row| row.state.holds_payload() || row.cleanup_pending)
                        || snapshot
                            .is_some_and(|row| row.state.holds_bytes() || row.cleanup_pending)
                };
                if accounted {
                    continue;
                }
                if directory.remove(&relative).is_ok() {
                    removed_here += 1;
                }
            }
            if removed_here > 0 {
                directory.sync(NameKind::File)?;
            }
            removed += removed_here;
        }
        Ok(removed)
    }

    /// Expires everything whose retention has run out.
    ///
    /// What the wall clock alone says is old is let go of only while the host can prove its clock
    /// ([`SessionRetention::clock_is_proven`]): unfinished uploads, unsubmitted attachments,
    /// snapshots and the de-duplication records that outlived their retention. A submitted
    /// attachment follows its session, which the clock does not decide, and the cleanup and
    /// recovery steps decide nothing by time, so those run either way.
    ///
    /// Every transition is conditional on the state the row is still in, because the candidates
    /// were listed before the lock each transition takes: a finish, a cancellation or a submission
    /// can land in between, and a sweep that overwrote one of those would expire an attachment its
    /// session had just taken responsibility for.
    ///
    /// The sweep decides on one view. It lists the published attachments first and then asks the
    /// host's retention about exactly the sessions the submitted ones name, so the host's answer
    /// is taken after the attachments were read and every session they name was already known to
    /// it. A submitted attachment whose session was not part of that question, because it was
    /// submitted after the attachments were listed, is not judged by the answer and waits for the
    /// next sweep.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the journal cannot be read or written, and
    /// whatever the retention returns when it cannot answer, before anything is expired.
    pub fn sweep(&self, retention: &dyn SessionRetention) -> Result<Sweep> {
        // What is due by the service's own reading says only whether a part has anything to ask the
        // host about. A part lets go of something only after the host has said it can prove its
        // clock, and counts from the earlier of the reading it asked about and one taken after the
        // answer: a clock corrected, or established again, while the host was deciding can only
        // lower the cutoff, so a reading from before the correction never reaches a record stamped
        // after it. A reading is what the host proves, and every delete a part makes is a function
        // of one, so a distrust that comes after the answer does not make that part's deletes wrong.
        let due_at = || self.clock.now_ms();
        let proven_reading = || {
            let asked = self.clock.now_ms();
            retention
                .clock_is_proven(asked)
                .then(|| TimestampMs::new(asked.get().min(self.clock.now_ms().get())))
        };
        let payloads = self.payloads.lock().map_err(|_| poisoned())?;
        let mut sweep = Sweep::default();
        let published = self.locked()?.uploads_in(&[UploadState::Published])?;
        let unseen = self.locked()?.unseen_prompt_sessions()?;
        let mut asked: BTreeSet<SessionId> = published
            .iter()
            .filter(|row| row.submitted_at_ms.is_some())
            .filter_map(|row| row.session_id)
            .collect();
        // An attachment that a session whose prompts the host does not see names is that session's
        // to keep, whether or not a prompt this host knows of has submitted it to another session
        // since: the host asks about those sessions too.
        if !unseen.is_empty() {
            let store = self.locked()?;
            for row in &published {
                asked.extend(store.sessions_shielding(row.transfer_id, &unseen)?);
            }
        }
        let retained = retention.retained(&asked)?;
        let mut unfinished = self
            .locked()?
            .uploads_in(&[UploadState::Receiving, UploadState::Publishing])?;
        let due = due_at();
        unfinished.retain(|candidate| candidate.expires_at_ms.get() <= due.get());
        let now = if unfinished.is_empty() {
            None
        } else {
            proven_reading()
        };
        for candidate in unfinished {
            let Some(now) = now else { break };
            let mut store = self.locked()?;
            let Some(row) = store.upload(candidate.transfer_id)? else {
                continue;
            };
            if row.expires_at_ms.get() > now.get() {
                continue;
            }
            // The permitted state is checked rather than taken on trust from the re-read, so a
            // row a cancellation moved in between is left alone instead of expired twice.
            if !matches!(row.state, UploadState::Receiving | UploadState::Publishing) {
                continue;
            }
            let moved = store.close_upload_from(
                row.transfer_id,
                row.state,
                UploadState::Expired,
                Some("this upload was unfinished for longer than its expiry"),
                now,
            )?;
            drop(store);
            if moved {
                let _ = self.discard_payloads(&row);
                sweep.expired_uploads += 1;
            }
        }
        // The host is asked before any row is locked, and only when an attachment's own deadline
        // is due by the service's reading: a submitted attachment follows its session instead.
        let due = due_at();
        let deadline_due = published.iter().any(|row| {
            matches!(
                (row.submitted_at_ms, row.session_id),
                (Some(_), None) | (None, _)
            ) && row.expires_at_ms.get() <= due.get()
        });
        let counted = if deadline_due { proven_reading() } else { None };
        let stamped = counted.unwrap_or_else(due_at);
        for candidate in published {
            let mut store = self.locked()?;
            let Some(row) = store.upload(candidate.transfer_id)? else {
                continue;
            };
            if row.state != UploadState::Published {
                continue;
            }
            // Two retentions, and which one applies is which of them the attachment is under.
            // A submitted attachment follows its session, whatever its own unused-attachment
            // deadline says; an unsubmitted one follows that deadline. A session whose prompts the
            // host does not see that names the attachment, by a relation read here, only ever adds
            // a reason to keep it: it goes when none of those sessions is retained as well.
            let shielding = if unseen.is_empty() {
                BTreeSet::new()
            } else {
                store.sessions_shielding(row.transfer_id, &unseen)?
            };
            // Judged by the answer only when the question named the sessions: one named after the
            // question was asked is for a session the answer cannot speak for, and is left for the
            // next sweep.
            if !shielding.is_subset(&asked) {
                continue;
            }
            let expired = match (row.submitted_at_ms, row.session_id) {
                (Some(_), Some(session_id)) if !asked.contains(&session_id) => continue,
                (Some(_), Some(session_id)) => !retained.contains(&session_id),
                (Some(_), None) | (None, _) => {
                    counted.is_some_and(|now| row.expires_at_ms.get() <= now.get())
                }
            } && shielding
                .iter()
                .all(|session_id| !retained.contains(session_id));
            if !expired {
                continue;
            }
            let moved = store.close_upload_from(
                row.transfer_id,
                UploadState::Published,
                UploadState::Expired,
                Some("this attachment's retention has ended"),
                stamped,
            )?;
            if !moved {
                continue;
            }
            store.revoke_grants_for(row.transfer_id)?;
            drop(store);
            let _ = self.discard_payloads(&row);
            sweep.expired_attachments += 1;
        }
        // Open rows only. A reserving row belongs to a call that is still staging: closing it
        // would release a reservation whose file is about to exist, and nothing would be charged
        // for those bytes. An abandoned reservation is resolved at the next start, by recovery,
        // where nothing is in flight.
        //
        // A snapshot of an offered file is not this sweep's: its life is on two clocks, and the pass
        // that the host runs each minute ([`TransferService::release_ended_offer_snapshots`])
        // releases it, with a close that a chunk's renewal can win.
        let mut snapshots = self.locked()?.snapshots_in(SnapshotState::Open)?;
        let due = due_at();
        snapshots.retain(|candidate| {
            candidate.offer.is_none() && candidate.expires_at_ms.get() <= due.get()
        });
        let now = if snapshots.is_empty() {
            None
        } else {
            proven_reading()
        };
        for candidate in snapshots {
            let Some(now) = now else { break };
            let Some(row) = self.locked()?.snapshot(candidate.transfer_id)? else {
                continue;
            };
            if !row.state.holds_bytes() || row.expires_at_ms.get() > now.get() {
                continue;
            }
            // The payload lock is already held here, so the release must not take it again.
            self.release_snapshot_held(
                &row,
                SnapshotState::Expired,
                Some("this snapshot outlived its expiry"),
                now,
            )?;
            sweep.expired_snapshots += 1;
        }
        // The same cleanup retry recovery runs. A removal that failed once should not wait for
        // the next start.
        let (removed, unremovable) = self.retry_cleanup()?;
        sweep.removed_payloads = removed;
        sweep.unremovable_payloads = unremovable;
        // A cleanup that succeeded here may be what a claim was waiting for.
        sweep.resolved_claims = self.resolve_claims()?;
        // A record is forgotten only once the retention section 9 gives has run out on a clock the
        // host can prove: one that cannot be shown to have outlived it stays, because forgetting
        // it lets the same action identifier be performed as a new action.
        let horizon_at = |reading: TimestampMs| {
            TimestampMs::new(
                reading
                    .get()
                    .saturating_sub(kr_protocol::limits::DEDUPLICATION_RETENTION.get()),
            )
        };
        if self.locked()?.has_actions_before(horizon_at(due_at()))? {
            let asked = self.clock.now_ms();
            if retention.clock_is_proven(asked) {
                #[cfg(feature = "testing")]
                if let Some(hook) = self
                    .race_hooks
                    .after_the_clock_answer
                    .read()
                    .expect("not poisoned")
                    .clone()
                {
                    (hook.0)(self);
                }
                // This one forgets by a predicate over every record, new ones included, so the
                // second reading is taken under the journal's guard and the guard is held to the
                // delete: a record stamped after a correction cannot be inserted between the two,
                // and the cutoff is never later than the clock stands once the journal is held.
                // The host was asked before the guard, never under it.
                let store = self.locked()?;
                let reading = TimestampMs::new(asked.get().min(self.clock.now_ms().get()));
                sweep.forgotten_actions = store.forget_actions_before(horizon_at(reading))?;
            }
        }
        drop(payloads);
        Ok(sweep)
    }

    /// Returns a retained mutation outcome for an exact repeat of one action.
    ///
    /// A repeat with the same identifier and a different payload is a reused identifier, which is
    /// refused rather than answered with the first result.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::IdConflict`] when the same identifier carried a different payload,
    /// or [`TransferError::StoreUnavailable`] when the read fails.
    pub fn retained_action(
        &self,
        actor: &ActorId,
        action_id: Uuid,
        method: &str,
        payload_digest: Digest256,
    ) -> Result<Option<RetainedOutcome>> {
        let Some(record) = self.locked()?.retained_action(actor, action_id)? else {
            return Ok(None);
        };
        if record.method != method || record.payload_digest != payload_digest {
            return Err(TransferError::IdConflict {
                action: action_id.to_string(),
                method: record.method,
            });
        }
        Ok(match (record.result, record.error_code) {
            (Some(result), _) => Some(RetainedOutcome::Ok(result)),
            (None, Some(code)) => {
                let failure = kr_protocol::error::KeptFailure::read(&code, |_| {
                    record.error_detail.unwrap_or_default()
                });
                Some(RetainedOutcome::Error {
                    code: failure.code,
                    detail: failure.detail,
                })
            }
            // Claimed and not settled. This is *not* an answer: the request goes through to the
            // service, which finishes the effect its claim started and records what it produced.
            // Answering `OUTCOME_UNKNOWN` here would leave a caller with no way to learn the
            // outcome of an action this host can still complete.
            (None, None) => None,
        })
    }

    /// Returns whether this exact action has claimed an effect that has no recorded answer yet.
    ///
    /// A publication and a cancellation are each two commits, and the claim is recorded with the
    /// first. An exact repeat of an action in that state is not a first admission: it carries out
    /// what the claim began, which needs no new deadline, and the service finishes it from the
    /// transfer's own state.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::IdConflict`] when the same identifier carried a different payload,
    /// or [`TransferError::StoreUnavailable`] when the read fails.
    pub fn claim_is_open(
        &self,
        actor: &ActorId,
        action_id: Uuid,
        method: &str,
        payload_digest: Digest256,
    ) -> Result<bool> {
        let Some(record) = self.locked()?.retained_action(actor, action_id)? else {
            return Ok(false);
        };
        if record.method != method || record.payload_digest != payload_digest {
            return Err(TransferError::IdConflict {
                action: action_id.to_string(),
                method: record.method,
            });
        }
        Ok(record.result.is_none() && record.error_code.is_none())
    }

    /// Retains one mutation outcome so an exact repeat is answered rather than performed again.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the write fails.
    pub fn record_action(
        &self,
        actor: &ActorId,
        action_id: Uuid,
        method: &str,
        payload_digest: Digest256,
        outcome: &RetainedOutcome,
    ) -> Result<Option<RetainedOutcome>> {
        let record = match outcome {
            RetainedOutcome::Ok(result) => ActionRecord {
                method: method.to_owned(),
                payload_digest,
                result: Some(result.clone()),
                error_code: None,
                error_detail: None,
                recorded_at_ms: self.clock.now_ms(),
            },
            RetainedOutcome::Error { code, detail } => ActionRecord {
                method: method.to_owned(),
                payload_digest,
                result: None,
                error_code: Some(code.as_str().to_owned()),
                error_detail: Some(detail.clone()),
                recorded_at_ms: self.clock.now_ms(),
            },
        };
        if self.locked()?.record_action(actor, action_id, &record)? {
            // This outcome is the retained one, so it is the one the caller is owed.
            return Ok(None);
        }
        // Another copy of this action recorded first. Two callers of one action get one answer,
        // and it is the answer that was retained, not the one this copy happened to compute. A
        // record carrying a different payload is a reused identifier and says so.
        self.retained_action(actor, action_id, method, payload_digest)
    }

    /// Reads this action's record and says which of the three things it is.
    ///
    /// Read at every point where the answer could already exist: before the effect, and again at
    /// each place that finds the effect already done. The record can settle between two reads, so
    /// the later read is the one that decides.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::IdConflict`] when the same identifier carried a different payload,
    /// and [`TransferError::StoreUnavailable`] when the read fails.
    fn recorded<T: serde::de::DeserializeOwned + serde::Serialize>(
        &self,
        action: Option<&Action>,
    ) -> Result<Recorded<T>> {
        let store = self.locked()?;
        recorded_with(&store, action)
    }

    /// Records the result of an action that was claimed without one, and returns the answer the
    /// action stands answered with.
    ///
    /// A two-commit effect claims its action with the first commit; this is the second half. It
    /// replaces nothing: the first result recorded for an identifier is the one that stands. That is
    /// the answer every copy of the action is owed, so a call whose own completion lost, because a
    /// copy of the action or the sweep that settles open claims recorded its answer after this call
    /// computed its result, returns what was recorded and not what it computed: the two can
    /// differ, for instance in the session a draft bound the attachment to in between.
    fn complete_claim<T>(&self, action: Option<&Action>, result: T) -> Result<T>
    where
        T: serde::Serialize + serde::de::DeserializeOwned,
    {
        let Some(action) = action else {
            return Ok(result);
        };
        let encoded = kr_cbor::to_canonical_vec(&result).map_err(TransferError::store)?;
        let store = self.locked()?;
        #[cfg(feature = "testing")]
        {
            let hook = self
                .race_hooks
                .completion
                .read()
                .expect("not poisoned")
                .clone();
            if let Some(hook) = hook {
                (hook.0)(&store, action, &encoded);
            }
        }
        // The completion names the claim it completes: the identifier alone is not enough, because
        // an identifier can be claimed by a different request between reading the record and
        // writing to it. A completion that matches nothing changes nothing.
        let completed = store.complete_action(
            &action.actor_id,
            action.action_id,
            &action.method,
            action.payload_digest,
            &encoded,
        )?;
        if completed {
            return Ok(result);
        }
        // Something settled the claim first. What it recorded is the answer, and an identifier now
        // carrying a different payload is a reused identifier.
        match recorded_with(&store, Some(action))? {
            Recorded::Answered(settled) => Ok(settled),
            // No answer to give in its place: the record is gone, or still open under a claim this
            // call could not complete. The result this call computed is all there is.
            Recorded::Claimed | Recorded::Absent => Ok(result),
        }
    }

    /// Answers a publication that did not complete, recording the refusal on its own claim.
    ///
    /// A publication is claimed when its intent commits and answered when the move has landed. One
    /// that cannot be completed has an answer too, and it is this refusal. Without recording it the
    /// claim would stay open until the next recovery pass settled it, and a copy arriving in
    /// between would be refused for the terminal state this action's own publication reached.
    ///
    /// The refusal is this call's answer only while the claim is still open. Where something else
    /// settled the action first, a copy of it or a sweep that expired the transfer and resolved its
    /// claim, that is the action's answer and this caller is owed it rather than a refusal computed
    /// from a state it read afterwards. One read decides which, and nothing replaces an answer
    /// already recorded. A call that claimed nothing, which is every retried finish that found
    /// somebody else's publication, records nothing and keeps its own refusal.
    fn refuse_publication(
        &self,
        action: Option<&Action>,
        refusal: TransferError,
    ) -> Result<UploadFinishResult> {
        let Some(action) = action else {
            return Err(refusal);
        };
        let recorded = self.locked()?.fail_action(
            &action.actor_id,
            action.action_id,
            &action.method,
            action.payload_digest,
            refusal.code().as_str(),
            &refusal.to_string(),
        )?;
        if recorded {
            return Err(refusal);
        }
        match self.recorded(Some(action))? {
            Recorded::Answered(answered) => Ok(answered),
            // Nothing this refusal could fill: no record at all, or a claim that is somehow still
            // open. Either way this call's answer is the refusal it came with.
            Recorded::Claimed | Recorded::Absent => Err(refusal),
        }
    }

    /// Answers a refusal from the retained record when this action has already been performed.
    ///
    /// A precondition a request fails can be one its own first attempt created: the reservation it
    /// charged against the environment, or the revision it moved. Two concurrent copies of one
    /// action must not answer differently, so where a refusal could have that explanation the
    /// record is consulted before the refusal is returned. An identifier carrying a different
    /// payload is still a reused identifier.
    fn refuse_unless_performed<T: serde::de::DeserializeOwned + serde::Serialize>(
        &self,
        action: Option<&Action>,
        refusal: TransferError,
    ) -> Result<T> {
        if action.is_none() {
            return Err(refusal);
        }
        match self.retained_result(action) {
            Ok(result) => Ok(result),
            // A reused identifier is what it is whatever this request would have failed for.
            Err(conflict @ TransferError::IdConflict { .. }) => Err(conflict),
            // A record of an outcome that is not known, which includes one kept under a code word
            // this build does not define, is the answer this action is owed. A fresh refusal
            // would state a definite code for an action whose outcome nobody established.
            Err(
                unknown @ TransferError::Retained {
                    code: ErrorCode::OutcomeUnknown,
                    ..
                },
            ) => Err(unknown),
            Err(_) => Err(refusal),
        }
    }

    /// Returns what an action already recorded, decoded into the method's own shape: its result,
    /// or the refusal it ended in.
    ///
    /// Reached when a transaction carrying an action found it already recorded, which means
    /// another attempt at the same action committed first. That attempt's answer is the one this
    /// attempt owes its caller.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::IdConflict`] when the same identifier carried a different payload,
    /// [`TransferError::Retained`] when the action ended in a refusal, and
    /// [`TransferError::StoreUnavailable`] when the record cannot be read or holds neither.
    fn retained_result<T: serde::de::DeserializeOwned + serde::Serialize>(
        &self,
        action: Option<&Action>,
    ) -> Result<T> {
        let action = action.ok_or_else(|| {
            TransferError::store("a transaction reported an action that was not supplied")
        })?;
        let record = self
            .locked()?
            .retained_action(&action.actor_id, action.action_id)?
            .ok_or_else(|| {
                TransferError::store("the action this transaction yielded to is not recorded")
            })?;
        // The claim is by identifier alone, so the payload has to be compared here: two different
        // requests under one identifier are a reused identifier, not a retry, and the second must
        // not receive the first one's result.
        if record.method != action.method || record.payload_digest != action.payload_digest {
            return Err(TransferError::IdConflict {
                action: action.action_id.to_string(),
                method: record.method,
            });
        }
        // The failure the action ended in is its answer, under the code it was given.
        if let (None, Some(code)) = (&record.result, &record.error_code) {
            let failure = kr_protocol::error::KeptFailure::read(code, |shown| {
                record.error_detail.unwrap_or_else(|| {
                    format!("action {} was recorded as {shown}", action.action_id)
                })
            });
            return Err(TransferError::Retained {
                code: failure.code,
                detail: failure.detail,
            });
        }
        let result = record.result.ok_or_else(|| {
            TransferError::store("the action this transaction yielded to recorded no result")
        })?;
        kr_cbor::from_canonical_slice(&result, &kr_cbor::Limits::DEFAULT)
            .map_err(TransferError::store)
    }

    pub(crate) fn locked(&self) -> Result<std::sync::MutexGuard<'_, Store>> {
        self.store.lock().map_err(|_| poisoned())
    }

    pub(crate) fn check_environment(&self, environment_id: EnvironmentId) -> Result<()> {
        if environment_id == self.environment_id {
            Ok(())
        } else {
            Err(TransferError::WrongEnvironment {
                named: environment_id.to_string(),
                owned: self.environment_id.to_string(),
            })
        }
    }

    /// Refuses an upload that cannot take more bytes, expiring it first when its time is up.
    ///
    /// The expiry is a write, so it is made under the admission `action` carries, which the caller
    /// has asked already: a registration withdrawn since leaves the upload as it was.
    fn check_live(
        &self,
        store: &mut std::sync::MutexGuard<'_, Store>,
        action: Option<&Action>,
        row: &UploadRow,
        detail: &str,
    ) -> Result<()> {
        let now = self.clock.now_ms();
        if row.state.accepts_chunks() && row.expires_at_ms.get() <= now.get() {
            commit_admitted(action, || {
                store.close_upload(
                    row.transfer_id,
                    UploadState::Expired,
                    Some("this upload was unfinished for longer than its expiry"),
                    now,
                    // An expiry is the host's own decision, not the caller's action.
                    None,
                )
            })?;
            // The row is marked for cleanup and its bytes stay charged. The next recovery or sweep
            // removes the payload and releases them; this call does not, because it holds the
            // journal's lock and the removal must not happen under it.
            return Err(TransferError::WrongState {
                transfer: row.transfer_id.to_string(),
                state: UploadState::Expired.as_str(),
                detail: detail.to_owned(),
            });
        }
        if !row.state.accepts_chunks() {
            return Err(TransferError::WrongState {
                transfer: row.transfer_id.to_string(),
                state: row.state.as_str(),
                detail: detail.to_owned(),
            });
        }
        Ok(())
    }

    fn open_incomplete(&self, row: &UploadRow) -> Result<AuthorisedFile> {
        let storage = StorageName::derive(row.transfer_id, &row.original_file_name);
        let file = self
            .staging
            .incomplete()
            .open_write(&storage.incomplete()?)?;
        file.check_environment(row.environment_id)?;
        Ok(file)
    }

    pub(crate) fn open_published(&self, row: &UploadRow) -> Result<AuthorisedFile> {
        let storage = StorageName::derive(row.transfer_id, &row.original_file_name);
        let file = self
            .staging
            .complete()
            .open_read(&storage.published()?, ObjectPolicy::HostOwnedFile)?;
        file.check_environment(row.environment_id)?;
        // The object has to be the one the publication verified, not merely a file of that name.
        if let Some(identity) = row.payload_identity {
            file.check_identity(identity)?;
        }
        Ok(file)
    }

    /// Builds the narrow read grant one binding needs, without writing it.
    ///
    /// The row is committed by the transaction that writes the binding, so a grant never outlives
    /// a binding that did not happen.
    fn read_grant_for(
        &self,
        handle: &AttachmentHandle,
        insertion_method: InsertionMethod,
        now: TimestampMs,
    ) -> Result<GrantRow> {
        let storage = StorageName::derive(handle.transfer_id, &handle.original_file_name);
        let host_path = self
            .staging
            .complete()
            .host_path(&storage.published()?)
            .display()
            .to_string();
        // A staged file is outside every repository by construction, and the check says so rather
        // than assuming it.
        if crate::staging::inside_repository(std::path::Path::new(&host_path)) {
            return Err(TransferError::PermissionDenied {
                detail: "the staging area is inside a repository working tree, so no read grant \
                         over it can be issued"
                    .to_owned(),
            });
        }
        let row = GrantRow {
            grant_id: GrantId::new(kr_ipc::new_uuid()),
            environment_id: self.environment_id,
            transfer_id: handle.transfer_id,
            insertion_method,
            host_path,
            expires_at_ms: TimestampMs::new(now.get().saturating_add(READ_GRANT_LIFETIME_MS)),
            revoked: false,
        };
        Ok(row)
    }

    /// The read grant a claim issued, as the claim answers with it.
    fn read_grant_of(
        &self,
        store: &std::sync::MutexGuard<'_, Store>,
        grant_id: GrantId,
    ) -> Result<AttachmentReadGrant> {
        let row = store
            .grant(grant_id)?
            .filter(|row| !row.revoked)
            .ok_or_else(|| TransferError::PermissionDenied {
                detail: format!("read grant {grant_id} has been revoked"),
            })?;
        Ok(AttachmentReadGrant {
            grant_id: row.grant_id,
            environment_id: row.environment_id,
            transfer_id: row.transfer_id,
            insertion_method: row.insertion_method,
            host_path: row.host_path,
            expires_at_ms: row.expires_at_ms,
        })
    }

    fn handles_of(
        &self,
        store: &std::sync::MutexGuard<'_, Store>,
        bindings: &[BindingRow],
    ) -> Result<Vec<(AttachmentHandle, Option<AttachmentReadGrant>)>> {
        let mut handles = Vec::with_capacity(bindings.len());
        for binding in bindings {
            let row = store
                .upload(binding.transfer_id)?
                .ok_or_else(|| unknown(binding.transfer_id))?;
            let grant = match binding.grant_id {
                Some(grant_id) => {
                    store
                        .grant(grant_id)?
                        .filter(|grant| !grant.revoked)
                        .map(|grant| AttachmentReadGrant {
                            grant_id: grant.grant_id,
                            environment_id: grant.environment_id,
                            transfer_id: grant.transfer_id,
                            insertion_method: grant.insertion_method,
                            host_path: grant.host_path,
                            expires_at_ms: grant.expires_at_ms,
                        })
                }
                None => None,
            };
            handles.push((handle_of(&row)?, grant));
        }
        Ok(handles)
    }

    fn draft_record(&self, row: &DraftRow, bindings: &[BindingRow]) -> Result<DraftRecord> {
        self.compose_draft(row, bindings, &[])
    }

    fn compose_draft(
        &self,
        row: &DraftRow,
        bindings: &[BindingRow],
        handles: &[(AttachmentHandle, Option<AttachmentReadGrant>)],
    ) -> Result<DraftRecord> {
        let mut attachments = Vec::with_capacity(bindings.len());
        for (binding, (handle, grant)) in bindings.iter().zip(handles.iter()) {
            attachments.push(DraftAttachment {
                handle: handle.clone(),
                insertion_method: binding.insertion_method,
                state: binding.state,
                upstream_evidence: Nullable(binding.upstream_evidence.clone()),
                failure_detail: Nullable(binding.failure_detail.clone()),
                read_grant: Nullable(grant.clone()),
                external_destination: Nullable(binding.external_destination.clone()),
            });
        }
        Ok(DraftRecord {
            draft_id: row.draft_id,
            environment_id: row.environment_id,
            revision: row.revision,
            device_id: Nullable(row.device_id),
            session_id: Nullable(row.session_id),
            application_instance_id: Nullable(row.application_instance_id),
            state: row.state,
            text: row.text.clone(),
            attachments,
            created_at_ms: row.created_at_ms,
            updated_at_ms: row.updated_at_ms,
        })
    }
}

pub(crate) fn poisoned() -> TransferError {
    TransferError::store("the transfer journal's lock was left poisoned by an earlier failure")
}

pub(crate) fn unknown(transfer_id: TransferId) -> TransferError {
    TransferError::UnknownTransfer {
        transfer: transfer_id.to_string(),
    }
}

/// Returns one upload, for the principal that began it.
///
/// A transfer another principal owns is refused exactly as one that does not exist is, so a caller
/// cannot learn from the refusal whether an identifier it guessed names anything.
pub(crate) fn upload_of(
    store: &Store,
    transfer_id: TransferId,
    actor: &ActorId,
) -> Result<UploadRow> {
    match store.upload(transfer_id)? {
        Some(row) if &row.actor_id == actor => Ok(row),
        _ => Err(unknown(transfer_id)),
    }
}

/// Returns one draft, for the principal that owns it. Refused the same way as above.
fn draft_of(store: &Store, draft_id: DraftId, actor: &ActorId) -> Result<DraftRow> {
    match store.draft(draft_id)? {
        Some(row) if &row.actor_id == actor => Ok(row),
        _ => Err(TransferError::UnknownDraft {
            draft: draft_id.to_string(),
        }),
    }
}

/// Refuses a finish whose declaration is not the one the reservation was made for.
fn check_declaration(row: &UploadRow, params: &UploadFinishParams) -> Result<()> {
    if params.declared_byte_len.get() != row.declared_byte_len
        || params.declared_digest != row.declared_digest
    {
        return Err(TransferError::source_changed(
            "this upload was reserved for a different size or digest; a changed source needs a \
             new upload identifier",
        ));
    }
    Ok(())
}

/// The refusal a caller is owed when the publication it asked for did not and will not happen.
///
/// An invalidated publication is an integrity refusal carrying the reason the row recorded: the
/// bytes were not the bytes that were verified, or they were gone, and either way the identifier is
/// spent. Every caller is told that, and so is every copy of the action, because the refusal is
/// recorded on the claim as it happens.
///
/// Any other ended state is that state, named as it stands rather than explained: a cancellation
/// closed this transfer, an expiry ran out its time either before it published or after its
/// retention, and neither of those is an integrity failure. An upload that ran out of time did not
/// fail a digest, and answering as though it had would spend the wrong code on it and disagree with
/// the refusal the expiry itself gives.
fn publication_refusal(row: &UploadRow) -> TransferError {
    if row.state == UploadState::Invalidated {
        return TransferError::integrity(
            row.invalid_reason
                .clone()
                .unwrap_or_else(|| "this upload ended without being published".to_owned()),
        );
    }
    TransferError::WrongState {
        transfer: row.transfer_id.to_string(),
        state: row.state.as_str(),
        detail: "this upload has ended, so it cannot be finished".to_owned(),
    }
}

/// Builds the opaque handle of a published upload.
fn handle_of(row: &UploadRow) -> Result<AttachmentHandle> {
    let preview = match &row.preview {
        Some(bytes) => {
            let preview: AttachmentPreview =
                kr_cbor::from_canonical_slice(bytes, &kr_cbor::Limits::DEFAULT)
                    .map_err(|error| TransferError::store(error.to_string()))?;
            Nullable::some(preview)
        }
        None => Nullable::null(),
    };
    Ok(AttachmentHandle {
        environment_id: row.environment_id,
        transfer_id: row.transfer_id,
        session_id: Nullable(row.session_id),
        byte_len: U64::new(row.declared_byte_len),
        content_digest: row.content_digest.unwrap_or(row.declared_digest),
        declared_media_type: row.declared_media_type.clone(),
        original_file_name: row.original_file_name.clone(),
        // Whether this is presented as a model image is whether its bytes decoded, and nothing
        // else. A declared media type is a claim; unsupported media transfers as a file.
        presented_as_image: preview.is_present(),
        preview,
        published_at_ms: row.published_at_ms.unwrap_or(row.created_at_ms),
        expires_at_ms: row.expires_at_ms,
        submitted: row.submitted_at_ms.is_some(),
    })
}

fn check_media_type(media_type: &str) -> Result<()> {
    if media_type.is_empty() || media_type.len() > MAX_MEDIA_TYPE_LEN {
        return Err(TransferError::malformed(format!(
            "a declared media type is between one and {MAX_MEDIA_TYPE_LEN} bytes"
        )));
    }
    if media_type
        .bytes()
        .any(|byte| byte.is_ascii_control() || !byte.is_ascii())
    {
        return Err(TransferError::malformed(
            "a declared media type is printable ASCII",
        ));
    }
    if !media_type.contains('/') {
        return Err(TransferError::malformed(
            "a declared media type names a type and a subtype",
        ));
    }
    Ok(())
}

fn check_original_name(name: &str) -> Result<()> {
    if name.len() > MAX_ORIGINAL_FILE_NAME_LEN {
        return Err(TransferError::malformed(format!(
            "an original filename is at most {MAX_ORIGINAL_FILE_NAME_LEN} bytes"
        )));
    }
    // The name is metadata and never a path, so separators are not refused; a control byte is,
    // because it would corrupt whatever is asked to display it.
    if name.bytes().any(|byte| byte == 0) || name.chars().any(char::is_control) {
        return Err(TransferError::malformed(
            "an original filename carries no control characters",
        ));
    }
    Ok(())
}

/// The owner of an offer: the actor it is made for and the action it is made under.
fn owner_of(actor: &ActorId, action: ActionId) -> String {
    format!("{actor}/{action}")
}

/// The attempt a claim or a report names, as a binding's order.
fn attempt_of(attempt: U64) -> Result<i64> {
    i64::try_from(attempt.get()).map_err(|_| TransferError::invalid("an attempt is a small number"))
}

/// Cuts `text` at a character boundary to at most `max` bytes.
fn cut_to(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_owned();
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}

/// Refuses a draft the worker asking is not the worker of.
///
/// A draft of another session is as unknown as one that is not the actor's. One that targets no
/// session is not served by a worker, and says so. A worker that offers an attachment
/// ([`Sent::Never`]) is refused a draft a prompt has already sent; one that serves the prompt that
/// sent the draft ([`Sent::ToTheSession`]) is refused one that no prompt has sent to its session.
fn check_targets(store: &Store, row: &DraftRow, session_id: SessionId, sent: Sent) -> Result<()> {
    match row.session_id {
        Some(target) if target == session_id => {}
        Some(_) => {
            return Err(TransferError::UnknownDraft {
                draft: row.draft_id.to_string(),
            });
        }
        None => {
            return Err(TransferError::DraftConflict {
                detail: "this draft targets no session, so no worker offers anything from it"
                    .to_owned(),
            });
        }
    }
    let sent_to = store.draft_sent_to(row.draft_id)?;
    match sent {
        Sent::Never if sent_to.is_some() => Err(TransferError::DraftConflict {
            detail: "this draft was sent to its session by a prompt".to_owned(),
        }),
        Sent::ToTheSession if sent_to != Some(session_id) => Err(TransferError::DraftConflict {
            detail: "this draft has not been sent to this session by a prompt".to_owned(),
        }),
        Sent::Never | Sent::ToTheSession => Ok(()),
    }
}

/// What a worker expects of a draft's prompt when it asks about the draft.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Sent {
    /// None has sent it: the worker is offering an attachment to its agent.
    Never,
    /// A prompt has sent it to the worker's session: the worker serves that prompt.
    ToTheSession,
}

/// What became of a file offered to a page of the session image list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Placed {
    /// The file is on the page.
    Kept,
    /// The file does not fit a page of its own and is never listed: a preview is held to a size
    /// far below the budget, so no file of this host is one.
    TooLarge,
    /// The page is full: it ends before the file.
    PageFull,
}

/// What the canonical encoding of a page takes besides its images and its cursor: the map of its
/// two members and their keys, `next` and `images`.
const PAGE_FRAME_LEN: u64 = 1 + (1 + 4) + (1 + 6);

/// What a page that ends the list carries as its cursor: a canonical null.
const NULL_LEN: u64 = 1;

/// How many bytes the head of a canonical array of `count` items takes: the count itself below 24,
/// then one, two, four or eight bytes of it.
const fn array_head_len(count: u64) -> u64 {
    match count {
        0..24 => 1,
        24..256 => 2,
        256..65_536 => 3,
        65_536..=0xFFFF_FFFF => 5,
        _ => 9,
    }
}

/// The length of the canonical encoding of a page of `count` images that take `images_len` bytes
/// together and end with a cursor of `next_len` bytes ([`NULL_LEN`] for none).
fn page_len(count: u64, images_len: u64, next_len: u64) -> u64 {
    PAGE_FRAME_LEN + array_head_len(count) + images_len + next_len
}

/// The length of the canonical encoding of `value`, counted without writing the bytes.
fn encoded_len_of<T: serde::Serialize>(value: &T) -> Result<u64> {
    let canonical = kr_cbor::to_canonical_value(value).map_err(TransferError::store)?;
    Ok(kr_cbor::encoded_len(&canonical) as u64)
}

/// The page of the session image list being filled, with the length that its images' canonical
/// encodings add up to, so that a file is encoded once and the page never again.
#[derive(Clone, Default)]
struct Page {
    images: Vec<SessionImage>,
    images_len: u64,
}

/// Puts `image` at the end of `page` when the page then fits `size_budget` bytes in its whole
/// canonical encoding. `more` is whether a listed file follows `image`: the page is measured with
/// the cursor that names `image` when one does, and with no cursor when `image` ends the list.
///
/// The measure is the page's exact length, kept as a running sum: the images' lengths added up,
/// the head of the array they stand in, and the cursor. The page is not encoded for any of it.
fn place(page: &mut Page, image: SessionImage, more: bool, size_budget: u64) -> Result<Placed> {
    let image_len = encoded_len_of(&image)?;
    let next_len = if more {
        encoded_len_of(&cursor_of(&image))?
    } else {
        NULL_LEN
    };
    let count = page.images.len() as u64 + 1;
    let images_len = page.images_len + image_len;
    if page_len(count, images_len, next_len) > size_budget {
        return Ok(if page.images.is_empty() {
            Placed::TooLarge
        } else {
            Placed::PageFull
        });
    }
    page.images.push(image);
    page.images_len = images_len;
    Ok(Placed::Kept)
}

/// The position of `image` in the session image list: where the page after it begins.
fn cursor_of(image: &SessionImage) -> SessionImagesCursor {
    SessionImagesCursor {
        sent_at_ms: image.sent_at_ms,
        transfer_id: image.handle.transfer_id,
    }
}

/// What a draft holds, as a worker is told it.
fn facts_of(
    row: &DraftRow,
    bindings: &[BindingRow],
    handles: &[(AttachmentHandle, Option<AttachmentReadGrant>)],
) -> DraftFacts {
    DraftFacts {
        draft_id: row.draft_id,
        revision: row.revision,
        state: row.state,
        session_id: Nullable(row.session_id),
        application_instance_id: Nullable(row.application_instance_id),
        bindings: bindings
            .iter()
            .zip(handles)
            .map(|(binding, (handle, _))| BindingFacts {
                transfer_id: binding.transfer_id,
                attempt: U64::new(u64::try_from(binding.ordinal).unwrap_or(0)),
                insertion_method: binding.insertion_method,
                state: binding.state,
                media_type: handle.declared_media_type.clone(),
                byte_len: handle.byte_len,
                content_digest: handle.content_digest,
                external_destination: Nullable(binding.external_destination.clone()),
            })
            .collect(),
    }
}

/// Makes `draft` the longest it can become before the next reply that carries it.
///
/// An attachment being offered will be reported, and the report adds text to the draft; a draft
/// that ends with its session takes the longest state word. The reply is measured at that length,
/// so a claim never leaves a report that cannot be recorded, and a draft that can be read can still
/// be read when its session closes.
fn worst_case(draft: &mut DraftRecord) {
    draft.state = DraftState::Conflicted;
    draft.revision = DraftRevision::new(1 << 40);
    for attachment in &mut draft.attachments {
        if attachment.state == InsertionState::Inserting {
            attachment.state = InsertionState::AcceptedByAgent;
            attachment.upstream_evidence = Nullable::some("x".repeat(MAX_INSERTION_REPORT_BYTES));
        }
    }
}

/// Refuses a draft whose reply, at its longest ([`worst_case`]), would not travel in a frame.
fn check_room(draft: &DraftRecord, what: &str) -> Result<u64> {
    let mut worst = draft.clone();
    worst_case(&mut worst);
    check_result_size(&worst, what)
}

/// Refuses a result too large to travel in the frame that carries it.
///
/// Every mutation that returns a draft can grow the reply: one more attachment, one more preview,
/// a longer text. A reply the host cannot send would leave the caller with a committed effect and
/// no receipt, so the encoded size is checked before the commit and the refusal changes nothing.
fn check_result_size<T: serde::Serialize>(result: &T, what: &str) -> Result<u64> {
    let encoded = kr_cbor::to_canonical_vec(result).map_err(TransferError::store)?;
    let len = encoded.len() as u64;
    if len > kr_protocol::transfer::MAX_TRANSFER_RESULT_BYTES {
        return Err(TransferError::QuotaExceeded {
            detail: format!(
                "{what} encodes to {len} bytes and a reply carries at most {}; remove an \
                 attachment or shorten the text",
                kr_protocol::transfer::MAX_TRANSFER_RESULT_BYTES
            ),
        });
    }
    Ok(len)
}

/// Refuses a handle the declared contribution does not admit.
fn check_contribution(
    contribution: &kr_protocol::transfer::AttachmentContribution,
    handle: &AttachmentHandle,
) -> Result<()> {
    if contribution.max_count.get() == 0 {
        return Err(TransferError::invalid(
            "this operation declares that it accepts no attachments",
        ));
    }
    if handle.byte_len.get() > contribution.max_byte_len.get() {
        return Err(TransferError::invalid(format!(
            "this operation accepts {} bytes and the attachment is {}",
            contribution.max_byte_len.get(),
            handle.byte_len.get()
        )));
    }
    let declared = handle.declared_media_type.to_ascii_lowercase();
    let accepted = contribution
        .accepted_media_types
        .iter()
        .any(|media_type| media_type.to_ascii_lowercase() == declared);
    if !accepted {
        return Err(TransferError::invalid(format!(
            "this operation accepts {} and the attachment declares {}",
            contribution.accepted_media_types.join(", "),
            handle.declared_media_type
        )));
    }
    // A declared destination is a disclosure, so it has to be one a client can show: declared
    // means named, and a name is bounded like every other string that reaches a person.
    if let Some(destination) = &contribution.external_destination.0 {
        if destination.trim().is_empty() {
            return Err(TransferError::invalid(
                "this operation declares an external destination without naming it",
            ));
        }
        if destination.chars().count() > kr_protocol::transfer::MAX_EXTERNAL_DESTINATION_LEN {
            return Err(TransferError::invalid(format!(
                "an external destination is at most {} characters",
                kr_protocol::transfer::MAX_EXTERNAL_DESTINATION_LEN
            )));
        }
    }
    // An image is only offered as one when the bytes decoded as one. A contribution that claims a
    // model media capability for something that did not decode would present a file as an image.
    if contribution.model_media_capability
        && declared.starts_with("image/")
        && !handle.presented_as_image
    {
        return Err(TransferError::invalid(
            "these bytes did not decode as a supported image, so they transfer as a file rather \
             than as a model image",
        ));
    }
    Ok(())
}

/// Writes one chunk at its own offset and flushes it before the journal records it.
pub(crate) fn write_at(file: &mut AuthorisedFile, offset: u64, bytes: &[u8]) -> Result<()> {
    use std::io::{Seek as _, SeekFrom, Write as _};

    let handle = file.handle_mut();
    handle
        .seek(SeekFrom::Start(offset))
        .map_err(TransferError::staging)?;
    handle.write_all(bytes).map_err(TransferError::staging)?;
    handle.sync_data().map_err(TransferError::staging)?;
    Ok(())
}

/// Reads a whole file through its handle and returns its digest and length.
pub(crate) fn digest_of(file: &mut AuthorisedFile) -> Result<(Digest256, u64)> {
    use sha2::Digest as _;
    use std::io::{Read as _, Seek as _, SeekFrom};

    let handle = file.handle_mut();
    handle
        .seek(SeekFrom::Start(0))
        .map_err(TransferError::staging)?;
    let mut hasher = sha2::Sha256::new();
    let mut buffer = vec![0_u8; READ_BUFFER_LEN];
    let mut total = 0_u64;
    loop {
        let read = handle.read(&mut buffer).map_err(TransferError::staging)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        total = total.saturating_add(read as u64);
    }
    handle
        .seek(SeekFrom::Start(0))
        .map_err(TransferError::staging)?;
    Ok((Digest256::from_bytes(hasher.finalize().into()), total))
}

/// Reads exactly one chunk of a file through its handle.
pub(crate) fn read_at(file: &mut AuthorisedFile, offset: u64, len: u64) -> Result<Bytes> {
    use std::io::{Read as _, Seek as _, SeekFrom};

    let len = usize::try_from(len)
        .map_err(|_| TransferError::invalid("a chunk longer than this host can address"))?;
    let handle = file.handle_mut();
    handle
        .seek(SeekFrom::Start(offset))
        .map_err(TransferError::staging)?;
    let mut bytes = vec![0_u8; len];
    handle
        .read_exact(&mut bytes)
        .map_err(TransferError::staging)?;
    Ok(Bytes::new(bytes))
}

/// Returns a relative name for one snapshot's payload.
pub(crate) fn snapshot_name(transfer_id: TransferId, stored_name: &str) -> Result<RelativeName> {
    if stored_name.is_empty() {
        return StorageName::derive(transfer_id, "").published();
    }
    RelativeName::parse(stored_name).map_err(TransferError::from)
}

/// The expiry a new snapshot is given.
pub(crate) fn snapshot_expiry(now: TimestampMs) -> TimestampMs {
    TimestampMs::new(now.get().saturating_add(DOWNLOAD_SNAPSHOT_LIFETIME.get()))
}

#[cfg(test)]
mod session_image_pages {
    use super::*;

    /// A listed file sent at `sent_at_ms`, whose encoding is longer the longer its `padding`.
    fn an_image(number: u32, padding: usize, sent_at_ms: u64) -> SessionImage {
        let mut id = [0_u8; 16];
        id[12..].copy_from_slice(&number.to_be_bytes());
        SessionImage {
            handle: AttachmentHandle {
                environment_id: EnvironmentId::new(Uuid::from_bytes([1; 16])),
                transfer_id: TransferId::new(Uuid::from_bytes(id)),
                session_id: Nullable::null(),
                byte_len: U64::new(u64::from(number) * 1_000),
                content_digest: Digest256::from_bytes([7; 32]),
                declared_media_type: "image/png".to_owned(),
                original_file_name: "p".repeat(padding),
                preview: Nullable::null(),
                presented_as_image: true,
                published_at_ms: TimestampMs::new(sent_at_ms),
                expires_at_ms: TimestampMs::new(sent_at_ms),
                submitted: true,
            },
            sent_at_ms: TimestampMs::new(sent_at_ms),
        }
    }

    /// `count` files of many lengths, sent at a moment of today's width.
    fn files(count: u32) -> Vec<SessionImage> {
        (0..count)
            .map(|number| an_image(number, (number % 11) as usize * 5, 1_700_000_000_000))
            .collect()
    }

    /// The length of the canonical encoding of the page that holds `images` and ends with `next`,
    /// encoded whole.
    fn whole_encoding(images: &[SessionImage], next: Option<SessionImagesCursor>) -> u64 {
        kr_cbor::to_canonical_vec(&SessionImagesResult {
            images: images.to_vec(),
            next: Nullable(next),
        })
        .expect("a page encodes")
        .len() as u64
    }

    /// The running sum of a page is the length of its canonical encoding, with the cursor that
    /// ends it and with none, as the head of its array takes one byte, then two, three and five.
    #[test]
    fn the_running_sum_is_the_length_of_the_page_where_the_head_of_its_array_grows() {
        for count in [0_u32, 1, 22, 23, 24, 25, 254, 255, 256, 257, 65_535, 65_536] {
            let mut page = Page::default();
            for image in files(count) {
                let placed = place(&mut page, image, false, u64::MAX).expect("places");
                assert_eq!(placed, Placed::Kept);
            }
            assert_eq!(page.images.len() as u64, u64::from(count));
            assert_eq!(
                page_len(u64::from(count), page.images_len, NULL_LEN),
                whole_encoding(&page.images, None),
                "{count} files and no cursor"
            );
            if let Some(last) = page.images.last() {
                let cursor = cursor_of(last);
                let cursor_len = kr_cbor::to_canonical_vec(&cursor)
                    .expect("a cursor encodes")
                    .len() as u64;
                assert_eq!(
                    page_len(u64::from(count), page.images_len, cursor_len),
                    whole_encoding(&page.images, Some(cursor)),
                    "{count} files and a cursor"
                );
            }
        }
    }

    /// A file that takes the page's whole encoding to the bound is kept, and a bound one byte
    /// short refuses it: with no cursor and with a cursor of every width its moment can take, and
    /// where the head of the page's array grows with the file (the 24th and the 256th).
    #[test]
    fn a_file_that_takes_the_page_to_the_bound_is_kept_and_one_byte_less_room_refuses_it() {
        let ends = [
            (false, 1_u64),
            (true, 0),
            (true, 24),
            (true, 256),
            (true, 65_536),
            (true, u64::from(u32::MAX) + 1),
            (true, u64::MAX),
        ];
        for count in [1_u32, 2, 23, 24, 25, 255, 256, 257] {
            for (more, moment) in ends {
                let last = an_image(count, 9, moment);
                let mut before = Page::default();
                for image in files(count - 1) {
                    let placed = place(&mut before, image, true, u64::MAX).expect("places");
                    assert_eq!(placed, Placed::Kept);
                }
                let mut whole = before.images.clone();
                whole.push(last.clone());
                let next = more.then(|| cursor_of(&last));
                let exact = whole_encoding(&whole, next);

                let mut fits = before.clone();
                let placed = place(&mut fits, last.clone(), more, exact).expect("measures");
                assert_eq!(
                    placed,
                    Placed::Kept,
                    "{count} files, cursor {more} at {moment}"
                );
                assert_eq!(fits.images, whole);

                let mut over = before.clone();
                let refused = place(&mut over, last, more, exact - 1).expect("measures");
                let wanted = if count == 1 {
                    Placed::TooLarge
                } else {
                    Placed::PageFull
                };
                assert_eq!(refused, wanted, "{count} files, cursor {more} at {moment}");
                assert_eq!(over.images, before.images, "a file refused is not added");
                assert_eq!(over.images_len, before.images_len);
            }
        }
    }
}
