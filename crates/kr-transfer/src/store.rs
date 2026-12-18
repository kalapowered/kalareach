//! `transfers.sqlite`: the transfer journal.
//!
//! Write-ahead logging with full synchronisation, migrations that go forward when a journal is
//! opened and have two steps back that only a rollback takes (from the version that kept a draft's
//! binding revision in a column, and from the version before the offered files; a daemon of this
//! build moves a journal at either of them forward), and every state change committed together
//! with the outbox row that announces it. The order the rows are written in is what makes an
//! interrupted transfer resumable:
//!
//! * An **upload** row exists before a single byte is accepted, with its declared size already
//!   charged against the environment's budget.
//! * A **chunk** row is written *after* its bytes are on disk and flushed. A row with no bytes
//!   behind it would let a later verification trust a hole; bytes with no row are simply sent
//!   again, which costs a chunk and nothing else.
//! * Publication is two commits with a recoverable state between them. The row moves to
//!   `publishing` naming both the incomplete and the published name, then the file is renamed, then
//!   the row moves to `published`. A daemon that dies in the middle finds the `publishing` row and
//!   resolves it from whichever name exists, so there is never a published handle without a file or
//!   a verified file nothing can reach.
//! * A **snapshot** row records the source's identity, size and modification time as they were
//!   when the copy was taken, so a source that changed underneath it fails explicitly instead of
//!   mixing two versions.
//! * An **action** row retains the result of a completed mutation, keyed by actor and action
//!   identifier, so a lost reply is answered rather than performed twice.

use kr_protocol::ids::TransferId;
use kr_protocol::ids::{
    ActorId, AgentBindingRevision, ApplicationInstanceId, BootEpoch, DeviceId, DraftId,
    DraftRevision, EnvironmentId, GrantId, OfferId, QuestionId, SessionId,
};
use kr_protocol::offer::{OFFER_COPY_CEILING, OFFER_COPY_IDLE_LIFE};
use kr_protocol::scalars::{Digest256, TimestampMs, U64, Uuid};
use kr_protocol::transfer::{
    ChunkDescriptor, DownloadImmutability, DraftDiscardParams, DraftReadFile, DraftReadResult,
    DraftState, InsertionMethod, InsertionState, UploadState,
};
use rusqlite::{Connection, OptionalExtension as _, Transaction, params};

use crate::authority::ObjectIdentity;
use crate::clock::{Clock, Reading};
use crate::error::{Result, TransferError};
use crate::filesystem::{FilesystemId, RecordedIdentity, Settled};
use crate::prompt_markers::{MarkerRead, PromptMarkers};
use crate::revisions::{Kept, Revisions};

mod pastes;

pub use pastes::{PasteRecord, PasteRow};

/// The schema version this build reads, and the one a journal holds nothing of the sessions of
/// earlier builds at ([`Noting`]). A journal at it has the table of ended sessions, the columns
/// that say what a binding was claimed for (an offer of the attachment to an agent, or a paste of
/// its path) and the table of paste settlements. The binding revision a draft that names an
/// application was written under is not in the journal: it is kept in a store of its own
/// ([`crate::revisions`]). Its snapshots table has the columns that make a snapshot of a file that
/// is offered to a phone: the session, the offer and the question it was made for, its life on the
/// boot's own counter, its ceiling and the mark a dismissal sets.
///
/// A release that reads only up to [`BEFORE_OFFERS_VERSION`] refuses a journal at this one, and no
/// step goes back: a host that this release started cannot go back to the release before it.
pub const SCHEMA_VERSION: i64 = 8;

/// The version of a journal before the snapshots table had the columns of an offered file: the
/// one that holds the table of paste settlements. The step to [`SCHEMA_VERSION`] has nothing left
/// to add, because the columns are added to a journal of any version when it is opened, and
/// moves the version. A snapshot row of such a journal belongs to no offer: it keeps its own
/// expiry and ends by its wall time alone, as it did. A rollback brings a journal at it back to
/// [`BEFORE_PASTES_VERSION`] ([`Store::bring_back_from_the_paste_version`]).
///
/// Remove this, with the step from it, once no supported upgrade can start from a journal at this
/// version.
pub const BEFORE_OFFERS_VERSION: i64 = 7;

/// The version before the table of paste settlements, which the release before this build reads.
/// A journal at it is read as it is: the batch that opens the store makes the table, and the step
/// to [`SCHEMA_VERSION`] moves the version. A rollback brings a journal back to it
/// ([`Store::bring_back_from_the_paste_version`], [`Store::bring_back_from_the_column_version`]):
/// the release before ignores the table.
pub const BEFORE_PASTES_VERSION: i64 = 5;

/// The version a build wrote that kept a draft's binding revision in a column of the table of
/// drafts, `agent_binding_revision`, which this build neither reads nor writes. A journal at it is
/// brought to [`SCHEMA_VERSION`] when it is opened: the revisions the column holds are kept in the
/// store of binding revisions, and then the version moves. The step is the one place this build
/// reads the column. It fails closed: a revision that cannot be kept leaves the journal at this
/// version and the open fails, so the version never moves with a revision lost.
///
/// A host whose journal is at it can be updated by `kr host update`, because it is among the
/// versions the stored formats table says this release migrates from, and a rollback to a release
/// that does not read the column brings a journal at it back before the target is checked. Remove
/// this, with the step from it, once no supported upgrade can start from a journal at this
/// version.
pub const COLUMN_VERSION: i64 = 6;

/// The version before the columns that record who claimed a binding: a journal at it has the table
/// of ended sessions and holds no claim. The step to [`SCHEMA_VERSION`] adds the columns and moves
/// the version; a build that cannot read a claim then refuses the journal.
///
/// Remove this, with the step from it, once no supported upgrade can start from a journal at this
/// version.
const UNCLAIMED_VERSION: i64 = 4;

/// The version of a journal that holds nothing of the sessions of earlier builds and may have no
/// table of ended sessions: one that the build before that table made or settled. A journal that
/// this build added the table to while it was at [`UNSETTLED_VERSION`], and that a build before that
/// table then settled, has the table. The step to [`SCHEMA_VERSION`] adds the table where it is
/// missing and moves the version in one transaction.
///
/// Remove this, with the step from it, once no supported upgrade can start from a journal at this
/// version.
const SETTLED_VERSION: i64 = 3;

/// The version a journal that an earlier build wrote is at until the sessions of earlier builds in
/// it are settled ([`Store::settle_unseen_prompt_sessions`]), which moves it to [`SCHEMA_VERSION`].
///
/// A journal can stay at this version for as long as a session of an earlier build runs, so a later
/// schema step has to read it, or refuse it by name, and not carry it past settling. The step to
/// [`SCHEMA_VERSION`] reads it: it adds its table and leaves the version, so settling still moves
/// the journal. Remove this, with the noting, once no supported upgrade can start from a journal at
/// this version, and have the build that removes it refuse such a journal.
const UNSETTLED_VERSION: i64 = 2;

/// Where a journal stands with the sessions of earlier builds, whose agents may have been sent a
/// prompt that names a draft without this host being told.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Noting {
    /// Nothing is noted and nothing is owed: the journal was made by this build or a later one, or
    /// its noted sessions were settled.
    Done,
    /// An earlier build wrote the journal and its sessions have not been noted.
    Owed,
    /// The sessions are noted and held until none of them can run a worker.
    Held,
}

/// The oldest schema version this build brings forward: the first the store has had.
pub const OLDEST_SCHEMA_VERSION: i64 = 1;

/// The configurable resource limits of one environment.
///
/// Section 14 calls these configurable resource limits rather than subscription restrictions. A
/// self-hosted owner changes them; nothing in the protocol depends on the defaults.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Largest single file, in bytes.
    pub max_file_len: u64,
    /// Largest total staged bytes for this environment, uploads and snapshots together.
    pub max_staged_len: u64,
    /// Concurrent transfers one device may hold.
    pub max_concurrent_transfers: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_file_len: kr_protocol::limits::DEFAULT_MAX_UPLOAD_FILE_LEN,
            max_staged_len: kr_protocol::limits::DEFAULT_MAX_STAGED_UPLOAD_LEN,
            max_concurrent_transfers: kr_protocol::limits::DEFAULT_MAX_CONCURRENT_TRANSFERS as u64,
        }
    }
}

/// One recorded upload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UploadRow {
    /// The upload's identity, shared with the attachment it publishes.
    pub transfer_id: TransferId,
    /// The environment that owns it.
    pub environment_id: EnvironmentId,
    /// The session it is bound to, when it has one.
    pub session_id: Option<SessionId>,
    /// The device its concurrency is counted against.
    pub device_id: Option<DeviceId>,
    /// The actor that began it. Only that actor may continue it.
    pub actor_id: ActorId,
    /// The declared size.
    pub declared_byte_len: u64,
    /// The declared whole-file digest.
    pub declared_digest: Digest256,
    /// The declared media type.
    pub declared_media_type: String,
    /// The original filename, metadata only.
    pub original_file_name: String,
    /// The host-chosen storage stem and extension, as a published name.
    pub stored_name: String,
    /// Its state.
    pub state: UploadState,
    /// Why it was invalidated, when it was.
    pub invalid_reason: Option<String>,
    /// Bytes charged against the environment's budget while this upload occupies it.
    pub reserved_byte_len: u64,
    /// The verified whole-file digest, once verification has happened.
    pub content_digest: Option<Digest256>,
    /// The stable identity of the payload file the verification was made against.
    ///
    /// A rename preserves it, so the object in the completed area has to be the object that was
    /// verified. A replacement of equal length does not.
    pub payload_identity: Option<ObjectIdentity>,
    /// True while a payload this upload no longer needs is still on disk.
    ///
    /// The bytes stay charged against the environment until the file is gone, and recovery retries
    /// the removal, so a failed delete cannot leave an uncharged file nothing looks at again.
    pub cleanup_pending: bool,
    /// The encoded preview, once one has been produced.
    pub preview: Option<Vec<u8>>,
    /// Why no preview was produced, when none was.
    pub preview_unavailable: Option<String>,
    /// When it was recorded.
    pub created_at_ms: TimestampMs,
    /// When it expires.
    pub expires_at_ms: TimestampMs,
    /// When it was published.
    pub published_at_ms: Option<TimestampMs>,
    /// When a draft holding it was submitted. Retention follows the session from then on.
    pub submitted_at_ms: Option<TimestampMs>,
}

/// One recorded download snapshot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SnapshotRow {
    /// The transfer's identity, which a resume addresses.
    pub transfer_id: TransferId,
    /// The environment that owns it.
    pub environment_id: EnvironmentId,
    /// The actor that opened it. Only that actor may read it.
    pub actor_id: ActorId,
    /// The device its concurrency is counted against.
    pub device_id: Option<DeviceId>,
    /// The read scope the source came from, for a staged snapshot.
    pub scope_id: Option<GrantId>,
    /// The attachment the source was, for an immutable source.
    pub source_transfer_id: Option<TransferId>,
    /// How the bytes were made immutable.
    pub immutability: DownloadImmutability,
    /// The source, as text, for diagnostics.
    pub source_label: String,
    /// The name the snapshot is stored under, for a staged snapshot.
    pub stored_name: Option<String>,
    /// The size.
    pub byte_len: u64,
    /// The whole-file digest.
    pub content_digest: Digest256,
    /// Bytes charged against the environment's budget.
    pub reserved_byte_len: u64,
    /// Its state.
    pub state: SnapshotState,
    /// True while a payload this snapshot no longer needs is still on disk.
    pub cleanup_pending: bool,
    /// Why it failed, when it did.
    pub failure_reason: Option<String>,
    /// The source object's identity when the snapshot was taken.
    pub source_identity: Option<ObjectIdentity>,
    /// The source's modification time when the snapshot was taken, in milliseconds.
    pub source_modified_ms: Option<i64>,
    /// When it was created.
    pub created_at_ms: TimestampMs,
    /// When it expires. For a snapshot of an offered file this is the end of its idle life on the
    /// wall clock, which a begin and each served chunk move.
    pub expires_at_ms: TimestampMs,
    /// What a snapshot of an offered file records beyond any other snapshot's row.
    pub offer: Option<OfferRow>,
}

/// The facts of a snapshot of an offered file that no other snapshot has.
///
/// The row names the offer, the session and the question it was made for as they were given, and
/// never a file's name or path. Its life is kept on two clocks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OfferRow {
    /// The session the offer was made in.
    pub session_id: SessionId,
    /// The identifier of the offer.
    pub offer_id: OfferId,
    /// The question that shows the offer.
    pub question_id: QuestionId,
    /// The end of the whole life on the wall clock, two hours after the begin.
    pub ceiling_at_ms: TimestampMs,
    /// The same life on the boot's counter, where the host vouched for the boot it was made in.
    pub boot: Option<BootLife>,
    /// Set by an end from outside while the row is still reserving: the copy is to stop, and the
    /// row never becomes readable.
    pub cancelled_at_ms: Option<TimestampMs>,
}

/// A snapshot's life on the boot's counter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BootLife {
    /// The boot the life was made in.
    pub epoch: BootEpoch,
    /// The end of the idle life on the counter.
    pub expires_ms: u64,
    /// The end of the whole life on the counter.
    pub ceiling_ms: u64,
}

impl OfferRow {
    /// Makes the facts of a snapshot begun at `now`, with the end of its first idle life on the wall
    /// clock, which is the row's `expires_at_ms`.
    ///
    /// The ceiling is set here, once, on both clocks. Where `now` has no boot counter the row has no
    /// life on one, and ends by its wall time alone.
    #[must_use]
    pub fn begun(
        session_id: SessionId,
        offer_id: OfferId,
        question_id: QuestionId,
        now: &Reading,
    ) -> (Self, TimestampMs) {
        let ceiling_at_ms = now.wall.get().saturating_add(OFFER_COPY_CEILING.get());
        let expires_at_ms = now
            .wall
            .get()
            .saturating_add(OFFER_COPY_IDLE_LIFE.get())
            .min(ceiling_at_ms);
        let boot = now.boot.map(|boot| BootLife {
            epoch: boot.epoch,
            expires_ms: boot.elapsed_ms.saturating_add(OFFER_COPY_IDLE_LIFE.get()),
            ceiling_ms: boot.elapsed_ms.saturating_add(OFFER_COPY_CEILING.get()),
        });
        (
            Self {
                session_id,
                offer_id,
                question_id,
                ceiling_at_ms: TimestampMs::new(ceiling_at_ms),
                boot,
                cancelled_at_ms: None,
            },
            TimestampMs::new(expires_at_ms),
        )
    }
}

impl SnapshotRow {
    /// Whether this row's life has ended at `now`, on both clocks.
    ///
    /// A row of an offered file ends when either clock has passed its end. The counter is compared
    /// only for a row made in the boot that `now` was read in: a row of another boot, and a row
    /// read where the host cannot vouch for its boot, ends by its wall time alone. Every other row
    /// ends by its wall expiry, as it always did.
    #[must_use]
    pub fn life_ended(&self, now: &Reading) -> bool {
        if now.wall.get() >= self.expires_at_ms.get() {
            return true;
        }
        let Some(offer) = &self.offer else {
            return false;
        };
        if now.wall.get() >= offer.ceiling_at_ms.get() {
            return true;
        }
        match (&offer.boot, now.boot) {
            (Some(life), Some(boot)) if life.epoch == boot.epoch => {
                boot.elapsed_ms >= life.expires_ms || boot.elapsed_ms >= life.ceiling_ms
            }
            _ => false,
        }
    }

    /// A resumed begin or served chunk resets both idle deadlines to fifteen minutes
    /// from now, up to the original ceilings. Only offers with matching boot identifiers
    /// can renew. If either identifier is missing or they differ, the wall deadline stands.
    #[must_use]
    pub fn renewed_life(&self, now: &Reading) -> Option<RenewedLife> {
        let offer = self.offer.as_ref()?;
        let life = offer.boot.as_ref()?;
        let boot = now.boot.filter(|boot| boot.epoch == life.epoch)?;
        let wall = now
            .wall
            .get()
            .saturating_add(OFFER_COPY_IDLE_LIFE.get())
            .min(offer.ceiling_at_ms.get());
        let counter = boot
            .elapsed_ms
            .saturating_add(OFFER_COPY_IDLE_LIFE.get())
            .min(life.ceiling_ms);
        Some(RenewedLife {
            expires_at_ms: TimestampMs::new(wall),
            expires_boot_ms: counter,
        })
    }
}

/// The idle life of an offered file's snapshot after a begin or a served chunk, on both clocks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RenewedLife {
    /// The end of the idle life on the wall clock.
    pub expires_at_ms: TimestampMs,
    /// The end of the idle life on the boot's counter.
    pub expires_boot_ms: u64,
}

/// Which snapshots of offered files an end from outside reaches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OfferScope {
    /// Every device's snapshots of one offer.
    Offer(OfferId),
    /// Every snapshot made in one session.
    Session(SessionId),
    /// One snapshot, for the device that holds it.
    Transfer(TransferId),
}

/// What an end from outside did to the snapshots it reached.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cancelled {
    /// The snapshots that were open. They are closed, and their payloads are still to be removed.
    pub released: Vec<SnapshotRow>,
    /// The snapshots still reserving. Each is marked and nothing more: the task that stages it
    /// removes its own payload and gives back its own charge and place once its writer has
    /// stopped.
    pub staging: Vec<TransferId>,
}

/// What reading an offered file's snapshot at one instant found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Renewal {
    /// There is no such snapshot.
    Missing,
    /// The snapshot is not open.
    NotOpen(SnapshotRow),
    /// The snapshot is open but expired. Keep the reading for the conditional close.
    Ended(SnapshotRow, Reading),
    /// The snapshot is open and live. Its idle life is renewed where it renews when the answer is
    /// that of [`Store::renew_offer_snapshot`], and is the one it had when the answer is that of
    /// [`Store::read_offer_snapshot`].
    Live(SnapshotRow),
}

/// The work of offered files' snapshots that an end from outside leaves to others.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OfferWork {
    /// Snapshots whose task still stages them.
    pub staging: u64,
    /// Snapshots closed whose payload is still to be removed.
    pub removing: u64,
}

impl Store {
    /// Reserves a snapshot of an offered file in ONE transaction, in this order: the journal is
    /// read to stand at [`SCHEMA_VERSION`]; the device's own snapshots whose life has ended at
    /// `now` are closed and, through `remove`, their payloads removed; the device's places and the
    /// environment's bytes are counted; the row is inserted under the index that allows one live
    /// reservation or snapshot for one actor and one offer; and its bytes are charged by the row
    /// itself. Returns how many ended snapshots it released.
    ///
    /// A journal that stands at an earlier version, because the settling of the sessions of earlier
    /// builds is still owed, takes no row of an offer: a release before this one reads such a
    /// version and does not know the guards of an offer's row.
    ///
    /// A refusal after the release commits the release: nothing was inserted, and a payload that
    /// is gone is not brought back by a rollback.
    ///
    /// The caller holds the payload lock, which is taken before the journal's. `remove` runs under
    /// the journal's lock and inside the transaction, so it removes a file and nothing else: it
    /// takes no lock and opens no transaction. A removal that fails leaves the row closed with its
    /// charge, for the next pass to retry.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::QuotaExceeded`] when the file or the environment's staged bytes
    /// would pass their limits, [`TransferError::Concurrency`] when the device holds as many
    /// places as it may or this offer already has a live snapshot for it, and
    /// [`TransferError::StoreUnavailable`] when the journal does not stand at [`SCHEMA_VERSION`]
    /// yet or the write fails.
    pub fn reserve_offer_snapshot(
        &mut self,
        row: &SnapshotRow,
        now: &Reading,
        remove: &mut dyn FnMut(&SnapshotRow) -> bool,
    ) -> Result<usize> {
        let environment_id = self.environment_id;
        let transaction = self.begin()?;
        let recorded: i64 = transaction
            .query_row("SELECT version FROM schema_version", [], |found| {
                found.get(0)
            })
            .map_err(TransferError::store)?;
        if recorded != SCHEMA_VERSION {
            return Err(TransferError::StoreUnavailable {
                detail: format!(
                    "this transfer store is at schema version {recorded} until the sessions of \
                     earlier builds are settled, and keeps no offered file before it is at \
                     {SCHEMA_VERSION}"
                ),
            });
        }
        let own = snapshots_where(
            &transaction,
            "actor_id = ?1 AND state = 'open'",
            params![row.actor_id.as_str()],
        )?;
        let mut released = 0;
        for ended in own
            .into_iter()
            .filter(|candidate| candidate.life_ended(now))
        {
            let reason = Some("this snapshot outlived its expiry");
            if close_row(
                &transaction,
                ended.transfer_id,
                SnapshotState::Expired,
                reason,
                Some(now),
            )? == 0
            {
                continue;
            }
            record_event(
                &transaction,
                "download.expired",
                &ended.transfer_id.to_string(),
                now.wall,
            )?;
            if remove(&ended) {
                release_payload_row(&transaction, ended.transfer_id)?;
            }
            released += 1;
        }
        let refusal: Result<()> = (|| {
            let limits = limits_in(&transaction, environment_id)?;
            if row.byte_len > limits.max_file_len {
                return Err(TransferError::QuotaExceeded {
                    detail: format!(
                        "a snapshot is at most {} bytes in this environment, and this source is {}",
                        limits.max_file_len, row.byte_len
                    ),
                });
            }
            let staged = staged_bytes_in(&transaction)?;
            if staged.saturating_add(row.byte_len) > limits.max_staged_len {
                return Err(TransferError::QuotaExceeded {
                    detail: format!(
                        "this environment has {staged} of {} staged bytes, and a {}-byte snapshot \
                         would exceed it",
                        limits.max_staged_len, row.byte_len
                    ),
                });
            }
            let open = open_transfers_in(&transaction, &row.actor_id)?;
            if open >= limits.max_concurrent_transfers {
                return Err(TransferError::Concurrency {
                    detail: format!(
                        "this device already holds {open} of {} concurrent transfers; finish or \
                         release one first",
                        limits.max_concurrent_transfers
                    ),
                });
            }
            match write_snapshot_row(&transaction, row) {
                Ok(_) => {}
                Err(rusqlite::Error::SqliteFailure(failure, _))
                    if failure.code == rusqlite::ErrorCode::ConstraintViolation =>
                {
                    return Err(TransferError::Concurrency {
                        detail: "a snapshot of this offer is being made or stands for this device"
                            .to_owned(),
                    });
                }
                Err(error) => return Err(TransferError::store(error)),
            }
            record_event(
                &transaction,
                "download.opened",
                &row.transfer_id.to_string(),
                row.created_at_ms,
            )
        })();
        match refusal {
            Ok(()) => {
                transaction.commit().map_err(TransferError::store)?;
                Ok(released)
            }
            Err(
                refusal @ (TransferError::QuotaExceeded { .. } | TransferError::Concurrency { .. }),
            ) => {
                transaction.commit().map_err(TransferError::store)?;
                Err(refusal)
            }
            Err(error) => Err(error),
        }
    }

    /// Ends every snapshot of the offers that `scope` names from outside, in one transaction: a row
    /// still reserving gets the cancel mark and nothing more, and a row that is open is closed.
    ///
    /// The mark is what a writer's own task tests; the flip to serving is conditional on its
    /// absence, so a copy that is still being written can never become readable after an end.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the write fails.
    pub fn cancel_offer_snapshots(
        &mut self,
        scope: OfferScope,
        at_ms: TimestampMs,
    ) -> Result<Cancelled> {
        let (column, key) = match scope {
            OfferScope::Offer(offer_id) => ("offer_id", uuid_sql(offer_id.get())),
            OfferScope::Session(session_id) => ("session_id", uuid_sql(session_id.get())),
            OfferScope::Transfer(transfer_id) => ("transfer_id", uuid_sql(transfer_id.get())),
        };
        let transaction = self.begin()?;
        transaction
            .execute(
                &format!(
                    "UPDATE snapshots SET cancelled_at_ms = ?2
                     WHERE {column} = ?1 AND state = 'reserving' AND cancelled_at_ms IS NULL"
                ),
                params![key, as_i64(at_ms.get())],
            )
            .map_err(TransferError::store)?;
        let open = snapshots_where(
            &transaction,
            &format!("{column} = ?1 AND state = 'open'"),
            params![key],
        )?;
        let mut released = Vec::new();
        for row in open {
            let reason = Some("this snapshot was ended from outside");
            if close_row(
                &transaction,
                row.transfer_id,
                SnapshotState::Released,
                reason,
                None,
            )? > 0
            {
                record_event(
                    &transaction,
                    "download.released",
                    &row.transfer_id.to_string(),
                    at_ms,
                )?;
                released.push(row);
            }
        }
        let staging = snapshots_where(
            &transaction,
            &format!("{column} = ?1 AND state = 'reserving'"),
            params![key],
        )?
        .into_iter()
        .map(|row| row.transfer_id)
        .collect();
        transaction.commit().map_err(TransferError::store)?;
        Ok(Cancelled { released, staging })
    }

    /// Reads an offered file's snapshot at `now`, on both clocks, and changes nothing: the idle life
    /// is the one it had. A request that may still fail reads the row through this, and a chunk
    /// that was read renews it through [`Self::renew_offer_snapshot`].
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the read fails.
    pub fn read_offer_snapshot(&self, transfer_id: TransferId, now: &Reading) -> Result<Renewal> {
        let Some(row) = self.snapshot(transfer_id)? else {
            return Ok(Renewal::Missing);
        };
        if row.state != SnapshotState::Open {
            return Ok(Renewal::NotOpen(row));
        }
        if row.life_ended(now) {
            return Ok(Renewal::Ended(row, *now));
        }
        Ok(Renewal::Live(row))
    }

    /// Checks both clocks and renews a live offer in one transaction. A renewal moves
    /// each idle deadline up to its ceiling. A row from another boot keeps its wall deadline.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the read or the write fails.
    pub fn renew_offer_snapshot(
        &mut self,
        transfer_id: TransferId,
        clock: &dyn Clock,
    ) -> Result<Renewal> {
        let transaction = self.begin()?;
        let Some(mut row) = snapshot_in(&transaction, transfer_id)? else {
            return Ok(Renewal::Missing);
        };
        if row.state != SnapshotState::Open {
            return Ok(Renewal::NotOpen(row));
        }
        // The payload read and the wait for the write transaction both count.
        let now = clock.reading();
        if row.life_ended(&now) {
            return Ok(Renewal::Ended(row, now));
        }
        if let Some(life) = row.renewed_life(&now) {
            write_life(&transaction, transfer_id, life)?;
            transaction.commit().map_err(TransferError::store)?;
            row.expires_at_ms = life.expires_at_ms;
            if let Some(boot) = row.offer.as_mut().and_then(|offer| offer.boot.as_mut()) {
                boot.expires_ms = life.expires_boot_ms;
            }
        }
        Ok(Renewal::Live(row))
    }

    /// Closes a snapshot only if its life has ended at `now` on one of its clocks, tested inside
    /// the transaction that closes it: a chunk that moved the end first wins. Says whether it
    /// closed the row.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the write fails.
    pub fn close_snapshot_if_ended(
        &mut self,
        transfer_id: TransferId,
        state: SnapshotState,
        reason: Option<&str>,
        now: &Reading,
    ) -> Result<bool> {
        let transaction = self.begin()?;
        if close_row(&transaction, transfer_id, state, reason, Some(now))? == 0 {
            return Ok(false);
        }
        record_event(
            &transaction,
            &format!("download.{}", state.as_str()),
            &transfer_id.to_string(),
            now.wall,
        )?;
        transaction.commit().map_err(TransferError::store)?;
        Ok(true)
    }

    /// Returns every open snapshot of an offered file, oldest first.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the read fails.
    pub fn open_offer_snapshots(&self) -> Result<Vec<SnapshotRow>> {
        snapshots_where(
            &self.connection,
            "offer_id IS NOT NULL AND state = 'open' ORDER BY created_at_ms",
            [],
        )
    }

    /// Returns the snapshot that one device holds for one offer while it is reserving or open.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the read fails.
    pub fn live_offer_snapshot(
        &self,
        actor_id: &ActorId,
        offer_id: OfferId,
    ) -> Result<Option<SnapshotRow>> {
        Ok(snapshots_where(
            &self.connection,
            "actor_id = ?1 AND offer_id = ?2 AND state IN ('reserving', 'open')",
            params![actor_id.as_str(), uuid_sql(offer_id.get())],
        )?
        .into_iter()
        .next())
    }

    /// Counts the work of offered files' snapshots that an end from outside leaves to others.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the read fails.
    pub fn offer_work_outstanding(&self) -> Result<OfferWork> {
        Ok(OfferWork {
            staging: self.count(
                "SELECT COUNT(*) FROM snapshots WHERE offer_id IS NOT NULL AND state = 'reserving'",
                [],
            )?,
            removing: self.count(
                "SELECT COUNT(*) FROM snapshots WHERE offer_id IS NOT NULL AND cleanup_pending = 1",
                [],
            )?,
        })
    }
}

/// What state a download snapshot is in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SnapshotState {
    /// Its bytes are reserved and its payload is being written.
    ///
    /// The row exists before the copy starts, so the reservation is atomic against every other
    /// admission and an interrupted construction is a row recovery can find.
    Reserving,
    /// It can serve chunks.
    Open,
    /// The source changed while it was being staged, or its bytes stopped verifying.
    Failed,
    /// It outlived its expiry and its bytes are gone.
    Expired,
    /// The client finished with it and its bytes are gone.
    Released,
}

impl SnapshotState {
    /// Returns the stable stored string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Reserving => "reserving",
            Self::Open => "open",
            Self::Failed => "failed",
            Self::Expired => "expired",
            Self::Released => "released",
        }
    }

    fn parse(text: &str) -> Option<Self> {
        match text {
            "reserving" => Some(Self::Reserving),
            "open" => Some(Self::Open),
            "failed" => Some(Self::Failed),
            "expired" => Some(Self::Expired),
            "released" => Some(Self::Released),
            _ => None,
        }
    }

    /// Returns true when this state still holds a payload and a reservation.
    #[must_use]
    pub const fn holds_bytes(self) -> bool {
        matches!(self, Self::Reserving | Self::Open)
    }
}

/// One registered authorised read scope.
///
/// A scope is an opened directory handle the host holds, plus the stable identity it had when it
/// was registered. Reopening it after a restart and finding a different object refuses the scope:
/// a rename, a case alias or a linked worktree does not extend the grant to another tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScopeRow {
    /// The scope's identity.
    pub scope_id: GrantId,
    /// The environment it is valid in.
    pub environment_id: EnvironmentId,
    /// The path it was opened from, for diagnostics and for reopening.
    pub root_path: String,
    /// The identity the opened directory had when it was registered.
    pub root: RecordedIdentity,
    /// What the scope is for.
    pub purpose: String,
    /// True once the scope is revoked. A revoked scope stops further bytes at once.
    pub revoked: bool,
}

/// One durable draft.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DraftRow {
    /// The draft's identity.
    pub draft_id: DraftId,
    /// The environment that owns it.
    pub environment_id: EnvironmentId,
    /// The actor that owns it.
    pub actor_id: ActorId,
    /// The device that owns it.
    pub device_id: Option<DeviceId>,
    /// The session it targets.
    pub session_id: Option<SessionId>,
    /// The application it targets.
    pub application_instance_id: Option<ApplicationInstanceId>,
    /// The binding revision of that application the draft was written under, kept in the store of
    /// binding revisions and read from it with the draft ([`Store::draft`]). A draft that names an
    /// application is sent only under this revision. It is absent for a draft that names no
    /// application, and for one whose revision the store does not hold or cannot be read: such a
    /// draft is never sent.
    pub agent_binding_revision: Option<AgentBindingRevision>,
    /// Its revision.
    pub revision: DraftRevision,
    /// Its state.
    pub state: DraftState,
    /// Its text.
    pub text: String,
    /// When it was created.
    pub created_at_ms: TimestampMs,
    /// When it was last updated.
    pub updated_at_ms: TimestampMs,
}

/// One attachment bound to a draft.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BindingRow {
    /// The draft.
    pub draft_id: DraftId,
    /// The attachment.
    pub transfer_id: TransferId,
    /// How it was offered.
    pub insertion_method: InsertionMethod,
    /// What became of the offer.
    pub state: InsertionState,
    /// The upstream evidence, which is the only thing that makes it accepted.
    pub upstream_evidence: Option<String>,
    /// Why it failed, when it did.
    pub failure_detail: Option<String>,
    /// The read grant issued for it, when its method needed one.
    pub grant_id: Option<GrantId>,
    /// Where the operation declared the bytes leave for, when it declared one.
    pub external_destination: Option<String>,
    /// When it was bound.
    pub bound_at_ms: TimestampMs,
    /// The order it was bound in. A binding bound again is a new attempt, so this is the attempt
    /// an offer is claimed for.
    pub ordinal: i64,
    /// The revision at the last bind. A row written by an older build has no proof.
    pub binding_occurrence: Option<DraftRevision>,
    /// What claimed the binding, as its owner names it: the actor and the action that an offer of
    /// the attachment to an agent, or a paste of its path, is made for. Absent until a claim, and
    /// kept after an offer is reported, so a repeat of the report is recognised. A paste that is
    /// settled clears it or removes the binding, and the table of paste settlements recognises a
    /// repeat of that report.
    pub claimed_by: Option<String>,
    /// The read grant the claim issued for the one file. It is not the binding's `grant_id`: a
    /// draft's reply shows the latter and never the former.
    pub claim_grant: Option<GrantId>,
}

/// One narrow read grant over one attachment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GrantRow {
    /// The grant's identity.
    pub grant_id: GrantId,
    /// The environment it is valid in.
    pub environment_id: EnvironmentId,
    /// The attachment it covers.
    pub transfer_id: TransferId,
    /// The insertion method it was issued for.
    pub insertion_method: InsertionMethod,
    /// The path it names.
    pub host_path: String,
    /// When it expires.
    pub expires_at_ms: TimestampMs,
    /// True once it is revoked.
    pub revoked: bool,
}

/// One action's identity, its payload and the result it produced.
///
/// A mutation whose idempotency is the action identifier commits this row in the same transaction
/// as the state it changed. That is what makes a repeat answerable: a daemon that dies between the
/// two would otherwise leave a mutation nothing could recognise as already performed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RetainedAction {
    /// The actor that performed it.
    pub actor_id: ActorId,
    /// The action identifier.
    pub action_id: Uuid,
    /// The method.
    pub method: String,
    /// The digest of the payload it was performed with.
    pub payload_digest: Digest256,
    /// The transfer this action acts on, where it acts on one.
    ///
    /// A claim recorded without a result is resolvable only if something says which object it was
    /// for. This is that.
    pub subject: Option<TransferId>,
    /// The canonically encoded result, where the effect produces one in the same transaction.
    ///
    /// A publication is two commits, and the claim belongs to the first of them: there is no
    /// handle to record yet. Such a claim carries no result, which is what makes a repeat of it
    /// `OUTCOME_UNKNOWN` until the second commit fills it in.
    pub result: Option<Vec<u8>>,
    /// The refusal the effect ended in, where it ended in one in the same transaction.
    ///
    /// An effect that invalidates what it acts on is refused and leaves nothing to answer a repeat
    /// from but this: a repeat is owed the refusal the first copy was given, under the same code.
    pub failure: Option<ActionFailure>,
    /// When it was recorded.
    pub recorded_at_ms: TimestampMs,
}

/// The refusal an action is retained as.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActionFailure {
    /// The protocol code the refusal was given under.
    pub code: String,
    /// What it said.
    pub detail: String,
}

/// What a transaction that carried an action found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActionOutcome {
    /// The action was recorded and the state it changed was committed with it.
    Committed,
    /// This actor had already performed this action. Nothing was changed.
    AlreadyPerformed,
}

/// What a publication records before the payload file moves.
///
/// The four facts that make an interrupted publish resolvable: what the verification computed, the
/// object it computed it from, and the preview it produced or the reason it did not.
#[derive(Clone, Copy, Debug)]
pub struct Publication<'bytes> {
    /// The whole-file digest the verification computed.
    pub content_digest: Digest256,
    /// The filesystem identity of the object that was verified.
    pub payload_identity: ObjectIdentity,
    /// The encoded preview, where one was produced.
    pub preview: Option<&'bytes [u8]>,
    /// Why no preview was produced, where none was.
    pub preview_unavailable: Option<&'bytes str>,
}

/// One action claim whose outcome is not recorded yet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenClaim {
    /// The actor that claimed it.
    pub actor_id: ActorId,
    /// The action identifier.
    pub action_id: Uuid,
    /// The method it was claimed for.
    pub method: String,
    /// The digest of the payload it was claimed with.
    pub payload_digest: Digest256,
    /// The transfer it acts on, where it names one.
    pub transfer: Option<TransferId>,
}

/// A retained mutation result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActionRecord {
    /// The method that was performed.
    pub method: String,
    /// The digest of the payload it was performed with.
    pub payload_digest: Digest256,
    /// The canonically encoded result, for a mutation that succeeded.
    pub result: Option<Vec<u8>>,
    /// The error code, for one that failed.
    pub error_code: Option<String>,
    /// The error message, for one that failed.
    pub error_detail: Option<String>,
    /// When it was recorded.
    pub recorded_at_ms: TimestampMs,
}

/// One outbox row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EventRow {
    /// Its position in this store's stream.
    pub sequence: u64,
    /// What happened.
    pub kind: String,
    /// The transfer or draft it happened to.
    pub subject: String,
    /// When it happened.
    pub recorded_at_ms: TimestampMs,
}

/// The transfer journal of one environment.
#[derive(Debug)]
pub struct Store {
    connection: Connection,
    revisions: Revisions,
    prompt_markers: PromptMarkers,
    environment_id: EnvironmentId,
}

impl Store {
    /// Opens the store for an environment, creating it on first use.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the database cannot be opened or migrated.
    pub fn open(path: impl AsRef<std::path::Path>, environment_id: EnvironmentId) -> Result<Self> {
        let connection = kr_flush::release::open_connection(path.as_ref(), None)
            .map_err(|error| TransferError::store(kr_flush::release::describe(&error)))?;
        let revisions = Revisions::open(&Revisions::beside(path.as_ref()));
        let prompt_markers = PromptMarkers::open(&PromptMarkers::beside(path.as_ref()));
        Self::prepare(connection, revisions, prompt_markers, environment_id)
    }

    /// Brings the journal at `path` back from [`COLUMN_VERSION`] to [`BEFORE_PASTES_VERSION`], for
    /// a rollback to a build that does not read the column, and says whether it did. The version
    /// is read first and the journal is opened for the step only when it is exactly at
    /// [`COLUMN_VERSION`]: a journal that is not there, or is at any other version, is left as it
    /// is, whatever the version, and a journal at [`SCHEMA_VERSION`] is one that no step goes back
    /// from. The revisions the column holds are kept beside the journal before the version moves,
    /// as the step that opens the store keeps them, so it fails closed and repeats safely. It adds
    /// nothing else to the journal: the build it goes back to reads what a journal at
    /// [`BEFORE_PASTES_VERSION`] holds, and the step that opens the store adds the rest.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the version cannot be read or the step
    /// fails; the journal is then at the version it was.
    pub fn bring_back_from_the_column_version(
        path: impl AsRef<std::path::Path>,
        environment_id: EnvironmentId,
    ) -> Result<bool> {
        let path = path.as_ref();
        if version_recorded_in(path)? != Some(COLUMN_VERSION) {
            return Ok(false);
        }
        let connection = kr_flush::release::open_connection(path, None)
            .map_err(|error| TransferError::store(kr_flush::release::describe(&error)))?;
        let store = Self::held(
            connection,
            Revisions::open(&Revisions::beside(path)),
            PromptMarkers::open(&PromptMarkers::beside(path)),
            environment_id,
        )?;
        store.keep_the_revisions_the_column_holds()?;
        store
            .connection
            .execute(
                "UPDATE schema_version SET version = ?1",
                params![BEFORE_PASTES_VERSION],
            )
            .map_err(TransferError::store)?;
        Ok(true)
    }

    /// Brings the journal at `path` back from [`BEFORE_OFFERS_VERSION`] to
    /// [`BEFORE_PASTES_VERSION`], for a rollback to a build that does not read the settlements of
    /// pastes, and says whether it did. A journal that is not there, or is at any other version,
    /// is left as it is, and a journal at [`SCHEMA_VERSION`] is one that no step goes back from.
    /// Only the version moves: the table of settlements stays in the journal, the build it goes
    /// back to does not read it, and this build reads it again when it opens the journal.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the version cannot be read or written; the
    /// journal is then at the version it was.
    pub fn bring_back_from_the_paste_version(path: impl AsRef<std::path::Path>) -> Result<bool> {
        let path = path.as_ref();
        if version_recorded_in(path)? != Some(BEFORE_OFFERS_VERSION) {
            return Ok(false);
        }
        let connection = kr_flush::release::open_connection(path, None)
            .map_err(|error| TransferError::store(kr_flush::release::describe(&error)))?;
        connection
            .execute(
                "UPDATE schema_version SET version = ?1",
                params![BEFORE_PASTES_VERSION],
            )
            .map_err(TransferError::store)?;
        Ok(true)
    }

    /// Opens a store that exists only for the life of this process.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the database cannot be created.
    pub fn in_memory(environment_id: EnvironmentId) -> Result<Self> {
        Self::prepare(
            Connection::open_in_memory().map_err(TransferError::store)?,
            Revisions::in_memory(),
            PromptMarkers::in_memory(),
            environment_id,
        )
    }

    fn prepare(
        connection: Connection,
        revisions: Revisions,
        prompt_markers: PromptMarkers,
        environment_id: EnvironmentId,
    ) -> Result<Self> {
        let store = Self::held(connection, revisions, prompt_markers, environment_id)?;
        store.migrate()?;
        // Before anything writes: no create falls between the two writes it makes.
        store.revisions.sweep(&store.connection);
        Ok(store)
    }

    /// A store over `connection` as the database is, with the connection's settings made and
    /// nothing migrated. A step back to an earlier version reads the journal this way, so the step
    /// that opens the store does not carry it forward again.
    fn held(
        connection: Connection,
        revisions: Revisions,
        prompt_markers: PromptMarkers,
        environment_id: EnvironmentId,
    ) -> Result<Self> {
        connection
            .pragma_update(None, "journal_mode", "WAL")
            .map_err(TransferError::store)?;
        connection
            .pragma_update(None, "synchronous", "FULL")
            .map_err(TransferError::store)?;
        connection
            .pragma_update(None, "foreign_keys", "ON")
            .map_err(TransferError::store)?;
        Ok(Self {
            connection,
            revisions,
            prompt_markers,
            environment_id,
        })
    }

    fn migrate(&self) -> Result<()> {
        self.connection
            .execute_batch(
                "CREATE TABLE IF NOT EXISTS schema_version (version INTEGER NOT NULL);
                 CREATE TABLE IF NOT EXISTS environment (
                     environment_id  BLOB PRIMARY KEY,
                     staging_name    TEXT NOT NULL,
                     staging_device  INTEGER,
                     staging_file_id INTEGER,
                     staging_fs      BLOB,
                     max_file_len    INTEGER NOT NULL,
                     max_staged_len  INTEGER NOT NULL,
                     max_concurrent  INTEGER NOT NULL
                 );
                 CREATE TABLE IF NOT EXISTS uploads (
                     transfer_id         BLOB PRIMARY KEY,
                     environment_id      BLOB NOT NULL,
                     session_id          BLOB,
                     device_id           BLOB,
                     actor_id            TEXT NOT NULL,
                     declared_byte_len   INTEGER NOT NULL,
                     declared_digest     BLOB NOT NULL,
                     declared_media_type TEXT NOT NULL,
                     original_file_name  TEXT NOT NULL,
                     stored_name         TEXT NOT NULL,
                     state               TEXT NOT NULL,
                     invalid_reason      TEXT,
                     reserved_byte_len   INTEGER NOT NULL,
                     content_digest      BLOB,
                     payload_device      INTEGER,
                     payload_file_id     INTEGER,
                     cleanup_pending     INTEGER NOT NULL DEFAULT 0,
                     preview             BLOB,
                     preview_unavailable TEXT,
                     created_at_ms       INTEGER NOT NULL,
                     expires_at_ms       INTEGER NOT NULL,
                     published_at_ms     INTEGER,
                     submitted_at_ms     INTEGER
                 );
                 CREATE INDEX IF NOT EXISTS uploads_needing_cleanup
                     ON uploads (cleanup_pending);
                 CREATE INDEX IF NOT EXISTS uploads_by_state ON uploads (state, expires_at_ms);
                 CREATE TABLE IF NOT EXISTS chunks (
                     transfer_id BLOB NOT NULL
                         REFERENCES uploads (transfer_id) ON DELETE CASCADE,
                     idx           INTEGER NOT NULL,
                     byte_len      INTEGER NOT NULL,
                     digest        BLOB NOT NULL,
                     written_at_ms INTEGER NOT NULL,
                     PRIMARY KEY (transfer_id, idx)
                 );
                 CREATE TABLE IF NOT EXISTS snapshots (
                     transfer_id        BLOB PRIMARY KEY,
                     environment_id     BLOB NOT NULL,
                     actor_id           TEXT NOT NULL,
                     device_id          BLOB,
                     scope_id           BLOB,
                     source_transfer_id BLOB,
                     immutability       TEXT NOT NULL,
                     source_label       TEXT NOT NULL,
                     stored_name        TEXT,
                     byte_len           INTEGER NOT NULL,
                     content_digest     BLOB NOT NULL,
                     reserved_byte_len  INTEGER NOT NULL,
                     state              TEXT NOT NULL,
                     cleanup_pending    INTEGER NOT NULL DEFAULT 0,
                     failure_reason     TEXT,
                     source_device      INTEGER,
                     source_file_id     INTEGER,
                     source_modified_ms INTEGER,
                     created_at_ms      INTEGER NOT NULL,
                     expires_at_ms      INTEGER NOT NULL
                 );
                 CREATE INDEX IF NOT EXISTS snapshots_by_state
                     ON snapshots (state, expires_at_ms);
                 CREATE TABLE IF NOT EXISTS snapshot_chunks (
                     transfer_id BLOB NOT NULL
                         REFERENCES snapshots (transfer_id) ON DELETE CASCADE,
                     idx      INTEGER NOT NULL,
                     byte_len INTEGER NOT NULL,
                     digest   BLOB NOT NULL,
                     PRIMARY KEY (transfer_id, idx)
                 );
                 CREATE TABLE IF NOT EXISTS scopes (
                     scope_id       BLOB PRIMARY KEY,
                     environment_id BLOB NOT NULL,
                     root_path      TEXT NOT NULL,
                     root_device    INTEGER NOT NULL,
                     root_file_id   INTEGER NOT NULL,
                     root_fs        BLOB,
                     purpose        TEXT NOT NULL,
                     revoked        INTEGER NOT NULL DEFAULT 0
                 );
                 CREATE TABLE IF NOT EXISTS drafts (
                     draft_id                BLOB PRIMARY KEY,
                     environment_id          BLOB NOT NULL,
                     actor_id                TEXT NOT NULL,
                     device_id               BLOB,
                     session_id              BLOB,
                     application_instance_id BLOB,
                     revision                INTEGER NOT NULL,
                     state                   TEXT NOT NULL,
                     text                    TEXT NOT NULL,
                     created_at_ms           INTEGER NOT NULL,
                     updated_at_ms           INTEGER NOT NULL
                 );
                 CREATE TABLE IF NOT EXISTS draft_attachments (
                     draft_id          BLOB NOT NULL
                         REFERENCES drafts (draft_id) ON DELETE CASCADE,
                     transfer_id       BLOB NOT NULL,
                     insertion_method  TEXT NOT NULL,
                     state             TEXT NOT NULL,
                     upstream_evidence TEXT,
                     failure_detail    TEXT,
                     grant_id          BLOB,
                     external_destination TEXT,
                     bound_at_ms       INTEGER NOT NULL,
                     ordinal           INTEGER NOT NULL,
                     claimed_by        TEXT,
                     claim_grant       BLOB,
                     PRIMARY KEY (draft_id, transfer_id)
                 );
                 CREATE TABLE IF NOT EXISTS grants (
                     grant_id         BLOB PRIMARY KEY,
                     environment_id   BLOB NOT NULL,
                     transfer_id      BLOB NOT NULL,
                     insertion_method TEXT NOT NULL,
                     host_path        TEXT NOT NULL,
                     expires_at_ms    INTEGER NOT NULL,
                     revoked          INTEGER NOT NULL DEFAULT 0
                 );
                 CREATE TABLE IF NOT EXISTS actions (
                     actor_id       TEXT NOT NULL,
                     action_id      BLOB NOT NULL,
                     method         TEXT NOT NULL,
                     payload_digest BLOB NOT NULL,
                     subject        BLOB,
                     result         BLOB,
                     error_code     TEXT,
                     error_detail   TEXT,
                     recorded_at_ms INTEGER NOT NULL,
                     PRIMARY KEY (actor_id, action_id)
                 );
                 CREATE TABLE IF NOT EXISTS events (
                     sequence       INTEGER PRIMARY KEY AUTOINCREMENT,
                     kind           TEXT NOT NULL,
                     subject        TEXT NOT NULL,
                     recorded_at_ms INTEGER NOT NULL
                 );
                 CREATE TABLE IF NOT EXISTS cursors (
                     consumer TEXT PRIMARY KEY,
                     sequence INTEGER NOT NULL
                 );
                 CREATE TABLE IF NOT EXISTS draft_prompts (
                     draft_id   BLOB PRIMARY KEY
                         REFERENCES drafts (draft_id) ON DELETE CASCADE,
                     session_id BLOB NOT NULL,
                     sent_at_ms INTEGER NOT NULL
                 );
                 CREATE TABLE IF NOT EXISTS paste_settlements (
                     actor_id         TEXT NOT NULL,
                     action_id        BLOB NOT NULL,
                     session_id       BLOB NOT NULL,
                     draft_id         BLOB NOT NULL,
                     transfer_id      BLOB NOT NULL,
                     attempt          INTEGER NOT NULL,
                     payload_digest   BLOB NOT NULL,
                     product          TEXT NOT NULL,
                     foreground_group INTEGER NOT NULL,
                     outcome          TEXT NOT NULL,
                     draft_revision   INTEGER,
                     recorded_at_ms   INTEGER NOT NULL,
                     PRIMARY KEY (actor_id, action_id)
                 );",
            )
            .map_err(TransferError::store)?;
        let recorded: Option<i64> = self
            .connection
            .query_row("SELECT version FROM schema_version", [], |row| row.get(0))
            .optional()
            .map_err(TransferError::store)?;
        // Forward-only, but for the steps back from [`COLUMN_VERSION`] and
        // [`BEFORE_OFFERS_VERSION`] that a rollback makes
        // ([`Store::bring_back_from_the_column_version`],
        // [`Store::bring_back_from_the_paste_version`]), and each step leaves the journal
        // readable by the version it moves to.
        // `CREATE TABLE IF NOT EXISTS` above does nothing to a table that already exists, so a
        // column that a later version of the schema added is added here, and a table that a later
        // version added is made in one transaction with the move of the version, where the step
        // moves it.
        //
        // Version 1 is what a build before the action subject was recorded wrote. The column and
        // the version are written by two statements, not one transaction, and a start that
        // stopped between them repeats the step safely, because the column is added only when it
        // is absent. Remove this step, with `add_action_subject`, once no supported upgrade
        // starts from a version 1 store.
        let mut version = recorded;
        if version == Some(1) {
            self.add_action_subject()?;
            self.connection
                .execute(
                    "UPDATE schema_version SET version = ?1",
                    params![UNSETTLED_VERSION],
                )
                .map_err(TransferError::store)?;
            version = Some(UNSETTLED_VERSION);
        }
        // A store written before directory identities carried a filesystem has no column for it.
        // The columns are added here, empty, and each record's first successful check fills its
        // own (`Settled::Revised`): the check decides such a record as every record was decided
        // before, by its device number and inode, and records the filesystem it found. Remove this
        // step and the handling of a record without a filesystem in `filesystem::settle` once no
        // supported upgrade starts from a store written before filesystems were recorded; a record
        // that no use has settled by then is refused, and registered again.
        self.add_column_if_absent("environment", "staging_fs", "BLOB")?;
        self.add_column_if_absent("scopes", "root_fs", "BLOB")?;
        // The offer a binding was claimed for, and the read grant that claim issued. A journal at
        // any version below the current one gets them here, empty, so that a journal the
        // sessions of earlier builds keep at its version has them as well. Remove this once no
        // supported upgrade can start from a store written before a binding could be claimed.
        self.add_column_if_absent("draft_attachments", "claimed_by", "TEXT")?;
        self.add_column_if_absent("draft_attachments", "claim_grant", "BLOB")?;
        // An older writer uses INSERT OR REPLACE without these columns. Its new bindings
        // have no proof. Never infer one from their order. Keep these additions until
        // no supported journal or rollback predates the guarded claim.
        self.add_column_if_absent("draft_attachments", "binding_occurrence", "INTEGER")?;
        self.add_column_if_absent("paste_settlements", "shown_revision", "INTEGER")?;
        self.add_column_if_absent("paste_settlements", "binding_occurrence", "INTEGER")?;
        self.add_column_if_absent("paste_settlements", "open_request", "INTEGER")?;
        // The facts of a snapshot of an offered file. A snapshot row of an earlier journal gets
        // them empty, so it belongs to no offer and keeps its own expiry: it ends by its wall time
        // alone, as it did, and no step reads it again. Remove this once no supported upgrade can
        // start from a journal written before offered files.
        self.add_column_if_absent("snapshots", "session_id", "BLOB")?;
        self.add_column_if_absent("snapshots", "offer_id", "BLOB")?;
        self.add_column_if_absent("snapshots", "question_id", "BLOB")?;
        self.add_column_if_absent("snapshots", "boot_epoch", "INTEGER")?;
        self.add_column_if_absent("snapshots", "expires_boot_ms", "INTEGER")?;
        self.add_column_if_absent("snapshots", "ceiling_at_ms", "INTEGER")?;
        self.add_column_if_absent("snapshots", "ceiling_boot_ms", "INTEGER")?;
        self.add_column_if_absent("snapshots", "cancelled_at_ms", "INTEGER")?;
        // One live reservation or snapshot for one actor and one offer, which is what stops two
        // begins that both passed a lookup from both standing.
        self.connection
            .execute(
                "CREATE UNIQUE INDEX IF NOT EXISTS snapshots_one_live_for_an_offer
                     ON snapshots (actor_id, offer_id)
                     WHERE offer_id IS NOT NULL AND state IN ('reserving', 'open')",
                [],
            )
            .map_err(TransferError::store)?;
        match version {
            // A journal this build makes has no earlier build's session to note, and comes to the
            // current version with its table in one step.
            None => self.add_ended_sessions(None)?,
            // The sessions of earlier builds are still owed their settling, which alone moves the
            // version, so the table is added and the version is left.
            Some(UNSETTLED_VERSION) => self.add_ended_sessions(Some(UNSETTLED_VERSION))?,
            Some(SETTLED_VERSION) => self.add_ended_sessions(Some(SETTLED_VERSION))?,
            // The table is there and the columns have just been added: the version is all that
            // is left to move. A journal at [`BEFORE_PASTES_VERSION`] is the same: the table of
            // paste settlements is made by the batch above, and the version moves.
            Some(UNCLAIMED_VERSION | BEFORE_PASTES_VERSION) => {
                self.connection
                    .execute(
                        "UPDATE schema_version SET version = ?1",
                        params![SCHEMA_VERSION],
                    )
                    .map_err(TransferError::store)?;
            }
            // One-off: a journal that a build wrote at [`COLUMN_VERSION`]. The revisions its column
            // holds are written to the store of binding revisions, in one transaction, and then
            // the version moves, so a stop between the two repeats the step with the same rows. A
            // failure leaves the version where it was. Remove this arm with the constant.
            Some(COLUMN_VERSION) => {
                self.keep_the_revisions_the_column_holds()?;
                self.connection
                    .execute(
                        "UPDATE schema_version SET version = ?1",
                        params![SCHEMA_VERSION],
                    )
                    .map_err(TransferError::store)?;
            }
            // The columns of an offered file have just been added: the version is all that is left
            // to move. The release before reads no journal at the version this moves to, and no
            // step goes back.
            Some(BEFORE_OFFERS_VERSION) => {
                self.connection
                    .execute(
                        "UPDATE schema_version SET version = ?1",
                        params![SCHEMA_VERSION],
                    )
                    .map_err(TransferError::store)?;
            }
            Some(SCHEMA_VERSION) => {}
            Some(version) => {
                return Err(TransferError::StoreUnavailable {
                    detail: format!(
                        "this transfer store is at schema version {version}; this build reads \
                         {SCHEMA_VERSION}"
                    ),
                });
            }
        }
        Ok(())
    }

    /// Writes the binding revision of every draft that holds one in the column of a journal at
    /// [`COLUMN_VERSION`] to the store of binding revisions, bound to the draft by its identifier,
    /// the application it names and the time it was made. Nothing is changed in the journal.
    fn keep_the_revisions_the_column_holds(&self) -> Result<()> {
        let mut statement = self
            .connection
            .prepare(
                "SELECT draft_id, application_instance_id, created_at_ms, agent_binding_revision
                   FROM drafts
                  WHERE agent_binding_revision IS NOT NULL
                    AND application_instance_id IS NOT NULL",
            )
            .map_err(TransferError::store)?;
        let rows = statement
            .query_map([], |row| {
                Ok(Kept {
                    draft_id: DraftId::new(uuid_column(row, 0)?),
                    application_instance_id: ApplicationInstanceId::new(uuid_column(row, 1)?),
                    created_at_ms: timestamp(row.get(2)?),
                    agent_binding_revision: AgentBindingRevision::new(identity_from_sql(
                        row.get(3)?,
                    )),
                })
            })
            .map_err(TransferError::store)?
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(TransferError::store)?;
        self.revisions.keep(&rows).map_err(|reason| {
            TransferError::store(format!(
                "the transfers journal is at schema version {COLUMN_VERSION} and the binding \
                 revisions of its drafts could not be kept in {}: {reason}; kr host rollback \
                 goes back to the release that wrote version {COLUMN_VERSION}, which reads the \
                 journal as it is",
                crate::revisions::FILE_NAME
            ))
        })
    }

    /// Adds a column to a table that an earlier build created without it.
    fn add_column_if_absent(&self, table: &str, column: &str, kind: &str) -> Result<()> {
        let present: i64 = self
            .connection
            .query_row(
                "SELECT COUNT(*) FROM pragma_table_info(?1) WHERE name = ?2",
                params![table, column],
                |row| row.get(0),
            )
            .map_err(TransferError::store)?;
        if present == 0 {
            self.connection
                .execute(
                    &format!("ALTER TABLE {table} ADD COLUMN {column} {kind}"),
                    [],
                )
                .map_err(TransferError::store)?;
        }
        Ok(())
    }

    /// The step that adds the table that records which sessions have ended, so that a binding or a
    /// prompt for a draft of one is refused ([`Store::end_sessions`]).
    ///
    /// The table and the version are written in one transaction: a journal is never at version 3
    /// with the table half made, and never at the current version ([`SCHEMA_VERSION`]) without it.
    /// `from` is the version the journal is at, or `None` for one this build creates. A journal
    /// still at [`UNSETTLED_VERSION`] gets the table and keeps its version, because the settling of
    /// the sessions of earlier builds moves it. Once no supported upgrade starts from a journal at
    /// [`SETTLED_VERSION`] or below, the table moves into the batch above, this step goes, and the
    /// arm for a new journal writes the version row itself.
    fn add_ended_sessions(&self, from: Option<i64>) -> Result<()> {
        let transaction = self
            .connection
            .unchecked_transaction()
            .map_err(TransferError::store)?;
        transaction
            .execute_batch(
                "CREATE TABLE IF NOT EXISTS ended_sessions (
                     session_id  BLOB PRIMARY KEY,
                     ended_at_ms INTEGER NOT NULL
                 );",
            )
            .map_err(TransferError::store)?;
        match from {
            None => transaction.execute(
                "INSERT INTO schema_version (version) VALUES (?1)",
                params![SCHEMA_VERSION],
            ),
            Some(UNSETTLED_VERSION) => Ok(0),
            Some(_) => transaction.execute(
                "UPDATE schema_version SET version = ?1",
                params![SCHEMA_VERSION],
            ),
        }
        .map_err(TransferError::store)?;
        transaction.commit().map_err(TransferError::store)
    }

    /// Adds the column that says which transfer an action claim acts on.
    ///
    /// Version 1 recorded an action's result or its failure and nothing else, because a claim
    /// always carried its result. A two-commit effect claims first and records later, and a claim
    /// with no result is resolvable only from the object it was for.
    fn add_action_subject(&self) -> Result<()> {
        let present: i64 = self
            .connection
            .query_row(
                "SELECT COUNT(*) FROM pragma_table_info('actions') WHERE name = 'subject'",
                [],
                |row| row.get(0),
            )
            .map_err(TransferError::store)?;
        if present == 0 {
            self.connection
                .execute("ALTER TABLE actions ADD COLUMN subject BLOB", [])
                .map_err(TransferError::store)?;
        }
        Ok(())
    }

    /// Returns the environment this store belongs to.
    #[must_use]
    pub const fn environment_id(&self) -> EnvironmentId {
        self.environment_id
    }

    /// Returns the environment's staging-directory name, recording `proposed` on first use.
    ///
    /// The name is chosen once and kept. A second start that generated a new one would leave every
    /// published attachment in a directory nothing reaches.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the row cannot be read or written.
    pub fn staging_name(&self, proposed: &str, limits: Limits) -> Result<String> {
        self.connection
            .execute(
                "INSERT OR IGNORE INTO environment
                     (environment_id, staging_name, max_file_len, max_staged_len, max_concurrent)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    uuid_sql(self.environment_id.get()),
                    proposed,
                    as_i64(limits.max_file_len),
                    as_i64(limits.max_staged_len),
                    as_i64(limits.max_concurrent_transfers),
                ],
            )
            .map_err(TransferError::store)?;
        self.connection
            .query_row(
                "SELECT staging_name FROM environment WHERE environment_id = ?1",
                params![uuid_sql(self.environment_id.get())],
                |row| row.get(0),
            )
            .map_err(TransferError::store)
    }

    /// Returns the environment's configured limits.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the row cannot be read.
    pub fn limits(&self) -> Result<Limits> {
        limits_in(&self.connection, self.environment_id)
    }

    /// Replaces the environment's configured limits.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the row cannot be written.
    pub fn set_limits(&self, limits: Limits) -> Result<()> {
        self.connection
            .execute(
                "UPDATE environment
                 SET max_file_len = ?2, max_staged_len = ?3, max_concurrent = ?4
                 WHERE environment_id = ?1",
                params![
                    uuid_sql(self.environment_id.get()),
                    as_i64(limits.max_file_len),
                    as_i64(limits.max_staged_len),
                    as_i64(limits.max_concurrent_transfers),
                ],
            )
            .map_err(TransferError::store)?;
        Ok(())
    }

    /// Returns the identity recorded for this environment's staging directory, if one is.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the row cannot be read.
    pub fn staging_identity(&self) -> Result<Option<RecordedIdentity>> {
        self.connection
            .query_row(
                "SELECT staging_device, staging_file_id, staging_fs FROM environment
                 WHERE environment_id = ?1",
                params![uuid_sql(self.environment_id.get())],
                |row| {
                    let device: Option<i64> = row.get(0)?;
                    let file_id: Option<i64> = row.get(1)?;
                    let filesystem: Option<FilesystemId> = row.get(2)?;
                    Ok(device.zip(file_id).map(|(device, file_id)| {
                        RecordedIdentity::from_parts(
                            identity_from_sql(device),
                            identity_from_sql(file_id),
                            filesystem,
                        )
                    }))
                },
            )
            .optional()
            .map_err(TransferError::store)
            .map(Option::flatten)
    }

    /// Records the identity of this environment's staging directory.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the row cannot be written.
    pub fn set_staging_identity(&self, identity: RecordedIdentity) -> Result<()> {
        self.connection
            .execute(
                "UPDATE environment SET staging_device = ?2, staging_file_id = ?3, staging_fs = ?4
                 WHERE environment_id = ?1",
                params![
                    uuid_sql(self.environment_id.get()),
                    identity_sql(identity.object.device),
                    identity_sql(identity.object.file_id),
                    identity.filesystem,
                ],
            )
            .map_err(TransferError::store)?;
        Ok(())
    }

    /// Replaces the identity recorded for the staging directory by what the directory has now,
    /// and moves every payload recorded on the same filesystem to its new number.
    ///
    /// A device number names one mounting of a filesystem, so a filesystem mounted again can come
    /// back under another one. The objects are the same and keep their numbers within it. The
    /// directory's identity and every payload's change in one transaction, so a start never finds
    /// some under each number, and only while the directory's row still carries the whole of what
    /// it is replacing. A row another settlement already replaced by `now` is as it should be; a
    /// row that is neither is refused, and no payload moves with it.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the rows cannot be written, or when the
    /// directory's record is neither what it replaces nor what it becomes.
    pub fn settle_staging(&mut self, settled: &Settled) -> Result<()> {
        let Some((was, now)) = settled.revision() else {
            return Ok(());
        };
        let environment = uuid_sql(self.environment_id.get());
        let transaction = self.begin()?;
        let changed = transaction
            .execute(
                "UPDATE environment SET staging_device = ?3, staging_fs = ?5
                 WHERE environment_id = ?1 AND staging_device = ?2 AND staging_file_id = ?6
                   AND staging_fs IS ?4",
                params![
                    environment,
                    identity_sql(was.object.device),
                    identity_sql(now.object.device),
                    was.filesystem,
                    now.filesystem,
                    identity_sql(was.object.file_id),
                ],
            )
            .map_err(TransferError::store)?;
        if changed == 0 {
            let already: i64 = transaction
                .query_row(
                    "SELECT COUNT(*) FROM environment
                     WHERE environment_id = ?1 AND staging_device = ?2 AND staging_file_id = ?3
                       AND staging_fs IS ?4",
                    params![
                        environment,
                        identity_sql(now.object.device),
                        identity_sql(now.object.file_id),
                        now.filesystem,
                    ],
                    |row| row.get(0),
                )
                .map_err(TransferError::store)?;
            return if already == 1 {
                Ok(())
            } else {
                Err(TransferError::store(
                    "the staging directory's record changed while it was being checked",
                ))
            };
        }
        if was.object.device != now.object.device {
            transaction
                .execute(
                    "UPDATE uploads SET payload_device = ?2 WHERE payload_device = ?1",
                    params![
                        identity_sql(was.object.device),
                        identity_sql(now.object.device)
                    ],
                )
                .map_err(TransferError::store)?;
        }
        transaction.commit().map_err(TransferError::store)
    }

    /// Returns how many bytes this environment has staged.
    ///
    /// Receiving uploads, published attachments that still exist and open snapshots share one
    /// budget, which is what section 14 asks of a snapshot: it is storage this environment spent.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the sums cannot be read.
    pub fn staged_byte_len(&self) -> Result<u64> {
        staged_bytes_in(&self.connection)
    }

    /// Returns how many transfers one principal holds open.
    ///
    /// Section 14 counts the ceiling per device, and the authenticated principal is what identifies
    /// a device to this host: a paired device's actor is that device, and a local caller's actor is
    /// the operating-system user. The `device_id` a request carries is a label the host records and
    /// takes no authority from, because a caller could otherwise send a new one per request and
    /// give itself another allowance.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the counts cannot be read.
    pub fn open_transfers(&self, actor_id: &ActorId) -> Result<u64> {
        open_transfers_in(&self.connection, actor_id)
    }

    /// Returns how many drafts one principal holds open: the ones no prompt has sent to a session,
    /// whose target session has not ended and whose files the agent has not all taken, which is what
    /// [`Self::insert_draft`] counts against a bound.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the count cannot be read.
    pub fn open_drafts(&self, actor_id: &ActorId) -> Result<u64> {
        open_drafts(&self.connection, actor_id)
    }

    /// The sessions the drafts an actor holds that no prompt has sent and that are not orphaned
    /// target, which is where an open draft stops counting once the session is recorded ended. At
    /// most as many as the actor has such drafts; one whose files the agent took is among them,
    /// though it no longer counts.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the sessions cannot be read.
    pub fn open_draft_sessions(
        &self,
        actor_id: &ActorId,
    ) -> Result<std::collections::BTreeSet<SessionId>> {
        let mut statement = self
            .connection
            .prepare(
                "SELECT DISTINCT session_id FROM drafts
                  WHERE actor_id = ?1 AND state <> 'orphaned' AND session_id IS NOT NULL
                    AND NOT EXISTS (SELECT 1 FROM draft_prompts
                                     WHERE draft_prompts.draft_id = drafts.draft_id)",
            )
            .map_err(TransferError::store)?;
        let rows = statement
            .query_map(params![actor_id.as_str()], |row| uuid_column(row, 0))
            .map_err(TransferError::store)?;
        let mut sessions = std::collections::BTreeSet::new();
        for row in rows {
            sessions.insert(SessionId::new(row.map_err(TransferError::store)?));
        }
        Ok(sessions)
    }

    /// Returns how many uploads one principal keeps staged that live by this service's own
    /// clocks: the ones receiving chunks, being published or published, that no prompt has sent
    /// to a session.
    ///
    /// An upload a prompt has sent follows its session's retention, which is the archive's and can
    /// be long, so it is not counted: it stops counting when it is submitted. This is the same
    /// division the expiry sweep makes between the 24-hour and seven-day clocks and a session's
    /// retention.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the count cannot be read.
    pub fn staged_uploads(&self, actor_id: &ActorId) -> Result<u64> {
        self.count(
            "SELECT COUNT(*) FROM uploads
             WHERE state IN ('receiving', 'publishing', 'published') AND actor_id = ?1
               AND NOT (submitted_at_ms IS NOT NULL AND session_id IS NOT NULL)",
            params![actor_id.as_str()],
        )
    }

    /// Returns how many bytes one principal has staged, counted as [`Self::staged_byte_len`]
    /// counts the environment's.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the sums cannot be read.
    pub fn staged_byte_len_of(&self, actor_id: &ActorId) -> Result<u64> {
        let uploads: i64 = self
            .connection
            .query_row(
                "SELECT COALESCE(SUM(reserved_byte_len), 0) FROM uploads
                 WHERE (state IN ('receiving', 'publishing', 'published')
                        OR cleanup_pending = 1) AND actor_id = ?1",
                params![actor_id.as_str()],
                |row| row.get(0),
            )
            .map_err(TransferError::store)?;
        let snapshots: i64 = self
            .connection
            .query_row(
                "SELECT COALESCE(SUM(reserved_byte_len), 0) FROM snapshots
                 WHERE (state IN ('reserving', 'open') OR cleanup_pending = 1) AND actor_id = ?1",
                params![actor_id.as_str()],
                |row| row.get(0),
            )
            .map_err(TransferError::store)?;
        Ok(from_i64(uploads).saturating_add(from_i64(snapshots)))
    }

    fn count(&self, sql: &str, parameters: impl rusqlite::Params) -> Result<u64> {
        let count: i64 = self
            .connection
            .query_row(sql, parameters, |row| row.get(0))
            .map_err(TransferError::store)?;
        Ok(from_i64(count))
    }

    /// Records a new upload, its action and the event that announces it, in one transaction.
    ///
    /// Returns [`ActionOutcome::AlreadyPerformed`] when this actor had already performed this
    /// action, in which case nothing was written.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the write fails.
    pub fn insert_upload(
        &mut self,
        row: &UploadRow,
        action: Option<&RetainedAction>,
    ) -> Result<ActionOutcome> {
        let transaction = self.begin()?;
        if claim_action(&transaction, action)? == ActionOutcome::AlreadyPerformed {
            return Ok(ActionOutcome::AlreadyPerformed);
        }
        transaction
            .execute(
                "INSERT INTO uploads
                     (transfer_id, environment_id, session_id, device_id, actor_id,
                      declared_byte_len, declared_digest, declared_media_type, original_file_name,
                      stored_name, state, invalid_reason, reserved_byte_len, content_digest,
                      payload_device, payload_file_id, cleanup_pending, preview,
                      preview_unavailable, created_at_ms, expires_at_ms, published_at_ms,
                      submitted_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, NULL, ?12, NULL, ?13, ?14,
                         1, NULL, NULL, ?15, ?16, NULL, NULL)",
                params![
                    uuid_sql(row.transfer_id.get()),
                    uuid_sql(row.environment_id.get()),
                    row.session_id.map(|value| uuid_sql(value.get())),
                    row.device_id.map(|value| uuid_sql(value.get())),
                    row.actor_id.as_str(),
                    as_i64(row.declared_byte_len),
                    row.declared_digest.as_bytes().as_slice(),
                    row.declared_media_type,
                    row.original_file_name,
                    row.stored_name,
                    row.state.as_str(),
                    as_i64(row.reserved_byte_len),
                    row.payload_identity
                        .map(|identity| identity_sql(identity.device)),
                    row.payload_identity
                        .map(|identity| identity_sql(identity.file_id)),
                    as_i64(row.created_at_ms.get()),
                    as_i64(row.expires_at_ms.get()),
                ],
            )
            .map_err(TransferError::store)?;
        record_event(
            &transaction,
            "upload.begun",
            &row.transfer_id.to_string(),
            row.created_at_ms,
        )?;
        transaction.commit().map_err(TransferError::store)?;
        Ok(ActionOutcome::Committed)
    }

    /// Returns one upload.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the read fails.
    pub fn upload(&self, transfer_id: TransferId) -> Result<Option<UploadRow>> {
        self.connection
            .query_row(
                "SELECT transfer_id, environment_id, session_id, device_id, actor_id,
                        declared_byte_len, declared_digest, declared_media_type,
                        original_file_name, stored_name, state, invalid_reason, reserved_byte_len,
                        content_digest, payload_device, payload_file_id, cleanup_pending, preview,
                        preview_unavailable, created_at_ms, expires_at_ms, published_at_ms,
                        submitted_at_ms
                 FROM uploads WHERE transfer_id = ?1",
                params![uuid_sql(transfer_id.get())],
                read_upload,
            )
            .optional()
            .map_err(TransferError::store)?
            .transpose()
    }

    /// Records one verified chunk, after its bytes are on disk.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the write fails.
    pub fn record_chunk(
        &mut self,
        transfer_id: TransferId,
        chunk: ChunkDescriptor,
        at_ms: TimestampMs,
        action: Option<&RetainedAction>,
    ) -> Result<ActionOutcome> {
        let transaction = self.begin()?;
        if claim_action(&transaction, action)? == ActionOutcome::AlreadyPerformed {
            return Ok(ActionOutcome::AlreadyPerformed);
        }
        transaction
            .execute(
                "INSERT OR REPLACE INTO chunks (transfer_id, idx, byte_len, digest, written_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    uuid_sql(transfer_id.get()),
                    as_i64(chunk.index.get()),
                    as_i64(chunk.byte_len.get()),
                    chunk.digest.as_bytes().as_slice(),
                    as_i64(at_ms.get()),
                ],
            )
            .map_err(TransferError::store)?;
        transaction.commit().map_err(TransferError::store)?;
        Ok(ActionOutcome::Committed)
    }

    /// Returns one recorded chunk.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the read fails.
    pub fn chunk(&self, transfer_id: TransferId, index: u64) -> Result<Option<ChunkDescriptor>> {
        self.connection
            .query_row(
                "SELECT idx, byte_len, digest FROM chunks WHERE transfer_id = ?1 AND idx = ?2",
                params![uuid_sql(transfer_id.get()), as_i64(index)],
                read_chunk,
            )
            .optional()
            .map_err(TransferError::store)?
            .transpose()
    }

    /// Returns every recorded chunk of one upload, in index order.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the read fails.
    pub fn chunks(&self, transfer_id: TransferId) -> Result<Vec<ChunkDescriptor>> {
        let mut statement = self
            .connection
            .prepare("SELECT idx, byte_len, digest FROM chunks WHERE transfer_id = ?1 ORDER BY idx")
            .map_err(TransferError::store)?;
        let rows = statement
            .query_map(params![uuid_sql(transfer_id.get())], read_chunk)
            .map_err(TransferError::store)?;
        let mut chunks = Vec::new();
        for row in rows {
            chunks.push(row.map_err(TransferError::store)??);
        }
        Ok(chunks)
    }

    /// Moves an upload to a terminal state and announces it.
    ///
    /// The reservation is **not** released here. Its bytes stay charged against the environment
    /// until the payload is actually gone, which [`Self::release_payload`] records; a daemon that
    /// died between the two would otherwise leave a file no sweep looks at again.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the write fails.
    pub fn close_upload(
        &mut self,
        transfer_id: TransferId,
        state: UploadState,
        reason: Option<&str>,
        at_ms: TimestampMs,
        action: Option<&RetainedAction>,
    ) -> Result<ActionOutcome> {
        let transaction = self.begin()?;
        if claim_action(&transaction, action)? == ActionOutcome::AlreadyPerformed {
            return Ok(ActionOutcome::AlreadyPerformed);
        }
        transaction
            .execute(
                "UPDATE uploads
                 SET state = ?2, invalid_reason = ?3, cleanup_pending = 1
                 WHERE transfer_id = ?1",
                params![uuid_sql(transfer_id.get()), state.as_str(), reason],
            )
            .map_err(TransferError::store)?;
        record_event(
            &transaction,
            &format!("upload.{}", state.as_str()),
            &transfer_id.to_string(),
            at_ms,
        )?;
        transaction.commit().map_err(TransferError::store)?;
        Ok(ActionOutcome::Committed)
    }

    /// Moves an upload out of `from` to a terminal state, only while it is still in `from`.
    ///
    /// Returns false when the row had already moved, which is what a sweep needs: its list of
    /// candidates was read before the lock it now holds, and a finish or a cancellation may have
    /// landed in between.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the write fails.
    pub fn close_upload_from(
        &mut self,
        transfer_id: TransferId,
        from: UploadState,
        state: UploadState,
        reason: Option<&str>,
        at_ms: TimestampMs,
    ) -> Result<bool> {
        let transaction = self.begin()?;
        let changed = transaction
            .execute(
                "UPDATE uploads
                 SET state = ?3, invalid_reason = ?4, cleanup_pending = 1
                 WHERE transfer_id = ?1 AND state = ?2",
                params![
                    uuid_sql(transfer_id.get()),
                    from.as_str(),
                    state.as_str(),
                    reason,
                ],
            )
            .map_err(TransferError::store)?;
        if changed == 0 {
            return Ok(false);
        }
        record_event(
            &transaction,
            &format!("upload.{}", state.as_str()),
            &transfer_id.to_string(),
            at_ms,
        )?;
        transaction.commit().map_err(TransferError::store)?;
        Ok(true)
    }

    /// Records that a closed upload's payload is gone, which releases its reservation.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the write fails.
    pub fn release_payload(&self, transfer_id: TransferId) -> Result<()> {
        self.connection
            .execute(
                "UPDATE uploads SET reserved_byte_len = 0, cleanup_pending = 0
                 WHERE transfer_id = ?1",
                params![uuid_sql(transfer_id.get())],
            )
            .map_err(TransferError::store)?;
        Ok(())
    }

    /// Returns every upload whose payload still has to be removed.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the read fails.
    pub fn uploads_needing_cleanup(&self) -> Result<Vec<UploadRow>> {
        let mut statement = self
            .connection
            .prepare(
                "SELECT transfer_id, environment_id, session_id, device_id, actor_id,
                        declared_byte_len, declared_digest, declared_media_type,
                        original_file_name, stored_name, state, invalid_reason, reserved_byte_len,
                        content_digest, payload_device, payload_file_id, cleanup_pending, preview,
                        preview_unavailable, created_at_ms, expires_at_ms, published_at_ms,
                        submitted_at_ms
                 FROM uploads
                 WHERE cleanup_pending = 1
                   AND state IN ('cancelled', 'invalidated', 'expired')
                 ORDER BY created_at_ms",
            )
            .map_err(TransferError::store)?;
        let rows = statement
            .query_map([], read_upload)
            .map_err(TransferError::store)?;
        let mut found = Vec::new();
        for row in rows {
            found.push(row.map_err(TransferError::store)??);
        }
        Ok(found)
    }

    /// Records the intent to publish, before the payload file is moved.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the write fails.
    pub fn begin_publish(
        &mut self,
        transfer_id: TransferId,
        publication: &Publication<'_>,
        at_ms: TimestampMs,
        action: Option<&RetainedAction>,
    ) -> Result<ActionOutcome> {
        let transaction = self.begin()?;
        if claim_action(&transaction, action)? == ActionOutcome::AlreadyPerformed {
            return Ok(ActionOutcome::AlreadyPerformed);
        }
        transaction
            .execute(
                "UPDATE uploads
                 SET state = ?2, content_digest = ?3, preview = ?4, preview_unavailable = ?5,
                     payload_device = ?6, payload_file_id = ?7
                 WHERE transfer_id = ?1",
                params![
                    uuid_sql(transfer_id.get()),
                    UploadState::Publishing.as_str(),
                    publication.content_digest.as_bytes().as_slice(),
                    publication.preview,
                    publication.preview_unavailable,
                    identity_sql(publication.payload_identity.device),
                    identity_sql(publication.payload_identity.file_id),
                ],
            )
            .map_err(TransferError::store)?;
        record_event(
            &transaction,
            "upload.verified",
            &transfer_id.to_string(),
            at_ms,
        )?;
        transaction.commit().map_err(TransferError::store)?;
        Ok(ActionOutcome::Committed)
    }

    /// Records the published handle, after the payload file has been moved.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the write fails.
    pub fn complete_publish(
        &mut self,
        transfer_id: TransferId,
        published_at_ms: TimestampMs,
        expires_at_ms: TimestampMs,
    ) -> Result<bool> {
        let transaction = self.begin()?;
        // Conditional on the row still being the one that was verified. A cancellation that landed
        // while the file was being moved must not be overwritten by the publish it cancelled.
        let changed = transaction
            .execute(
                "UPDATE uploads
                 SET state = ?2, published_at_ms = ?3, expires_at_ms = ?4, cleanup_pending = 0
                 WHERE transfer_id = ?1 AND state = ?5",
                params![
                    uuid_sql(transfer_id.get()),
                    UploadState::Published.as_str(),
                    as_i64(published_at_ms.get()),
                    as_i64(expires_at_ms.get()),
                    UploadState::Publishing.as_str(),
                ],
            )
            .map_err(TransferError::store)?;
        if changed == 0 {
            return Ok(false);
        }
        record_event(
            &transaction,
            "upload.published",
            &transfer_id.to_string(),
            published_at_ms,
        )?;
        transaction.commit().map_err(TransferError::store)?;
        Ok(true)
    }

    /// Records that a draft is sent to a session, and puts the attachments the draft holds under
    /// that session's retention.
    ///
    /// A draft is sent to one session, as an attachment belongs to one: once it is recorded, an
    /// attachment bound to the draft later is the session's as well ([`Self::bind_attachment`]), so
    /// what the draft carries to the session's agent is held whenever the agent reads it. An
    /// attachment already submitted keeps its submission, and one without a session takes the
    /// session the draft was sent to. Recording the same draft for the same session again changes
    /// nothing in the journal; what it returns names the files the draft holds then, which is how a
    /// file bound after the first record gets its marker.
    ///
    /// A draft that targets another session, a draft already sent to another session, and a draft
    /// that holds an attachment belonging to another session are each refused, and the refusal
    /// writes nothing. So is a draft written for another application than the one the prompt is
    /// for: its text and attachments were composed for that conversation, and sending them to this
    /// one is not what the person prepared. So is one written under another binding revision of
    /// that application than the prompt names, higher or lower: the revision advances when the
    /// application's conversation changes, and a draft prepared for the earlier one is not sent into
    /// the one that is open now. A draft that names an application and holds no revision is refused
    /// the same way. A draft that names no application is sent to any.
    ///
    /// Returns how many attachments the draft holds, and the transfers of the bindings this
    /// transaction read that are not failed: the files the prompt carries. A repeat of the record
    /// returns them again, files an earlier prompt already submitted among them, because the
    /// markers of the files a prompt carries are written for each record that names them.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::UnknownDraft`] if the draft is gone,
    /// [`TransferError::DraftConflict`] for stale content, a draft written for another application or under
    /// another binding revision of it, and for one whose attachment is being offered to the agent,
    /// [`TransferError::InvalidArgument`] for each other refusal above,
    /// [`TransferError::SessionEnded`] when the session has ended, and
    /// [`TransferError::StoreUnavailable`] when the write fails.
    pub fn record_prompt(
        &mut self,
        draft_id: DraftId,
        expected_revision: DraftRevision,
        session_id: SessionId,
        application_instance_id: ApplicationInstanceId,
        binding_revision: AgentBindingRevision,
        at_ms: TimestampMs,
    ) -> Result<(usize, Vec<Uuid>)> {
        let draft = self
            .draft(draft_id)?
            .ok_or_else(|| TransferError::UnknownDraft {
                draft: draft_id.to_string(),
            })?;
        if draft.session_id.is_some_and(|target| target != session_id) {
            return Err(TransferError::invalid(
                "this draft targets another session, so it cannot be sent to this one",
            ));
        }
        let transaction = self.begin()?;
        let sent_to: Option<Uuid> = transaction
            .query_row(
                "SELECT session_id FROM draft_prompts WHERE draft_id = ?1",
                params![uuid_sql(draft_id.get())],
                |row| uuid_column(row, 0),
            )
            .optional()
            .map_err(TransferError::store)?;
        if sent_to.is_some_and(|sent_to| sent_to != session_id.get()) {
            return Err(TransferError::invalid(
                "this draft was sent to another session, so it cannot be sent to this one",
            ));
        }
        refuse_ended_session(&transaction, draft_id, None, Some(session_id))?;
        // A prompt sends the draft as it stands, and an attachment being offered to the agent is
        // not yet one the draft can be sent with: the offer would be answered for a draft that has
        // already gone.
        let being_offered: bool = transaction
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM draft_attachments
                                 WHERE draft_id = ?1 AND state = 'inserting')",
                params![uuid_sql(draft_id.get())],
                |row| row.get(0),
            )
            .map_err(TransferError::store)?;
        if being_offered {
            return Err(TransferError::DraftConflict {
                detail: "an attachment of this draft is being offered to the agent, so the draft \
                         cannot be sent until the offer is reported"
                    .to_owned(),
            });
        }
        // The state of each binding is read with the rest, in the same transaction, so that the
        // files this prompt carries are the ones the transaction saw and found not failed.
        let held: Vec<(Uuid, Option<Uuid>, bool, bool)> = {
            let mut statement = transaction
                .prepare(
                    "SELECT binding.transfer_id, upload.session_id,
                            upload.submitted_at_ms IS NOT NULL,
                            binding.state <> ?2
                     FROM draft_attachments AS binding
                     JOIN uploads AS upload ON upload.transfer_id = binding.transfer_id
                     WHERE binding.draft_id = ?1",
                )
                .map_err(TransferError::store)?;
            let rows = statement
                .query_map(
                    params![uuid_sql(draft_id.get()), InsertionState::Failed.as_str()],
                    |row| {
                        Ok((
                            uuid_column(row, 0)?,
                            optional_uuid(row, 1)?,
                            row.get(2)?,
                            row.get(3)?,
                        ))
                    },
                )
                .map_err(TransferError::store)?;
            rows.collect::<std::result::Result<_, _>>()
                .map_err(TransferError::store)?
        };
        if held
            .iter()
            .any(|(_, owner, _, _)| owner.is_some_and(|owner| owner != session_id.get()))
        {
            return Err(TransferError::invalid(
                "an attachment of this draft belongs to another session, and an attachment is \
                 held by one session",
            ));
        }
        // After the refusals for the session, so a draft that is wrong in its session is refused as
        // that whichever application the prompt is for, and before the revision check and the first
        // write. The application a draft is for is fixed when it is made, so the read at the top
        // stands for the transaction.
        if draft
            .application_instance_id
            .is_some_and(|written_for| written_for != application_instance_id)
        {
            return Err(TransferError::DraftConflict {
                detail: "this draft was written for another application, so it is not sent to \
                         this one"
                    .to_owned(),
            });
        }
        // One comparison, equality and not "at most": the revision advances when the selected
        // owner or thread changes, so a draft written under an earlier one is stale, and a prompt
        // prepared behind the draft is refused as well. A draft that names an application and holds
        // no revision fails it too, whether an earlier build wrote it or its revision cannot be
        // read, so nothing is waved through. The words differ for such a draft only. The revision,
        // like the application, is fixed when the draft is made.
        if draft.application_instance_id.is_some()
            && draft.agent_binding_revision != Some(binding_revision)
        {
            return Err(TransferError::DraftConflict {
                detail: match draft.agent_binding_revision {
                    Some(written_under) => format!(
                        "this draft was written under binding revision {written_under} of this \
                         application and the prompt names {binding_revision}, so it is not sent"
                    ),
                    None => {
                        "this host holds no binding revision for this draft, so it is not sent; \
                             write it again for the conversation that is open now"
                            .to_owned()
                    }
                },
            });
        }
        // The earlier read identifies the target. Read the mutable revision in the
        // transaction that selected the attachments, before recording any of them.
        let revision = transaction
            .query_row(
                "SELECT revision FROM drafts WHERE draft_id = ?1",
                params![uuid_sql(draft_id.get())],
                |row| row.get::<_, i64>(0),
            )
            .optional()
            .map_err(TransferError::store)?
            .ok_or_else(|| TransferError::UnknownDraft {
                draft: draft_id.to_string(),
            })?;
        if u64::try_from(revision).ok() != Some(expected_revision.get()) {
            return Err(TransferError::DraftConflict {
                detail: "the draft changed after it was confirmed".to_owned(),
            });
        }
        transaction
            .execute(
                "INSERT OR IGNORE INTO draft_prompts (draft_id, session_id, sent_at_ms)
                 VALUES (?1, ?2, ?3)",
                params![
                    uuid_sql(draft_id.get()),
                    uuid_sql(session_id.get()),
                    as_i64(at_ms.get())
                ],
            )
            .map_err(TransferError::store)?;
        for (transfer, _, submitted, _) in &held {
            if *submitted {
                continue;
            }
            // The session is recorded only where the upload had none: an attachment bound to a
            // session keeps that one.
            transaction
                .execute(
                    "UPDATE uploads
                     SET submitted_at_ms = ?2, session_id = COALESCE(session_id, ?3)
                     WHERE transfer_id = ?1 AND submitted_at_ms IS NULL",
                    params![
                        uuid_sql(*transfer),
                        as_i64(at_ms.get()),
                        uuid_sql(session_id.get())
                    ],
                )
                .map_err(TransferError::store)?;
            record_event(
                &transaction,
                "upload.submitted",
                &TransferId::new(*transfer).to_string(),
                at_ms,
            )?;
        }
        transaction.commit().map_err(TransferError::store)?;
        let carried = held
            .iter()
            .filter(|(_, _, _, not_failed)| *not_failed)
            .map(|(transfer, _, _, _)| *transfer)
            .collect();
        Ok((held.len(), carried))
    }

    /// Writes the prompt markers of a prompt this journal recorded, in one transaction of the
    /// store of prompt markers, which is closed or open on its own. A marker already held for a
    /// file of the draft is kept as it is.
    ///
    /// # Errors
    ///
    /// Returns the reason when the store of prompt markers is closed or the write fails; nothing
    /// is then written, and the prompt the journal recorded stands.
    pub(crate) fn keep_prompt_markers(
        &self,
        draft_id: DraftId,
        session_id: SessionId,
        transfers: &[Uuid],
        carried_at_ms: TimestampMs,
        privacy_generation: u64,
    ) -> std::result::Result<(), String> {
        self.prompt_markers.keep(
            draft_id.get(),
            session_id.get(),
            transfers,
            carried_at_ms.get(),
            privacy_generation,
        )
    }

    /// Begins one read of the store of prompt markers ([`PromptMarkers::read`]).
    ///
    /// # Errors
    ///
    /// Returns the reason when the store of prompt markers is closed or cannot be read.
    pub(crate) fn read_prompt_markers(&self) -> std::result::Result<MarkerRead<'_>, String> {
        self.prompt_markers.read()
    }

    /// Returns the upload of a file that a prompt's marker names, when the journal lists it for
    /// `session_id`: a published upload that holds a preview, belongs to `session_id` and to this
    /// host's environment, and whose draft was sent to `session_id`.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the read fails.
    pub(crate) fn listed_upload(
        &self,
        transfer_id: Uuid,
        draft_id: Uuid,
        session_id: SessionId,
    ) -> Result<Option<UploadRow>> {
        let Some(row) = self.upload(TransferId::new(transfer_id))? else {
            return Ok(None);
        };
        if row.state != UploadState::Published
            || row.preview.is_none()
            || row.session_id != Some(session_id)
            || row.environment_id != self.environment_id
        {
            return Ok(None);
        }
        let sent: bool = self
            .connection
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM draft_prompts WHERE draft_id = ?1 AND session_id = ?2)",
                params![uuid_sql(draft_id), uuid_sql(session_id.get())],
                |row| row.get(0),
            )
            .map_err(TransferError::store)?;
        Ok(sent.then_some(row))
    }

    /// Tells the store of prompt markers how this daemon started, which raises the restart fence
    /// when it must ([`PromptMarkers::note_restart`]).
    pub(crate) fn note_restart(&mut self, generation: u64, restart_bound: bool) {
        self.prompt_markers.note_restart(generation, restart_bound);
    }

    /// Returns where this journal stands with the sessions an earlier build's worker may have been
    /// sent a prompt that names a draft, without this host being told.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the read fails.
    pub fn noting(&self) -> Result<Noting> {
        let marked: i64 = self
            .connection
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master
                 WHERE type = 'table' AND name = 'unseen_prompts_noted'",
                [],
                |row| row.get(0),
            )
            .map_err(TransferError::store)?;
        if marked > 0 {
            let noted: i64 = self
                .connection
                .query_row("SELECT COUNT(*) FROM unseen_prompts_noted", [], |row| {
                    row.get(0)
                })
                .map_err(TransferError::store)?;
            if noted > 0 {
                return Ok(Noting::Held);
            }
        }
        let version: i64 = self
            .connection
            .query_row("SELECT version FROM schema_version", [], |row| row.get(0))
            .map_err(TransferError::store)?;
        Ok(if version == SCHEMA_VERSION {
            Noting::Done
        } else {
            Noting::Owed
        })
    }

    /// Notes `sessions` as sessions whose agents may have been sent a prompt that names a draft
    /// without this host being told, and that the noting is done, in one transaction: a store that
    /// holds the mark holds every session that was named with it.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the write fails, and writes nothing.
    pub fn note_unseen_prompt_sessions(
        &mut self,
        sessions: &std::collections::BTreeSet<SessionId>,
        at_ms: TimestampMs,
    ) -> Result<()> {
        let transaction = self.begin()?;
        transaction
            .execute_batch(
                "CREATE TABLE IF NOT EXISTS unseen_prompt_sessions (
                     session_id  BLOB PRIMARY KEY,
                     noted_at_ms INTEGER NOT NULL
                 );
                 CREATE TABLE IF NOT EXISTS unseen_prompts_noted (
                     id          INTEGER PRIMARY KEY CHECK (id = 1),
                     noted_at_ms INTEGER NOT NULL
                 );",
            )
            .map_err(TransferError::store)?;
        for session_id in sessions {
            transaction
                .execute(
                    "INSERT OR IGNORE INTO unseen_prompt_sessions (session_id, noted_at_ms)
                     VALUES (?1, ?2)",
                    params![uuid_sql(session_id.get()), as_i64(at_ms.get())],
                )
                .map_err(TransferError::store)?;
        }
        transaction
            .execute(
                "INSERT OR IGNORE INTO unseen_prompts_noted (id, noted_at_ms) VALUES (1, ?1)",
                params![as_i64(at_ms.get())],
            )
            .map_err(TransferError::store)?;
        transaction.commit().map_err(TransferError::store)
    }

    /// Returns the sessions noted as ones whose agents may have been sent a prompt that names a
    /// draft without this host being told.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the read fails.
    pub fn unseen_prompt_sessions(&self) -> Result<std::collections::BTreeSet<SessionId>> {
        noted_sessions(&self.connection)
    }

    /// Puts what the noted sessions name under those sessions' retention, once, and forgets the
    /// sessions, in one transaction: a journal that has lost the sessions holds what they named as
    /// submitted. Returns how many attachments were put under a session.
    ///
    /// A published attachment that no prompt this host knows of has submitted, and that a noted
    /// session names ([`Self::sessions_shielding`]), becomes submitted, to the session it belongs to
    /// or, where it belongs to none, to the first session that names it by identifier. Every
    /// assignment is read before any is written, so the order of the rows decides nothing. One
    /// session holds the attachment from then on, so the sweep reads no table to keep it, and it
    /// follows that session's retention alone and can be bound to no draft for another session. An
    /// attachment already submitted keeps its own session, and one that names no noted session is
    /// not touched.
    ///
    /// Both tables go, and the journal moves to the schema version that holds nothing noted, which is
    /// what tells the next start that there is nothing to note.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the write fails, and writes nothing.
    pub fn settle_unseen_prompt_sessions(&mut self, at_ms: TimestampMs) -> Result<usize> {
        let transaction = self.begin()?;
        let noted = noted_sessions(&transaction)?;
        let mut settled = 0;
        if !noted.is_empty() {
            let unsubmitted: Vec<Uuid> = {
                let mut statement = transaction
                    .prepare(
                        "SELECT transfer_id FROM uploads
                         WHERE state = ?1 AND submitted_at_ms IS NULL",
                    )
                    .map_err(TransferError::store)?;
                let rows = statement
                    .query_map(params![UploadState::Published.as_str()], |row| {
                        uuid_column(row, 0)
                    })
                    .map_err(TransferError::store)?;
                rows.collect::<std::result::Result<_, _>>()
                    .map_err(TransferError::store)?
            };
            // Every assignment is read before any is written: an attachment given a session
            // changes what names a session for the others that share a draft with it, and the
            // result must not depend on the order the rows come in.
            let mut assignments = Vec::new();
            for transfer in unsubmitted {
                let shielding =
                    shielding_sessions(&transaction, TransferId::new(transfer), &noted)?;
                if let Some(session_id) = shielding.first() {
                    assignments.push((transfer, *session_id));
                }
            }
            for (transfer, session_id) in assignments {
                transaction
                    .execute(
                        "UPDATE uploads
                         SET submitted_at_ms = ?2, session_id = COALESCE(session_id, ?3)
                         WHERE transfer_id = ?1 AND submitted_at_ms IS NULL",
                        params![
                            uuid_sql(transfer),
                            as_i64(at_ms.get()),
                            uuid_sql(session_id.get())
                        ],
                    )
                    .map_err(TransferError::store)?;
                record_event(
                    &transaction,
                    "upload.submitted",
                    &TransferId::new(transfer).to_string(),
                    at_ms,
                )?;
                settled += 1;
            }
        }
        transaction
            .execute_batch(
                "DROP TABLE IF EXISTS unseen_prompt_sessions;
                 DROP TABLE IF EXISTS unseen_prompts_noted;",
            )
            .map_err(TransferError::store)?;
        transaction
            .execute(
                "UPDATE schema_version SET version = ?1",
                params![SCHEMA_VERSION],
            )
            .map_err(TransferError::store)?;
        transaction.commit().map_err(TransferError::store)?;
        Ok(settled)
    }

    /// Returns those of `unseen` that an attachment belongs to, or that a draft holding the
    /// attachment names: by the session the draft targets, or by the session of another attachment
    /// the draft holds. A draft the attachment is held by may be sent to such a session by a route
    /// this host is not told of, and the whole draft goes with it.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the read fails.
    pub fn sessions_shielding(
        &self,
        transfer_id: TransferId,
        unseen: &std::collections::BTreeSet<SessionId>,
    ) -> Result<std::collections::BTreeSet<SessionId>> {
        shielding_sessions(&self.connection, transfer_id, unseen)
    }

    /// Returns true when a session the draft targets, was sent to, or whose upload one of its
    /// bindings holds has ended.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the read fails.
    pub fn session_has_ended(&self, draft_id: DraftId, transfer_id: TransferId) -> Result<bool> {
        session_has_ended(&self.connection, draft_id, Some(transfer_id), None)
    }

    /// Returns the session a draft was sent to, when it was sent to one.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the read fails.
    pub fn draft_sent_to(&self, draft_id: DraftId) -> Result<Option<SessionId>> {
        self.connection
            .query_row(
                "SELECT session_id FROM draft_prompts WHERE draft_id = ?1",
                params![uuid_sql(draft_id.get())],
                |row| uuid_column(row, 0),
            )
            .optional()
            .map(|session| session.map(SessionId::new))
            .map_err(TransferError::store)
    }

    /// Returns every upload in one of the given states, oldest first.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the read fails.
    pub fn uploads_in(&self, states: &[UploadState]) -> Result<Vec<UploadRow>> {
        let mut rows = Vec::new();
        for state in states {
            let mut statement = self
                .connection
                .prepare(
                    "SELECT transfer_id, environment_id, session_id, device_id, actor_id,
                            declared_byte_len, declared_digest, declared_media_type,
                            original_file_name, stored_name, state, invalid_reason,
                            reserved_byte_len, content_digest, payload_device, payload_file_id,
                            cleanup_pending, preview, preview_unavailable, created_at_ms,
                            expires_at_ms, published_at_ms, submitted_at_ms
                     FROM uploads WHERE state = ?1 ORDER BY created_at_ms",
                )
                .map_err(TransferError::store)?;
            let found = statement
                .query_map(params![state.as_str()], read_upload)
                .map_err(TransferError::store)?;
            for row in found {
                rows.push(row.map_err(TransferError::store)??);
            }
        }
        Ok(rows)
    }

    /// Records a new snapshot, its chunk layout and the event that announces it, in one
    /// transaction.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the write fails.
    pub fn insert_snapshot(&mut self, row: &SnapshotRow, chunks: &[ChunkDescriptor]) -> Result<()> {
        let transaction = self.begin()?;
        write_snapshot_row(&transaction, row).map_err(TransferError::store)?;
        for chunk in chunks {
            transaction
                .execute(
                    "INSERT INTO snapshot_chunks (transfer_id, idx, byte_len, digest)
                     VALUES (?1, ?2, ?3, ?4)",
                    params![
                        uuid_sql(row.transfer_id.get()),
                        as_i64(chunk.index.get()),
                        as_i64(chunk.byte_len.get()),
                        chunk.digest.as_bytes().as_slice(),
                    ],
                )
                .map_err(TransferError::store)?;
        }
        record_event(
            &transaction,
            "download.opened",
            &row.transfer_id.to_string(),
            row.created_at_ms,
        )?;
        transaction.commit().map_err(TransferError::store)
    }

    /// Returns one snapshot.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the read fails.
    pub fn snapshot(&self, transfer_id: TransferId) -> Result<Option<SnapshotRow>> {
        snapshot_in(&self.connection, transfer_id)
    }

    /// Returns one snapshot chunk.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the read fails.
    pub fn snapshot_chunk(
        &self,
        transfer_id: TransferId,
        index: u64,
    ) -> Result<Option<ChunkDescriptor>> {
        self.connection
            .query_row(
                "SELECT idx, byte_len, digest FROM snapshot_chunks
                 WHERE transfer_id = ?1 AND idx = ?2",
                params![uuid_sql(transfer_id.get()), as_i64(index)],
                read_chunk,
            )
            .optional()
            .map_err(TransferError::store)?
            .transpose()
    }

    /// Returns every chunk of one snapshot, in index order.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the read fails.
    pub fn snapshot_chunks(&self, transfer_id: TransferId) -> Result<Vec<ChunkDescriptor>> {
        let mut statement = self
            .connection
            .prepare(
                "SELECT idx, byte_len, digest FROM snapshot_chunks
                 WHERE transfer_id = ?1 ORDER BY idx",
            )
            .map_err(TransferError::store)?;
        let rows = statement
            .query_map(params![uuid_sql(transfer_id.get())], read_chunk)
            .map_err(TransferError::store)?;
        let mut chunks = Vec::new();
        for row in rows {
            chunks.push(row.map_err(TransferError::store)??);
        }
        Ok(chunks)
    }

    /// Moves a snapshot to a terminal state, releasing its reservation, and announces it.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the write fails.
    pub fn close_snapshot(
        &mut self,
        transfer_id: TransferId,
        state: SnapshotState,
        reason: Option<&str>,
        at_ms: TimestampMs,
    ) -> Result<bool> {
        let transaction = self.begin()?;
        // Conditional, and the reservation stays. A snapshot's bytes are charged until its payload
        // is gone, exactly as an upload's are.
        let changed = close_row(&transaction, transfer_id, state, reason, None)?;
        if changed == 0 {
            return Ok(false);
        }
        record_event(
            &transaction,
            &format!("download.{}", state.as_str()),
            &transfer_id.to_string(),
            at_ms,
        )?;
        transaction.commit().map_err(TransferError::store)?;
        Ok(true)
    }

    /// Moves a snapshot under construction to serving, only while it is still reserving.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the write fails.
    pub fn open_snapshot_row(
        &mut self,
        transfer_id: TransferId,
        content_digest: Digest256,
        chunks: &[ChunkDescriptor],
        at_ms: TimestampMs,
    ) -> Result<bool> {
        self.flip_snapshot_row(transfer_id, content_digest, chunks, at_ms, None)
    }

    /// Moves a snapshot of an offered file under construction to serving, only while it is still
    /// reserving and no end from outside has marked it, and starts its idle life at `now`.
    ///
    /// The mark is tested by the statement that flips the row, so a dismissal and the flip cannot
    /// both win. The ceiling stays where the begin set it.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the write fails.
    pub fn open_offer_snapshot_row(
        &mut self,
        transfer_id: TransferId,
        content_digest: Digest256,
        chunks: &[ChunkDescriptor],
        now: &Reading,
    ) -> Result<bool> {
        self.flip_snapshot_row(transfer_id, content_digest, chunks, now.wall, Some(now))
    }

    fn flip_snapshot_row(
        &mut self,
        transfer_id: TransferId,
        content_digest: Digest256,
        chunks: &[ChunkDescriptor],
        at_ms: TimestampMs,
        life_at: Option<&Reading>,
    ) -> Result<bool> {
        let transaction = self.begin()?;
        let changed = transaction
            .execute(
                "UPDATE snapshots SET state = 'open', content_digest = ?2
                 WHERE transfer_id = ?1 AND state = 'reserving' AND cancelled_at_ms IS NULL",
                params![
                    uuid_sql(transfer_id.get()),
                    content_digest.as_bytes().as_slice(),
                ],
            )
            .map_err(TransferError::store)?;
        if changed == 0 {
            return Ok(false);
        }
        if let Some(now) = life_at
            && let Some(row) = snapshot_in(&transaction, transfer_id)?
            && let Some(life) = row.renewed_life(now)
        {
            write_life(&transaction, transfer_id, life)?;
        }
        for chunk in chunks {
            transaction
                .execute(
                    "INSERT OR REPLACE INTO snapshot_chunks (transfer_id, idx, byte_len, digest)
                     VALUES (?1, ?2, ?3, ?4)",
                    params![
                        uuid_sql(transfer_id.get()),
                        as_i64(chunk.index.get()),
                        as_i64(chunk.byte_len.get()),
                        chunk.digest.as_bytes().as_slice(),
                    ],
                )
                .map_err(TransferError::store)?;
        }
        record_event(
            &transaction,
            "download.opened",
            &transfer_id.to_string(),
            at_ms,
        )?;
        transaction.commit().map_err(TransferError::store)?;
        Ok(true)
    }

    /// Records which mechanism produced a snapshot's bytes.
    ///
    /// A clone and a byte copy are different guarantees, and the row says which one this snapshot
    /// has, because a resume answers from the row rather than from the call that created it.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the write fails.
    pub fn set_snapshot_immutability(
        &self,
        transfer_id: TransferId,
        immutability: DownloadImmutability,
    ) -> Result<()> {
        self.connection
            .execute(
                "UPDATE snapshots SET immutability = ?2 WHERE transfer_id = ?1",
                params![uuid_sql(transfer_id.get()), immutability.as_str()],
            )
            .map_err(TransferError::store)?;
        Ok(())
    }

    /// Records that a closed snapshot's payload is gone, which releases its reservation.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the write fails.
    pub fn release_snapshot_payload(&self, transfer_id: TransferId) -> Result<()> {
        release_payload_row(&self.connection, transfer_id)
    }

    /// Returns every snapshot whose payload still has to be removed.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the read fails.
    pub fn snapshots_needing_cleanup(&self) -> Result<Vec<SnapshotRow>> {
        snapshots_where(
            &self.connection,
            "cleanup_pending = 1 ORDER BY created_at_ms",
            [],
        )
    }

    /// Returns every snapshot in one state, oldest first.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the read fails.
    pub fn snapshots_in(&self, state: SnapshotState) -> Result<Vec<SnapshotRow>> {
        snapshots_where(
            &self.connection,
            "state = ?1 ORDER BY created_at_ms",
            params![state.as_str()],
        )
    }

    /// Records an authorised read scope.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the write fails.
    pub fn register_scope(&self, row: &ScopeRow) -> Result<()> {
        self.connection
            .execute(
                "INSERT OR REPLACE INTO scopes
                     (scope_id, environment_id, root_path, root_device, root_file_id, root_fs,
                      purpose, revoked)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    uuid_sql(row.scope_id.get()),
                    uuid_sql(row.environment_id.get()),
                    row.root_path,
                    identity_sql(row.root.object.device),
                    identity_sql(row.root.object.file_id),
                    row.root.filesystem,
                    row.purpose,
                    i64::from(row.revoked),
                ],
            )
            .map_err(TransferError::store)?;
        Ok(())
    }

    /// Returns one read scope.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the read fails.
    pub fn scope(&self, scope_id: GrantId) -> Result<Option<ScopeRow>> {
        self.connection
            .query_row(
                "SELECT scope_id, environment_id, root_path, root_device, root_file_id, root_fs,
                        purpose, revoked
                 FROM scopes WHERE scope_id = ?1",
                params![uuid_sql(scope_id.get())],
                |row| {
                    Ok(ScopeRow {
                        scope_id: GrantId::new(uuid_column(row, 0)?),
                        environment_id: EnvironmentId::new(uuid_column(row, 1)?),
                        root_path: row.get(2)?,
                        root: RecordedIdentity::from_parts(
                            identity_from_sql(row.get(3)?),
                            identity_from_sql(row.get(4)?),
                            row.get(5)?,
                        ),
                        purpose: row.get(6)?,
                        revoked: row.get::<_, i64>(7)? != 0,
                    })
                },
            )
            .optional()
            .map_err(TransferError::store)
    }

    /// Replaces the identity one scope's root was recorded under by what the directory has now.
    ///
    /// Only that scope's row changes, and only while it still carries the whole of what it
    /// replaces. The same filesystem can hold other scopes, and each is checked against its own
    /// directory when it is next used. A row another settlement already replaced by `now` is as it
    /// should be; a row that is neither, because the scope was registered again, is refused.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the write fails, or when the scope's
    /// record is neither what it replaces nor what it becomes.
    pub fn settle_scope(&self, scope_id: GrantId, settled: &Settled) -> Result<()> {
        let Some((was, now)) = settled.revision() else {
            return Ok(());
        };
        let changed = self
            .connection
            .execute(
                "UPDATE scopes SET root_device = ?3, root_fs = ?5
                 WHERE scope_id = ?1 AND root_device = ?2 AND root_file_id = ?6 AND root_fs IS ?4",
                params![
                    uuid_sql(scope_id.get()),
                    identity_sql(was.object.device),
                    identity_sql(now.object.device),
                    was.filesystem,
                    now.filesystem,
                    identity_sql(was.object.file_id),
                ],
            )
            .map_err(TransferError::store)?;
        if changed == 1 {
            return Ok(());
        }
        let already: i64 = self
            .connection
            .query_row(
                "SELECT COUNT(*) FROM scopes
                 WHERE scope_id = ?1 AND root_device = ?2 AND root_file_id = ?3 AND root_fs IS ?4",
                params![
                    uuid_sql(scope_id.get()),
                    identity_sql(now.object.device),
                    identity_sql(now.object.file_id),
                    now.filesystem,
                ],
                |row| row.get(0),
            )
            .map_err(TransferError::store)?;
        if already == 1 {
            Ok(())
        } else {
            Err(TransferError::store(
                "the scope's record changed while it was being checked",
            ))
        }
    }

    /// Revokes a read scope, which stops further bytes from every transfer that came from it.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the write fails.
    pub fn revoke_scope(&self, scope_id: GrantId) -> Result<()> {
        self.connection
            .execute(
                "UPDATE scopes SET revoked = 1 WHERE scope_id = ?1",
                params![uuid_sql(scope_id.get())],
            )
            .map_err(TransferError::store)?;
        Ok(())
    }

    /// Records a new draft and the event that announces it, in one transaction.
    ///
    /// `open_limit` is how many open drafts the actor may hold. The count and the insert are one
    /// write transaction, which takes the journal's write lock when it begins, so no other write
    /// can come between them: two creates that each find one place left cannot both take it. An
    /// action this journal already holds is answered before the count, because the draft it made
    /// is one of those counted.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::SessionEnded`] when the draft targets a session that has ended,
    /// [`TransferError::QuotaExceeded`] when the actor already holds `open_limit` open drafts, and
    /// [`TransferError::StoreUnavailable`] when the write fails.
    pub fn insert_draft(
        &mut self,
        row: &DraftRow,
        action: Option<&RetainedAction>,
        open_limit: Option<u64>,
    ) -> Result<ActionOutcome> {
        // The transaction borrows the journal's connection and not the store, so the store of
        // binding revisions can be written while it is open.
        let transaction = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(TransferError::store)?;
        if claim_action(&transaction, action)? == ActionOutcome::AlreadyPerformed {
            return Ok(ActionOutcome::AlreadyPerformed);
        }
        if let Some(limit) = open_limit {
            let open = open_drafts(&transaction, &row.actor_id)?;
            if open >= limit {
                // Dropping the transaction takes the action's claim back with it, so a refused
                // create leaves no record and no draft.
                return Err(open_bound_refusal(open, limit));
            }
        }
        // The revision is written before the draft, after the replay and the bound have been
        // decided, so a draft never exists without its revision having been written. A revision
        // that cannot be written refuses the create and writes nothing: a draft with no row would
        // read as one of an earlier build, which is never sent. A row left by a create that fails
        // below is deleted here and swept at the next open if that fails too.
        if let (Some(application_instance_id), Some(agent_binding_revision)) =
            (row.application_instance_id, row.agent_binding_revision)
        {
            self.revisions
                .keep(&[Kept {
                    draft_id: row.draft_id,
                    application_instance_id,
                    created_at_ms: row.created_at_ms,
                    agent_binding_revision,
                }])
                .map_err(TransferError::store)?;
        }
        let written = Self::write_draft(transaction, row);
        if written.is_err() {
            self.revisions.forget(row.draft_id);
        }
        written?;
        Ok(ActionOutcome::Committed)
    }

    /// Writes a draft's row and the event that announces it in the caller's transaction, and
    /// commits.
    fn write_draft(transaction: Transaction<'_>, row: &DraftRow) -> Result<()> {
        transaction
            .execute(
                "INSERT INTO drafts
                     (draft_id, environment_id, actor_id, device_id, session_id,
                      application_instance_id, revision, state, text, created_at_ms,
                      updated_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                params![
                    uuid_sql(row.draft_id.get()),
                    uuid_sql(row.environment_id.get()),
                    row.actor_id.as_str(),
                    row.device_id.map(|value| uuid_sql(value.get())),
                    row.session_id.map(|value| uuid_sql(value.get())),
                    row.application_instance_id
                        .map(|value| uuid_sql(value.get())),
                    as_i64(row.revision.get()),
                    row.state.as_str(),
                    row.text,
                    as_i64(row.created_at_ms.get()),
                    as_i64(row.updated_at_ms.get()),
                ],
            )
            .map_err(TransferError::store)?;
        // A draft that targets a session which has already ended would be orphaned by the next pass
        // over the ended sessions, and nothing can be offered from it: it is not made.
        refuse_ended_session(&transaction, row.draft_id, None, None)?;
        record_event(
            &transaction,
            "draft.created",
            &row.draft_id.to_string(),
            row.created_at_ms,
        )?;
        transaction.commit().map_err(TransferError::store)
    }

    /// Returns one draft.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the read fails.
    pub fn draft(&self, draft_id: DraftId) -> Result<Option<DraftRow>> {
        let row = self
            .connection
            .query_row(
                "SELECT draft_id, environment_id, actor_id, device_id, session_id,
                        application_instance_id, revision, state, text, created_at_ms,
                        updated_at_ms
                 FROM drafts WHERE draft_id = ?1",
                params![uuid_sql(draft_id.get())],
                |row| {
                    Ok(DraftRow {
                        draft_id: DraftId::new(uuid_column(row, 0)?),
                        environment_id: EnvironmentId::new(uuid_column(row, 1)?),
                        actor_id: actor_column(row, 2)?,
                        device_id: optional_uuid(row, 3)?.map(DeviceId::new),
                        session_id: optional_uuid(row, 4)?.map(SessionId::new),
                        application_instance_id: optional_uuid(row, 5)?
                            .map(ApplicationInstanceId::new),
                        revision: DraftRevision::new(from_i64(row.get(6)?)),
                        state: text_column(row, 7, DraftState::parse)?,
                        text: row.get(8)?,
                        created_at_ms: timestamp(row.get(9)?),
                        updated_at_ms: timestamp(row.get(10)?),
                        agent_binding_revision: None,
                    })
                },
            )
            .optional()
            .map_err(TransferError::store)?;
        // The revision comes from the store of binding revisions, and only from a row bound to this
        // draft by all three fixed fields. A revision that cannot be read is none, and a draft that
        // names an application and holds none is not sent.
        Ok(row.map(|mut row| {
            row.agent_binding_revision = row.application_instance_id.and_then(|application| {
                self.revisions
                    .read(row.draft_id, application, row.created_at_ms)
            });
            row
        }))
    }

    /// Replaces a draft's text at its exact revision, advancing it, and announces the update.
    ///
    /// Returns the new revision, or `None` when the expected revision was not current.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the write fails.
    pub fn update_draft(
        &mut self,
        draft_id: DraftId,
        expected: DraftRevision,
        text: &str,
        at_ms: TimestampMs,
        action: Option<&RetainedAction>,
    ) -> Result<Option<DraftRevision>> {
        let transaction = self.begin()?;
        if claim_action(&transaction, action)? == ActionOutcome::AlreadyPerformed {
            return Ok(None);
        }
        let next = next_revision(expected)?;
        let changed = transaction
            .execute(
                "UPDATE drafts SET text = ?3, revision = revision + 1, updated_at_ms = ?4
                 WHERE draft_id = ?1 AND revision = ?2",
                params![
                    uuid_sql(draft_id.get()),
                    as_i64(expected.get()),
                    text,
                    as_i64(at_ms.get()),
                ],
            )
            .map_err(TransferError::store)?;
        if changed == 0 {
            return Ok(None);
        }
        record_event(&transaction, "draft.updated", &draft_id.to_string(), at_ms)?;
        transaction.commit().map_err(TransferError::store)?;
        Ok(Some(next))
    }

    /// The header and files come from one snapshot, even if another writer commits between reads.
    pub(crate) fn draft_read(
        &mut self,
        actor: &ActorId,
        draft_id: DraftId,
    ) -> Result<DraftReadResult> {
        let transaction = self
            .connection
            .transaction()
            .map_err(TransferError::store)?;
        let result = review_draft(&transaction, actor, draft_id)?;
        transaction.commit().map_err(TransferError::store)?;
        Ok(result)
    }

    /// Ends a draft: deletes it with its attachment and prompt records, and revokes the read
    /// grants of its attachments, in one transaction.
    ///
    /// A draft a prompt named, or one with an attachment `inserting`, `accepted_by_agent` or
    /// `unknown`, is refused and nothing is written: those records are what the agent was offered
    /// or took. The check is made inside the transaction, so a prompt or a claim cannot come between
    /// it and the delete. No upload row is touched.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::DraftConflict`] for a draft in use, [`TransferError::UnknownDraft`]
    /// when the draft is not there, and [`TransferError::StoreUnavailable`] when the write fails.
    pub(crate) fn discard_draft(
        &mut self,
        authorised: &DraftRow,
        params: &DraftDiscardParams,
        action: Option<&RetainedAction>,
    ) -> Result<ActionOutcome> {
        let transaction = self.begin()?;
        if claim_action(&transaction, action)? == ActionOutcome::AlreadyPerformed {
            return Ok(ActionOutcome::AlreadyPerformed);
        }
        // A retained ID-only request can replay above. A fresh one must name the whole list.
        params.validate().map_err(TransferError::invalid)?;
        let draft_id = params.draft_id;
        let actual = review_draft(&transaction, &authorised.actor_id, draft_id)?;
        if authorised.draft_id != draft_id
            || actual.environment_id != authorised.environment_id
            || actual.session_id.0 != authorised.session_id
            || actual.application_instance_id.0 != authorised.application_instance_id
            || params
                .expected_revision
                .is_some_and(|revision| revision != actual.revision)
            || !params.expected_transfer_ids.as_ref().is_some_and(|ids| {
                actual
                    .files
                    .iter()
                    .map(|file| file.transfer_id)
                    .eq(ids.iter().copied())
            })
        {
            return Err(TransferError::DraftConflict {
                detail: "the draft changed after its files were reviewed".to_owned(),
            });
        }
        let draft = uuid_sql(draft_id.get());
        let sent: bool = transaction
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM draft_prompts WHERE draft_id = ?1)",
                params![draft],
                |row| row.get(0),
            )
            .map_err(TransferError::store)?;
        if sent {
            return Err(TransferError::DraftConflict {
                detail:
                    "a prompt sent this draft to a session, so it is kept as the record of what the session was sent"
                        .to_owned(),
            });
        }
        let offered: bool = transaction
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM draft_attachments
                                 WHERE draft_id = ?1
                                   AND state IN ('inserting', 'accepted_by_agent', 'unknown'))",
                params![draft],
                |row| row.get(0),
            )
            .map_err(TransferError::store)?;
        if offered {
            return Err(TransferError::DraftConflict {
                detail: "an attachment of this draft was offered to the agent, so it is kept as \
                         the record of what the agent was offered"
                    .to_owned(),
            });
        }
        // A session noted as one whose agent may have been sent a prompt naming a draft without this
        // host being told has no `draft_prompts` row to show it: a draft that targets one, or holds
        // an upload of one, may be a sent draft, and is kept until the note is settled.
        let noted = noted_sessions(&transaction)?;
        if !noted.is_empty() {
            let mut statement = transaction
                .prepare(
                    "SELECT session_id FROM drafts WHERE draft_id = ?1 AND session_id IS NOT NULL
                     UNION
                     SELECT upload.session_id
                       FROM draft_attachments AS binding
                       JOIN uploads AS upload ON upload.transfer_id = binding.transfer_id
                      WHERE binding.draft_id = ?1 AND upload.session_id IS NOT NULL",
                )
                .map_err(TransferError::store)?;
            let sessions = statement
                .query_map(params![draft], |row| uuid_column(row, 0))
                .map_err(TransferError::store)?;
            for session in sessions {
                if noted.contains(&SessionId::new(session.map_err(TransferError::store)?)) {
                    return Err(TransferError::DraftConflict {
                        detail: "a session this host cannot yet say was not sent this draft holds \
                                 it, so it is kept as the record of what that session was sent"
                            .to_owned(),
                    });
                }
            }
        }
        transaction
            .execute(
                "UPDATE grants SET revoked = 1
                  WHERE grant_id IN (SELECT grant_id FROM draft_attachments
                                      WHERE draft_id = ?1 AND grant_id IS NOT NULL)
                     OR grant_id IN (SELECT claim_grant FROM draft_attachments
                                      WHERE draft_id = ?1 AND claim_grant IS NOT NULL)",
                params![draft],
            )
            .map_err(TransferError::store)?;
        let deleted = transaction
            .execute("DELETE FROM drafts WHERE draft_id = ?1", params![draft])
            .map_err(TransferError::store)?;
        if deleted != 1 {
            return Err(TransferError::UnknownDraft {
                draft: draft_id.to_string(),
            });
        }
        transaction.commit().map_err(TransferError::store)?;
        // The draft's revision goes with it. A row this does not delete is swept when the journal
        // is next opened.
        self.revisions.forget(draft_id);
        Ok(ActionOutcome::Committed)
    }

    /// Advances a draft's revision without changing its text.
    ///
    /// Binding an attachment is a change to the draft, so it takes a revision like any other.
    ///
    /// `open_limit` is how many open drafts the draft's owner may hold, `None` for an owner with no
    /// bound. A draft whose every file the agent took does not count, and a new binding makes it
    /// count again, so that binding is asked the bound as a create is, in the same transaction as
    /// the count. A binding to a draft that already counts, or that a prompt sent, changes no count
    /// and is not asked.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::SessionEnded`] when the session of the draft, or of the upload,
    /// has ended, [`TransferError::QuotaExceeded`] when the binding would bring a draft back into
    /// the count and the owner already holds `open_limit` open drafts, and
    /// [`TransferError::StoreUnavailable`] when the write fails.
    #[allow(clippy::too_many_arguments)]
    pub fn bind_attachment(
        &mut self,
        binding: &BindingRow,
        expected: DraftRevision,
        grant: Option<&GrantRow>,
        action: Option<&RetainedAction>,
        session_id: Option<SessionId>,
        submitted_at: Option<TimestampMs>,
        open_limit: Option<u64>,
    ) -> Result<Option<DraftRevision>> {
        let transaction = self.begin()?;
        if claim_action(&transaction, action)? == ActionOutcome::AlreadyPerformed {
            return Ok(None);
        }
        let Some(revision) = Self::bind_in(
            &transaction,
            binding,
            expected,
            grant,
            session_id,
            submitted_at,
            open_limit,
        )?
        else {
            return Ok(None);
        };
        transaction.commit().map_err(TransferError::store)?;
        Ok(Some(revision))
    }

    /// The writes of [`Store::bind_attachment`] inside the caller's transaction, which the caller
    /// commits. A claim of a paste makes them in the transaction that records the claim.
    #[allow(clippy::too_many_arguments)]
    fn bind_in(
        transaction: &Transaction<'_>,
        binding: &BindingRow,
        expected: DraftRevision,
        grant: Option<&GrantRow>,
        session_id: Option<SessionId>,
        submitted_at: Option<TimestampMs>,
        open_limit: Option<u64>,
    ) -> Result<Option<DraftRevision>> {
        refuse_ended_session(
            transaction,
            binding.draft_id,
            Some(binding.transfer_id),
            session_id,
        )?;
        if let Some(limit) = open_limit
            && draft_stopped_counting(transaction, binding.draft_id)?
        {
            let open = open_drafts_beside(transaction, binding.draft_id)?;
            if open >= limit {
                // As for a create, the refusal takes the action's claim back with the transaction.
                return Err(open_bound_refusal(open, limit));
            }
        }
        // An attachment uploaded without a session becomes that session's when it is bound to a
        // draft for one, in the same transaction as the binding. Recorded here rather than at
        // submission, so a second draft for another session finds the session already set and is
        // refused instead of quietly sharing the attachment.
        if let Some(session_id) = session_id {
            transaction
                .execute(
                    "UPDATE uploads SET session_id = ?2
                     WHERE transfer_id = ?1 AND session_id IS NULL",
                    params![
                        uuid_sql(binding.transfer_id.get()),
                        uuid_sql(session_id.get()),
                    ],
                )
                .map_err(TransferError::store)?;
        }
        // An attachment bound to a draft that was sent to a session is held by that session from
        // here, as the draft's other attachments are: the session's agent reads the draft when it
        // does, and what it finds there is kept for as long as the session is.
        if let Some(submitted_at) = submitted_at {
            let submitted = transaction
                .execute(
                    "UPDATE uploads SET submitted_at_ms = ?2
                     WHERE transfer_id = ?1 AND submitted_at_ms IS NULL",
                    params![
                        uuid_sql(binding.transfer_id.get()),
                        as_i64(submitted_at.get())
                    ],
                )
                .map_err(TransferError::store)?;
            if submitted == 1 {
                record_event(
                    transaction,
                    "upload.submitted",
                    &binding.transfer_id.to_string(),
                    submitted_at,
                )?;
            }
        }
        let next = next_revision(expected)?;
        let changed = transaction
            .execute(
                "UPDATE drafts SET revision = revision + 1, updated_at_ms = ?3
                 WHERE draft_id = ?1 AND revision = ?2",
                params![
                    uuid_sql(binding.draft_id.get()),
                    as_i64(expected.get()),
                    as_i64(binding.bound_at_ms.get()),
                ],
            )
            .map_err(TransferError::store)?;
        if changed == 0 {
            return Ok(None);
        }
        // An offer that is no longer being made has no use for the read grant its claim issued.
        if binding.state != InsertionState::Inserting
            && let Some(claim_grant) = binding.claim_grant
        {
            transaction
                .execute(
                    "UPDATE grants SET revoked = 1 WHERE grant_id = ?1",
                    params![uuid_sql(claim_grant.get())],
                )
                .map_err(TransferError::store)?;
        }
        if binding.state == InsertionState::Recorded {
            // Only Add creates a new binding, including when it moves a transfer to the end.
            transaction
                .execute(
                    "UPDATE grants SET revoked = 1
                       WHERE grant_id = (SELECT grant_id FROM draft_attachments
                                          WHERE draft_id = ?1 AND transfer_id = ?2)
                         AND grant_id IS NOT ?3",
                    params![
                        uuid_sql(binding.draft_id.get()),
                        uuid_sql(binding.transfer_id.get()),
                        binding.grant_id.map(|id| uuid_sql(id.get())),
                    ],
                )
                .map_err(TransferError::store)?;
            transaction
                .execute(
                    "INSERT OR REPLACE INTO draft_attachments
                     (draft_id, transfer_id, insertion_method, state, upstream_evidence,
                      failure_detail, grant_id, external_destination, bound_at_ms, ordinal,
                      claimed_by, claim_grant, binding_occurrence)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
                    params![
                        uuid_sql(binding.draft_id.get()),
                        uuid_sql(binding.transfer_id.get()),
                        binding.insertion_method.as_str(),
                        binding.state.as_str(),
                        binding.upstream_evidence,
                        binding.failure_detail,
                        binding.grant_id.map(|value| uuid_sql(value.get())),
                        binding.external_destination,
                        as_i64(binding.bound_at_ms.get()),
                        binding.ordinal,
                        binding.claimed_by,
                        binding.claim_grant.map(|value| uuid_sql(value.get())),
                        as_i64(next.get()),
                    ],
                )
                .map_err(TransferError::store)?;
        } else {
            // An insertion changes the state of this binding. It cannot replace it or
            // assign an occurrence to a row left by an older writer.
            let changed = transaction
                .execute(
                    "UPDATE draft_attachments SET state = ?4, upstream_evidence = ?5,
                     failure_detail = ?6, bound_at_ms = ?7, claimed_by = ?8, claim_grant = ?9
                  WHERE draft_id = ?1 AND transfer_id = ?2 AND ordinal = ?3
                    AND binding_occurrence IS ?10",
                    params![
                        uuid_sql(binding.draft_id.get()),
                        uuid_sql(binding.transfer_id.get()),
                        binding.ordinal,
                        binding.state.as_str(),
                        binding.upstream_evidence,
                        binding.failure_detail,
                        as_i64(binding.bound_at_ms.get()),
                        binding.claimed_by,
                        binding.claim_grant.map(|value| uuid_sql(value.get())),
                        binding.binding_occurrence.map(|value| as_i64(value.get())),
                    ],
                )
                .map_err(TransferError::store)?;
            if changed != 1 {
                return Err(TransferError::DraftConflict {
                    detail: "the attachment binding changed".to_owned(),
                });
            }
        }
        if let Some(grant) = grant {
            // The grant exists only if the binding it was issued for does. Committing it first
            // would leave a readable path behind a binding that never happened.
            transaction
                .execute(
                    "INSERT OR REPLACE INTO grants
                         (grant_id, environment_id, transfer_id, insertion_method, host_path,
                          expires_at_ms, revoked)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                    params![
                        uuid_sql(grant.grant_id.get()),
                        uuid_sql(grant.environment_id.get()),
                        uuid_sql(grant.transfer_id.get()),
                        grant.insertion_method.as_str(),
                        grant.host_path,
                        as_i64(grant.expires_at_ms.get()),
                        i64::from(grant.revoked),
                    ],
                )
                .map_err(TransferError::store)?;
        }
        record_event(
            transaction,
            &format!("draft.attachment.{}", binding.state.as_str()),
            &binding.draft_id.to_string(),
            binding.bound_at_ms,
        )?;
        Ok(Some(next))
    }

    /// Records `sessions` as ended and fails, in the same transaction, every insertion that no
    /// upstream evidence confirmed and that belongs to one of them: its draft targets the session
    /// or was sent to it, or its upload is the session's. Each draft that has one takes a
    /// revision. Returns how many bindings it failed.
    ///
    /// A failed binding carries no reason text: the session's end is the reason, and a reason is
    /// bytes added to a reply that may already be at its budget. The state word alone is shorter
    /// than the one it replaces, so a draft that could be read can still be read.
    ///
    /// From the moment the transaction commits, a binding or a prompt for a draft of an ended
    /// session is refused ([`TransferError::SessionEnded`]), so a binding that races the end is
    /// either failed here or refused: the store's one lock orders them.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the write fails, and writes nothing.
    pub fn end_sessions(
        &mut self,
        sessions: &std::collections::BTreeSet<SessionId>,
        at_ms: TimestampMs,
    ) -> Result<usize> {
        let transaction = self.begin()?;
        for session_id in sessions {
            transaction
                .execute(
                    "INSERT OR IGNORE INTO ended_sessions (session_id, ended_at_ms) VALUES (?1, ?2)",
                    params![uuid_sql(session_id.get()), as_i64(at_ms.get())],
                )
                .map_err(TransferError::store)?;
        }
        // The insertions no upstream evidence confirmed are few however many sessions have ended,
        // so they are read once and matched against the set here. A binding a worker was claiming
        // is among them: the worker that claimed it is gone, and nothing will report the offer.
        type Held = (
            Uuid,
            Uuid,
            Option<Uuid>,
            Option<Uuid>,
            Option<Uuid>,
            Option<Uuid>,
        );
        let held: Vec<Held> = {
            let mut statement = transaction
                .prepare(
                    "SELECT binding.draft_id, binding.transfer_id, draft.session_id,
                            prompt.session_id, upload.session_id, binding.claim_grant
                       FROM draft_attachments AS binding
                       JOIN drafts AS draft ON draft.draft_id = binding.draft_id
                       LEFT JOIN draft_prompts AS prompt ON prompt.draft_id = binding.draft_id
                       LEFT JOIN uploads AS upload ON upload.transfer_id = binding.transfer_id
                      WHERE binding.state IN ('recorded', 'inserting')",
                )
                .map_err(TransferError::store)?;
            let rows = statement
                .query_map([], |row| {
                    Ok((
                        uuid_column(row, 0)?,
                        uuid_column(row, 1)?,
                        optional_uuid(row, 2)?,
                        optional_uuid(row, 3)?,
                        optional_uuid(row, 4)?,
                        optional_uuid(row, 5)?,
                    ))
                })
                .map_err(TransferError::store)?;
            rows.collect::<std::result::Result<_, _>>()
                .map_err(TransferError::store)?
        };
        let mut failed = 0;
        let mut drafts: Vec<Uuid> = Vec::new();
        for (draft, transfer, targeted, sent, uploaded, claim_grant) in held {
            let ended = [targeted, sent, uploaded]
                .into_iter()
                .flatten()
                .any(|session| sessions.contains(&SessionId::new(session)));
            if !ended {
                continue;
            }
            let changed = transaction
                .execute(
                    "UPDATE draft_attachments
                        SET state = 'failed', failure_detail = NULL, bound_at_ms = ?3
                      WHERE draft_id = ?1 AND transfer_id = ?2
                        AND state IN ('recorded', 'inserting')",
                    params![uuid_sql(draft), uuid_sql(transfer), as_i64(at_ms.get())],
                )
                .map_err(TransferError::store)?;
            failed += changed;
            if changed > 0 {
                if let Some(grant) = claim_grant {
                    transaction
                        .execute(
                            "UPDATE grants SET revoked = 1 WHERE grant_id = ?1",
                            params![uuid_sql(grant)],
                        )
                        .map_err(TransferError::store)?;
                }
                if !drafts.contains(&draft) {
                    drafts.push(draft);
                }
            }
        }
        // A draft whose target is gone is orphaned: kept, unbound, for explicit retargeting. A draft
        // that was only sent to a session, or holds an upload of one, has its insertions failed above
        // and is not orphaned, because it never targeted it.
        let targeting: Vec<Uuid> = {
            let mut statement = transaction
                .prepare(
                    "SELECT draft_id, session_id FROM drafts
                      WHERE session_id IS NOT NULL AND state <> 'orphaned'",
                )
                .map_err(TransferError::store)?;
            let rows = statement
                .query_map([], |row| Ok((uuid_column(row, 0)?, uuid_column(row, 1)?)))
                .map_err(TransferError::store)?;
            let mut targeting = Vec::new();
            for row in rows {
                let (draft, session) = row.map_err(TransferError::store)?;
                if sessions.contains(&SessionId::new(session)) {
                    targeting.push(draft);
                }
            }
            targeting
        };
        for draft in &targeting {
            if !drafts.contains(draft) {
                drafts.push(*draft);
            }
        }
        for draft in drafts {
            let orphaned = targeting.contains(&draft);
            let current = transaction
                .query_row(
                    "SELECT revision FROM drafts WHERE draft_id = ?1",
                    params![uuid_sql(draft)],
                    |row| row.get::<_, i64>(0),
                )
                .map_err(TransferError::store)?;
            next_revision(DraftRevision::new(from_i64(current)))?;
            transaction
                .execute(
                    "UPDATE drafts SET revision = revision + 1, updated_at_ms = ?2,
                            state = CASE WHEN ?3 THEN 'orphaned' ELSE state END
                      WHERE draft_id = ?1",
                    params![uuid_sql(draft), as_i64(at_ms.get()), orphaned],
                )
                .map_err(TransferError::store)?;
            record_event(
                &transaction,
                if orphaned {
                    "draft.orphaned"
                } else {
                    "draft.attachment.failed"
                },
                &DraftId::new(draft).to_string(),
                at_ms,
            )?;
        }
        transaction.commit().map_err(TransferError::store)?;
        Ok(failed)
    }

    /// Returns every attachment bound to a draft, in binding order.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the read fails.
    pub fn bindings(&self, draft_id: DraftId) -> Result<Vec<BindingRow>> {
        let mut statement = self
            .connection
            .prepare(
                "SELECT draft_id, transfer_id, insertion_method, state, upstream_evidence,
                        failure_detail, grant_id, external_destination, bound_at_ms, ordinal,
                        claimed_by, claim_grant, binding_occurrence
                 FROM draft_attachments WHERE draft_id = ?1 ORDER BY ordinal",
            )
            .map_err(TransferError::store)?;
        let rows = statement
            .query_map(params![uuid_sql(draft_id.get())], |row| {
                Ok(BindingRow {
                    draft_id: DraftId::new(uuid_column(row, 0)?),
                    transfer_id: TransferId::new(uuid_column(row, 1)?),
                    insertion_method: text_column(row, 2, InsertionMethod::parse)?,
                    state: text_column(row, 3, InsertionState::parse)?,
                    upstream_evidence: row.get(4)?,
                    failure_detail: row.get(5)?,
                    grant_id: optional_uuid(row, 6)?.map(GrantId::new),
                    external_destination: row.get(7)?,
                    bound_at_ms: timestamp(row.get(8)?),
                    ordinal: row.get(9)?,
                    claimed_by: row.get(10)?,
                    claim_grant: optional_uuid(row, 11)?.map(GrantId::new),
                    binding_occurrence: occurrence(row.get(12)?),
                })
            })
            .map_err(TransferError::store)?;
        let mut bindings = Vec::new();
        for row in rows {
            bindings.push(row.map_err(TransferError::store)?);
        }
        Ok(bindings)
    }

    /// Records a narrow read grant.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the write fails.
    pub fn issue_grant(&self, row: &GrantRow) -> Result<()> {
        self.connection
            .execute(
                "INSERT OR REPLACE INTO grants
                     (grant_id, environment_id, transfer_id, insertion_method, host_path,
                      expires_at_ms, revoked)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    uuid_sql(row.grant_id.get()),
                    uuid_sql(row.environment_id.get()),
                    uuid_sql(row.transfer_id.get()),
                    row.insertion_method.as_str(),
                    row.host_path,
                    as_i64(row.expires_at_ms.get()),
                    i64::from(row.revoked),
                ],
            )
            .map_err(TransferError::store)?;
        Ok(())
    }

    /// Returns one read grant.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the read fails.
    pub fn grant(&self, grant_id: GrantId) -> Result<Option<GrantRow>> {
        self.connection
            .query_row(
                "SELECT grant_id, environment_id, transfer_id, insertion_method, host_path,
                        expires_at_ms, revoked
                 FROM grants WHERE grant_id = ?1",
                params![uuid_sql(grant_id.get())],
                |row| {
                    Ok(GrantRow {
                        grant_id: GrantId::new(uuid_column(row, 0)?),
                        environment_id: EnvironmentId::new(uuid_column(row, 1)?),
                        transfer_id: TransferId::new(uuid_column(row, 2)?),
                        insertion_method: text_column(row, 3, InsertionMethod::parse)?,
                        host_path: row.get(4)?,
                        expires_at_ms: timestamp(row.get(5)?),
                        revoked: row.get::<_, i64>(6)? != 0,
                    })
                },
            )
            .optional()
            .map_err(TransferError::store)
    }

    /// Revokes every grant over one attachment.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the write fails.
    pub fn revoke_grants_for(&self, transfer_id: TransferId) -> Result<()> {
        self.connection
            .execute(
                "UPDATE grants SET revoked = 1 WHERE transfer_id = ?1",
                params![uuid_sql(transfer_id.get())],
            )
            .map_err(TransferError::store)?;
        Ok(())
    }

    /// Whether the store at `path` holds a record of this actor's action, whatever the action did.
    ///
    /// It is asked through a connection of its own and takes nothing the service holds, so it
    /// waits for no work the service is doing. A store that is not there holds none.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the store cannot be read.
    pub fn holds_action(
        path: &std::path::Path,
        actor_id: &ActorId,
        action_id: Uuid,
    ) -> Result<bool> {
        kr_flush::release::holds_a_row(
            path,
            "SELECT 1 FROM actions WHERE actor_id = ?1 AND action_id = ?2",
            params![actor_id.as_str(), uuid_sql(action_id)],
        )
        .map_err(TransferError::store)
    }

    /// Returns a retained mutation result, when the same actor performed the same action before.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the read fails.
    pub fn retained_action(
        &self,
        actor_id: &ActorId,
        action_id: Uuid,
    ) -> Result<Option<ActionRecord>> {
        self.connection
            .query_row(
                "SELECT method, payload_digest, result, error_code, error_detail, recorded_at_ms
                 FROM actions WHERE actor_id = ?1 AND action_id = ?2",
                params![actor_id.as_str(), uuid_sql(action_id)],
                |row| {
                    Ok(ActionRecord {
                        method: row.get(0)?,
                        payload_digest: digest_column(row, 1)?,
                        result: row.get(2)?,
                        error_code: row.get(3)?,
                        error_detail: row.get(4)?,
                        recorded_at_ms: timestamp(row.get(5)?),
                    })
                },
            )
            .optional()
            .map_err(TransferError::store)
    }

    /// Retains one mutation result.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the write fails.
    pub fn record_action(
        &self,
        actor_id: &ActorId,
        action_id: Uuid,
        record: &ActionRecord,
    ) -> Result<bool> {
        // The first outcome recorded for an identifier is the one that stands. A later call with
        // the same identifier must not replace it, because the caller that is retrying is entitled
        // to the answer its action actually produced. The return says which call this was: true
        // when this outcome is the retained one, false when one was already there.
        let changed = self
            .connection
            .execute(
                "INSERT INTO actions
                     (actor_id, action_id, method, payload_digest, result, error_code,
                      error_detail, recorded_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                 ON CONFLICT (actor_id, action_id) DO NOTHING",
                params![
                    actor_id.as_str(),
                    uuid_sql(action_id),
                    record.method,
                    record.payload_digest.as_bytes().as_slice(),
                    record.result,
                    record.error_code,
                    record.error_detail,
                    as_i64(record.recorded_at_ms.get()),
                ],
            )
            .map_err(TransferError::store)?;
        Ok(changed == 1)
    }

    /// Returns every claim that has neither a result nor a failure recorded.
    ///
    /// These are two-commit effects that were interrupted between their commits. Each names the
    /// transfer it acts on, which is what makes it resolvable from that transfer's state.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the read fails.
    pub fn unfinished_claims(&self) -> Result<Vec<OpenClaim>> {
        let mut statement = self
            .connection
            .prepare(
                "SELECT actor_id, action_id, method, payload_digest, subject FROM actions
                 WHERE result IS NULL AND error_code IS NULL",
            )
            .map_err(TransferError::store)?;
        let rows = statement
            .query_map([], |row| {
                Ok(OpenClaim {
                    actor_id: ActorId::new(row.get::<_, String>(0)?).unwrap_or_else(|_| {
                        ActorId::new("local").expect("a valid fallback principal")
                    }),
                    action_id: uuid_column(row, 1)?,
                    method: row.get(2)?,
                    payload_digest: digest_column(row, 3)?,
                    transfer: optional_uuid(row, 4)?.map(TransferId::new),
                })
            })
            .map_err(TransferError::store)?;
        let mut claims = Vec::new();
        for row in rows {
            claims.push(row.map_err(TransferError::store)?);
        }
        Ok(claims)
    }

    /// Fills in the result of an action that was claimed without one.
    ///
    /// The claim happens in the transaction that makes the effect durable; for a two-commit effect
    /// the result exists only after the second. Nothing replaces a result that is already there.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the write fails.
    pub fn complete_action(
        &self,
        actor_id: &ActorId,
        action_id: Uuid,
        method: &str,
        payload_digest: Digest256,
        result: &[u8],
    ) -> Result<bool> {
        // The method and the payload are part of the condition, not just the identifier. An
        // identifier can be claimed by a different request between a caller reading the record and
        // completing it, and that claim's result is not this caller's to write.
        let changed = self
            .connection
            .execute(
                "UPDATE actions SET result = ?5
                 WHERE actor_id = ?1 AND action_id = ?2 AND method = ?3 AND payload_digest = ?4
                   AND result IS NULL AND error_code IS NULL",
                params![
                    actor_id.as_str(),
                    uuid_sql(action_id),
                    method,
                    payload_digest.as_bytes().as_slice(),
                    result,
                ],
            )
            .map_err(TransferError::store)?;
        Ok(changed == 1)
    }

    /// Records the failure of an action that was claimed and never finished.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the write fails.
    pub fn fail_action(
        &self,
        actor_id: &ActorId,
        action_id: Uuid,
        method: &str,
        payload_digest: Digest256,
        code: &str,
        detail: &str,
    ) -> Result<bool> {
        // The method and the payload are part of the condition here for the same reason they are
        // part of completing one: an identifier can be claimed by a different request between a
        // caller reading the record and writing to it, and that claim's answer is not this
        // caller's to write.
        let changed = self
            .connection
            .execute(
                "UPDATE actions SET error_code = ?5, error_detail = ?6
                 WHERE actor_id = ?1 AND action_id = ?2 AND method = ?3 AND payload_digest = ?4
                   AND result IS NULL AND error_code IS NULL",
                params![
                    actor_id.as_str(),
                    uuid_sql(action_id),
                    method,
                    payload_digest.as_bytes().as_slice(),
                    code,
                    detail,
                ],
            )
            .map_err(TransferError::store)?;
        Ok(changed == 1)
    }

    /// Removes de-duplication records older than the protocol's retention.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the write fails.
    pub fn forget_actions_before(&self, at_ms: TimestampMs) -> Result<usize> {
        let actions = self
            .connection
            .execute(
                "DELETE FROM actions WHERE recorded_at_ms < ?1",
                params![as_i64(at_ms.get())],
            )
            .map_err(TransferError::store)?;
        // The record of a paste answers a repeat of its action for as long as the actions do.
        let pastes = self
            .connection
            .execute(
                "DELETE FROM paste_settlements WHERE recorded_at_ms < ?1",
                params![as_i64(at_ms.get())],
            )
            .map_err(TransferError::store)?;
        Ok(actions + pastes)
    }

    /// Returns whether any de-duplication record was written before `at_ms`.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the read fails.
    pub fn has_actions_before(&self, at_ms: TimestampMs) -> Result<bool> {
        self.connection
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM actions WHERE recorded_at_ms < ?1)
                     OR EXISTS (SELECT 1 FROM paste_settlements WHERE recorded_at_ms < ?1)",
                params![as_i64(at_ms.get())],
                |row| row.get(0),
            )
            .map_err(TransferError::store)
    }

    /// Returns outbox rows after a cursor, oldest first.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the read fails.
    pub fn events_after(&self, sequence: u64, limit: u32) -> Result<Vec<EventRow>> {
        let mut statement = self
            .connection
            .prepare(
                "SELECT sequence, kind, subject, recorded_at_ms FROM events
                 WHERE sequence > ?1 ORDER BY sequence LIMIT ?2",
            )
            .map_err(TransferError::store)?;
        let rows = statement
            .query_map(params![as_i64(sequence), i64::from(limit)], |row| {
                Ok(EventRow {
                    sequence: from_i64(row.get(0)?),
                    kind: row.get(1)?,
                    subject: row.get(2)?,
                    recorded_at_ms: timestamp(row.get(3)?),
                })
            })
            .map_err(TransferError::store)?;
        let mut events = Vec::new();
        for row in rows {
            events.push(row.map_err(TransferError::store)?);
        }
        Ok(events)
    }

    /// Returns a consumer's recorded position.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::StoreUnavailable`] when the read fails.
    pub fn cursor(&self, consumer: &str) -> Result<u64> {
        let sequence: Option<i64> = self
            .connection
            .query_row(
                "SELECT sequence FROM cursors WHERE consumer = ?1",
                params![consumer],
                |row| row.get(0),
            )
            .optional()
            .map_err(TransferError::store)?;
        Ok(sequence.map(from_i64).unwrap_or_default())
    }

    fn begin(&mut self) -> Result<Transaction<'_>> {
        self.connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(TransferError::store)
    }
}

// Read only the fields a person needs to review. The left join keeps every binding in the
// comparison. Missing metadata fails the read instead of silently shortening the list.
fn review_draft(
    transaction: &Transaction<'_>,
    actor: &ActorId,
    draft_id: DraftId,
) -> Result<DraftReadResult> {
    let draft = uuid_sql(draft_id.get());
    let mut result = transaction
        .query_row(
            "SELECT environment_id, session_id, application_instance_id, state, revision
           FROM drafts WHERE draft_id = ?1 AND actor_id = ?2",
            params![draft, actor.as_str()],
            |row| {
                Ok(DraftReadResult {
                    draft_id,
                    environment_id: EnvironmentId::new(uuid_column(row, 0)?),
                    session_id: kr_protocol::scalars::Nullable(
                        optional_uuid(row, 1)?.map(SessionId::new),
                    ),
                    application_instance_id: kr_protocol::scalars::Nullable(
                        optional_uuid(row, 2)?.map(ApplicationInstanceId::new),
                    ),
                    state: text_column(row, 3, DraftState::parse)?,
                    revision: DraftRevision::new(from_i64(row.get(4)?)),
                    files: Vec::new(),
                })
            },
        )
        .optional()
        .map_err(TransferError::store)?
        .ok_or_else(|| TransferError::UnknownDraft {
            draft: draft_id.to_string(),
        })?;
    let mut statement = transaction
        .prepare(
            "SELECT binding.transfer_id, upload.original_file_name, upload.declared_byte_len
           FROM draft_attachments AS binding
           LEFT JOIN uploads AS upload ON upload.transfer_id = binding.transfer_id
                AND upload.actor_id = ?2 AND upload.environment_id = ?3
          WHERE binding.draft_id = ?1 ORDER BY binding.ordinal",
        )
        .map_err(TransferError::store)?;
    let files = statement
        .query_map(
            params![draft, actor.as_str(), uuid_sql(result.environment_id.get())],
            |row| {
                Ok(DraftReadFile {
                    transfer_id: TransferId::new(uuid_column(row, 0)?),
                    original_file_name: row.get(1)?,
                    byte_len: U64::new(from_i64(row.get(2)?)),
                })
            },
        )
        .map_err(TransferError::store)?;
    result.files = files
        .collect::<std::result::Result<_, _>>()
        .map_err(TransferError::store)?;
    Ok(result)
}

// SQLite promotes an overflowing INTEGER addition to REAL. Refuse before that can happen.
pub(crate) fn next_revision(current: DraftRevision) -> Result<DraftRevision> {
    if current.get() == 0 || current.get() >= i64::MAX as u64 {
        return Err(TransferError::DraftConflict {
            detail: "the draft revision cannot advance".to_owned(),
        });
    }
    Ok(DraftRevision::new(current.get() + 1))
}

fn occurrence(value: Option<i64>) -> Option<DraftRevision> {
    value
        .filter(|n| *n > 1)
        .map(|n| DraftRevision::new(from_i64(n)))
}

/// Writes an action's row inside the caller's transaction.
///
/// `ON CONFLICT DO NOTHING` is what makes this a claim: the first commit wins, and a second
/// transaction carrying the same identifier finds nothing to do and changes no state either. Two
/// callers racing the same action therefore produce one mutation and one retained result.
fn claim_action(
    transaction: &Transaction<'_>,
    action: Option<&RetainedAction>,
) -> Result<ActionOutcome> {
    let Some(action) = action else {
        return Ok(ActionOutcome::Committed);
    };
    let changed = transaction
        .execute(
            "INSERT INTO actions
                 (actor_id, action_id, method, payload_digest, subject, result, error_code,
                  error_detail, recorded_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?7, ?5, ?8, ?9, ?6)
             ON CONFLICT (actor_id, action_id) DO NOTHING",
            params![
                action.actor_id.as_str(),
                uuid_sql(action.action_id),
                action.method,
                action.payload_digest.as_bytes().as_slice(),
                action.result,
                as_i64(action.recorded_at_ms.get()),
                action.subject.map(|subject| uuid_sql(subject.get())),
                action.failure.as_ref().map(|failure| failure.code.as_str()),
                action
                    .failure
                    .as_ref()
                    .map(|failure| failure.detail.as_str()),
            ],
        )
        .map_err(TransferError::store)?;
    if changed == 0 {
        Ok(ActionOutcome::AlreadyPerformed)
    } else {
        Ok(ActionOutcome::Committed)
    }
}

/// Refuses a write for a draft whose session has ended, whether the draft targets it, was sent to
/// it or holds an upload that belongs to it, or for a session the write is about to bind.
fn refuse_ended_session(
    transaction: &Transaction<'_>,
    draft_id: DraftId,
    transfer_id: Option<TransferId>,
    also: Option<SessionId>,
) -> Result<()> {
    if session_has_ended(transaction, draft_id, transfer_id, also)? {
        Err(TransferError::SessionEnded)
    } else {
        Ok(())
    }
}

/// The drafts a prompt has not sent and whose target session has not ended. A sent draft belongs
/// to its session from then on, and a draft whose target ended is orphaned in the same transaction
/// that records the end.
const DRAFT_IS_LIVE: &str = "drafts.state <> 'orphaned'
     AND NOT EXISTS (SELECT 1 FROM draft_prompts
                      WHERE draft_prompts.draft_id = drafts.draft_id)";

/// The drafts whose every binding is `accepted_by_agent` (there is at least one): nothing in them
/// is left to offer or retry. A binding `inserting` or `unknown` may still be reported on, and its
/// draft is not spent.
const DRAFT_IS_SPENT: &str = "(EXISTS (SELECT 1 FROM draft_attachments
                         WHERE draft_attachments.draft_id = drafts.draft_id)
      AND NOT EXISTS (SELECT 1 FROM draft_attachments
                       WHERE draft_attachments.draft_id = drafts.draft_id
                         AND draft_attachments.state <> 'accepted_by_agent'))";

/// How many drafts an actor holds open: the live drafts that are not spent. A spent draft takes no
/// place, since none of its files can be offered again; a new binding makes it count again, and
/// [`Store::bind_attachment`] asks the bound for it.
fn open_drafts(connection: &Connection, actor_id: &ActorId) -> Result<u64> {
    let open: i64 = connection
        .query_row(
            &format!(
                "SELECT COUNT(*) FROM drafts
                  WHERE actor_id = ?1 AND {DRAFT_IS_LIVE} AND NOT {DRAFT_IS_SPENT}"
            ),
            params![actor_id.as_str()],
            |row| row.get(0),
        )
        .map_err(TransferError::store)?;
    Ok(from_i64(open))
}

/// How many drafts the owner of `draft_id` holds open, counted as [`open_drafts`] counts them.
fn open_drafts_beside(connection: &Connection, draft_id: DraftId) -> Result<u64> {
    let open: i64 = connection
        .query_row(
            &format!(
                "SELECT COUNT(*) FROM drafts
                  WHERE actor_id = (SELECT actor_id FROM drafts WHERE draft_id = ?1)
                    AND {DRAFT_IS_LIVE} AND NOT {DRAFT_IS_SPENT}"
            ),
            params![uuid_sql(draft_id.get())],
            |row| row.get(0),
        )
        .map_err(TransferError::store)?;
    Ok(from_i64(open))
}

/// Whether a draft is one that takes no place against the bound because the agent took every file
/// bound to it, and no prompt has sent it and its session has not ended: a binding made to it now
/// would make it count.
fn draft_stopped_counting(connection: &Connection, draft_id: DraftId) -> Result<bool> {
    connection
        .query_row(
            &format!(
                "SELECT EXISTS (SELECT 1 FROM drafts
                                 WHERE draft_id = ?1 AND {DRAFT_IS_LIVE} AND {DRAFT_IS_SPENT})"
            ),
            params![uuid_sql(draft_id.get())],
            |row| row.get(0),
        )
        .map_err(TransferError::store)
}

/// The refusal for a device that already holds the bound of open drafts, in words that name the
/// bound and the ways a place is freed.
fn open_bound_refusal(open: u64, limit: u64) -> TransferError {
    TransferError::QuotaExceeded {
        detail: format!(
            "this device holds {open} of the {limit} drafts it may keep open: end a draft it no \
             longer uses (draft.discard); a draft also stops counting when a prompt sends it, when \
             the agent has taken all its files, or when its session ends"
        ),
    }
}

/// Whether a session a draft targets, was sent to, or whose upload it holds has ended.
fn session_has_ended(
    connection: &Connection,
    draft_id: DraftId,
    transfer_id: Option<TransferId>,
    also: Option<SessionId>,
) -> Result<bool> {
    connection
        .query_row(
            "SELECT EXISTS (
                 SELECT 1 FROM ended_sessions
                  WHERE session_id IN (
                        SELECT session_id FROM drafts
                         WHERE draft_id = ?1 AND session_id IS NOT NULL
                        UNION
                        SELECT session_id FROM draft_prompts WHERE draft_id = ?1
                        UNION
                        SELECT session_id FROM uploads
                         WHERE transfer_id = ?2 AND session_id IS NOT NULL
                        UNION
                        SELECT ?3 WHERE ?3 IS NOT NULL))",
            params![
                uuid_sql(draft_id.get()),
                transfer_id.map(|transfer| uuid_sql(transfer.get())),
                also.map(|session| uuid_sql(session.get()))
            ],
            |row| row.get(0),
        )
        .map_err(TransferError::store)
}

/// Moves a row that is still reserving or open to a closed state, in the caller's transaction, and
/// returns how many rows it closed: one, or none where the row was closed already, was not open,
/// or, with `only_if_ended`, had not ended its life on both clocks at that reading.
///
/// A closed row of an offered file loses its content digest and its chunk digests in the same
/// statement that closes it: the row stays, and nothing of the content stays with it. The charge
/// stays until the payload is gone.
fn close_row(
    transaction: &Transaction<'_>,
    transfer_id: TransferId,
    state: SnapshotState,
    reason: Option<&str>,
    only_if_ended: Option<&Reading>,
) -> Result<usize> {
    if let Some(now) = only_if_ended {
        let Some(row) = snapshot_in(transaction, transfer_id)? else {
            return Ok(0);
        };
        if row.state != SnapshotState::Open || !row.life_ended(now) {
            return Ok(0);
        }
    }
    let changed = transaction
        .execute(
            "UPDATE snapshots
             SET state = ?2, failure_reason = ?3, cleanup_pending = 1,
                 content_digest = CASE WHEN offer_id IS NULL THEN content_digest
                                       ELSE zeroblob(32) END
             WHERE transfer_id = ?1 AND state IN ('reserving', 'open')",
            params![uuid_sql(transfer_id.get()), state.as_str(), reason],
        )
        .map_err(TransferError::store)?;
    if changed > 0 {
        transaction
            .execute(
                "DELETE FROM snapshot_chunks
                 WHERE transfer_id = ?1
                   AND EXISTS (SELECT 1 FROM snapshots
                               WHERE transfer_id = ?1 AND offer_id IS NOT NULL)",
                params![uuid_sql(transfer_id.get())],
            )
            .map_err(TransferError::store)?;
    }
    Ok(changed)
}

/// Records the idle life of an offered file's snapshot on both clocks.
fn write_life(
    transaction: &Transaction<'_>,
    transfer_id: TransferId,
    life: RenewedLife,
) -> Result<()> {
    transaction
        .execute(
            "UPDATE snapshots SET expires_at_ms = ?2, expires_boot_ms = ?3 WHERE transfer_id = ?1",
            params![
                uuid_sql(transfer_id.get()),
                as_i64(life.expires_at_ms.get()),
                as_i64(life.expires_boot_ms),
            ],
        )
        .map_err(TransferError::store)?;
    Ok(())
}

/// Records that a closed snapshot's payload is gone, which releases its reservation.
fn release_payload_row(connection: &Connection, transfer_id: TransferId) -> Result<()> {
    connection
        .execute(
            "UPDATE snapshots SET reserved_byte_len = 0, cleanup_pending = 0
             WHERE transfer_id = ?1",
            params![uuid_sql(transfer_id.get())],
        )
        .map_err(TransferError::store)?;
    Ok(())
}

/// Reads the environment's configured limits on `connection`.
fn limits_in(connection: &Connection, environment_id: EnvironmentId) -> Result<Limits> {
    connection
        .query_row(
            "SELECT max_file_len, max_staged_len, max_concurrent
             FROM environment WHERE environment_id = ?1",
            params![uuid_sql(environment_id.get())],
            |row| {
                Ok(Limits {
                    max_file_len: from_i64(row.get(0)?),
                    max_staged_len: from_i64(row.get(1)?),
                    max_concurrent_transfers: from_i64(row.get(2)?),
                })
            },
        )
        .optional()
        .map_err(TransferError::store)
        .map(Option::unwrap_or_default)
}

/// Counts the bytes this environment has staged, on `connection`.
fn staged_bytes_in(connection: &Connection) -> Result<u64> {
    let uploads: i64 = connection
        .query_row(
            // The charge follows the file, not the state: a closed upload whose payload is
            // still on disk is still spending this environment's bytes.
            "SELECT COALESCE(SUM(reserved_byte_len), 0) FROM uploads
             WHERE state IN ('receiving', 'publishing', 'published')
                OR cleanup_pending = 1",
            [],
            |row| row.get(0),
        )
        .map_err(TransferError::store)?;
    let snapshots: i64 = connection
        .query_row(
            "SELECT COALESCE(SUM(reserved_byte_len), 0) FROM snapshots
             WHERE state IN ('reserving', 'open') OR cleanup_pending = 1",
            [],
            |row| row.get(0),
        )
        .map_err(TransferError::store)?;
    Ok(from_i64(uploads).saturating_add(from_i64(snapshots)))
}

/// Counts the transfers one principal holds open, on `connection`.
fn open_transfers_in(connection: &Connection, actor_id: &ActorId) -> Result<u64> {
    let count = |sql: &str| -> Result<u64> {
        connection
            .query_row(sql, params![actor_id.as_str()], |row| row.get::<_, i64>(0))
            .map(from_i64)
            .map_err(TransferError::store)
    };
    let uploads = count(
        "SELECT COUNT(*) FROM uploads
         WHERE state IN ('receiving', 'publishing') AND actor_id = ?1",
    )?;
    let snapshots = count(
        "SELECT COUNT(*) FROM snapshots
         WHERE state IN ('reserving', 'open') AND actor_id = ?1",
    )?;
    Ok(uploads.saturating_add(snapshots))
}

/// The schema version the journal at `path` records, or `None` for a journal that is not there or
/// records none. Nothing is created or changed.
fn version_recorded_in(path: &std::path::Path) -> Result<Option<i64>> {
    if !path.exists() {
        return Ok(None);
    }
    let connection = kr_flush::release::open_connection(path, None)
        .map_err(|error| TransferError::store(kr_flush::release::describe(&error)))?;
    let recorded_anywhere: bool = connection
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM sqlite_master
                             WHERE type = 'table' AND name = 'schema_version')",
            [],
            |row| row.get(0),
        )
        .map_err(TransferError::store)?;
    if !recorded_anywhere {
        return Ok(None);
    }
    connection
        .query_row("SELECT version FROM schema_version", [], |row| row.get(0))
        .optional()
        .map_err(TransferError::store)
}

fn record_event(
    transaction: &Transaction<'_>,
    kind: &str,
    subject: &str,
    at_ms: TimestampMs,
) -> Result<()> {
    transaction
        .execute(
            "INSERT INTO events (kind, subject, recorded_at_ms) VALUES (?1, ?2, ?3)",
            params![kind, subject, as_i64(at_ms.get())],
        )
        .map_err(TransferError::store)?;
    Ok(())
}

type RowResult<T> = std::result::Result<Result<T>, rusqlite::Error>;

fn read_upload(row: &rusqlite::Row<'_>) -> RowResult<UploadRow> {
    let state = match UploadState::parse(&row.get::<_, String>(10)?) {
        Some(state) => state,
        None => {
            return Ok(Err(TransferError::store(
                "an upload row holds a state this build does not read",
            )));
        }
    };
    Ok(Ok(UploadRow {
        transfer_id: TransferId::new(uuid_column(row, 0)?),
        environment_id: EnvironmentId::new(uuid_column(row, 1)?),
        session_id: optional_uuid(row, 2)?.map(SessionId::new),
        device_id: optional_uuid(row, 3)?.map(DeviceId::new),
        actor_id: match ActorId::new(row.get::<_, String>(4)?) {
            Ok(actor) => actor,
            Err(_) => {
                return Ok(Err(TransferError::store(
                    "an upload row holds a principal this build does not read",
                )));
            }
        },
        declared_byte_len: from_i64(row.get(5)?),
        declared_digest: digest_column(row, 6)?,
        declared_media_type: row.get(7)?,
        original_file_name: row.get(8)?,
        stored_name: row.get(9)?,
        state,
        invalid_reason: row.get(11)?,
        reserved_byte_len: from_i64(row.get(12)?),
        content_digest: optional_digest(row, 13)?,
        payload_identity: row
            .get::<_, Option<i64>>(14)?
            .zip(row.get::<_, Option<i64>>(15)?)
            .map(|(device, file_id)| ObjectIdentity {
                device: identity_from_sql(device),
                file_id: identity_from_sql(file_id),
            }),
        cleanup_pending: row.get::<_, i64>(16)? != 0,
        preview: row.get(17)?,
        preview_unavailable: row.get(18)?,
        created_at_ms: timestamp(row.get(19)?),
        expires_at_ms: timestamp(row.get(20)?),
        published_at_ms: row.get::<_, Option<i64>>(21)?.map(timestamp),
        submitted_at_ms: row.get::<_, Option<i64>>(22)?.map(timestamp),
    }))
}

fn read_snapshot(row: &rusqlite::Row<'_>) -> RowResult<SnapshotRow> {
    let immutability = match DownloadImmutability::parse(&row.get::<_, String>(6)?) {
        Some(value) => value,
        None => {
            return Ok(Err(TransferError::store(
                "a snapshot row holds an immutability this build does not read",
            )));
        }
    };
    let state = match SnapshotState::parse(&row.get::<_, String>(12)?) {
        Some(state) => state,
        None => {
            return Ok(Err(TransferError::store(
                "a snapshot row holds a state this build does not read",
            )));
        }
    };
    let device: Option<i64> = row.get(15)?;
    let file_id: Option<i64> = row.get(16)?;
    Ok(Ok(SnapshotRow {
        transfer_id: TransferId::new(uuid_column(row, 0)?),
        environment_id: EnvironmentId::new(uuid_column(row, 1)?),
        actor_id: match ActorId::new(row.get::<_, String>(2)?) {
            Ok(actor) => actor,
            Err(_) => {
                return Ok(Err(TransferError::store(
                    "a snapshot row holds a principal this build does not read",
                )));
            }
        },
        device_id: optional_uuid(row, 3)?.map(DeviceId::new),
        scope_id: optional_uuid(row, 4)?.map(GrantId::new),
        source_transfer_id: optional_uuid(row, 5)?.map(TransferId::new),
        immutability,
        source_label: row.get(7)?,
        stored_name: row.get(8)?,
        byte_len: from_i64(row.get(9)?),
        content_digest: digest_column(row, 10)?,
        reserved_byte_len: from_i64(row.get(11)?),
        state,
        cleanup_pending: row.get::<_, i64>(13)? != 0,
        failure_reason: row.get(14)?,
        source_identity: device.zip(file_id).map(|(device, file_id)| ObjectIdentity {
            device: identity_from_sql(device),
            file_id: identity_from_sql(file_id),
        }),
        source_modified_ms: row.get(17)?,
        created_at_ms: timestamp(row.get(18)?),
        expires_at_ms: timestamp(row.get(19)?),
        offer: match read_offer(row)? {
            Ok(offer) => offer,
            Err(error) => return Ok(Err(error)),
        },
    }))
}

/// The columns of a snapshot row, in the order [`read_snapshot`] reads them.
const SNAPSHOT_COLUMNS: &str = "transfer_id, environment_id, actor_id, device_id, scope_id,
     source_transfer_id, immutability, source_label, stored_name, byte_len, content_digest,
     reserved_byte_len, state, cleanup_pending, failure_reason, source_device, source_file_id,
     source_modified_ms, created_at_ms, expires_at_ms, session_id, offer_id, question_id,
     boot_epoch, expires_boot_ms, ceiling_at_ms, ceiling_boot_ms, cancelled_at_ms";

/// Reads one snapshot on `connection`, which may be the connection of an open transaction.
fn snapshot_in(connection: &Connection, transfer_id: TransferId) -> Result<Option<SnapshotRow>> {
    connection
        .query_row(
            &format!("SELECT {SNAPSHOT_COLUMNS} FROM snapshots WHERE transfer_id = ?1"),
            params![uuid_sql(transfer_id.get())],
            read_snapshot,
        )
        .optional()
        .map_err(TransferError::store)?
        .transpose()
}

/// Reads every snapshot that `condition` selects, on `connection`.
fn snapshots_where(
    connection: &Connection,
    condition: &str,
    parameters: impl rusqlite::Params,
) -> Result<Vec<SnapshotRow>> {
    let mut statement = connection
        .prepare(&format!(
            "SELECT {SNAPSHOT_COLUMNS} FROM snapshots WHERE {condition}"
        ))
        .map_err(TransferError::store)?;
    let rows = statement
        .query_map(parameters, read_snapshot)
        .map_err(TransferError::store)?;
    let mut found = Vec::new();
    for row in rows {
        found.push(row.map_err(TransferError::store)??);
    }
    Ok(found)
}

/// Writes a new snapshot's row inside the caller's transaction, and says what SQLite said.
fn write_snapshot_row(transaction: &Transaction<'_>, row: &SnapshotRow) -> rusqlite::Result<usize> {
    let offer = row.offer.as_ref();
    let boot = offer.and_then(|offer| offer.boot.as_ref());
    transaction.execute(
        "INSERT INTO snapshots
                 (transfer_id, environment_id, actor_id, device_id, scope_id,
                  source_transfer_id, immutability, source_label, stored_name, byte_len,
                  content_digest, reserved_byte_len, state, cleanup_pending, failure_reason,
                  source_device, source_file_id, source_modified_ms, created_at_ms,
                  expires_at_ms, session_id, offer_id, question_id, boot_epoch,
                  expires_boot_ms, ceiling_at_ms, ceiling_boot_ms, cancelled_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, NULL, ?15,
                     ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26, ?27)",
        params![
            uuid_sql(row.transfer_id.get()),
            uuid_sql(row.environment_id.get()),
            row.actor_id.as_str(),
            row.device_id.map(|value| uuid_sql(value.get())),
            row.scope_id.map(|value| uuid_sql(value.get())),
            row.source_transfer_id.map(|value| uuid_sql(value.get())),
            row.immutability.as_str(),
            row.source_label,
            row.stored_name,
            as_i64(row.byte_len),
            row.content_digest.as_bytes().as_slice(),
            as_i64(row.reserved_byte_len),
            row.state.as_str(),
            i64::from(row.cleanup_pending),
            row.source_identity
                .map(|identity| identity_sql(identity.device)),
            row.source_identity
                .map(|identity| identity_sql(identity.file_id)),
            row.source_modified_ms,
            as_i64(row.created_at_ms.get()),
            as_i64(row.expires_at_ms.get()),
            offer.map(|offer| uuid_sql(offer.session_id.get())),
            offer.map(|offer| uuid_sql(offer.offer_id.get())),
            offer.map(|offer| uuid_sql(offer.question_id.get())),
            boot.map(|life| identity_sql(life.epoch.get())),
            boot.map(|life| as_i64(life.expires_ms)),
            offer.map(|offer| as_i64(offer.ceiling_at_ms.get())),
            boot.map(|life| as_i64(life.ceiling_ms)),
            offer.and_then(|offer| offer.cancelled_at_ms.map(|at| as_i64(at.get()))),
        ],
    )
}

/// Reads the columns of an offered file's snapshot, which are all empty for any other snapshot.
fn read_offer(row: &rusqlite::Row<'_>) -> RowResult<Option<OfferRow>> {
    let Some(offer_id) = optional_uuid(row, 21)? else {
        return Ok(Ok(None));
    };
    let session = optional_uuid(row, 20)?;
    let question = optional_uuid(row, 22)?;
    let ceiling: Option<i64> = row.get(25)?;
    let (Some(session), Some(question), Some(ceiling)) = (session, question, ceiling) else {
        return Ok(Err(TransferError::store(
            "a snapshot row of an offer holds no session, question or ceiling",
        )));
    };
    let epoch: Option<i64> = row.get(23)?;
    let expires: Option<i64> = row.get(24)?;
    let boot_ceiling: Option<i64> = row.get(26)?;
    let boot = match (epoch, expires, boot_ceiling) {
        (Some(epoch), Some(expires), Some(ceiling)) => Some(BootLife {
            epoch: BootEpoch::new(identity_from_sql(epoch)),
            expires_ms: from_i64(expires),
            ceiling_ms: from_i64(ceiling),
        }),
        _ => None,
    };
    Ok(Ok(Some(OfferRow {
        session_id: SessionId::new(session),
        offer_id: OfferId::new(offer_id),
        question_id: QuestionId::new(question),
        ceiling_at_ms: timestamp(ceiling),
        boot,
        cancelled_at_ms: row.get::<_, Option<i64>>(27)?.map(timestamp),
    })))
}

fn read_chunk(row: &rusqlite::Row<'_>) -> RowResult<ChunkDescriptor> {
    Ok(Ok(ChunkDescriptor {
        index: U64::new(from_i64(row.get(0)?)),
        byte_len: U64::new(from_i64(row.get(1)?)),
        digest: digest_column(row, 2)?,
    }))
}

fn text_column<T>(
    row: &rusqlite::Row<'_>,
    index: usize,
    parse: impl Fn(&str) -> Option<T>,
) -> std::result::Result<T, rusqlite::Error> {
    let text: String = row.get(index)?;
    parse(&text).ok_or_else(|| {
        rusqlite::Error::FromSqlConversionFailure(
            index,
            rusqlite::types::Type::Text,
            Box::new(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("{text} is not a value this build reads"),
            )),
        )
    })
}

fn actor_column(
    row: &rusqlite::Row<'_>,
    index: usize,
) -> std::result::Result<ActorId, rusqlite::Error> {
    let text: String = row.get(index)?;
    ActorId::new(text).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(
            index,
            rusqlite::types::Type::Text,
            Box::new(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                error.to_string(),
            )),
        )
    })
}

/// The sessions noted as ones whose agents may have been sent a prompt that names a draft without
/// this host being told. A journal that holds none has no table for them.
fn noted_sessions(connection: &Connection) -> Result<std::collections::BTreeSet<SessionId>> {
    let present: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master
             WHERE type = 'table' AND name = 'unseen_prompt_sessions'",
            [],
            |row| row.get(0),
        )
        .map_err(TransferError::store)?;
    if present == 0 {
        return Ok(std::collections::BTreeSet::new());
    }
    let mut statement = connection
        .prepare("SELECT session_id FROM unseen_prompt_sessions")
        .map_err(TransferError::store)?;
    let rows = statement
        .query_map([], |row| uuid_column(row, 0))
        .map_err(TransferError::store)?;
    rows.map(|row| row.map(SessionId::new).map_err(TransferError::store))
        .collect()
}

/// Those of `unseen` that an attachment belongs to, or that a draft holding the attachment names:
/// by the session the draft targets, or by the session of another attachment the draft holds.
fn shielding_sessions(
    connection: &Connection,
    transfer_id: TransferId,
    unseen: &std::collections::BTreeSet<SessionId>,
) -> Result<std::collections::BTreeSet<SessionId>> {
    let mut statement = connection
        .prepare(
            "SELECT session_id FROM uploads
                 WHERE transfer_id = ?1 AND session_id IS NOT NULL
             UNION
             SELECT draft.session_id
                 FROM draft_attachments AS binding
                 JOIN drafts AS draft ON draft.draft_id = binding.draft_id
                 WHERE binding.transfer_id = ?1 AND draft.session_id IS NOT NULL
             UNION
             SELECT upload.session_id
                 FROM draft_attachments AS binding
                 JOIN draft_attachments AS other ON other.draft_id = binding.draft_id
                 JOIN uploads AS upload ON upload.transfer_id = other.transfer_id
                 WHERE binding.transfer_id = ?1 AND upload.session_id IS NOT NULL",
        )
        .map_err(TransferError::store)?;
    let rows = statement
        .query_map(params![uuid_sql(transfer_id.get())], |row| {
            uuid_column(row, 0)
        })
        .map_err(TransferError::store)?;
    let mut shielding = std::collections::BTreeSet::new();
    for row in rows {
        let session_id = SessionId::new(row.map_err(TransferError::store)?);
        if unseen.contains(&session_id) {
            shielding.insert(session_id);
        }
    }
    Ok(shielding)
}

pub(crate) fn uuid_sql(value: Uuid) -> Vec<u8> {
    value.as_bytes().to_vec()
}

pub(crate) fn uuid_column(
    row: &rusqlite::Row<'_>,
    index: usize,
) -> std::result::Result<Uuid, rusqlite::Error> {
    let bytes: Vec<u8> = row.get(index)?;
    let bytes: [u8; 16] = bytes.try_into().map_err(|_| {
        rusqlite::Error::FromSqlConversionFailure(
            index,
            rusqlite::types::Type::Blob,
            Box::new(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "an identifier column is not sixteen bytes",
            )),
        )
    })?;
    Ok(Uuid::from_bytes(bytes))
}

fn optional_uuid(
    row: &rusqlite::Row<'_>,
    index: usize,
) -> std::result::Result<Option<Uuid>, rusqlite::Error> {
    let bytes: Option<Vec<u8>> = row.get(index)?;
    match bytes {
        None => Ok(None),
        Some(bytes) => {
            let bytes: [u8; 16] = bytes.try_into().map_err(|_| {
                rusqlite::Error::FromSqlConversionFailure(
                    index,
                    rusqlite::types::Type::Blob,
                    Box::new(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "an identifier column is not sixteen bytes",
                    )),
                )
            })?;
            Ok(Some(Uuid::from_bytes(bytes)))
        }
    }
}

fn digest_column(
    row: &rusqlite::Row<'_>,
    index: usize,
) -> std::result::Result<Digest256, rusqlite::Error> {
    let bytes: Vec<u8> = row.get(index)?;
    let bytes: [u8; 32] = bytes.try_into().map_err(|_| {
        rusqlite::Error::FromSqlConversionFailure(
            index,
            rusqlite::types::Type::Blob,
            Box::new(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "a digest column is not thirty-two bytes",
            )),
        )
    })?;
    Ok(Digest256::from_bytes(bytes))
}

fn optional_digest(
    row: &rusqlite::Row<'_>,
    index: usize,
) -> std::result::Result<Option<Digest256>, rusqlite::Error> {
    let bytes: Option<Vec<u8>> = row.get(index)?;
    match bytes {
        None => Ok(None),
        Some(bytes) => {
            let bytes: [u8; 32] = bytes.try_into().map_err(|_| {
                rusqlite::Error::FromSqlConversionFailure(
                    index,
                    rusqlite::types::Type::Blob,
                    Box::new(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "a digest column is not thirty-two bytes",
                    )),
                )
            })?;
            Ok(Some(Digest256::from_bytes(bytes)))
        }
    }
}

/// Stores a count as a signed integer, which is the widest SQLite has.
///
/// Every count this store holds is a byte length or a millisecond bounded well below the signed
/// maximum. Saturating keeps a nonsensical value from wrapping into a negative one that would then
/// read back as an enormous quota.
pub(crate) const fn as_i64(value: u64) -> i64 {
    if value > i64::MAX as u64 {
        i64::MAX
    } else {
        value as i64
    }
}

const fn from_i64(value: i64) -> u64 {
    if value < 0 { 0 } else { value as u64 }
}

/// Stores a value that is compared for equality as a signed integer without losing a bit: a
/// filesystem identity, the boot an offered file's snapshot was made in, or the binding revision a
/// draft was written under.
///
/// A device number, an inode and a boot's identity use the whole `u64` range, and a binding
/// revision may too, so the
/// saturating conversion counts use for byte lengths would turn a valid value into `i64::MAX` and
/// make it compare unequal after a restart, or equal to another value. The reinterpretation
/// round-trips exactly.
pub(crate) const fn identity_sql(value: u64) -> i64 {
    value as i64
}

pub(crate) const fn identity_from_sql(value: i64) -> u64 {
    value as u64
}

const fn timestamp(value: i64) -> TimestampMs {
    TimestampMs::new(from_i64(value))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn environment() -> EnvironmentId {
        EnvironmentId::new(Uuid::from_bytes([1; 16]))
    }

    fn actor() -> ActorId {
        ActorId::new("local:501").expect("a valid principal")
    }

    fn transfer(byte: u8) -> TransferId {
        TransferId::new(Uuid::from_bytes([byte; 16]))
    }

    fn upload(byte: u8, declared: u64) -> UploadRow {
        UploadRow {
            transfer_id: transfer(byte),
            environment_id: environment(),
            session_id: None,
            device_id: None,
            actor_id: actor(),
            declared_byte_len: declared,
            declared_digest: Digest256::from_bytes([byte; 32]),
            declared_media_type: "image/png".to_owned(),
            original_file_name: "photo.png".to_owned(),
            stored_name: format!("{byte:032x}.png"),
            state: UploadState::Receiving,
            invalid_reason: None,
            reserved_byte_len: declared,
            content_digest: None,
            payload_identity: None,
            cleanup_pending: false,
            preview: None,
            preview_unavailable: None,
            created_at_ms: TimestampMs::new(1000),
            expires_at_ms: TimestampMs::new(1000 + 24 * 60 * 60 * 1000),
            published_at_ms: None,
            submitted_at_ms: None,
        }
    }

    #[test]
    fn a_version_one_journal_gains_the_column_a_claim_needs() {
        // A journal written by the version that retained only finished actions: the same table
        // without `subject`, and the version row that says so.
        let connection = rusqlite::Connection::open_in_memory().expect("opens");
        connection
            .execute_batch(
                "CREATE TABLE schema_version (version INTEGER NOT NULL);
                 INSERT INTO schema_version (version) VALUES (1);
                 CREATE TABLE actions (
                     actor_id       TEXT NOT NULL,
                     action_id      BLOB NOT NULL,
                     method         TEXT NOT NULL,
                     payload_digest BLOB NOT NULL,
                     result         BLOB,
                     error_code     TEXT,
                     error_detail   TEXT,
                     recorded_at_ms INTEGER NOT NULL,
                     PRIMARY KEY (actor_id, action_id)
                 );",
            )
            .expect("writes a version-one journal");
        let store = Store::prepare(
            connection,
            Revisions::in_memory(),
            PromptMarkers::in_memory(),
            environment(),
        )
        .expect("migrates and opens");

        // The version moved, the column is there, and the reader that needs it works. The journal
        // is one an earlier build wrote, so the sessions of earlier builds are still owed their
        // noting.
        let version: i64 = store
            .connection
            .query_row("SELECT version FROM schema_version", [], |row| row.get(0))
            .expect("reads the version");
        assert_eq!(version, UNSETTLED_VERSION);
        assert_eq!(store.noting().expect("reads the noting"), Noting::Owed);
        assert!(
            store
                .unfinished_claims()
                .expect("reads the claims")
                .is_empty()
        );
    }

    /// A journal at `version`, as a build before the record of ended sessions wrote it, with
    /// `extra` run after the version row is written.
    fn write_a_journal_at(path: &std::path::Path, version: i64, extra: &str) {
        let connection = rusqlite::Connection::open(path).expect("opens");
        connection
            .execute_batch(&format!(
                "CREATE TABLE schema_version (version INTEGER NOT NULL);
                 INSERT INTO schema_version (version) VALUES ({version});
                 {extra}"
            ))
            .expect("writes the journal");
    }

    /// The table of bindings as a build before a binding could be claimed made it.
    const BINDINGS_BEFORE_CLAIMS: &str = "CREATE TABLE draft_attachments (
        draft_id BLOB NOT NULL, transfer_id BLOB NOT NULL, insertion_method TEXT NOT NULL,
        state TEXT NOT NULL, upstream_evidence TEXT, failure_detail TEXT, grant_id BLOB,
        external_destination TEXT, bound_at_ms INTEGER NOT NULL, ordinal INTEGER NOT NULL,
        PRIMARY KEY (draft_id, transfer_id));";

    fn has_the_column(path: &std::path::Path, column: &str) -> bool {
        rusqlite::Connection::open(path)
            .expect("opens")
            .query_row(
                "SELECT COUNT(*) FROM pragma_table_info('draft_attachments') WHERE name = ?1",
                [column],
                |row| row.get::<_, i64>(0),
            )
            .expect("reads the schema")
            == 1
    }

    fn recorded_version(path: &std::path::Path) -> i64 {
        rusqlite::Connection::open(path)
            .expect("opens")
            .query_row("SELECT version FROM schema_version", [], |row| row.get(0))
            .expect("reads the version")
    }

    /// The schema version the store of binding revisions beside the journal at `path` records.
    fn side_version(path: &std::path::Path) -> Option<i64> {
        rusqlite::Connection::open(crate::revisions::Revisions::beside(path))
            .expect("opens")
            .query_row("SELECT version FROM draft_revisions_schema", [], |row| {
                row.get(0)
            })
            .ok()
    }

    fn has_the_table_of_ended_sessions(path: &std::path::Path) -> bool {
        rusqlite::Connection::open(path)
            .expect("opens")
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master
                  WHERE type = 'table' AND name = 'ended_sessions'",
                [],
                |row| row.get::<_, i64>(0),
            )
            .expect("reads the schema")
            == 1
    }

    fn has_the_table_of_paste_settlements(path: &std::path::Path) -> bool {
        rusqlite::Connection::open(path)
            .expect("opens")
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master
                  WHERE type = 'table' AND name = 'paste_settlements'",
                [],
                |row| row.get::<_, i64>(0),
            )
            .expect("reads the schema")
            == 1
    }

    fn end_a_session(store: &mut Store) {
        let session = SessionId::new(Uuid::from_bytes([7; 16]));
        store
            .end_sessions(
                &std::collections::BTreeSet::from([session]),
                TimestampMs::new(1000),
            )
            .expect("records the session as ended in the table the step made");
    }

    #[test]
    fn a_journal_this_build_makes_is_at_the_current_version_with_the_table_of_ended_sessions() {
        let directory = tempfile::tempdir().expect("a temporary directory");
        let path = directory.path().join("transfers.sqlite");

        let mut store = Store::open(&path, environment()).expect("creates and opens");
        assert_eq!(SCHEMA_VERSION, 8);
        assert_eq!(recorded_version(&path), SCHEMA_VERSION);
        assert!(has_the_table_of_ended_sessions(&path));
        assert!(has_the_table_of_paste_settlements(&path));
        assert!(
            !drafts_have_the_column(&path),
            "a journal this build makes holds no binding revision: the store beside it does"
        );
        assert_eq!(
            side_version(&path),
            Some(crate::revisions::SCHEMA_VERSION),
            "the store of binding revisions is made with the journal, at its own version"
        );
        assert_eq!(store.noting().expect("reads the noting"), Noting::Done);
        end_a_session(&mut store);
    }

    #[test]
    fn a_version_two_journal_gains_the_table_of_ended_sessions_and_keeps_its_version_until_settled()
    {
        // An earlier build's journal: its sessions are owed their noting, and only the settling of
        // them moves the journal on, so the step for the table leaves the version at 2.
        let directory = tempfile::tempdir().expect("a temporary directory");
        let path = directory.path().join("transfers.sqlite");
        write_a_journal_at(&path, UNSETTLED_VERSION, "");
        assert!(!has_the_table_of_ended_sessions(&path));

        let mut store = Store::open(&path, environment()).expect("migrates and opens");
        assert_eq!(recorded_version(&path), UNSETTLED_VERSION);
        assert!(has_the_table_of_ended_sessions(&path));
        assert_eq!(store.noting().expect("reads the noting"), Noting::Owed);
        end_a_session(&mut store);

        // Settling moves it to the current version and leaves the table with its row.
        store
            .settle_unseen_prompt_sessions(TimestampMs::new(2000))
            .expect("settles");
        assert_eq!(recorded_version(&path), SCHEMA_VERSION);
        assert!(has_the_table_of_ended_sessions(&path));
        let ended: i64 = store
            .connection
            .query_row("SELECT COUNT(*) FROM ended_sessions", [], |row| row.get(0))
            .expect("counts the ended sessions");
        assert_eq!(ended, 1, "settling keeps the session that was ended");
        assert_eq!(store.noting().expect("reads the noting"), Noting::Done);
        drop(store);

        // A start after it reads the journal as it is.
        let reopened = Store::open(&path, environment()).expect("opens again");
        assert_eq!(reopened.noting().expect("reads the noting"), Noting::Done);
        assert_eq!(recorded_version(&path), SCHEMA_VERSION);
    }

    #[test]
    fn a_version_four_journal_gains_the_columns_that_record_a_claim_and_moves_to_the_current_version()
     {
        let directory = tempfile::tempdir().expect("a temporary directory");
        let path = directory.path().join("transfers.sqlite");
        write_a_journal_at(
            &path,
            UNCLAIMED_VERSION,
            &format!(
                "CREATE TABLE ended_sessions (session_id BLOB PRIMARY KEY, ended_at_ms INTEGER NOT NULL);
                 {BINDINGS_BEFORE_CLAIMS}"
            ),
        );
        assert!(!has_the_column(&path, "claimed_by"));
        assert!(!has_the_column(&path, "claim_grant"));

        let store = Store::open(&path, environment()).expect("migrates and opens");
        assert_eq!(recorded_version(&path), SCHEMA_VERSION);
        assert!(has_the_column(&path, "claimed_by"));
        assert!(has_the_column(&path, "claim_grant"));
        assert_eq!(store.noting().expect("reads the noting"), Noting::Done);
    }

    /// The table of drafts as a build before a draft kept its binding revision made it.
    const DRAFTS_BEFORE_REVISIONS: &str = "CREATE TABLE drafts (
        draft_id BLOB PRIMARY KEY, environment_id BLOB NOT NULL, actor_id TEXT NOT NULL,
        device_id BLOB, session_id BLOB, application_instance_id BLOB, revision INTEGER NOT NULL,
        state TEXT NOT NULL, text TEXT NOT NULL, created_at_ms INTEGER NOT NULL,
        updated_at_ms INTEGER NOT NULL);";

    /// One draft that names an application, written as a build before the revision was kept wrote
    /// it. Its identifier is sixteen bytes of `0x0B`, and the application is sixteen of `0x0A`.
    fn an_old_draft_that_names_an_application() -> String {
        format!(
            "INSERT INTO drafts (draft_id, environment_id, actor_id, application_instance_id,
                                revision, state, text, created_at_ms, updated_at_ms)
             VALUES (X'{id}', X'{environment}', '{actor}', X'{application}', 1, 'open',
                     'an old draft', 1, 1);",
            id = "0B".repeat(16),
            environment = "0E".repeat(16),
            actor = actor().as_str(),
            application = "0A".repeat(16),
        )
    }

    fn drafts_have_the_column(path: &std::path::Path) -> bool {
        rusqlite::Connection::open(path)
            .expect("opens")
            .query_row(
                "SELECT COUNT(*) FROM pragma_table_info('drafts')
                  WHERE name = 'agent_binding_revision'",
                [],
                |row| row.get::<_, i64>(0),
            )
            .expect("reads the schema")
            == 1
    }

    #[test]
    fn a_version_five_journal_moves_forward_with_its_tables_as_they_are_and_a_draft_the_release_before_wrote_holds_no_revision()
     {
        // The tables as the release before wrote them: the table of ended sessions, the table of
        // drafts without the column, and a draft that names an application.
        let directory = tempfile::tempdir().expect("a temporary directory");
        let path = directory.path().join("transfers.sqlite");
        write_a_journal_at(
            &path,
            BEFORE_PASTES_VERSION,
            &format!(
                "CREATE TABLE ended_sessions (session_id BLOB PRIMARY KEY, ended_at_ms INTEGER NOT NULL);
                 {DRAFTS_BEFORE_REVISIONS}
                 {}",
                an_old_draft_that_names_an_application()
            ),
        );
        assert!(!drafts_have_the_column(&path));
        assert!(!has_the_table_of_paste_settlements(&path));

        let store = Store::open(&path, environment()).expect("opens");
        assert_eq!(recorded_version(&path), SCHEMA_VERSION);
        assert!(
            has_the_table_of_paste_settlements(&path),
            "the step to the current version makes the table of paste settlements"
        );
        assert!(
            !drafts_have_the_column(&path),
            "nothing else in the journal is changed: the table of drafts gets no column"
        );
        assert_eq!(store.noting().expect("reads the noting"), Noting::Done);
        let kept = store
            .draft(DraftId::new(Uuid::from_bytes([0x0B; 16])))
            .expect("reads the draft")
            .expect("the draft was kept");
        assert_eq!(kept.text, "an old draft");
        assert_eq!(
            kept.application_instance_id,
            Some(ApplicationInstanceId::new(Uuid::from_bytes([0x0A; 16])))
        );
        assert_eq!(
            kept.agent_binding_revision, None,
            "the revision the draft was written under was not kept, and is not made up"
        );
    }

    #[test]
    fn a_draft_an_earlier_build_wrote_is_refused_for_every_prompt_when_it_names_an_application() {
        // A draft that names an application was written with no revision, so no prompt can show
        // that it is the conversation the draft was written for. One that names none is not held.
        let directory = tempfile::tempdir().expect("a temporary directory");
        let path = directory.path().join("transfers.sqlite");
        write_a_journal_at(
            &path,
            BEFORE_PASTES_VERSION,
            &format!(
                "CREATE TABLE ended_sessions (session_id BLOB PRIMARY KEY, ended_at_ms INTEGER NOT NULL);
                 {DRAFTS_BEFORE_REVISIONS}
                 {}
                 INSERT INTO drafts (draft_id, environment_id, actor_id, revision, state, text,
                                     created_at_ms, updated_at_ms)
                 VALUES (X'{}', X'{}', '{}', 1, 'open', 'no application', 1, 1);",
                an_old_draft_that_names_an_application(),
                "0C".repeat(16),
                "0E".repeat(16),
                actor().as_str(),
            ),
        );
        let mut store = Store::open(&path, environment()).expect("migrates and opens");
        let session = SessionId::new(Uuid::from_bytes([7; 16]));
        let application = ApplicationInstanceId::new(Uuid::from_bytes([0x0A; 16]));
        let prompt = |store: &mut Store, draft: u8, revision: u64| {
            store.record_prompt(
                DraftId::new(Uuid::from_bytes([draft; 16])),
                DraftRevision::new(1),
                session,
                application,
                AgentBindingRevision::new(revision),
                TimestampMs::new(2000),
            )
        };

        for revision in [0, 1, 2] {
            let refused = prompt(&mut store, 0x0B, revision)
                .expect_err("a draft with no revision is refused under every one");
            assert!(
                matches!(&refused, TransferError::DraftConflict { detail }
                    if detail.contains("this host holds no binding revision for this draft")),
                "{refused:?}"
            );
        }
        let sent: i64 = store
            .connection
            .query_row("SELECT COUNT(*) FROM draft_prompts", [], |row| row.get(0))
            .expect("counts the sent drafts");
        assert_eq!(sent, 0, "a refused prompt records nothing");

        let sent = prompt(&mut store, 0x0C, 7);
        assert!(
            sent.is_ok(),
            "a draft that names no application is held to no revision: {sent:?}"
        );
    }

    #[test]
    fn a_journal_that_is_unsettled_gains_the_columns_and_keeps_its_version() {
        // A journal of an earlier build's sessions: it stays at its version until they are settled,
        // and it has the columns all the same, so a claim could be recorded in it. Claims are
        // refused while it is unsettled.
        let directory = tempfile::tempdir().expect("a temporary directory");
        let path = directory.path().join("transfers.sqlite");
        write_a_journal_at(&path, UNSETTLED_VERSION, BINDINGS_BEFORE_CLAIMS);

        let store = Store::open(&path, environment()).expect("migrates and opens");
        assert_eq!(recorded_version(&path), UNSETTLED_VERSION);
        assert!(has_the_column(&path, "claimed_by"));
        assert!(has_the_column(&path, "claim_grant"));
        assert_eq!(store.noting().expect("reads the noting"), Noting::Owed);
    }

    #[test]
    fn a_version_three_journal_gains_the_table_of_ended_sessions_and_moves_to_the_current_version()
    {
        // A journal whose sessions of earlier builds were settled: nothing is owed, so the one
        // step adds the table and moves the version.
        let directory = tempfile::tempdir().expect("a temporary directory");
        let path = directory.path().join("transfers.sqlite");
        write_a_journal_at(&path, SETTLED_VERSION, "");
        assert!(!has_the_table_of_ended_sessions(&path));

        let mut store = Store::open(&path, environment()).expect("migrates and opens");
        assert_eq!(recorded_version(&path), SCHEMA_VERSION);
        assert!(has_the_table_of_ended_sessions(&path));
        assert_eq!(store.noting().expect("reads the noting"), Noting::Done);
        end_a_session(&mut store);
    }

    #[test]
    fn a_step_that_cannot_write_the_version_leaves_a_version_three_journal_without_the_table() {
        let directory = tempfile::tempdir().expect("a temporary directory");
        let path = directory.path().join("transfers.sqlite");
        write_a_journal_at(
            &path,
            SETTLED_VERSION,
            "CREATE TRIGGER refuse_the_version BEFORE UPDATE ON schema_version
             BEGIN SELECT RAISE(ABORT, 'the version cannot be written'); END;",
        );

        let refusal = Store::open(&path, environment()).expect_err("the version cannot be written");
        assert!(
            format!("{refusal:?}").contains("the version cannot be written"),
            "the open failed at the version write: {refusal:?}"
        );
        // The table and the version are one step: neither is there.
        assert_eq!(recorded_version(&path), SETTLED_VERSION);
        assert!(!has_the_table_of_ended_sessions(&path));
    }

    #[test]
    fn a_filesystem_identity_survives_the_whole_range_of_the_journal() {
        let mut store = Store::in_memory(environment()).expect("opens");
        // A device number and a file identifier are unsigned and use the whole range. SQLite
        // stores signed integers, so the conversion has to be a reinterpretation rather than a
        // clamp: an identifier with its high bit set must come back as itself.
        let extreme = crate::authority::ObjectIdentity {
            device: u64::MAX,
            file_id: u64::MAX - 1,
        };
        let mut row = upload(9, 64);
        row.payload_identity = Some(extreme);
        store.insert_upload(&row, None).expect("records the upload");

        let read = store
            .upload(transfer(9))
            .expect("reads it back")
            .expect("the row exists");

        assert_eq!(read.payload_identity, Some(extreme));
    }

    #[test]
    fn a_binding_revision_survives_the_whole_range_of_the_journal() {
        // A binding revision uses the whole `u64` range and is compared for equality. SQLite
        // stores signed integers, so a conversion that clamps would keep two revisions above the
        // signed maximum as the same value, and one that wraps to zero would lose them: each
        // value must come back as itself after a reopen, be sent under itself, and be refused
        // under every other value at the edges.
        let application = ApplicationInstanceId::new(Uuid::from_bytes([0x0A; 16]));
        let session = SessionId::new(Uuid::from_bytes([7; 16]));
        let draft_id = DraftId::new(Uuid::from_bytes([3; 16]));
        let signed_max = i64::MAX.unsigned_abs();
        let edges = [
            signed_max - 1,
            signed_max,
            signed_max + 1,
            signed_max + 2,
            u64::MAX - 1,
            u64::MAX,
        ];
        for written in [signed_max, signed_max + 1, u64::MAX] {
            let directory = tempfile::tempdir().expect("a temporary directory");
            let path = directory.path().join("transfers.sqlite");
            {
                let mut store = Store::open(&path, environment()).expect("opens");
                store
                    .insert_draft(
                        &DraftRow {
                            draft_id,
                            environment_id: environment(),
                            actor_id: actor(),
                            device_id: None,
                            session_id: None,
                            application_instance_id: Some(application),
                            agent_binding_revision: Some(AgentBindingRevision::new(written)),
                            revision: DraftRevision::new(1),
                            state: DraftState::Open,
                            text: "an edge".to_owned(),
                            created_at_ms: TimestampMs::new(1000),
                            updated_at_ms: TimestampMs::new(1000),
                        },
                        None,
                        None,
                    )
                    .expect("writes");
            }

            let mut store = Store::open(&path, environment()).expect("reopens");
            let kept = store
                .draft(draft_id)
                .expect("reads the draft")
                .expect("the draft was kept");
            assert_eq!(
                kept.agent_binding_revision,
                Some(AgentBindingRevision::new(written)),
                "the revision {written} comes back as itself"
            );
            let prompt = |store: &mut Store, revision: u64| {
                store.record_prompt(
                    draft_id,
                    kept.revision,
                    session,
                    application,
                    AgentBindingRevision::new(revision),
                    TimestampMs::new(2000),
                )
            };
            for other in edges
                .into_iter()
                .chain([0, 1])
                .filter(|other| *other != written)
            {
                let refused = prompt(&mut store, other)
                    .expect_err("a draft is not sent under a revision that differs by any amount");
                assert!(
                    matches!(&refused, TransferError::DraftConflict { detail }
                        if detail.contains(&format!("written under binding revision {written}"))),
                    "{written} under {other}: {refused:?}"
                );
            }
            let sent = prompt(&mut store, written);
            assert!(
                sent.is_ok(),
                "the revision {written} records the draft: {sent:?}"
            );
        }
    }

    /// A draft made at time 1000, for the application made of sixteen bytes of `application` when
    /// it names one.
    fn a_draft(draft: u8, application: Option<u8>, revision: Option<u64>) -> DraftRow {
        DraftRow {
            draft_id: DraftId::new(Uuid::from_bytes([draft; 16])),
            environment_id: environment(),
            actor_id: actor(),
            device_id: None,
            session_id: None,
            application_instance_id: application
                .map(|byte| ApplicationInstanceId::new(Uuid::from_bytes([byte; 16]))),
            agent_binding_revision: revision.map(AgentBindingRevision::new),
            revision: DraftRevision::new(1),
            state: DraftState::Open,
            text: format!("draft {draft}"),
            created_at_ms: TimestampMs::new(1000),
            updated_at_ms: TimestampMs::new(1000),
        }
    }

    fn draft_id(draft: u8) -> DraftId {
        DraftId::new(Uuid::from_bytes([draft; 16]))
    }

    /// The revision `store` reads for a draft.
    fn revision_of(store: &Store, draft: u8) -> Option<u64> {
        store
            .draft(draft_id(draft))
            .expect("reads the draft")
            .expect("the draft is there")
            .agent_binding_revision
            .map(AgentBindingRevision::get)
    }

    /// How many rows the store of binding revisions beside the journal at `path` holds.
    fn side_rows(path: &std::path::Path) -> i64 {
        rusqlite::Connection::open(crate::revisions::Revisions::beside(path))
            .expect("opens")
            .query_row("SELECT COUNT(*) FROM draft_revisions", [], |row| row.get(0))
            .expect("counts the rows")
    }

    fn remove_the_side_store(path: &std::path::Path) {
        let side = crate::revisions::Revisions::beside(path);
        for suffix in ["", "-wal", "-shm"] {
            let mut name = side.clone().into_os_string();
            name.push(suffix);
            let _ = std::fs::remove_file(name);
        }
    }

    /// A journal as a build that kept the revision in a column wrote it: at [`COLUMN_VERSION`],
    /// with the column, with `drafts` as (draft, application, revision) rows made at time 1000,
    /// and with no store of binding revisions beside it.
    fn write_a_journal_at_the_column_version(
        path: &std::path::Path,
        drafts: &[(u8, Option<u8>, Option<i64>)],
    ) {
        drop(Store::open(path, environment()).expect("makes a journal"));
        remove_the_side_store(path);
        let connection = rusqlite::Connection::open(path).expect("opens");
        connection
            .execute_batch(&format!(
                "ALTER TABLE drafts ADD COLUMN agent_binding_revision INTEGER;
                 UPDATE schema_version SET version = {COLUMN_VERSION};"
            ))
            .expect("makes the journal one of the column version");
        for (draft, application, revision) in drafts {
            connection
                .execute(
                    "INSERT INTO drafts (draft_id, environment_id, actor_id, application_instance_id,
                                         revision, state, text, created_at_ms, updated_at_ms,
                                         agent_binding_revision)
                     VALUES (?1, ?2, ?3, ?4, 1, 'open', 'a draft', 1000, 1000, ?5)",
                    params![
                        uuid_sql(Uuid::from_bytes([*draft; 16])),
                        uuid_sql(environment().get()),
                        actor().as_str(),
                        application.map(|byte| uuid_sql(Uuid::from_bytes([byte; 16]))),
                        revision,
                    ],
                )
                .expect("writes a draft");
        }
    }

    #[test]
    fn a_draft_that_names_an_application_keeps_its_revision_in_the_store_beside_the_journal() {
        let directory = tempfile::tempdir().expect("a temporary directory");
        let path = directory.path().join("transfers.sqlite");
        {
            let mut store = Store::open(&path, environment()).expect("opens");
            store
                .insert_draft(&a_draft(1, Some(0x0A), Some(7)), None, None)
                .expect("writes a draft that names an application");
            store
                .insert_draft(&a_draft(2, None, None), None, None)
                .expect("writes a draft that names none");
            store
                .insert_draft(&a_draft(3, Some(0x0A), Some(9)), None, None)
                .expect("writes another draft for the same application, under another revision");
            assert_eq!(revision_of(&store, 1), Some(7));
            assert_eq!(revision_of(&store, 2), None);
            assert_eq!(
                revision_of(&store, 3),
                Some(9),
                "each draft reads its own revision"
            );
        }
        assert!(
            !drafts_have_the_column(&path),
            "the journal holds no column for it"
        );
        assert_eq!(
            side_rows(&path),
            2,
            "a draft that names no application has no row"
        );

        let store = Store::open(&path, environment()).expect("reopens");
        assert_eq!(
            revision_of(&store, 1),
            Some(7),
            "the revision comes back after a reopen"
        );
    }

    #[test]
    fn a_rollback_does_not_open_a_journal_that_is_not_at_the_column_version() {
        let directory = tempfile::tempdir().expect("a temporary directory");
        let path = directory.path().join("transfers.sqlite");

        // A journal that is not there is not made.
        assert!(!Store::bring_back_from_the_column_version(&path, environment()).expect("reads"));
        assert!(!path.exists(), "no journal was made");

        // A journal at version 3 is not stepped: opening it would add the table of ended sessions
        // and move it to the current version.
        write_a_journal_at(&path, SETTLED_VERSION, "");
        assert!(!Store::bring_back_from_the_column_version(&path, environment()).expect("reads"));
        assert_eq!(recorded_version(&path), SETTLED_VERSION);
        assert!(!has_the_table_of_ended_sessions(&path));
        assert!(!crate::revisions::Revisions::beside(&path).exists());

        // A journal at the current version is left as it is.
        drop(Store::open(&path, environment()).expect("opens"));
        assert!(!Store::bring_back_from_the_column_version(&path, environment()).expect("reads"));
        assert_eq!(recorded_version(&path), SCHEMA_VERSION);

        // A journal at version 6 is brought back to the version the release before reads, and not
        // to the present one: the present migration is not run.
        let other = directory.path().join("other").join("transfers.sqlite");
        std::fs::create_dir_all(other.parent().expect("a directory")).expect("a directory");
        write_a_journal_at_the_column_version(&other, &[(1, Some(0x0A), Some(7))]);
        // A build at version 6 made no table of paste settlements, and the step must not make one.
        rusqlite::Connection::open(&other)
            .expect("opens")
            .execute_batch("DROP TABLE paste_settlements;")
            .expect("makes the journal one that a build of that version wrote");
        assert!(!has_the_table_of_paste_settlements(&other));
        assert!(
            Store::bring_back_from_the_column_version(&other, environment()).expect("brings back")
        );
        assert_eq!(
            recorded_version(&other),
            BEFORE_PASTES_VERSION,
            "the step goes to the version the release before reads, and makes nothing else"
        );
        assert_ne!(recorded_version(&other), SCHEMA_VERSION);
        assert!(!has_the_table_of_paste_settlements(&other));
        assert_eq!(side_rows(&other), 1);
        assert!(
            !Store::bring_back_from_the_column_version(&other, environment()).expect("reads"),
            "a journal that was brought back is not at the column version any more"
        );

        // The journal at version 6 that was brought back opens again, and the revisions come
        // through whole.
        let reopened = Store::open(&other, environment()).expect("opens again");
        assert_eq!(recorded_version(&other), SCHEMA_VERSION);
        assert_eq!(revision_of(&reopened, 1), Some(7));
    }

    #[test]
    fn a_rollback_from_the_paste_version_moves_the_version_and_nothing_else() {
        let directory = tempfile::tempdir().expect("a temporary directory");
        let path = directory.path().join("transfers.sqlite");

        // A journal that is not there is not made.
        assert!(!Store::bring_back_from_the_paste_version(&path).expect("reads"));
        assert!(!path.exists(), "no journal was made");

        // A journal at another version is left as it is.
        write_a_journal_at(&path, SETTLED_VERSION, "");
        assert!(!Store::bring_back_from_the_paste_version(&path).expect("reads"));
        assert_eq!(recorded_version(&path), SETTLED_VERSION);
        std::fs::remove_file(&path).expect("removes the journal");

        // A journal at the current version is one that no step goes back from.
        {
            let mut store = Store::open(&path, environment()).expect("opens");
            store
                .insert_draft(&a_draft(2, None, None), None, None)
                .expect("writes a draft");
        }
        assert!(!Store::bring_back_from_the_paste_version(&path).expect("reads"));
        assert_eq!(recorded_version(&path), SCHEMA_VERSION);

        // A journal at the version before the offered files goes to the version before the
        // pastes, keeping every row and the table of settlements.
        rusqlite::Connection::open(&path)
            .expect("opens")
            .execute(
                "UPDATE schema_version SET version = ?1",
                params![BEFORE_OFFERS_VERSION],
            )
            .expect("makes the journal one that a build of that version wrote");
        let before = table_rows(&path);
        assert!(Store::bring_back_from_the_paste_version(&path).expect("brings back"));
        assert_eq!(recorded_version(&path), BEFORE_PASTES_VERSION);
        assert!(has_the_table_of_paste_settlements(&path));
        let mut expected = before;
        expected
            .iter_mut()
            .find(|(name, _)| name == "schema_version")
            .expect("the journal records its version")
            .1 = vec![format!("{BEFORE_PASTES_VERSION}")];
        assert_eq!(table_rows(&path), expected);
        assert!(
            !Store::bring_back_from_the_paste_version(&path).expect("reads"),
            "a journal that was brought back is not at the version before the offered files"
        );

        // The release before the pastes left it at version 5; this build moves it forward again.
        drop(Store::open(&path, environment()).expect("opens again"));
        assert_eq!(recorded_version(&path), SCHEMA_VERSION);
    }

    #[test]
    fn a_row_bound_to_another_application_or_another_time_gives_no_revision() {
        let directory = tempfile::tempdir().expect("a temporary directory");
        let path = directory.path().join("transfers.sqlite");
        let mut store = Store::open(&path, environment()).expect("opens");
        store
            .insert_draft(&a_draft(1, Some(0x0A), Some(7)), None, None)
            .expect("writes a draft");
        let side = rusqlite::Connection::open(crate::revisions::Revisions::beside(&path))
            .expect("opens the store of binding revisions");

        side.execute(
            "UPDATE draft_revisions SET application_instance_id = ?1",
            params![uuid_sql(Uuid::from_bytes([0x0F; 16]))],
        )
        .expect("binds the row to another application");
        assert_eq!(revision_of(&store, 1), None, "another application");
        side.execute(
            "UPDATE draft_revisions SET application_instance_id = ?1, created_at_ms = 1001",
            params![uuid_sql(Uuid::from_bytes([0x0A; 16]))],
        )
        .expect("binds the row to another time");
        assert_eq!(revision_of(&store, 1), None, "another time");
        side.execute("UPDATE draft_revisions SET created_at_ms = 1000", [])
            .expect("binds the row to the draft again");
        assert_eq!(revision_of(&store, 1), Some(7));
    }

    #[test]
    fn a_damaged_or_deleted_store_of_revisions_gives_no_revision_and_refuses_a_create_that_needs_one()
     {
        let directory = tempfile::tempdir().expect("a temporary directory");
        let path = directory.path().join("transfers.sqlite");
        {
            let mut store = Store::open(&path, environment()).expect("opens");
            store
                .insert_draft(&a_draft(1, Some(0x0A), Some(7)), None, None)
                .expect("writes a draft");
        }
        // Damaged: the journal opens, and every draft that names an application reads as one that
        // holds no revision, which is never sent.
        remove_the_side_store(&path);
        std::fs::write(
            crate::revisions::Revisions::beside(&path),
            b"these bytes are not a database, and are long enough to be read as a damaged one",
        )
        .expect("damages the store");
        let mut store = Store::open(&path, environment()).expect("the journal opens");
        assert_eq!(revision_of(&store, 1), None);
        let refused = store
            .insert_draft(&a_draft(2, Some(0x0A), Some(7)), None, None)
            .expect_err("a revision that cannot be kept refuses the create");
        assert!(
            matches!(refused, TransferError::StoreUnavailable { .. }),
            "{refused:?}"
        );
        assert!(
            store.draft(draft_id(2)).expect("reads").is_none(),
            "and writes nothing"
        );
        store
            .insert_draft(&a_draft(3, None, None), None, None)
            .expect("a draft that names no application needs no revision");
        drop(store);

        // Deleted after use: the store is made again, empty.
        remove_the_side_store(&path);
        let store = Store::open(&path, environment()).expect("opens");
        assert_eq!(revision_of(&store, 1), None);
        assert_eq!(side_rows(&path), 0);
    }

    #[test]
    fn a_row_with_no_draft_is_swept_when_the_journal_is_opened() {
        let directory = tempfile::tempdir().expect("a temporary directory");
        let path = directory.path().join("transfers.sqlite");
        {
            let mut store = Store::open(&path, environment()).expect("opens");
            store
                .insert_draft(&a_draft(1, Some(0x0A), Some(7)), None, None)
                .expect("writes a draft");
        }
        rusqlite::Connection::open(crate::revisions::Revisions::beside(&path))
            .expect("opens the store of binding revisions")
            .execute(
                "INSERT INTO draft_revisions
                     (draft_id, application_instance_id, created_at_ms, agent_binding_revision)
                 VALUES (?1, ?2, 1000, 9)",
                params![
                    uuid_sql(Uuid::from_bytes([0x44; 16])),
                    uuid_sql(Uuid::from_bytes([0x0A; 16])),
                ],
            )
            .expect("writes a row no draft is bound to");
        assert_eq!(side_rows(&path), 2);

        let store = Store::open(&path, environment()).expect("reopens");
        assert_eq!(side_rows(&path), 1, "the row with no draft is gone");
        assert_eq!(revision_of(&store, 1), Some(7), "the row of a draft is not");
    }

    #[test]
    fn a_create_that_fails_after_its_row_was_written_leaves_no_row() {
        let directory = tempfile::tempdir().expect("a temporary directory");
        let path = directory.path().join("transfers.sqlite");
        let mut store = Store::open(&path, environment()).expect("opens");
        store
            .insert_draft(&a_draft(1, Some(0x0A), Some(7)), None, Some(1))
            .expect("the first draft is within the bound");

        // Refused at the bound of open drafts, before the row is written.
        let refused = store
            .insert_draft(&a_draft(2, Some(0x0A), Some(7)), None, Some(1))
            .expect_err("a second open draft is over the bound");
        assert!(
            matches!(refused, TransferError::QuotaExceeded { .. }),
            "{refused:?}"
        );
        assert_eq!(side_rows(&path), 1);

        // Refused for an ended session, after the row was written.
        end_a_session(&mut store);
        let mut towards_an_ended_session = a_draft(3, Some(0x0A), Some(7));
        towards_an_ended_session.session_id = Some(SessionId::new(Uuid::from_bytes([7; 16])));
        let refused = store
            .insert_draft(&towards_an_ended_session, None, None)
            .expect_err("a draft for an ended session is not made");
        assert!(
            matches!(refused, TransferError::SessionEnded),
            "{refused:?}"
        );
        assert_eq!(
            side_rows(&path),
            1,
            "the row the refused create wrote is gone"
        );
        assert!(store.draft(draft_id(3)).expect("reads").is_none());
    }

    #[test]
    fn a_review_snapshot_keeps_the_old_order_and_note_across_two_commits() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("transfers.sqlite");
        let mut writer = Store::open(&path, environment()).unwrap();
        let mut reader = Store::open(&path, environment()).unwrap();
        let draft = a_draft(1, None, None);
        let id = draft.draft_id;
        writer.insert_draft(&draft, None, None).unwrap();
        let mut revision = draft.revision;
        // These are journal rows only. No file data or read grants are needed.
        for n in [1_u8, 2] {
            let mut metadata = upload(n, u64::from(n));
            metadata.original_file_name = format!("file-{n}.png");
            writer.insert_upload(&metadata, None).unwrap();
            let row = BindingRow {
                draft_id: id,
                transfer_id: metadata.transfer_id,
                insertion_method: InsertionMethod::TypedSubmission,
                state: InsertionState::Recorded,
                upstream_evidence: None,
                failure_detail: None,
                grant_id: None,
                external_destination: None,
                bound_at_ms: TimestampMs::new(1001),
                ordinal: i64::from(n),
                binding_occurrence: Some(next_revision(revision).unwrap()),
                claimed_by: None,
                claim_grant: None,
            };
            revision = writer
                .bind_attachment(&row, revision, None, None, None, None, None)
                .unwrap()
                .unwrap();
        }
        let before = reader.draft_read(&actor(), id).unwrap();
        let tx = reader.connection.transaction().unwrap();
        let header = || {
            tx.query_row(
                "SELECT revision, text FROM drafts WHERE draft_id = ?1",
                params![uuid_sql(id.get())],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)),
            )
            .unwrap()
        };
        // Pin the WAL snapshot before the writer commits either change.
        assert_eq!(header(), (3, draft.text.clone()));
        let edited = writer
            .update_draft(id, revision, "edited note", TimestampMs::new(1002), None)
            .unwrap()
            .unwrap();
        let mut first = writer.bindings(id).unwrap().remove(0);
        first.ordinal = 3;
        first.bound_at_ms = TimestampMs::new(1003);
        let rebound = writer
            .bind_attachment(&first, edited, None, None, None, None, None)
            .unwrap()
            .unwrap();
        assert_eq!(header(), (3, draft.text));
        assert_eq!(review_draft(&tx, &actor(), id).unwrap(), before);
        tx.commit().unwrap();
        let current = reader.draft_read(&actor(), id).unwrap();
        assert_eq!(current.revision, rebound);
        assert_eq!(rebound.get(), 5);
        assert_eq!(
            current.files,
            [before.files[1].clone(), before.files[0].clone()]
        );
        assert_eq!(current.files[0].original_file_name, "file-2.png");
        assert_eq!(current.files[0].byte_len, U64::new(2));
        assert_eq!(reader.draft(id).unwrap().unwrap().text, "edited note");
    }

    #[test]
    fn a_missing_upload_fails_review_and_discard_without_shortening_the_list() {
        // A deliberately incomplete journal. Normal bindings always have an upload.
        let mut store = Store::in_memory(environment()).unwrap();
        let draft = a_draft(1, None, None);
        let id = draft.draft_id;
        store.insert_draft(&draft, None, None).unwrap();
        store
            .connection
            .execute(
                "INSERT INTO draft_attachments
            (draft_id, transfer_id, insertion_method, state, bound_at_ms, ordinal)
            VALUES (?1, ?2, 'typed_submission', 'recorded', 1001, 0)",
                params![uuid_sql(id.get()), uuid_sql(transfer(2).get())],
            )
            .unwrap();
        let before = store.bindings(id).unwrap();
        assert_eq!(before.len(), 1);
        assert!(matches!(
            store.draft_read(&actor(), id),
            Err(TransferError::StoreUnavailable { .. })
        ));
        for ids in [Vec::new(), vec![transfer(2)]] {
            let params = DraftDiscardParams {
                draft_id: id,
                expected_transfer_ids: Some(ids),
                expected_revision: Some(draft.revision),
            };
            assert!(matches!(
                store.discard_draft(&draft, &params, None),
                Err(TransferError::StoreUnavailable { .. })
            ));
            assert_eq!(store.bindings(id).unwrap(), before);
            assert_eq!(store.draft(id).unwrap().as_ref(), Some(&draft));
        }
    }

    #[test]
    fn a_discard_rejects_an_inconsistent_authorised_target() {
        // A synthetic discrepancy at the store boundary. Writers cannot retarget a draft.
        let mut store = Store::in_memory(environment()).unwrap();
        let draft = a_draft(1, None, None);
        store.insert_draft(&draft, None, None).unwrap();
        let params = DraftDiscardParams {
            draft_id: draft.draft_id,
            expected_transfer_ids: Some(Vec::new()),
            expected_revision: Some(draft.revision),
        };
        let other = Uuid::from_bytes([2; 16]);
        for field in 0..4 {
            let mut wrong = draft.clone();
            match field {
                0 => wrong.draft_id = draft_id(2),
                1 => wrong.environment_id = EnvironmentId::new(other),
                2 => wrong.session_id = Some(SessionId::new(other)),
                _ => wrong.application_instance_id = Some(ApplicationInstanceId::new(other)),
            }
            assert!(matches!(
                store.discard_draft(&wrong, &params, None),
                Err(TransferError::DraftConflict { .. })
            ));
            assert_eq!(store.draft(draft.draft_id).unwrap().as_ref(), Some(&draft));
        }
        store
            .discard_draft(&draft, &params, None)
            .expect("exact target");
    }

    #[test]
    fn a_discarded_draft_takes_its_row_with_it() {
        let directory = tempfile::tempdir().expect("a temporary directory");
        let path = directory.path().join("transfers.sqlite");
        let mut store = Store::open(&path, environment()).expect("opens");
        store
            .insert_draft(&a_draft(1, Some(0x0A), Some(7)), None, None)
            .expect("writes a draft");
        assert_eq!(side_rows(&path), 1);
        store
            .discard_draft(
                &a_draft(1, Some(0x0A), Some(7)),
                &kr_protocol::transfer::DraftDiscardParams {
                    draft_id: draft_id(1),
                    expected_transfer_ids: Some(Vec::new()),
                    expected_revision: Some(DraftRevision::new(1)),
                },
                None,
            )
            .expect("ends the draft");
        assert_eq!(side_rows(&path), 0);
    }

    #[test]
    fn a_journal_at_the_column_version_keeps_the_revisions_its_column_holds_and_moves_to_the_current_version()
     {
        let directory = tempfile::tempdir().expect("a temporary directory");
        let path = directory.path().join("transfers.sqlite");
        write_a_journal_at_the_column_version(
            &path,
            &[
                (1, Some(0x0A), Some(7)),
                (2, None, None),
                (3, Some(0x0A), Some(-1)),
                (4, Some(0x0A), None),
            ],
        );
        assert_eq!(recorded_version(&path), COLUMN_VERSION);

        let opened = Store::open(&path, environment());
        assert!(
            opened.is_ok(),
            "the step from the column version moves the journal forward and opens it: {:?}",
            opened.as_ref().err()
        );
        let store = opened.expect("opened");
        assert_eq!(recorded_version(&path), SCHEMA_VERSION);
        assert_eq!(revision_of(&store, 1), Some(7));
        assert_eq!(revision_of(&store, 2), None);
        assert_eq!(
            revision_of(&store, 3),
            Some(u64::MAX),
            "a revision above the signed range comes through whole"
        );
        assert_eq!(
            revision_of(&store, 4),
            None,
            "a draft with no revision is given none"
        );
        assert_eq!(side_rows(&path), 2);
        assert!(
            drafts_have_the_column(&path),
            "the column stays in the journal, unused: this build neither reads nor writes it"
        );
        drop(store);

        let again = Store::open(&path, environment()).expect("opens again");
        assert_eq!(
            revision_of(&again, 1),
            Some(7),
            "nothing is converted twice"
        );
    }

    /// Every row of every table of the journal at `path`, each rendered with SQLite's `quote`,
    /// the tables in name order and the rows in the order of their text.
    fn table_rows(path: &std::path::Path) -> Vec<(String, Vec<String>)> {
        let connection = rusqlite::Connection::open(path).expect("opens");
        let names: Vec<String> = connection
            .prepare(
                "SELECT name FROM sqlite_master
                  WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name",
            )
            .expect("prepares")
            .query_map([], |row| row.get(0))
            .expect("reads")
            .collect::<std::result::Result<_, _>>()
            .expect("names");
        names
            .into_iter()
            .map(|name| {
                let columns: Vec<String> = connection
                    .prepare(&format!("SELECT name FROM pragma_table_info('{name}')"))
                    .expect("prepares")
                    .query_map([], |row| row.get(0))
                    .expect("reads")
                    .collect::<std::result::Result<_, _>>()
                    .expect("columns");
                let rendered = columns
                    .iter()
                    .map(|column| format!("quote(\"{column}\")"))
                    .collect::<Vec<_>>()
                    .join(" || '|' || ");
                let rows = connection
                    .prepare(&format!("SELECT {rendered} FROM \"{name}\" ORDER BY 1"))
                    .expect("prepares")
                    .query_map([], |row| row.get(0))
                    .expect("reads the rows")
                    .collect::<std::result::Result<_, _>>()
                    .expect("rows");
                (name, rows)
            })
            .collect()
    }

    /// A journal at the current version and one at the column version, with no store of prompt
    /// markers beside either, as a release before the markers wrote them, both open with the store
    /// made empty at its version and its fence at nought. The open adds nothing to the journal's
    /// rows, and the revisions are those the step from the column version already gives.
    #[test]
    fn a_journal_at_the_current_or_the_column_version_opens_with_an_empty_store_of_prompt_markers()
    {
        for version in [SCHEMA_VERSION, COLUMN_VERSION] {
            let directory = tempfile::tempdir().expect("a temporary directory");
            let path = directory.path().join("transfers.sqlite");
            if version == COLUMN_VERSION {
                write_a_journal_at_the_column_version(
                    &path,
                    &[(1, Some(0x0A), Some(7)), (2, None, None)],
                );
                for suffix in ["", "-wal", "-shm"] {
                    let mut name = PromptMarkers::beside(&path).into_os_string();
                    name.push(suffix);
                    let _ = std::fs::remove_file(name);
                }
            } else {
                let mut store = Store::prepare(
                    rusqlite::Connection::open(&path).expect("opens"),
                    Revisions::open(&Revisions::beside(&path)),
                    PromptMarkers::in_memory(),
                    environment(),
                )
                .expect("makes a journal at the current version");
                store
                    .insert_draft(&a_draft(1, Some(0x0A), Some(7)), None, None)
                    .expect("writes a draft");
                store
                    .insert_draft(&a_draft(2, None, None), None, None)
                    .expect("writes a draft");
            }
            assert_eq!(recorded_version(&path), version);
            assert!(
                !PromptMarkers::beside(&path).exists(),
                "version {version}: no store of prompt markers beside the journal yet"
            );
            let before = table_rows(&path);

            let store = Store::open(&path, environment()).expect("opens");
            let side = rusqlite::Connection::open(PromptMarkers::beside(&path))
                .expect("the store of prompt markers is there");
            let read = |sql: &str| -> std::result::Result<i64, String> {
                side.query_row(sql, [], |row| row.get(0))
                    .map_err(|error| error.to_string())
            };
            assert_eq!(
                read("SELECT version FROM prompt_markers_schema"),
                Ok(crate::prompt_markers::SCHEMA_VERSION),
                "version {version}"
            );
            assert_eq!(
                read("SELECT COUNT(*) FROM prompt_markers"),
                Ok(0),
                "version {version}: the store is made empty"
            );
            assert_eq!(
                read("SELECT through_seq FROM prompt_marker_restart"),
                Ok(0),
                "version {version}: the fence reads nought"
            );
            // The open adds nothing to the journal and changes no value in it, except that the
            // step from the column version moves the recorded version to the current one.
            let mut expected = before;
            if version == COLUMN_VERSION {
                let versions = expected
                    .iter_mut()
                    .find(|(name, _)| name == "schema_version")
                    .expect("the journal records its version");
                versions.1 = vec![format!("{SCHEMA_VERSION}")];
            }
            assert_eq!(
                table_rows(&path),
                expected,
                "version {version}: the open of the store of markers changes no row of the journal"
            );
            assert_eq!(recorded_version(&path), SCHEMA_VERSION);
            assert_eq!(revision_of(&store, 1), Some(7), "version {version}");
            assert_eq!(revision_of(&store, 2), None, "version {version}");
            assert_eq!(side_rows(&path), 1, "version {version}");
            drop(store);
        }
    }

    #[test]
    fn the_step_from_the_column_version_fails_closed_when_the_store_of_revisions_is_closed() {
        let directory = tempfile::tempdir().expect("a temporary directory");
        let path = directory.path().join("transfers.sqlite");
        write_a_journal_at_the_column_version(&path, &[(1, Some(0x0A), Some(7))]);
        std::fs::write(
            crate::revisions::Revisions::beside(&path),
            b"these bytes are not a database, and are long enough to be read as a damaged one",
        )
        .expect("damages the store");

        let refused = Store::open(&path, environment()).expect_err("the open fails");
        let said = format!("{refused:?}");
        assert!(
            said.contains("draft-revisions.sqlite3"),
            "it names the store: {said}"
        );
        assert_eq!(
            recorded_version(&path),
            COLUMN_VERSION,
            "the version never moves with a revision lost"
        );
    }

    #[test]
    fn the_step_from_the_column_version_leaves_the_version_when_a_row_cannot_be_written() {
        let directory = tempfile::tempdir().expect("a temporary directory");
        let path = directory.path().join("transfers.sqlite");
        write_a_journal_at_the_column_version(&path, &[(1, Some(0x0A), Some(7))]);
        drop(Revisions::open(&Revisions::beside(&path)));
        rusqlite::Connection::open(Revisions::beside(&path))
            .expect("opens the store of binding revisions")
            .execute_batch(
                "CREATE TRIGGER refuse_the_row BEFORE INSERT ON draft_revisions
                 BEGIN SELECT RAISE(ABORT, 'the row cannot be written'); END;",
            )
            .expect("makes the store refuse a row");

        let refused = Store::open(&path, environment()).expect_err("the open fails");
        assert!(
            format!("{refused:?}").contains("the row cannot be written"),
            "the open failed at the row: {refused:?}"
        );
        assert_eq!(recorded_version(&path), COLUMN_VERSION);
        assert_eq!(side_rows(&path), 0);
    }

    #[test]
    fn a_stop_between_the_rows_and_the_version_repeats_the_step_with_the_same_rows() {
        let directory = tempfile::tempdir().expect("a temporary directory");
        let path = directory.path().join("transfers.sqlite");
        write_a_journal_at_the_column_version(&path, &[(1, Some(0x0A), Some(7))]);
        // The rows are written and the version has not moved: the state a stop between the two
        // leaves.
        let side = Revisions::open(&Revisions::beside(&path));
        side.keep(&[Kept {
            draft_id: draft_id(1),
            application_instance_id: ApplicationInstanceId::new(Uuid::from_bytes([0x0A; 16])),
            created_at_ms: TimestampMs::new(1000),
            agent_binding_revision: AgentBindingRevision::new(7),
        }])
        .expect("writes the row");
        drop(side);
        assert_eq!(recorded_version(&path), COLUMN_VERSION);

        let opened = Store::open(&path, environment());
        assert!(
            opened.is_ok(),
            "the step repeats with the rows that are there: {:?}",
            opened.as_ref().err()
        );
        let store = opened.expect("opened");
        assert_eq!(recorded_version(&path), SCHEMA_VERSION);
        assert_eq!(revision_of(&store, 1), Some(7));
        assert_eq!(side_rows(&path), 1);
    }

    #[test]
    fn a_new_store_reads_the_default_limits() {
        let store = Store::in_memory(environment()).expect("opens");
        let name = store
            .staging_name("0123456789abcdef0123456789abcdef", Limits::default())
            .expect("records a name");
        assert_eq!(name, "0123456789abcdef0123456789abcdef");
        assert_eq!(store.limits().expect("reads"), Limits::default());
    }

    #[test]
    fn a_recorded_staging_name_is_never_replaced() {
        let store = Store::in_memory(environment()).expect("opens");
        let first = store
            .staging_name("aaaa", Limits::default())
            .expect("records");
        let second = store
            .staging_name("bbbb", Limits::default())
            .expect("reads the first");
        assert_eq!(first, second);
    }

    #[test]
    fn limits_are_configurable_and_persist() {
        let store = Store::in_memory(environment()).expect("opens");
        store
            .staging_name("aaaa", Limits::default())
            .expect("records");
        let changed = Limits {
            max_file_len: 1024,
            max_staged_len: 4096,
            max_concurrent_transfers: 1,
        };
        store.set_limits(changed).expect("writes");
        assert_eq!(store.limits().expect("reads"), changed);
    }

    #[test]
    fn a_reservation_counts_against_the_environment_until_it_is_released() {
        let mut store = Store::in_memory(environment()).expect("opens");
        store
            .staging_name("aaaa", Limits::default())
            .expect("records");
        store.insert_upload(&upload(1, 4096), None).expect("writes");
        store.insert_upload(&upload(2, 2048), None).expect("writes");
        assert_eq!(store.staged_byte_len().expect("reads"), 6144);
        store
            .close_upload(
                transfer(2),
                UploadState::Cancelled,
                None,
                TimestampMs::new(2000),
                None,
            )
            .expect("writes");
        // Closing the row does not release the bytes; removing the payload does.
        assert_eq!(store.staged_byte_len().expect("reads"), 6144);
        store.release_payload(transfer(2)).expect("writes");
        assert_eq!(store.staged_byte_len().expect("reads"), 4096);
    }

    #[test]
    fn a_published_attachment_still_occupies_the_budget() {
        let mut store = Store::in_memory(environment()).expect("opens");
        store
            .staging_name("aaaa", Limits::default())
            .expect("records");
        store.insert_upload(&upload(1, 4096), None).expect("writes");
        store
            .begin_publish(
                transfer(1),
                &Publication {
                    content_digest: Digest256::from_bytes([1; 32]),
                    payload_identity: ObjectIdentity {
                        device: 1,
                        file_id: 2,
                    },
                    preview: None,
                    preview_unavailable: None,
                },
                TimestampMs::new(2000),
                None,
            )
            .expect("writes");
        store
            .complete_publish(transfer(1), TimestampMs::new(2000), TimestampMs::new(9000))
            .expect("writes");
        assert_eq!(store.staged_byte_len().expect("reads"), 4096);
        let row = store.upload(transfer(1)).expect("reads").expect("exists");
        assert_eq!(row.state, UploadState::Published);
        assert_eq!(row.expires_at_ms, TimestampMs::new(9000));
    }

    #[test]
    fn open_transfers_are_counted_for_the_authenticated_principal() {
        let mut store = Store::in_memory(environment()).expect("opens");
        store
            .staging_name("aaaa", Limits::default())
            .expect("records");
        // The device identifier a request carries is metadata. Changing it per request must not
        // give the same principal another allowance, so the count is per principal.
        let device = DeviceId::new(Uuid::from_bytes([7; 16]));
        let mut first = upload(1, 16);
        first.device_id = Some(device);
        let mut second = upload(2, 16);
        second.device_id = Some(DeviceId::new(Uuid::from_bytes([8; 16])));
        let mut third = upload(3, 16);
        third.device_id = None;
        store.insert_upload(&first, None).expect("writes");
        store.insert_upload(&second, None).expect("writes");
        store.insert_upload(&third, None).expect("writes");
        assert_eq!(store.open_transfers(&actor()).expect("reads"), 3);
        let other = ActorId::new("local:502").expect("a valid principal");
        assert_eq!(store.open_transfers(&other).expect("reads"), 0);
    }

    #[test]
    fn a_chunk_journal_reads_back_in_index_order() {
        let mut store = Store::in_memory(environment()).expect("opens");
        store
            .staging_name("aaaa", Limits::default())
            .expect("records");
        store.insert_upload(&upload(1, 3), None).expect("writes");
        for index in [2_u64, 0, 1] {
            store
                .record_chunk(
                    transfer(1),
                    ChunkDescriptor {
                        index: U64::new(index),
                        byte_len: U64::new(1),
                        digest: Digest256::from_bytes([index as u8; 32]),
                    },
                    TimestampMs::new(1000 + index),
                    None,
                )
                .expect("writes");
        }
        let chunks = store.chunks(transfer(1)).expect("reads");
        assert_eq!(chunks.len(), 3);
        assert_eq!(
            chunks
                .iter()
                .map(|chunk| chunk.index.get())
                .collect::<Vec<_>>(),
            vec![0, 1, 2]
        );
        assert_eq!(
            store
                .chunk(transfer(1), 1)
                .expect("reads")
                .expect("exists")
                .digest,
            Digest256::from_bytes([1; 32])
        );
        assert!(store.chunk(transfer(1), 9).expect("reads").is_none());
    }

    #[test]
    fn every_state_change_writes_an_outbox_row_in_the_same_transaction() {
        let mut store = Store::in_memory(environment()).expect("opens");
        store
            .staging_name("aaaa", Limits::default())
            .expect("records");
        store.insert_upload(&upload(1, 16), None).expect("writes");
        store
            .close_upload(
                transfer(1),
                UploadState::Invalidated,
                Some("a conflicting duplicate"),
                TimestampMs::new(2000),
                None,
            )
            .expect("writes");
        let events = store.events_after(0, 100).expect("reads");
        assert_eq!(
            events
                .iter()
                .map(|event| event.kind.as_str())
                .collect::<Vec<_>>(),
            vec!["upload.begun", "upload.invalidated"]
        );
        assert!(
            events
                .iter()
                .all(|event| event.subject == transfer(1).to_string())
        );
        store
            .connection
            .execute(
                "INSERT INTO cursors (consumer, sequence) VALUES (?1, ?2)",
                params!["attention", as_i64(events[0].sequence)],
            )
            .expect("writes");
        assert_eq!(
            store.cursor("attention").expect("reads"),
            events[0].sequence
        );
        assert_eq!(
            store
                .events_after(events[0].sequence, 100)
                .expect("reads")
                .len(),
            1
        );
    }

    #[test]
    fn an_invalidated_upload_records_why() {
        let mut store = Store::in_memory(environment()).expect("opens");
        store
            .staging_name("aaaa", Limits::default())
            .expect("records");
        store.insert_upload(&upload(1, 16), None).expect("writes");
        store
            .close_upload(
                transfer(1),
                UploadState::Invalidated,
                Some("chunk 3 arrived twice with different digests"),
                TimestampMs::new(2000),
                None,
            )
            .expect("writes");
        let row = store.upload(transfer(1)).expect("reads").expect("exists");
        assert_eq!(row.state, UploadState::Invalidated);
        assert_eq!(
            row.invalid_reason.as_deref(),
            Some("chunk 3 arrived twice with different digests")
        );
        // The bytes stay charged until the payload is gone, which is what stops a failed removal
        // from leaving a file nothing accounts for.
        assert!(row.cleanup_pending);
        assert_eq!(row.reserved_byte_len, 16);
        assert_eq!(
            store
                .uploads_needing_cleanup()
                .expect("reads")
                .iter()
                .map(|row| row.transfer_id)
                .collect::<Vec<_>>(),
            vec![transfer(1)]
        );
        store.release_payload(transfer(1)).expect("writes");
        let row = store.upload(transfer(1)).expect("reads").expect("exists");
        assert!(!row.cleanup_pending);
        assert_eq!(row.reserved_byte_len, 0);
        assert!(store.uploads_needing_cleanup().expect("reads").is_empty());
    }

    #[test]
    fn a_draft_advances_only_at_its_exact_revision() {
        let mut store = Store::in_memory(environment()).expect("opens");
        let draft_id = DraftId::new(Uuid::from_bytes([3; 16]));
        store
            .insert_draft(
                &DraftRow {
                    draft_id,
                    environment_id: environment(),
                    actor_id: actor(),
                    device_id: None,
                    session_id: None,
                    application_instance_id: None,
                    agent_binding_revision: None,
                    revision: DraftRevision::new(1),
                    state: DraftState::Open,
                    text: "first".to_owned(),
                    created_at_ms: TimestampMs::new(1000),
                    updated_at_ms: TimestampMs::new(1000),
                },
                None,
                None,
            )
            .expect("writes");
        assert_eq!(
            store
                .update_draft(
                    draft_id,
                    DraftRevision::new(9),
                    "second",
                    TimestampMs::new(2000),
                    None,
                )
                .expect("reads"),
            None
        );
        assert_eq!(
            store
                .update_draft(
                    draft_id,
                    DraftRevision::new(1),
                    "second",
                    TimestampMs::new(2000),
                    None,
                )
                .expect("writes"),
            Some(DraftRevision::new(2))
        );
        let row = store.draft(draft_id).expect("reads").expect("exists");
        assert_eq!(row.text, "second");
        assert_eq!(row.revision, DraftRevision::new(2));
    }

    #[test]
    fn the_record_of_a_paste_is_forgotten_with_the_actions_that_are_as_old() {
        let store = Store::in_memory(environment()).expect("opens");
        store
            .connection
            .execute(
                "INSERT INTO paste_settlements
                     (actor_id, action_id, session_id, draft_id, transfer_id, attempt,
                      payload_digest, product, foreground_group, outcome, draft_revision,
                      recorded_at_ms)
                 VALUES ('a', x'01', x'02', x'03', x'04', 0, x'05', 'claude-code', 1, 'pasted', 2,
                         1000)",
                [],
            )
            .expect("writes the record of a paste");
        assert!(
            store
                .has_actions_before(TimestampMs::new(2000))
                .expect("reads")
        );
        assert!(
            !store
                .has_actions_before(TimestampMs::new(500))
                .expect("reads")
        );
        assert_eq!(
            store
                .forget_actions_before(TimestampMs::new(500))
                .expect("forgets"),
            0,
            "a record that is not as old as the bound stays"
        );
        assert_eq!(
            store
                .forget_actions_before(TimestampMs::new(2000))
                .expect("forgets"),
            1
        );
        assert!(
            !store
                .has_actions_before(TimestampMs::new(2000))
                .expect("reads")
        );
    }

    #[test]
    fn a_retained_action_is_returned_to_the_same_actor_and_forgotten_on_schedule() {
        let store = Store::in_memory(environment()).expect("opens");
        let action_id = Uuid::from_bytes([4; 16]);
        let record = ActionRecord {
            method: "upload.finish".to_owned(),
            payload_digest: Digest256::from_bytes([5; 32]),
            result: Some(vec![1, 2, 3]),
            error_code: None,
            error_detail: None,
            recorded_at_ms: TimestampMs::new(1000),
        };
        store
            .record_action(&actor(), action_id, &record)
            .expect("writes");
        assert_eq!(
            store
                .retained_action(&actor(), action_id)
                .expect("reads")
                .expect("exists"),
            record
        );
        let other = ActorId::new("local:502").expect("a valid principal");
        assert!(
            store
                .retained_action(&other, action_id)
                .expect("reads")
                .is_none()
        );
        assert_eq!(
            store
                .forget_actions_before(TimestampMs::new(2000))
                .expect("writes"),
            1
        );
        assert!(
            store
                .retained_action(&actor(), action_id)
                .expect("reads")
                .is_none()
        );
    }

    #[test]
    fn a_failure_names_the_claim_it_fails() {
        let store = Store::in_memory(environment()).expect("opens");
        let action_id = Uuid::from_bytes([9; 16]);
        let claimed = Digest256::from_bytes([1; 32]);
        store
            .record_action(
                &actor(),
                action_id,
                &ActionRecord {
                    method: "upload.finish".to_owned(),
                    payload_digest: claimed,
                    result: None,
                    error_code: None,
                    error_detail: None,
                    recorded_at_ms: TimestampMs::new(1000),
                },
            )
            .expect("writes the claim");

        // Another request's refusal, under the same identifier and method but a different payload.
        // That claim is not this refusal's to answer, any more than its result would be.
        assert!(
            !store
                .fail_action(
                    &actor(),
                    action_id,
                    "upload.finish",
                    Digest256::from_bytes([2; 32]),
                    "ATTACHMENT_INTEGRITY",
                    "another request's refusal",
                )
                .expect("writes"),
        );
        assert!(
            !store
                .fail_action(
                    &actor(),
                    action_id,
                    "upload.cancel",
                    claimed,
                    "ATTACHMENT_INTEGRITY",
                    "another method's refusal",
                )
                .expect("writes"),
        );
        let other = ActorId::new("local:502").expect("a valid principal");
        assert!(
            !store
                .fail_action(
                    &other,
                    action_id,
                    "upload.finish",
                    claimed,
                    "ATTACHMENT_INTEGRITY",
                    "another actor's refusal",
                )
                .expect("writes"),
        );
        assert_eq!(
            store
                .retained_action(&actor(), action_id)
                .expect("reads")
                .expect("exists")
                .error_code,
            None,
            "the claim is still open"
        );

        // Its own refusal fills it, and nothing replaces what is recorded afterwards.
        assert!(
            store
                .fail_action(
                    &actor(),
                    action_id,
                    "upload.finish",
                    claimed,
                    "ATTACHMENT_INTEGRITY",
                    "these are not the bytes that were verified",
                )
                .expect("writes"),
        );
        let record = store
            .retained_action(&actor(), action_id)
            .expect("reads")
            .expect("exists");
        assert_eq!(record.error_code.as_deref(), Some("ATTACHMENT_INTEGRITY"));
        assert_eq!(
            record.error_detail.as_deref(),
            Some("these are not the bytes that were verified")
        );
        assert!(
            !store
                .fail_action(
                    &actor(),
                    action_id,
                    "upload.finish",
                    claimed,
                    "RESOURCE_UNAVAILABLE",
                    "a later refusal",
                )
                .expect("writes"),
        );
        assert!(
            !store
                .complete_action(&actor(), action_id, "upload.finish", claimed, &[7])
                .expect("writes"),
        );
    }

    #[test]
    fn a_scope_records_the_identity_its_grant_was_made_for() {
        let store = Store::in_memory(environment()).expect("opens");
        let scope_id = GrantId::new(Uuid::from_bytes([6; 16]));
        let row = ScopeRow {
            scope_id,
            environment_id: environment(),
            root_path: "/work/project".to_owned(),
            root: RecordedIdentity::from_parts(17, 4242, Some(FilesystemId::from_u64(99))),
            purpose: "diff review".to_owned(),
            revoked: false,
        };
        store.register_scope(&row).expect("writes");
        assert_eq!(store.scope(scope_id).expect("reads").expect("exists"), row);
        store.revoke_scope(scope_id).expect("writes");
        assert!(
            store
                .scope(scope_id)
                .expect("reads")
                .expect("exists")
                .revoked
        );
    }

    #[test]
    fn a_snapshot_records_its_chunk_layout_with_it() {
        let mut store = Store::in_memory(environment()).expect("opens");
        store
            .staging_name("aaaa", Limits::default())
            .expect("records");
        let chunks = vec![ChunkDescriptor {
            index: U64::new(0),
            byte_len: U64::new(8),
            digest: Digest256::from_bytes([8; 32]),
        }];
        let row = SnapshotRow {
            transfer_id: transfer(5),
            environment_id: environment(),
            actor_id: actor(),
            device_id: None,
            scope_id: Some(GrantId::new(Uuid::from_bytes([6; 16]))),
            source_transfer_id: None,
            immutability: DownloadImmutability::StagedSnapshot,
            source_label: "notes.txt".to_owned(),
            stored_name: Some("0505.txt".to_owned()),
            byte_len: 8,
            content_digest: Digest256::from_bytes([9; 32]),
            reserved_byte_len: 8,
            state: SnapshotState::Open,
            cleanup_pending: false,
            failure_reason: None,
            source_identity: Some(ObjectIdentity {
                device: 3,
                file_id: 9,
            }),
            source_modified_ms: Some(1234),
            created_at_ms: TimestampMs::new(1000),
            expires_at_ms: TimestampMs::new(2000),
            offer: None,
        };
        store.insert_snapshot(&row, &chunks).expect("writes");
        assert_eq!(
            store.snapshot(transfer(5)).expect("reads").expect("exists"),
            row
        );
        assert_eq!(store.snapshot_chunks(transfer(5)).expect("reads"), chunks);
        assert_eq!(store.staged_byte_len().expect("reads"), 8);
        assert!(
            store
                .close_snapshot(
                    transfer(5),
                    SnapshotState::Failed,
                    Some("the source changed while it was staged"),
                    TimestampMs::new(3000),
                )
                .expect("writes")
        );
        // Closing keeps the charge; removing the payload releases it, exactly as an upload does.
        assert_eq!(store.staged_byte_len().expect("reads"), 8);
        assert_eq!(
            store
                .snapshots_needing_cleanup()
                .expect("reads")
                .iter()
                .map(|row| row.transfer_id)
                .collect::<Vec<_>>(),
            vec![transfer(5)]
        );
        store.release_snapshot_payload(transfer(5)).expect("writes");
        assert_eq!(store.staged_byte_len().expect("reads"), 0);
        assert!(store.snapshots_needing_cleanup().expect("reads").is_empty());
        // A second close finds nothing to change.
        assert!(
            !store
                .close_snapshot(
                    transfer(5),
                    SnapshotState::Released,
                    None,
                    TimestampMs::new(4000),
                )
                .expect("writes")
        );
        assert_eq!(
            store
                .snapshot(transfer(5))
                .expect("reads")
                .expect("exists")
                .state,
            SnapshotState::Failed
        );
    }

    #[test]
    fn a_store_from_a_later_schema_is_refused_rather_than_read() {
        let directory = tempfile::tempdir().expect("a temporary directory");
        let path = directory.path().join("transfers.sqlite");
        {
            let store = Store::open(&path, environment()).expect("opens");
            store
                .connection
                .execute("UPDATE schema_version SET version = ?1", params![99])
                .expect("writes");
        }
        assert!(Store::open(&path, environment()).is_err());
    }
}

/// A store whose previous holder is still letting go of its index opens at once, and holds what that
/// holder committed; the journal's and the store of binding revisions beside it, which a daemon
/// opens together. On Windows a process that is ending releases its locks on a store's
/// write-ahead index before the system removes its mapping of it, and the next process to open the
/// store in that interval gets the store: SQLite clears the start of an index it cannot truncate
/// and goes on.
#[cfg(all(test, windows))]
mod a_previous_holder_that_is_letting_go {
    use super::*;

    #[test]
    fn the_open_succeeds_and_reads_what_the_previous_holder_committed() {
        let directory = tempfile::tempdir().expect("a directory");
        let path = directory.path().join("transfers.sqlite3");
        let environment_id = EnvironmentId::new(kr_ipc::new_uuid());
        kr_flush::release::assert_an_open_succeeds_while_a_holder_maps_the_index(&path, || {
            Store::open(&path, environment_id).map(drop)
        });
    }

    /// The store of binding revisions has an index of its own. A side store that did not open would
    /// stay closed until the daemon restarts, and every draft would read as one that holds no
    /// revision, so the case asserts, in its own opener, the revision that the open reads back while
    /// the index is held: a store that is closed there fails this assertion, and not the helper's.
    #[test]
    fn the_store_of_binding_revisions_opens_and_reads_back_what_the_previous_holder_committed() {
        let directory = tempfile::tempdir().expect("a directory");
        let journal = directory.path().join("transfers.sqlite3");
        let side = Revisions::beside(&journal);
        let draft = DraftId::new(Uuid::from_bytes([1; 16]));
        let application = ApplicationInstanceId::new(Uuid::from_bytes([0x0A; 16]));
        let made = TimestampMs::new(1000);
        Revisions::open(&side)
            .keep(&[Kept {
                draft_id: draft,
                application_instance_id: application,
                created_at_ms: made,
                agent_binding_revision: AgentBindingRevision::new(7),
            }])
            .expect("commits a revision");
        kr_flush::release::assert_an_open_succeeds_while_a_holder_maps_the_index(
            &side,
            || -> std::result::Result<(), std::convert::Infallible> {
                let read = Revisions::open(&side).read(draft, application, made);
                assert_eq!(
                    read,
                    Some(AgentBindingRevision::new(7)),
                    "the store of binding revisions reads back what its previous holder committed"
                );
                Ok(())
            },
        );
    }
}

/// The rows of a snapshot of an offered file: their life on two clocks, their one live place for one
/// offer, the mark an end from outside sets, and what a close leaves of them.
#[cfg(test)]
mod offer_rows {
    use super::*;
    use crate::clock::{BootReading, ManualClock};

    const MINUTE: u64 = 60_000;
    const BEGUN_AT: u64 = 1_000_000;

    fn environment() -> EnvironmentId {
        EnvironmentId::new(Uuid::from_bytes([1; 16]))
    }

    fn actor() -> ActorId {
        ActorId::new("local:501").expect("a valid principal")
    }

    fn transfer(byte: u8) -> TransferId {
        TransferId::new(Uuid::from_bytes([byte; 16]))
    }

    fn offer(byte: u8) -> OfferId {
        OfferId::new(Uuid::from_bytes([byte; 16]))
    }

    fn reading(wall: u64, epoch: u64, boot: u64) -> Reading {
        Reading {
            wall: TimestampMs::new(wall),
            boot: Some(BootReading {
                epoch: BootEpoch::new(epoch),
                elapsed_ms: boot,
            }),
        }
    }

    /// The reading of the begin: wall one million, boot 1, counter 500.
    fn begun() -> Reading {
        reading(BEGUN_AT, 1, 500)
    }

    /// The reading `minutes` after the begin, on both clocks, in the same boot.
    fn after(minutes: u64) -> Reading {
        reading(BEGUN_AT + minutes * MINUTE, 1, 500 + minutes * MINUTE)
    }

    fn clock_after(minutes: u64) -> ManualClock {
        let clock = ManualClock::new(BEGUN_AT);
        clock.set_boot(1, 500);
        clock.advance(minutes * MINUTE);
        clock
    }

    fn a_row(byte: u8, offer_byte: u8, byte_len: u64, at: &Reading) -> SnapshotRow {
        let (facts, expires_at_ms) = OfferRow::begun(
            SessionId::new(Uuid::from_bytes([0x51; 16])),
            offer(offer_byte),
            QuestionId::new(Uuid::from_bytes([0x52; 16])),
            at,
        );
        SnapshotRow {
            transfer_id: transfer(byte),
            environment_id: environment(),
            actor_id: actor(),
            device_id: None,
            scope_id: None,
            source_transfer_id: None,
            immutability: DownloadImmutability::StagedSnapshot,
            source_label: offer(offer_byte).to_string(),
            stored_name: Some(format!("{byte:032x}")),
            byte_len,
            content_digest: Digest256::from_bytes([0; 32]),
            reserved_byte_len: byte_len,
            state: SnapshotState::Reserving,
            cleanup_pending: false,
            failure_reason: None,
            source_identity: None,
            source_modified_ms: Some(5),
            created_at_ms: at.wall,
            expires_at_ms,
            offer: Some(facts),
        }
    }

    fn a_chunk(len: u64) -> ChunkDescriptor {
        ChunkDescriptor {
            index: U64::new(0),
            byte_len: U64::new(len),
            digest: Digest256::from_bytes([7; 32]),
        }
    }

    fn reserve(store: &mut Store, row: &SnapshotRow, at: &Reading) -> Result<usize> {
        store.reserve_offer_snapshot(row, at, &mut |_| true)
    }

    /// Reserves a row and moves it to serving at the begin.
    fn an_open_row(store: &mut Store, byte: u8, offer_byte: u8, len: u64) {
        reserve(store, &a_row(byte, offer_byte, len, &begun()), &begun()).expect("reserves");
        assert!(
            store
                .open_offer_snapshot_row(
                    transfer(byte),
                    Digest256::from_bytes([9; 32]),
                    &[a_chunk(len)],
                    &begun()
                )
                .expect("flips"),
            "the row serves"
        );
    }

    #[test]
    fn a_row_of_an_offer_ends_on_either_clock_of_the_boot_it_was_made_in() {
        let row = a_row(1, 1, 10, &begun());
        assert!(!row.life_ended(&after(14)));
        assert!(
            row.life_ended(&reading(BEGUN_AT + 16 * MINUTE, 1, 500 + 14 * MINUTE)),
            "the wall clock passed the end while the counter had not: a step forward"
        );
        assert!(
            row.life_ended(&reading(BEGUN_AT, 1, 500 + 16 * MINUTE)),
            "the counter passed the end while the wall clock had not: a step back"
        );
        assert!(
            !row.life_ended(&reading(BEGUN_AT, 2, 500 + 16 * MINUTE)),
            "a reading of another boot says nothing of this row's counter"
        );
        let unvouched = Reading {
            wall: TimestampMs::new(BEGUN_AT),
            boot: None,
        };
        assert!(!row.life_ended(&unvouched));
        assert!(row.life_ended(&Reading {
            wall: TimestampMs::new(BEGUN_AT + 16 * MINUTE),
            boot: None
        }));
        let mut plain = row;
        plain.offer = None;
        assert!(
            !plain.life_ended(&reading(BEGUN_AT, 1, 500 + 16 * MINUTE)),
            "a row of no offer ends by its wall expiry alone"
        );
        assert!(plain.life_ended(&after(15)));
    }

    #[test]
    fn the_ceiling_ends_a_row_on_either_clock_whatever_chunks_did() {
        let row = a_row(1, 1, 10, &begun());
        let mut renewed = row.clone();
        let life = row.renewed_life(&after(119)).expect("renews at minute 119");
        renewed.expires_at_ms = life.expires_at_ms;
        if let Some(boot) = renewed.offer.as_mut().and_then(|offer| offer.boot.as_mut()) {
            boot.expires_ms = life.expires_boot_ms;
        }
        assert!(!renewed.life_ended(&after(119)));
        assert!(renewed.life_ended(&after(121)));
        assert!(renewed.life_ended(&reading(BEGUN_AT + 121 * MINUTE, 1, 500)));
        assert!(renewed.life_ended(&reading(BEGUN_AT, 1, 500 + 121 * MINUTE)));

        // The renewal stops at the ceiling, so a renewed row's idle ends are the ceilings and the
        // tests above cannot tell which test ended it. A row whose idle ends stand past its
        // ceilings is ended by the ceiling alone, on each clock.
        let mut later = row.clone();
        later.expires_at_ms = TimestampMs::new(BEGUN_AT + 130 * MINUTE);
        if let Some(boot) = later.offer.as_mut().and_then(|offer| offer.boot.as_mut()) {
            boot.expires_ms = 500 + 130 * MINUTE;
        }
        assert!(!later.life_ended(&after(119)));
        assert!(
            later.life_ended(&reading(BEGUN_AT + 121 * MINUTE, 1, 500)),
            "the ceiling on the wall clock"
        );
        assert!(
            later.life_ended(&reading(BEGUN_AT, 1, 500 + 121 * MINUTE)),
            "the ceiling on the boot's counter"
        );
    }

    #[test]
    fn a_chunk_gives_fifteen_minutes_more_and_never_passes_the_ceiling() {
        let row = a_row(1, 1, 10, &begun());
        let at_14 = row.renewed_life(&after(14)).expect("renews");
        assert_eq!(
            at_14.expires_at_ms,
            TimestampMs::new(BEGUN_AT + 29 * MINUTE)
        );
        assert_eq!(at_14.expires_boot_ms, 500 + 29 * MINUTE);
        let at_110 = row.renewed_life(&after(110)).expect("renews");
        assert_eq!(
            at_110.expires_at_ms,
            TimestampMs::new(BEGUN_AT + 120 * MINUTE)
        );
        assert_eq!(at_110.expires_boot_ms, 500 + 120 * MINUTE);
    }

    #[test]
    fn a_row_of_another_boot_or_with_no_counter_is_never_renewed() {
        let row = a_row(1, 1, 10, &begun());
        assert_eq!(row.renewed_life(&reading(BEGUN_AT, 2, 0)), None);
        assert_eq!(
            row.renewed_life(&Reading {
                wall: TimestampMs::new(BEGUN_AT),
                boot: None
            }),
            None
        );
        let unvouched = a_row(
            2,
            2,
            10,
            &Reading {
                wall: TimestampMs::new(BEGUN_AT),
                boot: None,
            },
        );
        assert!(unvouched.offer.as_ref().is_some_and(|o| o.boot.is_none()));
        assert_eq!(unvouched.renewed_life(&begun()), None);
    }

    #[test]
    fn a_row_of_an_offer_reads_back_whole_and_a_close_clears_its_digests() {
        let mut store = Store::in_memory(environment()).expect("opens");
        an_open_row(&mut store, 1, 0x87, 10);
        let row = store.snapshot(transfer(1)).expect("reads").expect("a row");
        assert_eq!(row.state, SnapshotState::Open);
        assert_eq!(row.content_digest, Digest256::from_bytes([9; 32]));
        let facts = row.offer.clone().expect("an offer's facts");
        assert_eq!(facts.offer_id, offer(0x87));
        let stored: Vec<u8> = store
            .connection
            .query_row("SELECT offer_id FROM snapshots", [], |row| row.get(0))
            .expect("the offer identifier is a blob");
        assert_eq!(stored, [0x87; 16]);
        assert_eq!(facts.cancelled_at_ms, None);
        assert!(facts.boot.is_some());
        assert_eq!(store.snapshot_chunks(transfer(1)).expect("reads").len(), 1);

        assert!(
            store
                .close_snapshot(
                    transfer(1),
                    SnapshotState::Released,
                    None,
                    TimestampMs::new(5)
                )
                .expect("closes")
        );
        let closed = store.snapshot(transfer(1)).expect("reads").expect("a row");
        assert_eq!(closed.state, SnapshotState::Released);
        assert_eq!(
            closed.content_digest,
            Digest256::from_bytes([0; 32]),
            "the whole-file digest is gone"
        );
        assert!(
            store
                .snapshot_chunks(transfer(1))
                .expect("reads")
                .is_empty(),
            "the chunk digests are gone"
        );
        assert_eq!(
            closed.offer,
            Some(facts),
            "the row keeps what it was made for"
        );
    }

    /// A boot identity above the largest signed number, which about half of all boots have.
    const HIGH_BOOT: u64 = 0xF1E2_D3C4_B5A6_9788;

    #[test]
    fn a_boot_identity_with_its_highest_bit_set_is_stored_and_read_back_whole() {
        assert!(HIGH_BOOT > i64::MAX as u64);
        let mut store = Store::in_memory(environment()).expect("opens");
        let at = reading(BEGUN_AT, HIGH_BOOT, 500);
        reserve(&mut store, &a_row(1, 1, 10, &at), &at).expect("reserves");
        let row = store.snapshot(transfer(1)).expect("reads").expect("a row");
        let life = row
            .offer
            .as_ref()
            .and_then(|offer| offer.boot)
            .expect("a life on the boot's counter");
        assert_eq!(life.epoch, BootEpoch::new(HIGH_BOOT));
        assert_eq!(life.expires_ms, 500 + 15 * MINUTE);
        assert_eq!(life.ceiling_ms, 500 + 120 * MINUTE);

        // The row read back ends on the counter of its own boot, with the wall clock set back.
        assert!(!row.life_ended(&reading(BEGUN_AT, HIGH_BOOT, 500 + 14 * MINUTE)));
        assert!(row.life_ended(&reading(BEGUN_AT, HIGH_BOOT, 500 + 16 * MINUTE)));
        assert!(
            !row.life_ended(&reading(BEGUN_AT, HIGH_BOOT - 1, 500 + 16 * MINUTE)),
            "another boot with a high identity is not this boot"
        );
        // A chunk renews it in its own boot.
        let renewed = row
            .renewed_life(&reading(
                BEGUN_AT + 14 * MINUTE,
                HIGH_BOOT,
                500 + 14 * MINUTE,
            ))
            .expect("the row's own boot renews it");
        assert_eq!(renewed.expires_boot_ms, 500 + 29 * MINUTE);
        assert_eq!(
            row.renewed_life(&reading(BEGUN_AT, HIGH_BOOT - 1, 500)),
            None
        );
    }

    #[test]
    fn a_journal_held_before_its_migration_ends_takes_no_row_of_an_offer_until_it_is_settled() {
        let directory = tempfile::tempdir().expect("a temporary directory");
        let path = directory.path().join("transfers.sqlite");
        drop(Store::open(&path, environment()).expect("creates the journal"));
        // The journal as an earlier build left it: its sessions are owed their settling, so a
        // start brings its columns forward and keeps its version.
        rusqlite::Connection::open(&path)
            .expect("opens the journal")
            .execute(
                "UPDATE schema_version SET version = ?1",
                [UNSETTLED_VERSION],
            )
            .expect("puts the version back");
        let mut store = Store::open(&path, environment()).expect("opens the held journal");
        let recorded: i64 = store
            .connection
            .query_row("SELECT version FROM schema_version", [], |row| row.get(0))
            .expect("reads the version");
        assert_eq!(recorded, UNSETTLED_VERSION, "the open leaves it held");

        let removed = std::cell::Cell::new(0_u32);
        let refused =
            store.reserve_offer_snapshot(&a_row(1, 1, 10, &begun()), &begun(), &mut |_| {
                removed.set(removed.get() + 1);
                true
            });
        assert!(
            matches!(refused, Err(TransferError::StoreUnavailable { .. })),
            "{refused:?}"
        );
        assert_eq!(removed.get(), 0, "a refusal releases nothing");
        assert!(store.snapshot(transfer(1)).expect("reads").is_none());
        assert_eq!(staged_bytes_in(&store.connection).expect("sums"), 0);

        store
            .settle_unseen_prompt_sessions(TimestampMs::new(2000))
            .expect("settles");
        reserve(&mut store, &a_row(1, 1, 10, &begun()), &begun()).expect("takes it after");
        assert!(store.snapshot(transfer(1)).expect("reads").is_some());
        assert_eq!(staged_bytes_in(&store.connection).expect("sums"), 10);
    }

    #[test]
    fn a_close_leaves_the_digests_of_a_row_that_belongs_to_no_offer() {
        let mut store = Store::in_memory(environment()).expect("opens");
        let mut plain = a_row(1, 1, 10, &begun());
        plain.offer = None;
        plain.source_label = "a plain source".to_owned();
        store
            .insert_snapshot(&plain, &[a_chunk(10)])
            .expect("writes");
        assert!(
            store
                .open_snapshot_row(
                    transfer(1),
                    Digest256::from_bytes([9; 32]),
                    &[a_chunk(10)],
                    TimestampMs::new(5)
                )
                .expect("flips")
        );
        store
            .close_snapshot(
                transfer(1),
                SnapshotState::Released,
                None,
                TimestampMs::new(6),
            )
            .expect("closes");
        let closed = store.snapshot(transfer(1)).expect("reads").expect("a row");
        assert_eq!(closed.content_digest, Digest256::from_bytes([9; 32]));
        assert_eq!(store.snapshot_chunks(transfer(1)).expect("reads").len(), 1);
    }

    #[test]
    fn a_reservation_releases_the_devices_ended_rows_before_it_counts_places() {
        let mut store = Store::in_memory(environment()).expect("opens");
        an_open_row(&mut store, 1, 1, 10);
        an_open_row(&mut store, 2, 2, 10);
        let refused = reserve(&mut store, &a_row(3, 3, 10, &begun()), &begun());
        assert!(
            matches!(refused, Err(TransferError::Concurrency { .. })),
            "two places are taken: {refused:?}"
        );
        let later = after(16);
        let mut removed = Vec::new();
        let reserved = store.reserve_offer_snapshot(&a_row(3, 3, 10, &later), &later, &mut |row| {
            removed.push(row.transfer_id);
            true
        });
        assert_eq!(
            reserved.as_ref().ok(),
            Some(&2),
            "the row is reserved and both ended rows are released in the same call: {reserved:?}"
        );
        removed.sort_by_key(|id| id.get());
        assert_eq!(removed, vec![transfer(1), transfer(2)]);
        assert_eq!(
            store.staged_byte_len().expect("sums"),
            10,
            "the released rows' charges were given back before the new row was charged"
        );
    }

    #[test]
    fn a_release_whose_removal_fails_keeps_its_charge_for_a_retry() {
        let mut store = Store::in_memory(environment()).expect("opens");
        an_open_row(&mut store, 1, 1, 10);
        let later = after(16);
        store
            .reserve_offer_snapshot(&a_row(2, 2, 10, &later), &later, &mut |_| false)
            .expect("reserves");
        assert_eq!(store.staged_byte_len().expect("sums"), 20);
        let pending = store.snapshots_needing_cleanup().expect("reads");
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].transfer_id, transfer(1));
    }

    #[test]
    fn a_refusal_after_a_release_keeps_the_release() {
        let mut store = Store::in_memory(environment()).expect("opens");
        an_open_row(&mut store, 1, 1, 10);
        let later = after(16);
        let refused =
            store.reserve_offer_snapshot(&a_row(2, 2, u64::MAX / 2, &later), &later, &mut |_| true);
        assert!(
            matches!(refused, Err(TransferError::QuotaExceeded { .. })),
            "{refused:?}"
        );
        let released = store.snapshot(transfer(1)).expect("reads").expect("a row");
        assert_eq!(released.state, SnapshotState::Expired);
        assert_eq!(released.reserved_byte_len, 0);
    }

    #[test]
    fn two_reservations_for_one_offer_past_a_barrier_leave_one_row() {
        let directory = tempfile::tempdir().expect("a temporary directory");
        let path = directory.path().join("transfers.sqlite");
        drop(Store::open(&path, environment()).expect("makes the journal"));
        let stores = [
            Store::open(&path, environment()).expect("opens"),
            Store::open(&path, environment()).expect("opens"),
        ];
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        let handles: Vec<_> = stores
            .into_iter()
            .zip([1_u8, 2_u8])
            .map(|(mut store, byte)| {
                let barrier = std::sync::Arc::clone(&barrier);
                std::thread::spawn(move || {
                    barrier.wait();
                    reserve(&mut store, &a_row(byte, 9, 10, &begun()), &begun())
                })
            })
            .collect();
        let results: Vec<_> = handles
            .into_iter()
            .map(|handle| handle.join().expect("a thread"))
            .collect();
        assert_eq!(
            results.iter().filter(|result| result.is_ok()).count(),
            1,
            "{results:?}"
        );
        assert!(
            results
                .iter()
                .any(|result| matches!(result, Err(TransferError::Concurrency { .. }))),
            "the other one is refused as a live snapshot of this offer: {results:?}"
        );
        let store = Store::open(&path, environment()).expect("opens");
        let live = store
            .live_offer_snapshot(&actor(), offer(9))
            .expect("reads")
            .expect("a live row");
        assert_eq!(live.state, SnapshotState::Reserving);
        let reserving = store
            .snapshots_in(SnapshotState::Reserving)
            .expect("reads")
            .len();
        assert_eq!(reserving, 1);
    }

    #[test]
    fn an_end_from_outside_marks_a_reserving_row_and_leaves_its_task_the_payload_and_the_charge() {
        let mut store = Store::in_memory(environment()).expect("opens");
        reserve(&mut store, &a_row(1, 1, 10, &begun()), &begun()).expect("reserves");
        let cancelled = store
            .cancel_offer_snapshots(OfferScope::Offer(offer(1)), TimestampMs::new(7))
            .expect("marks");
        assert_eq!(cancelled.staging, vec![transfer(1)]);
        assert!(cancelled.released.is_empty());
        assert!(
            !store
                .open_offer_snapshot_row(
                    transfer(1),
                    Digest256::from_bytes([9; 32]),
                    &[a_chunk(10)],
                    &begun()
                )
                .expect("flips"),
            "the conditional flip fails once the row is marked"
        );
        let row = store.snapshot(transfer(1)).expect("reads").expect("a row");
        assert_eq!(row.state, SnapshotState::Reserving);
        assert_eq!(row.reserved_byte_len, 10, "the charge stays with the task");
        assert!(
            !row.cleanup_pending,
            "no payload is left for anyone else to remove"
        );
        assert_eq!(
            row.offer.and_then(|facts| facts.cancelled_at_ms),
            Some(TimestampMs::new(7))
        );
        assert_eq!(
            store.offer_work_outstanding().expect("counts"),
            OfferWork {
                staging: 1,
                removing: 0
            }
        );
    }

    #[test]
    fn an_end_from_outside_closes_open_rows_of_its_offer_or_session_and_no_others() {
        let mut store = Store::in_memory(environment()).expect("opens");
        an_open_row(&mut store, 1, 1, 10);
        an_open_row(&mut store, 2, 2, 10);
        let by_offer = store
            .cancel_offer_snapshots(OfferScope::Offer(offer(1)), TimestampMs::new(7))
            .expect("ends");
        assert_eq!(by_offer.released.len(), 1);
        assert_eq!(by_offer.released[0].transfer_id, transfer(1));
        let kept = store.snapshot(transfer(2)).expect("reads").expect("a row");
        assert_eq!(kept.state, SnapshotState::Open);
        let by_session = store
            .cancel_offer_snapshots(
                OfferScope::Session(SessionId::new(Uuid::from_bytes([0x51; 16]))),
                TimestampMs::new(8),
            )
            .expect("ends");
        assert_eq!(by_session.released.len(), 1);
        assert_eq!(by_session.released[0].transfer_id, transfer(2));
        let released = store.snapshot(transfer(1)).expect("reads").expect("a row");
        assert_eq!(released.state, SnapshotState::Released);
        assert!(
            released.cleanup_pending,
            "the payload of a closed row is still to be removed, and its charge stays until then"
        );
    }

    #[test]
    fn the_pass_closes_only_what_has_ended_and_a_chunk_that_moved_the_end_wins() {
        let mut store = Store::in_memory(environment()).expect("opens");
        an_open_row(&mut store, 1, 1, 10);
        let reason = Some("this snapshot outlived its expiry");
        assert!(matches!(
            store
                .renew_offer_snapshot(transfer(1), &clock_after(14))
                .expect("reads"),
            Renewal::Live(_)
        ));
        assert!(
            !store
                .close_snapshot_if_ended(transfer(1), SnapshotState::Expired, reason, &after(16))
                .expect("tries"),
            "a chunk at minute 14 moved the end to minute 29"
        );
        assert!(
            store
                .close_snapshot_if_ended(transfer(1), SnapshotState::Expired, reason, &after(30))
                .expect("closes")
        );
        assert!(matches!(
            store
                .renew_offer_snapshot(transfer(1), &clock_after(31))
                .expect("reads"),
            Renewal::NotOpen(_)
        ));
    }

    #[test]
    fn a_read_after_the_end_answers_ended_and_renews_nothing() {
        let mut store = Store::in_memory(environment()).expect("opens");
        an_open_row(&mut store, 1, 1, 10);
        assert!(matches!(
            store
                .renew_offer_snapshot(transfer(1), &clock_after(16))
                .expect("reads"),
            Renewal::Ended(_, at) if at == after(16)
        ));
        assert!(matches!(
            store
                .renew_offer_snapshot(transfer(9), &clock_after(1))
                .expect("reads"),
            Renewal::Missing
        ));
        let row = store.snapshot(transfer(1)).expect("reads").expect("a row");
        assert_eq!(row.expires_at_ms, TimestampMs::new(BEGUN_AT + 15 * MINUTE));
    }

    #[test]
    fn a_journal_of_the_version_before_offers_gains_the_columns_and_keeps_its_rows_and_expiry() {
        let directory = tempfile::tempdir().expect("a temporary directory");
        let path = directory.path().join("transfers.sqlite");
        let connection = rusqlite::Connection::open(&path).expect("opens");
        connection
            .execute_batch(&format!(
                "CREATE TABLE schema_version (version INTEGER NOT NULL);
                 INSERT INTO schema_version (version) VALUES ({BEFORE_OFFERS_VERSION});
                 CREATE TABLE ended_sessions (session_id BLOB PRIMARY KEY, ended_at_ms INTEGER NOT NULL);
                 CREATE TABLE snapshots (
                     transfer_id BLOB PRIMARY KEY, environment_id BLOB NOT NULL,
                     actor_id TEXT NOT NULL, device_id BLOB, scope_id BLOB,
                     source_transfer_id BLOB, immutability TEXT NOT NULL,
                     source_label TEXT NOT NULL, stored_name TEXT, byte_len INTEGER NOT NULL,
                     content_digest BLOB NOT NULL, reserved_byte_len INTEGER NOT NULL,
                     state TEXT NOT NULL, cleanup_pending INTEGER NOT NULL DEFAULT 0,
                     failure_reason TEXT, source_device INTEGER, source_file_id INTEGER,
                     source_modified_ms INTEGER, created_at_ms INTEGER NOT NULL,
                     expires_at_ms INTEGER NOT NULL);
                 INSERT INTO snapshots (transfer_id, environment_id, actor_id, immutability,
                                        source_label, byte_len, content_digest,
                                        reserved_byte_len, state, created_at_ms, expires_at_ms)
                 VALUES (X'{}', X'{}', 'local:501', 'staged_snapshot', 'an earlier source', 10,
                         zeroblob(32), 10, 'open', 1000, 2000);",
                "07".repeat(16),
                "01".repeat(16),
            ))
            .expect("writes the journal");
        drop(connection);

        let store = Store::open(&path, environment()).expect("opens and migrates");
        let version: i64 = rusqlite::Connection::open(&path)
            .expect("opens")
            .query_row("SELECT version FROM schema_version", [], |row| row.get(0))
            .expect("reads the version");
        assert_eq!(version, SCHEMA_VERSION);
        let row = store
            .snapshot(transfer(7))
            .expect("reads")
            .expect("the earlier row is kept");
        assert_eq!(row.offer, None, "an earlier row belongs to no offer");
        assert_eq!(row.expires_at_ms, TimestampMs::new(2000));
        assert!(row.life_ended(&reading(2000, 1, 0)));
        assert!(
            !row.life_ended(&reading(1999, 1, 500 * MINUTE)),
            "it ends by its wall time alone, as it did"
        );
        let index: i64 = rusqlite::Connection::open(&path)
            .expect("opens")
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master
                 WHERE type = 'index' AND name = 'snapshots_one_live_for_an_offer'",
                [],
                |row| row.get(0),
            )
            .expect("reads the schema");
        assert_eq!(index, 1);
    }
}
